//! Flagship Apple-inspired Liquid Glass optical primitives for the voice card.

use super::canvas::{add_luminous_px, blend_px, rect_inset, RectF, VoiceCanvas};
use super::color::{lerp_color, rgba_f, with_alpha, VoiceColor};
use super::sdf::{
    draw_drop_shadow, draw_drop_shadow_masked, fill_rounded_rect, phys_bounds, sd_rounded_box,
    sdf_cov, stroke_rounded_rect_vgrad, GlassCardStyle,
};

#[inline]
fn micro_frost_noise(px: u32, py: u32) -> f32 {
    let mut h = px.wrapping_mul(374_761_393) ^ py.wrapping_mul(668_265_263);
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    h ^= h >> 16;
    ((h & 0xFF) as f32) * (1.0 / 255.0) - 0.5
}

/// Renders a Liquid Glass card: optional outer elevation shadows (disabled when
/// `blur_flush` is true for Wayfire Kawase compositor blur), micro-frosted body,
/// crisp 1px outer bevel, and refractive inner top/bottom caustic highlight.
pub fn draw_liquid_glass_card(
    canvas: &mut VoiceCanvas,
    r: RectF,
    style: &GlassCardStyle,
    dark: bool,
    bounce_tint: VoiceColor,
    blur_flush: bool,
) {
    if !blur_flush {
        draw_drop_shadow(
            canvas,
            r,
            style.radius,
            style.shadow_offset_y,
            style.shadow_blur,
            style.shadow_color,
        );
        draw_drop_shadow(
            canvas,
            r,
            style.radius,
            (style.shadow_offset_y * 0.35).max(1.5),
            (style.shadow_blur * 0.32).max(3.0),
            with_alpha(style.shadow_color, 0.78),
        );
        if let Some(glow) = style.ambient_glow.filter(|g| g.a > 0.002) {
            draw_drop_shadow_masked(canvas, r, style.radius + 2.5, style.radius, 1.0, 16.0, glow);
        }
    }

    fill_liquid_glass_body(canvas, r, style, dark, bounce_tint);

    stroke_rounded_rect_vgrad(
        canvas,
        r,
        style.radius,
        1.0,
        style.border_top,
        style.border_bottom,
    );
    draw_inner_caustic_rim(canvas, r, style.radius, dark, bounce_tint);
}

