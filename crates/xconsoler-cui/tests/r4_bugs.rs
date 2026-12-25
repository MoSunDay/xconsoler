//! Round-4 regression tests for `xconsoler-cui` bug fixes.

use xconsoler_core::input::PointerEvent;
use xconsoler_core::platform::Platform;
use xconsoler_core::state;
use xconsoler_core::storage::Store;
use xconsoler_cui::font::load_system_fonts;
use xconsoler_cui::pointer_interaction::apply_pointer;
use xconsoler_cui::raster_damage::diff_scene_damage;
use xconsoler_cui::scene::{CuiScene, DrawOp, Rect};
use xconsoler_cui::theme::{self, Rgba};
use xconsoler_cui::views::CuiViewState;
use xconsoler_cui::voice::palette::siri_palette_for;
use xconsoler_cui::voice::siri_orb::draw_siri_orb_fused;
use xconsoler_cui::voice::{
    build_opencoder_card_model, layout_voice_card, AudioEnergy, OpencoderViewData, SiriPhase,
    VoiceCanvas,
};

#[test]
fn diff_scene_damage_does_not_resurrect_clip_after_9_level_spill() {
    let small = Rect {
        x: 0,
        y: 0,
        w: 10,
        h: 10,
    };
    let mut base_ops = Vec::new();
    for _ in 0..9 {
        base_ops.push(DrawOp::ClipPush { rect: small });
    }
    for _ in 0..9 {
        base_ops.push(DrawOp::ClipPop);
    }
    let changed_rect = Rect {
        x: 100,
        y: 100,
        w: 50,
        h: 50,
    };
    let mut prev_ops = base_ops.clone();
    prev_ops.push(DrawOp::FillRect {
        rect: changed_rect,
        color: Rgba {
            r: 10,
            g: 20,
            b: 30,
            a: 255,
        },
    });
    let mut next_ops = base_ops;
    next_ops.push(DrawOp::FillRect {
        rect: changed_rect,
        color: Rgba {
            r: 200,
            g: 210,
            b: 220,
            a: 255,
        },
    });
    let prev = CuiScene {
        logical_w: 400,
        logical_h: 300,
        ops: prev_ops,
        hits: vec![],
        caret_rect: None,
    };
    let next = CuiScene {
        logical_w: 400,
        logical_h: 300,
        ops: next_ops,
        hits: vec![],
        caret_rect: None,
    };
    let dmg = diff_scene_damage(&prev, &next).expect("partial damage");
    assert!(
        !dmg.is_empty(),
        "popped 8th clip must not be resurrected to drop dirty rect at (100,100)"
    );
    assert!(dmg.iter().any(|r| r.x <= 100 && r.x + r.w as i32 >= 150));
}

#[test]
fn extreme_scroll_delta_saturates_without_panic_or_wrap() {
    let mut store = Store::default();
    for i in 0..5 {
        xconsoler_core::history::record(&mut store, "br", &format!("https://ex.com/{i}"), 10 + i);
    }
    let mut app = state::new(store, false);
    app.cursor = 2;
    let mut view = CuiViewState::default();
    let scene = CuiScene::default();
    let fonts = load_system_fonts();
    let th = theme::kanagawa_wave();
    let dir = std::env::temp_dir().join(format!("xc-cui-r4-scroll-{}", std::process::id()));
    let path = dir.join("store.json");
    let _ = apply_pointer(
        &mut app,
        &mut view,
        &scene,
        &fonts,
        &th,
        PointerEvent::Scroll {
            x: 10.0,
            y: 10.0,
            delta_x: 0.0,
            delta_y: 1e20,
            discrete: true,
        },
        Platform::Linux,
        &path,
    );
    assert_eq!(app.cursor, 4, "extreme positive scroll should clamp to max_idx");
}

#[test]
fn voice_layout_wraps_repeated_closing_punctuation_and_orb_keeps_ripple_halo() {
    let fonts = load_system_fonts();
    let dots = format!("确认中{}", "！".repeat(50));
    let data = OpencoderViewData {
        phase_code: 3,
        session_open: true,
        speaking: false,
        duplex: true,
        tts_playing: true,
        turn_count: 1,
        queued_count: 0,
        live_transcript: "",
        command: "",
        tts_text: "",
        output: &dots,
        last_error: "",
    };
    let model = build_opencoder_card_model(&data);
    let scene = layout_voice_card(&model, &fonts, true);
    assert!(
        scene.blocks.iter().any(|b| b.lines.len() >= 2),
        "repeated closing punctuation must wrap instead of overflowing 520px card"
    );

    // Siri orb near_edge && near_ripple must not punch a dark bg-only cutout ring at r ≈ 1.06.
    let bg = VoiceCanvas {
        width: 160,
        height: 160,
        logical_w: 80,
        logical_h: 80,
        scale: 2.0,
        pixels: vec![0xFF10_141C; 160 * 160],
    };
    let mut dst = bg.clone();
    let pal = siri_palette_for(SiriPhase::OcSpeaking, true);
    let energy = AudioEnergy {
        rms: 0.6,
        peak: 0.7,
        bands: [0.5; 4],
        voiced: true,
        is_tts: true,
    };
    draw_siri_orb_fused(
        &mut dst,
        &bg,
        40.0,
        40.0,
        22.0,
        SiriPhase::OcSpeaking,
        0.05,
        energy,
        &pal,
        true,
    );
    let sample_px = dst.pixels[80 * 160 + 129];
    assert_ne!(
        sample_px, bg.pixels[80 * 160 + 129],
        "orb halo+ripple at r≈1.06 must not fall back to raw bg cutout"
    );
}
