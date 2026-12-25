//! Single-entry AVX2+FMA DSP kernels for [`super::aec_dsp`] (zero external deps).
//!
//! Covers entire 20 ms frames inside one `#[target_feature(enable = "avx2,fma")]`
//! entry per stage to eliminate per-block `vzeroupper` transitions, stack spills,
//! and redundant buffer zero-initialization:
//! - `predict_nlms_avx2`: 32-output register-blocked 48-tap FIR + residual + sum_sq
//! - `adapt_block_nlms_avx2`: AVX2 8-wide FIR + 6×YMM 48-tap NLMS weight update
//! - `decode_norm_samples_avx2`: 16× `i16` → `f32` + energy without zero-init
//! - `encode_norm_samples_avx2`: 16× `f32` → `i16` into uninitialized `Vec<u8>`

#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

use super::aec_dsp::FILTER_TAPS;

const NLMS_MU: f32 = 0.72;
const NLMS_EPS: f32 = 1e-4;
const NLMS_BLOCK: usize = 8;

#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn hsum256_ps(v: __m256) -> f32 {
    let hi = _mm256_extractf128_ps::<1>(v);
    let lo = _mm256_castps256_ps128(v);
    let s = _mm_add_ps(lo, hi);
    let shuf = _mm_movehdup_ps(s);
    let sums = _mm_add_ps(s, shuf);
    let shuf2 = _mm_movehl_ps(shuf, sums);
    _mm_cvtss_f32(_mm_add_ss(sums, shuf2))
}

