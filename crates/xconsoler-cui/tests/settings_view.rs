//! `/settings` self-drawn CUI table, expanded child rows, inline pointer
//! actions, wizard form validation error, IME preedit, and visual PNG export.
//!
//! Set `XC_SETTINGS_OUT_DIR=/path` to export:
//! - `02-4-settings-table.png`
//! - `02-4-settings-form.png`

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use xconsoler_core::ime;
use xconsoler_core::input::{key_press, KeyCode, KeyMods};
use xconsoler_core::platform::Platform;
use xconsoler_core::settings::{self, Settings};
use xconsoler_core::state::{self, App, Mode};
use xconsoler_core::storage::Store;
use xconsoler_cui::{
    argb8888_to_straight_rgba, build_scene, default_view_state, glass_dark, hit_test,
    kanagawa_wave, load_system_fonts, rasterize_scene_alloc, CuiFontStack, CuiScene, CuiViewState,
    DrawOp, HitTarget, Rect, SettingsRowAction,
};

fn fixture_store() -> Store {
    let mut store = Store::default();
    if let Some(br) = store.aliases.iter_mut().find(|a| a.name == "br") {
        br.triggers = vec!["web".to_string(), "b".to_string()];
        br.shortcuts.insert(
            "gh".to_string(),
            "https://github.com/MoSunDay/xconsoler".to_string(),
        );
        br.shortcuts.insert(
            "docs".to_string(),
            "https://docs.rs/ab_glyph/latest/ab_glyph/".to_string(),
        );
    }
    store
}

fn app_in_settings(store: Store, st: Settings) -> App {
    let mut app = state::new(store, false);
    app.mode = Mode::Settings(Box::new(st));
    app
}

