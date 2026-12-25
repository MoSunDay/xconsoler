//! Platform-agnostic pure-functional CUI keyboard, IME, paste, focus-loss,
//! backdrop-dismiss, and IPC controller shared identically by Linux
//! (`xconsoler-wayland`) and macOS/cross-platform (`xconsoler-desktop`).

use std::path::Path;

use xconsoler_core::action::{self, Action};
use xconsoler_core::app as core_app;
use xconsoler_core::hooks::PlatformHooks;
use xconsoler_core::ime::{self, DismissOutcome, SubmitOutcome};
use xconsoler_core::input::{ImeEvent, KeyCode, KeyPress};
use xconsoler_core::ipc::{self, Intent, IpcResolution};
use xconsoler_core::platform::Platform;
use xconsoler_core::settings;
use xconsoler_core::settings_apply;
use xconsoler_core::state::{self, App, Mode};

use crate::views::CuiViewState;

pub use crate::pointer_interaction::{apply_pointer, apply_pointer_with_hooks};

/// Result of dispatching one pointer, keyboard, focus, or IPC interaction step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PointerOutcome {
    /// True when visual state changed and a redraw should be scheduled.
    pub dirty: bool,
    /// True when the host should run `Action::Execute` asynchronously.
    pub trigger_execute: bool,
    /// True when `trigger_execute` came from `QuickSelect` or a candidate row
    /// click and must launch the highlighted candidate directly via
    /// `run_resolve::resolve_selected_candidate`.
    pub execute_selected: bool,
    /// True when the host should dismiss/quit cleanly.
    pub quit: bool,
}

/// Commit any active IME preedit string directly into `app` and reset `view.ime`.
pub fn commit_active_preedit(app: &mut App, view: &mut CuiViewState) {
    let pre = view.ime.preedit.clone();
    view.ime = ime::ImeState::default();
    if !pre.is_empty() {
        let _ = core_app::apply_ime(app, &ime::ImeState::default(), &ImeEvent::Commit(pre));
    }
}

/// Apply pasted clipboard text to either normal bar input or active `/settings` form.
pub fn apply_paste(
    app: &mut App,
    text: &str,
    platform: Platform,
    store_path: &Path,
    hooks: &PlatformHooks,
) -> bool {
    if text.is_empty() {
        return false;
    }
    match &mut app.mode {
        Mode::Normal => {
            core_app::apply_with_hooks(
                app,
                Action::PasteText(text.to_string()),
                platform,
                store_path,
                hooks,
                None,
            );
        }
        Mode::Settings(s) => {
            **s = settings::insert_form_text(s, text);
        }
    }
    true
}

/// Apply one normalized [`KeyPress`] with identical IME composition safety,
/// `/settings` routing, quick-select `1..9`, and execute handoff across OSes.
pub fn apply_key_press(
    app: &mut App,
    view: &mut CuiViewState,
    kp: KeyPress,
    platform: Platform,
    store_path: &Path,
    hooks: &PlatformHooks,
) -> PointerOutcome {
    if !xconsoler_core::input::is_press(&kp) {
        return PointerOutcome::default();
    }
    if kp.code == KeyCode::Esc && ime::is_composing(&view.ime) {
        commit_active_preedit(app, view);
        return PointerOutcome {
            dirty: true,
            ..PointerOutcome::default()
        };
    }
    if kp.code == KeyCode::Enter {
        let preedit = view.ime.preedit.clone();
        let (next_ime, outcome) = ime::on_submit(&view.ime);
        view.ime = next_ime;
        if outcome == SubmitOutcome::CommitPreedit {
            if !preedit.is_empty() {
                let _ = core_app::apply_ime(
                    app,
                    &ime::ImeState::default(),
                    &ImeEvent::Commit(preedit),
                );
            }
            return PointerOutcome {
                dirty: true,
                ..PointerOutcome::default()
            };
        }
    }

    if matches!(app.mode, Mode::Settings(_)) {
        settings_apply::apply(app, kp, store_path);
        return PointerOutcome {
            dirty: true,
            quit: app.quit,
            ..PointerOutcome::default()
        };
    }

    match action::on_key(app, kp) {
        Action::Execute => PointerOutcome {
            trigger_execute: true,
            ..PointerOutcome::default()
        },
        Action::QuickSelect(n) => {
            if app.palette.is_some() {
                core_app::apply_with_hooks(
                    app,
                    Action::QuickSelect(n),
                    platform,
                    store_path,
                    hooks,
                    None,
                );
                PointerOutcome {
                    dirty: true,
                    quit: app.quit,
                    ..PointerOutcome::default()
                }
            } else if n > 0 && usize::from(n - 1) < state::candidates(app).len() {
                app.cursor = usize::from(n - 1);
                PointerOutcome {
                    trigger_execute: true,
                    execute_selected: true,
                    ..PointerOutcome::default()
                }
            } else {
                PointerOutcome::default()
            }
        }
        Action::Dismiss | Action::Quit | Action::ToggleBar => PointerOutcome {
            quit: true,
            ..PointerOutcome::default()
        },
        Action::Nop => PointerOutcome::default(),
        other => {
            core_app::apply_with_hooks(app, other, platform, store_path, hooks, None);
            PointerOutcome {
                dirty: true,
                quit: app.quit,
                ..PointerOutcome::default()
            }
        }
    }
}

