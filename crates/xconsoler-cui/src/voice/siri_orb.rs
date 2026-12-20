//! Pure-Rust analytical pixel shader for the flagship Apple-Siri-inspired
//! 3D fluid glass orb (5 interwoven plasma silk lobes, caustic refraction,
//! iridescent Fresnel rim, dual crystal speculars, and chromatic vocal ripples).

use super::anim::AudioEnergy;
use super::canvas::{add_luminous_px, blend_px, VoiceCanvas};
use super::color::{lerp_color, rgba8, rgba_f, with_alpha};
use super::palette::{SiriPalette, SiriPhase};

/// Draws the animated 3D Siri fluid orb centered at logical `(cx, cy)` with `radius`.
#[allow(clippy::too_many_arguments)]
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
    if radius <= 2.0 {
        return;
    }
    let s = canvas.scale;
    let pcx = cx * s;
    let pcy = cy * s;
    let pr = radius * s;
    let inv_pr = 1.0 / pr;

    let halo_r = pr * 1.56;
    let x0 = (pcx - halo_r).floor().max(0.0) as u32;
    let y0 = (pcy - halo_r).floor().max(0.0) as u32;
    let x1 = (pcx + halo_r).ceil().min(canvas.width as f32) as u32;
    let y1 = (pcy + halo_r).ceil().min(canvas.height as f32) as u32;

    let speed = match phase {
        SiriPhase::OcThinking => 2.20,
        SiriPhase::OcBargeIn => 2.55,
        SiriPhase::OcSpeaking => 1.40,
        SiriPhase::OcTts => 1.20,
        SiriPhase::OcListening | SiriPhase::Idle => 0.78,
        SiriPhase::Error => 0.55,
    };
    let t = time_sec * speed;

    let breath = 0.5 + 0.5 * (time_sec * 2.15).sin();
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

    for py in y0..y1 {
        let ny = ((py as f32 + 0.5 - pcy) * inv_pr) * inv_pulse;
        let ny2 = ny * ny;
        for px in x0..x1 {
            let nx = ((px as f32 + 0.5 - pcx) * inv_pr) * inv_pulse;
            let r2 = nx * nx + ny2;
            if r2 > 2.44 {
                continue;
            }
            let r = r2.sqrt();

            if r > 0.88 {
                let d_out = (r - 0.96).max(0.0);
                let halo = (-d_out * d_out * 11.2).exp() * (0.25 + 0.30 * activity);
                let rip = if ripple_amp > 0.005 {
                    let dr = r - ripple_r;
                    (-dr * dr * 320.0).exp() * ripple_amp
                } else {
                    0.0
                };
                let glow = halo + rip;
                if glow > 0.004 {
                    let ang = ny.atan2(nx) + t * 0.68;
                    let w0 = 0.5 + 0.5 * ang.cos();
                    let w1 = 0.5 + 0.5 * (ang + 2.1).cos();
                    let hc = lerp_color(
                        lerp_color(palette.c0, palette.c1, w0),
                        palette.c2,
                        w1 * 0.55,
                    );
                    if dark_surface {
                        add_luminous_px(
                            canvas,
                            px,
                            py,
                            hc.r * glow * 0.90,
                            hc.g * glow * 0.90,
                            hc.b * glow * 0.90,
                            (glow * 0.56).min(0.65),
                        );
                    } else {
                        blend_px(
                            canvas,
                            px,
                            py,
                            rgba_f(
                                hc.r * 0.80,
                                hc.g * 0.78,
                                hc.b * 0.88,
                                (glow * 0.65).clamp(0.0, 0.58),
                            ),
                            1.0,
                        );
                    }
                }
            }

            let edge_px = (r - 1.0) * pr * pulse_scale;
            let sphere_cov = (0.5 - edge_px).clamp(0.0, 1.0);
            if sphere_cov <= 0.001 {
                continue;
            }

            let radial_t = r.min(1.0);
            let cavity = lerp_color(core_dark, core_edge, radial_t * radial_t * 0.78);
            blend_px(canvas, px, py, cavity, sphere_cov);

            let z = (1.0 - r2.min(0.999)).sqrt();
            let lens = 0.74 + 0.30 * z;
            let swirl = swirl_strength * (1.0 - z);
            let sw_c = swirl.cos();
            let sw_s = swirl.sin();
            let sx = (nx * sw_c - ny * sw_s) * lens;
            let sy = (nx * sw_s + ny * sw_c) * lens;

            let mut lr = 0.0_f32;
            let mut lg = 0.0_f32;
            let mut lb = 0.0_f32;

            for k in 0..5 {
                let dx = sx - off_x[k];
                let dy = sy - off_y[k];
                let u = dx * cos_a[k] + dy * sin_a[k];
                let v_base = -dx * sin_a[k] + dy * cos_a[k];
                let curl = 0.20 * (u * 3.2 + t * 1.45 + k as f32 * 1.25).sin();
                let v = v_base + curl;
                let v2 = v * v * inv_sy2[k];
                let u2 = u * u * inv_sx2[k];
                let e = (-(u2 + v2)).exp();
                let filament = (-(v2 * 4.8 + u2 * 1.12)).exp();
                let intensity = (e * 0.54 + filament * 0.56) * gain[k];
                let col = lobe_colors[k];
                lr += col.r * intensity;
                lg += col.g * intensity;
                lb += col.b * intensity;
            }

            let max_c = lr.max(lg).max(lb);
            if max_c > 0.66 {
                let scale_c = (0.66 + 0.44 * (1.0 - (-1.45 * (max_c - 0.66)).exp())) / max_c;
                lr *= scale_c;
                lg *= scale_c;
                lb *= scale_c;
            }

            let core_glow = (-(r2 * 5.2)).exp() * (0.14 + 0.24 * voice_drive);
            lr += (heart_base.r * 0.70 + 0.30) * core_glow;
            lg += (heart_base.g * 0.70 + 0.30) * core_glow;
            lb += (heart_base.b * 0.70 + 0.30) * core_glow;

            let caustic_d = (radial_t - 0.84) * 7.5;
            let caustic_ring = (-caustic_d * caustic_d).exp() * (0.16 + 0.14 * activity);
            let fresnel = radial_t.powi(3) * (0.38 + 0.24 * activity) + caustic_ring;
            let ang = ny.atan2(nx) - t * 0.85;
            let rim_c = lerp_color(
                palette.c0,
                lerp_color(palette.c1, palette.c2, 0.5 + 0.5 * ang.sin()),
                0.5 + 0.5 * ang.cos(),
            );
            lr += (rim_c.r * 0.74 + 0.26) * fresnel;
            lg += (rim_c.g * 0.74 + 0.26) * fresnel;
            lb += (rim_c.b * 0.74 + 0.26) * fresnel;

            let hx = nx + 0.28;
            let hy = ny + 0.38;
            let spec_crescent =
                (-(hx * hx * 3.6 + hy * hy * 7.4) * 2.5).exp() * 0.48 * (1.0 - radial_t * 0.32);
            let px2 = nx + 0.44;
            let py2 = ny + 0.46;
            let spec_spark = (-(px2 * px2 + py2 * py2) * 34.0).exp() * 0.52;
            let spec = spec_crescent + spec_spark;
            lr += spec;
            lg += spec;
            lb += spec * 1.05;

            if ny > 0.22 {
                let bx = nx - 0.20;
                let by = ny - 0.62;
                let bounce = (-(bx * bx * 3.0 + by * by * 9.5) * 2.2).exp() * 0.22;
                lr += bounce_col.r * bounce;
                lg += bounce_col.g * bounce;
                lb += bounce_col.b * bounce;
            }

            add_luminous_px(
                canvas,
                px,
                py,
                lr * sphere_cov,
                lg * sphere_cov,
                lb * sphere_cov,
                0.0,
            );

            let rim_ring = (0.5 - (edge_px + 0.5).abs()).clamp(0.0, 1.0);
            if rim_ring > 0.01 {
                let ring_a = if dark_surface { 0.40 } else { 0.50 };
                blend_px(
                    canvas,
                    px,
                    py,
                    with_alpha(rgba_f(1.0, 1.0, 1.0, ring_a), rim_ring),
                    1.0,
                );
            }
        }
    }
}
