//! Premultiplied `Argb8888` → `softbuffer` `0x00RRGGBB` software blitter.
//!
//! Composites translucent scene pixels cleanly over the active theme's solid
//! surface backing so platforms whose `softbuffer` surface uses opaque RGB
//! (`kCGImageAlphaNoneSkipFirst` on macOS / non-alpha X11 visuals) display
//! crisp rounded borders with zero black corner artifacts.

use xconsoler_cui::{Rect, Rgba};

#[inline(always)]
fn div255(v: u32) -> u32 {
    let t = v + 128;
    (t + (t >> 8)) >> 8
}

#[inline(always)]
fn blend_argb_pixel(px: [u8; 4], br: u32, bg_c: u32, bb: u32, bg_rgb: u32) -> u32 {
    let a = px[3];
    if a == 255 {
        return u32::from_le_bytes(px) & 0x00FF_FFFF;
    }
    if a == 0 {
        return bg_rgb;
    }
    let b = u32::from(px[0]);
    let g = u32::from(px[1]);
    let r = u32::from(px[2]);
    let inv = 255 - u32::from(a);
    let or = (r + div255(br * inv)).min(255);
    let og = (g + div255(bg_c * inv)).min(255);
    let ob = (b + div255(bb * inv)).min(255);
    (or << 16) | (og << 8) | ob
}

#[cfg(not(all(target_arch = "x86_64", target_endian = "little")))]
#[inline(always)]
fn blend_u32_pixel(px: u32, br: u32, bg_c: u32, bb: u32, bg_rgb: u32) -> u32 {
    let a = px >> 24;
    if a == 255 {
        return px & 0x00FF_FFFF;
    }
    if a == 0 {
        return bg_rgb;
    }
    let r = (px >> 16) & 0xFF;
    let g = (px >> 8) & 0xFF;
    let b = px & 0xFF;
    let inv = 255 - a;
    let or = (r + div255(br * inv)).min(255);
    let og = (g + div255(bg_c * inv)).min(255);
    let ob = (b + div255(bb * inv)).min(255);
    (or << 16) | (og << 8) | ob
}

#[cfg(any(test, not(all(target_arch = "x86_64", target_endian = "little"))))]
#[inline(always)]
fn blit_argb8888_to_rgb32_scalar(src: &[u8], dst: &mut [u32], bg: Rgba) {
    let br = u32::from(bg.r);
    let bg_c = u32::from(bg.g);
    let bb = u32::from(bg.b);
    let bg_rgb = (br << 16) | (bg_c << 8) | bb;

    let count = (src.len() / 4).min(dst.len());
    let src_px = &src.as_chunks::<4>().0[..count];
    let dst_px = &mut dst[..count];

    let (src_quads, src_rem) = src_px.as_chunks::<4>();
    let (dst_quads, dst_rem) = dst_px.as_chunks_mut::<4>();
    for (sq, dq) in src_quads.iter().zip(dst_quads.iter_mut()) {
        let a_all = sq[0][3] & sq[1][3] & sq[2][3] & sq[3][3];
        if a_all == 255 {
            dq[0] = u32::from_le_bytes(sq[0]) & 0x00FF_FFFF;
            dq[1] = u32::from_le_bytes(sq[1]) & 0x00FF_FFFF;
            dq[2] = u32::from_le_bytes(sq[2]) & 0x00FF_FFFF;
            dq[3] = u32::from_le_bytes(sq[3]) & 0x00FF_FFFF;
            continue;
        }
        let a_any = sq[0][3] | sq[1][3] | sq[2][3] | sq[3][3];
        if a_any == 0 {
            *dq = [bg_rgb; 4];
            continue;
        }
        dq[0] = blend_argb_pixel(sq[0], br, bg_c, bb, bg_rgb);
        dq[1] = blend_argb_pixel(sq[1], br, bg_c, bb, bg_rgb);
        dq[2] = blend_argb_pixel(sq[2], br, bg_c, bb, bg_rgb);
        dq[3] = blend_argb_pixel(sq[3], br, bg_c, bb, bg_rgb);
    }
    for (&px, out) in src_rem.iter().zip(dst_rem.iter_mut()) {
        *out = blend_argb_pixel(px, br, bg_c, bb, bg_rgb);
    }
}