fn fill_liquid_glass_body(
    canvas: &mut VoiceCanvas,
    r: RectF,
    style: &GlassCardStyle,
    dark: bool,
    bounce_tint: VoiceColor,
) {
    if r.w <= 0.0 || r.h <= 0.0 {
        return;
    }
    let s = canvas.scale;
    let cx = (r.x + r.w * 0.5) * s;
    let cy = (r.y + r.h * 0.5) * s;
    let hx = r.w * 0.5 * s;
    let hy = r.h * 0.5 * s;
    let rp = style.radius * s;
    let left_x = r.x * s;
    let top_y = r.y * s;
    let inv_w = 1.0 / (r.w * s).max(1.0);
    let inv_h = 1.0 / (r.h * s).max(1.0);
    let grain_amp = if dark { 0.015 } else { 0.008 };
    let bounce_strength = if dark { 0.11 } else { 0.06 };
    let (x0, y0, x1, y1) = phys_bounds(canvas, r, 1.5);
    let col_n = (x1.saturating_sub(x0)) as usize;
    if col_n == 0 {
        return;
    }
    let mut sin_x = Vec::with_capacity(col_n);
    for px in x0..x1 {
        let tx = ((px as f32 + 0.5 - left_x) * inv_w).clamp(0.0, 1.0);
        sin_x.push((tx * std::f32::consts::PI).sin());
    }
    let inner_x0 = (cx - (hx - rp - 1.5).max(0.0)).ceil().max(x0 as f32) as u32;
    let inner_x1 = (cx + (hx - rp - 1.5).max(0.0)).floor().min(x1 as f32) as u32;
    let inner_y = (hy - rp - 1.5).max(0.0);

    for py in y0..y1 {
        let fy = py as f32 + 0.5;
        let ty = ((fy - top_y) * inv_h).clamp(0.0, 1.0);
        let base_row = lerp_color(style.fill_top, style.fill_bottom, ty);
        let dy = fy - cy;
        let flat_row = dy.abs() < inner_y;
        let top_sheen_t = if ty < 0.44 {
            (1.0 - ty / 0.44).powi(2) * style.sheen_top.a
        } else {
            0.0
        };
        let bot_bounce_t = if ty > 0.72 {
            ((ty - 0.72) / 0.28).powi(2) * bounce_strength
        } else {
            0.0
        };

        for px in x0..x1 {
            let cov = if flat_row && px >= inner_x0 && px < inner_x1 {
                1.0
            } else {
                sdf_cov(sd_rounded_box(px as f32 + 0.5 - cx, dy, hx, hy, rp))
            };
            if cov <= 0.0002 {
                continue;
            }
            let sx = sin_x[(px - x0) as usize];
            let mut col = base_row;
            if top_sheen_t > 0.0005 {
                let sc = VoiceColor {
                    a: col.a,
                    ..style.sheen_top
                };
                col = lerp_color(col, sc, top_sheen_t * (0.65 + 0.35 * sx));
            }
            if bot_bounce_t > 0.0005 {
                let bc = VoiceColor {
                    a: col.a,
                    ..bounce_tint
                };
                col = lerp_color(col, bc, bot_bounce_t * (0.45 + 0.55 * sx));
            }
            let g = micro_frost_noise(px, py) * grain_amp;
            col.r = (col.r + g).clamp(0.0, 1.0);
            col.g = (col.g + g).clamp(0.0, 1.0);
            col.b = (col.b + g).clamp(0.0, 1.0);
            blend_px(canvas, px, py, col, cov);
        }
    }
}

fn draw_inner_caustic_rim(
    canvas: &mut VoiceCanvas,
    r: RectF,
    radius: f32,
    dark: bool,
    bounce_tint: VoiceColor,
) {
    let inner = rect_inset(r, 1.0, 1.0);
    if inner.w <= 4.0 || inner.h <= 4.0 {
        return;
    }
    let s = canvas.scale;
    let cx = (inner.x + inner.w * 0.5) * s;
    let cy = (inner.y + inner.h * 0.5) * s;
    let hx = inner.w * 0.5 * s;
    let hy = inner.h * 0.5 * s;
    let rp = (radius - 1.0).max(0.0) * s;
    let left_x = inner.x * s;
    let top_y = inner.y * s;
    let inv_w = 1.0 / (inner.w * s).max(1.0);
    let inv_h = 1.0 / (inner.h * s).max(1.0);
    let half_w = (0.48 * s).max(0.45);
    let top_alpha = if dark { 0.24 } else { 0.65 };
    let bot_alpha = if dark { 0.14 } else { 0.18 };
    let (x0, y0, x1, y1) = phys_bounds(canvas, inner, 1.5);
    let col_n = (x1.saturating_sub(x0)) as usize;
    if col_n == 0 {
        return;
    }
    let mut arch_x = Vec::with_capacity(col_n);
    for px in x0..x1 {
        let tx = ((px as f32 + 0.5 - left_x) * inv_w).clamp(0.0, 1.0);
        arch_x.push((tx * std::f32::consts::PI).sin().powf(0.75));
    }
    let skip_inner_y = hy - rp - half_w - 2.0;
    let skip_x0 = (cx - (hx - half_w - 2.0)).ceil().max(x0 as f32) as u32;
    let skip_x1 = (cx + (hx - half_w - 2.0)).floor().min(x1 as f32) as u32;

    for py in y0..y1 {
        let fy = py as f32 + 0.5;
        let ty = ((fy - top_y) * inv_h).clamp(0.0, 1.0);
        if ty > 0.26 && ty < 0.78 {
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
            if cov > 0.001 {
                let arch = arch_x[(px - x0) as usize];
                if ty <= 0.26 {
                    let fall = (1.0 - ty / 0.26).powi(2);
                    let col = rgba_f(1.0, 1.0, 1.0, top_alpha * fall * (0.35 + 0.65 * arch));
                    blend_px(canvas, px, py, col, cov);
                } else {
                    let fall = ((ty - 0.78) / 0.22).powi(2);
                    let col = with_alpha(bounce_tint, bot_alpha * fall * (0.25 + 0.75 * arch));
                    blend_px(canvas, px, py, col, cov);
                }
            }
            px += 1;
        }
    }
}

