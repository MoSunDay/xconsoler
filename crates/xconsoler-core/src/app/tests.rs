//! Core apply/palette/selection/settings tests split out of `crate::app` so
//! every file stays well within the 400-line new-file budget.

use super::*;
use crate::history;
use crate::input::{key_press, KeyCode, KeyMods};
use crate::storage::{self, Store};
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
fn repeat_execution_dedupes_history() {
    let (mut app, _dir, path) = setup();
    shown(&mut app);
    type_str(&mut app, ":add t printf %s {input}", &path);
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);

    for _ in 0..2 {
        app.input = "t hello".to_string();
        apply(&mut app, Action::Execute, Platform::Linux, &path);
    }
    assert!(app.status.as_ref().unwrap().0);
    assert_eq!(app.store.history.len(), 1);
}

#[test]
fn selected_history_candidate_reuses_recorded_pair() {
    let (mut app, _dir, path) = setup();
    shown(&mut app);
    type_str(&mut app, ":add t printf %s {input}", &path);
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);

    app.input = "t a".to_string();
    apply(&mut app, Action::Execute, Platform::Linux, &path);
    app.input = "t b".to_string();
    apply(&mut app, Action::Execute, Platform::Linux, &path);
    assert_eq!(app.store.history.len(), 2);

    // Empty input => history-first list; cursor 1 is the older "a".
    app.input = String::new();
    app.cursor = 1;
    apply(&mut app, Action::Execute, Platform::Linux, &path);
    assert_eq!(app.store.history.len(), 2);
    assert_eq!(app.store.history[0].alias, "t");
    assert_eq!(app.store.history[0].input(), "a"); // moved to head
}

#[test]
fn move_sel_clamps_to_candidate_list() {
    let (mut app, _dir, path) = setup();
    shown(&mut app);
    // empty input lists recent history only: seed two rows to move over
    history::record(&mut app.store, "br", "baidu", 1);
    history::record(&mut app.store, "br", "gm", 2);
    apply(&mut app, Action::MoveDown, Platform::Linux, &path);
    assert_eq!(app.cursor, 1);
    apply(&mut app, Action::MoveDown, Platform::Linux, &path);
    apply(&mut app, Action::MoveDown, Platform::Linux, &path);
    assert_eq!(app.cursor, 1); // clamped at bottom
    apply(&mut app, Action::MoveUp, Platform::Linux, &path);
    assert_eq!(app.cursor, 0);
    apply(&mut app, Action::MoveUp, Platform::Linux, &path);
    assert_eq!(app.cursor, 0); // clamped at top

    app.aliases.clear();
    app.store.history.clear();
    apply(&mut app, Action::MoveDown, Platform::Linux, &path);
    assert_eq!(app.cursor, 0); // empty list -> 0
}

#[test]
fn palette_accept_prefills_arg_taking_commands() {
    let (mut app, _dir, path) = setup();
    shown(&mut app);
    apply(&mut app, Action::OpenPalette, Platform::Linux, &path);
    assert_eq!(app.palette, Some(0));
    apply(&mut app, Action::PaletteAccept, Platform::Linux, &path);
    assert_eq!(app.palette, None, "accepting closes the palette");
    assert_eq!(app.input, ":add ");
}

#[test]
fn palette_accept_runs_complete_commands() {
    let (mut app, _dir, path) = setup();
    shown(&mut app);

    app.palette = Some(4); // :help (plain catalog: empty input)
    apply(&mut app, Action::PaletteAccept, Platform::Linux, &path);
    assert_eq!(app.palette, None);
    let (ok, msg) = app.status.clone().expect(":help sets the usage status");
    assert!(ok && msg.contains(":add"));

    // The first accept left `:help` in the bar; reset to the plain
    // catalog before selecting the last row.
    app.input = String::new();
    app.palette = Some(6); // /settings
    apply(&mut app, Action::PaletteAccept, Platform::Linux, &path);
    assert_eq!(app.palette, None);
    assert!(matches!(app.mode, Mode::Settings(_)));
}

