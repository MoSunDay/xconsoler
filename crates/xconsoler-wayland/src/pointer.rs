//! Pure CUI pointer & touch interaction dispatcher built on `CuiScene::hit_test`
//! and `xconsoler_cui::x_to_char_index`.
//!
//! Handles hover highlighting, click-to-caret in main & `/settings` inputs,
//! candidate/palette row activation, `/settings` row selection/expand/inline
//! actions/wizard buttons, mouse-wheel scrolling, and IME-protected backdrop
//! dismissal.

use std::path::Path;

use xconsoler_core::action::Action;
use xconsoler_core::commands;
use xconsoler_core::ime::{self, DismissOutcome};
use xconsoler_core::input::{key_press, KeyCode, KeyMods, PointerButton, PointerEvent};
use xconsoler_core::platform::Platform;
use xconsoler_core::settings;
use xconsoler_core::settings_apply;
use xconsoler_core::state::{self, App, Mode};
use xconsoler_core::textedit;
use xconsoler_cui::{
    hit_test, x_to_char_index, CuiFontStack, CuiScene, CuiTheme, CuiViewState, FontRole, HitTarget,
    SettingsRowAction,
};

/// Result of dispatching one pointer event against the current CUI scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PointerOutcome {
    /// True when visual state changed and a redraw should be scheduled.
    pub dirty: bool,
    /// True when the launcher should run `Action::Execute` asynchronously.
    pub trigger_execute: bool,
    /// True when the launcher should close/quit.
    pub quit: bool,
}

