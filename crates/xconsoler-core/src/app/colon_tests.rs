//! Colon-command integration tests (`:add`, `:del`, `:arg`, `:unarg`,
//! `:import-chrome`), split out of `crate::app` to respect the 400-line new-file
//! limit.

use super::*;
use crate::alias;
use crate::colon::{self, AliasOp};
use crate::storage::{self, Store};
use tempfile::TempDir;

fn setup() -> (App, TempDir, std::path::PathBuf) {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("store.json");
    (state::new(Store::default(), false), dir, path)
}

fn shown(app: &mut App) {
    app.visibility = Visibility::Shown;
}

fn type_str(app: &mut App, s: &str, path: &Path) {
    for c in s.chars() {
        apply(app, Action::InsertChar(c), Platform::Linux, path);
    }
}

#[test]
fn colon_add_single_command_mirrors_linux_to_macos() {
    let (mut app, _dir, path) = setup();
    shown(&mut app);
    type_str(&mut app, ":add t,tt printf %s {input}", &path);
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
    assert_eq!(app.status, Some((true, "alias added: t (tt)".to_string())));

    let def = app.aliases.iter().find(|d| d.name == "t").unwrap();
    assert_eq!(def.linux.as_deref(), Some("printf %s {input}"));
    assert_eq!(
        def.macos.as_deref(),
        Some("printf %s {input}"),
        "one command serves both platforms"
    );
    // The mirror is persisted, so a reload keeps working on macOS.
    let reloaded = storage::load(&path);
    let def = reloaded.aliases.iter().find(|d| d.name == "t").unwrap();
    assert_eq!(def.macos.as_deref(), Some("printf %s {input}"));

    app.input = "t hi".to_string();
    apply(&mut app, Action::Execute, Platform::Macos, &path);
    assert_eq!(app.status, Some((true, "t ok: hi".to_string())));
}

#[test]
fn colon_add_with_separator_keeps_both_commands() {
    let (mut app, _dir, path) = setup();
    shown(&mut app);
    type_str(&mut app, ":add t printf %s {input} // echo {input}", &path);
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);

    let def = app.aliases.iter().find(|d| d.name == "t").unwrap();
    assert_eq!(def.linux.as_deref(), Some("printf %s {input}"));
    assert_eq!(def.macos.as_deref(), Some("echo {input}"));

    // One-sided aliases still run through the other platform's command.
    type_str(&mut app, ":add m - // printf %s {input}", &path);
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
    let def = app.aliases.iter().find(|d| d.name == "m").unwrap();
    assert_eq!(def.linux, None);
    assert_eq!(def.macos.as_deref(), Some("printf %s {input}"));
    app.input = "m hi".to_string();
    apply(&mut app, Action::Execute, Platform::Linux, &path);
    assert_eq!(app.status, Some((true, "m ok: hi".to_string())));
}

#[test]
fn submit_colon_del_and_errors() {
    let (mut app, _dir, path) = setup();
    shown(&mut app);
    assert_eq!(app.store.aliases, alias::defaults(), "setup is seeded");

    type_str(&mut app, ":add t echo {input}", &path);
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
    assert_eq!(app.store.aliases.len(), 5);

    // unknown command -> usage help, input kept
    type_str(&mut app, ":frobnicate", &path);
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
    let (ok, msg) = app.status.clone().unwrap();
    assert!(ok && msg.contains(":add"));
    assert_eq!(app.input, ":frobnicate");

    // parse error
    app.input = ":add".to_string();
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
    assert!(!app.status.as_ref().unwrap().0);

    // the seeded `br` is an ordinary stored alias: it deletes like any other
    app.input = ":del br".to_string();
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
    assert_eq!(app.status, Some((true, "alias removed: br".to_string())));
    assert!(!app.aliases.iter().any(|d| d.name == "br"), "view follows");
    assert!(
        !storage::load(&path).aliases.iter().any(|d| d.name == "br"),
        "deletion persisted"
    );

    // unknown user alias
    app.input = ":del t".to_string(); // still exists
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
    assert_eq!(app.status, Some((true, "alias removed: t".to_string())));
    assert_eq!(app.store.aliases.len(), 3, "only the other seeds remain");
    assert_eq!(
        app.store
            .aliases
            .iter()
            .map(|d| d.name.as_str())
            .collect::<Vec<_>>(),
        vec!["cd", "app", "pw"]
    );

    app.input = ":del t".to_string();
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
    assert_eq!(app.status, Some((false, "alias not found: t".to_string())));
}

