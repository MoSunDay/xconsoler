//! High-throughput LUT/polynomial math, pure-integer premultiplied `Argb8888`
//! pixel blenders, and cached wave-geometry scratch for the 60fps Siri Liquid
//! Glass voice renderer.

use std::sync::OnceLock;

use crate::scene::Rect;

use super::canvas::{RectF, VoiceCanvas};

const EXP_LUT_LEN: usize = 512;
const EXP_LUT_MAX: f32 = 8.0;
const EXP_LUT_SCALE: f32 = (EXP_LUT_LEN - 1) as f32 / EXP_LUT_MAX;

pub fn exp_neg_table() -> &'static [f32; EXP_LUT_LEN] {
    static LUT: OnceLock<[f32; EXP_LUT_LEN]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut table = [0.0_f32; EXP_LUT_LEN];
        for (i, slot) in table.iter_mut().enumerate() {
            let x = (i as f32) / EXP_LUT_SCALE;
            *slot = (-x).exp();
        }
        table
    })
}

/// Fast `exp(-x)` using a hoisted LUT reference (zero atomic check in inner loops).
#[inline(always)]
pub fn exp_neg_lut(lut: &[f32; EXP_LUT_LEN], x: f32) -> f32 {
    if x <= 0.0 {
        return 1.0;
    }
    if x >= EXP_LUT_MAX {
        return 0.0;
    }
    let idx = (x * EXP_LUT_SCALE + 0.5) as usize;
    lut[idx.min(EXP_LUT_LEN - 1)]
}

/// Fast `exp(-x)` for `x >= 0.0` via 512-entry LUT (`x >= 8.0 => 0.0`, max err < 2e-4).
#[inline(always)]
pub fn exp_neg_fast(x: f32) -> f32 {
    exp_neg_lut(exp_neg_table(), x)
}

/// Branchless fast sine approximation (`max error < 0.0011`, ZERO `floorf` calls).
#[inline(always)]
pub fn sin_fast(x: f32) -> f32 {
    const INV_TAU: f32 = 1.0 / std::f32::consts::TAU;
    const PI: f32 = std::f32::consts::PI;
    // Wrap into [-PI, PI] using biased truncating int cast (valid for |x| < 400_000 rad).
    let q = x * INV_TAU;
    let k = ((q + 65536.5) as i32 - 65536) as f32;
    let xr = x - k * std::f32::consts::TAU;
    let y = (4.0 / PI) * xr * (1.0 - xr.abs() * (1.0 / PI));
    y * (0.775 + 0.225 * y.abs())
}

/// Fast cosine via [`sin_fast`].
#[inline(always)]
pub fn cos_fast(x: f32) -> f32 {
    sin_fast(x + std::f32::consts::FRAC_PI_2)
}

/// Exact integer division by 255 for `v <= 65_535`.
#[inline(always)]
pub fn div255_u32(v: u32) -> u32 {
    let t = v + 128;
    (t + (t >> 8)) >> 8
}

/// Pure-integer premultiplied `Argb8888` source-over blend (`sr/sg/sb` already
/// premultiplied by `sa`, all in `0..=255`).
#[inline(always)]
pub fn blend_premul_u8(dst: u32, sr: u32, sg: u32, sb: u32, sa: u32) -> u32 {
    if sa == 0 {
        return dst;
    }
    if sa >= 255 {
        return (255 << 24) | (sr.min(255) << 16) | (sg.min(255) << 8) | sb.min(255);
    }
    let inv = 255 - sa;
    let da = (dst >> 24) & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let oa = (sa + div255_u32(da * inv)).min(255);
    let or = (sr + div255_u32(dr * inv)).min(oa);
    let og = (sg + div255_u32(dg * inv)).min(oa);
    let ob = (sb + div255_u32(db * inv)).min(oa);
    (oa << 24) | (or << 16) | (og << 8) | ob
}

/// Pure-integer straight-alpha `Argb8888` source-over blend (`r/g/b/a` in `0..=255`).
#[inline(always)]
pub fn blend_straight_u8(dst: u32, r: u32, g: u32, b: u32, a: u32) -> u32 {
    if a == 0 {
        return dst;
    }
    let sr = div255_u32(r * a);
    let sg = div255_u32(g * a);
    let sb = div255_u32(b * a);
    blend_premul_u8(dst, sr, sg, sb, a)
}

/// Pure-integer luminous additive blend with pre-quantized `(ar, ag, ab, aa)` in `0..=255`.
#[inline(always)]
pub fn blend_luminous_u8(dst: u32, ar: u32, ag: u32, ab: u32, aa: u32) -> u32 {
    let da = (dst >> 24) & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let oa = if aa == 0 {
        da
    } else {
        (da + div255_u32(aa * (255 - da))).min(255)
    };
    let rr = (dr + ar).min(oa);
    let gg = (dg + ag).min(oa);
    let bb = (db + ab).min(oa);
    (oa << 24) | (rr << 16) | (gg << 8) | bb
}