/// Apply one logical-coordinate [`PointerEvent`] to `(app, view)` using the
/// last rendered [`CuiScene`].
#[allow(clippy::too_many_arguments)]
pub fn apply_pointer(
    app: &mut App,
    view: &mut CuiViewState,
    scene: &CuiScene,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
    event: PointerEvent,
    platform: Platform,
    store_path: &Path,
) -> PointerOutcome {
    match event {
        PointerEvent::Move { x, y } => {
            let next = hit_test(scene, x, y);
            if next != view.hover {
                view.hover = next;
                return PointerOutcome {
                    dirty: true,
                    ..PointerOutcome::default()
                };
            }
            PointerOutcome::default()
        }
        PointerEvent::Leave => {
            if view.hover.take().is_some() {
                PointerOutcome {
                    dirty: true,
                    ..PointerOutcome::default()
                }
            } else {
                PointerOutcome::default()
            }
        }
        PointerEvent::Scroll { delta_y, .. } => {
            let step: i32 = if delta_y > 0.0 {
                1
            } else if delta_y < 0.0 {
                -1
            } else {
                0
            };
            if step == 0 {
                return PointerOutcome::default();
            }
            let changed = scroll_by(app, view, step);
            PointerOutcome {
                dirty: changed,
                ..PointerOutcome::default()
            }
        }
        PointerEvent::Down {
            button: PointerButton::Left,
            x,
            y,
        } => {
            let Some(target) = hit_test(scene, x, y) else {
                return PointerOutcome::default();
            };
            apply_click(app, view, target, x, fonts, theme, platform, store_path)
        }
        PointerEvent::Down { .. } | PointerEvent::Up { .. } => PointerOutcome::default(),
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_click(
    app: &mut App,
    view: &mut CuiViewState,
    target: HitTarget,
    lx: f32,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
    platform: Platform,
    store_path: &Path,
) -> PointerOutcome {
    let mut out = PointerOutcome {
        dirty: true,
        ..PointerOutcome::default()
    };
    match target {
        HitTarget::InputField { text_x } => {
            let rel = lx - text_x as f32;
            let sz = theme.typo.font_size_px;
            match &mut app.mode {
                Mode::Normal => {
                    let idx = x_to_char_index(fonts, &app.input, sz, FontRole::Mono, rel);
                    app.caret = textedit::clamp(&app.input, idx);
                }
                Mode::Settings(st) => {
                    if let Some(form) = st.form.as_ref() {
                        let idx = x_to_char_index(fonts, &form.input, sz, FontRole::Mono, rel);
                        **st = settings::set_form_caret(st, idx);
                    }
                }
            }
        }
        HitTarget::ClearButton => {
            app.input.clear();
            app.caret = 0;
            app.cursor = 0;
            app.palette = None;
            app.status = None;
            view.ime = ime::cancel_preedit(&view.ime);
            view.scroll_offset = 0;
        }
        HitTarget::SettingsButton => {
            app.input.clear();
            app.caret = 0;
            app.palette = None;
            view.ime = ime::cancel_preedit(&view.ime);
            view.scroll_offset = 0;
            app.mode = Mode::Settings(Box::new(settings::new_for(platform)));
        }
        HitTarget::ModeBadge => {
            if app.palette.is_some() {
                app.palette = None;
            } else {
                app.palette = Some(0);
            }
            view.scroll_offset = 0;
        }
        HitTarget::CandidateRow(idx) => {
            app.cursor = idx;
            out.trigger_execute = true;
        }
        HitTarget::PaletteRow(idx) => {
            app.palette = Some(idx);
            xconsoler_core::app::apply(app, Action::PaletteAccept, platform, store_path);
            out.quit = app.quit;
        }
        HitTarget::SettingsRow(row) => {
            if let Mode::Settings(st) = &mut app.mode {
                let next = if st.cursor == row {
                    settings::toggle_expand_row(st, &app.store, row)
                } else {
                    settings::select_row(st, &app.store, row)
                };
                **st = next;
            }
        }
        HitTarget::SettingsAction { row, kind } => {
            apply_settings_row_action(app, row, kind, store_path);
            out.quit = app.quit;
        }
        HitTarget::SettingsNewAlias => {
            if let Mode::Settings(st) = &mut app.mode {
                **st = settings::open_new_alias(st);
            }
        }
        HitTarget::SettingsBack => {
            app.mode = Mode::Normal;
            view.scroll_offset = 0;
        }
        HitTarget::SettingsFormSubmit => {
            settings_apply::apply(app, key_press(KeyCode::Enter, KeyMods::NONE), store_path);
            out.quit = app.quit;
        }
        HitTarget::SettingsFormCancel => {
            settings_apply::apply(app, key_press(KeyCode::Esc, KeyMods::NONE), store_path);
            out.quit = app.quit;
        }
        HitTarget::ScrollTrack => {
            out.dirty = false;
        }
    }
    out
}

fn apply_settings_row_action(
    app: &mut App,
    row: usize,
    kind: SettingsRowAction,
    store_path: &Path,
) {
    let Mode::Settings(st) = std::mem::replace(&mut app.mode, Mode::Normal) else {
        return;
    };
    match kind {
        SettingsRowAction::ToggleExpand => {
            let next = settings::toggle_expand_row(&st, &app.store, row);
            app.mode = Mode::Settings(Box::new(next));
        }
        SettingsRowAction::Edit => {
            let next = settings::open_edit_row(&st, &app.store, row);
            app.mode = Mode::Settings(Box::new(next));
        }
        SettingsRowAction::AddShortcut => {
            let next = settings::open_add_shortcut_row(&st, &app.store, row);
            app.mode = Mode::Settings(Box::new(next));
        }
        SettingsRowAction::Delete => {
            let (next, store, eff) = settings::delete_at_row(&st, &app.store, row);
            settings_apply::apply_transition(app, next, store, eff, store_path);
        }
    }
}

fn scroll_by(app: &mut App, view: &mut CuiViewState, delta: i32) -> bool {
    let total = match &app.mode {
        Mode::Normal => {
            if app.palette.is_some() {
                commands::palette_items(&app.input).len()
            } else {
                state::candidates(app).len()
            }
        }
        Mode::Settings(st) => settings::rows(&app.aliases, st.expanded).len(),
    };
    if total == 0 {
        return false;
    }
    let max_idx = total.saturating_sub(1) as i32;
    match &mut app.mode {
        Mode::Normal => {
            if let Some(sel) = app.palette.as_mut() {
                let next = (*sel as i32 + delta).clamp(0, max_idx) as usize;
                let changed = next != *sel;
                *sel = next;
                return changed;
            }
            let next = (app.cursor as i32 + delta).clamp(0, max_idx) as usize;
            let changed = next != app.cursor;
            app.cursor = next;
            changed
        }
        Mode::Settings(st) => {
            let next = (st.cursor as i32 + delta).clamp(0, max_idx) as usize;
            let changed = next != st.cursor;
            st.cursor = next;
            if changed {
                view.scroll_offset = view.scroll_offset.min(total);
            }
            changed
        }
    }
}

/// Handle a click on the transparent `xconsoler-dismiss` backdrop outside the
/// card while protecting any active IME preedit composition.
pub fn handle_backdrop_dismiss(app: &mut App, view: &mut CuiViewState) -> DismissOutcome {
    let preedit_snapshot = view.ime.preedit.clone();
    let (next_ime, outcome) = ime::on_dismiss(&view.ime, true);
    view.ime = next_ime;
    if outcome == DismissOutcome::CommitPreedit && !preedit_snapshot.is_empty() {
        let _ = xconsoler_core::app::apply_ime(
            app,
            &ime::ImeState::default(),
            &xconsoler_core::input::ImeEvent::Commit(preedit_snapshot),
        );
    }
    outcome
}

#[cfg(test)]
mod tests;
