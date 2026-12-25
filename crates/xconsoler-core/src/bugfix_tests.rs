//! Regression tests for `xconsoler-core` bug fixes (TODO 01-2).

use std::sync::{Arc, Mutex};
use tempfile::TempDir;

use crate::action::{self, Action};
use crate::app;
use crate::colon::{self, AliasOp};
use crate::exec::{self, ExecOutcome};
use crate::hooks::{self, PlatformHooks};
use crate::input::{key_press, KeyCode, KeyMods};
use crate::keyspec;
use crate::matcher_app;
use crate::platform::Platform;
use crate::run;
use crate::settings;
use crate::state;
use crate::storage::{self, Store};

#[test]
fn promoted_history_row_executes_shortcut_on_second_partial_run() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("store.json");
    let mut app_st = state::new(Store::default(), false);
    app_st.input = ":add t printf %s {input}".to_string();
    app::apply(&mut app_st, Action::SubmitColon, Platform::Linux, &path);
    app_st.input = ":arg t baidu https://example.com/b".to_string();
    app::apply(&mut app_st, Action::SubmitColon, Platform::Linux, &path);

    // First run records History(t, baidu).
    app_st.input = "t b".to_string();
    app::apply(&mut app_st, Action::Execute, Platform::Linux, &path);
    assert_eq!(app_st.status, Some((true, "t ok: baidu".to_string())));

    // Second run: Row 0 is now History(t, baidu); Enter must still run baidu, not literal "b".
    app_st.quit = false;
    app_st.input = "t b".to_string();
    app_st.cursor = 0;
    app::apply(&mut app_st, Action::Execute, Platform::Linux, &path);
    assert_eq!(app_st.status, Some((true, "t ok: baidu".to_string())));
}

#[test]
fn pw_preserves_generated_password_and_surfaces_clipboard_copy_failure() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("store.json");
    let mut app_st = state::new(Store::default(), false);
    let copied = Arc::new(Mutex::new(Vec::<String>::new()));
    let copied_ref = copied.clone();
    let ok_hooks = PlatformHooks {
        list_apps: Arc::new(Vec::new),
        launch_app: Arc::new(|_, _| ExecOutcome::Failure("unused".into())),
        open_url: Arc::new(|_| ExecOutcome::Failure("unused".into())),
        copy_clipboard: Arc::new(move |s| {
            copied_ref.lock().unwrap().push(s.to_string());
            Ok(())
        }),
    };
    app_st.input = "pw s".to_string();
    run::execute_with_hooks(&mut app_st, Platform::Linux, &path, &ok_hooks, None);
    let (ok, msg) = app_st.status.clone().unwrap();
    assert!(ok && msg.contains("(copied)"), "got {msg}");
    assert_eq!(copied.lock().unwrap().len(), 1);
    assert!(msg.contains(&copied.lock().unwrap()[0]));

    // Failing clipboard hook must keep bar open and show failure + password.
    let fail_hooks = PlatformHooks {
        copy_clipboard: Arc::new(|_| Err("no display".into())),
        ..ok_hooks
    };
    app_st.quit = false;
    app_st.input = "pw s".to_string();
    run::execute_with_hooks(&mut app_st, Platform::Linux, &path, &fail_hooks, None);
    let (ok, msg) = app_st.status.clone().unwrap();
    assert!(!ok && msg.contains("copy failed: no display"), "got {msg}");
    assert!(!app_st.quit, "bar stays open so user can copy generated password");
}

#[test]
fn colon_arg_handles_multibyte_utf8_whitespace() {
    let parsed = colon::parse("arg\u{3000}br baidu https://example.com").unwrap();
    assert_eq!(
        parsed,
        Some(AliasOp::SetShortcut {
            name: "br".into(),
            key: "baidu".into(),
            value: "https://example.com".into()
        })
    );
}

#[test]
fn rdns_noise_segments_do_not_false_match_unrelated_queries() {
    let meta = hooks::build_app_meta(
        "org.gnome.Nautilus".into(),
        "Files".into(),
        None,
        Some("env GTK_IM_MODULE=fcitx \"/opt/My App/nautilus\" \"%U\"".into()),
        None,
        "/usr/share/applications/org.gnome.Nautilus.desktop".into(),
        vec![],
        false,
    );
    assert!(meta.keys.contains(&"nautilus".to_string()));
    assert!(!meta.keys.contains(&"env".to_string()));
    assert_eq!(matcher_app::score_app(&meta, "organize"), 0);
}

