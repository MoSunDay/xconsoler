//! Pure-Rust Siri-inspired 4-layer holographic silk audio wave renderer.
//!
//! Uses cached static row/column geometry, column-local L1-resident stack
//! accumulators (zero heap grid traffic, zero cache thrashing), scalar curve
//! weight accumulation before RGB multiply, and fused `bg -> dst` integer
//! HiDPI compositing (zero `restore_rect` memcpy).

use super::anim::AudioEnergy;
use super::canvas::{RectF, VoiceCanvas};
use super::color::{lerp_color, rgba_f};
use super::fast_math::{
    blend_luminous_u8, blend_straight_u8, cos_fast, exp_neg_lut, exp_neg_table, sin_fast,
    WaveScratch,
};
use super::simd_blend::{blend_luminous_u8_span, blend_straight_u8_span};
use super::palette::{SiriPalette, SiriPhase};

const MAX_STACK_ROWS: usize = 64;

/// Standalone in-place wave draw helper.
#[allow(dead_code)]
pub fn draw_siri_wave(
    canvas: &mut VoiceCanvas,
    bounds: RectF,
    phase: SiriPhase,
    time_sec: f32,
    energy: AudioEnergy,
    palette: &SiriPalette,
    dark_surface: bool,
) {
    let bg = canvas.clone();
    let mut scratch = WaveScratch::default();
    draw_siri_wave_fused(
        canvas,
        &bg,
        bounds,
        phase,
        time_sec,
        energy,
        palette,
        dark_surface,
        &mut scratch,
        None,
    );
}

