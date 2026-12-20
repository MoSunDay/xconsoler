//! Pure-Rust Siri-inspired 4-layer holographic silk audio wave renderer.

use super::anim::AudioEnergy;
use super::canvas::{add_luminous_px, blend_px, RectF, VoiceCanvas};
use super::color::{lerp_color, rgba_f, VoiceColor};
use super::palette::{SiriPalette, SiriPhase};

/// Draws the animated 4-layer Siri holographic silk wave strip inside `bounds`.
pub fn draw_siri_wave(
    canvas: &mut VoiceCanvas,
    bounds: RectF,
    phase: SiriPhase,
    time_sec: f32,
    energy: AudioEnergy,
    palette: &SiriPalette,
    dark_surface: bool,
) {
    if bounds.w <= 8.0 || bounds.h <= 4.0 {
        return;
    }
    let s = canvas.scale;
    let x0 = (bounds.x * s).floor().max(0.0) as u32;
    let y0 = (bounds.y * s).floor().max(0.0) as u32;
    let x1 = ((bounds.x + bounds.w) * s).ceil().min(canvas.width as f32) as u32;
    let y1 = ((bounds.y + bounds.h) * s).ceil().min(canvas.height as f32) as u32;
    if x1 <= x0 || y1 <= y0 {
        return;
    }

    let col_count = (x1 - x0) as usize;
    let mid_y = (bounds.y + bounds.h * 0.5) * s;
    let max_amp = (bounds.h * 0.45) * s;
    let inv_half_w = 2.0 / (col_count as f32).max(1.0);

    let (base_amp, speed_mul, shimmer_mode) = match phase {
        SiriPhase::OcThinking => (0.30, 1.90, true),
        SiriPhase::OcBargeIn => (0.48, 2.25, false),
        SiriPhase::OcTts => (0.26, 1.18, false),
        SiriPhase::OcSpeaking => (0.18, 1.38, false),
        SiriPhase::OcListening | SiriPhase::Idle => (0.14, 0.80, false),
        SiriPhase::Error => (0.08, 0.45, false),
    };

    let drive = energy.rms.clamp(0.0, 1.0);
    let filament_col = lerp_color(
        palette.c3,
        rgba_f(1.0, 1.0, 1.0, 1.0),
        if dark_surface { 0.35 } else { 0.08 },
    );
    let colors = [palette.c0, palette.c1, palette.c2, filament_col];
    let freqs = [2.05_f32, 2.95, 3.95, 5.10];
    let speeds = [3.05_f32, -2.50, 3.95, -4.65];
    let phases = [0.0_f32, 1.75, 3.55, 5.10];
    let band_drives = [
        (base_amp + 0.78 * (0.45 * drive + 0.55 * energy.bands[0])).clamp(0.09, 1.0),
        (base_amp + 0.84 * (0.40 * drive + 0.60 * energy.bands[1])).clamp(0.09, 1.0),
        (base_amp + 0.82 * (0.35 * drive + 0.65 * energy.bands[2])).clamp(0.09, 1.0),
        (base_amp * 0.85 + 0.80 * (0.30 * drive + 0.70 * energy.bands[3])).clamp(0.08, 1.0),
    ];

    let mut env = vec![0.0_f32; col_count];
    let mut center_bloom_x = vec![0.0_f32; col_count];
    let mut sparkle_x = vec![0.0_f32; col_count];
    let mut wave_y = [
        vec![0.0_f32; col_count],
        vec![0.0_f32; col_count],
        vec![0.0_f32; col_count],
        vec![0.0_f32; col_count],
    ];
    let mut wave_env_h = [
        vec![0.0_f32; col_count],
        vec![0.0_f32; col_count],
        vec![0.0_f32; col_count],
        vec![0.0_f32; col_count],
    ];

    let spark_pos = (time_sec * 0.72).sin() * 0.62;
    for c in 0..col_count {
        let u = (c as f32 + 0.5) * inv_half_w - 1.0;
        let one_minus = (1.0 - u * u).max(0.0);
        let win = one_minus * one_minus;
        env[c] = win;
        center_bloom_x[c] = (-u * u * 3.6).exp() * win;
        let sd = (u - spark_pos) * 3.4;
        sparkle_x[c] = 1.0 + 0.32 * (-sd * sd).exp();

        for k in 0..4 {
            let ph = time_sec * speeds[k] * speed_mul + phases[k];
            let primary = (u * freqs[k] * std::f32::consts::PI + ph).sin();
            let harmonic = 0.34 * (u * freqs[k] * 1.85 * std::f32::consts::PI - ph * 1.24).cos();
            let shimmer = if shimmer_mode {
                let travel =
                    ((u - ((time_sec * 0.95 + k as f32 * 0.25).fract() * 2.4 - 1.2)) * 3.2).powi(2);
                0.35 + 0.65 * (-travel).exp()
            } else {
                1.0
            };
            let amp_mul = if k == 3 { 0.62 } else { 0.76 };
            let amp_px = max_amp * band_drives[k] * win * shimmer;
            wave_y[k][c] = (primary + harmonic) * amp_mul * amp_px;
            wave_env_h[k][c] =
                (amp_px.abs() * if k == 3 { 0.42 } else { 0.85 }).max(1.10 * s * win);
        }
    }

    let ridge_sigma = (1.10 * s).max(0.92);
    let inv_ridge2 = 1.0 / (2.0 * ridge_sigma * ridge_sigma);
    let fine_sigma = (0.72 * s).max(0.65);
    let inv_fine2 = 1.0 / (2.0 * fine_sigma * fine_sigma);
    let intensity_scale = if dark_surface { 0.84 } else { 0.82 };
    let baseline_col = lerp_color(palette.c0, palette.c1, 0.5);
    let bloom_col = lerp_color(palette.c1, palette.c2, 0.45);
    let bloom_strength = (0.14 + 0.26 * drive) * if dark_surface { 1.0 } else { 0.55 };

    for py in y0..y1 {
        let dy = py as f32 + 0.5 - mid_y;
        let abs_dy = dy.abs();
        let center_line = (-abs_dy * abs_dy / (1.25 * s * s)).exp() * 0.26;
        let bloom_y = (-abs_dy * abs_dy / (28.0 * s * s)).exp() * bloom_strength;
        for c in 0..col_count {
            let w = env[c];
            if w <= 0.002 {
                continue;
            }
            let edge_fade = w.powf(0.85);
            let spark = sparkle_x[c];
            let px = x0 + c as u32;
            let cb = bloom_y * center_bloom_x[c];
            let mut r_sum = baseline_col.r * center_line * edge_fade + bloom_col.r * cb;
            let mut g_sum = baseline_col.g * center_line * edge_fade + bloom_col.g * cb;
            let mut b_sum = baseline_col.b * center_line * edge_fade + bloom_col.b * cb;
            let mut w_sum = center_line * edge_fade + cb * 0.75;
            let mut a_sum = center_line * edge_fade * 0.45 + cb * 0.35;
            let mut peak_ridge = 0.0_f32;

            for k in 0..4 {
                let wy = wave_y[k][c];
                let env_h = wave_env_h[k][c];
                let is_fine = k == 3;
                let body = if !is_fine && abs_dy <= env_h + 2.0 * s {
                    let norm = (abs_dy / env_h.max(1.0)).clamp(0.0, 1.4);
                    let fill = (1.0 - (norm / 1.12).powi(2)).max(0.0);
                    fill * 0.24 * w
                } else {
                    0.0
                };
                let d1 = dy - wy;
                let d2 = dy + wy * 0.74;
                let inv_r = if is_fine { inv_fine2 } else { inv_ridge2 };
                let ridge1 = (-d1 * d1 * inv_r).exp();
                let ridge2 = if is_fine {
                    0.0
                } else {
                    (-d2 * d2 * inv_r).exp() * 0.44
                };
                let energy_boost = (0.52 + 0.48 * band_drives[k]) * spark;
                let ridge_w = if is_fine { 0.46 } else { 0.52 };
                let ridge_val = (ridge1 + ridge2) * ridge_w * energy_boost * edge_fade;
                peak_ridge = peak_ridge.max(ridge1 * energy_boost * edge_fade);
                let contrib = (body + ridge_val) * intensity_scale;

                if contrib > 0.002 {
                    let col = colors[k];
                    r_sum += col.r * contrib;
                    g_sum += col.g * contrib;
                    b_sum += col.b * contrib;
                    w_sum += contrib;
                    a_sum += contrib * 0.36;
                }
            }

            if dark_surface {
                if r_sum > 0.003 || g_sum > 0.003 || b_sum > 0.003 {
                    add_luminous_px(canvas, px, py, r_sum, g_sum, b_sum, a_sum.min(0.62));
                }
            } else if w_sum > 0.004 {
                let inv_w = 1.0 / w_sum;
                let sheen = (peak_ridge * 0.24).clamp(0.0, 0.28);
                let pigment = VoiceColor {
                    r: ((r_sum * inv_w) * 0.74 + sheen).clamp(0.0, 1.0),
                    g: ((g_sum * inv_w) * 0.72 + sheen).clamp(0.0, 1.0),
                    b: ((b_sum * inv_w) * 0.84 + sheen).clamp(0.0, 1.0),
                    a: (w_sum * 0.90).clamp(0.0, 0.94),
                };
                blend_px(canvas, px, py, pigment, 1.0);
            }
        }
    }
}