#[test]
fn settings_pointer_guards_active_form_and_modifiers_respect_super() {
    let store = Store::default();
    let st = settings::new_for(Platform::Linux);
    let opened = settings::open_new_alias(&st);
    assert!(opened.form.is_some());
    // Clicking another action while form is active must not clobber the form.
    let kept = settings::open_edit_row(&opened, &store, 0);
    assert_eq!(kept.form, opened.form);

    let app_st = state::new(store, false);
    assert_eq!(
        action::on_key(&app_st, key_press(KeyCode::Char('a'), KeyMods::SUPER)),
        Action::Nop
    );
    assert_eq!(
        action::on_key(&app_st, key_press(KeyCode::Backspace, KeyMods::SHIFT)),
        Action::Backspace
    );
    assert!(!keyspec::matches(
        &keyspec::DEFAULT,
        &key_press(KeyCode::Char('d'), KeyMods::ALT | KeyMods::SUPER)
    ));
}

#[test]
fn corrupt_non_utf8_store_is_backed_up_not_silently_dropped() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("store.json");
    std::fs::write(&path, [0xffu8, 0xfe, 0x00, 0x80]).unwrap();
    let loaded = storage::load(&path);
    assert!(loaded.load_notice.is_some());
    assert!(dir.path().join("store.json.corrupt").exists());
}

#[test]
fn large_stdin_does_not_deadlock_cat() {
    let def = crate::alias::AliasDef {
        name: "pipe".into(),
        triggers: vec![],
        linux: Some("cat @stdin".into()),
        macos: Some("cat @stdin".into()),
        shortcuts: Default::default(),
    };
    let big = "x".repeat(256 * 1024);
    assert!(matches!(
        exec::run_alias(&def, &big, Platform::Linux),
        ExecOutcome::Success(_)
    ));
}

#[test]
fn candidate_cache_invalidates_on_same_len_alias_and_app_mutations() {
    let mut store = Store::default();
    for i in 0..20 {
        store
            .history
            .push(storage::HistoryEntry::new("br", &format!("site{i:02}"), i));
    }
    let mut app_st = state::new(store, false);
    app_st.input = "br site".to_string();
    let before = state::candidates(&app_st);
    assert!(!before.is_empty());

    // Mutate a history entry in place keeping identical length.
    app_st.store.history[0] = storage::HistoryEntry::new("br", "zzzz00", 0);
    let after = state::candidates(&app_st);
    assert_ne!(before, after, "same-len history mutation must bust CAND_CACHE");

    // Mutate an app in place keeping same count & first id length.
    let mut apps = Vec::new();
    for i in 0..20 {
        apps.push(hooks::build_app_meta(
            format!("app{i:02}"),
            format!("App{i:02}"),
            None,
            None,
            None,
            format!("/usr/share/applications/app{i:02}.desktop"),
            vec![],
            false,
        ));
    }
    state::set_apps(&mut app_st, apps);
    app_st.input = "qqqq".to_string();
    assert!(state::candidates(&app_st).is_empty());
    app_st.apps[5] = hooks::build_app_meta(
        "qqqq5".into(),
        "Qqqq5".into(),
        None,
        None,
        None,
        "/usr/share/applications/qqqq5.desktop".into(),
        vec![],
        false,
    );
    assert!(
        !state::candidates(&app_st).is_empty(),
        "in-place app mutation must bust CAND_CACHE"
    );
}

