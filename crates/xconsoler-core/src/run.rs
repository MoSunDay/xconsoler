//! Enter handling: resolve the input line to `(alias, input)` and run it,
//! recording the outcome on the status line. Split out of [`crate::app`] so
//! the action router stays a thin dispatcher.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::alias::{self, AliasDef};
use crate::exec::{self, ExecOutcome};
use crate::history;
use crate::hooks::{self, AppCandidateMeta, PlatformHooks};
use crate::matcher::Candidate;
use crate::platform::Platform;
use crate::state::{self, App};
use crate::storage;

/// Enter on normal input: resolve an alias or desktop app, run it, record history.
pub fn execute(app: &mut App, platform: Platform, path: &Path) {
    let default_hooks = hooks::standalone_hooks(platform);
    execute_with_hooks(app, platform, path, &default_hooks, None);
}

/// Enter on normal input using caller-supplied [`PlatformHooks`] and an
/// optional Wayland `xdg-activation-v1` token.
pub fn execute_with_hooks(
    app: &mut App,
    platform: Platform,
    path: &Path,
    hooks: &PlatformHooks,
    activation_token: Option<&str>,
) {
    let trimmed = app.input.trim().to_string();
    if trimmed.starts_with('/') {
        return crate::app::submit_slash(app, &trimmed, platform);
    }
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let head = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("").trim().to_string();

    // Direct Candidate::App execution: covers both `<app-alias> <query>`
    // (when `rest` is not a registered shortcut key) and bare application queries,
    // including promoted History rows whose target is an installed app.
    let head_def = alias::resolve(&app.aliases, head).cloned();
    let app_candidate = match &head_def {
        Some(def) if exec::uses_native_app(def, platform) && !def.shortcuts.contains_key(&rest) => {
            selected_app_meta(app, !rest.is_empty(), platform).map(|meta| (def.name.clone(), meta))
        }
        None => selected_app_meta(app, true, platform)
            .map(|meta| (selected_app_alias_name(app, platform), meta)),
        Some(_) => None,
    };
    if let Some((alias_name, meta)) = app_candidate {
        let outcome = (hooks.launch_app)(&meta, activation_token);
        finish_outcome(app, &alias_name, &meta.name, outcome, path);
        return;
    }

    // 1. "<alias> <shortcut>": a resolving head wins; `rest` is the input,
    //    except when the cursor sits on one of that alias's shortcut rows or
    //    a matching history row for a non-empty partial.
    // 2. Otherwise the selected candidate decides (shortcut => its key, mapped
    //    at run time; history => recorded alias + input). Errors surface as a
    //    status line.
    let target: Result<(AliasDef, String), String> = match head_def {
        Some(def) => match shortcut_override(app, &def, &rest, platform) {
            Some(key) => Ok((def, key)),
            None => Ok((def, rest)),
        },
        None => selected_target(app, platform),
    };
    let (def, input) = match target {
        Ok(t) => t,
        Err(msg) => {
            app.status = Some((false, msg));
            return;
        }
    };
    dispatch_resolved_target(app, &def, &input, platform, path, hooks, activation_token);
}

/// Directly execute the currently highlighted candidate (used by `QuickSelect`
/// so pressing `Ctrl+1..9` / `Alt+1..9` always runs the exact displayed row
/// rather than re-interpreting `app.input` as literal text).
pub fn execute_selected_candidate(
    app: &mut App,
    platform: Platform,
    path: &Path,
    hooks: &PlatformHooks,
    activation_token: Option<&str>,
) {
    if let Some(meta) = selected_app_meta(app, true, platform) {
        let alias_name = selected_app_alias_name(app, platform);
        let outcome = (hooks.launch_app)(&meta, activation_token);
        finish_outcome(app, &alias_name, &meta.name, outcome, path);
        return;
    }
    match selected_target(app, platform) {
        Ok((def, input)) => {
            dispatch_resolved_target(app, &def, &input, platform, path, hooks, activation_token)
        }
        Err(msg) => app.status = Some((false, msg)),
    }
}