#[cfg(all(target_arch = "x86_64", target_endian = "little"))]
#[target_feature(enable = "sse2")]
unsafe fn blit_premul_sse2(src_bytes: *const u8, dst: *mut u32, count: usize, bg: Rgba) {
    use core::arch::x86_64::*;

    let br = u32::from(bg.r);
    let bg_c = u32::from(bg.g);
    let bb = u32::from(bg.b);
    let bg_rgb = (br << 16) | (bg_c << 8) | bb;

    let zero = _mm_setzero_si128();
    let alpha_mask = _mm_set1_epi32(0xFF00_0000u32 as i32);
    let rgb_mask = _mm_set1_epi32(0x00FF_FFFFi32);
    let bg_vec = _mm_set1_epi32(bg_rgb as i32);
    let bg_u16 = _mm_set_epi16(
        0,
        bg.r as i16,
        bg.g as i16,
        bg.b as i16,
        0,
        bg.r as i16,
        bg.g as i16,
        bg.b as i16,
    );
    let v255 = _mm_set1_epi16(255);
    let v128 = _mm_set1_epi16(128);

    let mut i = 0usize;
    while i + 4 <= count {
        let v = _mm_loadu_si128(src_bytes.add(i * 4).cast::<__m128i>());
        let a_only = _mm_and_si128(v, alpha_mask);
        if _mm_movemask_epi8(_mm_cmpeq_epi32(a_only, alpha_mask)) == 0xFFFF {
            _mm_storeu_si128(dst.add(i).cast::<__m128i>(), _mm_and_si128(v, rgb_mask));
            i += 4;
            continue;
        }
        if _mm_movemask_epi8(_mm_cmpeq_epi32(a_only, zero)) == 0xFFFF {
            _mm_storeu_si128(dst.add(i).cast::<__m128i>(), bg_vec);
            i += 4;
            continue;
        }
        // Zero out RGB when alpha == 0 so non-premultiplied transparent pixels match scalar.
        let nz_mask = _mm_cmpgt_epi32(_mm_srli_epi32(v, 24), zero);
        let vm = _mm_and_si128(v, nz_mask);

        let lo = _mm_unpacklo_epi8(vm, zero);
        let hi = _mm_unpackhi_epi8(vm, zero);
        let a_lo = _mm_shufflehi_epi16::<0xFF>(_mm_shufflelo_epi16::<0xFF>(lo));
        let a_hi = _mm_shufflehi_epi16::<0xFF>(_mm_shufflelo_epi16::<0xFF>(hi));

        let inv_lo = _mm_sub_epi16(v255, a_lo);
        let inv_hi = _mm_sub_epi16(v255, a_hi);
        let t_lo = _mm_add_epi16(_mm_mullo_epi16(bg_u16, inv_lo), v128);
        let t_hi = _mm_add_epi16(_mm_mullo_epi16(bg_u16, inv_hi), v128);
        let b_lo = _mm_srli_epi16(_mm_add_epi16(t_lo, _mm_srli_epi16(t_lo, 8)), 8);
        let b_hi = _mm_srli_epi16(_mm_add_epi16(t_hi, _mm_srli_epi16(t_hi, 8)), 8);

        let sum_lo = _mm_adds_epu16(lo, b_lo);
        let sum_hi = _mm_adds_epu16(hi, b_hi);
        let packed = _mm_and_si128(_mm_packus_epi16(sum_lo, sum_hi), rgb_mask);
        _mm_storeu_si128(dst.add(i).cast::<__m128i>(), packed);
        i += 4;
    }
    while i < count {
        let p = core::ptr::read_unaligned(src_bytes.add(i * 4).cast::<[u8; 4]>());
        *dst.add(i) = blend_argb_pixel(p, br, bg_c, bb, bg_rgb);
        i += 1;
    }
}

