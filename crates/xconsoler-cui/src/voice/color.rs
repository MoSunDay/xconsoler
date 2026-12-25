//! Premultiplied ARGB8888/BGRA8888 color arithmetic, Porter-Duff SrcOver,
//! additive bloom blending, and 4x4 Bayer dithering for the Siri Liquid Glass overlay.

/// Straight (non-premultiplied) sRGB color with components in `0.0..=1.0`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VoiceColor {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

#[inline]
pub const fn rgba8(r: u8, g: u8, b: u8, a: u8) -> VoiceColor {
    VoiceColor {
        r: (r as f32) / 255.0,
        g: (g as f32) / 255.0,
        b: (b as f32) / 255.0,
        a: (a as f32) / 255.0,
    }
}

#[inline]
pub const fn rgb8(r: u8, g: u8, b: u8) -> VoiceColor {
    rgba8(r, g, b, 255)
}

#[inline]
pub const fn rgba_f(r: f32, g: f32, b: f32, a: f32) -> VoiceColor {
    VoiceColor { r, g, b, a }
}

#[inline]
pub fn with_alpha(c: VoiceColor, factor: f32) -> VoiceColor {
    VoiceColor {
        r: c.r,
        g: c.g,
        b: c.b,
        a: (c.a * factor).clamp(0.0, 1.0),
    }
}

#[inline]
pub fn lerp_color(a: VoiceColor, b: VoiceColor, t: f32) -> VoiceColor {
    let t = t.clamp(0.0, 1.0);
    VoiceColor {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

#[inline]
pub fn bayer_dither(x: u32, y: u32) -> f32 {
    const MATRIX: [u8; 16] = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];
    let idx = (((y & 3) << 2) | (x & 3)) as usize;
    ((MATRIX[idx] as f32 + 0.5) / 16.0 - 0.5) / 255.0
}

#[inline]
fn to_u8_dither(v: f32, dither: f32) -> u32 {
    ((v + dither).clamp(0.0, 1.0) * 255.0 + 0.5) as u32
}

#[inline]
pub fn pack_premul_dither(c: VoiceColor, x: u32, y: u32) -> u32 {
    let a = c.a.clamp(0.0, 1.0);
    if a <= 0.0001 {
        return 0;
    }
    let d = bayer_dither(x, y);
    let aa = to_u8_dither(a, 0.0);
    let rr = to_u8_dither(c.r * a, d).min(aa);
    let gg = to_u8_dither(c.g * a, d).min(aa);
    let bb = to_u8_dither(c.b * a, d).min(aa);
    (aa << 24) | (rr << 16) | (gg << 8) | bb
}

#[inline]
pub fn unpack_premul(px: u32) -> (f32, f32, f32, f32) {
    let inv = 1.0 / 255.0;
    let a = ((px >> 24) & 0xFF) as f32 * inv;
    let r = ((px >> 16) & 0xFF) as f32 * inv;
    let g = ((px >> 8) & 0xFF) as f32 * inv;
    let b = (px & 0xFF) as f32 * inv;
    (r, g, b, a)
}

/// Porter-Duff `SrcOver` compositing of straight `src` scaled by `cov`.
#[inline]
pub fn blend_src_over(dst: u32, src: VoiceColor, cov: f32, x: u32, y: u32) -> u32 {
    let sa = (src.a * cov).clamp(0.0, 1.0);
    if sa <= 0.0002 {
        return dst;
    }
    if sa >= 0.9995 {
        return pack_premul_dither(VoiceColor { a: 1.0, ..src }, x, y);
    }
    let sr = src.r.clamp(0.0, 1.0) * sa;
    let sg = src.g.clamp(0.0, 1.0) * sa;
    let sb = src.b.clamp(0.0, 1.0) * sa;

    let inv_sa = 1.0 - sa;
    let (dr, dg, db, da) = unpack_premul(dst);
    let oa = sa + da * inv_sa;
    let d = bayer_dither(x, y);
    let aa = to_u8_dither(oa, 0.0);
    let rr = to_u8_dither(sr + dr * inv_sa, d).min(aa);
    let gg = to_u8_dither(sg + dg * inv_sa, d).min(aa);
    let bb = to_u8_dither(sb + db * inv_sa, d).min(aa);
    (aa << 24) | (rr << 16) | (gg << 8) | bb
}

/// Luminous additive/screen-hybrid blend with filmic shoulder for the Siri orb & waves.
#[inline]
pub fn blend_luminous(dst: u32, r_add: f32, g_add: f32, b_add: f32, a_add: f32) -> u32 {
    if a_add <= 0.0002 && r_add <= 0.0002 && g_add <= 0.0002 && b_add <= 0.0002 {
        return dst;
    }
    let (dr, dg, db, da) = unpack_premul(dst);
    let oa = (da + a_add * (1.0 - da)).clamp(0.0, 1.0);
    let rr = soft_shoulder(dr + r_add, oa).max(dr).min(oa);
    let gg = soft_shoulder(dg + g_add, oa).max(dg).min(oa);
    let bb = soft_shoulder(db + b_add, oa).max(db).min(oa);
    let aa = (oa * 255.0 + 0.5) as u32;
    let r8 = ((rr * 255.0 + 0.5) as u32).min(aa);
    let g8 = ((gg * 255.0 + 0.5) as u32).min(aa);
    let b8 = ((bb * 255.0 + 0.5) as u32).min(aa);
    (aa << 24) | (r8 << 16) | (g8 << 8) | b8
}

#[inline(always)]
fn soft_shoulder(v: f32, max_a: f32) -> f32 {
    if max_a <= 0.0001 || v <= 0.0 {
        return 0.0;
    }
    // Fast path: 95% of pixels sit below the 0.75 knee -> zero division, zero LUT.
    let knee = 0.75 * max_a;
    if v <= knee {
        return v;
    }
    let excess = (v - knee) / max_a;
    let shaped = 0.75 + 0.25 * (1.0 - super::fast_math::exp_neg_fast(4.0 * excess));
    (shaped * max_a).min(max_a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blend_luminous_never_darkens_bright_pixels() {
        let white = 0xFFFF_FFFFu32;
        assert_eq!(blend_luminous(white, 0.002, 0.002, 0.002, 0.002), white);
    }
}
