//! Scene, HitZone, horizontal scroll, IME, palette, status rail, and multi-theme
//! rasterization tests for `xconsoler_cui::views`.
//!
//! Set `XC_VIEWS_OUT_DIR=/path` to export visual inspection PNGs:
//! - `02-3-cui-bar-kanagawa.png`
//! - `02-3-cui-bar-glass-dark.png`
//! - `02-3-cui-bar-glass-light.png`

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use xconsoler_core::history;
use xconsoler_core::hooks::build_app_meta;
use xconsoler_core::ime;
use xconsoler_core::state::{self, App};
use xconsoler_core::storage::Store;
use xconsoler_cui::views::prompt::{detect_prompt_mode, PromptMode};
use xconsoler_cui::{
    argb8888_to_straight_rgba, build_scene, default_view_state, glass_dark, glass_light, hit_test,
    kanagawa_wave, load_system_fonts, rasterize_scene_alloc, CuiFontStack, CuiScene, CuiTheme,
    CuiViewState, DrawOp, HitTarget,
};

fn mk_app(id: &str, name: &str, generic: &str, exec: &str, kw: &[&str]) -> xconsoler_core::hooks::AppCandidateMeta {
    build_app_meta(
        id.to_string(),
        name.to_string(),
        Some(generic.to_string()),
        Some(exec.to_string()),
        None,
        format!("/usr/share/applications/{id}"),
        kw.iter().map(|s| (*s).to_string()).collect(),
        false,
    )
}

fn sample_apps() -> Vec<xconsoler_core::hooks::AppCandidateMeta> {
    vec![
        mk_app("wechat.desktop", "微信", "即时通讯 · WeChat", "wechat", &["wx", "weixin", "wechat"]),
        mk_app("firefox.desktop", "Firefox", "Web Browser", "firefox", &["browser", "ff", "web"]),
        mk_app("code.desktop", "Visual Studio Code", "Code Editing Redefined", "code", &["vscode", "editor"]),
        mk_app("alacritty.desktop", "Alacritty", "GPU Terminal Emulator", "alacritty", &["term", "terminal"]),
    ]
}

fn app_with_fixtures() -> App {
    let mut store = Store::default();
    if let Some(br) = store.aliases.iter_mut().find(|a| a.name == "br") {
        br.shortcuts.insert(
            "gh".to_string(),
            "https://github.com/MoSunDay/xconsoler".to_string(),
        );
    }
    for (i, (a, q)) in [
        ("br", "baidu"),
        ("br", "gm"),
        ("cd", "/home/m/linuxrui"),
        ("app", "firefox"),
        ("br", "https://docs.rs/ab_glyph"),
    ]
    .into_iter()
    .enumerate()
    {
        history::record(&mut store, a, q, (i + 1) as u64);
    }
    let mut app = state::new(store, false);
    state::set_apps(&mut app, sample_apps());
    app
}