#[cfg(all(target_arch = "x86_64", target_endian = "little"))]
#[target_feature(enable = "avx2")]
unsafe fn blit_premul_avx2(src_bytes: *const u8, dst: *mut u32, count: usize, bg: Rgba) {
    use core::arch::x86_64::*;

    let br = u32::from(bg.r);
    let bg_c = u32::from(bg.g);
    let bb = u32::from(bg.b);
    let bg_rgb = (br << 16) | (bg_c << 8) | bb;

    let zero = _mm256_setzero_si256();
    let alpha_mask = _mm256_set1_epi32(0xFF00_0000u32 as i32);
    let rgb_mask = _mm256_set1_epi32(0x00FF_FFFFi32);
    let bg_vec = _mm256_set1_epi32(bg_rgb as i32);
    let bg_u16_128 = _mm_set_epi16(
        0,
        bg.r as i16,
        bg.g as i16,
        bg.b as i16,
        0,
        bg.r as i16,
        bg.g as i16,
        bg.b as i16,
    );
    let bg_u16 = _mm256_broadcastsi128_si256(bg_u16_128);
    let v255 = _mm256_set1_epi16(255);
    let v128 = _mm256_set1_epi16(128);

    let mut i = 0usize;
    while i + 8 <= count {
        let v = _mm256_loadu_si256(src_bytes.add(i * 4).cast::<__m256i>());
        let a_only = _mm256_and_si256(v, alpha_mask);
        if _mm256_movemask_epi8(_mm256_cmpeq_epi32(a_only, alpha_mask)) == -1 {
            _mm256_storeu_si256(dst.add(i).cast::<__m256i>(), _mm256_and_si256(v, rgb_mask));
            i += 8;
            continue;
        }
        if _mm256_movemask_epi8(_mm256_cmpeq_epi32(a_only, zero)) == -1 {
            _mm256_storeu_si256(dst.add(i).cast::<__m256i>(), bg_vec);
            i += 8;
            continue;
        }
        let nz_mask = _mm256_cmpgt_epi32(_mm256_srli_epi32(v, 24), zero);
        let vm = _mm256_and_si256(v, nz_mask);

        let lo = _mm256_unpacklo_epi8(vm, zero);
        let hi = _mm256_unpackhi_epi8(vm, zero);
        let a_lo = _mm256_shufflehi_epi16::<0xFF>(_mm256_shufflelo_epi16::<0xFF>(lo));
        let a_hi = _mm256_shufflehi_epi16::<0xFF>(_mm256_shufflelo_epi16::<0xFF>(hi));

        let inv_lo = _mm256_sub_epi16(v255, a_lo);
        let inv_hi = _mm256_sub_epi16(v255, a_hi);
        let t_lo = _mm256_add_epi16(_mm256_mullo_epi16(bg_u16, inv_lo), v128);
        let t_hi = _mm256_add_epi16(_mm256_mullo_epi16(bg_u16, inv_hi), v128);
        let b_lo = _mm256_srli_epi16(_mm256_add_epi16(t_lo, _mm256_srli_epi16(t_lo, 8)), 8);
        let b_hi = _mm256_srli_epi16(_mm256_add_epi16(t_hi, _mm256_srli_epi16(t_hi, 8)), 8);

        let sum_lo = _mm256_adds_epu16(lo, b_lo);
        let sum_hi = _mm256_adds_epu16(hi, b_hi);
        let packed = _mm256_and_si256(_mm256_packus_epi16(sum_lo, sum_hi), rgb_mask);
        _mm256_storeu_si256(dst.add(i).cast::<__m256i>(), packed);
        i += 8;
    }
    if i < count {
        blit_premul_sse2(src_bytes.add(i * 4), dst.add(i), count - i, bg);
    }
}

