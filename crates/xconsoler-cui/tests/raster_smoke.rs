//! Rasterizer + font-stack smoke & pixel-invariant tests (also emits a `< 20MB`
//! smoke PNG when `XC_SMOKE_PNG` is set so visual quality can be inspected).

use std::fs::File;
use std::io::BufWriter;

use xconsoler_cui::{
    argb8888_to_straight_rgba, elide_to_px, empty_scene, kanagawa_wave, load_system_fonts,
    measure_text, rasterize_scene_alloc, x_to_char_index, CuiScene, DrawOp, FontRole, Rect,
};

fn build_smoke_scene(fonts: &xconsoler_cui::CuiFontStack) -> CuiScene {
    let theme = kanagawa_wave();
    let p = theme.palette;
    let mut scene = empty_scene(640, 180);
    scene.ops.push(DrawOp::FillRoundedRect {
        rect: Rect {
            x: 0,
            y: 0,
            w: 640,
            h: 180,
        },
        radius: 8.0,
        color: p.surface,
    });
    scene.ops.push(DrawOp::StrokeRoundedRect {
        rect: Rect {
            x: 0,
            y: 0,
            w: 640,
            h: 180,
        },
        radius: 8.0,
        thickness: 1.0,
        color: p.border,
    });
    // Prompt bar + pixel-accurate caret + IME underline
    scene.ops.push(DrawOp::FillRoundedRect {
        rect: Rect {
            x: 14,
            y: 12,
            w: 612,
            h: 42,
        },
        radius: 6.0,
        color: p.surface_input,
    });
    let prompt_text = "❯ app 微信 firefox";
    let text_x = 26;
    let ime_start = text_x + measure_text(fonts, "❯ app ", 16, FontRole::Mono) as i32;
    let ime_len = measure_text(fonts, "微信", 16, FontRole::Mono);
    let caret_x = text_x + measure_text(fonts, prompt_text, 16, FontRole::Mono) as i32 + 2;
    scene.ops.push(DrawOp::TextRun {
        x: text_x,
        y: 23,
        text: prompt_text.to_string(),
        size_px: 16,
        color: p.text,
        role: FontRole::Mono,
    });
    scene.ops.push(DrawOp::CaretBlock {
        rect: Rect {
            x: caret_x,
            y: 22,
            w: 8,
            h: 20,
        },
        color: p.cursor,
    });
    scene.ops.push(DrawOp::Underline {
        x: ime_start,
        y: 44,
        len: ime_len,
        thickness: 2,
        color: p.ime_underline,
    });
    // Selected highlight row + CUI symbols + Chinese
    scene.ops.push(DrawOp::HLine {
        x: 14,
        y: 66,
        len: 612,
        thickness: 1,
        color: p.divider,
    });
    scene.ops.push(DrawOp::FillRoundedRect {
        rect: Rect {
            x: 14,
            y: 74,
            w: 612,
            h: 32,
        },
        radius: 4.0,
        color: p.row_selected,
    });
    scene.ops.push(DrawOp::VLine {
        x: 14,
        y: 76,
        len: 28,
        thickness: 3,
        color: p.accent,
    });
    scene.ops.push(DrawOp::TextRun {
        x: 26,
        y: 81,
        text: "◈ 微信  即时通讯 · WeChat [1]".to_string(),
        size_px: 15,
        color: p.text,
        role: FontRole::Mono,
    });
    scene.ops.push(DrawOp::TextRun {
        x: 26,
        y: 115,
        text: "↻ br github  ·  ↳ br baidu".to_string(),
        size_px: 15,
        color: p.text_secondary,
        role: FontRole::Mono,
    });
    scene.ops.push(DrawOp::TextRun {
        x: 26,
        y: 148,
        text: "✓ CUI 纯 Rust 自绘光栅化正常 · Enter 执行 · Esc 收起".to_string(),
        size_px: 12,
        color: p.ok,
        role: FontRole::Mono,
    });
    scene
}