#[test]
fn palette_arrows_move_and_clamp() {
    let (mut app, _dir, path) = setup();
    shown(&mut app);
    // Closed palette: the candidate cursor moves as before.
    apply(&mut app, Action::MoveDown, Platform::Linux, &path);
    assert_eq!(app.palette, None);

    apply(&mut app, Action::OpenPalette, Platform::Linux, &path);
    apply(&mut app, Action::MoveDown, Platform::Linux, &path);
    assert_eq!(app.palette, Some(1));
    apply(&mut app, Action::MoveUp, Platform::Linux, &path);
    apply(&mut app, Action::MoveUp, Platform::Linux, &path);
    assert_eq!(app.palette, Some(0), "clamped at the top");
    for _ in 0..commands::len() + 3 {
        apply(&mut app, Action::MoveDown, Platform::Linux, &path);
    }
    assert_eq!(
        app.palette,
        Some(commands::len() - 1),
        "clamped at the bottom"
    );
}

#[test]
fn typing_closes_the_palette_and_inserts() {
    let (mut app, _dir, path) = setup();
    shown(&mut app);
    apply(&mut app, Action::OpenPalette, Platform::Linux, &path);
    apply(&mut app, Action::InsertChar('b'), Platform::Linux, &path);
    assert_eq!(app.palette, None);
    assert_eq!(app.input, "b");
    assert_eq!(app.caret, 1, "caret follows the typed char");
}

#[test]
fn toggle_resets_status() {
    let (mut app, _dir, path) = setup();
    shown(&mut app);
    app.status = Some((true, "hi".to_string()));
    apply(&mut app, Action::ToggleBar, Platform::Linux, &path);
    assert_eq!(app.visibility, Visibility::Hidden);
    assert_eq!(app.status, None);
    apply(&mut app, Action::Quit, Platform::Linux, &path);
    assert!(app.quit);
}

#[test]
fn slash_settings_opens_the_page_and_esc_returns() {
    let (mut app, _dir, path) = setup();
    shown(&mut app);
    app.input = "/settings".to_string();
    apply(&mut app, Action::Execute, Platform::Linux, &path);
    assert!(matches!(&app.mode, Mode::Settings(_)));
    assert!(app.input.is_empty(), "command line cleared on entry");

    let esc = key_press(KeyCode::Esc, KeyMods::NONE);
    apply_settings(&mut app, esc, &path);
    assert!(matches!(app.mode, Mode::Normal));
}

#[test]
fn unknown_slash_command_keeps_input_and_points_at_settings() {
    let (mut app, _dir, path) = setup();
    shown(&mut app);
    // `/zz` has no fuzzy match at all; `/nope` would resolve `/settings`.
    app.input = "/zz".to_string();
    apply(&mut app, Action::Execute, Platform::Linux, &path);
    assert!(matches!(app.mode, Mode::Normal));
    assert_eq!(app.input, "/zz");
    assert_eq!(
        app.status,
        Some((
            false,
            "unknown command: /zz \u{b7} try /settings".to_string()
        ))
    );
}

#[test]
fn settings_page_delete_alias_persists() {
    let (mut app, _dir, path) = setup();
    shown(&mut app);
    type_str(&mut app, ":add t printf %s {input}", &path);
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);

    app.input = "/settings".to_string();
    apply(&mut app, Action::Execute, Platform::Linux, &path);
    // stored rows: br(0), cd(1), app(2), pw(3), t(4)
    let down = key_press(KeyCode::Down, KeyMods::NONE);
    apply_settings(&mut app, down, &path);
    apply_settings(&mut app, down, &path);
    apply_settings(&mut app, down, &path);
    apply_settings(&mut app, down, &path);
    apply_settings(&mut app, key_press(KeyCode::Char('d'), KeyMods::NONE), &path);
    assert_eq!(app.store.aliases.len(), 4, "only t was deleted");
    assert!(app.store.aliases.iter().all(|d| d.name != "t"));
    assert!(
        app.store.aliases.iter().any(|d| d.name == "app"),
        "the app seed stays put"
    );
    assert!(
        storage::load(&path).aliases.iter().all(|d| d.name != "t"),
        "deletion persisted"
    );
    let Mode::Settings(st) = &app.mode else {
        panic!("still on the settings page");
    };
    assert!(st
        .status
        .as_ref()
        .is_some_and(|(ok, m)| *ok && m.contains('t')));
}