/// Convert a premultiplied `Argb8888` byte buffer (`[b, g, r, a]` per pixel)
/// into `softbuffer`'s `0x00RRGGBB` `u32` slice, alpha-compositing over `bg`
/// using AVX2/SSE2 SIMD (with 4-pixel scalar fallback) and exact `div255` math.
pub fn blit_argb8888_to_rgb32(src: &[u8], dst: &mut [u32], bg: Rgba) {
    let count = (src.len() / 4).min(dst.len());
    if count == 0 {
        return;
    }
    #[cfg(all(target_arch = "x86_64", target_endian = "little"))]
    {
        if count >= 8 && std::is_x86_feature_detected!("avx2") {
            // SAFETY: `count * 4 <= src.len()` and `count <= dst.len()`; AVX2 detected.
            unsafe { blit_premul_avx2(src.as_ptr(), dst.as_mut_ptr(), count, bg) };
            return;
        }
        // SAFETY: `count * 4 <= src.len()` and `count <= dst.len()`; SSE2 is x86_64 baseline.
        unsafe { blit_premul_sse2(src.as_ptr(), dst.as_mut_ptr(), count, bg) };
    }
    #[cfg(not(all(target_arch = "x86_64", target_endian = "little")))]
    blit_argb8888_to_rgb32_scalar(src, dst, bg);
}

/// Zero-copy premultiplied `0xAARRGGBB` `u32` → `softbuffer` `0x00RRGGBB` blitter
/// with AVX2/SSE2 SIMD fast paths and 4-pixel unrolled scalar fallback.
pub fn blit_u32_to_rgb32(src: &[u32], dst: &mut [u32], bg: Rgba) {
    let count = src.len().min(dst.len());
    if count == 0 {
        return;
    }
    #[cfg(all(target_arch = "x86_64", target_endian = "little"))]
    {
        if count >= 8 && std::is_x86_feature_detected!("avx2") {
            // SAFETY: little-endian `u32` `0xAARRGGBB` has byte layout `[b, g, r, a]`;
            // `count <= src.len()` and `count <= dst.len()`; AVX2 detected.
            unsafe { blit_premul_avx2(src.as_ptr().cast::<u8>(), dst.as_mut_ptr(), count, bg) };
            return;
        }
        // SAFETY: SSE2 is x86_64 baseline; bounds verified by `count`.
        unsafe { blit_premul_sse2(src.as_ptr().cast::<u8>(), dst.as_mut_ptr(), count, bg) };
    }
    #[cfg(not(all(target_arch = "x86_64", target_endian = "little")))]
    {
        let br = u32::from(bg.r);
        let bg_c = u32::from(bg.g);
        let bb = u32::from(bg.b);
        let bg_rgb = (br << 16) | (bg_c << 8) | bb;

        let (src_quads, src_rem) = src[..count].as_chunks::<4>();
        let (dst_quads, dst_rem) = dst[..count].as_chunks_mut::<4>();
        const ALPHA_MASK: u32 = 0xFF00_0000;
        for (sq, dq) in src_quads.iter().zip(dst_quads.iter_mut()) {
            let a_all = sq[0] & sq[1] & sq[2] & sq[3] & ALPHA_MASK;
            if a_all == ALPHA_MASK {
                dq[0] = sq[0] & 0x00FF_FFFF;
                dq[1] = sq[1] & 0x00FF_FFFF;
                dq[2] = sq[2] & 0x00FF_FFFF;
                dq[3] = sq[3] & 0x00FF_FFFF;
                continue;
            }
            let a_any = (sq[0] | sq[1] | sq[2] | sq[3]) & ALPHA_MASK;
            if a_any == 0 {
                *dq = [bg_rgb; 4];
                continue;
            }
            dq[0] = blend_u32_pixel(sq[0], br, bg_c, bb, bg_rgb);
            dq[1] = blend_u32_pixel(sq[1], br, bg_c, bb, bg_rgb);
            dq[2] = blend_u32_pixel(sq[2], br, bg_c, bb, bg_rgb);
            dq[3] = blend_u32_pixel(sq[3], br, bg_c, bb, bg_rgb);
        }
        for (&px, out) in src_rem.iter().zip(dst_rem.iter_mut()) {
            *out = blend_u32_pixel(px, br, bg_c, bb, bg_rgb);
        }
    }
}

