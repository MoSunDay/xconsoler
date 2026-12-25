//! Non-blocking command/app execution off the `calloop` / `wl_keyboard` thread.
//!
//! Pre-resolves the single target on the UI thread via
//! [`xconsoler_core::run_resolve`] (cloning at most ONE `AppCandidateMeta` and
//! ONE `AliasDef` instead of the entire 500-app catalog and duplicate `Store` /
//! `Vec<AliasDef>` snapshots) and runs it on a lightweight worker thread,
//! reporting the delta back over a `calloop::channel::Sender`.

use std::path::PathBuf;

use calloop::channel::Sender;
use xconsoler_core::alias::AliasDef;
use xconsoler_core::hooks::PlatformHooks;
use xconsoler_core::platform::{self, Platform};
use xconsoler_core::run_resolve::{self, ResolvedExecution};
use xconsoler_core::state::{App, Mode};
use xconsoler_core::storage::{self, HistoryEntry, Store};

/// Immutable snapshot of the command/candidate state frozen at Enter/click time
/// so typing during an `xdg-activation-v1` token roundtrip cannot mutate what
/// gets executed.
pub struct ExecSnapshot {
    resolved: ResolvedExecution,
    store: Store,
}

/// Capture an execution snapshot from the live [`App`] for the host platform.
pub fn capture_snapshot(app: &App) -> ExecSnapshot {
    capture_snapshot_for(app, platform::current())
}

/// Capture an execution snapshot from the live [`App`] for an explicit [`Platform`].
pub fn capture_snapshot_for(app: &App, plat: Platform) -> ExecSnapshot {
    ExecSnapshot {
        resolved: run_resolve::resolve_execution(app, plat),
        store: app.store.clone(),
    }
}

/// Capture an execution snapshot for the currently highlighted candidate
/// (`QuickSelect` / candidate row click).
pub fn capture_snapshot_selected(app: &App, plat: Platform) -> ExecSnapshot {
    ExecSnapshot {
        resolved: run_resolve::resolve_selected_candidate(app, plat),
        store: app.store.clone(),
    }
}

/// Delta result posted back to the `calloop` UI thread once background
/// execution finishes, avoiding blind overwrites of concurrent Settings edits
/// or newly typed user input.
#[derive(Debug, Clone)]
pub struct ExecFinished {
    pub executed_input: String,
    pub recorded_history: Option<HistoryEntry>,
    pub full_store: Option<Store>,
    pub full_aliases: Option<Vec<AliasDef>>,
    pub status: Option<(bool, String)>,
    pub clear_input: bool,
    pub quit: bool,
}

/// Dispatch resolved execution on a detached worker thread using a compact
/// snapshot of `app` so the UI event loop stays 100% responsive.
pub fn spawn_execute(
    app: &App,
    platform: Platform,
    store_path: PathBuf,
    hooks: PlatformHooks,
    activation_token: Option<String>,
    tx: Sender<ExecFinished>,
) {
    spawn_execute_snapshot(
        capture_snapshot_for(app, platform),
        platform,
        store_path,
        hooks,
        activation_token,
        tx,
    );
}

/// Dispatch resolved execution on a detached worker thread using a previously
/// frozen [`ExecSnapshot`].
pub fn spawn_execute_snapshot(
    snapshot: ExecSnapshot,
    platform: Platform,
    store_path: PathBuf,
    hooks: PlatformHooks,
    activation_token: Option<String>,
    tx: Sender<ExecFinished>,
) {
    let fallback_input = snapshot.resolved.executed_input.clone();
    let tx_err = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("xc-wl-exec".to_string())
        .spawn(move || {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_resolve::execute_resolved(
                    snapshot.resolved,
                    snapshot.store,
                    platform,
                    &store_path,
                    &hooks,
                    activation_token.as_deref(),
                )
            }));
            let finished = match res {
                Ok(out) => ExecFinished {
                    executed_input: out.executed_input,
                    recorded_history: out.recorded_history,
                    full_store: None,
                    full_aliases: None,
                    status: out.status,
                    clear_input: out.clear_input,
                    quit: out.quit,
                },
                Err(_) => ExecFinished {
                    executed_input: fallback_input,
                    recorded_history: None,
                    full_store: None,
                    full_aliases: None,
                    status: Some((false, "execution worker panicked".to_string())),
                    clear_input: false,
                    quit: false,
                },
            };
            let _ = tx.send(finished);
        });
    if let Err(e) = spawned {
        let _ = tx_err.send(ExecFinished {
            executed_input: String::new(),
            recorded_history: None,
            full_store: None,
            full_aliases: None,
            status: Some((false, format!("failed to spawn worker: {e}"))),
            clear_input: false,
            quit: false,
        });
    }
}

/// Apply an asynchronous [`ExecFinished`] delta back onto the live UI [`App`].
/// Returns `true` if `app.input` was cleared.
pub fn apply_exec_finished(app: &mut App, done: ExecFinished) -> bool {
    if let Some(store) = done.full_store {
        app.store = store;
    } else if let Some(entry) = done.recorded_history {
        app.store
            .history
            .retain(|h| !(h.alias == entry.alias && h.input_b64 == entry.input_b64));
        app.store.history.insert(0, entry);
        storage::trim_history(&mut app.store.history);
    }
    if let Some(aliases) = done.full_aliases {
        app.aliases = aliases;
    }
    app.status = done.status;
    let mut cleared = false;
    if done.clear_input
        && matches!(app.mode, Mode::Normal)
        && app.input == done.executed_input
    {
        app.input.clear();
        app.caret = 0;
        app.cursor = 0;
        cleared = true;
    }
    if done.quit {
        app.quit = true;
    }
    cleared
}

#[cfg(test)]
mod tests {
    use super::*;
    use xconsoler_core::state;
    use xconsoler_core::storage::Store;

    #[test]
    fn apply_exec_finished_preserves_new_input_and_concurrent_store_edits() {
        let mut app = state::new(Store::default(), true);
        app.input = "new query".to_string();
        app.caret = 9;
        app.store.config.wake_key = "Alt+Space".to_string();

        let done = ExecFinished {
            executed_input: "old query".to_string(),
            recorded_history: Some(HistoryEntry::new("app", "firefox", 123)),
            full_store: None,
            full_aliases: None,
            status: Some((true, "ok".to_string())),
            clear_input: true,
            quit: false,
        };
        let cleared = apply_exec_finished(&mut app, done);
        assert!(!cleared, "newly typed input must not be wiped");
        assert_eq!(app.input, "new query");
        assert_eq!(app.store.config.wake_key, "Alt+Space");
        assert_eq!(app.store.history.len(), 1);
        assert_eq!(app.store.history[0].input_str(), "firefox");
    }

    #[test]
    fn apply_exec_finished_clears_matching_normal_input() {
        let mut app = state::new(Store::default(), true);
        app.input = "firefox".to_string();
        app.caret = 7;

        let done = ExecFinished {
            executed_input: "firefox".to_string(),
            recorded_history: None,
            full_store: None,
            full_aliases: None,
            status: None,
            clear_input: true,
            quit: false,
        };
        assert!(apply_exec_finished(&mut app, done));
        assert!(app.input.is_empty());
        assert_eq!(app.caret, 0);
    }
}