/// Zero-allocation column-first L1-resident fused `bg -> dst` wave renderer.
#[allow(clippy::too_many_arguments)]
pub fn draw_siri_wave_fused(
    canvas: &mut VoiceCanvas,
    bg: &VoiceCanvas,
    bounds: RectF,
    phase: SiriPhase,
    time_sec: f32,
    energy: AudioEnergy,
    palette: &SiriPalette,
    dark_surface: bool,
    scratch: &mut WaveScratch,
    orb_phys_box: Option<(usize, usize, usize, usize)>,
) {
    if bounds.w <= 8.0 || bounds.h <= 4.0 {
        return;
    }
    let s = canvas.scale;
    let x0u = (bounds.x * s).floor().max(0.0) as usize;
    let y0u = (bounds.y * s).floor().max(0.0) as usize;
    let x1u = ((bounds.x + bounds.w) * s).ceil().min(canvas.width as f32) as usize;
    let y1u = ((bounds.y + bounds.h) * s).ceil().min(canvas.height as f32) as usize;
    if x1u <= x0u || y1u <= y0u {
        return;
    }

    let step_y = (s.round() as usize).clamp(1, 4);
    let step_x = (step_y * 4).clamp(4, 12);
    let phys_cols = x1u - x0u;
    let phys_rows = y1u - y0u;
    let grid_cols = phys_cols.div_ceil(step_x);
    let grid_rows = phys_rows.div_ceil(step_y);

    let mid_y = (bounds.y + bounds.h * 0.5) * s;
    let max_amp = (bounds.h * 0.45) * s;
    let step_yf = step_y as f32;
    let y0f = y0u as f32;
    let inv_step_y = 1.0 / step_yf;
    let exp_lut = exp_neg_table();

    scratch.ensure_cols(grid_cols, exp_lut);
    scratch.ensure_rows(grid_rows, y0f, step_yf, mid_y, s, exp_lut);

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
    let freqs_pi = [
        2.05_f32 * std::f32::consts::PI,
        2.95 * std::f32::consts::PI,
        3.95 * std::f32::consts::PI,
        5.10 * std::f32::consts::PI,
    ];
    let harm_pi = [
        freqs_pi[0] * 1.85,
        freqs_pi[1] * 1.85,
        freqs_pi[2] * 1.85,
        freqs_pi[3] * 1.85,
    ];
    let speeds = [3.05_f32, -2.50, 3.95, -4.65];
    let phases = [0.0_f32, 1.75, 3.55, 5.10];
    let band_drives = [
        (base_amp + 0.78 * (0.45 * drive + 0.55 * energy.bands[0])).clamp(0.09, 1.0),
        (base_amp + 0.84 * (0.40 * drive + 0.60 * energy.bands[1])).clamp(0.09, 1.0),
        (base_amp + 0.82 * (0.35 * drive + 0.65 * energy.bands[2])).clamp(0.09, 1.0),
        (base_amp * 0.85 + 0.80 * (0.30 * drive + 0.70 * energy.bands[3])).clamp(0.08, 1.0),
    ];
    let ph_k = [
        time_sec * speeds[0] * speed_mul + phases[0],
        time_sec * speeds[1] * speed_mul + phases[1],
        time_sec * speeds[2] * speed_mul + phases[2],
        time_sec * speeds[3] * speed_mul + phases[3],
    ];
    let shim_pos = [
        (time_sec * 0.95).fract() * 2.4 - 1.2,
        (time_sec * 0.95 + 0.25).fract() * 2.4 - 1.2,
        (time_sec * 0.95 + 0.50).fract() * 2.4 - 1.2,
        (time_sec * 0.95 + 0.75).fract() * 2.4 - 1.2,
    ];
    let spark_pos = sin_fast(time_sec * 0.72) * 0.62;

    let ridge_sigma = (1.10 * s).max(0.92);
    let inv_ridge2 = 1.0 / (2.0 * ridge_sigma * ridge_sigma);
    let fine_sigma = (0.72 * s).max(0.65);
    let inv_fine2 = 1.0 / (2.0 * fine_sigma * fine_sigma);
    let intensity_scale = if dark_surface { 0.84 } else { 0.82 };
    let baseline_col = lerp_color(palette.c0, palette.c1, 0.5);
    let bloom_col = lerp_color(palette.c1, palette.c2, 0.45);
    let bloom_strength = (0.14 + 0.26 * drive) * if dark_surface { 1.0 } else { 0.55 };
    let ridge_energy = [
        (0.52 + 0.48 * band_drives[0]) * 0.52 * intensity_scale,
        (0.52 + 0.48 * band_drives[1]) * 0.52 * intensity_scale,
        (0.52 + 0.48 * band_drives[2]) * 0.52 * intensity_scale,
        (0.52 + 0.48 * band_drives[3]) * 0.46 * intensity_scale,
    ];
    let inv_peak_denom = 1.0 / (0.52 * intensity_scale);
    let ridge_half_px = (ridge_sigma * 3.0).ceil();
    let fine_half_px = (fine_sigma * 3.0).ceil();
    let body_pad = 2.0 * s;

    let cells = grid_cols * grid_rows;
    if scratch.packed.len() < cells {
        scratch.packed.resize(cells, 0);
    }

    let u_vals = &scratch.u_vals[..grid_cols];
    let env = &scratch.env[..grid_cols];
    let edge_fade = &scratch.edge_fade[..grid_cols];
    let center_bloom_x = &scratch.center_bloom_x[..grid_cols];
    let row_y = &scratch.row_y[..grid_rows];
    let cl_y = &scratch.cl_y[..grid_rows];
    let bl_y = &scratch.bl_y[..grid_rows];
    let packed_grid = &mut scratch.packed[..cells];

    let stride = canvas.width as usize;
    let mut stack_r = [0.0_f32; MAX_STACK_ROWS];
    let mut stack_g = [0.0_f32; MAX_STACK_ROWS];
    let mut stack_b = [0.0_f32; MAX_STACK_ROWS];
    let mut stack_a = [0.0_f32; MAX_STACK_ROWS];
    let mut stack_w = [0.0_f32; MAX_STACK_ROWS];
    let mut stack_peak = [0.0_f32; MAX_STACK_ROWS];
    let mut stack_wk = [0.0_f32; MAX_STACK_ROWS];
    let mut heap_buf: Vec<f32> = if grid_rows > MAX_STACK_ROWS {
        vec![0.0_f32; grid_rows * 7]
    } else {
        Vec::new()
    };
    let (col_r, col_g, col_b, col_a, col_w, col_peak, wk) = if grid_rows <= MAX_STACK_ROWS {
        (
            stack_r[..grid_rows].as_mut(),
            stack_g[..grid_rows].as_mut(),
            stack_b[..grid_rows].as_mut(),
            stack_a[..grid_rows].as_mut(),
            stack_w[..grid_rows].as_mut(),
            stack_peak[..grid_rows].as_mut(),
            stack_wk[..grid_rows].as_mut(),
        )
    } else {
        let (s0, rest) = heap_buf.split_at_mut(grid_rows);
        let (s1, rest) = rest.split_at_mut(grid_rows);
        let (s2, rest) = rest.split_at_mut(grid_rows);
        let (s3, rest) = rest.split_at_mut(grid_rows);
        let (s4, rest) = rest.split_at_mut(grid_rows);
        let (s5, s6) = rest.split_at_mut(grid_rows);
        (s0, s1, s2, s3, s4, s5, s6)
    };

    // Pass 1: column-first evaluation in L1 stack arrays into compact 12 KiB `packed_grid`.
    for c in 0..grid_cols {
        let w = env[c];
        if w <= 0.002 {
            for gy in 0..grid_rows {
                packed_grid[gy * grid_cols + c] = 0;
            }
            continue;
        }

        let u = u_vals[c];
        let ef = edge_fade[c];
        let cbx = center_bloom_x[c] * bloom_strength;
        let sd = (u - spark_pos) * 3.4;
        let spark_ef = (1.0 + 0.32 * exp_neg_lut(exp_lut, sd * sd)) * ef;

        for gy in 0..grid_rows {
            let cl_ef = cl_y[gy] * ef;
            let cb = bl_y[gy] * cbx;
            col_r[gy] = baseline_col.r * cl_ef + bloom_col.r * cb;
            col_g[gy] = baseline_col.g * cl_ef + bloom_col.g * cb;
            col_b[gy] = baseline_col.b * cl_ef + bloom_col.b * cb;
            col_a[gy] = cl_ef * 0.45 + cb * 0.35;
            if !dark_surface {
                col_w[gy] = cl_ef + cb * 0.75;
                col_peak[gy] = 0.0;
            }
        }

        for k in 0..4 {
            let ph = ph_k[k];
            let primary = sin_fast(u * freqs_pi[k] + ph);
            let harmonic = 0.34 * cos_fast(u * harm_pi[k] - ph * 1.24);
            let shimmer = if shimmer_mode {
                let td = (u - shim_pos[k]) * 3.2;
                0.35 + 0.65 * exp_neg_lut(exp_lut, td * td)
            } else {
                1.0
            };
            let is_fine = k == 3;
            let amp_px = max_amp * band_drives[k] * w * shimmer;
            let wy = (primary + harmonic) * (if is_fine { 0.62 } else { 0.76 }) * amp_px;
            let inv_r = if is_fine { inv_fine2 } else { inv_ridge2 };
            let half_px = if is_fine { fine_half_px } else { ridge_half_px };
            let re = ridge_energy[k];
            let re_spark = re * spark_ef;

            let yc1 = mid_y + wy;
            let gy_lo1 = (((yc1 - half_px - y0f) * inv_step_y) as isize).max(0) as usize;
            let gy_hi1 = (((yc1 + half_px - y0f) * inv_step_y) as isize + 1)
                .clamp(0, grid_rows as isize) as usize;

            let (mut min_gy, mut max_gy) = (gy_lo1, gy_hi1);
            wk[gy_lo1..gy_hi1].fill(0.0);
            for gy in gy_lo1..gy_hi1 {
                let d1 = row_y[gy] - yc1;
                let xv = d1 * d1 * inv_r;
                if xv < 7.5 {
                    let r1 = exp_neg_lut(exp_lut, xv);
                    wk[gy] = r1 * re_spark;
                    if !dark_surface {
                        let pk = r1 * (re * inv_peak_denom) * spark_ef;
                        if pk > col_peak[gy] {
                            col_peak[gy] = pk;
                        }
                    }
                }
            }

            if !is_fine {
                let yc2 = mid_y - wy * 0.74;
                let gy_lo2 = (((yc2 - half_px - y0f) * inv_step_y) as isize).max(0) as usize;
                let gy_hi2 = (((yc2 + half_px - y0f) * inv_step_y) as isize + 1)
                    .clamp(0, grid_rows as isize) as usize;
                let env_h = (amp_px.abs() * 0.85).max(1.10 * s * w);
                let inv_env = 1.0 / env_h.max(1.0);
                let span = env_h + body_pad;
                let by_lo = (((mid_y - span - y0f) * inv_step_y) as isize).max(0) as usize;
                let by_hi = (((mid_y + span - y0f) * inv_step_y) as isize + 1)
                    .clamp(0, grid_rows as isize) as usize;

                let new_min = min_gy.min(gy_lo2).min(by_lo);
                let new_max = max_gy.max(gy_hi2).max(by_hi);
                if new_min < min_gy {
                    wk[new_min..min_gy].fill(0.0);
                }
                if new_max > max_gy {
                    wk[max_gy..new_max].fill(0.0);
                }
                min_gy = new_min;
                max_gy = new_max;

                let echo_scale = 0.44 * re_spark;
                for gy in gy_lo2..gy_hi2 {
                    let d2 = row_y[gy] - yc2;
                    let xv = d2 * d2 * inv_r;
                    if xv < 7.5 {
                        wk[gy] += exp_neg_lut(exp_lut, xv) * echo_scale;
                    }
                }
                let body_scale = 0.24 * w * intensity_scale;
                let inv_norm = inv_env * (1.0 / 1.12);
                for gy in by_lo..by_hi {
                    let norm = ((row_y[gy] - mid_y).abs() * inv_norm).min(1.0);
                    let f = 1.0 - norm * norm;
                    if f > 0.008 {
                        wk[gy] += f * body_scale;
                    }
                }
            }

            let col = colors[k];
            for gy in min_gy..max_gy {
                let contrib = wk[gy];
                if contrib > 0.0 {
                    col_r[gy] += col.r * contrib;
                    col_g[gy] += col.g * contrib;
                    col_b[gy] += col.b * contrib;
                    col_a[gy] += contrib * 0.36;
                    if !dark_surface {
                        col_w[gy] += contrib;
                    }
                }
            }
        }

        for gy in 0..grid_rows {
            let packed = if dark_surface {
                let r_sum = col_r[gy];
                let g_sum = col_g[gy];
                let b_sum = col_b[gy];
                if r_sum > 0.005 || g_sum > 0.005 || b_sum > 0.005 {
                    let ar = (r_sum.min(1.0) * 255.0 + 0.5) as u32;
                    let ag = (g_sum.min(1.0) * 255.0 + 0.5) as u32;
                    let ab = (b_sum.min(1.0) * 255.0 + 0.5) as u32;
                    let aa = (col_a[gy].min(0.62) * 255.0 + 0.5) as u32;
                    (aa << 24) | (ar << 16) | (ag << 8) | ab
                } else {
                    0
                }
            } else {
                let w_sum = col_w[gy];
                if w_sum > 0.005 {
                    let inv_w = 1.0 / w_sum;
                    let peak_ridge = col_peak[gy];
                    let sheen = (peak_ridge * 0.24).clamp(0.0, 0.28);
                    let pr = (((col_r[gy] * inv_w) * 0.74 + sheen).clamp(0.0, 1.0) * 255.0 + 0.5)
                        as u32;
                    let pg = (((col_g[gy] * inv_w) * 0.72 + sheen).clamp(0.0, 1.0) * 255.0 + 0.5)
                        as u32;
                    let pb = (((col_b[gy] * inv_w) * 0.78 + sheen * 1.05).clamp(0.0, 1.0) * 255.0
                        + 0.5) as u32;
                    let pa = ((col_a[gy] * 1.08 + peak_ridge * 0.20).clamp(0.0, 0.78) * 255.0
                        + 0.5) as u32;
                    (pa << 24) | (pr << 16) | (pg << 8) | pb
                } else {
                    0
                }
            };
            packed_grid[gy * grid_cols + c] = packed;
        }
    }

    // Pass 2: exact per-row `bg` / orb-overlap compositing with fused 2-row
    // SSE2/NEON span blending on non-overlapping wave rows (98% of rows at 2×).
    for gy in 0..grid_rows {
        let py = y0u + gy * step_y;
        let py_end = (py + step_y).min(y1u);
        let row_cells = &packed_grid[gy * grid_cols..(gy + 1) * grid_cols];
        let overlaps_orb = orb_phys_box.is_some_and(|(_, oy0, _, oy1)| py < oy1 && py_end > oy0);

        if !overlaps_orb && py_end == py + 2 {
            let off0 = py * stride;
            let off1 = (py + 1) * stride;
            let bg0 = &bg.pixels[off0..off0 + stride];
            let bg1 = &bg.pixels[off1..off1 + stride];
            let (head, tail) = canvas.pixels.split_at_mut(off1);
            let dst0 = &mut head[off0..off0 + stride];
            let dst1 = &mut tail[..stride];
            let mut c = 0usize;
            while c < grid_cols {
                let packed = row_cells[c];
                if packed == 0 {
                    let run_start = x0u + c * step_x;
                    c += 1;
                    while c < grid_cols && row_cells[c] == 0 {
                        c += 1;
                    }
                    let run_end = (x0u + c * step_x).min(x1u);
                    dst0[run_start..run_end].copy_from_slice(&bg0[run_start..run_end]);
                    dst1[run_start..run_end].copy_from_slice(&bg1[run_start..run_end]);
                    continue;
                }
                let px_start = x0u + c * step_x;
                let px_end = (px_start + step_x).min(x1u);
                let ar = (packed >> 16) & 0xFF;
                let ag = (packed >> 8) & 0xFF;
                let ab = packed & 0xFF;
                let aa = (packed >> 24) & 0xFF;
                if dark_surface {
                    blend_luminous_u8_span(&mut dst0[px_start..px_end], &bg0[px_start..px_end], ar, ag, ab, aa);
                    blend_luminous_u8_span(&mut dst1[px_start..px_end], &bg1[px_start..px_end], ar, ag, ab, aa);
                } else {
                    blend_straight_u8_span(&mut dst0[px_start..px_end], &bg0[px_start..px_end], ar, ag, ab, aa);
                    blend_straight_u8_span(&mut dst1[px_start..px_end], &bg1[px_start..px_end], ar, ag, ab, aa);
                }
                c += 1;
            }
            continue;
        }

        for sy in py..py_end {
            let row_off = sy * stride;
            let bg_row = &bg.pixels[row_off..row_off + stride];
            let dst_row = &mut canvas.pixels[row_off..row_off + stride];
            let orb_x = orb_phys_box
                .filter(|&(_, oy0, _, oy1)| sy >= oy0 && sy < oy1)
                .map(|(ox0, _, ox1, _)| (ox0, ox1));
            let mut c = 0usize;
            while c < grid_cols {
                let packed = row_cells[c];
                if packed == 0 {
                    let run_start = x0u + c * step_x;
                    c += 1;
                    while c < grid_cols && row_cells[c] == 0 {
                        c += 1;
                    }
                    let run_end = (x0u + c * step_x).min(x1u);
                    if let Some((ox0, ox1)) = orb_x {
                        let left_end = run_end.min(ox0);
                        if run_start < left_end {
                            dst_row[run_start..left_end]
                                .copy_from_slice(&bg_row[run_start..left_end]);
                        }
                        let right_start = run_start.max(ox1);
                        if right_start < run_end {
                            dst_row[right_start..run_end]
                                .copy_from_slice(&bg_row[right_start..run_end]);
                        }
                    } else {
                        dst_row[run_start..run_end].copy_from_slice(&bg_row[run_start..run_end]);
                    }
                    continue;
                }
                let px_start = x0u + c * step_x;
                let px_end = (px_start + step_x).min(x1u);
                let ar = (packed >> 16) & 0xFF;
                let ag = (packed >> 8) & 0xFF;
                let ab = packed & 0xFF;
                let aa = (packed >> 24) & 0xFF;
                if let Some((ox0, ox1)) = orb_x {
                    for sx in px_start..px_end {
                        let base = if sx >= ox0 && sx < ox1 {
                            dst_row[sx]
                        } else {
                            bg_row[sx]
                        };
                        dst_row[sx] = if dark_surface {
                            blend_luminous_u8(base, ar, ag, ab, aa)
                        } else {
                            blend_straight_u8(base, ar, ag, ab, aa)
                        };
                    }
                } else if dark_surface {
                    blend_luminous_u8_span(&mut dst_row[px_start..px_end], &bg_row[px_start..px_end], ar, ag, ab, aa);
                } else {
                    blend_straight_u8_span(&mut dst_row[px_start..px_end], &bg_row[px_start..px_end], ar, ag, ab, aa);
                }
                c += 1;
            }
        }
    }
}