/// Blit a 2D premultiplied `Argb8888` byte buffer (`src_w x src_h`) into a
/// possibly larger/smaller physical `softbuffer` (`dst_w x dst_h`) safely,
/// filling any fractional-DPI padding border with `bg`.
#[allow(clippy::too_many_arguments)]
pub fn blit_argb8888_2d_to_rgb32(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst: &mut [u32],
    dst_w: u32,
    dst_h: u32,
    bg: Rgba,
) {
    let expected_src = (src_w as usize).saturating_mul(src_h as usize).saturating_mul(4);
    let expected_dst = (dst_w as usize).saturating_mul(dst_h as usize);
    if src_w == dst_w && src_h == dst_h && src.len() >= expected_src && dst.len() >= expected_dst {
        blit_argb8888_to_rgb32(&src[..expected_src], &mut dst[..expected_dst], bg);
        return;
    }
    let bg_rgb = (u32::from(bg.r) << 16) | (u32::from(bg.g) << 8) | u32::from(bg.b);
    dst.fill(bg_rgb);
    let copy_w = src_w.min(dst_w) as usize;
    let copy_h = src_h.min(dst_h) as usize;
    if copy_w == 0 || copy_h == 0 {
        return;
    }
    let src_stride = (src_w as usize).saturating_mul(4);
    let dst_stride = dst_w as usize;
    for y in 0..copy_h {
        let s_off = y.saturating_mul(src_stride);
        let d_off = y.saturating_mul(dst_stride);
        let avail_src = src.len().saturating_sub(s_off) / 4;
        let avail_dst = dst.len().saturating_sub(d_off);
        let row_w = copy_w.min(avail_src).min(avail_dst);
        if row_w == 0 {
            break;
        }
        blit_argb8888_to_rgb32(
            &src[s_off..s_off + row_w * 4],
            &mut dst[d_off..d_off + row_w],
            bg,
        );
    }
}

/// Blit only physical sub-rectangle `rect` from a 2D premultiplied `Argb8888`
/// buffer into a 2D `0x00RRGGBB` buffer, safely clamped to both dimensions.
#[allow(clippy::too_many_arguments)]
pub fn blit_argb8888_rect_to_rgb32(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst: &mut [u32],
    dst_w: u32,
    dst_h: u32,
    rect: Rect,
    bg: Rgba,
) {
    let max_w = src_w.min(dst_w) as i32;
    let max_h = src_h.min(dst_h) as i32;
    let x0 = rect.x.clamp(0, max_w) as usize;
    let y0 = rect.y.clamp(0, max_h) as usize;
    let x1 = rect.x.saturating_add(rect.w as i32).clamp(0, max_w) as usize;
    let y1 = rect.y.saturating_add(rect.h as i32).clamp(0, max_h) as usize;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let cols = x1 - x0;
    let src_stride = src_w as usize;
    let dst_stride = dst_w as usize;
    for y in y0..y1 {
        let s_off = (y * src_stride + x0) * 4;
        let d_off = y * dst_stride + x0;
        let avail_src = src.len().saturating_sub(s_off) / 4;
        let avail_dst = dst.len().saturating_sub(d_off);
        let row_w = cols.min(avail_src).min(avail_dst);
        if row_w == 0 {
            continue;
        }
        blit_argb8888_to_rgb32(
            &src[s_off..s_off + row_w * 4],
            &mut dst[d_off..d_off + row_w],
            bg,
        );
    }
}

/// Blit only physical sub-rectangle `rect` from a 2D premultiplied `0xAARRGGBB`
/// `u32` buffer into a 2D `0x00RRGGBB` `softbuffer` slice.
#[allow(clippy::too_many_arguments)]
pub fn blit_u32_rect_to_rgb32(
    src: &[u32],
    src_w: u32,
    src_h: u32,
    dst: &mut [u32],
    dst_w: u32,
    dst_h: u32,
    rect: Rect,
    bg: Rgba,
) {
    let max_w = src_w.min(dst_w) as i32;
    let max_h = src_h.min(dst_h) as i32;
    let x0 = rect.x.clamp(0, max_w) as usize;
    let y0 = rect.y.clamp(0, max_h) as usize;
    let x1 = rect.x.saturating_add(rect.w as i32).clamp(0, max_w) as usize;
    let y1 = rect.y.saturating_add(rect.h as i32).clamp(0, max_h) as usize;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let cols = x1 - x0;
    let src_stride = src_w as usize;
    let dst_stride = dst_w as usize;
    for y in y0..y1 {
        let s_off = y * src_stride + x0;
        let d_off = y * dst_stride + x0;
        let avail_src = src.len().saturating_sub(s_off);
        let avail_dst = dst.len().saturating_sub(d_off);
        let row_w = cols.min(avail_src).min(avail_dst);
        if row_w == 0 {
            continue;
        }
        blit_u32_to_rgb32(&src[s_off..s_off + row_w], &mut dst[d_off..d_off + row_w], bg);
    }
}