#[test]
fn font_measurement_eliding_and_click_to_caret_are_accurate() {
    let fonts = load_system_fonts();
    let ascii_w = measure_text(&fonts, "firefox", 16, FontRole::Mono);
    let cjk_w = measure_text(&fonts, "微信浏览器", 16, FontRole::Mono);
    assert!(ascii_w > 30, "ascii width={ascii_w}");
    assert!(cjk_w > 50, "cjk width={cjk_w}");

    let elided = elide_to_px(&fonts, "这是一个非常长的中文命令行标题", 16, FontRole::Mono, 90);
    assert!(elided.ends_with('…'), "elided={elided:?}");
    assert!(measure_text(&fonts, &elided, 16, FontRole::Mono) <= 90);

    // Click-to-caret mapping across mixed ASCII + CJK text.
    let sample = "ab中文cd";
    assert_eq!(x_to_char_index(&fonts, sample, 16, FontRole::Mono, -5.0), 0);
    assert_eq!(x_to_char_index(&fonts, sample, 16, FontRole::Mono, 0.0), 0);
    let prefix2 = measure_text(&fonts, "ab", 16, FontRole::Mono) as f32;
    assert_eq!(
        x_to_char_index(&fonts, sample, 16, FontRole::Mono, prefix2),
        2
    );
    let prefix4 = measure_text(&fonts, "ab中文", 16, FontRole::Mono) as f32;
    assert_eq!(
        x_to_char_index(&fonts, sample, 16, FontRole::Mono, prefix4),
        4
    );
    assert_eq!(
        x_to_char_index(&fonts, sample, 16, FontRole::Mono, 9999.0),
        sample.chars().count()
    );
}

#[test]
fn rasterize_scene_respects_premultiplied_invariants_and_hidpi_scaling() {
    let fonts = load_system_fonts();
    let scene = build_smoke_scene(&fonts);

    for scale in [1u32, 2u32] {
        let (buf, bw, bh) = rasterize_scene_alloc(&scene, &fonts, scale);
        assert_eq!((bw, bh), (scene.logical_w * scale, scene.logical_h * scale));
        assert_eq!(buf.len(), (bw * bh * 4) as usize);

        // Premultiplied invariant: every channel <= alpha.
        let mut non_empty = 0usize;
        for &[b, g, r, a] in buf.as_chunks::<4>().0 {
            assert!(
                b <= a && g <= a && r <= a,
                "invalid premul pixel ({r},{g},{b},{a})"
            );
            if a > 0 {
                non_empty += 1;
            }
        }
        assert!(non_empty > (bw * bh / 2) as usize);

        if scale == 2 {
            if let Ok(out_path) = std::env::var("XC_SMOKE_PNG") {
                let rgba = argb8888_to_straight_rgba(&buf);
                let file = File::create(&out_path).expect("create smoke png");
                let mut enc = png::Encoder::new(BufWriter::new(file), bw, bh);
                enc.set_color(png::ColorType::Rgba);
                enc.set_depth(png::BitDepth::Eight);
                let mut writer = enc.write_header().expect("png header");
                writer.write_image_data(&rgba).expect("png data");
            }
        }
    }
}

#[test]
fn undersized_output_buffer_does_not_panic_on_op0_fast_path() {
    let fonts = load_system_fonts();
    let scene = build_smoke_scene(&fonts);
    // Deliberately undersized buffer (half the required bytes): must not panic.
    let mut small = vec![0u8; 256];
    let _ = xconsoler_cui::rasterize_scene(&scene, &fonts, 2, &mut small);
}

