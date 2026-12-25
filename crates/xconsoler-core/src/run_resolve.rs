//! Lightweight pre-resolved execution path for asynchronous UI runners
//! (`xconsoler-wayland` and `xconsoler-desktop`).
//!
//! Resolves the exact target (at most one [`AppCandidateMeta`] or [`AliasDef`])
//! synchronously on the UI thread before spawning a worker thread, eliminating
//! 500-app `Vec<AppCandidateMeta>` clones and duplicate `Store` / `Vec<AliasDef>`
//! snapshot diffs on every Enter / click dispatch.

use std::path::Path;

use crate::alias::{self, AliasDef};
use crate::exec::{self, ExecOutcome};
use crate::history;
use crate::hooks::{AppCandidateMeta, PlatformHooks};
use crate::platform::Platform;
use crate::run::{
    clipboard_payload, find_app_meta, now_secs, selected_app_alias_name, selected_app_meta,
    selected_target, shortcut_override,
};
use crate::state::App;
use crate::storage::{self, HistoryEntry, Store};

/// Concrete execution target resolved from a live [`App`] at Enter/click time.
#[derive(Debug, Clone)]
pub enum ResolvedTarget {
    /// Direct launch of a single resolved desktop application.
    LaunchApp {
        alias_name: String,
        meta: AppCandidateMeta,
    },
    /// Alias command, shortcut, native clipboard, native plugin, or native app
    /// fallback (with any matching installed app pre-resolved).
    Alias {
        def: AliasDef,
        input: String,
        matched_app: Option<AppCandidateMeta>,
    },
    /// Resolution failed before execution (e.g. no match / dangling alias).
    Error(String),
}

/// Self-contained execution plan frozen at Enter/click time.
#[derive(Debug, Clone)]
pub struct ResolvedExecution {
    pub executed_input: String,
    pub target: ResolvedTarget,
}

/// Delta produced by [`execute_resolved`] on a background worker thread.
#[derive(Debug, Clone)]
pub struct ResolvedOutcome {
    pub executed_input: String,
    pub recorded_history: Option<HistoryEntry>,
    pub status: Option<(bool, String)>,
    pub clear_input: bool,
    pub quit: bool,
}

/// Resolve the live [`App`] input and highlighted candidate into a compact
/// [`ResolvedExecution`] cloning at most ONE [`AppCandidateMeta`] and ONE
/// [`AliasDef`].
pub fn resolve_execution(app: &App, platform: Platform) -> ResolvedExecution {
    let executed_input = app.input.clone();
    let trimmed = app.input.trim();
    if trimmed.starts_with('/') {
        return ResolvedExecution {
            executed_input,
            target: ResolvedTarget::Error(format!("unknown command: {trimmed}")),
        };
    }
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let head = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("").trim();

    let head_def = alias::resolve(&app.aliases, head);
    let app_candidate = match head_def {
        Some(def) if exec::uses_native_app(def, platform) && !def.shortcuts.contains_key(rest) => {
            selected_app_meta(app, !rest.is_empty(), platform).map(|meta| (def.name.clone(), meta))
        }
        None => selected_app_meta(app, true, platform)
            .map(|meta| (selected_app_alias_name(app, platform), meta)),
        Some(_) => None,
    };
    if let Some((alias_name, meta)) = app_candidate {
        return ResolvedExecution {
            executed_input,
            target: ResolvedTarget::LaunchApp { alias_name, meta },
        };
    }

    let target = match head_def {
        Some(def) => match shortcut_override(app, def, rest, platform) {
            Some(key) => Ok((def.clone(), key)),
            None => Ok((def.clone(), rest.to_string())),
        },
        None => selected_target(app, platform),
    };
    finish_target_resolution(app, platform, executed_input, target)
}

