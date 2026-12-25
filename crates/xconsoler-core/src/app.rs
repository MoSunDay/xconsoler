//! Action application and execution: the only place `App` is mutated.
//!
//! Colon-command handling lives in [`crate::app_colon`] and alias execution in
//! [`crate::run`] so this dispatcher remains compact and easy to audit.

use std::path::Path;

use crate::action::Action;
use crate::commands;
use crate::hooks::{self, PlatformHooks};
use crate::ime::{self, ImeState};
use crate::input::{ImeEvent, KeyPress};
use crate::matcher_app;
use crate::platform::Platform;
use crate::settings;
use crate::state::{self, App, Mode, Visibility};

pub use crate::app_colon::submit_colon;

/// Row jump distance for [`Action::PageUp`] / [`Action::PageDown`].
const PAGE_STEP: i32 = 5;

/// Apply an action in place using standalone platform hooks.
pub fn apply(app: &mut App, action: Action, platform: Platform, path: &Path) {
    let default_hooks = hooks::standalone_hooks(platform);
    apply_with_hooks(app, action, platform, path, &default_hooks, None);
}

/// Apply an action in place using caller-supplied [`PlatformHooks`] and an
/// optional activation token (for Wayland `xdg-activation-v1`).
pub fn apply_with_hooks(
    app: &mut App,
    action: Action,
    platform: Platform,
    path: &Path,
    hooks: &PlatformHooks,
    activation_token: Option<&str>,
) {
    match action {
        Action::Nop => {}
        Action::Quit => app.quit = true,
        Action::Dismiss => {
            app.palette = None;
            app.status = None;
            app.quit = true;
        }
        Action::ToggleBar => {
            app.palette = None;
            app.visibility = match app.visibility {
                Visibility::Hidden => Visibility::Shown,
                Visibility::Shown => Visibility::Hidden,
            };
            app.status = None;
        }
        Action::OpenPalette => {
            app.palette = if commands::palette_items(&app.input).is_empty() {
                None
            } else {
                Some(0)
            };
            app.status = None;
        }
        Action::ClosePalette => app.palette = None,
        Action::PaletteAccept => palette_accept(app, platform, path),
        Action::Execute => crate::run::execute_with_hooks(app, platform, path, hooks, activation_token),
        Action::SubmitColon => submit_colon(app, path),
        Action::InsertChar(c) => edit(app, crate::textedit::insert(&app.input, app.caret, c)),
        Action::PasteText(text) => {
            edit(app, crate::textedit::insert_str(&app.input, app.caret, &text))
        }
        Action::Backspace => edit(app, crate::textedit::backspace(&app.input, app.caret)),
        Action::DeleteForward => edit(app, crate::textedit::delete(&app.input, app.caret)),
        Action::Motion(m) => app.caret = crate::textedit::motion(&app.input, app.caret, m),
        Action::KillToStart => edit(app, crate::textedit::kill_to_start(&app.input, app.caret)),
        Action::KillToEnd => edit(app, crate::textedit::kill_to_end(&app.input, app.caret)),
        Action::KillWord => edit(app, crate::textedit::kill_word(&app.input, app.caret)),
        Action::Transpose => edit(app, crate::textedit::transpose(&app.input, app.caret)),
        Action::MoveUp => move_selection(app, -1),
        Action::MoveDown => move_selection(app, 1),
        Action::PageUp => move_selection(app, -PAGE_STEP),
        Action::PageDown => move_selection(app, PAGE_STEP),
        Action::QuickSelect(n) => quick_select(app, n, platform, path, hooks, activation_token),
        Action::TabComplete => tab_complete(app),
    }
}

/// Apply one [`ImeEvent`] against `app` and `ime`: preedit/cancel update only
/// `ImeState`; committed text is inserted at the active input caret (normal
/// bar or an open `/settings` wizard form).
pub fn apply_ime(app: &mut App, ime_state: &ImeState, event: &ImeEvent) -> ImeState {
    let (next_ime, committed) = ime::apply_event(ime_state, event);
    let Some(text) = committed else {
        return next_ime;
    };
    match &mut app.mode {
        Mode::Normal => {
            edit(app, crate::textedit::insert_str(&app.input, app.caret, &text));
        }
        Mode::Settings(st) => {
            if let Some(form) = st.form.as_mut() {
                let (input, caret) = crate::textedit::insert_str(&form.input, form.caret, &text);
                form.input = input;
                form.caret = caret;
                form.error = None;
            }
        }
    }
    next_ime
}

/// Apply one textedit result: replace input+caret, then keep the palette in
/// step with the new text (see [`sync_palette`]). Resets the candidate cursor
/// / transient status like [`set_input`].
fn edit(app: &mut App, out: (String, usize)) {
    let (s, caret) = out;
    let old = app.input.clone();
    let was_open = app.palette.is_some();
    set_input_at(app, s, caret);
    sync_palette(app, &old, was_open);
}

