//! Non-blocking command/app execution off the `calloop` / `wl_keyboard` thread.
//!
//! Spawns a lightweight worker thread to run `xconsoler_core::run::execute_with_hooks`
//! (preventing `exec::bg_probe` or desktop launch delays from ever stalling
//! Wayland event dispatch or frame rendering) and reports the result back over
//! a `calloop::channel::Sender`.

use std::path::PathBuf;

use calloop::channel::Sender;
use xconsoler_core::alias::AliasDef;
use xconsoler_core::hooks::PlatformHooks;
use xconsoler_core::platform::Platform;
use xconsoler_core::run;
use xconsoler_core::state::{self, App};
use xconsoler_core::storage::Store;

/// Result posted back to the `calloop` UI thread once background execution finishes.
#[derive(Debug, Clone)]
pub struct ExecFinished {
    pub store: Store,
    pub aliases: Vec<AliasDef>,
    pub status: Option<(bool, String)>,
    pub clear_input: bool,
    pub quit: bool,
}

/// Dispatch `run::execute_with_hooks` on a detached worker thread using a
/// snapshot of `app` so the UI event loop stays 100% responsive.
pub fn spawn_execute(
    app: &App,
    platform: Platform,
    store_path: PathBuf,
    hooks: PlatformHooks,
    activation_token: Option<String>,
    tx: Sender<ExecFinished>,
) {
    let mut snapshot = state::new(app.store.clone(), app.summon);
    snapshot.aliases = app.aliases.clone();
    snapshot.input = app.input.clone();
    snapshot.caret = app.caret;
    snapshot.cursor = app.cursor;
    snapshot.apps = app.apps.clone();

    std::thread::spawn(move || {
        run::execute_with_hooks(
            &mut snapshot,
            platform,
            &store_path,
            &hooks,
            activation_token.as_deref(),
        );
        let _ = tx.send(ExecFinished {
            store: snapshot.store,
            aliases: snapshot.aliases,
            status: snapshot.status,
            clear_input: snapshot.input.is_empty(),
            quit: snapshot.quit,
        });
    });
}

/// Apply an asynchronous [`ExecFinished`] back onto the live UI [`App`].
pub fn apply_exec_finished(app: &mut App, done: ExecFinished) {
    app.store = done.store;
    app.aliases = done.aliases;
    app.status = done.status;
    if done.clear_input {
        app.input.clear();
        app.caret = 0;
        app.cursor = 0;
    }
    if done.quit {
        app.quit = true;
    }
}
