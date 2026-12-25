//! Cached Liquid Glass + Siri orb/wave voice overlay renderer.

use crate::font::CuiFontStack;
use crate::scene::FontRole;

use super::anim::AudioEnergy;
use super::canvas::{draw_text_line, new_canvas, rect, reset_canvas, scale_canvas_alpha, VoiceCanvas};
use super::color::{lerp_color, with_alpha};
use super::fast_math::{logical_dirty_rect, WaveScratch};
use super::glass::{draw_animated_top_shimmer_fused, draw_liquid_glass_card, draw_mini_keycap};
use super::layout::{layout_voice_card, VoiceCardModel, VoiceChipAction, VoiceScene};
use super::palette::{
    resolve_voice_theme, siri_palette_for, SiriPalette, VoiceThemeMode, VoiceThemePalette,
};
use super::sdf::{fill_rounded_rect, stroke_rounded_rect_vgrad};
use super::siri_orb::draw_siri_orb_fused;
use super::siri_wave::draw_siri_wave_fused;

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

impl StaticCacheKey {
    #[inline]
    fn matches(&self, model: &VoiceCardModel, input: &VoiceFrameInput) -> bool {
        self.theme == input.theme
            && self.opacity_bits == input.opacity.to_bits()
            && self.scale_bits == input.scale.to_bits()
            && self.hovered_action == input.hovered_action
            && self.blur_flush == input.blur_flush
            && self.palette_override == input.palette_override
            && self.model == *model
    }
}

/// Reusable static-background + layout + wave-scratch cache so 60fps Siri
/// animation restores ONLY the 3 dynamic sub-rects (shimmer, orb, wave) instead
/// of copying the full 2.3 MB framebuffer every frame.
pub struct VoiceRenderCache {
    key: Option<StaticCacheKey>,
    pub scene: Option<VoiceScene>,
    static_canvas: VoiceCanvas,
    pub frame_canvas: VoiceCanvas,
    frame_synced: bool,
    prev_fade_bits: u32,
    wave_scratch: WaveScratch,
    /// Logical rects dirtied on the last [`render_voice_card_cached`] call
    /// (used by Wayland hosts for sub-rect `damage_buffer`).
    pub last_dirty_rects: Vec<crate::scene::Rect>,
    /// True when the entire surface changed (static rebuild or fade animation).
    pub last_full_dirty: bool,
}

pub fn new_voice_render_cache() -> VoiceRenderCache {
    VoiceRenderCache {
        key: None,
        scene: None,
        static_canvas: new_canvas(1, 1, 1.0),
        frame_canvas: new_canvas(1, 1, 1.0),
        frame_synced: false,
        prev_fade_bits: 1.0_f32.to_bits(),
        wave_scratch: WaveScratch::default(),
        last_dirty_rects: Vec::with_capacity(4),
        last_full_dirty: true,
    }
}