fn dispatch_resolved_target(
    app: &mut App,
    def: &AliasDef,
    input: &str,
    platform: Platform,
    path: &Path,
    hooks: &PlatformHooks,
    activation_token: Option<&str>,
) {
    // Registered shortcuts (`br baidu`): the command sees the mapped value,
    // while history keeps the raw text so the shorthand stays replayable.
    let run_input = exec::resolve_shortcuts(def, input);
    // A native clipboard alias carries base64: only the text actually
    // published is decoded, while history keeps the input as typed.
    let native_clip = exec::uses_native_clipboard(def, platform);
    let payload = clipboard_payload(native_clip, &run_input);

    let outcome = if native_clip {
        if payload.trim().is_empty() {
            ExecOutcome::Failure("input required".to_string())
        } else {
            match (hooks.copy_clipboard)(&payload) {
                Ok(()) => ExecOutcome::Success("copied".to_string()),
                Err(e) => ExecOutcome::Failure(e),
            }
        }
    } else if exec::uses_native_plugin(def, platform) {
        exec::run_native_plugin_with_clipboard(
            def,
            &payload,
            platform,
            hooks.copy_clipboard.as_ref(),
        )
    } else if exec::uses_native_app(def, platform) && payload.trim().contains("://") {
        (hooks.open_url)(payload.trim())
    } else if exec::uses_native_app(def, platform) {
        let query = payload.trim();
        let matched = find_app_meta(&app.apps, query);
        match matched {
            Some(meta) => (hooks.launch_app)(meta, activation_token),
            None => exec::run_alias(def, &payload, platform),
        }
    } else {
        exec::run_alias(def, &payload, platform)
    };
    finish_outcome(app, &def.name, input, outcome, path);
}

fn finish_outcome(app: &mut App, alias_name: &str, input: &str, outcome: ExecOutcome, path: &Path) {
    match outcome {
        ExecOutcome::Success(msg) => {
            history::record(&mut app.store, alias_name, input, now_secs());
            let shown = if input.trim().is_empty() {
                alias_name.to_string()
            } else {
                input.to_string()
            };
            let copy_failed = msg.contains("(copy failed:");
            let prefix = format!("{alias_name} ok:");
            let ok_text = if msg.starts_with(&prefix) {
                msg
            } else {
                format!("{alias_name} ok: {shown}")
            };
            crate::app::set_input(app, String::new());
            app.status = Some(match storage::save(path, &app.store) {
                Ok(()) => (!copy_failed, ok_text),
                Err(e) => (
                    false,
                    format!("{alias_name} ran, but saving history failed: {e}"),
                ),
            });
            // Keep the bar open when a generated password failed to copy to
            // clipboard so the user can still read it on the status line.
            app.quit = !copy_failed;
        }
        ExecOutcome::Started(msg) => {
            app.status = Some((true, format!("{msg} (still running; not recorded)")));
            app.quit = true;
        }
        ExecOutcome::Failure(msg) => {
            app.status = Some((false, msg));
        }
    }
}

fn eq_ci(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        return a.eq_ignore_ascii_case(b);
    }
    a.chars()
        .flat_map(char::to_lowercase)
        .eq(b.chars().flat_map(char::to_lowercase))
}

pub(crate) fn find_app_meta<'a>(apps: &'a [AppCandidateMeta], query: &str) -> Option<&'a AppCandidateMeta> {
    apps.iter().find(|meta| {
        eq_ci(&meta.name, query)
            || eq_ci(&meta.id, query)
            || meta.exec_hint.as_deref().is_some_and(|e| {
                eq_ci(e, query)
                    || hooks::exec_basename(e)
                        .as_deref()
                        .is_some_and(|b| eq_ci(b, query))
            })
    })
}

/// Resolve the highlighted `Candidate::App` (or an app-alias `Candidate::History`
/// when `allow_history_app` is true) back to its cached [`AppCandidateMeta`].
pub(crate) fn selected_app_meta(
    app: &App,
    allow_history_app: bool,
    platform: Platform,
) -> Option<AppCandidateMeta> {
    match state::selected(app)? {
        Candidate::App { id, source, .. } => app
            .apps
            .iter()
            .find(|m| m.id == id && m.source == source)
            .or_else(|| app.apps.iter().find(|m| m.id == id))
            .cloned(),
        Candidate::History { idx } if allow_history_app => {
            let entry = app.store.history.get(idx)?;
            let def = alias::resolve(&app.aliases, &entry.alias)?;
            if !exec::uses_native_app(def, platform) {
                return None;
            }
            let raw = entry.input();
            let resolved = exec::resolve_shortcuts(def, &raw);
            if resolved.trim().contains("://") {
                return None;
            }
            find_app_meta(&app.apps, resolved.trim()).cloned()
        }
        _ => None,
    }
}