#[test]
fn exec_basename_honors_mid_string_quotes() {
    assert_eq!(
        hooks::exec_basename(r#"env FOO="a b" "/opt/My App/mytool" --flag"#).as_deref(),
        Some("mytool")
    );
}

#[test]
fn rdns_four_letter_noise_and_manual_app_meta_score_correctly() {
    // Even if a legacy cache carries rDNS noise segments (`github`/`freedesktop`),
    // `tb.starts_with(kb)` must still ignore them regardless of length >= 4.
    let noise_meta = hooks::AppCandidateMeta {
        id: "org.freedesktop.github.Widget".into(),
        name: "Widget".into(),
        generic_name: None,
        exec_hint: None,
        icon_name: None,
        source: "/usr/share/applications/org.freedesktop.github.Widget.desktop".into(),
        keywords: vec![],
        keys: vec!["freedesktop".into(), "github".into(), "widget".into()],
        pinyin_initials: vec![],
        no_display: false,
    };
    assert_eq!(matcher_app::score_app(&noise_meta, "githubdesktop"), 0);
    assert_eq!(matcher_app::score_app(&noise_meta, "freedesktopfoo"), 0);

    // Manually built AppCandidateMeta with empty keys (ASCII name) and separate pinyin_initials.
    let manual = hooks::AppCandidateMeta {
        id: "manual".into(),
        name: "Firefox".into(),
        generic_name: None,
        exec_hint: None,
        icon_name: None,
        source: "/tmp/manual.desktop".into(),
        keywords: vec![],
        keys: vec![],
        pinyin_initials: vec!["hl".into()],
        no_display: false,
    };
    assert!(matcher_app::score_app(&manual, "fire") >= 3);
    assert_eq!(matcher_app::score_app(&manual, "hl"), 4);
}

#[test]
fn fuzzy_unicode_case_folding_matches_non_ascii_letters() {
    assert!(crate::fuzzy::is_subsequence("ü", "Über"));
    assert!(crate::fuzzy::score("ü", "Über").is_some());
    assert!(crate::fuzzy::is_subsequence("ж", "Жизнь"));
    assert!(crate::fuzzy::score("ж", "Жизнь").is_some());
}

#[test]
fn colon_add_respects_explicit_dash_and_preserves_shortcuts() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("store.json");
    let mut app_st = state::new(Store::default(), false);
    app_st.input = ":add onlylin echo {input} // -".to_string();
    app::apply(&mut app_st, Action::SubmitColon, Platform::Linux, &path);
    let def = crate::alias::resolve(&app_st.store.aliases, "onlylin").unwrap();
    assert_eq!(def.linux.as_deref(), Some("echo {input}"));
    assert_eq!(def.macos, None, "explicit `// -` must leave macos as None");

    // Add a shortcut then update the alias definition via :add; shortcuts must survive.
    app_st.input = ":arg onlylin k https://example.com".to_string();
    app::apply(&mut app_st, Action::SubmitColon, Platform::Linux, &path);
    app_st.input = ":add onlylin,ol,OL printf %s {input} // -".to_string();
    app::apply(&mut app_st, Action::SubmitColon, Platform::Linux, &path);
    let def = crate::alias::resolve(&app_st.store.aliases, "onlylin").unwrap();
    assert_eq!(def.shortcuts.get("k").map(String::as_str), Some("https://example.com"));
    assert_eq!(def.triggers, vec!["ol".to_string()]);
}

#[test]
fn recent_history_dedup_does_not_underfill_limit() {
    let store = Store {
        history: vec![
            storage::HistoryEntry::new("br", "https://a.example", 5),
            storage::HistoryEntry::new("br", "https://a.example", 4),
            storage::HistoryEntry::new("br", "https://b.example", 3),
            storage::HistoryEntry::new("br", "https://c.example", 2),
        ],
        ..Store::default()
    };
    let cands = crate::matcher::ranked_candidates_with_apps(&store, &store.aliases, &[], "", 3);
    assert_eq!(cands.len(), 3, "dedup must pull further history entries to fill limit");
}

#[test]
fn read_only_store_does_not_claim_newer_version() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("store.json");
    let store = Store {
        read_only: true,
        ..Store::default()
    };
    let err = storage::save(&path, &store).unwrap_err().to_string();
    assert!(err.contains("read-only"), "got: {err}");
    assert!(!err.contains("newer xconsoler"), "got: {err}");
}

#[test]
fn settings_form_rejects_self_or_duplicate_triggers() {
    let store = Store::default();
    let mut st = settings::new_for(Platform::Linux);
    st = settings::open_new_alias(&st);
    for ch in "myalias".chars() {
        let (next, _, _) =
            settings::handle_key(&st, &store, key_press(KeyCode::Char(ch), KeyMods::NONE));
        st = next;
    }
    let (next, _, _) = settings::handle_key(&st, &store, key_press(KeyCode::Enter, KeyMods::NONE));
    st = next;
    for ch in "myalias".chars() {
        let (next, _, _) =
            settings::handle_key(&st, &store, key_press(KeyCode::Char(ch), KeyMods::NONE));
        st = next;
    }
    let (next, _, _) = settings::handle_key(&st, &store, key_press(KeyCode::Enter, KeyMods::NONE));
    assert!(next.form.as_ref().unwrap().error.is_some());
}

#[test]
fn ipc_read_request_rejects_unterminated_oversized_line() {
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    let (mut tx, mut rx) = UnixStream::pair().unwrap();
    let oversized = format!("XC1\ttoggle\t{}", "a".repeat(2048));
    let _ = tx.write_all(oversized.as_bytes());
    let _ = tx.shutdown(std::net::Shutdown::Write);
    assert!(crate::ipc::read_request(&mut rx).is_err());
}