/// Renders a miniature tactile 3D keycap box.
pub fn draw_mini_keycap(
    canvas: &mut VoiceCanvas,
    r: RectF,
    bg: VoiceColor,
    border_top: VoiceColor,
    border_bottom: VoiceColor,
    dark: bool,
) {
    let lip = RectF { y: r.y + 1.0, ..r };
    let shadow = if dark {
        rgba_f(0.0, 0.0, 0.0, 0.42)
    } else {
        rgba_f(0.06, 0.09, 0.16, 0.16)
    };
    fill_rounded_rect(canvas, lip, 4.5, shadow);
    fill_rounded_rect(canvas, r, 4.5, bg);
    stroke_rounded_rect_vgrad(canvas, r, 4.5, 0.8, border_top, border_bottom);
}

/// Fused `bg -> canvas` 60fps aurora shimmer along the top bevel: restores
/// untouched columns directly from `bg` via `copy_from_slice`, precomputes
/// column shimmer once, and blends active pixels with pure integer math.
#[allow(clippy::too_many_arguments)]
pub fn draw_animated_top_shimmer_fused(
    canvas: &mut VoiceCanvas,
    bg: &VoiceCanvas,
    card: RectF,
    radius: f32,
    time_sec: f32,
    colors: (VoiceColor, VoiceColor),
    energy_rms: f32,
    dark: bool,
    orb_phys_box: Option<(usize, usize, usize, usize)>,
) {
    use super::fast_math::{blend_luminous_u8, blend_straight_u8, exp_neg_lut, exp_neg_table, sin_fast};
    let (c0, c1) = colors;
    if card.w <= 20.0 {
        return;
    }
    let s = canvas.scale;
    let stride = canvas.width as usize;
    let rx0 = (card.x * s).floor().max(0.0) as usize;
    let ry0 = ((card.y - 1.0) * s).floor().max(0.0) as usize;
    let rx1 = ((card.x + card.w) * s).ceil().min(canvas.width as f32) as usize;
    let ry1 = ((card.y + 6.0) * s).ceil().min(canvas.height as f32) as usize;
    if rx1 <= rx0 || ry1 <= ry0 {
        return;
    }

    let restore_span = |dst: &mut [u32], src: &[u32], py: usize, a: usize, b: usize| {
        if a >= b {
            return;
        }
        if let Some((ox0, oy0, ox1, oy1)) = orb_phys_box {
            if py >= oy0 && py < oy1 {
                let left_end = b.min(ox0);
                if a < left_end {
                    dst[a..left_end].copy_from_slice(&src[a..left_end]);
                }
                let right_start = a.max(ox1);
                if right_start < b {
                    dst[right_start..b].copy_from_slice(&src[right_start..b]);
                }
                return;
            }
        }
        dst[a..b].copy_from_slice(&src[a..b]);
    };

    let cx = (card.x + card.w * 0.5) * s;
    let cy = (card.y + card.h * 0.5) * s;
    let hx = (card.w * 0.5 - 0.5) * s;
    let hy = (card.h * 0.5 - 0.5) * s;
    let rp = (radius - 0.5).max(0.0) * s;
    let left_x = card.x * s;
    let inv_w = 1.0 / (card.w * s).max(1.0);
    let x0 = ((card.x + 2.0) * s).floor().max(rx0 as f32) as usize;
    let x1 = ((card.x + card.w - 2.0) * s).ceil().min(rx1 as f32) as usize;
    let half_w = (0.75 * s).max(0.6);
    let center_t = 0.5 + 0.42 * sin_fast(time_sec * 1.15);
    let boost = (0.45 + 0.45 * energy_rms.clamp(0.0, 1.0)) * if dark { 1.0 } else { 0.65 };
    let exp_lut = exp_neg_table();
    let vis_x0 = (left_x + ((center_t - 0.52).max(0.0) * card.w * s)).floor() as usize;
    let vis_x1 = (left_x + ((center_t + 0.52).min(1.0) * card.w * s)).ceil() as usize;
    let sx0 = x0.max(vis_x0).min(rx1);
    let sx1 = x1.min(vis_x1).max(sx0);

    // Precompute 1D column shimmer wave & tint at 4-px stride (smooth Gaussian
    // σ ≈ 230 px), keeping stack footprint <= 4 KiB while hoisting all exp/sin/lerp out of rows.
    let col_len = sx1.saturating_sub(sx0);
    let bins = col_len.div_ceil(4);
    let mut col_wave_stack = [0.0_f32; 256];
    let mut col_rgb_stack = [[0.0_f32; 3]; 256];
    let mut col_wave_heap: Vec<f32> = Vec::new();
    let mut col_rgb_heap: Vec<[f32; 3]> = Vec::new();
    let (col_wave, col_rgb): (&mut [f32], &mut [[f32; 3]]) = if bins <= col_wave_stack.len() {
        (&mut col_wave_stack[..bins], &mut col_rgb_stack[..bins])
    } else {
        col_wave_heap.resize(bins, 0.0);
        col_rgb_heap.resize(bins, [0.0; 3]);
        (&mut col_wave_heap, &mut col_rgb_heap)
    };
    for bi in 0..bins {
        let fx = (sx0 + bi * 4) as f32 + 2.0;
        let tx = ((fx - left_x) * inv_w).clamp(0.0, 1.0);
        let dist = (tx - center_t) * 4.4;
        let d2 = dist * dist;
        if d2 < 8.0 {
            let w = exp_neg_lut(exp_lut, d2) * sin_fast(tx * std::f32::consts::PI) * boost;
            col_wave[bi] = w;
            if w > 0.008 {
                let col = lerp_color(c0, c1, tx);
                col_rgb[bi] = if dark {
                    [
                        (col.r * 0.72 + 0.28) * 255.0,
                        (col.g * 0.72 + 0.28) * 255.0,
                        (col.b * 0.72 + 0.28) * 255.0,
                    ]
                } else {
                    [col.r * 255.0, col.g * 255.0, col.b * 255.0]
                };
            }
        }
    }

    let flat_l = cx - (hx - rp);
    let flat_r = cx + (hx - rp);
    let top_edge_y = cy - hy;
    let flat_x0 = (flat_l.ceil() as usize).clamp(sx0, sx1);
    let flat_x1 = (flat_r.floor() as usize).clamp(flat_x0, sx1);

    for py in ry0..ry1 {
        let row = py * stride;
        let bg_row = &bg.pixels[row..row + stride];
        let dst_row = &mut canvas.pixels[row..row + stride];
        if sx1 <= sx0 {
            restore_span(dst_row, bg_row, py, rx0, rx1);
            continue;
        }
        let fy = py as f32 + 0.5;
        let dy = fy - cy;
        let flat_cov = sdf_cov((fy - top_edge_y).abs() - half_w);
        if flat_cov <= 0.01 && flat_x0 == sx0 && flat_x1 == sx1 {
            // Flat center band has `flat_cov <= 0.01` on every frame (time-invariant),
            // so only corner wings outside `flat_x0..flat_x1` need restoration.
            if flat_x0 > rx0 {
                restore_span(dst_row, bg_row, py, rx0, flat_x0);
            }
            if flat_x1 < rx1 {
                restore_span(dst_row, bg_row, py, flat_x1, rx1);
            }
            continue;
        }
        if sx0 > rx0 {
            restore_span(dst_row, bg_row, py, rx0, sx0);
        }
        if sx1 < rx1 {
            restore_span(dst_row, bg_row, py, sx1, rx1);
        }
        let orb_x_range = orb_phys_box
            .filter(|&(_, oy0, _, oy1)| py >= oy0 && py < oy1)
            .map(|(ox0, _, ox1, _)| (ox0, ox1));
        let mut px = sx0;
        while px < sx1 {
            if flat_cov <= 0.01 && px == flat_x0 && flat_x1 > flat_x0 {
                px = flat_x1;
                continue;
            }
            // Fast 4-px bin SIMD path on active flat top-bevel rows (`flat_cov > 0.01`).
            if flat_cov > 0.01 && px >= flat_x0 && px < flat_x1 && orb_x_range.is_none() {
                let bi = (px - sx0) >> 2;
                let bin_end = (sx0 + ((bi + 1) << 2)).min(flat_x1);
                let intensity = col_wave[bi] * flat_cov;
                if intensity <= 0.008 {
                    dst_row[px..bin_end].copy_from_slice(&bg_row[px..bin_end]);
                } else {
                    let rgb = col_rgb[bi];
                    if dark {
                        let ar = (rgb[0] * intensity + 0.5) as u32;
                        let ag = (rgb[1] * intensity + 0.5) as u32;
                        let ab = (rgb[2] * intensity + 0.5) as u32;
                        let aa = ((intensity * 0.25).min(1.0) * 255.0 + 0.5) as u32;
                        super::simd_blend::blend_luminous_u8_span(
                            &mut dst_row[px..bin_end],
                            &bg_row[px..bin_end],
                            ar, ag, ab, aa,
                        );
                    } else {
                        let r = (rgb[0] + 0.5) as u32;
                        let g = (rgb[1] + 0.5) as u32;
                        let b = (rgb[2] + 0.5) as u32;
                        let a = ((intensity * 0.78).min(1.0) * 255.0 + 0.5) as u32;
                        super::simd_blend::blend_straight_u8_span(
                            &mut dst_row[px..bin_end],
                            &bg_row[px..bin_end],
                            r, g, b, a,
                        );
                    }
                }
                px = bin_end;
                continue;
            }
            let bi = (px - sx0) >> 2;
            let in_orb = orb_x_range.is_some_and(|(ox0, ox1)| px >= ox0 && px < ox1);
            let base_px = if in_orb { dst_row[px] } else { bg_row[px] };
            let w_x = col_wave[bi];
            if w_x <= 0.008 {
                dst_row[px] = base_px;
                px += 1;
                continue;
            }
            let cov = if px >= flat_x0 && px < flat_x1 {
                flat_cov
            } else {
                sdf_cov(sd_rounded_box(px as f32 + 0.5 - cx, dy, hx, hy, rp).abs() - half_w)
            };
            let intensity = w_x * cov;
            if intensity <= 0.008 {
                dst_row[px] = base_px;
                px += 1;
                continue;
            }
            let rgb = col_rgb[bi];
            dst_row[px] = if dark {
                let ar = (rgb[0] * intensity + 0.5) as u32;
                let ag = (rgb[1] * intensity + 0.5) as u32;
                let ab = (rgb[2] * intensity + 0.5) as u32;
                let aa = ((intensity * 0.25).min(1.0) * 255.0 + 0.5) as u32;
                blend_luminous_u8(base_px, ar, ag, ab, aa)
            } else {
                let r = (rgb[0] + 0.5) as u32;
                let g = (rgb[1] + 0.5) as u32;
                let b = (rgb[2] + 0.5) as u32;
                let a = ((intensity * 0.78).min(1.0) * 255.0 + 0.5) as u32;
                blend_straight_u8(base_px, r, g, b, a)
            };
            px += 1;
        }
    }
}

