//! Pure CUI pointer & mouse-wheel interaction dispatcher built on
//! [`crate::layout::hit_test`] and [`crate::font::x_to_char_index`].
//!
//! Shared identically across Linux Wayland (`xconsoler-wayland`) and
//! macOS/cross-platform (`xconsoler-desktop`).

use std::path::Path;

use xconsoler_core::action::Action;
use xconsoler_core::app as core_app;
use xconsoler_core::commands;
use xconsoler_core::hooks::{self, PlatformHooks};
use xconsoler_core::ime;
use xconsoler_core::input::{key_press, KeyCode, KeyMods, PointerButton, PointerEvent};
use xconsoler_core::platform::Platform;
use xconsoler_core::settings;
use xconsoler_core::settings_apply;
use xconsoler_core::state::{self, App, Mode};
use xconsoler_core::textedit;

use crate::font::{x_to_char_index, CuiFontStack};
use crate::interaction::PointerOutcome;
use crate::layout::hit_test;
use crate::scene::{CuiScene, FontRole, HitTarget, SettingsRowAction};
use crate::theme::CuiTheme;
use crate::views::CuiViewState;

/// Apply one logical-coordinate [`PointerEvent`] against the last rendered [`CuiScene`].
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
    let default_hooks = hooks::standalone_hooks(platform);
    apply_pointer_with_hooks(
        app,
        view,
        scene,
        fonts,
        theme,
        event,
        platform,
        store_path,
        &default_hooks,
    )
}

/// Apply one logical-coordinate [`PointerEvent`] using caller-supplied
/// [`PlatformHooks`] (so palette clicks respect injected host hooks).
#[allow(clippy::too_many_arguments)]
pub fn apply_pointer_with_hooks(
    app: &mut App,
    view: &mut CuiViewState,
    scene: &CuiScene,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
    event: PointerEvent,
    platform: Platform,
    store_path: &Path,
    platform_hooks: &PlatformHooks,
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
        PointerEvent::Scroll {
            delta_y, discrete, ..
        } => {
            let step = accumulate_scroll_step(view, delta_y, discrete, theme.typo.row_h);
            let moved = step != 0 && scroll_by(app, view, step);
            if moved {
                crate::views::sync_scroll_offset(app, view, theme);
            }
            PointerOutcome {
                dirty: moved,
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
            apply_click(
                app,
                view,
                target,
                x,
                fonts,
                theme,
                platform,
                store_path,
                platform_hooks,
            )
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
    platform_hooks: &PlatformHooks,
) -> PointerOutcome {
    let mut out = PointerOutcome {
        dirty: true,
        ..PointerOutcome::default()
    };
    match target {
        HitTarget::InputField { text_x } => {
            // Commit any active IME preedit before computing click-to-caret so
            // preedit text is neither orphaned nor shifts post-caret clicks.
            if ime::is_composing(&view.ime) {
                crate::interaction::commit_active_preedit(app, view);
            }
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
            app.palette = if app.palette.is_some() { None } else { Some(0) };
            view.ime = ime::cancel_preedit(&view.ime);
            view.scroll_offset = 0;
        }
        HitTarget::CandidateRow(idx) => {
            app.cursor = idx;
            view.ime = ime::cancel_preedit(&view.ime);
            out.trigger_execute = true;
            out.execute_selected = true;
        }
        HitTarget::PaletteRow(idx) => {
            app.palette = Some(idx);
            view.ime = ime::cancel_preedit(&view.ime);
            view.scroll_offset = 0;
            core_app::apply_with_hooks(
                app,
                Action::PaletteAccept,
                platform,
                store_path,
                platform_hooks,
                None,
            );
            out.quit = app.quit;
        }
        HitTarget::SettingsRow(row) => {
            view.ime = ime::cancel_preedit(&view.ime);
            if let Mode::Settings(st) = &mut app.mode {
                **st = if st.cursor == row {
                    settings::toggle_expand_row(st, &app.store, row)
                } else {
                    settings::select_row(st, &app.store, row)
                };
            }
        }
        HitTarget::SettingsAction { row, kind } => {
            view.ime = ime::cancel_preedit(&view.ime);
            apply_settings_row_action(app, row, kind, store_path);
            out.quit = app.quit;
        }
        HitTarget::SettingsNewAlias => {
            view.ime = ime::cancel_preedit(&view.ime);
            if let Mode::Settings(st) = &mut app.mode {
                **st = settings::open_new_alias(st);
            }
        }
        HitTarget::SettingsBack => {
            view.ime = ime::cancel_preedit(&view.ime);
            app.mode = Mode::Normal;
            view.scroll_offset = 0;
        }
        HitTarget::SettingsFormSubmit => {
            if ime::is_composing(&view.ime) {
                crate::interaction::commit_active_preedit(app, view);
            }
            settings_apply::apply(app, key_press(KeyCode::Enter, KeyMods::NONE), store_path);
            out.quit = app.quit;
        }
        HitTarget::SettingsFormCancel => {
            view.ime = ime::cancel_preedit(&view.ime);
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
            app.mode = Mode::Settings(Box::new(settings::toggle_expand_row(&st, &app.store, row)));
        }
        SettingsRowAction::Edit => {
            app.mode = Mode::Settings(Box::new(settings::open_edit_row(&st, &app.store, row)));
        }
        SettingsRowAction::AddShortcut => {
            app.mode = Mode::Settings(Box::new(settings::open_add_shortcut_row(
                &st, &app.store, row,
            )));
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
                let next = (*sel as i32).saturating_add(delta).clamp(0, max_idx) as usize;
                let changed = next != *sel;
                *sel = next;
                return changed;
            }
            let next = (app.cursor as i32).saturating_add(delta).clamp(0, max_idx) as usize;
            let changed = next != app.cursor;
            app.cursor = next;
            changed
        }
        Mode::Settings(st) => {
            let next = (st.cursor as i32).saturating_add(delta).clamp(0, max_idx) as usize;
            let changed = next != st.cursor;
            st.cursor = next;
            if changed {
                view.scroll_offset = view.scroll_offset.min(total);
            }
            changed
        }
    }
}

/// Convert discrete mouse-wheel line detents directly into row steps while
/// smoothing continuous touchpad/trackpad pixel deltas via fixed-point
/// accumulation (`row_h * 10` tenths per row).
fn accumulate_scroll_step(view: &mut CuiViewState, delta_y: f32, discrete: bool, row_h: u32) -> i32 {
    if !delta_y.is_finite() || delta_y == 0.0 {
        return 0;
    }
    if discrete {
        view.scroll_accum_tenths = 0;
        let rounded = delta_y.round() as i32;
        return if rounded != 0 {
            rounded
        } else if delta_y > 0.0 {
            1
        } else {
            -1
        };
    }
    let threshold = (row_h.max(16) as i32) * 10;
    let delta_tenths = (delta_y * 10.0).round() as i32;
    if (view.scroll_accum_tenths > 0 && delta_tenths < 0)
        || (view.scroll_accum_tenths < 0 && delta_tenths > 0)
    {
        view.scroll_accum_tenths = 0;
    }
    view.scroll_accum_tenths = view.scroll_accum_tenths.saturating_add(delta_tenths);
    let steps = view.scroll_accum_tenths / threshold;
    if steps != 0 {
        view.scroll_accum_tenths -= steps * threshold;
    }
    steps
}
