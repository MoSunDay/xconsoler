//! Liquid Glass design tokens (Dark & Light) and phase-aware Siri palettes.

use super::color::{lerp_color, rgb8, rgba8, with_alpha, VoiceColor};
use super::sdf::GlassCardStyle;

/// Surface appearance mode for the voice overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VoiceThemeMode {
    #[default]
    Dark,
    Light,
}

/// Semantic visual phase for OpenCoder full-duplex voice overlays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SiriPhase {
    #[default]
    Idle,
    OcListening,
    OcSpeaking,
    OcThinking,
    OcTts,
    OcBargeIn,
    Error,
}

/// Four-lobe luminous spectrum + accent badge colors for one Siri phase.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SiriPalette {
    pub c0: VoiceColor,
    pub c1: VoiceColor,
    pub c2: VoiceColor,
    pub c3: VoiceColor,
    pub ambient_glow: VoiceColor,
    pub badge_bg: VoiceColor,
    pub badge_border: VoiceColor,
    pub badge_fg: VoiceColor,
}

/// Complete Liquid Glass palette for the voice overlay card.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VoiceThemePalette {
    pub dark: bool,
    pub card: GlassCardStyle,
    pub subcard_bg: VoiceColor,
    pub subcard_border: VoiceColor,
    pub text_primary: VoiceColor,
    pub text_secondary: VoiceColor,
    pub text_muted: VoiceColor,
    pub chip_bg: VoiceColor,
    pub chip_hover_bg: VoiceColor,
    pub chip_border: VoiceColor,
    pub chip_fg: VoiceColor,
    pub error_fg: VoiceColor,
}

/// Builds the full [`VoiceThemePalette`] scaled by `opacity` (`0.5..=1.0`).
pub fn resolve_voice_theme(mode: VoiceThemeMode, opacity: f32) -> VoiceThemePalette {
    let op = opacity.clamp(0.5, 1.0);
    match mode {
        VoiceThemeMode::Dark => VoiceThemePalette {
            dark: true,
            card: GlassCardStyle {
                radius: 21.0,
                fill_top: with_alpha(rgb8(24, 30, 48), 0.90 * op),
                fill_bottom: with_alpha(rgb8(11, 14, 24), 0.94 * op),
                sheen_top: rgba8(255, 255, 255, 34),
                border_top: rgba8(255, 255, 255, 88),
                border_bottom: rgba8(148, 163, 184, 34),
                shadow_color: rgba8(0, 0, 0, 155),
                shadow_blur: 19.0,
                shadow_offset_y: 8.5,
                ambient_glow: None,
            },
            subcard_bg: rgba8(255, 255, 255, 16),
            subcard_border: rgba8(255, 255, 255, 30),
            text_primary: rgb8(246, 249, 255),
            text_secondary: rgba8(206, 217, 232, 236),
            text_muted: rgba8(148, 163, 184, 215),
            chip_bg: rgba8(255, 255, 255, 19),
            chip_hover_bg: rgba8(255, 255, 255, 42),
            chip_border: rgba8(255, 255, 255, 42),
            chip_fg: rgba8(216, 226, 240, 235),
            error_fg: rgb8(253, 164, 175),
        },
        VoiceThemeMode::Light => VoiceThemePalette {
            dark: false,
            card: GlassCardStyle {
                radius: 21.0,
                fill_top: with_alpha(rgb8(255, 255, 255), 0.93 * op),
                fill_bottom: with_alpha(rgb8(239, 244, 253), 0.95 * op),
                sheen_top: rgba8(255, 255, 255, 148),
                border_top: rgba8(255, 255, 255, 248),
                border_bottom: rgba8(148, 163, 184, 112),
                shadow_color: rgba8(15, 23, 42, 64),
                shadow_blur: 17.0,
                shadow_offset_y: 7.5,
                ambient_glow: None,
            },
            subcard_bg: rgba8(15, 23, 42, 12),
            subcard_border: rgba8(15, 23, 42, 26),
            text_primary: rgb8(15, 23, 42),
            text_secondary: rgba8(51, 65, 85, 238),
            text_muted: rgba8(100, 116, 139, 225),
            chip_bg: rgba8(15, 23, 42, 15),
            chip_hover_bg: rgba8(37, 99, 235, 32),
            chip_border: rgba8(15, 23, 42, 32),
            chip_fg: rgba8(51, 65, 85, 235),
            error_fg: rgb8(190, 18, 60),
        },
    }
}