fn collect_texts(scene: &CuiScene) -> Vec<String> {
    scene
        .ops
        .iter()
        .filter_map(|op| match op {
            DrawOp::TextRun { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn find_hit_rect(scene: &CuiScene, want: HitTarget) -> Option<xconsoler_cui::Rect> {
    scene
        .hits
        .iter()
        .find(|h| h.target == want)
        .map(|h| h.rect)
}

#[test]
fn views_empty_recent_history_and_hit_zones() {
    let fonts = load_system_fonts();
    let theme = kanagawa_wave();
    let app = app_with_fixtures();
    let view = default_view_state(1920, 1080);

    let scene = build_scene(&app, &view, &fonts, &theme);
    let texts = collect_texts(&scene);
    assert!(texts.iter().any(|t| t == "CMD"), "{texts:?}");
    assert!(texts.iter().any(|t| t.starts_with("recent · 5")), "{texts:?}");
    assert!(texts.iter().any(|t| t == "↻"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "[/settings]"), "{texts:?}");
    assert!(!texts.iter().any(|t| t == "[×]"), "empty bar hides clear tag");
    assert!(scene.caret_rect.is_some());

    // Every recent row gets its own HitZone + clicking SettingsButton wins.
    for idx in 0..5 {
        let r = find_hit_rect(&scene, HitTarget::CandidateRow(idx))
            .expect("candidate row hit zone");
        assert_eq!(
            hit_test(&scene, r.x as f32 + 12.0, r.y as f32 + 8.0),
            Some(HitTarget::CandidateRow(idx))
        );
    }
    let sb = find_hit_rect(&scene, HitTarget::SettingsButton).expect("settings hit");
    assert_eq!(
        hit_test(&scene, sb.x as f32 + 4.0, sb.y as f32 + 4.0),
        Some(HitTarget::SettingsButton)
    );
}

#[test]
fn views_live_app_search_ghost_and_clear_button() {
    let fonts = load_system_fonts();
    let theme = glass_dark(82, true);
    let mut app = app_with_fixtures();
    app.input = "app ".to_string();
    app.caret = app.input.chars().count();
    let view = CuiViewState {
        hover: Some(HitTarget::CandidateRow(1)),
        ..default_view_state(1920, 1080)
    };

    assert_eq!(detect_prompt_mode(&app, &view.ime), PromptMode::App);
    let scene = build_scene(&app, &view, &fonts, &theme);
    let texts = collect_texts(&scene);
    assert!(texts.iter().any(|t| t == "APP"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "◈"), "app glyph: {texts:?}");
    assert!(texts.iter().any(|t| t == "[×]"), "clear button shown");
    assert!(texts.iter().any(|t| t.contains("app")), "header: {texts:?}");

    // Clicking `[×]` must win over InputField.
    let cb = find_hit_rect(&scene, HitTarget::ClearButton).expect("clear hit");
    assert_eq!(
        hit_test(&scene, cb.x as f32 + 4.0, cb.y as f32 + 4.0),
        Some(HitTarget::ClearButton)
    );
}

#[test]
fn views_ime_preedit_underline_and_mode_badge() {
    let fonts = load_system_fonts();
    let theme = kanagawa_wave();
    let mut app = app_with_fixtures();
    app.input = "app ".to_string();
    app.caret = 4;
    let view = CuiViewState {
        ime: ime::apply_preedit("微信", Some((0, 6))),
        ..default_view_state(1920, 1080)
    };

    assert_eq!(detect_prompt_mode(&app, &view.ime), PromptMode::Ime);
    let scene = build_scene(&app, &view, &fonts, &theme);
    let texts = collect_texts(&scene);
    assert!(texts.iter().any(|t| t == "IME"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "微信"), "{texts:?}");
    assert!(texts.iter().any(|t| t.contains("commit IME")), "{texts:?}");
    let has_ime_underline = scene.ops.iter().any(|op| {
        matches!(op, DrawOp::Underline { color, len, .. } if *color == theme.palette.ime_underline && *len >= 12)
    });
    assert!(has_ime_underline, "IME preedit must draw ime_underline");
    assert!(scene.caret_rect.is_some());
}

#[test]
fn views_long_input_scrolls_horizontally_and_protects_caret() {
    let fonts = load_system_fonts();
    let theme = kanagawa_wave();
    let mut app = app_with_fixtures();
    app.input = "br https://example.com/very/long/repository/path/for/testing/horizontal/scroll/window/end".to_string();
    app.caret = app.input.chars().count();
    let view = default_view_state(640, 480);

    let scene = build_scene(&app, &view, &fonts, &theme);
    let (field_rect, text_x) = scene
        .hits
        .iter()
        .find_map(|z| match z.target {
            HitTarget::InputField { text_x } => Some((z.rect, text_x)),
            _ => None,
        })
        .expect("InputField hit zone");
    assert!(
        text_x < field_rect.x,
        "scrolled text_x ({text_x}) must shift left of field.x ({})",
        field_rect.x
    );
    let caret = scene.caret_rect.expect("caret_rect");
    assert!(
        caret.x >= field_rect.x && caret.x < field_rect.x + field_rect.w as i32,
        "caret {caret:?} must remain inside field {field_rect:?}"
    );
}

#[test]
fn views_command_palette_scrollbar_and_error_status() {
    let fonts = load_system_fonts();
    let theme = glass_light(88, true);
    let mut app = app_with_fixtures();
    app.input = ":a".to_string();
    app.caret = 2;
    app.palette = Some(1);
    app.status = Some((false, "unknown alias: nope".to_string()));
    let view = default_view_state(720, 260); // short viewport forces scrollbar on 7 commands

    let scene = build_scene(&app, &view, &fonts, &theme);
    let texts = collect_texts(&scene);
    assert!(texts.iter().any(|t| t == "COLON"), "{texts:?}");
    assert!(texts.iter().any(|t| t.starts_with("commands · ")), "{texts:?}");
    assert!(texts.iter().any(|t| t == "✗ "), "{texts:?}");
    assert!(texts.iter().any(|t| t.contains("unknown alias")), "{texts:?}");
    assert!(
        scene
            .hits
            .iter()
            .any(|h| matches!(h.target, HitTarget::PaletteRow(_))),
        "palette rows must emit HitTarget::PaletteRow"
    );

    // Narrow viewport with idle hints must drop whole segments (never emit partial words).
    app.palette = None;
    app.status = None;
    app.input.clear();
    let narrow = build_scene(&app, &default_view_state(340, 240), &fonts, &theme);
    assert!(
        narrow.hits.iter().any(|h| h.target == HitTarget::ScrollTrack),
        "short viewport with 5 recent rows must emit ScrollTrack"
    );
    let narrow_texts = collect_texts(&narrow);
    assert!(narrow_texts.iter().any(|t| t == "Enter"), "{narrow_texts:?}");
    assert!(
        !narrow_texts.iter().any(|t| t.contains("hide")),
        "narrow 340px status rail should drop trailing hint segments whole: {narrow_texts:?}"
    );
}

#[test]
fn views_rasterize_three_themes_1x_and_2x_and_optionally_export_pngs() {
    let fonts = load_system_fonts();
    let themes = [
        ("kanagawa", kanagawa_wave(), [18u8, 19, 25]),
        ("glass-dark", glass_dark(82, true), [26u8, 36, 56]),
        ("glass-light", glass_light(88, true), [206u8, 218, 236]),
    ];

    let out_dir = std::env::var("XC_VIEWS_OUT_DIR").ok();
    for (name, theme, backdrop_rgb) in themes {
        let (scene_main, scene_ime) = build_showcase_scenes(&fonts, &theme);

        // Verify both 1x and 2x premultiplied ARGB8888 invariants.
        for scale in [1u32, 2u32] {
            let (buf, bw, bh) = rasterize_scene_alloc(&scene_main, &fonts, scale);
            assert_eq!(bw, scene_main.logical_w * scale);
            assert_eq!(bh, scene_main.logical_h * scale);
            for &[b, g, r, a] in buf.as_chunks::<4>().0 {
                assert!(b <= a && g <= a && r <= a, "{name}@{scale}x invalid premul");
            }
        }

        if let Some(dir) = &out_dir {
            let path = Path::new(dir).join(format!("02-3-cui-bar-{name}.png"));
            write_showcase_sheet(&path, &scene_main, &scene_ime, &fonts, backdrop_rgb, 2);
        }
    }
}

fn build_showcase_scenes(fonts: &CuiFontStack, theme: &CuiTheme) -> (CuiScene, CuiScene) {
    // Top showcase: live unified query with history + app + shortcut + matched highlights + hover
    let mut app_main = app_with_fixtures();
    app_main.input = "br".to_string();
    app_main.caret = 2;
    app_main.cursor = 0;
    let view_main = CuiViewState {
        hover: Some(HitTarget::CandidateRow(2)),
        ..default_view_state(720, 480)
    };
    let scene_main = build_scene(&app_main, &view_main, fonts, theme);

    // Bottom showcase: `app ` live Chinese/English apps + active IME preedit underline + error status
    let mut app_ime = app_with_fixtures();
    app_ime.input = "app ".to_string();
    app_ime.caret = 4;
    app_ime.cursor = 1;
    let view_ime = CuiViewState {
        ime: ime::apply_preedit("微信", Some((0, 6))),
        hover: Some(HitTarget::SettingsButton),
        ..default_view_state(720, 480)
    };
    let scene_ime = build_scene(&app_ime, &view_ime, fonts, theme);
    (scene_main, scene_ime)
}

fn write_showcase_sheet(
    path: &Path,
    top: &CuiScene,
    bottom: &CuiScene,
    fonts: &CuiFontStack,
    bg: [u8; 3],
    scale: u32,
) {
    let (buf_a, aw, ah) = rasterize_scene_alloc(top, fonts, scale);
    let (buf_b, bw, bh) = rasterize_scene_alloc(bottom, fonts, scale);
    let pad = 20 * scale;
    let gap = 18 * scale;
    let canvas_w = aw.max(bw) + pad * 2;
    let canvas_h = ah + bh + pad * 2 + gap;

    let mut canvas = vec![0u8; (canvas_w as usize) * (canvas_h as usize) * 4];
    for y in 0..canvas_h {
        let t = y as f32 / canvas_h.max(1) as f32;
        let r = (bg[0] as f32 + t * 18.0).clamp(0.0, 255.0) as u8;
        let g = (bg[1] as f32 + t * 22.0).clamp(0.0, 255.0) as u8;
        let b = (bg[2] as f32 + t * 28.0).clamp(0.0, 255.0) as u8;
        for x in 0..canvas_w {
            let i = ((y as usize) * (canvas_w as usize) + x as usize) * 4;
            canvas[i] = b;
            canvas[i + 1] = g;
            canvas[i + 2] = r;
            canvas[i + 3] = 255;
        }
    }
    composite_premul(&mut canvas, canvas_w, &buf_a, aw, ah, pad, pad);
    composite_premul(&mut canvas, canvas_w, &buf_b, bw, bh, pad, pad + ah + gap);

    let rgba = argb8888_to_straight_rgba(&canvas);
    let file = File::create(path).expect("create showcase png");
    let mut enc = png::Encoder::new(BufWriter::new(file), canvas_w, canvas_h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().expect("png header");
    writer.write_image_data(&rgba).expect("png data");
}

fn composite_premul(
    dst: &mut [u8],
    dst_w: u32,
    src: &[u8],
    src_w: u32,
    src_h: u32,
    ox: u32,
    oy: u32,
) {
    for y in 0..src_h {
        for x in 0..src_w {
            let si = ((y as usize) * (src_w as usize) + x as usize) * 4;
            let sa = u32::from(src[si + 3]);
            if sa == 0 {
                continue;
            }
            let di = (((oy + y) as usize) * (dst_w as usize) + (ox + x) as usize) * 4;
            let inv = 255 - sa;
            for c in 0..3 {
                dst[di + c] =
                    (u32::from(src[si + c]) + (u32::from(dst[di + c]) * inv + 127) / 255).min(255)
                        as u8;
            }
            dst[di + 3] = 255;
        }
    }
}
