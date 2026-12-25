//! Row-level `e` edit-wizard tests for `/settings`: the command-editing
//! wizard for the selected alias plus the per-entry edit/rename wizards.
//! Split out of `settings/list_tests.rs` to keep both files small.

use super::*;
use crate::platform::Platform;

fn key(code: KeyCode) -> KeyPress {
    key_press(code, KeyMods::NONE)
}

fn ctrl(c: char) -> KeyPress {
    key_press(KeyCode::Char(c), KeyMods::CONTROL)
}

fn store_with_t() -> Store {
    let mut store = Store::default();
    // The schema-v6 `pw` seed is dropped so `t` keeps its fixed index 3 in
    // this suite's cursor arithmetic; the seed inventory itself is covered
    // by alias::tests and storage::tests.
    store.aliases.retain(|d| d.name != "pw");
    store.aliases.push(crate::alias::AliasDef {
        name: "t".to_string(),
        triggers: vec!["tt".to_string()],
        linux: Some("printf %s {input}".to_string()),
        macos: None,
        shortcuts: [("baidu".to_string(), "https://www.baidu.com".to_string())]
            .into_iter()
            .collect(),
    });
    store
}

fn type_str(st: &Settings, store: &Store, s: &str) -> Settings {
    let mut st = st.clone();
    for c in s.chars() {
        let (next, _, _) = handle_key(&st, store, key(KeyCode::Char(c)));
        st = next;
    }
    st
}

/// Select alias `t` (index 3 of the stored list: br, cd, app, t) with `t`'s
/// 1 trigger + 1 concrete shortcut shown.
fn on_t() -> (Settings, Store) {
    let store = store_with_t();
    let st = Settings { cursor: 3, ..new() };
    (st, store)
}

#[test]
fn e_opens_the_single_step_editor_prefilled_with_the_platform_command() {
    let (st, store) = on_t();
    let (st, _, eff) = handle_key(&st, &store, key(KeyCode::Char('e')));
    assert_eq!(eff, Effect::None);
    let form = st.form.expect("edit wizard open");
    assert_eq!(
        form.purpose,
        settings_form::Purpose::EditCommand {
            alias: "t".to_string(),
            platform: Platform::Linux,
        }
    );
    assert_eq!(form.input, "printf %s {input}", "linux command prefilled");
    assert_eq!(form.command, "printf %s {input}");
    assert_eq!(settings_form::step_count(&form), 1);
}

#[test]
fn edit_wizard_accepts_the_prefilled_text() {
    let (st, store) = on_t();
    let (st, _, _) = handle_key(&st, &store, key(KeyCode::Char('e')));
    // Enter accepts the prefilled command; the single step submits at once.
    let (st, _, eff) = handle_key(&st, &store, key(KeyCode::Enter));
    assert_eq!(st.form, None, "the wizard closes on submit");
    assert_eq!(
        eff,
        Effect::SetCommand {
            alias: "t".to_string(),
            platform: Platform::Linux,
            command: "printf %s {input}".to_string(),
        },
        "only the page's platform travels in the effect"
    );
}

#[test]
fn macos_page_opens_a_macos_only_single_step_editor() {
    let store = store_with_t(); // t stores a linux command only
    let st = Settings {
        cursor: 3,
        platform: Platform::Macos,
        ..new_for(Platform::Macos)
    };
    let (st, _, eff) = handle_key(&st, &store, key(KeyCode::Char('e')));
    assert_eq!(eff, Effect::None);
    {
        let form = st.form.as_ref().expect("edit wizard open");
        assert_eq!(
            form.purpose,
            settings_form::Purpose::EditCommand {
                alias: "t".to_string(),
                platform: Platform::Macos,
            }
        );
        assert_eq!(form.input, "", "t has no macos command to prefill");
        assert_eq!(settings_form::step_count(form), 1, "single-step editor");
    }
    // An empty macos command is refused, and the message names the platform.
    let (st, _, eff) = handle_key(&st, &store, key(KeyCode::Enter));
    assert_eq!(eff, Effect::None);
    {
        let form = st.form.as_ref().expect("still on the editor");
        assert_eq!(form.error.as_deref(), Some("macos command cannot be empty"));
    }
}