/// Renders a 60fps aurora shimmer gliding along the top bevel of the glass card.
#[allow(dead_code)]
pub fn draw_animated_top_shimmer(
    canvas: &mut VoiceCanvas,
    card: RectF,
    radius: f32,
    time_sec: f32,
    colors: (VoiceColor, VoiceColor),
    energy_rms: f32,
    dark: bool,
) {
    let (c0, c1) = colors;
    if card.w <= 20.0 {
        return;
    }
    let s = canvas.scale;
    let cx = (card.x + card.w * 0.5) * s;
    let cy = (card.y + card.h * 0.5) * s;
    let hx = (card.w * 0.5 - 0.5) * s;
    let hy = (card.h * 0.5 - 0.5) * s;
    let rp = (radius - 0.5).max(0.0) * s;
    let left_x = card.x * s;
    let inv_w = 1.0 / (card.w * s).max(1.0);
    let y0 = ((card.y - 1.0) * s).floor().max(0.0) as u32;
    let y1 = ((card.y + 6.0) * s).ceil().min(canvas.height as f32) as u32;
    let x0 = ((card.x + 2.0) * s).floor().max(0.0) as u32;
    let x1 = ((card.x + card.w - 2.0) * s)
        .ceil()
        .min(canvas.width as f32) as u32;
    let half_w = (0.75 * s).max(0.6);
    let center_t = 0.5 + 0.42 * super::fast_math::sin_fast(time_sec * 1.15);
    let boost = (0.45 + 0.45 * energy_rms.clamp(0.0, 1.0)) * if dark { 1.0 } else { 0.65 };
    let exp_lut = super::fast_math::exp_neg_table();
    let vis_x0 = (left_x + ((center_t - 0.52).max(0.0) * card.w * s)).floor() as u32;
    let vis_x1 = (left_x + ((center_t + 0.52).min(1.0) * card.w * s)).ceil() as u32;
    let sx0 = x0.max(vis_x0);
    let sx1 = x1.min(vis_x1);
    if sx1 <= sx0 {
        return;
    }
    let flat_l = cx - (hx - rp);
    let flat_r = cx + (hx - rp);
    let top_edge_y = cy - hy;

    for py in y0..y1 {
        let fy = py as f32 + 0.5;
        let dy = fy - cy;
        let flat_d = (fy - top_edge_y).abs() - half_w;
        let flat_cov = sdf_cov(flat_d);
        for px in sx0..sx1 {
            let fx = px as f32 + 0.5;
            let cov = if fx >= flat_l && fx <= flat_r {
                flat_cov
            } else {
                sdf_cov(sd_rounded_box(fx - cx, dy, hx, hy, rp).abs() - half_w)
            };
            if cov <= 0.01 {
                continue;
            }
            let tx = ((fx - left_x) * inv_w).clamp(0.0, 1.0);
            let dist = (tx - center_t) * 4.4;
            let wave = super::fast_math::exp_neg_lut(exp_lut, dist * dist)
                * super::fast_math::sin_fast(tx * std::f32::consts::PI);
            let intensity = wave * cov * boost;
            if intensity <= 0.008 {
                continue;
            }
            let col = lerp_color(c0, c1, tx);
            if dark {
                add_luminous_px(
                    canvas,
                    px,
                    py,
                    (col.r * 0.72 + 0.28) * intensity,
                    (col.g * 0.72 + 0.28) * intensity,
                    (col.b * 0.72 + 0.28) * intensity,
                    intensity * 0.25,
                );
            } else {
                blend_px(canvas, px, py, with_alpha(col, intensity * 0.78), 1.0);
            }
        }
    }
}