/// Handle a keyboard focus transition while enforcing IME composition safety.
pub fn apply_focus_change(
    app: &mut App,
    view: &mut CuiViewState,
    had_focus: bool,
    has_focus: bool,
    close_on_focus_loss: bool,
) -> PointerOutcome {
    let pre = view.ime.preedit.clone();
    let (next_ime, outcome) =
        ime::on_focus_loss(&view.ime, had_focus, has_focus, close_on_focus_loss);
    view.ime = next_ime;
    match outcome {
        DismissOutcome::CommitPreedit => {
            if !pre.is_empty() {
                let _ = core_app::apply_ime(
                    app,
                    &ime::ImeState::default(),
                    &ImeEvent::Commit(pre),
                );
            }
            PointerOutcome {
                dirty: true,
                ..PointerOutcome::default()
            }
        }
        DismissOutcome::Close => PointerOutcome {
            quit: true,
            ..PointerOutcome::default()
        },
        DismissOutcome::KeepOpen => PointerOutcome::default(),
    }
}

/// Apply one single-instance socket [`Intent`] (`Toggle`, `Dismiss`, `Settings`, `Show`).
pub fn apply_ipc_intent(
    app: &mut App,
    view: &mut CuiViewState,
    intent: Intent,
    platform: Platform,
    quitting: bool,
) -> PointerOutcome {
    match ipc::resolve_intent(intent, quitting) {
        IpcResolution::Dismiss { ime_safe } => {
            if ime_safe && ime::is_composing(&view.ime) {
                commit_active_preedit(app, view);
                PointerOutcome {
                    dirty: true,
                    ..PointerOutcome::default()
                }
            } else {
                PointerOutcome {
                    quit: true,
                    ..PointerOutcome::default()
                }
            }
        }
        IpcResolution::OpenSettings => {
            app.palette = None;
            app.mode = Mode::Settings(Box::new(settings::new_for(platform)));
            view.ime = ime::cancel_preedit(&view.ime);
            view.scroll_offset = 0;
            PointerOutcome {
                dirty: true,
                ..PointerOutcome::default()
            }
        }
        IpcResolution::ShowDedup | IpcResolution::Dropped => PointerOutcome::default(),
    }
}

/// Handle a click outside the card while protecting any active IME composition.
pub fn handle_backdrop_dismiss(app: &mut App, view: &mut CuiViewState) -> DismissOutcome {
    let preedit_snapshot = view.ime.preedit.clone();
    let (next_ime, outcome) = ime::on_dismiss(&view.ime, true);
    view.ime = next_ime;
    if outcome == DismissOutcome::CommitPreedit && !preedit_snapshot.is_empty() {
        let _ = core_app::apply_ime(
            app,
            &ime::ImeState::default(),
            &ImeEvent::Commit(preedit_snapshot),
        );
    }
    outcome
}

#[cfg(test)]
#[path = "interaction_tests.rs"]
mod tests;
