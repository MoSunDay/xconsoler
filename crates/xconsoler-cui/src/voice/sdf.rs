//! Analytical Signed-Distance-Field (SDF) 2D vector primitives for the voice overlay.

use super::canvas::{blend_px, RectF, VoiceCanvas};
use super::color::{lerp_color, VoiceColor};

/// Signed distance from `(px, py)` (relative to center) to a rounded box.
#[inline]
pub fn sd_rounded_box(px: f32, py: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let r = r.clamp(0.0, hx.min(hy));
    let qx = px.abs() - (hx - r);
    let qy = py.abs() - (hy - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    let outside = (ox * ox + oy * oy).sqrt();
    let inside = qx.max(qy).min(0.0);
    outside + inside - r
}

/// Smooth analytical AA coverage from signed distance `d` in physical pixels.
#[inline]
pub fn sdf_cov(d_px: f32) -> f32 {
    (0.5 - d_px).clamp(0.0, 1.0)
}

pub fn phys_bounds(canvas: &VoiceCanvas, r: RectF, pad_logical: f32) -> (u32, u32, u32, u32) {
    let s = canvas.scale;
    let x0 = ((r.x - pad_logical) * s).floor().max(0.0) as u32;
    let y0 = ((r.y - pad_logical) * s).floor().max(0.0) as u32;
    let x1 = ((r.x + r.w + pad_logical) * s)
        .ceil()
        .clamp(0.0, canvas.width as f32) as u32;
    let y1 = ((r.y + r.h + pad_logical) * s)
        .ceil()
        .clamp(0.0, canvas.height as f32) as u32;
    (x0, y0, x1, y1)
}

pub fn fill_rounded_rect(canvas: &mut VoiceCanvas, r: RectF, radius: f32, color: VoiceColor) {
    if r.w <= 0.0 || r.h <= 0.0 || color.a <= 0.0002 {
        return;
    }
    let s = canvas.scale;
    let cx = (r.x + r.w * 0.5) * s;
    let cy = (r.y + r.h * 0.5) * s;
    let hx = r.w * 0.5 * s;
    let hy = r.h * 0.5 * s;
    let rp = radius * s;
    let (x0, y0, x1, y1) = phys_bounds(canvas, r, 1.5);
    for py in y0..y1 {
        let dy = py as f32 + 0.5 - cy;
        for px in x0..x1 {
            let cov = sdf_cov(sd_rounded_box(px as f32 + 0.5 - cx, dy, hx, hy, rp));
            if cov > 0.0002 {
                blend_px(canvas, px, py, color, cov);
            }
        }
    }
}

pub fn stroke_rounded_rect_vgrad(
    canvas: &mut VoiceCanvas,
    r: RectF,
    radius: f32,
    stroke_width: f32,
    top: VoiceColor,
    bottom: VoiceColor,
) {
    if r.w <= 0.0 || r.h <= 0.0 || stroke_width <= 0.0 {
        return;
    }
    let s = canvas.scale;
    let inset = stroke_width * 0.5;
    let (cx, cy) = ((r.x + r.w * 0.5) * s, (r.y + r.h * 0.5) * s);
    let (hx, hy) = (
        (r.w * 0.5 - inset).max(0.5) * s,
        (r.h * 0.5 - inset).max(0.5) * s,
    );
    let (rp, half_w) = (
        (radius - inset).max(0.0) * s,
        (stroke_width * 0.5 * s).max(0.45),
    );
    let (top_y, inv_h) = (r.y * s, 1.0 / (r.h * s).max(1.0));
    let (x0, y0, x1, y1) = phys_bounds(canvas, r, stroke_width + 1.5);
    let skip_inner_y = hy - rp - half_w - 2.0;
    let skip_x0 = (cx - (hx - half_w - 2.0)).ceil().max(x0 as f32) as u32;
    let skip_x1 = (cx + (hx - half_w - 2.0)).floor().min(x1 as f32) as u32;
    for py in y0..y1 {
        let fy = py as f32 + 0.5;
        let row_color = lerp_color(top, bottom, ((fy - top_y) * inv_h).clamp(0.0, 1.0));
        if row_color.a <= 0.0002 {
            continue;
        }
        let dy = fy - cy;
        let mid_row = dy.abs() < skip_inner_y && skip_x1 > skip_x0;
        let mut px = x0;
        while px < x1 {
            if mid_row && px == skip_x0 {
                px = skip_x1;
                continue;
            }
            let d = sd_rounded_box(px as f32 + 0.5 - cx, dy, hx, hy, rp).abs() - half_w;
            let cov = sdf_cov(d);
            if cov > 0.0002 {
                blend_px(canvas, px, py, row_color, cov);
            }
            px += 1;
        }
    }
}

pub fn draw_drop_shadow(
    canvas: &mut VoiceCanvas,
    r: RectF,
    radius: f32,
    offset_y: f32,
    blur: f32,
    color: VoiceColor,
) {
    if blur <= 0.25 || color.a <= 0.0002 || r.w <= 0.0 || r.h <= 0.0 {
        return;
    }
    let s = canvas.scale;
    let shifted = RectF {
        y: r.y + offset_y,
        ..r
    };
    let (cx, cy) = (
        (shifted.x + shifted.w * 0.5) * s,
        (shifted.y + shifted.h * 0.5) * s,
    );
    let (hx, hy, rp) = (shifted.w * 0.5 * s, shifted.h * 0.5 * s, radius * s);
    let sigma = (blur * 0.52 * s).max(0.75);
    let inv_two_sigma2 = 1.0 / (2.0 * sigma * sigma);
    let (x0, y0, x1, y1) = phys_bounds(canvas, shifted, blur * 1.45);
    let card_cx = (r.x + r.w * 0.5) * s;
    let card_cy = (r.y + r.h * 0.5) * s;
    let card_in_x = (r.w * 0.5 * s - rp - 1.5).max(0.0);
    let card_in_y = (r.h * 0.5 * s - rp - 1.5).max(0.0);
    let skip_x0 = (card_cx - card_in_x).ceil().max(x0 as f32) as u32;
    let skip_x1 = (card_cx + card_in_x).floor().min(x1 as f32) as u32;
    for py in y0..y1 {
        let fy = py as f32 + 0.5;
        let dy = fy - cy;
        let inside_card_y = (fy - card_cy).abs() < card_in_y && skip_x1 > skip_x0;
        let mut px = x0;
        while px < x1 {
            if inside_card_y && px == skip_x0 {
                px = skip_x1;
                continue;
            }
            let d = sd_rounded_box(px as f32 + 0.5 - cx, dy, hx, hy, rp);
            let falloff = if d <= 0.0 {
                0.85
            } else {
                0.85 * (-d * d * inv_two_sigma2).exp()
            };
            if falloff > 0.003 {
                blend_px(canvas, px, py, color, falloff);
            }
            px += 1;
        }
    }
}

/// Complete Liquid Glass card specification.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassCardStyle {
    pub radius: f32,
    pub fill_top: VoiceColor,
    pub fill_bottom: VoiceColor,
    pub sheen_top: VoiceColor,
    pub border_top: VoiceColor,
    pub border_bottom: VoiceColor,
    pub shadow_color: VoiceColor,
    pub shadow_blur: f32,
    pub shadow_offset_y: f32,
    pub ambient_glow: Option<VoiceColor>,
}