/// Expand `t` and park the cursor on its `idx`-th entry row (0 = the trigger,
/// 1 = the concrete shortcut).
fn on_entry(idx: usize) -> (Settings, Store) {
    let (st, store) = on_t();
    let (mut st, _, _) = handle_key(&st, &store, key(KeyCode::Enter));
    for _ in 0..=idx {
        let (next, _, _) = handle_key(&st, &store, key(KeyCode::Down));
        st = next;
    }
    (st, store)
}

#[test]
fn e_on_a_shortcut_row_opens_the_prefilled_edit_wizard() {
    let (st, store) = on_entry(1); // shortcut row
    let (st, _, eff) = handle_key(&st, &store, key(KeyCode::Char('e')));
    assert_eq!(eff, Effect::None);
    let form = st.form.as_ref().expect("edit-shortcut wizard open");
    assert_eq!(
        form.purpose,
        settings_form::Purpose::EditShortcut {
            alias: "t".to_string(),
            old_key: "baidu".to_string(),
        }
    );
    assert_eq!(form.input, "baidu", "the current key is prefilled");
    assert_eq!(settings_form::step_count(form), 2);
    // Enter accepts the key; the value step is prefilled with the current one.
    let (st, _, _) = handle_key(&st, &store, key(KeyCode::Enter));
    let form = st.form.as_ref().expect("value step open");
    assert_eq!(form.step, 1);
    assert_eq!(form.input, "https://www.baidu.com");
}

#[test]
fn edit_shortcut_wizard_submits_the_old_key_with_the_new_pair() {
    let (st, store) = on_entry(1);
    let (st, _, _) = handle_key(&st, &store, key(KeyCode::Char('e')));
    // Enter alone accepts the prefilled key/value pair, old_key included.
    let (st, _, _) = handle_key(&st, &store, key(KeyCode::Enter));
    let (_, _, eff) = handle_key(&st, &store, key(KeyCode::Enter));
    assert_eq!(
        eff,
        Effect::EditShortcut {
            alias: "t".to_string(),
            old_key: "baidu".to_string(),
            key: "baidu".to_string(),
            value: "https://www.baidu.com".to_string(),
        },
        "Enter through both steps keeps the entry as it was"
    );

    // Rewriting both fields carries the original key for the swap.
    let (fresh, _) = on_entry(1);
    let (st, _, _) = handle_key(&fresh, &store, key(KeyCode::Char('e')));
    let (st, _, _) = handle_key(&st, &store, ctrl('u'));
    let st = type_str(&st, &store, "tieba");
    let (st, _, _) = handle_key(&st, &store, key(KeyCode::Enter));
    let (st, _, _) = handle_key(&st, &store, ctrl('u'));
    let st = type_str(&st, &store, "https://tieba.baidu.com");
    let (st, _, eff) = handle_key(&st, &store, key(KeyCode::Enter));
    assert_eq!(st.form, None, "the wizard closes on submit");
    assert_eq!(
        eff,
        Effect::EditShortcut {
            alias: "t".to_string(),
            old_key: "baidu".to_string(),
            key: "tieba".to_string(),
            value: "https://tieba.baidu.com".to_string(),
        }
    );
}

#[test]
fn e_on_a_trigger_row_opens_the_prefilled_rename_wizard() {
    let (st, store) = on_entry(0); // trigger row
    let (st, _, eff) = handle_key(&st, &store, key(KeyCode::Char('e')));
    assert_eq!(eff, Effect::None);
    let form = st.form.as_ref().expect("edit-trigger wizard open");
    assert_eq!(
        form.purpose,
        settings_form::Purpose::EditTrigger {
            alias: "t".to_string(),
            old: "tt".to_string(),
        }
    );
    assert_eq!(form.input, "tt", "the current word is prefilled");
    assert_eq!(settings_form::step_count(form), 1);
    // Enter alone renames it to itself; the store helper treats that as a
    // no-op, so the list is never touched.
    let (st, _, eff) = handle_key(&st, &store, key(KeyCode::Enter));
    assert_eq!(st.form, None);
    assert_eq!(
        eff,
        Effect::RenameTrigger {
            alias: "t".to_string(),
            old: "tt".to_string(),
            new: "tt".to_string(),
        }
    );
}

