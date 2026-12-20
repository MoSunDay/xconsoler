//! Cached Liquid Glass + Siri orb/wave voice overlay renderer.

use crate::font::CuiFontStack;
use crate::scene::FontRole;

use super::anim::AudioEnergy;
use super::canvas::{draw_text_line, new_canvas, reset_canvas, scale_canvas_alpha, VoiceCanvas};
use super::color::{lerp_color, with_alpha};
use super::glass::{draw_animated_top_shimmer, draw_liquid_glass_card, draw_mini_keycap};
use super::layout::{layout_voice_card, VoiceCardModel, VoiceChipAction, VoiceScene};
use super::palette::{
    resolve_voice_theme, siri_palette_for, SiriPalette, VoiceThemeMode, VoiceThemePalette,
};
use super::sdf::{fill_rounded_rect, stroke_rounded_rect_vgrad};
use super::siri_orb::draw_siri_orb;
use super::siri_wave::draw_siri_wave;

/// Frame rendering inputs for [`render_voice_card_cached`].
#[derive(Debug, Clone, Copy)]
pub struct VoiceFrameInput {
    pub theme: VoiceThemeMode,
    pub opacity: f32,
    pub scale: f32,
    pub time_sec: f32,
    pub energy: AudioEnergy,
    pub fade_alpha: f32,
    pub palette_override: Option<SiriPalette>,
    pub hovered_action: VoiceChipAction,
    pub blur_flush: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct StaticCacheKey {
    model: VoiceCardModel,
    theme: VoiceThemeMode,
    opacity_bits: u32,
    scale_bits: u32,
    hovered_action: VoiceChipAction,
    blur_flush: bool,
    palette_override: Option<SiriPalette>,
}

/// Reusable static-background + layout cache so 60fps Siri animation only
/// redraws the top shimmer, 3D orb, and 4-layer silk wave on top of a cached card.
pub struct VoiceRenderCache {
    key: Option<StaticCacheKey>,
    pub scene: Option<VoiceScene>,
    static_canvas: VoiceCanvas,
    pub frame_canvas: VoiceCanvas,
}

pub fn new_voice_render_cache() -> VoiceRenderCache {
    VoiceRenderCache {
        key: None,
        scene: None,
        static_canvas: new_canvas(1, 1, 1.0),
        frame_canvas: new_canvas(1, 1, 1.0),
    }
}

/// Renders `model` into `cache.frame_canvas` and returns `(scene, frame_canvas)`.
pub fn render_voice_card_cached<'a>(
    cache: &'a mut VoiceRenderCache,
    model: &VoiceCardModel,
    fonts: &CuiFontStack,
    input: &VoiceFrameInput,
) -> (&'a VoiceScene, &'a VoiceCanvas) {
    let key = StaticCacheKey {
        model: model.clone(),
        theme: input.theme,
        opacity_bits: input.opacity.to_bits(),
        scale_bits: input.scale.to_bits(),
        hovered_action: input.hovered_action,
        blur_flush: input.blur_flush,
        palette_override: input.palette_override,
    };
    let theme = resolve_voice_theme(input.theme, input.opacity);
    let need_static = cache.key.as_ref() != Some(&key) || cache.scene.is_none();
    if need_static {
        let scene = layout_voice_card(model, fonts, input.blur_flush);
        reset_canvas(
            &mut cache.static_canvas,
            scene.logical_w,
            scene.logical_h,
            input.scale,
        );
        render_static_card(&mut cache.static_canvas, &scene, fonts, &theme, input);
        cache.scene = Some(scene);
        cache.key = Some(key);
    }

    cache.frame_canvas.width = cache.static_canvas.width;
    cache.frame_canvas.height = cache.static_canvas.height;
    cache.frame_canvas.logical_w = cache.static_canvas.logical_w;
    cache.frame_canvas.logical_h = cache.static_canvas.logical_h;
    cache.frame_canvas.scale = cache.static_canvas.scale;
    cache.frame_canvas.pixels.clear();
    cache
        .frame_canvas
        .pixels
        .extend_from_slice(&cache.static_canvas.pixels);

    let scene = cache.scene.as_ref().expect("populated above");
    render_dynamic_layers(&mut cache.frame_canvas, scene, &theme, input);
    scale_canvas_alpha(&mut cache.frame_canvas, input.fade_alpha);
    (scene, &cache.frame_canvas)
}

