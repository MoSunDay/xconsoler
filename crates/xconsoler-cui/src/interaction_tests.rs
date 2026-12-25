//! Cross-platform UI & interaction parity tests proving macOS (`Platform::MacOs`)
//! and Linux (`Platform::Linux`) produce identical CUI scenes, geometry, IME
//! composition guards, keyboard/pointer routing, `/settings` interactions, and
//! single-instance IPC state transitions.

use std::path::PathBuf;

use xconsoler_core::app as core_app;
use xconsoler_core::hooks;
use xconsoler_core::input::{key_press, ImeEvent, KeyCode, KeyMods, PointerButton, PointerEvent};
use xconsoler_core::ipc::Intent;
use xconsoler_core::platform::Platform;
use xconsoler_core::state::{self, Mode};
use xconsoler_core::storage::{HistoryEntry, Store};

use crate::{
    apply_focus_change, apply_ipc_intent, apply_key_press, apply_paste, apply_pointer, build_scene,
    default_view_state, from_font_paths, kanagawa_wave, measure_window_size, HitTarget,
};

fn seed_app() -> state::App {
    let store = Store {
        history: vec![
            HistoryEntry::new("br", "github", 1_700),
            HistoryEntry::new("br", "rust", 1_600),
        ],
        ..Store::default()
    };
    state::new(store, true)
}

#[test]
fn macos_and_linux_produce_identical_cui_geometry_and_interactions() {
    let theme = kanagawa_wave();
    let fonts = from_font_paths(&[], &[]);
    let store_path = PathBuf::from("/tmp/xconsoler-parity-noop.json");

    let run_script = |plat: Platform| {
        let hooks = hooks::standalone_hooks(plat);
        let mut app = seed_app();
        let mut view = default_view_state(760, 520);

        let size0 = measure_window_size(&app, &view.ime, 760, 520, &theme);
        let scene0 = build_scene(&app, &view, &fonts, &theme);
        let hits0 = scene0.hits.len();

        // 1. IME preedit + focus-loss MUST NOT close; commits preedit safely.
        view.ime = core_app::apply_ime(
            &mut app,
            &view.ime,
            &ImeEvent::Preedit {
                text: "微信".to_string(),
                cursor: Some((0, 6)),
            },
        );
        let focus_during_ime = apply_focus_change(&mut app, &mut view, true, false, true);
        assert!(!focus_during_ime.quit);
        assert_eq!(app.input, "微信");

        // 2. Paste appends text identically.
        assert!(apply_paste(&mut app, " test", plat, &store_path, &hooks));
        assert_eq!(app.input, "微信 test");

        // 3. Clear + keyboard nav + command palette (`/`) + settings via IPC.
        app.input.clear();
        app.caret = 0;
        let down = apply_key_press(
            &mut app,
            &mut view,
            key_press(KeyCode::Down, KeyMods::NONE),
            plat,
            &store_path,
            &hooks,
        );
        assert!(down.dirty && !down.quit);
        let cursor_after_down = app.cursor;

        // 4. Pointer hover + click on candidate row triggers execute identically.
        let scene_list = build_scene(&app, &view, &fonts, &theme);
        let row_rect = scene_list
            .hits
            .iter()
            .find_map(|h| match h.target {
                HitTarget::CandidateRow(0) => Some(h.rect),
                _ => None,
            })
            .expect("candidate 0 hit rect");
        let cx = row_rect.x as f32 + 12.0;
        let cy = row_rect.y as f32 + 8.0;
        let hover = apply_pointer(
            &mut app,
            &mut view,
            &scene_list,
            &fonts,
            &theme,
            PointerEvent::Move { x: cx, y: cy },
            plat,
            &store_path,
        );
        assert!(hover.dirty);
        let click = apply_pointer(
            &mut app,
            &mut view,
            &scene_list,
            &fonts,
            &theme,
            PointerEvent::Down {
                button: PointerButton::Left,
                x: cx,
                y: cy,
            },
            plat,
            &store_path,
        );
        assert!(click.trigger_execute && click.execute_selected);

        // 5. IPC Intent::Settings opens `/settings` identically; Toggle dismisses.
        let open_set = apply_ipc_intent(&mut app, &mut view, Intent::Settings, plat, false);
        assert!(open_set.dirty && !open_set.quit);
        assert!(matches!(app.mode, Mode::Settings(_)));
        let set_size = measure_window_size(&app, &view.ime, 760, 520, &theme);

        let toggle = apply_ipc_intent(&mut app, &mut view, Intent::Toggle, plat, false);
        assert!(toggle.quit);

        (size0, hits0, cursor_after_down, set_size)
    };

    let linux = run_script(Platform::Linux);
    let macos = run_script(Platform::Macos);
    assert_eq!(linux, macos, "macOS and Linux CUI geometry & interaction must match 100%");
}