#[test]
fn voice_px_wrap_preserves_mid_paragraph_words() {
    use xconsoler_cui::voice::{layout_voice_card, SiriPhase, VoiceBlock, VoiceCardModel};

    let fonts = load_system_fonts();
    let wide_text = "MMMMMWWWWWMMMMMWWWWWMMMMMWWWWWMMMMMWWWWWMMMMMWWWWW TAILWORD";
    let model = VoiceCardModel {
        phase: SiriPhase::OcListening,
        badge: "听写".to_string(),
        hints: vec![],
        blocks: vec![VoiceBlock {
            label: "听写：".to_string(),
            body: wide_text.to_string(),
            max_lines: 4,
            keep_tail: false,
            primary: true,
        }],
        siri_orb: true,
        is_error: false,
    };
    let scene = layout_voice_card(&model, &fonts, false);
    let joined: String = scene.blocks[0]
        .lines
        .iter()
        .map(|(l, _, _)| l.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        joined.contains("TAILWORD") && !joined.contains('…'),
        "pixel wrapping must not delete mid-paragraph text: {joined:?}"
    );
}

#[test]
fn incremental_dirty_rect_raster_matches_full_raster_pixel_for_pixel() {
    use xconsoler_core::state;
    use xconsoler_core::storage::Store;
    use xconsoler_cui::{
        build_scene, default_view_state, diff_scene_damage, glass_dark, rasterize_scene,
        rasterize_scene_regions,
    };

    let fonts = load_system_fonts();
    let theme = glass_dark(88, false);
    let mut app = state::new(Store::default(), false);
    app.input = "br".to_string();

    let mut view_a = default_view_state(720, 420);
    view_a.caret_visible = true;
    let mut view_b = default_view_state(720, 420);
    view_b.caret_visible = false;

    let scene_a = build_scene(&app, &view_a, &fonts, &theme);
    let scene_b = build_scene(&app, &view_b, &fonts, &theme);
    let damages = diff_scene_damage(&scene_a, &scene_b).expect("small dirty rect for caret blink");
    assert!(!damages.is_empty());

    let scale = 2u32;
    let len = (scene_a.logical_w * scale * scene_a.logical_h * scale * 4) as usize;
    let mut inc_buf = vec![0u8; len];
    let mut full_buf = vec![0u8; len];
    rasterize_scene(&scene_a, &fonts, scale, &mut inc_buf);
    rasterize_scene_regions(&scene_b, &fonts, scale, &mut inc_buf, &damages);
    rasterize_scene(&scene_b, &fonts, scale, &mut full_buf);
    assert_eq!(inc_buf, full_buf, "incremental caret blink must be pixel-exact with full raster");

    // Cursor move down between rows must also be pixel-exact.
    app.cursor = 1;
    let scene_c = build_scene(&app, &view_b, &fonts, &theme);
    let damages_c = diff_scene_damage(&scene_b, &scene_c).expect("row-move dirty rect");
    rasterize_scene_regions(&scene_c, &fonts, scale, &mut inc_buf, &damages_c);
    rasterize_scene(&scene_c, &fonts, scale, &mut full_buf);
    assert_eq!(inc_buf, full_buf, "incremental row selection must be pixel-exact with full raster");
}

#[test]
fn voice_cached_shimmer_has_zero_burn_in_across_frames() {
    use xconsoler_cui::voice::{
        new_voice_render_cache, render_voice_card_cached, AudioEnergy, SiriPhase, VoiceBlock,
        VoiceCardModel, VoiceChipAction, VoiceFrameInput, VoiceThemeMode,
    };

    let fonts = load_system_fonts();
    let model = VoiceCardModel {
        phase: SiriPhase::OcListening,
        badge: "听写中".to_string(),
        hints: vec![("Enter 发送".into(), VoiceChipAction::Flush)],
        blocks: vec![VoiceBlock {
            label: "听写".into(),
            body: "测试顶部光带无残影".into(),
            max_lines: 2,
            keep_tail: true,
            primary: true,
        }],
        siri_orb: true,
        is_error: false,
    };
    let energy = AudioEnergy {
        rms: 0.5,
        peak: 0.8,
        bands: [0.4, 0.5, 0.4, 0.3],
        voiced: true,
        is_tts: false,
    };
    let mut cached = new_voice_render_cache();
    for step in 0..8 {
        let input = VoiceFrameInput {
            theme: VoiceThemeMode::Dark,
            opacity: 0.88,
            scale: 2.0,
            time_sec: step as f32 * 0.35,
            energy,
            fade_alpha: 1.0,
            palette_override: None,
            hovered_action: VoiceChipAction::None,
            blur_flush: false,
        };
        let _ = render_voice_card_cached(&mut cached, &model, &fonts, &input);
    }
    let final_input = VoiceFrameInput {
        theme: VoiceThemeMode::Dark,
        opacity: 0.88,
        scale: 2.0,
        time_sec: 3.1,
        energy,
        fade_alpha: 1.0,
        palette_override: None,
        hovered_action: VoiceChipAction::None,
        blur_flush: false,
    };
    let (_, inc_canvas) = render_voice_card_cached(&mut cached, &model, &fonts, &final_input);
    let mut fresh = new_voice_render_cache();
    let (_, fresh_canvas) = render_voice_card_cached(&mut fresh, &model, &fonts, &final_input);
    assert_eq!(
        inc_canvas.pixels, fresh_canvas.pixels,
        "cached dynamic voice card must match a cold render pixel-for-pixel (no shimmer burn-in)"
    );
}