/// Copy a physical sub-rectangle between two `0x00RRGGBB` `u32` framebuffers.
pub fn copy_rgb32_rect(
    src: &[u32],
    src_w: u32,
    src_h: u32,
    dst: &mut [u32],
    dst_w: u32,
    dst_h: u32,
    rect: Rect,
) {
    let max_w = src_w.min(dst_w) as i32;
    let max_h = src_h.min(dst_h) as i32;
    let x0 = rect.x.clamp(0, max_w) as usize;
    let y0 = rect.y.clamp(0, max_h) as usize;
    let x1 = rect.x.saturating_add(rect.w as i32).clamp(0, max_w) as usize;
    let y1 = rect.y.saturating_add(rect.h as i32).clamp(0, max_h) as usize;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let cols = x1 - x0;
    let src_stride = src_w as usize;
    let dst_stride = dst_w as usize;
    for y in y0..y1 {
        let s_off = y * src_stride + x0;
        let d_off = y * dst_stride + x0;
        let avail_src = src.len().saturating_sub(s_off);
        let avail_dst = dst.len().saturating_sub(d_off);
        let row_w = cols.min(avail_src).min(avail_dst);
        if row_w == 0 {
            continue;
        }
        dst[d_off..d_off + row_w].copy_from_slice(&src[s_off..s_off + row_w]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blitter_handles_opaque_transparent_and_semi_transparent_pixels() {
        let bg = Rgba {
            r: 24,
            g: 28,
            b: 38,
            a: 255,
        };
        let src = [
            0, 0, 255, 255, // opaque red
            0, 0, 0, 0, // transparent -> bg
            128, 128, 128, 128, // ~50% white
            10, 20, 30, 255, // opaque (30,20,10)
            1, 2, 3, 255, // 4-pixel all-opaque quad start
            4, 5, 6, 255,
            7, 8, 9, 255,
            10, 11, 12, 255,
            0, 0, 0, 0, // 4-pixel all-transparent quad start
            0, 0, 0, 0,
            0, 0, 0, 0,
            0, 0, 0, 0,
            255, 0, 0, 255, // tail pixel
        ];
        let mut dst = [0u32; 13];
        blit_argb8888_to_rgb32(&src, &mut dst, bg);
        let bg_rgb = (24 << 16) | (28 << 8) | 38;
        assert_eq!(dst[0], 0x00FF_0000);
        assert_eq!(dst[1], bg_rgb);
        let r2 = (dst[2] >> 16) & 0xff;
        assert!(r2 > 130 && r2 < 150, "expected blended red ~140, got {r2}");
        assert_eq!(dst[3], (30 << 16) | (20 << 8) | 10);
        assert_eq!(dst[4], (3 << 16) | (2 << 8) | 1);
        assert_eq!(dst[7], (12 << 16) | (11 << 8) | 10);
        assert_eq!(&dst[8..12], &[bg_rgb; 4]);
        assert_eq!(dst[12], 0x0000_00FF);

        let src_u32: Vec<u32> = src
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| {
                (u32::from(p[3]) << 24)
                    | (u32::from(p[2]) << 16)
                    | (u32::from(p[1]) << 8)
                    | u32::from(p[0])
            })
            .collect();
        let mut dst_u32 = [0u32; 13];
        blit_u32_to_rgb32(&src_u32, &mut dst_u32, bg);
        assert_eq!(dst_u32, dst);

        // Undersized src/dst must never panic on fractional DPI resize transitions.
        let mut tiny_dst = [0u32; 2];
        blit_argb8888_2d_to_rgb32(&src, 10, 10, &mut tiny_dst, 10, 10, bg);
        assert_eq!(tiny_dst[0], 0x00FF_0000);
    }

    #[test]
    fn subrect_blitters_match_full_frame_inside_rect_and_preserve_outside() {
        let bg = Rgba {
            r: 12,
            g: 16,
            b: 24,
            a: 255,
        };
        let (w, h) = (8u32, 6u32);
        let mut src_bytes = vec![0u8; (w * h * 4) as usize];
        let mut src_u32 = vec![0u32; (w * h) as usize];
        for i in 0..(w * h) as usize {
            let a = match i % 3 {
                0 => 255u8,
                1 => 0u8,
                _ => 128u8,
            };
            let r = ((i * 17) & 0x7F) as u8;
            let g = ((i * 29) & 0x7F) as u8;
            let b = ((i * 43) & 0x7F) as u8;
            src_bytes[i * 4..i * 4 + 4].copy_from_slice(&[b, g, r, a]);
            src_u32[i] =
                (u32::from(a) << 24) | (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
        }
        let mut full = vec![0u32; (w * h) as usize];
        blit_argb8888_to_rgb32(&src_bytes, &mut full, bg);

        let rect = Rect {
            x: 2,
            y: 1,
            w: 5,
            h: 3,
        };
        let sentinel = 0x00AA_BBCCu32;
        let mut sub_argb = vec![sentinel; (w * h) as usize];
        let mut sub_u32 = vec![sentinel; (w * h) as usize];
        let mut sub_copy = vec![sentinel; (w * h) as usize];
        blit_argb8888_rect_to_rgb32(&src_bytes, w, h, &mut sub_argb, w, h, rect, bg);
        blit_u32_rect_to_rgb32(&src_u32, w, h, &mut sub_u32, w, h, rect, bg);
        copy_rgb32_rect(&full, w, h, &mut sub_copy, w, h, rect);

        assert_eq!(sub_argb, sub_u32);
        assert_eq!(sub_argb, sub_copy);
        for y in 0..h as usize {
            for x in 0..w as usize {
                let idx = y * w as usize + x;
                let inside = (2..7).contains(&x) && (1..4).contains(&y);
                if inside {
                    assert_eq!(sub_argb[idx], full[idx]);
                } else {
                    assert_eq!(sub_argb[idx], sentinel);
                }
            }
        }
    }

    #[test]
    fn simd_blitter_is_bit_exact_with_scalar_for_all_alphas_and_tails() {
        let bg = Rgba {
            r: 31,
            g: 47,
            b: 79,
            a: 255,
        };
        // Cover all 256 alpha values, saturating sums, malformed a=0 non-zero RGB,
        // all-opaque/all-transparent 8-pixel spans, and every tail length 0..17.
        let mut src = Vec::with_capacity(300 * 4);
        for a in 0u16..=255 {
            let b = ((a * 37 + 11) & 0xFF) as u8;
            let g = ((a * 73 + 29) & 0xFF) as u8;
            let r = ((a * 113 + 53) & 0xFF) as u8;
            src.extend_from_slice(&[b, g, r, a as u8]);
        }
        // 8 all-opaque pixels, 8 all-transparent pixels, 8 mixed with a=0 dirty RGB
        for _ in 0..8 {
            src.extend_from_slice(&[12, 34, 56, 255]);
        }
        for _ in 0..8 {
            src.extend_from_slice(&[0, 0, 0, 0]);
        }
        for k in 0..8u8 {
            src.extend_from_slice(&[200, 150, 100, if k % 2 == 0 { 0 } else { 250 }]);
        }
        let src_u32: Vec<u32> = src
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| u32::from_le_bytes(*p))
            .collect();

        for n in (0..=17).chain([63, 64, 65, src_u32.len()]) {
            let mut expected = vec![0u32; n];
            let mut got_bytes = vec![0u32; n];
            let mut got_u32 = vec![0u32; n];
            blit_argb8888_to_rgb32_scalar(&src[..n * 4], &mut expected, bg);
            blit_argb8888_to_rgb32(&src[..n * 4], &mut got_bytes, bg);
            blit_u32_to_rgb32(&src_u32[..n], &mut got_u32, bg);
            assert_eq!(got_bytes, expected, "argb8888 SIMD mismatch at len={n}");
            assert_eq!(got_u32, expected, "u32 SIMD mismatch at len={n}");
        }
    }
}