/// Renders `model` into `cache.frame_canvas` and returns `(scene, frame_canvas)`.
pub fn render_voice_card_cached<'a>(
    cache: &'a mut VoiceRenderCache,
    model: &VoiceCardModel,
    fonts: &CuiFontStack,
    input: &VoiceFrameInput,
) -> (&'a VoiceScene, &'a VoiceCanvas) {
    let theme = resolve_voice_theme(input.theme, input.opacity);
    let need_static = cache.scene.is_none()
        || !cache.key.as_ref().is_some_and(|k| k.matches(model, input));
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
        cache.key = Some(StaticCacheKey {
            model: model.clone(),
            theme: input.theme,
            opacity_bits: input.opacity.to_bits(),
            scale_bits: input.scale.to_bits(),
            hovered_action: input.hovered_action,
            blur_flush: input.blur_flush,
            palette_override: input.palette_override,
        });
        cache.frame_synced = false;
    }

    let fade_bits = input.fade_alpha.to_bits();
    let fading = input.fade_alpha < 0.999 || cache.prev_fade_bits != fade_bits;
    let full_copy = need_static || !cache.frame_synced || fading;

    cache.last_dirty_rects.clear();
    if full_copy {
        cache.frame_canvas.width = cache.static_canvas.width;
        cache.frame_canvas.height = cache.static_canvas.height;
        cache.frame_canvas.logical_w = cache.static_canvas.logical_w;
        cache.frame_canvas.logical_h = cache.static_canvas.logical_h;
        cache.frame_canvas.scale = cache.static_canvas.scale;
        cache.frame_canvas.pixels.resize(cache.static_canvas.pixels.len(), 0);
        cache
            .frame_canvas
            .pixels
            .copy_from_slice(&cache.static_canvas.pixels);
        cache.frame_synced = input.fade_alpha >= 0.999;
        cache.prev_fade_bits = fade_bits;
        cache.last_full_dirty = true;
    } else {
        let scene = cache.scene.as_ref().expect("populated above");
        let (lw, lh) = (cache.frame_canvas.logical_w, cache.frame_canvas.logical_h);
        if !scene.is_error {
            let shimmer_r = rect(scene.card.x, scene.card.y - 1.0, scene.card.w, 8.0);
            if let Some(dr) = logical_dirty_rect(lw, lh, shimmer_r) {
                cache.last_dirty_rects.push(dr);
            }
        }
        if scene.siri_orb {
            let hr = scene.orb_radius * 1.72;
            let orb_r = rect(
                scene.orb_center.0 - hr,
                scene.orb_center.1 - hr,
                hr * 2.0,
                hr * 2.0,
            );
            if let Some(dr) = logical_dirty_rect(lw, lh, orb_r) {
                cache.last_dirty_rects.push(dr);
            }
        }
        if let Some(wr) = scene.wave_rect {
            if let Some(dr) = logical_dirty_rect(lw, lh, wr) {
                cache.last_dirty_rects.push(dr);
            }
        }
        cache.last_full_dirty = false;
    }

    let scene = cache.scene.as_ref().expect("populated above");
    render_dynamic_layers_fused(
        &mut cache.frame_canvas,
        &cache.static_canvas,
        scene,
        &theme,
        input,
        &mut cache.wave_scratch,
    );
    if input.fade_alpha < 0.999 {
        scale_canvas_alpha(&mut cache.frame_canvas, input.fade_alpha);
    }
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

fn render_dynamic_layers_fused(
    canvas: &mut VoiceCanvas,
    bg: &VoiceCanvas,
    scene: &VoiceScene,
    theme: &VoiceThemePalette,
    input: &VoiceFrameInput,
    wave_scratch: &mut WaveScratch,
) {
    let siri = input
        .palette_override
        .unwrap_or_else(|| siri_palette_for(scene.phase, theme.dark));
    // Draw the Siri orb FIRST so shimmer and wave can blend smoothly on top of
    // the fresh orb halo inside any overlap strip instead of erasing each other.
    let orb_phys_box = if scene.siri_orb && scene.orb_radius > 2.0 {
        draw_siri_orb_fused(
            canvas,
            bg,
            scene.orb_center.0,
            scene.orb_center.1,
            scene.orb_radius,
            scene.phase,
            input.time_sec,
            input.energy,
            &siri,
            theme.dark,
        );
        let s = canvas.scale;
        let pcx = scene.orb_center.0 * s;
        let pcy = scene.orb_center.1 * s;
        let box_r = scene.orb_radius * s * 1.72;
        let x0 = (pcx - box_r).floor().max(0.0) as usize;
        let y0 = (pcy - box_r).floor().max(0.0) as usize;
        let x1 = (pcx + box_r).ceil().min(canvas.width as f32) as usize;
        let y1 = (pcy + box_r).ceil().min(canvas.height as f32) as usize;
        (x1 > x0 && y1 > y0).then_some((x0, y0, x1, y1))
    } else {
        None
    };
    if !scene.is_error {
        draw_animated_top_shimmer_fused(
            canvas,
            bg,
            scene.card,
            21.0,
            input.time_sec,
            (siri.c0, siri.c2),
            input.energy.rms,
            theme.dark,
            orb_phys_box,
        );
    }
    if let Some(wr) = scene.wave_rect {
        draw_siri_wave_fused(
            canvas,
            bg,
            wr,
            scene.phase,
            input.time_sec,
            input.energy,
            &siri,
            theme.dark,
            wave_scratch,
            orb_phys_box,
        );
    }
}
