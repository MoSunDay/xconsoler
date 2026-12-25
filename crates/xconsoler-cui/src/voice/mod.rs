//! Pure-Rust Siri Liquid Glass voice overlay renderer for `xconsoler-cui`.
//!
//! Renders the bottom-center floating OpenCoder full-duplex card with a 3D
//! 5-lobe Siri fluid crystal orb, 4-layer holographic silk audio wave, tactile
//! clickable keycap hints, and crisp `CuiFontStack` text (zero Cairo/Pango/FFI).

pub mod anim;
pub mod canvas;
pub mod color;
pub mod fast_math;
pub mod glass;
pub mod layout;
pub mod palette;
pub mod render;
pub mod sdf;
pub mod simd_blend;
pub mod siri_orb;
pub mod siri_wave;
pub mod text_wrap;
pub mod viewmodel;

pub use anim::{
    new_voice_anim_state, step_voice_anim, unpack_audio_energy, AudioEnergy, VoiceAnimState,
    VoiceAnimStep,
};
pub use canvas::{RectF, VoiceCanvas};
pub use layout::{
    hit_test_voice_chip, layout_voice_card, VoiceBlock, VoiceCardModel, VoiceChipAction, VoiceScene,
};
pub use palette::{SiriPalette, SiriPhase, VoiceThemeMode};
pub use render::{
    new_voice_render_cache, render_voice_card_cached, VoiceFrameInput, VoiceRenderCache,
};
pub use viewmodel::{build_opencoder_card_model, OpencoderViewData};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::font::load_system_fonts;

    #[test]
    fn renders_dark_and_light_opencoder_cards_and_hit_tests_chips() {
        let fonts = load_system_fonts();
        let data = OpencoderViewData {
            phase_code: 1,
            session_open: true,
            speaking: true,
            duplex: true,
            tts_playing: false,
            turn_count: 1,
            queued_count: 0,
            live_transcript: "帮我打开浏览器查一下今天的天气",
            command: "",
            tts_text: "",
            output: "",
            last_error: "",
        };
        let model = build_opencoder_card_model(&data);
        assert_eq!(model.phase, SiriPhase::OcSpeaking);
        assert_eq!(model.hints.len(), 3);

        let mut cache = new_voice_render_cache();
        let mut anim = new_voice_anim_state();
        let energy = unpack_audio_energy(0x01_40_60_80_A0_90_70);
        let step = step_voice_anim(&mut anim, model.phase, energy, 1_000, true);

        for mode in [VoiceThemeMode::Dark, VoiceThemeMode::Light] {
            let input = VoiceFrameInput {
                theme: mode,
                opacity: 0.94,
                scale: 2.0,
                time_sec: step.time_sec,
                energy: step.energy,
                fade_alpha: 1.0,
                palette_override: step.palette_override,
                hovered_action: VoiceChipAction::None,
                blur_flush: true,
            };
            let (scene, canvas) = render_voice_card_cached(&mut cache, &model, &fonts, &input);
            assert!(scene.logical_w >= 340);
            assert!(scene.logical_h >= 100);
            assert_eq!(canvas.width, scene.logical_w * 2);
            assert_eq!(canvas.height, scene.logical_h * 2);
            assert!(canvas.pixels.iter().any(|&p| (p >> 24) > 200));

            // Click center of the first chip ("Enter 立即发送") -> Flush.
            let c0 = &scene.chips[0].rect;
            let hit = hit_test_voice_chip(scene, c0.x + c0.w * 0.5, c0.y + c0.h * 0.5);
            assert_eq!(hit, VoiceChipAction::Flush);
        }
    }
}
