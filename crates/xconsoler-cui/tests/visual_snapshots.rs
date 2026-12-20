//! Deterministic 6-scenario visual snapshot regression suite for
//! `xconsoler-cui` (pure-Rust self-drawn CUI renderer, zero system widgets).
//!
//! Set `XC_SNAPSHOT_DIR=/path` to export all rendered 2x HiDPI PNGs:
//! 1. `01-kanagawa-main.png`      — Kanagawa Wave dark main bar
//! 2. `02-glass-dark-main.png`    — LinuxRUI Glass dark main bar
//! 3. `03-glass-light-main.png`   — LinuxRUI Glass light main bar
//! 4. `04-ime-preedit.png`        — Chinese IME preedit underline & badge
//! 5. `05-apps-history-mix.png`   — Live app search + history mixed candidates
//! 6. `06-command-palette.png`    — `/` slash command palette + scrollbar
//! 7. `07-settings-table.png`     — `/settings` expanded alias/shortcut table
//! 8. `08-settings-form.png`      — `/settings` inline form wizard + IME + error

use std::fs::{self, File};
use std::io::BufWriter;
use std::path::Path;

use xconsoler_core::history;
use xconsoler_core::hooks::{build_app_meta, AppCandidateMeta};
use xconsoler_core::ime;
use xconsoler_core::input::{key_press, KeyCode, KeyMods};
use xconsoler_core::platform::Platform;
use xconsoler_core::settings;
use xconsoler_core::state::{self, App, Mode};
use xconsoler_core::storage::Store;
use xconsoler_cui::{
    argb8888_to_straight_rgba, build_scene, default_view_state, glass_dark, glass_light,
    kanagawa_wave, load_system_fonts, rasterize_scene_alloc, CuiFontStack, CuiScene, CuiTheme,
    CuiViewState, DrawOp,
};