/// Curated Apple-Siri-inspired iridescent palette per OpenCoder phase.
pub fn siri_palette_for(phase: SiriPhase, dark: bool) -> SiriPalette {
    let badge_alpha = if dark { 42 } else { 30 };
    let border_alpha = if dark { 95 } else { 78 };
    let glow_alpha = if dark { 52 } else { 34 };
    let make = |c0, c1, c2, c3, accent: VoiceColor, fg_dark: VoiceColor, fg_light: VoiceColor| {
        SiriPalette {
            c0,
            c1,
            c2,
            c3,
            ambient_glow: with_alpha(accent, glow_alpha as f32 / 255.0),
            badge_bg: with_alpha(accent, badge_alpha as f32 / 255.0),
            badge_border: with_alpha(accent, border_alpha as f32 / 255.0),
            badge_fg: if dark { fg_dark } else { fg_light },
        }
    };

    match phase {
        SiriPhase::OcSpeaking => make(
            rgb8(56, 189, 248),
            rgb8(168, 85, 247),
            rgb8(244, 63, 94),
            rgb8(45, 212, 191),
            rgb8(139, 92, 246),
            rgb8(233, 213, 255),
            rgb8(91, 33, 182),
        ),
        SiriPhase::OcThinking => make(
            rgb8(99, 102, 241),
            rgb8(56, 189, 248),
            rgb8(192, 132, 252),
            rgb8(129, 140, 248),
            rgb8(99, 102, 241),
            rgb8(199, 210, 254),
            rgb8(55, 48, 163),
        ),
        SiriPhase::OcListening | SiriPhase::Idle => make(
            rgb8(56, 189, 248),
            rgb8(59, 130, 246),
            rgb8(45, 212, 191),
            rgb8(129, 140, 248),
            rgb8(56, 189, 248),
            rgb8(186, 230, 253),
            rgb8(3, 105, 161),
        ),
        SiriPhase::OcTts => make(
            rgb8(16, 185, 129),
            rgb8(6, 182, 212),
            rgb8(56, 189, 248),
            rgb8(110, 231, 183),
            rgb8(16, 185, 129),
            rgb8(167, 243, 208),
            rgb8(6, 95, 70),
        ),
        SiriPhase::OcBargeIn => make(
            rgb8(244, 63, 94),
            rgb8(251, 146, 60),
            rgb8(168, 85, 247),
            rgb8(56, 189, 248),
            rgb8(244, 63, 94),
            rgb8(254, 205, 211),
            rgb8(159, 18, 57),
        ),
        SiriPhase::Error => make(
            rgb8(239, 68, 68),
            rgb8(244, 63, 94),
            rgb8(251, 113, 133),
            rgb8(185, 28, 28),
            rgb8(239, 68, 68),
            rgb8(254, 202, 202),
            rgb8(153, 27, 27),
        ),
    }
}

/// Smoothly blends two [`SiriPalette`] values (`t` in `0.0..=1.0`).
pub fn lerp_siri_palette(a: SiriPalette, b: SiriPalette, t: f32) -> SiriPalette {
    SiriPalette {
        c0: lerp_color(a.c0, b.c0, t),
        c1: lerp_color(a.c1, b.c1, t),
        c2: lerp_color(a.c2, b.c2, t),
        c3: lerp_color(a.c3, b.c3, t),
        ambient_glow: lerp_color(a.ambient_glow, b.ambient_glow, t),
        badge_bg: lerp_color(a.badge_bg, b.badge_bg, t),
        badge_border: lerp_color(a.badge_border, b.badge_border, t),
        badge_fg: lerp_color(a.badge_fg, b.badge_fg, t),
    }
}
