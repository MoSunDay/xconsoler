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
