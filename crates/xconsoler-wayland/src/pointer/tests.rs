use xconsoler_core::ime::{self, DismissOutcome};
use xconsoler_core::input::{PointerButton, PointerEvent};
use xconsoler_core::platform::Platform;
use xconsoler_core::state;
use xconsoler_cui::HitTarget;

use super::*;
use xconsoler_core::history;
use xconsoler_core::storage::Store;
use xconsoler_cui::{build_scene, default_view_state, kanagawa_wave, load_system_fonts};

#[test]
fn pointer_click_to_caret_hover_scroll_clear_and_backdrop_ime_guard() {
    let fonts = load_system_fonts();
    let theme = kanagawa_wave();
    let mut store = Store::default();
    for i in 0..6 {
        history::record(&mut store, "br", &format!("site-{i}"), i + 1);
    }
    let mut app = state::new(store, false);
    app.input = "br 微信".to_string();
    app.caret = 0;
    let mut view = default_view_state(720, 480);
    let scene = build_scene(&app, &view, &fonts, &theme);
    let tmp = std::env::temp_dir().join("xc-pointer-test-store.json");

    // 1. Click near end of text inside InputField moves caret accurately.
    let (field_r, text_x) = scene
        .hits
        .iter()
        .find_map(|z| match z.target {
            HitTarget::InputField { text_x } => Some((z.rect, text_x)),
            _ => None,
        })
        .expect("input hit");
    let end_x = text_x as f32 + 120.0;
    let o = apply_pointer(
        &mut app,
        &mut view,
        &scene,
        &fonts,
        &theme,
        PointerEvent::Down {
            button: PointerButton::Left,
            x: end_x,
            y: field_r.y as f32 + 10.0,
        },
        Platform::Linux,
        &tmp,
    );
    assert!(o.dirty);
    assert_eq!(app.caret, app.input.chars().count());

    // 2. Scroll down moves cursor from 0 -> 1.
    app.input.clear();
    let scene2 = build_scene(&app, &view, &fonts, &theme);
    let o_scroll = apply_pointer(
        &mut app,
        &mut view,
        &scene2,
        &fonts,
        &theme,
        PointerEvent::Scroll {
            delta_x: 0.0,
            delta_y: 1.0,
            discrete: true,
            x: 100.0,
            y: 120.0,
        },
        Platform::Linux,
        &tmp,
    );
    assert!(o_scroll.dirty);
    assert_eq!(app.cursor, 1);

    // 3. Clicking candidate row triggers async execution request.
    let row2 = scene2
        .hits
        .iter()
        .find(|z| z.target == HitTarget::CandidateRow(2))
        .expect("row 2")
        .rect;
    let o_row = apply_pointer(
        &mut app,
        &mut view,
        &scene2,
        &fonts,
        &theme,
        PointerEvent::Down {
            button: PointerButton::Left,
            x: row2.x as f32 + 20.0,
            y: row2.y as f32 + 10.0,
        },
        Platform::Linux,
        &tmp,
    );
    assert!(o_row.trigger_execute);
    assert_eq!(app.cursor, 2);

    // 4. Backdrop dismiss commits active IME preedit first instead of closing!
    view.ime = ime::apply_preedit("你好", Some((0, 6)));
    assert_eq!(handle_backdrop_dismiss(&mut app, &mut view), DismissOutcome::CommitPreedit);
    assert_eq!(app.input, "你好");
    assert!(!ime::is_composing(&view.ime));
    // Second backdrop click with no preedit closes cleanly.
    assert_eq!(handle_backdrop_dismiss(&mut app, &mut view), DismissOutcome::Close);
}