fn texts_of(scene: &CuiScene) -> Vec<String> {
    scene
        .ops
        .iter()
        .filter_map(|op| match op {
            DrawOp::TextRun { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn hit_rect(scene: &CuiScene, target: HitTarget) -> Option<Rect> {
    scene
        .hits
        .iter()
        .find(|h| h.target == target)
        .map(|h| h.rect)
}

#[test]
fn settings_table_renders_expanded_children_and_inline_hit_targets() {
    let fonts = load_system_fonts();
    let theme = kanagawa_wave();
    let store = fixture_store();
    let mut st = settings::new_for(Platform::Linux);
    st = settings::toggle_expand_row(&st, &store, 0);
    st.status = Some((true, "shortcut saved: br.gh".to_string()));
    let app = app_in_settings(store, st);
    let view = CuiViewState {
        hover: Some(HitTarget::SettingsRow(2)),
        ..default_view_state(1920, 1080)
    };

    let scene = build_scene(&app, &view, &fonts, &theme);
    let texts = texts_of(&scene);
    assert!(texts.iter().any(|t| t == "settings"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "linux"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "[+n 新建别名]"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "[← Esc 返回]"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "▾"), "expanded marker: {texts:?}");
    assert!(texts.iter().any(|t| t == "↳ trigger: "), "{texts:?}");
    assert!(texts.iter().any(|t| t == " → "), "{texts:?}");
    assert!(texts.iter().any(|t| t.contains("shortcut saved")), "{texts:?}");

    // Header buttons win hit_test.
    let new_r = hit_rect(&scene, HitTarget::SettingsNewAlias).expect("new alias hit");
    assert_eq!(
        hit_test(&scene, new_r.x as f32 + 4.0, new_r.y as f32 + 4.0),
        Some(HitTarget::SettingsNewAlias)
    );
    let back_r = hit_rect(&scene, HitTarget::SettingsBack).expect("back hit");
    assert_eq!(
        hit_test(&scene, back_r.x as f32 + 4.0, back_r.y as f32 + 4.0),
        Some(HitTarget::SettingsBack)
    );

    // Inline row actions (`ToggleExpand`, `Edit`, `AddShortcut`, `Delete`) win over `SettingsRow(0)`.
    for kind in [
        SettingsRowAction::ToggleExpand,
        SettingsRowAction::Edit,
        SettingsRowAction::AddShortcut,
        SettingsRowAction::Delete,
    ] {
        let target = HitTarget::SettingsAction { row: 0, kind };
        let r = hit_rect(&scene, target).expect("inline action hit");
        assert_eq!(
            hit_test(&scene, r.x as f32 + 2.0, r.y as f32 + 2.0),
            Some(target)
        );
    }

    // Clicking the middle of row 0 hits SettingsRow(0).
    let row0 = hit_rect(&scene, HitTarget::SettingsRow(0)).expect("row 0 hit");
    assert_eq!(
        hit_test(&scene, row0.x as f32 + 120.0, row0.y as f32 + 10.0),
        Some(HitTarget::SettingsRow(0))
    );
}

#[test]
fn settings_form_renders_validation_error_ime_preedit_and_buttons() {
    let fonts = load_system_fonts();
    let theme = glass_dark(84, true);
    let store = fixture_store();
    let mut st = settings::new_for(Platform::Linux);
    st = settings::open_new_alias(&st);
    // Advance step 0 with duplicate alias "br" to trigger real settings_form validation error!
    st = settings::insert_form_text(&st, "br");
    let (st, store, _) = settings::handle_key(
        &st,
        &store,
        key_press(KeyCode::Enter, KeyMods::default()),
    );
    assert!(
        st.form.as_ref().and_then(|f| f.error.as_deref()).is_some(),
        "duplicate alias must produce form validation error"
    );
    let app = app_in_settings(store, st);
    let view = CuiViewState {
        ime: ime::apply_preedit("快捷", Some((0, 6))),
        hover: Some(HitTarget::SettingsFormSubmit),
        ..default_view_state(1920, 1080)
    };

    let scene = build_scene(&app, &view, &fonts, &theme);
    let texts = texts_of(&scene);
    assert!(texts.iter().any(|t| t == "new alias (1/3)"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "✗ "), "error mark: {texts:?}");
    assert!(texts.iter().any(|t| t == "快捷"), "IME preedit: {texts:?}");
    assert!(texts.iter().any(|t| t == "[Enter 下一步]"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "[Esc 取消]"), "{texts:?}");
    assert!(scene.caret_rect.is_some(), "form input must set caret_rect");
    assert!(
        scene
            .ops
            .iter()
            .any(|op| matches!(op, DrawOp::Underline { color, .. } if *color == theme.palette.ime_underline)),
        "IME underline must appear inside wizard input"
    );

    let sub_r = hit_rect(&scene, HitTarget::SettingsFormSubmit).expect("submit btn");
    assert_eq!(
        hit_test(&scene, sub_r.x as f32 + 4.0, sub_r.y as f32 + 4.0),
        Some(HitTarget::SettingsFormSubmit)
    );
    let can_r = hit_rect(&scene, HitTarget::SettingsFormCancel).expect("cancel btn");
    assert_eq!(
        hit_test(&scene, can_r.x as f32 + 4.0, can_r.y as f32 + 4.0),
        Some(HitTarget::SettingsFormCancel)
    );
}

#[test]
fn settings_rasterize_and_optionally_export_pngs() {
    let fonts = load_system_fonts();
    let store = fixture_store();

    // 1. Expanded table state (Kanagawa standalone dark)
    let mut st_table = settings::new_for(Platform::Linux);
    st_table = settings::toggle_expand_row(&st_table, &store, 0);
    st_table.cursor = 0;
    st_table.status = Some((true, "shortcut saved: br.gh → https://github.com/MoSunDay/xconsoler".into()));
    let app_table = app_in_settings(store.clone(), st_table);
    let view_table = CuiViewState {
        hover: Some(HitTarget::SettingsAction {
            row: 0,
            kind: SettingsRowAction::AddShortcut,
        }),
        ..default_view_state(1920, 1080)
    };
    let theme_table = kanagawa_wave();
    let scene_table = build_scene(&app_table, &view_table, &fonts, &theme_table);

    // 2. Wizard form state with validation error + IME preedit (Glass dark)
    let mut st_form = settings::new_for(Platform::Linux);
    st_form = settings::toggle_expand_row(&st_form, &store, 0);
    st_form = settings::open_new_alias(&st_form);
    st_form = settings::insert_form_text(&st_form, "br");
    let (st_form, store2, _) = settings::handle_key(
        &st_form,
        &store,
        key_press(KeyCode::Enter, KeyMods::default()),
    );
    let app_form = app_in_settings(store2, st_form);
    let view_form = CuiViewState {
        ime: ime::apply_preedit("快捷", Some((0, 6))),
        hover: Some(HitTarget::SettingsFormSubmit),
        ..default_view_state(1920, 1080)
    };
    let theme_form = glass_dark(84, true);
    let scene_form = build_scene(&app_form, &view_form, &fonts, &theme_form);

    for (name, scene) in [("table", &scene_table), ("form", &scene_form)] {
        let (buf, bw, bh) = rasterize_scene_alloc(scene, &fonts, 2);
        assert_eq!(bw, scene.logical_w * 2);
        assert_eq!(bh, scene.logical_h * 2);
        for &[b, g, r, a] in buf.as_chunks::<4>().0 {
            assert!(b <= a && g <= a && r <= a, "{name} premul invalid");
        }
    }

    if let Ok(dir) = std::env::var("XC_SETTINGS_OUT_DIR") {
        write_png_with_bg(
            &Path::new(&dir).join("02-4-settings-table.png"),
            &scene_table,
            &fonts,
            [18, 19, 25],
            2,
        );
        write_png_with_bg(
            &Path::new(&dir).join("02-4-settings-form.png"),
            &scene_form,
            &fonts,
            [24, 34, 52],
            2,
        );
    }
}

fn write_png_with_bg(
    path: &Path,
    scene: &CuiScene,
    fonts: &CuiFontStack,
    bg: [u8; 3],
    scale: u32,
) {
    let (src, sw, sh) = rasterize_scene_alloc(scene, fonts, scale);
    let pad = 20 * scale;
    let cw = sw + pad * 2;
    let ch = sh + pad * 2;
    let mut canvas = vec![0u8; (cw as usize) * (ch as usize) * 4];
    for y in 0..ch {
        let t = y as f32 / ch.max(1) as f32;
        let r = (bg[0] as f32 + t * 18.0).clamp(0.0, 255.0) as u8;
        let g = (bg[1] as f32 + t * 22.0).clamp(0.0, 255.0) as u8;
        let b = (bg[2] as f32 + t * 28.0).clamp(0.0, 255.0) as u8;
        for x in 0..cw {
            let i = ((y as usize) * (cw as usize) + x as usize) * 4;
            canvas[i] = b;
            canvas[i + 1] = g;
            canvas[i + 2] = r;
            canvas[i + 3] = 255;
        }
    }
    for y in 0..sh {
        for x in 0..sw {
            let si = ((y as usize) * (sw as usize) + x as usize) * 4;
            let sa = u32::from(src[si + 3]);
            if sa == 0 {
                continue;
            }
            let di = (((pad + y) as usize) * (cw as usize) + (pad + x) as usize) * 4;
            let inv = 255 - sa;
            for c in 0..3 {
                canvas[di + c] =
                    (u32::from(src[si + c]) + (u32::from(canvas[di + c]) * inv + 127) / 255)
                        .min(255) as u8;
            }
            canvas[di + 3] = 255;
        }
    }
    let rgba = argb8888_to_straight_rgba(&canvas);
    let file = File::create(path).expect("create settings png");
    let mut enc = png::Encoder::new(BufWriter::new(file), cw, ch);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().expect("png header");
    writer.write_image_data(&rgba).expect("png data");
}