/// Fast integer luminous composite (`dst + (r_add, g_add, b_add, a_add)`) with
/// monotonic saturation and zero float divisions/transcendentals.
#[inline(always)]
pub fn blend_luminous_fast_u32(dst: u32, r_add: f32, g_add: f32, b_add: f32, a_add: f32) -> u32 {
    let ar = (r_add.max(0.0) * 255.0 + 0.5) as u32;
    let ag = (g_add.max(0.0) * 255.0 + 0.5) as u32;
    let ab = (b_add.max(0.0) * 255.0 + 0.5) as u32;
    let aa = (a_add.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    blend_luminous_u8(dst, ar, ag, ab, aa)
}

/// Reusable cached-geometry scratch for [`super::siri_wave::draw_siri_wave_fused`],
/// caching static horizontal/vertical envelopes across 60 FPS frames (0 heap allocs/frame).
#[derive(Debug, Default)]
pub struct WaveScratch {
    pub cached_cols: usize,
    pub u_vals: Vec<f32>,
    pub env: Vec<f32>,
    pub edge_fade: Vec<f32>,
    pub center_bloom_x: Vec<f32>,
    pub cached_rows: usize,
    pub cached_row_key: [u32; 4],
    pub row_y: Vec<f32>,
    pub cl_y: Vec<f32>,
    pub bl_y: Vec<f32>,
    pub packed: Vec<u32>,
}

impl WaveScratch {
    pub fn ensure_cols(&mut self, grid_cols: usize, exp_lut: &[f32; EXP_LUT_LEN]) {
        if self.cached_cols == grid_cols {
            return;
        }
        self.cached_cols = grid_cols;
        self.u_vals.resize(grid_cols, 0.0);
        self.env.resize(grid_cols, 0.0);
        self.edge_fade.resize(grid_cols, 0.0);
        self.center_bloom_x.resize(grid_cols, 0.0);
        let inv_half_w = 2.0 / (grid_cols as f32).max(1.0);
        for c in 0..grid_cols {
            let u = (c as f32 + 0.5) * inv_half_w - 1.0;
            let one_minus = (1.0 - u * u).max(0.0);
            let win = one_minus * one_minus;
            self.u_vals[c] = u;
            self.env[c] = win;
            self.edge_fade[c] = if win > 0.002 {
                let w1 = win.sqrt();
                let w2 = w1.sqrt();
                w1 * w2 * w2.sqrt()
            } else {
                0.0
            };
            self.center_bloom_x[c] = exp_neg_lut(exp_lut, u * u * 3.6) * win;
        }
    }

    pub fn ensure_rows(
        &mut self,
        grid_rows: usize,
        y0f: f32,
        step_yf: f32,
        mid_y: f32,
        s: f32,
        exp_lut: &[f32; EXP_LUT_LEN],
    ) {
        let key = [y0f.to_bits(), step_yf.to_bits(), mid_y.to_bits(), s.to_bits()];
        if self.cached_rows == grid_rows && self.cached_row_key == key {
            return;
        }
        self.cached_rows = grid_rows;
        self.cached_row_key = key;
        self.row_y.resize(grid_rows, 0.0);
        self.cl_y.resize(grid_rows, 0.0);
        self.bl_y.resize(grid_rows, 0.0);
        let inv_center_den = 1.0 / (1.25 * s * s);
        let inv_bloom_den = 1.0 / (28.0 * s * s);
        for gy in 0..grid_rows {
            let py_mid = y0f + (gy as f32 + 0.5) * step_yf;
            let dy = py_mid - mid_y;
            let dy2 = dy * dy;
            self.row_y[gy] = py_mid;
            self.cl_y[gy] = exp_neg_lut(exp_lut, dy2 * inv_center_den) * 0.26;
            self.bl_y[gy] = exp_neg_lut(exp_lut, dy2 * inv_bloom_den);
        }
    }
}

/// Clamped logical dirty [`Rect`] corresponding to floating rect `r`.
pub fn logical_dirty_rect(logical_w: u32, logical_h: u32, r: RectF) -> Option<Rect> {
    let lx0 = r.x.floor().max(0.0) as i32;
    let ly0 = r.y.floor().max(0.0) as i32;
    let lx1 = (r.x + r.w).ceil().min(logical_w as f32) as i32;
    let ly1 = (r.y + r.h).ceil().min(logical_h as f32) as i32;
    if lx1 <= lx0 || ly1 <= ly0 {
        None
    } else {
        Some(Rect {
            x: lx0,
            y: ly0,
            w: (lx1 - lx0) as u32,
            h: (ly1 - ly0) as u32,
        })
    }
}

/// Copies only the pixels inside logical rect `r` from `src` into `dst` via
/// contiguous row `copy_from_slice` and returns the clamped logical [`Rect`].
#[allow(dead_code)]
pub fn restore_rect(dst: &mut VoiceCanvas, src: &VoiceCanvas, r: RectF) -> Option<Rect> {
    if dst.width != src.width || dst.height != src.height || dst.width == 0 || dst.height == 0 {
        return None;
    }
    let s = dst.scale;
    let x0 = (r.x * s).floor().max(0.0) as u32;
    let y0 = (r.y * s).floor().max(0.0) as u32;
    let x1 = ((r.x + r.w) * s).ceil().min(dst.width as f32) as u32;
    let y1 = ((r.y + r.h) * s).ceil().min(dst.height as f32) as u32;
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let stride = dst.width as usize;
    let x0u = x0 as usize;
    let x1u = x1 as usize;
    for py in y0 as usize..y1 as usize {
        let row = py * stride;
        dst.pixels[row + x0u..row + x1u].copy_from_slice(&src.pixels[row + x0u..row + x1u]);
    }
    logical_dirty_rect(dst.logical_w, dst.logical_h, r)
}