/// Single-entry 32-output register-blocked 48-tap FIR prediction + residual +
/// energy accumulation across an entire frame (`ref_base.len() >= mic.len() + 47`).
///
/// # Safety
/// Caller must verify AVX2+FMA CPU support and ensure `out_ptr` has capacity `>= mic.len()`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
pub(super) unsafe fn predict_nlms_avx2(
    weights: &[f32; FILTER_TAPS],
    mic: &[f32],
    ref_base: &[f32],
    out_ptr: *mut f32,
) -> f32 {
    let n = mic.len();
    debug_assert!(ref_base.len() >= n + FILTER_TAPS - 1);
    let mp = mic.as_ptr();
    let rp_root = ref_base.as_ptr();
    let mut sq0 = _mm256_setzero_ps();
    let mut sq1 = _mm256_setzero_ps();
    let mut i = 0usize;

    while i + 32 <= n {
        let (mut ya0, mut yb0) = (_mm256_setzero_ps(), _mm256_setzero_ps());
        let (mut ya1, mut yb1) = (_mm256_setzero_ps(), _mm256_setzero_ps());
        let (mut ya2, mut yb2) = (_mm256_setzero_ps(), _mm256_setzero_ps());
        let (mut ya3, mut yb3) = (_mm256_setzero_ps(), _mm256_setzero_ps());
        let mut rp = rp_root.add(i);
        for &[w0, w1] in weights.as_chunks::<2>().0 {
            let vw0 = _mm256_set1_ps(w0);
            let vw1 = _mm256_set1_ps(w1);
            ya0 = _mm256_fmadd_ps(vw0, _mm256_loadu_ps(rp), ya0);
            yb0 = _mm256_fmadd_ps(vw1, _mm256_loadu_ps(rp.add(1)), yb0);
            ya1 = _mm256_fmadd_ps(vw0, _mm256_loadu_ps(rp.add(8)), ya1);
            yb1 = _mm256_fmadd_ps(vw1, _mm256_loadu_ps(rp.add(9)), yb1);
            ya2 = _mm256_fmadd_ps(vw0, _mm256_loadu_ps(rp.add(16)), ya2);
            yb2 = _mm256_fmadd_ps(vw1, _mm256_loadu_ps(rp.add(17)), yb2);
            ya3 = _mm256_fmadd_ps(vw0, _mm256_loadu_ps(rp.add(24)), ya3);
            yb3 = _mm256_fmadd_ps(vw1, _mm256_loadu_ps(rp.add(25)), yb3);
            rp = rp.add(2);
        }
        let e0 = _mm256_sub_ps(_mm256_loadu_ps(mp.add(i)), _mm256_add_ps(ya0, yb0));
        let e1 = _mm256_sub_ps(_mm256_loadu_ps(mp.add(i + 8)), _mm256_add_ps(ya1, yb1));
        let e2 = _mm256_sub_ps(_mm256_loadu_ps(mp.add(i + 16)), _mm256_add_ps(ya2, yb2));
        let e3 = _mm256_sub_ps(_mm256_loadu_ps(mp.add(i + 24)), _mm256_add_ps(ya3, yb3));
        _mm256_storeu_ps(out_ptr.add(i), e0);
        _mm256_storeu_ps(out_ptr.add(i + 8), e1);
        _mm256_storeu_ps(out_ptr.add(i + 16), e2);
        _mm256_storeu_ps(out_ptr.add(i + 24), e3);
        sq0 = _mm256_fmadd_ps(e0, e0, sq0);
        sq1 = _mm256_fmadd_ps(e1, e1, sq1);
        sq0 = _mm256_fmadd_ps(e2, e2, sq0);
        sq1 = _mm256_fmadd_ps(e3, e3, sq1);
        i += 32;
    }

    while i + 8 <= n {
        let (mut ya0, mut yb0) = (_mm256_setzero_ps(), _mm256_setzero_ps());
        let mut rp = rp_root.add(i);
        for &[w0, w1] in weights.as_chunks::<2>().0 {
            ya0 = _mm256_fmadd_ps(_mm256_set1_ps(w0), _mm256_loadu_ps(rp), ya0);
            yb0 = _mm256_fmadd_ps(_mm256_set1_ps(w1), _mm256_loadu_ps(rp.add(1)), yb0);
            rp = rp.add(2);
        }
        let e0 = _mm256_sub_ps(_mm256_loadu_ps(mp.add(i)), _mm256_add_ps(ya0, yb0));
        _mm256_storeu_ps(out_ptr.add(i), e0);
        sq0 = _mm256_fmadd_ps(e0, e0, sq0);
        i += 8;
    }

    let mut sum_sq = hsum256_ps(_mm256_add_ps(sq0, sq1));
    while i < n {
        let mut acc = 0.0f32;
        for (k, &wk) in weights.iter().enumerate() {
            acc += wk * *rp_root.add(i + k);
        }
        let e = *mp.add(i) - acc;
        *out_ptr.add(i) = e;
        sum_sq += e * e;
        i += 1;
    }
    sum_sq
}