pub(crate) fn selected_app_alias_name(app: &App, platform: Platform) -> String {
    match state::selected(app) {
        Some(Candidate::History { idx }) => app
            .store
            .history
            .get(idx)
            .map(|e| e.alias.clone())
            .unwrap_or_else(|| default_app_alias_name(app, platform)),
        _ => default_app_alias_name(app, platform),
    }
}

pub(crate) fn default_app_alias_name(app: &App, platform: Platform) -> String {
    app.aliases
        .iter()
        .find(|d| exec::uses_native_app(d, platform))
        .map(|d| d.name.clone())
        .unwrap_or_else(|| "app".to_string())
}

/// Head resolved but `rest` is not an exact key: the highlighted shortcut row
/// (or matching history row for a non-empty partial) decides, so Up/Down + Enter
/// works for the `br b` picker flow even after history deduplicates the shortcut.
pub(crate) fn shortcut_override(
    app: &App,
    def: &AliasDef,
    rest: &str,
    platform: Platform,
) -> Option<String> {
    let trimmed = rest.trim();
    if def.shortcuts.contains_key(trimmed) {
        return None;
    }
    match state::selected(app) {
        Some(Candidate::Shortcut { alias, key }) if alias.eq_ignore_ascii_case(&def.name) => {
            Some(key)
        }
        Some(Candidate::History { idx }) if !trimmed.is_empty() => {
            let entry = app.store.history.get(idx)?;
            if !entry.alias.eq_ignore_ascii_case(&def.name) {
                return None;
            }
            let input = entry.input();
            if def.shortcuts.contains_key(input.trim()) || exec::uses_native_app(def, platform) {
                Some(input)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Target resolution via the selected candidate. `Err` carries the message
/// for the status line (no match / dangling alias name).
pub(crate) fn selected_target(app: &App, platform: Platform) -> Result<(AliasDef, String), String> {
    match state::selected(app) {
        // The shortcut KEY travels on as the input (mirroring
        // `shortcut_override`), so `exec::resolve_shortcuts` maps it and
        // history keeps the replayable shorthand (`br baidu`, not a URL).
        Some(Candidate::Shortcut { alias, key }) => match alias::resolve(&app.aliases, &alias) {
            Some(def) if def.shortcuts.contains_key(&key) => Ok((def.clone(), key)),
            Some(_) => Err(format!("shortcut not found: {key}")),
            None => Err(format!("alias not found: {alias}")),
        },
        Some(Candidate::History { idx }) => match app.store.history.get(idx) {
            Some(entry) => {
                let input = entry.input();
                match alias::resolve(&app.aliases, &entry.alias) {
                    Some(def) => Ok((def.clone(), input)),
                    None => Err(format!("alias not found: {}", entry.alias)),
                }
            }
            None => Err("no match".to_string()),
        },
        Some(Candidate::App { name, .. }) => {
            let app_alias = default_app_alias_name(app, platform);
            match alias::resolve(&app.aliases, &app_alias) {
                Some(def) => Ok((def.clone(), name)),
                None => Err("no match".to_string()),
            }
        }
        None => Err("no match".to_string()),
    }
}

/// Text a run publishes to the native clipboard backend.
///
/// Native clipboard aliases (`cd`) are handed base64: the clipboard gets the
/// decoded text, while the input itself -- the base64 the user typed, or the
/// entry a replay picked -- is what the history records, so the stored form
/// stays base64 and a replay decodes it again the same way. `decode_b64`
/// returns invalid base64 (ordinary plain text) unchanged, so `cd hello`
/// keeps working. Every other alias publishes its resolved input verbatim.
pub(crate) fn clipboard_payload(native: bool, run_input: &str) -> String {
    if native {
        storage::decode_b64(run_input)
    } else {
        run_input.to_string()
    }
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Action;
    use crate::app::apply;
    use crate::state::Visibility;
    use crate::storage::Store;
    use tempfile::TempDir;

    fn setup() -> (App, TempDir, std::path::PathBuf) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("store.json");
        (state::new(Store::default(), false), dir, path)
    }

    /// Force the shown state directly (apps start shown; the old helper
    /// toggled from the old hidden start).
    fn shown(app: &mut App) {
        app.visibility = Visibility::Shown;
    }

    fn type_str(app: &mut App, s: &str, path: &Path) {
        for c in s.chars() {
            apply(app, Action::InsertChar(c), Platform::Linux, path);
        }
    }

    #[test]
    fn successful_execute_records_history_and_quits_in_both_modes() {
        for summon in [false, true] {
            let (mut app, _dir, path) = setup();
            shown(&mut app);
            app.summon = summon;
            type_str(&mut app, ":add t,tt printf %s {input}", &path);
            apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
            assert!(!app.quit, "colon commands keep the bar open");

            type_str(&mut app, "t hello", &path);
            apply(&mut app, Action::Execute, Platform::Linux, &path);
            assert!(app.quit, "execute dismisses the bar (summon={summon})");
            assert_eq!(app.store.history.len(), 1);
        }
    }

    #[test]
    fn a_failed_execute_keeps_the_bar_open_without_history() {
        let (mut app, _dir, path) = setup();
        shown(&mut app);
        type_str(&mut app, ":add t,tt printf %s {input}", &path);
        apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
        app.input = "t ".to_string();
        apply(&mut app, Action::Execute, Platform::Linux, &path);
        assert!(!app.quit, "failure keeps the bar open for a retry");
        assert!(app.store.history.is_empty());
    }

    #[test]
    fn execute_via_add_records_history_and_saves_b64() {
        let (mut app, _dir, path) = setup();
        shown(&mut app);
        type_str(
            &mut app,
            ":add t,tt printf %s {input} // printf %s {input}",
            &path,
        );
        apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
        assert_eq!(app.status, Some((true, "alias added: t (tt)".to_string())));
        assert!(app.input.is_empty());
        assert_eq!(app.aliases.iter().filter(|d| d.name == "t").count(), 1);

        app.input = "t hello".to_string();
        apply(&mut app, Action::Execute, Platform::Linux, &path);
        assert_eq!(app.status, Some((true, "t ok: hello".to_string())));
        assert_eq!(app.store.history.len(), 1);
        assert!(app.input.is_empty());
        assert_eq!(app.store.history[0].alias, "t");

        let reloaded = storage::load(&path);
        assert_eq!(reloaded.history.len(), 1);
        assert_eq!(reloaded.history[0].input(), "hello");
        assert_ne!(reloaded.history[0].input_b64, "hello"); // stored base64
        assert_eq!(
            reloaded.aliases.len(),
            5,
            "br, cd, app, pw and t round-trip"
        );
        let t = reloaded.aliases.iter().find(|d| d.name == "t").unwrap();
        assert_eq!(t.triggers, vec!["tt".to_string()]);
    }

    /// The highlighted shortcut row runs for a typed `<alias> <partial>`,
    /// never the literal partial. History outranks those shortcut rows, so a
    /// partial that also matches a recorded run puts that run on row 0.
    #[test]
    fn highlighted_shortcut_row_runs_for_a_typed_partial() {
        let (mut app, _dir, path) = setup();
        shown(&mut app);
        type_str(&mut app, ":add t,tt printf %s {input}", &path);
        apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
        type_str(&mut app, ":arg t baidu https://example.com/b", &path);
        apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
        type_str(&mut app, ":arg t bing https://example.com/i", &path);
        apply(&mut app, Action::SubmitColon, Platform::Linux, &path);

        // "t b" lists both shortcuts: Enter runs the highlighted one, not
        // the literal partial.
        app.input = "t b".to_string();
        app.cursor = 0;
        apply(&mut app, Action::Execute, Platform::Linux, &path);
        assert_eq!(app.status, Some((true, "t ok: baidu".to_string())));
        // History keeps the raw key so the shorthand stays replayable.
        assert_eq!(app.store.history[0].input(), "baidu");

        // Retyping the partial now also matches the run just recorded.
        // History outranks the alias-scoped shortcut rows, and the `baidu`
        // key row resolves to the same target as that run - it deduplicates
        // away, so one move down reaches `bing`.
        app.input = "t b".to_string();
        assert_eq!(
            state::candidates(&app),
            vec![
                Candidate::History { idx: 0 },
                Candidate::Shortcut {
                    alias: "t".to_string(),
                    key: "bing".to_string()
                },
            ],
            "history first; the duplicate key row is gone"
        );
        apply(&mut app, Action::MoveDown, Platform::Linux, &path);
        apply(&mut app, Action::Execute, Platform::Linux, &path);
        assert_eq!(app.status, Some((true, "t ok: bing".to_string())));
    }

    #[test]
    fn selected_shortcut_row_records_the_key_not_the_value() {
        let (mut app, _dir, path) = setup();
        shown(&mut app);
        type_str(&mut app, ":add t,tt printf %s {input}", &path);
        apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
        type_str(&mut app, ":arg t baidu https://example.com/b", &path);
        apply(&mut app, Action::SubmitColon, Platform::Linux, &path);

        // "baidu" does not resolve as a head (it is a shortcut key, not a
        // trigger): the highlighted row decides and runs the mapped value...
        app.input = "baidu".to_string();
        app.cursor = 0;
        apply(&mut app, Action::Execute, Platform::Linux, &path);
        assert_eq!(app.status, Some((true, "t ok: baidu".to_string())));
        // ...while history keeps the shorthand, exactly like the
        // resolving-head picker path.
        assert_eq!(app.store.history[0].input(), "baidu");
    }

    #[test]
    fn an_exactly_typed_shortcut_key_keeps_its_own_meaning() {
        let (mut app, _dir, path) = setup();
        shown(&mut app);
        type_str(&mut app, ":add t,tt printf %s {input}", &path);
        apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
        type_str(&mut app, ":arg t baidu https://example.com/b", &path);
        apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
        type_str(&mut app, ":arg t bing https://example.com/i", &path);
        apply(&mut app, Action::SubmitColon, Platform::Linux, &path);

        app.input = "t baidu".to_string();
        let def = alias::resolve(&app.aliases, "t").expect("t resolves");
        // A cursor parked on another row must not change what `t baidu` does.
        app.cursor = 1;
        assert_eq!(shortcut_override(&app, def, "baidu", Platform::Linux), None);
        apply(&mut app, Action::Execute, Platform::Linux, &path);
        assert_eq!(app.status, Some((true, "t ok: baidu".to_string())));
    }

    #[test]
    fn a_failed_history_save_is_reported() {
        let (mut app, dir, _good) = setup();
        shown(&mut app);
        // A path whose parent is a plain file: `storage::save` cannot write.
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let bad = blocker.join("store.json");
        type_str(&mut app, ":add t,tt printf %s {input}", &bad);
        apply(&mut app, Action::SubmitColon, Platform::Linux, &bad);
        app.input = "t hello".to_string();
        apply(&mut app, Action::Execute, Platform::Linux, &bad);
        let (ok, msg) = app.status.clone().expect("a status line");
        assert!(!ok, "the run succeeded but the save failed");
        assert!(msg.contains("saving history failed"), "got {msg}");
    }

    #[test]
    fn execute_without_match_reports_error() {
        let (mut app, _dir, path) = setup();
        shown(&mut app);
        app.aliases.clear();
        apply(&mut app, Action::Execute, Platform::Linux, &path);
        assert_eq!(app.status, Some((false, "no match".to_string())));
    }

    #[test]
    fn execute_failure_keeps_input() {
        let (mut app, _dir, path) = setup();
        shown(&mut app);
        type_str(&mut app, ":add t printf %s {input}", &path);
        apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
        app.input = "t".to_string(); // head resolves, empty {input}
        apply(&mut app, Action::Execute, Platform::Linux, &path);
        assert_eq!(app.status, Some((false, "input required".to_string())));
        assert_eq!(app.input, "t");
        assert!(app.store.history.is_empty());
    }

    #[test]
    fn a_command_that_fails_records_no_history() {
        let (mut app, _dir, path) = setup();
        shown(&mut app);
        type_str(&mut app, ":add bad false", &path);
        apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
        app.input = "bad".to_string();
        apply(&mut app, Action::Execute, Platform::Linux, &path);
        assert!(
            matches!(app.status, Some((false, _))),
            "status: {:?}",
            app.status
        );
        assert!(
            app.store.history.is_empty(),
            "a failed run must not enter history: {:?}",
            app.store.history
        );
    }

    #[test]
    fn a_backgrounded_launch_that_never_started_records_no_history() {
        let (mut app, _dir, path) = setup();
        shown(&mut app);
        type_str(
            &mut app,
            ":add bg nosuchbin_xconsoler_probe >/dev/null 2>&1 &",
            &path,
        );
        apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
        app.input = "bg".to_string();
        apply(&mut app, Action::Execute, Platform::Linux, &path);
        assert!(
            matches!(app.status, Some((false, _))),
            "a launch that never started must be judged a failure: {:?}",
            app.status
        );
        assert!(
            app.store.history.is_empty(),
            "status: {:?} history: {:?}",
            app.status,
            app.store.history
        );
        // The failure branch only sets the status, so the input survives for
        // a retry.
        assert_eq!(app.input, "bg", "input kept for retry: {:?}", app.input);
    }

    #[test]
    fn a_backgrounded_launch_that_never_proves_success_records_no_history() {
        let (mut app, _dir, path) = setup();
        shown(&mut app);
        type_str(&mut app, ":add bg sleep 3 >/dev/null 2>&1 &", &path);
        apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
        app.input = "bg".to_string();
        apply(&mut app, Action::Execute, Platform::Linux, &path);
        assert!(
            matches!(&app.status, Some((true, msg)) if msg.contains("not recorded")),
            "status: {:?}",
            app.status
        );
        assert!(
            app.store.history.is_empty(),
            "an unproven launch must not enter history: {:?}",
            app.store.history
        );
        // The command was handed off, so the bar closes even though the run
        // did not prove itself and therefore left no history entry.
        assert!(app.quit, "a started launch dismisses the bar");
    }

    #[test]
    fn clipboard_payload_decodes_native_input_once() {
        // A native clipboard alias carries base64: the clipboard gets the
        // decoded text...
        assert_eq!(clipboard_payload(true, "aGVsbG8="), "hello");
        // ...while invalid base64 (ordinary plain text) falls back to itself.
        assert_eq!(clipboard_payload(true, "hello world"), "hello world");
        // A replay re-decodes the recorded input, so any valid base64 decodes.
        assert_eq!(clipboard_payload(true, "TWFu"), "Man");
    }

    #[test]
    fn clipboard_payload_leaves_other_aliases_untouched() {
        assert_eq!(
            clipboard_payload(false, "https://example.com"),
            "https://example.com"
        );
    }

    #[test]
    fn app_input_is_never_base64_decoded() {
        // `app` uses the `@native app` backend, not the clipboard one, so even
        // an application name that happens to be valid base64 reaches the
        // launcher verbatim (the decode would silently rename the target).
        let def = crate::launch::default_def();
        for platform in [Platform::Linux, Platform::Macos] {
            let native_clipboard = exec::uses_native_clipboard(&def, platform);
            assert!(!native_clipboard, "app is not the clipboard backend");
            assert_eq!(clipboard_payload(native_clipboard, "aGVsbG8="), "aGVsbG8=");
        }
    }

    #[test]
    fn execute_with_hooks_launches_app_candidate_with_token_and_records_history() {
        use std::sync::{Arc, Mutex};

        let (mut app, _dir, path) = setup();
        shown(&mut app);
        let launched = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
        let launched_ref = launched.clone();
        let hooks = PlatformHooks {
            list_apps: Arc::new(|| {
                vec![hooks::build_app_meta(
                    "wechat".to_string(),
                    "微信".to_string(),
                    Some("即时通讯".to_string()),
                    Some("wechat".to_string()),
                    None,
                    "/usr/share/applications/wechat.desktop".to_string(),
                    vec![],
                    false,
                )]
            }),
            launch_app: Arc::new(move |meta, tok| {
                launched_ref
                    .lock()
                    .unwrap()
                    .push((meta.id.clone(), tok.map(str::to_string)));
                ExecOutcome::Success(meta.name.clone())
            }),
            open_url: Arc::new(|u| ExecOutcome::Success(u.to_string())),
            copy_clipboard: Arc::new(|_| Ok(())),
        };
        state::refresh_apps(&mut app, &hooks);

        // Bare pinyin query `wx` matches 微信 and launches via injected hook.
        app.input = "wx".to_string();
        execute_with_hooks(&mut app, Platform::Linux, &path, &hooks, Some("tok-123"));
        assert!(app.quit);
        assert_eq!(app.status, Some((true, "app ok: 微信".to_string())));
        assert_eq!(app.store.history.len(), 1);
        assert_eq!(app.store.history[0].alias, "app");
        assert_eq!(app.store.history[0].input(), "微信");
        assert_eq!(
            launched.lock().unwrap().as_slice(),
            &[("wechat".to_string(), Some("tok-123".to_string()))]
        );
    }
}