#[test]
fn voice_keep_tail_left_elides_and_preserves_latest_speech() {
    use xconsoler_cui::voice::{layout_voice_card, SiriPhase, VoiceBlock, VoiceCardModel};

    let fonts = load_system_fonts();
    let long_body = "第一段很长的历史语音内容 ".repeat(16) + "LATEST_TOKEN_END";
    let model = VoiceCardModel {
        phase: SiriPhase::OcListening,
        badge: "听写".to_string(),
        hints: vec![],
        blocks: vec![VoiceBlock {
            label: "听写：".to_string(),
            body: long_body,
            max_lines: 2,
            keep_tail: true,
            primary: true,
        }],
        siri_orb: true,
        is_error: false,
    };
    let scene = layout_voice_card(&model, &fonts, false);
    assert_eq!(scene.blocks[0].lines.len(), 2);
    assert!(
        scene.blocks[0].lines[0].0.starts_with('…'),
        "keep_tail first line must left-elide with leading ellipsis: {:?}",
        scene.blocks[0].lines
    );
    let joined: String = scene.blocks[0]
        .lines
        .iter()
        .map(|(l, _, _)| l.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        joined.contains("LATEST_TOKEN_END"),
        "keep_tail must preserve latest trailing tokens: {joined:?}"
    );
}

#[test]
fn negative_x_scrolled_text_run_diff_is_pixel_exact() {
    use xconsoler_cui::{diff_scene_damage, rasterize_scene, rasterize_scene_regions, Rgba};
    let fonts = load_system_fonts();
    let make = |text: &str| {
        let mut s = empty_scene(300, 48);
        s.ops.push(DrawOp::FillRect {
            rect: Rect { x: 0, y: 0, w: 300, h: 48 },
            color: Rgba { r: 20, g: 22, b: 28, a: 255 },
        });
        s.ops.push(DrawOp::ClipPush {
            rect: Rect { x: 20, y: 8, w: 260, h: 32 },
        });
        s.ops.push(DrawOp::TextRun {
            x: -140,
            y: 14,
            text: text.to_string(),
            size_px: 14,
            color: Rgba { r: 230, g: 230, b: 240, a: 255 },
            role: FontRole::Mono,
        });
        s.ops.push(DrawOp::ClipPop);
        s
    };
    let a = make("0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ_TAIL_A");
    let b = make("0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ_TAIL_B");
    let rects = diff_scene_damage(&a, &b).expect("scrolled text diff");
    let mut inc = vec![0u8; 300 * 48 * 4];
    let mut full = vec![0u8; 300 * 48 * 4];
    rasterize_scene(&a, &fonts, 1, &mut inc);
    rasterize_scene_regions(&b, &fonts, 1, &mut inc, &rects);
    rasterize_scene(&b, &fonts, 1, &mut full);
    assert_eq!(inc, full, "negative-x scrolled text damage must cover visible right tail");
}