/// Single-entry AVX2+FMA Block-8 NLMS adaptation across an entire frame:
/// 8-wide AVX2 FIR + `f64` sliding norm + 6×YMM 48-tap weight update & clamp.
///
/// # Safety
/// Caller must verify AVX2+FMA CPU support and ensure `out_ptr` has capacity `>= mic.len()`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
pub(super) unsafe fn adapt_block_nlms_avx2(
    weights: &mut [f32; FILTER_TAPS],
    mic: &[f32],
    ref_base: &[f32],
    out_ptr: *mut f32,
) -> f32 {
    let n = mic.len();
    debug_assert!(ref_base.len() >= n + FILTER_TAPS - 1);
    let rp_root = ref_base.as_ptr();
    let wp = weights.as_mut_ptr();
    let vmin = _mm256_set1_ps(-2.5);
    let vmax = _mm256_set1_ps(2.5);

    let mut sliding_norm = 0.0f64;
    for &xi in &ref_base[..FILTER_TAPS] {
        let xd = f64::from(xi);
        sliding_norm += xd * xd;
    }

    let mut sum_sq = 0.0f32;
    let mut i = 0usize;
    while i < n {
        let blk = (n - i).min(NLMS_BLOCK);
        let mut preds = [0.0f32; NLMS_BLOCK];
        let mut steps = [0.0f32; NLMS_BLOCK];
        if blk == NLMS_BLOCK {
            let (mut ya, mut yb) = (_mm256_setzero_ps(), _mm256_setzero_ps());
            let mut rp = rp_root.add(i);
            for &[w0, w1] in weights.as_chunks::<2>().0 {
                ya = _mm256_fmadd_ps(_mm256_set1_ps(w0), _mm256_loadu_ps(rp), ya);
                yb = _mm256_fmadd_ps(_mm256_set1_ps(w1), _mm256_loadu_ps(rp.add(1)), yb);
                rp = rp.add(2);
            }
            _mm256_storeu_ps(preds.as_mut_ptr(), _mm256_add_ps(ya, yb));
        } else {
            for (b, pred) in preds.iter_mut().enumerate().take(blk) {
                let mut acc = 0.0f32;
                for (k, &wk) in weights.iter().enumerate() {
                    acc += wk * *rp_root.add(i + b + k);
                }
                *pred = acc;
            }
        }

        let inv_blk_mu = NLMS_MU / blk as f32;
        for b in 0..blk {
            let idx = i + b;
            if idx > 0 {
                let old = f64::from(*rp_root.add(idx - 1));
                let new_x = f64::from(*rp_root.add(idx + FILTER_TAPS - 1));
                sliding_norm = (sliding_norm + new_x * new_x - old * old).max(0.0);
            }
            let e_prior = *mic.get_unchecked(idx) - preds[b];
            let denom = NLMS_EPS + sliding_norm as f32;
            steps[b] = inv_blk_mu * e_prior / denom;
            sum_sq += e_prior * e_prior;
            *out_ptr.add(idx) = e_prior;
        }

        // Update all 48 weights in 6 YMM registers and clamp to [-2.5, 2.5].
        let mut w0 = _mm256_loadu_ps(wp);
        let mut w1 = _mm256_loadu_ps(wp.add(8));
        let mut w2 = _mm256_loadu_ps(wp.add(16));
        let mut w3 = _mm256_loadu_ps(wp.add(24));
        let mut w4 = _mm256_loadu_ps(wp.add(32));
        let mut w5 = _mm256_loadu_ps(wp.add(40));
        for &sb_scalar in steps.iter().take(blk) {
            let sb = _mm256_set1_ps(sb_scalar);
            let xp = rp_root.add(i);
            w0 = _mm256_fmadd_ps(sb, _mm256_loadu_ps(xp), w0);
            w1 = _mm256_fmadd_ps(sb, _mm256_loadu_ps(xp.add(8)), w1);
            w2 = _mm256_fmadd_ps(sb, _mm256_loadu_ps(xp.add(16)), w2);
            w3 = _mm256_fmadd_ps(sb, _mm256_loadu_ps(xp.add(24)), w3);
            w4 = _mm256_fmadd_ps(sb, _mm256_loadu_ps(xp.add(32)), w4);
            w5 = _mm256_fmadd_ps(sb, _mm256_loadu_ps(xp.add(40)), w5);
            i += 1;
        }
        _mm256_storeu_ps(wp, _mm256_max_ps(vmin, _mm256_min_ps(vmax, w0)));
        _mm256_storeu_ps(wp.add(8), _mm256_max_ps(vmin, _mm256_min_ps(vmax, w1)));
        _mm256_storeu_ps(wp.add(16), _mm256_max_ps(vmin, _mm256_min_ps(vmax, w2)));
        _mm256_storeu_ps(wp.add(24), _mm256_max_ps(vmin, _mm256_min_ps(vmax, w3)));
        _mm256_storeu_ps(wp.add(32), _mm256_max_ps(vmin, _mm256_min_ps(vmax, w4)));
        _mm256_storeu_ps(wp.add(40), _mm256_max_ps(vmin, _mm256_min_ps(vmax, w5)));
    }
    sum_sq
}