/// Resolve the currently highlighted candidate directly (mirrors
/// [`crate::run::execute_selected_candidate`] for async GUI `QuickSelect` and
/// row-click dispatches).
pub fn resolve_selected_candidate(app: &App, platform: Platform) -> ResolvedExecution {
    let executed_input = app.input.clone();
    if let Some(meta) = selected_app_meta(app, true, platform) {
        let alias_name = selected_app_alias_name(app, platform);
        return ResolvedExecution {
            executed_input,
            target: ResolvedTarget::LaunchApp { alias_name, meta },
        };
    }
    finish_target_resolution(app, platform, executed_input, selected_target(app, platform))
}

fn finish_target_resolution(
    app: &App,
    platform: Platform,
    executed_input: String,
    target: Result<(AliasDef, String), String>,
) -> ResolvedExecution {
    match target {
        Ok((def, input)) => {
            let matched_app = if exec::uses_native_app(&def, platform) {
                let run_input = exec::resolve_shortcuts_cow(&def, &input);
                let query = run_input.trim();
                if query.contains("://") {
                    None
                } else {
                    find_app_meta(&app.apps, query).cloned()
                }
            } else {
                None
            };
            ResolvedExecution {
                executed_input,
                target: ResolvedTarget::Alias {
                    def,
                    input,
                    matched_app,
                },
            }
        }
        Err(msg) => ResolvedExecution {
            executed_input,
            target: ResolvedTarget::Error(msg),
        },
    }
}