#[test]
fn registered_shortcut_execute_resolves_value_and_records_raw_text() {
    let (mut app, _dir, path) = setup();
    shown(&mut app);
    type_str(&mut app, ":add t printf %s {input}", &path);
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
    type_str(&mut app, ":arg t here cd /tmp", &path);
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
    assert_eq!(
        app.status,
        Some((true, "shortcut added: t here".to_string()))
    );

    app.input = "t here".to_string();
    apply(&mut app, Action::Execute, Platform::Linux, &path);
    assert_eq!(app.status, Some((true, "t ok: here".to_string())));
    assert_eq!(app.store.history.len(), 1);
    assert_eq!(
        app.store.history[0].input(),
        "here",
        "history keeps the raw text, so the shorthand replays"
    );

    type_str(&mut app, ":unarg t here", &path);
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
    assert_eq!(
        app.status,
        Some((true, "shortcut removed: t here".to_string()))
    );
    app.input = "t here".to_string();
    apply(&mut app, Action::Execute, Platform::Linux, &path);
    assert_eq!(app.status, Some((true, "t ok: here".to_string())));
}

#[test]
fn colon_shortcut_resolves_seeded_alias_by_name() {
    let (mut app, _dir, path) = setup();
    shown(&mut app);
    type_str(&mut app, ":arg br gh https://github.com", &path);
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
    assert_eq!(
        app.status,
        Some((true, "shortcut added: br gh".to_string()))
    );
    let def = alias::resolve(&app.aliases, "br").unwrap();
    assert_eq!(
        def.shortcuts.get("gh").map(String::as_str),
        Some("https://github.com")
    );
    assert_eq!(
        def.shortcuts.get("baidu").map(String::as_str),
        Some("https://www.baidu.com"),
        "the seeded shortcuts stay put"
    );
    assert!(def.linux.is_some(), "the seeded command stays put");
    assert_eq!(app.store.aliases.len(), 4, "edited in place, not copied");
    // Re-registering an existing key reports an update, not an add.
    type_str(&mut app, ":arg br gh https://gitlab.com", &path);
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
    assert_eq!(
        app.status,
        Some((true, "shortcut updated: br gh".to_string()))
    );
}

#[test]
fn parse_still_recognizes_ops() {
    assert!(matches!(
        colon::parse("del x").unwrap().unwrap(),
        AliasOp::Remove(_)
    ));
}

/// Minimal Chrome export: two URLs in one folder.
const CHROME_FIXTURE: &str = r#"{"roots": {"bar": {"type": "folder", "children": [
    {"type": "url", "name": "Rust", "url": "https://www.rust-lang.org/"},
    {"type": "url", "name": "Docs", "url": "https://doc.rust-lang.org/"}]}}}"#;

#[test]
fn colon_import_chrome_is_persistent_and_re_runnable() {
    let (mut app, dir, path) = setup();
    shown(&mut app);
    let fixture = dir.path().join("Bookmarks");
    std::fs::write(&fixture, CHROME_FIXTURE).unwrap();

    let _guard = crate::bookmarks::ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let prev = std::env::var_os("XC_CHROME_BOOKMARKS");
    std::env::set_var("XC_CHROME_BOOKMARKS", &fixture);

    type_str(&mut app, ":import-chrome", &path);
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
    let (ok, msg) = app
        .status
        .clone()
        .expect("import reports on the status line");
    assert!(ok, "{msg}");
    assert_eq!(msg, "imported 2 chrome bookmarks into br");
    let br = app.aliases.iter().find(|d| d.name == "br").unwrap();
    assert_eq!(
        br.shortcuts.get("rust").map(String::as_str),
        Some("https://www.rust-lang.org/")
    );
    assert_eq!(
        br.shortcuts.get("docs").map(String::as_str),
        Some("https://doc.rust-lang.org/")
    );
    assert_eq!(
        br.shortcuts.get("baidu").map(String::as_str),
        Some("https://www.baidu.com")
    );
    assert_eq!(
        br.shortcuts.get("gm").map(String::as_str),
        Some("https://mail.google.com")
    );

    let reloaded = storage::load(&path);
    let br = reloaded.aliases.iter().find(|d| d.name == "br").unwrap();
    assert_eq!(br.shortcuts.len(), 4);

    // Second run imports nothing new (no key is ever overwritten).
    app.input = ":import-chrome".to_string();
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
    assert_eq!(
        app.status,
        Some((true, "imported 0 chrome bookmarks into br".to_string()))
    );
    assert_eq!(app.store.aliases.len(), 4, "no duplicate aliases appear");

    // Unknown alias: clear error, nothing imported.
    app.input = ":import-chrome ghost".to_string();
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
    assert_eq!(
        app.status,
        Some((false, "alias not found: ghost".to_string()))
    );

    // A broken override path is reported, not ignored.
    std::env::set_var("XC_CHROME_BOOKMARKS", dir.path().join("missing"));
    app.input = ":import-chrome".to_string();
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);
    let (ok, msg) = app.status.clone().unwrap();
    assert!(!ok);
    assert!(msg.starts_with("cannot read bookmarks"), "{msg}");

    match prev {
        Some(v) => std::env::set_var("XC_CHROME_BOOKMARKS", v),
        None => std::env::remove_var("XC_CHROME_BOOKMARKS"),
    }
}