#[test]
fn tab_complete_fills_shortcut_or_history_without_executing() {
    let (mut app, _dir, path) = setup();
    shown(&mut app);
    app.input = "br b".to_string();
    app.caret = 4;
    apply(&mut app, Action::TabComplete, Platform::Linux, &path);
    assert_eq!(app.input, "br baidu");
    assert_eq!(app.caret, 8);
    assert!(!app.quit, "TabComplete fills input without running");
    assert!(app.store.history.is_empty());

    // History row completion preserves recorded alias + input.
    history::record(&mut app.store, "app", "微信", 1);
    app.input = "app 微".to_string();
    app.caret = app.input.chars().count();
    apply(&mut app, Action::TabComplete, Platform::Linux, &path);
    assert_eq!(app.input, "app 微信");
    assert!(!app.quit);
}

#[test]
fn quick_select_paging_paste_dismiss_and_ime_commit() {
    let (mut app, _dir, path) = setup();
    shown(&mut app);
    type_str(&mut app, ":add t printf %s {input}", &path);
    apply(&mut app, Action::SubmitColon, Platform::Linux, &path);

    // PasteText inserts CJK cleanly at mid-caret and strips newlines.
    app.input = "t ".to_string();
    app.caret = 2;
    apply(
        &mut app,
        Action::PasteText("你好\n".to_string()),
        Platform::Linux,
        &path,
    );
    assert_eq!(app.input, "t 你好");
    assert_eq!(app.caret, 4);

    // PageDown / PageUp jump multiple rows and clamp.
    for i in 0..8 {
        history::record(&mut app.store, "t", &format!("item-{i}"), i as u64 + 1);
    }
    app.input.clear();
    app.caret = 0;
    app.cursor = 0;
    apply(&mut app, Action::PageDown, Platform::Linux, &path);
    assert_eq!(app.cursor, 5);
    apply(&mut app, Action::PageUp, Platform::Linux, &path);
    assert_eq!(app.cursor, 0);

    // QuickSelect out-of-range is a safe no-op; in-range runs candidate #2 (index 1 -> item-6).
    apply(&mut app, Action::QuickSelect(0), Platform::Linux, &path);
    assert!(!app.quit);
    apply(&mut app, Action::QuickSelect(9), Platform::Linux, &path);
    assert!(!app.quit);
    apply(&mut app, Action::QuickSelect(2), Platform::Linux, &path);
    assert!(app.quit);
    assert_eq!(app.store.history[0].input(), "item-6");

    // Dismiss clears palette/status and requests clean exit.
    let (mut app2, _dir2, path2) = setup();
    app2.palette = Some(1);
    app2.status = Some((false, "err".to_string()));
    apply(&mut app2, Action::Dismiss, Platform::Linux, &path2);
    assert!(app2.quit);
    assert_eq!(app2.palette, None);
    assert_eq!(app2.status, None);

    // apply_ime inserts committed text into normal bar and settings form.
    let (mut app3, _dir3, path3) = setup();
    let st = apply_ime(
        &mut app3,
        &ImeState::default(),
        &ImeEvent::Preedit {
            text: "wx".to_string(),
            cursor: Some((0, 2)),
        },
    );
    assert!(ime::is_composing(&st));
    assert!(app3.input.is_empty());
    let st = apply_ime(&mut app3, &st, &ImeEvent::Commit("微信".to_string()));
    assert!(!ime::is_composing(&st));
    assert_eq!(app3.input, "微信");

    app3.input = "/settings".to_string();
    apply(&mut app3, Action::Execute, Platform::Linux, &path3);
    apply_settings(&mut app3, key_press(KeyCode::Char('n'), KeyMods::NONE), &path3);
    let _ = apply_ime(&mut app3, &st, &ImeEvent::Commit("中文别名".to_string()));
    let Mode::Settings(settings_st) = &app3.mode else {
        panic!("expected settings mode");
    };
    assert_eq!(
        settings_st.form.as_ref().map(|f| f.input.as_str()),
        Some("中文别名")
    );
}