#[test]
fn diff_scene_damage_detects_divergent_clip_stack_around_identical_op() {
    use crate::raster_damage::diff_scene_damage;
    use crate::scene::{empty_scene, DrawOp, Rect};
    use crate::theme::rgb;

    let mut a = empty_scene(400, 200);
    a.ops.push(DrawOp::ClipPush {
        rect: Rect { x: 10, y: 10, w: 40, h: 40 },
    });
    a.ops.push(DrawOp::FillRect {
        rect: Rect { x: 0, y: 0, w: 200, h: 100 },
        color: rgb(255, 0, 0),
    });
    a.ops.push(DrawOp::ClipPop);

    let mut b = empty_scene(400, 200);
    b.ops.push(DrawOp::ClipPush {
        rect: Rect { x: 100, y: 10, w: 40, h: 40 },
    });
    b.ops.push(DrawOp::FillRect {
        rect: Rect { x: 0, y: 0, w: 200, h: 100 },
        color: rgb(255, 0, 0),
    });
    b.ops.push(DrawOp::ClipPop);

    let dirty = diff_scene_damage(&a, &b).expect("small clips yield incremental dirty rects");
    assert!(!dirty.is_empty());
    // Both the old clip region (x=10..50) and new clip region (x=100..140) must be dirtied.
    assert!(dirty.iter().any(|r| r.x <= 10 && r.x + r.w as i32 >= 50), "{dirty:?}");
    assert!(dirty.iter().any(|r| r.x <= 100 && r.x + r.w as i32 >= 140), "{dirty:?}");
}

#[test]
fn settings_form_submit_commits_ime_and_cancel_clears_ime() {
    let store_path = std::env::temp_dir().join(format!(
        "xc-cui-form-ime-{}.json",
        std::process::id()
    ));
    let fonts = crate::load_system_fonts();
    let theme = crate::glass_dark(88, false);
    let mut app = state::new(Store::default(), false);
    let mut st = xconsoler_core::settings::new_for(Platform::Linux);
    st = xconsoler_core::settings::open_new_alias(&st);
    app.mode = Mode::Settings(Box::new(st));
    let mut view = default_view_state(760, 480);
    view.ime.preedit = "myalias".to_string();

    let scene = build_scene(&app, &view, &fonts, &theme);
    let submit = scene
        .hits
        .iter()
        .find(|h| h.target == HitTarget::SettingsFormSubmit)
        .expect("submit hit zone");
    let _ = apply_pointer(
        &mut app,
        &mut view,
        &scene,
        &fonts,
        &theme,
        PointerEvent::Down {
            button: PointerButton::Left,
            x: submit.rect.x as f32 + 4.0,
            y: submit.rect.y as f32 + 4.0,
        },
        Platform::Linux,
        &store_path,
    );
    assert!(view.ime.preedit.is_empty(), "submit must clear/commit IME preedit");
    if let Mode::Settings(ref s) = app.mode {
        assert_eq!(s.form.as_ref().unwrap().step, 1, "committed IME text advances wizard step");
    } else {
        panic!("expected Settings mode");
    }

    // Now set preedit and click cancel.
    view.ime.preedit = "pending".to_string();
    let scene2 = build_scene(&app, &view, &fonts, &theme);
    let cancel = scene2
        .hits
        .iter()
        .find(|h| h.target == HitTarget::SettingsFormCancel)
        .expect("cancel hit zone");
    let _ = apply_pointer(
        &mut app,
        &mut view,
        &scene2,
        &fonts,
        &theme,
        PointerEvent::Down {
            button: PointerButton::Left,
            x: cancel.rect.x as f32 + 4.0,
            y: cancel.rect.y as f32 + 4.0,
        },
        Platform::Linux,
        &store_path,
    );
    assert!(view.ime.preedit.is_empty(), "cancel must clear IME preedit");
}
