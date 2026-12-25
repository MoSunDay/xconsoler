//! Pure-Rust analytical pixel shader for the flagship Apple-Siri-inspired
//! 3D fluid glass orb (5 interwoven plasma silk lobes, caustic refraction,
//! iridescent Fresnel rim, dual crystal speculars, and chromatic vocal ripples).
//!
//! Uses fused `bg -> dst` compositing (zero `restore_rect` memcpy), branchless
//! trig, 4-wide SOA lobe evaluation, and pure integer `Argb8888` blending.

use super::anim::AudioEnergy;
use super::canvas::VoiceCanvas;
use super::color::{lerp_color, rgba8, rgba_f};
use super::fast_math::{
    blend_luminous_u8, blend_premul_u8, blend_straight_u8, cos_fast, div255_u32, exp_neg_lut,
    exp_neg_table, sin_fast,
};
use super::simd_blend::{blend_luminous_u8_span, blend_premul_u8_span};
use super::palette::{SiriPalette, SiriPhase};

/// Fused `bg -> dst` animated 3D Siri fluid orb centered at logical `(cx, cy)`.
#[allow(clippy::too_many_arguments)]
pub fn draw_siri_orb_fused(
    canvas: &mut VoiceCanvas,
    bg: &VoiceCanvas,
    cx: f32,
    cy: f32,
    radius: f32,
    phase: SiriPhase,
    time_sec: f32,
    energy: AudioEnergy,
    palette: &SiriPalette,
    dark_surface: bool,
) {
    if radius <= 2.0 {
        return;
    }
    let s = canvas.scale;
    let pcx = cx * s;
    let pcy = cy * s;
    let pr = radius * s;
    let inv_pr = 1.0 / pr;

    // Cover full `1.72 * radius` dirty box so previous ripple pixels outside `1.68` restore cleanly.
    let box_r = pr * 1.72;
    let x0u = (pcx - box_r).floor().max(0.0) as usize;
    let y0u = (pcy - box_r).floor().max(0.0) as usize;
    let x1u = (pcx + box_r).ceil().min(canvas.width as f32) as usize;
    let y1u = (pcy + box_r).ceil().min(canvas.height as f32) as usize;
    if x1u <= x0u || y1u <= y0u {
        return;
    }

    let speed = match phase {
        SiriPhase::OcThinking => 2.20,
        SiriPhase::OcBargeIn => 2.55,
        SiriPhase::OcSpeaking => 1.40,
        SiriPhase::OcTts => 1.20,
        SiriPhase::OcListening | SiriPhase::Idle => 0.78,
        SiriPhase::Error => 0.55,
    };
    let t = time_sec * speed;

    let breath = 0.5 + 0.5 * sin_fast(time_sec * 2.15);
    let voice_drive = (energy.rms * 1.18).clamp(0.0, 1.0);
    let activity = match phase {
        SiriPhase::OcThinking => 0.62 + 0.16 * breath,
        SiriPhase::OcBargeIn => 0.96,
        SiriPhase::Error => 0.30 + 0.20 * breath,
        _ => (0.26 + 0.10 * breath + 0.74 * voice_drive).clamp(0.20, 1.0),
    };

    let star_tint = lerp_color(
        lerp_color(palette.c0, palette.c2, 0.5),
        rgba_f(1.0, 1.0, 1.0, 1.0),
        0.32,
    );
    let lobe_colors = [palette.c0, palette.c1, palette.c2, palette.c3, star_tint];
    let lobe_angles = [
        t * 1.06 + 0.22,
        -t * 0.88 + 1.75,
        t * 1.44 + 3.30,
        -t * 1.22 + 4.80,
        t * 1.75 + 2.45,
    ];
    let lobe_bands = [
        (0.24 + energy.bands[0] * 0.96).clamp(0.20, 1.18),
        (0.24 + energy.bands[1] * 0.96).clamp(0.20, 1.18),
        (0.24 + energy.bands[2] * 0.96).clamp(0.20, 1.18),
        (0.24 + energy.bands[3] * 0.96).clamp(0.20, 1.18),
        (0.22 + 0.55 * energy.bands[2] + 0.55 * energy.bands[3]).clamp(0.18, 1.15),
    ];

    let mut cos_a = [0.0_f32; 5];
    let mut sin_a = [0.0_f32; 5];
    let mut off_x = [0.0_f32; 5];
    let mut off_y = [0.0_f32; 5];
    let mut inv_sx2 = [0.0_f32; 5];
    let mut inv_sy2 = [0.0_f32; 5];
    let mut gain = [0.0_f32; 5];
    let mut curl_ph = [0.0_f32; 5];

    for k in 0..5 {
        let a = lobe_angles[k];
        cos_a[k] = a.cos();
        sin_a[k] = a.sin();
        let orbit = if k == 4 {
            0.14 + 0.12 * lobe_bands[k]
        } else {
            0.22 + 0.14 * lobe_bands[k] + 0.06 * (t * (0.92 + k as f32 * 0.33)).sin()
        };
        let orbit_a = a * 0.74 + (k as f32) * 1.32;
        off_x[k] = orbit * orbit_a.cos();
        off_y[k] = orbit * orbit_a.sin();
        let (sx, sy) = if k == 4 {
            (0.62 + 0.12 * lobe_bands[k], 0.13 + 0.05 * lobe_bands[k])
        } else {
            (0.55 + 0.16 * lobe_bands[k], 0.22 + 0.10 * lobe_bands[k])
        };
        inv_sx2[k] = 1.0 / (sx * sx);
        inv_sy2[k] = 1.0 / (sy * sy);
        let base_g = if k == 4 { 0.28 } else { 0.32 };
        gain[k] = (base_g + 0.32 * lobe_bands[k]) * (0.76 + 0.28 * activity);
        curl_ph[k] = t * 1.45 + k as f32 * 1.25;
    }

    let core_dark = if dark_surface {
        rgba8(7, 10, 24, 238)
    } else {
        rgba8(14, 18, 40, 232)
    };
    let core_edge = lerp_color(core_dark, palette.c1, 0.26);

    let pulse_scale = 1.0 + 0.048 * voice_drive + 0.015 * breath;
    let inv_pulse = 1.0 / pulse_scale;
    let swirl_strength = 0.34 * (0.60 + 0.55 * voice_drive);
    let ripple_t = (time_sec * 1.10).fract();
    let ripple_r = 1.02 + ripple_t * 0.42;
    let ripple_amp = if phase == SiriPhase::Error {
        0.0
    } else {
        let drive = (voice_drive - 0.14).max(0.0) * 1.15
            + if matches!(phase, SiriPhase::OcBargeIn | SiriPhase::OcThinking) {
                0.28
            } else {
                0.0
            };
        drive.clamp(0.0, 1.0) * (1.0 - ripple_t).powi(2) * 0.48
    };

    let heart_base = lerp_color(palette.c0, palette.c2, 0.48);
    let bounce_col = lerp_color(palette.c1, palette.c3, 0.5);

    let halo_rot = t * 0.68;
    let (halo_c0, halo_s0) = (cos_fast(halo_rot), sin_fast(halo_rot));
    let (halo_c1, halo_s1) = (cos_fast(halo_rot + 2.1), sin_fast(halo_rot + 2.1));
    let rim_rot = -t * 0.85;
    let (rim_c0, rim_s0) = (cos_fast(rim_rot), sin_fast(rim_rot));
    let exp_lut = exp_neg_table();
    let stride = canvas.width as usize;
    let step = ((s.round() as usize) * 3).clamp(3, 8);
    let half_step = (step as f32) * 0.5;
    let edge_band = half_step * 1.42 + 1.1;
    let inv_pr_pulse = inv_pr * inv_pulse;
    let pr_pulse = pr * pulse_scale;
    let ring_a_scale = if dark_surface { 0.40 * 255.0 } else { 0.50 * 255.0 };
    // Outer halo falls below 0.012 beyond r ≈ 1.49 when no vocal ripple is active.
    let active_r = if ripple_amp > 0.005 {
        (ripple_r + 0.14).clamp(1.50, 1.69)
    } else {
        1.50
    };
    let active_r2 = active_r * active_r;

    let mut py = y0u;
    while py < y1u {
        let py_end = (py + step).min(y1u);
        let ny = (py as f32 + half_step - pcy) * inv_pr_pulse;
        let ny2 = ny * ny;
        if ny2 > active_r2 {
            for sy in py..py_end {
                let off = sy * stride;
                canvas.pixels[off + x0u..off + x1u]
                    .copy_from_slice(&bg.pixels[off + x0u..off + x1u]);
            }
            py = py_end;
            continue;
        }
        let max_dx = (active_r2 - ny2).sqrt() * pr_pulse + half_step;
        let row_x0 = ((pcx - max_dx).floor().max(x0u as f32) as usize).min(x1u);
        let row_x1 = ((pcx + max_dx).ceil().min(x1u as f32) as usize).max(row_x0);
        if row_x0 > x0u {
            for sy in py..py_end {
                let off = sy * stride;
                canvas.pixels[off + x0u..off + row_x0]
                    .copy_from_slice(&bg.pixels[off + x0u..off + row_x0]);
            }
        }
        if row_x1 < x1u {
            for sy in py..py_end {
                let off = sy * stride;
                canvas.pixels[off + row_x1..off + x1u]
                    .copy_from_slice(&bg.pixels[off + row_x1..off + x1u]);
            }
        }

        let mut px = row_x0;
        while px < row_x1 {
            let px_end = (px + step).min(row_x1);
            let nx = (px as f32 + half_step - pcx) * inv_pr_pulse;
            let r2 = nx * nx + ny2;
            if r2 > active_r2 {
                for sy in py..py_end {
                    let off = sy * stride;
                    canvas.pixels[off + px..off + px_end]
                        .copy_from_slice(&bg.pixels[off + px..off + px_end]);
                }
                px = px_end;
                continue;
            }
            let r = r2.sqrt();
            let inv_r = if r > 1e-5 { 1.0 / r } else { 0.0 };
            let ux = nx * inv_r;
            let uy = ny * inv_r;

            let edge_px = (r - 1.0) * pr_pulse;
            let near_edge = edge_px.abs() <= edge_band;

            let plasma = if edge_px <= edge_band {
                let radial_t = r.min(1.0);
                let z = (1.0 - r2.min(0.999)).sqrt();
                let lens = 0.74 + 0.30 * z;
                let swirl = swirl_strength * (1.0 - z);
                let sw_c = cos_fast(swirl);
                let sw_s = sin_fast(swirl);
                let sx = (nx * sw_c - ny * sw_s) * lens;
                let sy = (nx * sw_s + ny * sw_c) * lens;

                let mut lr = 0.0_f32;
                let mut lg = 0.0_f32;
                let mut lb = 0.0_f32;
                // 4-wide SOA primary lobes + 1 star filament lobe with early u2+v2 >= 8.0 cull.
                for k in 0..5 {
                    let dx = sx - off_x[k];
                    let dy = sy - off_y[k];
                    let u = dx * cos_a[k] + dy * sin_a[k];
                    let v = (-dx * sin_a[k] + dy * cos_a[k]) + 0.20 * sin_fast(u * 3.2 + curl_ph[k]);
                    let v2 = v * v * inv_sy2[k];
                    let u2 = u * u * inv_sx2[k];
                    let sum2 = u2 + v2;
                    if sum2 < 8.0 {
                        let e = exp_neg_lut(exp_lut, sum2);
                        let fil_x = v2 * 4.8 + u2 * 1.12;
                        let fil = if fil_x < 8.0 { exp_neg_lut(exp_lut, fil_x) } else { 0.0 };
                        let ik = (e * 0.54 + fil * 0.56) * gain[k];
                        let col = lobe_colors[k];
                        lr += col.r * ik;
                        lg += col.g * ik;
                        lb += col.b * ik;
                    }
                }

                let max_c = lr.max(lg).max(lb);
                if max_c > 0.66 {
                    let scale_c = (0.66
                        + 0.44 * (1.0 - exp_neg_lut(exp_lut, 1.45 * (max_c - 0.66))))
                        / max_c;
                    lr *= scale_c;
                    lg *= scale_c;
                    lb *= scale_c;
                }
                let core_glow = exp_neg_lut(exp_lut, r2 * 5.2) * (0.14 + 0.24 * voice_drive);
                lr += (heart_base.r * 0.70 + 0.30) * core_glow;
                lg += (heart_base.g * 0.70 + 0.30) * core_glow;
                lb += (heart_base.b * 0.70 + 0.30) * core_glow;

                let caustic_d = (radial_t - 0.84) * 7.5;
                let caustic_ring =
                    exp_neg_lut(exp_lut, caustic_d * caustic_d) * (0.16 + 0.14 * activity);
                let fresnel =
                    radial_t * radial_t * radial_t * (0.38 + 0.24 * activity) + caustic_ring;
                let rim_cos = ux * rim_c0 - uy * rim_s0;
                let rim_sin = uy * rim_c0 + ux * rim_s0;
                let rim_c = lerp_color(
                    palette.c0,
                    lerp_color(palette.c1, palette.c2, 0.5 + 0.5 * rim_sin),
                    0.5 + 0.5 * rim_cos,
                );
                lr += (rim_c.r * 0.74 + 0.26) * fresnel;
                lg += (rim_c.g * 0.74 + 0.26) * fresnel;
                lb += (rim_c.b * 0.74 + 0.26) * fresnel;

                let hx = nx + 0.28;
                let hy = ny + 0.38;
                let spec_crescent = exp_neg_lut(exp_lut, (hx * hx * 3.6 + hy * hy * 7.4) * 2.5)
                    * 0.48
                    * (1.0 - radial_t * 0.32);
                let px2 = nx + 0.44;
                let py2 = ny + 0.46;
                let spec_spark = exp_neg_lut(exp_lut, (px2 * px2 + py2 * py2) * 34.0) * 0.52;
                let spec = spec_crescent + spec_spark;
                lr += spec;
                lg += spec;
                lb += spec * 1.05;

                if ny > 0.22 {
                    let bx = nx - 0.20;
                    let by = ny - 0.62;
                    let bounce =
                        exp_neg_lut(exp_lut, (bx * bx * 3.0 + by * by * 9.5) * 2.2) * 0.22;
                    lr += bounce_col.r * bounce;
                    lg += bounce_col.g * bounce;
                    lb += bounce_col.b * bounce;
                }
                let cav = lerp_color(core_dark, core_edge, radial_t * radial_t * 0.78);
                let cav_a = (cav.a * 255.0 + 0.5) as u32;
                let cav_r = div255_u32((cav.r * 255.0 + 0.5) as u32 * cav_a);
                let cav_g = div255_u32((cav.g * 255.0 + 0.5) as u32 * cav_a);
                let cav_b = div255_u32((cav.b * 255.0 + 0.5) as u32 * cav_a);
                let lru = (lr.max(0.0) * 255.0 + 0.5) as u32;
                let lgu = (lg.max(0.0) * 255.0 + 0.5) as u32;
                let lbu = (lb.max(0.0) * 255.0 + 0.5) as u32;
                Some((cav_r, cav_g, cav_b, cav_a, lru, lgu, lbu))
            } else {
                None
            };

            let near_ripple = ripple_amp > 0.005 && (r - ripple_r).abs() < 0.11;
            let halo_active = edge_px > -edge_band && r > 0.86;
            let halo_color = if halo_active {
                let w0 = 0.5 + 0.5 * (ux * halo_c0 - uy * halo_s0);
                let w1 = 0.5 + 0.5 * (ux * halo_c1 - uy * halo_s1);
                Some(lerp_color(
                    lerp_color(palette.c0, palette.c1, w0),
                    palette.c2,
                    w1 * 0.55,
                ))
            } else {
                None
            };
            let base_halo = if halo_active {
                let d_out = (r - 0.96).max(0.0);
                exp_neg_lut(exp_lut, d_out * d_out * 11.2) * (0.25 + 0.30 * activity)
            } else {
                0.0
            };
            let outer_halo = if !near_ripple && base_halo > 0.012 {
                halo_color.map(|hc| {
                    if dark_surface {
                        let g90 = base_halo * 0.90 * 255.0;
                        (
                            (hc.r * g90 + 0.5) as u32,
                            (hc.g * g90 + 0.5) as u32,
                            (hc.b * g90 + 0.5) as u32,
                            ((base_halo * 0.56).min(0.65) * 255.0 + 0.5) as u32,
                        )
                    } else {
                        let la = ((base_halo * 0.65).clamp(0.0, 0.58) * 255.0 + 0.5) as u32;
                        (
                            div255_u32((hc.r * 0.80 * 255.0 + 0.5) as u32 * la),
                            div255_u32((hc.g * 0.78 * 255.0 + 0.5) as u32 * la),
                            div255_u32((hc.b * 0.88 * 255.0 + 0.5) as u32 * la),
                            la,
                        )
                    }
                })
            } else {
                None
            };

            if !near_edge {
                if let Some((cr, cg, cb, ca, lru, lgu, lbu)) = plasma {
                    if edge_px < 0.0 {
                        // Deep 93%-opaque glowing sphere interior: 1 integer blend + block fill.
                        let d = blend_premul_u8(bg.pixels[py * stride + px], cr, cg, cb, ca);
                        let out_px = blend_luminous_u8(d, lru, lgu, lbu, 0);
                        for sy in py..py_end {
                            let off = sy * stride;
                            canvas.pixels[off + px..off + px_end].fill(out_px);
                        }
                    } else {
                        for sy in py..py_end {
                            let off = sy * stride;
                            canvas.pixels[off + px..off + px_end]
                                .copy_from_slice(&bg.pixels[off + px..off + px_end]);
                        }
                    }
                } else if near_ripple {
                    // Narrow 1-DIP (2×2 phys at 2×) vocal ripple annulus: 2× above Nyquist
                    // (zero aliasing) while running 4× fewer exp/blend ops than 1×1 phys.
                    let hc = halo_color.unwrap_or(palette.c0);
                    let inv_rr = 1.0 / ripple_r;
                    let rstep = (s.round() as usize).clamp(1, 2);
                    let rhalf = (rstep as f32) * 0.5;
                    let mut sy = py;
                    while sy < py_end {
                        let sy_end = (sy + rstep).min(py_end);
                        let sny = (sy as f32 + rhalf - pcy) * inv_pr_pulse;
                        let sny2 = sny * sny;
                        let mut sx = px;
                        while sx < px_end {
                            let sx_end = (sx + rstep).min(px_end);
                            let snx = (sx as f32 + rhalf - pcx) * inv_pr_pulse;
                            let sr = 0.5 * ((snx * snx + sny2) * inv_rr + ripple_r);
                            let dr = sr - ripple_r;
                            let rip = exp_neg_lut(exp_lut, dr * dr * 320.0) * ripple_amp;
                            let glow = base_halo + rip;
                            if glow > 0.012 {
                                if dark_surface {
                                    let g90 = glow * 0.90 * 255.0;
                                    let hr = (hc.r * g90 + 0.5) as u32;
                                    let hg = (hc.g * g90 + 0.5) as u32;
                                    let hb = (hc.b * g90 + 0.5) as u32;
                                    let ha = ((glow * 0.56).min(0.65) * 255.0 + 0.5) as u32;
                                    for ry in sy..sy_end {
                                        let off = ry * stride;
                                        let bg_row = &bg.pixels[off..off + stride];
                                        let dst_row = &mut canvas.pixels[off..off + stride];
                                        for rx in sx..sx_end {
                                            dst_row[rx] = blend_luminous_u8(bg_row[rx], hr, hg, hb, ha);
                                        }
                                    }
                                } else {
                                    let la = ((glow * 0.65).clamp(0.0, 0.58) * 255.0 + 0.5) as u32;
                                    let hr = div255_u32((hc.r * 0.80 * 255.0 + 0.5) as u32 * la);
                                    let hg = div255_u32((hc.g * 0.78 * 255.0 + 0.5) as u32 * la);
                                    let hb = div255_u32((hc.b * 0.88 * 255.0 + 0.5) as u32 * la);
                                    for ry in sy..sy_end {
                                        let off = ry * stride;
                                        let bg_row = &bg.pixels[off..off + stride];
                                        let dst_row = &mut canvas.pixels[off..off + stride];
                                        for rx in sx..sx_end {
                                            dst_row[rx] = blend_premul_u8(bg_row[rx], hr, hg, hb, la);
                                        }
                                    }
                                }
                            } else {
                                for ry in sy..sy_end {
                                    let off = ry * stride;
                                    canvas.pixels[off + sx..off + sx_end]
                                        .copy_from_slice(&bg.pixels[off + sx..off + sx_end]);
                                }
                            }
                            sx = sx_end;
                        }
                        sy = sy_end;
                    }
                } else if let Some((hr, hg, hb, ha)) = outer_halo {
                    if dark_surface {
                        for sy in py..py_end {
                            let off = sy * stride;
                            blend_luminous_u8_span(
                                &mut canvas.pixels[off + px..off + px_end],
                                &bg.pixels[off + px..off + px_end],
                                hr, hg, hb, ha,
                            );
                        }
                    } else {
                        for sy in py..py_end {
                            let off = sy * stride;
                            blend_premul_u8_span(
                                &mut canvas.pixels[off + px..off + px_end],
                                &bg.pixels[off + px..off + px_end],
                                hr, hg, hb, ha,
                            );
                        }
                    }
                } else {
                    for sy in py..py_end {
                        let off = sy * stride;
                        canvas.pixels[off + px..off + px_end]
                            .copy_from_slice(&bg.pixels[off + px..off + px_end]);
                    }
                }
            } else {
                // Exact per-row circle-span AA inside `near_edge` tiles:
                // - Strict interior (`s_edge <= -1.0`): 1 blend + `.fill()` (zero per-pixel float math)
                // - Narrow 2-px AA/rim bands (`-1.0 < s_edge < 0.5`): exact per-pixel AA + rim_ring
                // - Strict exterior (`s_edge >= 0.5`): SIMD `outer_halo` span or ripple blend.
                let (cr, cg, cb, ca, lru, lgu, lbu) = plasma.unwrap_or((0, 0, 0, 0, 0, 0, 0));
                let ripple_hc = halo_color.unwrap_or(palette.c0);
                let r_in = (pr_pulse - 1.05).max(0.0);
                let r_in2 = r_in * r_in;
                let r_out = pr_pulse + 0.55;
                let r_out2 = r_out * r_out;
                let base_in = blend_premul_u8(bg.pixels[py * stride + px], cr, cg, cb, ca);
                let solid_in = blend_luminous_u8(base_in, lru, lgu, lbu, 0);
                for sy in py..py_end {
                    let dy_px = sy as f32 + 0.5 - pcy;
                    let dy_px2 = dy_px * dy_px;
                    let sny = dy_px * inv_pr_pulse;
                    let sny2 = sny * sny;
                    let off = sy * stride;
                    let bg_row = &bg.pixels[off..off + stride];
                    let dst_row = &mut canvas.pixels[off..off + stride];

                    let (in_lo, in_hi) = if dy_px2 < r_in2 {
                        let dx = (r_in2 - dy_px2).sqrt();
                        (
                            ((pcx - dx).ceil() as usize).clamp(px, px_end),
                            ((pcx + dx).floor() as usize).clamp(px, px_end),
                        )
                    } else {
                        (px_end, px_end)
                    };
                    let (out_lo, out_hi) = if dy_px2 < r_out2 {
                        let dx = (r_out2 - dy_px2).sqrt();
                        (
                            ((pcx - dx).floor() as usize).clamp(px, px_end),
                            ((pcx + dx).ceil() as usize).clamp(px, px_end),
                        )
                    } else {
                        (px_end, px_end)
                    };

                    // Fill strict interior span in one shot when non-empty.
                    if in_lo < in_hi {
                        dst_row[in_lo..in_hi].fill(solid_in);
                    }
                    // Exterior spans `[px, out_lo)` and `[out_hi, px_end)` when `!near_ripple`.
                    let ext_ranges = if out_lo < out_hi {
                        [(px, out_lo), (out_hi, px_end)]
                    } else {
                        [(px, px_end), (px_end, px_end)]
                    };
                    if !near_ripple {
                        for &(es, ee) in &ext_ranges {
                            if es >= ee {
                                continue;
                            }
                            if let Some((hr, hg, hb, ha)) = outer_halo {
                                if dark_surface {
                                    blend_luminous_u8_span(&mut dst_row[es..ee], &bg_row[es..ee], hr, hg, hb, ha);
                                } else {
                                    blend_premul_u8_span(&mut dst_row[es..ee], &bg_row[es..ee], hr, hg, hb, ha);
                                }
                            } else {
                                dst_row[es..ee].copy_from_slice(&bg_row[es..ee]);
                            }
                        }
                    }

                    // Exact per-pixel AA + rim_ring only on narrow ring spans (plus exterior if `near_ripple`).
                    let aa_ranges = if near_ripple {
                        if in_lo < in_hi {
                            [(px, in_lo), (in_hi, px_end)]
                        } else {
                            [(px, px_end), (px_end, px_end)]
                        }
                    } else if in_lo < in_hi {
                        [(out_lo, in_lo), (in_hi, out_hi)]
                    } else {
                        [(out_lo, out_hi), (px_end, px_end)]
                    };
                    for &(as_, ae) in &aa_ranges {
                        for sx in as_..ae {
                            let snx = (sx as f32 + 0.5 - pcx) * inv_pr_pulse;
                            let sr = 0.5 * (snx * snx + sny2 + 1.0);
                            let s_edge = (sr - 1.0) * pr_pulse;
                            let mut dst = bg_row[sx];
                            if let Some((hr, hg, hb, ha)) = outer_halo {
                                dst = if dark_surface {
                                    blend_luminous_u8(dst, hr, hg, hb, ha)
                                } else {
                                    blend_premul_u8(dst, hr, hg, hb, ha)
                                };
                            } else if near_ripple {
                                let dr = sr - ripple_r;
                                let glow =
                                    base_halo + exp_neg_lut(exp_lut, dr * dr * 320.0) * ripple_amp;
                                if glow > 0.012 {
                                    if dark_surface {
                                        let g90 = glow * 0.90 * 255.0;
                                        dst = blend_luminous_u8(
                                            dst,
                                            (ripple_hc.r * g90 + 0.5) as u32,
                                            (ripple_hc.g * g90 + 0.5) as u32,
                                            (ripple_hc.b * g90 + 0.5) as u32,
                                            ((glow * 0.56).min(0.65) * 255.0 + 0.5) as u32,
                                        );
                                    } else {
                                        let la =
                                            ((glow * 0.65).clamp(0.0, 0.58) * 255.0 + 0.5) as u32;
                                        dst = blend_premul_u8(
                                            dst,
                                            div255_u32((ripple_hc.r * 0.80 * 255.0 + 0.5) as u32 * la),
                                            div255_u32((ripple_hc.g * 0.78 * 255.0 + 0.5) as u32 * la),
                                            div255_u32((ripple_hc.b * 0.88 * 255.0 + 0.5) as u32 * la),
                                            la,
                                        );
                                    }
                                }
                            }
                            if s_edge < 0.5 {
                                if s_edge <= -0.5 {
                                    dst = blend_premul_u8(dst, cr, cg, cb, ca);
                                    dst = blend_luminous_u8(dst, lru, lgu, lbu, 0);
                                } else {
                                    let cov_u = ((0.5 - s_edge) * 255.0 + 0.5) as u32;
                                    dst = blend_premul_u8(
                                        dst,
                                        div255_u32(cr * cov_u),
                                        div255_u32(cg * cov_u),
                                        div255_u32(cb * cov_u),
                                        div255_u32(ca * cov_u),
                                    );
                                    dst = blend_luminous_u8(
                                        dst,
                                        div255_u32(lru * cov_u),
                                        div255_u32(lgu * cov_u),
                                        div255_u32(lbu * cov_u),
                                        0,
                                    );
                                }
                                let rim_ring = 0.5 - (s_edge + 0.5).abs();
                                if rim_ring > 0.01 {
                                    let ra = (rim_ring * ring_a_scale + 0.5) as u32;
                                    dst = blend_straight_u8(dst, 255, 255, 255, ra);
                                }
                            }
                            dst_row[sx] = dst;
                        }
                    }
                }
            }
            px = px_end;
        }
        py = py_end;
    }
}

/// Standalone in-place orb draw helper (delegates via a temporary background snapshot).
#[allow(clippy::too_many_arguments, dead_code)]
pub fn draw_siri_orb(
    canvas: &mut VoiceCanvas,
    cx: f32,
    cy: f32,
    radius: f32,
    phase: SiriPhase,
    time_sec: f32,
    energy: AudioEnergy,
    palette: &SiriPalette,
    dark_surface: bool,
) {
    let bg = canvas.clone();
    draw_siri_orb_fused(
        canvas,
        &bg,
        cx,
        cy,
        radius,
        phase,
        time_sec,
        energy,
        palette,
        dark_surface,
    );
}