/// Decodes `n` s16le samples directly into uninitialized `out_ptr` (`f32`) and
/// returns `sum(s*s)` using AVX2+FMA (16 samples/iteration).
///
/// # Safety
/// Caller must verify AVX2+FMA CPU support, `pcm.len() >= n * 2`, and `out_ptr` capacity `>= n`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
pub(super) unsafe fn decode_norm_samples_avx2(
    pcm: &[u8],
    out_ptr: *mut f32,
    n: usize,
) -> f32 {
    const INV_I16: f32 = 1.0 / 32768.0;
    let inv = _mm256_set1_ps(INV_I16);
    let mut e0 = _mm256_setzero_ps();
    let mut e1 = _mm256_setzero_ps();
    let sp = pcm.as_ptr();
    let mut i = 0usize;

    while i + 16 <= n {
        let v0 = _mm_loadu_si128(sp.add(i * 2).cast::<__m128i>());
        let v1 = _mm_loadu_si128(sp.add((i + 8) * 2).cast::<__m128i>());
        let f0 = _mm256_mul_ps(_mm256_cvtepi32_ps(_mm256_cvtepi16_epi32(v0)), inv);
        let f1 = _mm256_mul_ps(_mm256_cvtepi32_ps(_mm256_cvtepi16_epi32(v1)), inv);
        _mm256_storeu_ps(out_ptr.add(i), f0);
        _mm256_storeu_ps(out_ptr.add(i + 8), f1);
        e0 = _mm256_fmadd_ps(f0, f0, e0);
        e1 = _mm256_fmadd_ps(f1, f1, e1);
        i += 16;
    }

    let mut energy = hsum256_ps(_mm256_add_ps(e0, e1));
    while i < n {
        let bytes = core::ptr::read_unaligned(sp.add(i * 2).cast::<[u8; 2]>());
        let s = f32::from(i16::from_le_bytes(bytes)) * INV_I16;
        *out_ptr.add(i) = s;
        energy += s * s;
        i += 1;
    }
    energy
}

/// Encodes normalized `f32` samples with `gain` into an uninitialized `Vec<u8>`
/// (s16le) at 16 samples/iteration using AVX2 saturating pack + permute.
///
/// # Safety
/// Caller must verify AVX2 CPU support.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
pub(super) unsafe fn encode_norm_samples_avx2(samples: &[f32], gain: f32) -> Vec<u8> {
    let n = samples.len();
    let mut out = Vec::<u8>::with_capacity(n * 2);
    let sp = samples.as_ptr();
    let dp = out.as_mut_ptr();
    let vscale = _mm256_set1_ps(32768.0 * gain);
    let vmin = _mm256_set1_ps(-32768.0);
    let vmax = _mm256_set1_ps(32767.0);
    let mut i = 0usize;

    while i + 16 <= n {
        let f0 = _mm256_min_ps(
            vmax,
            _mm256_max_ps(vmin, _mm256_mul_ps(_mm256_loadu_ps(sp.add(i)), vscale)),
        );
        let f1 = _mm256_min_ps(
            vmax,
            _mm256_max_ps(vmin, _mm256_mul_ps(_mm256_loadu_ps(sp.add(i + 8)), vscale)),
        );
        let i0 = _mm256_cvtps_epi32(f0);
        let i1 = _mm256_cvtps_epi32(f1);
        let packed = _mm256_permute4x64_epi64::<0xD8>(_mm256_packs_epi32(i0, i1));
        _mm256_storeu_si256(dp.add(i * 2).cast::<__m256i>(), packed);
        i += 16;
    }

    let scale = 32768.0 * gain;
    while i < n {
        let v = (*sp.add(i) * scale).clamp(-32768.0, 32767.0);
        let le = ((v + 0.5f32.copysign(v)) as i16).to_le_bytes();
        *dp.add(i * 2) = le[0];
        *dp.add(i * 2 + 1) = le[1];
        i += 1;
    }
    out.set_len(n * 2);
    out
}