#[test]
fn edit_trigger_wizard_submits_the_new_word() {
    let (st, store) = on_entry(0);
    let (st, _, _) = handle_key(&st, &store, key(KeyCode::Char('e')));
    let (st, _, _) = handle_key(&st, &store, ctrl('u'));
    let st = type_str(&st, &store, "tw");
    let (st, _, eff) = handle_key(&st, &store, key(KeyCode::Enter));
    assert_eq!(st.form, None);
    assert_eq!(
        eff,
        Effect::RenameTrigger {
            alias: "t".to_string(),
            old: "tt".to_string(),
            new: "tw".to_string(),
        }
    );
}

#[test]
fn pointer_helpers_select_expand_edit_delete_and_insert_ime_text() {
    let store = Store::default();
    let st = new_for(Platform::Linux);

    let st = toggle_expand_row(&st, &store, 0);
    assert_eq!(st.expanded, Some(0));
    assert_eq!(st.cursor, 0);

    // Selecting a child shortcut row and opening edit prefills its wizard.
    let child_rows = rows(&view(&store), st.expanded);
    let sc_row = child_rows
        .iter()
        .position(|r| matches!(r, Row::Shortcut { .. }))
        .expect("shortcut child row");
    let st_sel = select_row(&st, &store, sc_row);
    assert_eq!(st_sel.cursor, sc_row);

    let st_edit = open_edit_row(&st_sel, &store, sc_row);
    assert!(matches!(
        st_edit.form.as_ref().map(|f| &f.purpose),
        Some(crate::settings_form::Purpose::EditShortcut { .. })
    ));

    // IME / paste insertion + caret click work on active form and clear errors.
    let mut with_err = open_new_alias(&st);
    with_err.form.as_mut().unwrap().error = Some("invalid".into());
    let with_ime = insert_form_text(&with_err, "微信");
    let f = with_ime.form.as_ref().unwrap();
    assert_eq!(f.input, "微信");
    assert_eq!(f.caret, 2);
    assert_eq!(f.error, None);
    let moved = set_form_caret(&with_ime, 1);
    assert_eq!(moved.form.as_ref().unwrap().caret, 1);

    // Inline row delete matches `d` semantics and triggers Effect::Save.
    let (after_del, new_store, eff) = delete_at_row(&st, &store, sc_row);
    assert_eq!(eff, Effect::Save);
    assert_eq!(after_del.expanded, None);
    assert!(new_store.aliases[0].shortcuts.len() < store.aliases[0].shortcuts.len());
}

#[test]
fn super_d_does_not_delete_alias_and_noop_avoids_store_clone() {
    let store = Store::default();
    let st = new_for(Platform::Linux);
    let super_d = key_press(
        KeyCode::Char('d'),
        KeyMods {
            super_key: true,
            ..KeyMods::NONE
        },
    );
    let (_, mutated, eff) = handle_key_ref(&st, &store, super_d);
    assert_eq!(eff, Effect::None);
    assert!(mutated.is_none(), "Super+d must not delete or clone store");
}

#[test]
fn super_and_ctrl_alt_keys_are_ignored_in_action_and_ime_clears_form_error() {
    let mut app = crate::state::new(Store::default(), true);
    let super_a = key_press(
        KeyCode::Char('a'),
        KeyMods {
            super_key: true,
            ..KeyMods::NONE
        },
    );
    let ctrl_alt_a = key_press(
        KeyCode::Char('a'),
        KeyMods {
            ctrl: true,
            alt: true,
            ..KeyMods::NONE
        },
    );
    assert_eq!(crate::action::on_key(&app, super_a), crate::action::Action::Nop);
    assert_eq!(crate::action::on_key(&app, ctrl_alt_a), crate::action::Action::Nop);

    let mut st = new_for(Platform::Linux);
    st = open_new_alias(&st);
    st.form.as_mut().unwrap().error = Some("bad".to_string());
    app.mode = crate::state::Mode::Settings(Box::new(st));
    let ime = crate::ime::ImeState::default();
    let _ = crate::app::apply_ime(
        &mut app,
        &ime,
        &crate::input::ImeEvent::Commit("foo".to_string()),
    );
    if let crate::state::Mode::Settings(ref s) = app.mode {
        assert_eq!(s.form.as_ref().unwrap().error, None);
    } else {
        panic!("expected Settings mode");
    }
    assert_eq!(
        crate::hooks::exec_basename_cow("env /usr/bin/env FOO=1 /opt/bin/firefox/ --new-window")
            .as_deref(),
        Some("firefox")
    );
}
