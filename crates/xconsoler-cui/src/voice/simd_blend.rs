//! Zero-dependency baseline SIMD (x86_64 SSE2 / aarch64 NEON) + portable scalar
//! fallback span blenders for premultiplied `Argb8888` voice overlay compositing.
//!
//! Bit-for-bit identical to [`super::fast_math::blend_luminous_u8`],
//! [`super::fast_math::blend_premul_u8`], and [`super::fast_math::blend_straight_u8`].

use super::fast_math::{blend_luminous_u8, blend_premul_u8, div255_u32};

/// Blends constant luminous additive `(ar, ag, ab, aa)` onto `bg` into `dst`.
#[inline]
pub fn blend_luminous_u8_span(
    dst: &mut [u32],
    bg: &[u32],
    ar: u32,
    ag: u32,
    ab: u32,
    aa: u32,
) {
    let n = dst.len().min(bg.len());
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: SSE2 is architecturally guaranteed on all x86_64 targets.
        unsafe {
            blend_luminous_sse2(&mut dst[..n], &bg[..n], ar, ag, ab, aa);
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        for i in 0..n {
            dst[i] = blend_luminous_u8(bg[i], ar, ag, ab, aa);
        }
    }
}

/// Blends constant premultiplied `(sr, sg, sb, sa)` over `bg` into `dst`.
#[inline]
pub fn blend_premul_u8_span(
    dst: &mut [u32],
    bg: &[u32],
    sr: u32,
    sg: u32,
    sb: u32,
    sa: u32,
) {
    let n = dst.len().min(bg.len());
    if sa == 0 {
        dst[..n].copy_from_slice(&bg[..n]);
        return;
    }
    if sa >= 255 {
        let px = (255 << 24) | (sr.min(255) << 16) | (sg.min(255) << 8) | sb.min(255);
        dst[..n].fill(px);
        return;
    }
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: SSE2 is architecturally guaranteed on all x86_64 targets.
        unsafe {
            blend_premul_sse2(&mut dst[..n], &bg[..n], sr, sg, sb, sa);
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        for i in 0..n {
            dst[i] = blend_premul_u8(bg[i], sr, sg, sb, sa);
        }
    }
}