/// Follow the input with the palette: a `/` query owns the list (`/` opens
/// it, more text re-ranks it, deleting the `/` closes it), a still-matching
/// `:` query keeps an open list alive, and plain text - or a query with no
/// hits - closes it.
fn sync_palette(app: &mut App, old_input: &str, was_open: bool) {
    if old_input.starts_with('/') && !app.input.starts_with('/') {
        app.palette = None;
        return;
    }
    let items = commands::palette_items(&app.input);
    let open = !items.is_empty()
        && (app.input.starts_with('/') || (was_open && app.input.starts_with(':')));
    if !open {
        app.palette = None;
        return;
    }
    app.palette = Some(app.palette.unwrap_or(0).min(items.len() - 1));
}

/// Submit a `/` command: an exact catalog token wins, otherwise the best
/// fuzzy match runs (so Enter still works after Esc closed the list).
/// `/settings` opens the settings page for `platform`; unknown commands keep
/// today's status.
pub(crate) fn submit_slash(app: &mut App, line: &str, platform: Platform) {
    let line = line.trim();
    let token = commands::ALL
        .iter()
        .find(|c| c.token == line)
        .or_else(|| commands::matching(line).into_iter().next())
        .map(|c| c.token);
    if token == Some("/settings") {
        set_input(app, String::new());
        app.mode = Mode::Settings(Box::new(settings::new_for(platform)));
    } else {
        app.status = Some((
            false,
            format!("unknown command: {line} \u{b7} try /settings"),
        ));
    }
}

/// Route one key press to the settings page and apply its effect.
/// The transition itself is pure; effect application (and persistence) lives
/// in [`crate::settings_apply`] so this module stays a thin router.
pub fn apply_settings(app: &mut App, key: KeyPress, path: &Path) {
    crate::settings_apply::apply(app, key, path);
}

/// Replace the input; resets cursor and transient status. The caret lands at
/// the END of the new text (used for palette prefill, clears, run reset).
pub(crate) fn set_input(app: &mut App, s: String) {
    let end = s.chars().count();
    set_input_at(app, s, end);
}

/// Replace input + caret (clamped); resets cursor and transient status.
/// Edit ops use this so the caret survives them.
fn set_input_at(app: &mut App, s: String, caret: usize) {
    app.caret = crate::textedit::clamp(&s, caret);
    app.input = s;
    app.cursor = 0;
    app.status = None;
}

/// Move the selection by `delta`, clamped into the candidate list.
fn move_sel(app: &mut App, delta: i32) {
    let len = state::candidate_count(app);
    if len == 0 {
        app.cursor = 0;
        return;
    }
    let cur = app.cursor.min(len - 1) as i32;
    app.cursor = (cur + delta).clamp(0, len as i32 - 1) as usize;
}

/// Up/Down: move the palette selection while it is open, else the ranked
/// candidate cursor Enter will run.
fn move_selection(app: &mut App, delta: i32) {
    let Some(cur) = app.palette else {
        return move_sel(app, delta);
    };
    let len = commands::palette_items(&app.input).len();
    if len == 0 {
        app.palette = Some(0);
        return;
    }
    let cur = cur.min(len - 1) as i32;
    app.palette = Some((cur + delta).clamp(0, len as i32 - 1) as usize);
}

/// Enter on an open palette: rows come from the current `:`/`/` query, so
/// complete commands (`:help`, `/settings`) run immediately and arg-taking
/// ones prefill the input (`:add `). Closes either way.
fn palette_accept(app: &mut App, platform: Platform, path: &Path) {
    let Some(spec) = app
        .palette
        .and_then(|i| commands::palette_items(&app.input).get(i).copied())
    else {
        app.palette = None;
        return;
    };
    app.palette = None;
    let text = commands::insert_text(spec);
    set_input(app, text.clone());
    if spec.needs_arg {
        return;
    }
    if text.starts_with('/') {
        submit_slash(app, &text, platform);
    } else {
        submit_colon(app, path);
    }
}

/// Complete the currently highlighted row into `app.input` without executing
/// it: palette rows insert their command token, shortcuts insert `<alias> <key>`,
/// and history rows insert `<label> <input>`.
fn tab_complete(app: &mut App) {
    if let Some(i) = app.palette {
        if let Some(spec) = commands::palette_items(&app.input).get(i).copied() {
            app.palette = None;
            set_input(app, commands::insert_text(spec));
        }
        return;
    }
    let Some(cand) = state::selected(app) else {
        return;
    };
    if let Some(completed) = matcher_app::completion_text(app, &cand) {
        set_input(app, completed);
    }
}

/// Jump directly to 1-based row `n` in the active list (palette or candidates)
/// and accept/execute it; out-of-range indices are a safe no-op.
fn quick_select(
    app: &mut App,
    n: u8,
    platform: Platform,
    path: &Path,
    hooks: &PlatformHooks,
    activation_token: Option<&str>,
) {
    if n == 0 {
        return;
    }
    let idx = usize::from(n - 1);
    if app.palette.is_some() {
        if idx < commands::palette_items(&app.input).len() {
            app.palette = Some(idx);
            palette_accept(app, platform, path);
        }
        return;
    }
    if idx < state::candidates(app).len() {
        app.cursor = idx;
        crate::run::execute_selected_candidate(app, platform, path, hooks, activation_token);
    }
}

#[cfg(test)]
mod colon_tests;

#[cfg(test)]
mod edit_tests;

#[cfg(test)]
mod slash_palette_tests;

#[cfg(test)]
mod tests;