fn render_static_card(
    canvas: &mut VoiceCanvas,
    scene: &VoiceScene,
    fonts: &CuiFontStack,
    theme: &VoiceThemePalette,
    input: &VoiceFrameInput,
) {
    let siri = input
        .palette_override
        .unwrap_or_else(|| siri_palette_for(scene.phase, theme.dark));
    let mut card_style = theme.card;
    card_style.radius = 21.0;
    card_style.ambient_glow = Some(siri.ambient_glow);
    card_style.border_top = lerp_color(card_style.border_top, siri.c0, 0.28);
    draw_liquid_glass_card(
        canvas,
        scene.card,
        &card_style,
        theme.dark,
        siri.c0,
        input.blur_flush,
    );

    fill_rounded_rect(canvas, scene.badge_rect, 12.0, siri.badge_bg);
    stroke_rounded_rect_vgrad(
        canvas,
        scene.badge_rect,
        12.0,
        1.0,
        siri.badge_border,
        with_alpha(siri.badge_border, 0.42),
    );
    draw_text_line(
        canvas,
        fonts,
        scene.badge_pos,
        &scene.badge,
        13.0,
        FontRole::Ui,
        siri.badge_fg,
    );

    for chip in &scene.chips {
        let hovered = chip.action != VoiceChipAction::None && chip.action == input.hovered_action;
        let bg = if hovered {
            theme.chip_hover_bg
        } else {
            theme.chip_bg
        };
        if let Some((krect, ref ktext, kpos)) = chip.keycap {
            draw_mini_keycap(
                canvas,
                krect,
                bg,
                theme.chip_border,
                with_alpha(theme.chip_border, 0.35),
                theme.dark,
            );
            draw_text_line(
                canvas,
                fonts,
                kpos,
                ktext,
                11.0,
                FontRole::Mono,
                theme.text_primary,
            );
            draw_text_line(
                canvas,
                fonts,
                chip.text_pos,
                &chip.text,
                11.0,
                FontRole::Ui,
                if hovered {
                    theme.text_primary
                } else {
                    theme.text_muted
                },
            );
        } else {
            fill_rounded_rect(canvas, chip.rect, 6.5, bg);
            stroke_rounded_rect_vgrad(
                canvas,
                chip.rect,
                6.5,
                0.8,
                theme.chip_border,
                with_alpha(theme.chip_border, 0.35),
            );
            draw_text_line(
                canvas,
                fonts,
                chip.text_pos,
                &chip.text,
                11.0,
                FontRole::Ui,
                theme.chip_fg,
            );
        }
    }

    for blk in &scene.blocks {
        fill_rounded_rect(canvas, blk.card, 11.0, theme.subcard_bg);
        stroke_rounded_rect_vgrad(
            canvas,
            blk.card,
            11.0,
            0.85,
            theme.subcard_border,
            with_alpha(theme.subcard_border, 0.35),
        );
        if !blk.label.is_empty() {
            let label_fg = if scene.is_error {
                theme.error_fg
            } else {
                siri.badge_fg
            };
            draw_text_line(
                canvas,
                fonts,
                blk.label_pos,
                &blk.label,
                13.0,
                FontRole::Ui,
                label_fg,
            );
        }
        let body_fg = if scene.is_error {
            theme.error_fg
        } else if blk.primary {
            theme.text_primary
        } else {
            theme.text_secondary
        };
        for (line, lx, ly) in &blk.lines {
            draw_text_line(canvas, fonts, (*lx, *ly), line, 14.0, FontRole::Ui, body_fg);
        }
    }
}

fn render_dynamic_layers(
    canvas: &mut VoiceCanvas,
    scene: &VoiceScene,
    theme: &VoiceThemePalette,
    input: &VoiceFrameInput,
) {
    let siri = input
        .palette_override
        .unwrap_or_else(|| siri_palette_for(scene.phase, theme.dark));
    if !scene.is_error {
        draw_animated_top_shimmer(
            canvas,
            scene.card,
            21.0,
            input.time_sec,
            (siri.c0, siri.c2),
            input.energy.rms,
            theme.dark,
        );
    }
    if scene.siri_orb {
        draw_siri_orb(
            canvas,
            scene.orb_center.0,
            scene.orb_center.1,
            scene.orb_radius,
            scene.phase,
            input.time_sec,
            input.energy,
            &siri,
            theme.dark,
        );
    }
    if let Some(wr) = scene.wave_rect {
        draw_siri_wave(
            canvas,
            wr,
            scene.phase,
            input.time_sec,
            input.energy,
            &siri,
            theme.dark,
        );
    }
}