/// Blends constant straight-alpha `(r, g, b, a)` over `bg` into `dst`.
#[inline]
pub fn blend_straight_u8_span(
    dst: &mut [u32],
    bg: &[u32],
    r: u32,
    g: u32,
    b: u32,
    a: u32,
) {
    let n = dst.len().min(bg.len());
    if a == 0 {
        dst[..n].copy_from_slice(&bg[..n]);
        return;
    }
    let sr = div255_u32(r * a);
    let sg = div255_u32(g * a);
    let sb = div255_u32(b * a);
    blend_premul_u8_span(&mut dst[..n], &bg[..n], sr, sg, sb, a);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn blend_luminous_sse2(
    dst: &mut [u32],
    bg: &[u32],
    ar: u32,
    ag: u32,
    ab: u32,
    aa: u32,
) {
    use std::arch::x86_64::*;
    let n = dst.len();
    let v_add = _mm_set1_epi32(
        (((ar.min(255)) << 16) | ((ag.min(255)) << 8) | ab.min(255)) as i32,
    );
    let v_255 = _mm_set1_epi32(255);
    let v_128 = _mm_set1_epi32(128);
    let v_aa = _mm_set1_epi32(aa.min(255) as i32);
    let v_rgb_mask = _mm_set1_epi32(0x00FF_FFFF_u32 as i32);
    let mut i = 0usize;
    let bp = bg.as_ptr();
    let dp = dst.as_mut_ptr();
    while i + 4 <= n {
        let v_bg = _mm_loadu_si128(bp.add(i) as *const __m128i);
        let v_sum = _mm_adds_epu8(v_bg, v_add);
        let v_da = _mm_srli_epi32(v_bg, 24);
        let v_oa = if aa == 0 {
            v_da
        } else {
            let v_inv = _mm_sub_epi32(v_255, v_da);
            let v_prod = _mm_mullo_epi16(v_inv, v_aa);
            let v_t = _mm_add_epi32(v_prod, v_128);
            let v_div = _mm_srli_epi32(_mm_add_epi32(v_t, _mm_srli_epi32(v_t, 8)), 8);
            _mm_min_epi16(_mm_add_epi32(v_da, v_div), v_255)
        };
        let v_oa16 = _mm_or_si128(v_oa, _mm_slli_epi32(v_oa, 8));
        let v_oa32 = _mm_or_si128(v_oa16, _mm_slli_epi32(v_oa16, 16));
        let v_rgb = _mm_and_si128(v_sum, v_rgb_mask);
        let v_with_oa = _mm_or_si128(v_rgb, _mm_slli_epi32(v_oa, 24));
        let v_out = _mm_min_epu8(v_with_oa, v_oa32);
        _mm_storeu_si128(dp.add(i) as *mut __m128i, v_out);
        i += 4;
    }
    while i < n {
        *dp.add(i) = blend_luminous_u8(*bp.add(i), ar, ag, ab, aa);
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn blend_premul_sse2(
    dst: &mut [u32],
    bg: &[u32],
    sr: u32,
    sg: u32,
    sb: u32,
    sa: u32,
) {
    use std::arch::x86_64::*;
    let n = dst.len();
    let inv = (255 - sa) as i16;
    let v_zero = _mm_setzero_si128();
    let v_inv = _mm_set1_epi16(inv);
    let v_128 = _mm_set1_epi16(128);
    let v_src16 = _mm_set_epi16(
        sa as i16, sr as i16, sg as i16, sb as i16,
        sa as i16, sr as i16, sg as i16, sb as i16,
    );
    let mut i = 0usize;
    let bp = bg.as_ptr();
    let dp = dst.as_mut_ptr();
    while i + 4 <= n {
        let v_bg = _mm_loadu_si128(bp.add(i) as *const __m128i);
        let lo = _mm_unpacklo_epi8(v_bg, v_zero);
        let hi = _mm_unpackhi_epi8(v_bg, v_zero);

        let lo_p = _mm_mullo_epi16(lo, v_inv);
        let lo_t = _mm_add_epi16(lo_p, v_128);
        let lo_d = _mm_srli_epi16(_mm_add_epi16(lo_t, _mm_srli_epi16(lo_t, 8)), 8);
        let lo_r = _mm_add_epi16(lo_d, v_src16);

        let hi_p = _mm_mullo_epi16(hi, v_inv);
        let hi_t = _mm_add_epi16(hi_p, v_128);
        let hi_d = _mm_srli_epi16(_mm_add_epi16(hi_t, _mm_srli_epi16(hi_t, 8)), 8);
        let hi_r = _mm_add_epi16(hi_d, v_src16);

        let packed = _mm_packus_epi16(lo_r, hi_r);
        let v_oa = _mm_srli_epi32(packed, 24);
        let v_oa16 = _mm_or_si128(v_oa, _mm_slli_epi32(v_oa, 8));
        let v_oa32 = _mm_or_si128(v_oa16, _mm_slli_epi32(v_oa16, 16));
        let v_out = _mm_min_epu8(packed, v_oa32);
        _mm_storeu_si128(dp.add(i) as *mut __m128i, v_out);
        i += 4;
    }
    while i < n {
        *dp.add(i) = blend_premul_u8(*bp.add(i), sr, sg, sb, sa);
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voice::fast_math::blend_straight_u8;

    #[test]
    fn simd_span_blenders_match_scalar_bit_for_bit() {
        let bg: Vec<u32> = (0..19u32)
            .map(|i| {
                let a = (i * 13 + 50).min(255);
                let r = (i * 19).min(a);
                let g = (i * 11 + 5).min(a);
                let b = (i * 7 + 17).min(a);
                (a << 24) | (r << 16) | (g << 8) | b
            })
            .collect();
        let mut dst = vec![0u32; bg.len()];
        for &(ar, ag, ab, aa) in &[(0, 0, 0, 0), (120, 80, 210, 0), (240, 200, 180, 95), (255, 255, 255, 255)] {
            blend_luminous_u8_span(&mut dst, &bg, ar, ag, ab, aa);
            for (i, &got) in dst.iter().enumerate() {
                assert_eq!(got, blend_luminous_u8(bg[i], ar, ag, ab, aa), "lum idx={i}");
            }
        }
        for &(r, g, b, a) in &[(0, 0, 0, 0), (200, 120, 40, 128), (255, 255, 255, 255), (10, 250, 90, 17)] {
            blend_straight_u8_span(&mut dst, &bg, r, g, b, a);
            for (i, &got) in dst.iter().enumerate() {
                assert_eq!(got, blend_straight_u8(bg[i], r, g, b, a), "str idx={i}");
            }
        }
    }
}