fn mk_app(id: &str, name: &str, generic: &str, exec: &str, kw: &[&str]) -> AppCandidateMeta {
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

fn fixture_app() -> App {
    let mut store = Store::default();
    if let Some(br) = store.aliases.iter_mut().find(|a| a.name == "br") {
        br.shortcuts
            .insert("gh".to_string(), "https://github.com/MoSunDay/xconsoler".to_string());
        br.shortcuts
            .insert("docs".to_string(), "https://docs.rs".to_string());
    }
    for (i, (a, q)) in [
        ("app", "微信"),
        ("br", "gh"),
        ("cd", "/home/m/linuxrui"),
        ("app", "firefox"),
        ("pw", "github"),
    ]
    .into_iter()
    .enumerate()
    {
        history::record(&mut store, a, q, (i + 1) as u64);
    }
    let mut app = state::new(store, false);
    state::set_apps(
        &mut app,
        vec![
            mk_app("wechat.desktop", "微信", "即时通讯 · WeChat", "wechat", &["wx", "weixin"]),
            mk_app("firefox.desktop", "Firefox", "Web Browser", "firefox", &["ff", "browser"]),
            mk_app("foot.desktop", "Foot", "Wayland Terminal", "foot", &["term", "terminal"]),
            mk_app("code.desktop", "VS Code", "Code Editor", "code", &["vscode", "editor"]),
        ],
    );
    app
}

fn assert_scene_and_pixels(
    name: &str,
    scene: &CuiScene,
    fonts: &CuiFontStack,
    scale: u32,
    out_dir: Option<&Path>,
    filename: &str,
) {
    assert!(scene.logical_w >= 480 && scene.logical_h >= 60, "{name}: tiny scene");
    if let Some(cr) = scene.caret_rect {
        assert!(
            cr.x >= 0
                && cr.y >= 0
                && cr.x + cr.w as i32 <= scene.logical_w as i32
                && cr.y + cr.h as i32 <= scene.logical_h as i32,
            "{name}: caret_rect {cr:?} out of bounds ({}x{})",
            scene.logical_w,
            scene.logical_h
        );
    }
    for hit in &scene.hits {
        let r = hit.rect;
        assert!(
            r.w > 0
                && r.h > 0
                && r.x >= 0
                && r.y >= 0
                && r.x + r.w as i32 <= scene.logical_w as i32
                && r.y + r.h as i32 <= scene.logical_h as i32,
            "{name}: hit {:?} out of bounds ({}x{})",
            hit,
            scene.logical_w,
            scene.logical_h
        );
    }
    let text_count = scene
        .ops
        .iter()
        .filter(|op| matches!(op, DrawOp::TextRun { text, .. } if !text.is_empty()))
        .count();
    assert!(text_count >= 2, "{name}: expected visible text runs");

    let (buf, pw, ph) = rasterize_scene_alloc(scene, fonts, scale);
    assert_eq!((pw, ph), (scene.logical_w * scale, scene.logical_h * scale));
    let mut opaque_or_lit = 0usize;
    let mut distinct_rgb = 0usize;
    let sample_px = [buf[0], buf[1], buf[2], buf[3]];
    for px in buf.as_chunks::<4>().0 {
        let (b, g, r, a) = (px[0], px[1], px[2], px[3]);
        assert!(
            r <= a && g <= a && b <= a,
            "{name}: premultiplied Argb8888 invariant violated ({r},{g},{b},{a})"
        );
        if a > 0 {
            opaque_or_lit += 1;
        }
        if *px != sample_px {
            distinct_rgb += 1;
        }
    }
    assert!(opaque_or_lit > (pw * ph) as usize / 2, "{name}: frame mostly empty");
    assert!(distinct_rgb > 1500, "{name}: insufficient ink/contrast pixels ({distinct_rgb})");

    if let Some(dir) = out_dir {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(filename);
        let rgba = argb8888_to_straight_rgba(&buf);
        let file = File::create(&path).unwrap();
        let mut enc = png::Encoder::new(BufWriter::new(file), pw, ph);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().unwrap();
        writer.write_image_data(&rgba).unwrap();
    }
}

fn render_case(
    name: &str,
    app: &App,
    view: &CuiViewState,
    theme: &CuiTheme,
    fonts: &CuiFontStack,
    out_dir: Option<&Path>,
    filename: &str,
) {
    let scene = build_scene(app, view, fonts, theme);
    assert_scene_and_pixels(name, &scene, fonts, 2, out_dir, filename);
}

#[test]
fn six_core_cui_visual_snapshots_are_valid_and_untruncated() {
    let fonts = load_system_fonts();
    let out_dir = std::env::var_os("XC_SNAPSHOT_DIR").map(std::path::PathBuf::from);
    let out_ref = out_dir.as_deref();
    let base_view = default_view_state(760, 480);

    // 1. Kanagawa dark main bar
    let app_main = fixture_app();
    render_case("kanagawa-main", &app_main, &base_view, &kanagawa_wave(), &fonts, out_ref, "01-kanagawa-main.png");

    // 2. Glass dark & light main bars
    render_case("glass-dark-main", &app_main, &base_view, &glass_dark(78, true), &fonts, out_ref, "02-glass-dark-main.png");
    render_case("glass-light-main", &app_main, &base_view, &glass_light(86, true), &fonts, out_ref, "03-glass-light-main.png");

    // 3. Chinese IME preedit state
    let mut app_ime = fixture_app();
    app_ime.input = "app ".to_string();
    app_ime.caret = 4;
    let mut ime_view = base_view.clone();
    ime_view.ime = ime::apply_preedit("weixin", Some((0, 6)));
    render_case("ime-preedit", &app_ime, &ime_view, &glass_dark(78, true), &fonts, out_ref, "04-ime-preedit.png");

    // 4. Live app search + history mixed candidates (`wx` matching 微信 + history)
    let mut app_mix = fixture_app();
    app_mix.input = "wx".to_string();
    app_mix.caret = 2;
    render_case("apps-history-mix", &app_mix, &base_view, &glass_dark(78, true), &fonts, out_ref, "05-apps-history-mix.png");

    // 5. `/` command palette + scrollbar
    let mut app_pal = fixture_app();
    app_pal.input = ":a".to_string();
    app_pal.caret = 2;
    app_pal.palette = Some(1);
    render_case("command-palette", &app_pal, &base_view, &glass_dark(78, true), &fonts, out_ref, "06-command-palette.png");

    // 6a. `/settings` expanded table
    let mut app_set = fixture_app();
    let st = settings::toggle_expand_row(&settings::new_for(Platform::Linux), &app_set.store, 0);
    app_set.mode = Mode::Settings(Box::new(st));
    render_case("settings-table", &app_set, &base_view, &glass_dark(78, true), &fonts, out_ref, "07-settings-table.png");

    // 6b. `/settings` inline form wizard with validation error & IME preedit
    let mut app_form = fixture_app();
    let mut st_form = settings::open_new_alias(&settings::new_for(Platform::Linux));
    st_form = settings::insert_form_text(&st_form, "br");
    let (st_form, next_store, _) = settings::handle_key(
        &st_form,
        &app_form.store,
        key_press(KeyCode::Enter, KeyMods::default()),
    );
    app_form.store = next_store;
    app_form.mode = Mode::Settings(Box::new(st_form));
    let mut form_view = base_view;
    form_view.ime = ime::apply_preedit("快捷", Some((0, 6)));
    render_case("settings-form", &app_form, &form_view, &glass_dark(78, true), &fonts, out_ref, "08-settings-form.png");
}