/// Run a [`ResolvedExecution`] off the UI thread, persisting history into
/// `store` at `path` on success and returning a compact [`ResolvedOutcome`].
pub fn execute_resolved(
    resolved: ResolvedExecution,
    mut store: Store,
    platform: Platform,
    path: &Path,
    hooks: &PlatformHooks,
    activation_token: Option<&str>,
) -> ResolvedOutcome {
    let executed_input = resolved.executed_input;
    let (alias_name, input, outcome) = match resolved.target {
        ResolvedTarget::LaunchApp { alias_name, meta } => {
            let outcome = (hooks.launch_app)(&meta, activation_token);
            (alias_name, meta.name, outcome)
        }
        ResolvedTarget::Alias {
            def,
            input,
            matched_app,
        } => {
            let run_input = exec::resolve_shortcuts_cow(&def, &input);
            let native_clip = exec::uses_native_clipboard(&def, platform);
            let payload = clipboard_payload(native_clip, run_input.as_ref());

            let outcome = if native_clip {
                if payload.trim().is_empty() {
                    ExecOutcome::Failure("input required".to_string())
                } else {
                    match (hooks.copy_clipboard)(&payload) {
                        Ok(()) => ExecOutcome::Success("copied".to_string()),
                        Err(e) => ExecOutcome::Failure(e),
                    }
                }
            } else if exec::uses_native_plugin(&def, platform) {
                exec::run_native_plugin_with_clipboard(
                    &def,
                    &payload,
                    platform,
                    hooks.copy_clipboard.as_ref(),
                )
            } else if exec::uses_native_app(&def, platform) && payload.trim().contains("://") {
                (hooks.open_url)(payload.trim())
            } else if exec::uses_native_app(&def, platform) {
                match matched_app.as_ref() {
                    Some(meta) => (hooks.launch_app)(meta, activation_token),
                    None => exec::run_alias(&def, &payload, platform),
                }
            } else {
                exec::run_alias(&def, &payload, platform)
            };
            (def.name, input, outcome)
        }
        ResolvedTarget::Error(msg) => {
            return ResolvedOutcome {
                executed_input,
                recorded_history: None,
                status: Some((false, msg)),
                clear_input: false,
                quit: false,
            };
        }
    };

    match outcome {
        ExecOutcome::Success(msg) => {
            history::record(&mut store, &alias_name, &input, now_secs());
            let recorded_history = store.history.first().cloned();
            let shown = if input.trim().is_empty() {
                alias_name.clone()
            } else {
                input
            };
            let copy_failed = msg.contains("(copy failed:");
            let prefix = format!("{alias_name} ok:");
            let ok_text = if msg.starts_with(&prefix) {
                msg
            } else {
                format!("{alias_name} ok: {shown}")
            };
            let status = match storage::save(path, &store) {
                Ok(()) => (!copy_failed, ok_text),
                Err(e) => (
                    false,
                    format!("{alias_name} ran, but saving history failed: {e}"),
                ),
            };
            ResolvedOutcome {
                executed_input,
                recorded_history,
                status: Some(status),
                clear_input: true,
                quit: !copy_failed,
            }
        }
        ExecOutcome::Started(msg) => ResolvedOutcome {
            executed_input,
            recorded_history: None,
            status: Some((true, format!("{msg} (still running; not recorded)"))),
            clear_input: false,
            quit: true,
        },
        ExecOutcome::Failure(msg) => ResolvedOutcome {
            executed_input,
            recorded_history: None,
            status: Some((false, msg)),
            clear_input: false,
            quit: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::{self, build_app_meta};
    use crate::state;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    #[test]
    fn resolve_and_execute_launches_single_app_without_cloning_all_apps() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("store.json");
        let mut app = state::new(Store::default(), true);
        let mut apps = Vec::new();
        for i in 0..200 {
            apps.push(build_app_meta(
                format!("app-{i}.desktop"),
                format!("App{i}"),
                None,
                Some(format!("/usr/bin/app{i}")),
                None,
                "desktop".to_string(),
                Vec::new(),
                false,
            ));
        }
        apps.push(build_app_meta(
            "firefox.desktop".to_string(),
            "Firefox".to_string(),
            None,
            Some("/usr/bin/firefox".to_string()),
            None,
            "desktop".to_string(),
            Vec::new(),
            false,
        ));
        state::set_apps(&mut app, apps);
        app.input = "firefox".to_string();
        app.caret = app.input.len();

        let launched = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
        let launched_clone = Arc::clone(&launched);
        let mut hooks = hooks::standalone_hooks(Platform::Linux);
        hooks.launch_app = Arc::new(move |meta, tok| {
            launched_clone
                .lock()
                .unwrap()
                .push((meta.id.clone(), tok.map(ToString::to_string)));
            ExecOutcome::Success(format!("launched {}", meta.name))
        });

        let resolved = resolve_execution(&app, Platform::Linux);
        assert!(matches!(resolved.target, ResolvedTarget::LaunchApp { .. }));
        let out = execute_resolved(
            resolved,
            app.store.clone(),
            Platform::Linux,
            &path,
            &hooks,
            Some("tok-1"),
        );
        assert!(out.quit);
        assert!(out.clear_input);
        assert_eq!(out.recorded_history.as_ref().map(|h| h.input()), Some("Firefox".to_string()));
        assert_eq!(
            launched.lock().unwrap().as_slice(),
            &[("firefox.desktop".to_string(), Some("tok-1".to_string()))]
        );
    }

    #[test]
    fn resolve_and_execute_alias_shortcut_preserves_shorthand_history() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("store.json");
        let mut app = state::new(Store::default(), true);
        app.input = "cd aGVsbG8=".to_string();
        app.caret = app.input.len();

        let copied = Arc::new(Mutex::new(Vec::<String>::new()));
        let copied_clone = Arc::clone(&copied);
        let mut hooks = hooks::standalone_hooks(Platform::Linux);
        hooks.copy_clipboard = Arc::new(move |text| {
            copied_clone.lock().unwrap().push(text.to_string());
            Ok(())
        });

        let resolved = resolve_execution(&app, Platform::Linux);
        let out = execute_resolved(resolved, app.store.clone(), Platform::Linux, &path, &hooks, None);
        assert!(out.quit);
        assert!(out.clear_input);
        assert_eq!(copied.lock().unwrap().as_slice(), &["hello".to_string()]);
        assert_eq!(
            out.recorded_history.as_ref().map(|h| h.input()),
            Some("aGVsbG8=".to_string())
        );
    }
}
