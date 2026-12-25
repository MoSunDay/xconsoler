//! Register-blocked SIMD-friendly DSP kernels for [`super::aec`]:
//! - Compile-time-bounded 8-wide × 2-tap FIR prediction (`predict_nlms_into`)
//! - Block-8 NLMS weight adaptation with `f64` sliding norm and true a-priori
//!   prediction error (`adapt_block_nlms_into`)
//! - 4-way unrolled cross-correlations and vectorizable s16le encode/decode.

#[cfg(target_arch = "x86_64")]
use super::aec_simd;

pub(super) const FILTER_TAPS: usize = 48;
const NLMS_MU: f32 = 0.72;
const NLMS_EPS: f32 = 1e-4;
const NLMS_BLOCK: usize = 8;

pub(super) fn build_sq_prefix(samples: &[f32], out: &mut Vec<f32>) {
    out.clear();
    out.reserve(samples.len() + 1);
    let mut acc = 0.0f32;
    out.push(0.0);
    for &s in samples {
        acc += s * s;
        out.push(acc);
    }
}

#[inline]
pub(super) fn decimated_energy(a: &[f32], step: usize) -> f32 {
    let mut ea = 0.0f32;
    let mut i = 0usize;
    while i < a.len() {
        ea += a[i] * a[i];
        i += step;
    }
    ea
}

#[inline]
pub(super) fn decimated_corr_known_a(a: &[f32], b: &[f32], ea: f32, step: usize) -> f32 {
    let (mut dot, mut eb, mut i) = (0.0f32, 0.0f32, 0usize);
    let len = a.len().min(b.len());
    while i < len {
        dot += a[i] * b[i];
        eb += b[i] * b[i];
        i += step;
    }
    let denom = (ea * eb).sqrt();
    if denom < 1e-8 { 0.0 } else { (dot.abs() / denom).clamp(0.0, 1.0) }
}

#[inline]
pub(super) fn corr_decimated4_with_energy(a: &[f32], b: &[f32]) -> (f32, f32) {
    let len = a.len().min(b.len());
    let (mut d0, mut d1, mut d2, mut d3) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    let (mut a0, mut a1, mut a2, mut a3) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    let (mut b0, mut b1, mut b2, mut b3) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    let (mut i, mut count) = (0usize, 0usize);
    while i + 12 < len {
        let (x0, y0, x1, y1) = (a[i], b[i], a[i + 4], b[i + 4]);
        let (x2, y2, x3, y3) = (a[i + 8], b[i + 8], a[i + 12], b[i + 12]);
        d0 += x0 * y0; d1 += x1 * y1; d2 += x2 * y2; d3 += x3 * y3;
        a0 += x0 * x0; a1 += x1 * x1; a2 += x2 * x2; a3 += x3 * x3;
        b0 += y0 * y0; b1 += y1 * y1; b2 += y2 * y2; b3 += y3 * y3;
        i += 16;
        count += 4;
    }
    let mut dot = (d0 + d1) + (d2 + d3);
    let mut ea = (a0 + a1) + (a2 + a3);
    let mut eb = (b0 + b1) + (b2 + b3);
    while i < len {
        dot += a[i] * b[i];
        ea += a[i] * a[i];
        eb += b[i] * b[i];
        i += 4;
        count += 1;
    }
    let denom = (ea * eb).sqrt();
    let c = if denom < 1e-8 { 0.0 } else { (dot.abs() / denom).clamp(0.0, 1.0) };
    let scaled_eb = if count == 0 { 0.0 } else { eb * (len as f32 / count as f32) };
    (c, scaled_eb)
}

#[inline]
pub(super) fn corr_with_known_mic_energy(a: &[f32], b: &[f32], ea: f32) -> (f32, f32) {
    let len = a.len().min(b.len());
    let (mut d0, mut d1, mut d2, mut d3) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    let (mut e0, mut e1, mut e2, mut e3) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    let chunks = len / 4;
    for c in 0..chunks {
        let i = c * 4;
        let (x0, x1, x2, x3) = (a[i], a[i + 1], a[i + 2], a[i + 3]);
        let (y0, y1, y2, y3) = (b[i], b[i + 1], b[i + 2], b[i + 3]);
        d0 += x0 * y0; d1 += x1 * y1; d2 += x2 * y2; d3 += x3 * y3;
        e0 += y0 * y0; e1 += y1 * y1; e2 += y2 * y2; e3 += y3 * y3;
    }
    let mut dot = (d0 + d1) + (d2 + d3);
    let mut eb = (e0 + e1) + (e2 + e3);
    for i in (chunks * 4)..len {
        dot += a[i] * b[i];
        eb += b[i] * b[i];
    }
    let denom = (ea * eb).sqrt();
    let c = if denom < 1e-8 { 0.0 } else { (dot.abs() / denom).clamp(0.0, 1.0) };
    (c, eb)
}

#[inline]
pub(super) fn corr_with_known_energies(a: &[f32], b: &[f32], ea: f32, eb: f32) -> f32 {
    let denom = (ea * eb).sqrt();
    if denom < 1e-8 {
        return 0.0;
    }
    let mut dot = 0.0f32;
    for (&x, &y) in a.iter().zip(b.iter()) {
        dot += x * y;
    }
    (dot.abs() / denom).clamp(0.0, 1.0)
}

#[inline(always)]
fn dot_taps48(w: &[f32; FILTER_TAPS], x: &[f32; FILTER_TAPS]) -> f32 {
    let (mut s0, mut s1, mut s2, mut s3) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    let mut k = 0usize;
    while k < FILTER_TAPS {
        s0 += w[k] * x[k];
        s1 += w[k + 1] * x[k + 1];
        s2 += w[k + 2] * x[k + 2];
        s3 += w[k + 3] * x[k + 3];
        k += 4;
    }
    (s0 + s1) + (s2 + s3)
}

#[inline(always)]
fn fir8_taps48(weights: &[f32; FILTER_TAPS], win: &[f32; FILTER_TAPS + 7]) -> [f32; 8] {
    let mut y = [0.0f32; 8];
    for (i, &[w0, w1]) in weights.as_chunks::<2>().0.iter().enumerate() {
        let k = i * 2;
        for j in 0..8 {
            y[j] += w0 * win[k + j] + w1 * win[k + 1 + j];
        }
    }
    y
}

pub(super) fn predict_nlms_into(
    weights: &[f32; FILTER_TAPS],
    mic: &[f32],
    ref_norm: &[f32],
    ref_start: usize,
    out: &mut Vec<f32>,
) -> f32 {
    let n = mic.len();
    if n == 0 {
        out.clear();
        return 0.0;
    }
    if ref_start + 1 >= FILTER_TAPS {
        let base_start = ref_start + 1 - FILTER_TAPS;
        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            out.clear();
            out.reserve(n);
            // SAFETY: AVX2+FMA checked above; `out` has capacity >= `n`;
            // `predict_nlms_avx2` writes all `0..n` elements.
            let sum_sq = unsafe {
                let s = aec_simd::predict_nlms_avx2(
                    weights,
                    mic,
                    &ref_norm[base_start..],
                    out.as_mut_ptr(),
                );
                out.set_len(n);
                s
            };
            return (sum_sq / n as f32).sqrt() * 32768.0;
        }
        out.resize(n, 0.0);
        let mut sum_sq = 0.0f32;
        let mut i = 0usize;
        while i + 8 <= n {
            let win: &[f32; FILTER_TAPS + 7] = ref_norm
                [base_start + i..base_start + i + FILTER_TAPS + 7]
                .try_into()
                .expect("fir8 window");
            let y = fir8_taps48(weights, win);
            let (dst, m) = (&mut out[i..i + 8], &mic[i..i + 8]);
            let mut blk_sq = 0.0f32;
            for j in 0..8 {
                let e = m[j] - y[j];
                dst[j] = e;
                blk_sq += e * e;
            }
            sum_sq += blk_sq;
            i += 8;
        }
        while i < n {
            let ws = base_start + i;
            let x: &[f32; FILTER_TAPS] = ref_norm[ws..ws + FILTER_TAPS]
                .try_into()
                .expect("window len");
            let err = mic[i] - dot_taps48(weights, x);
            out[i] = err;
            sum_sq += err * err;
            i += 1;
        }
        return (sum_sq / n as f32).sqrt() * 32768.0;
    }
    out.resize(n, 0.0);
    let mut sum_sq = 0.0f32;
    for (i, &d) in mic.iter().enumerate() {
        let base = ref_start + i;
        let y_hat = if base + 1 >= FILTER_TAPS {
            let x: &[f32; FILTER_TAPS] = ref_norm[base + 1 - FILTER_TAPS..=base]
                .try_into()
                .expect("window len");
            dot_taps48(weights, x)
        } else {
            let count = base + 1;
            let w_off = FILTER_TAPS - count;
            let mut acc = 0.0f32;
            for j in 0..count {
                acc += weights[w_off + j] * ref_norm[j];
            }
            acc
        };
        let err = d - y_hat;
        out[i] = err;
        sum_sq += err * err;
    }
    (sum_sq / n as f32).sqrt() * 32768.0
}

pub(super) fn adapt_block_nlms_into(
    weights: &mut [f32; FILTER_TAPS],
    mic: &[f32],
    ref_norm: &[f32],
    ref_start: usize,
    out: &mut Vec<f32>,
) -> f32 {
    let n = mic.len();
    if n == 0 {
        out.clear();
        return 0.0;
    }
    if ref_start + 1 >= FILTER_TAPS {
        let first_win = ref_start + 1 - FILTER_TAPS;
        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            out.clear();
            out.reserve(n);
            // SAFETY: AVX2+FMA checked above; `out` has capacity >= `n`;
            // `adapt_block_nlms_avx2` writes all `0..n` elements.
            let sum_sq = unsafe {
                let s = aec_simd::adapt_block_nlms_avx2(
                    weights,
                    mic,
                    &ref_norm[first_win..],
                    out.as_mut_ptr(),
                );
                out.set_len(n);
                s
            };
            return (sum_sq / n as f32).sqrt() * 32768.0;
        }
        out.resize(n, 0.0);
        let mut sum_sq = 0.0f32;
        let mut sliding_norm = 0.0f64;
        for &xi in &ref_norm[first_win..first_win + FILTER_TAPS] {
            let xd = f64::from(xi);
            sliding_norm += xd * xd;
        }
        let mut i = 0usize;
        while i < n {
            let blk = (n - i).min(NLMS_BLOCK);
            let mut steps = [0.0f32; NLMS_BLOCK];
            let mut preds = [0.0f32; NLMS_BLOCK];
            if blk == NLMS_BLOCK {
                let w0: &[f32; FILTER_TAPS + 7] = ref_norm
                    [first_win + i..first_win + i + FILTER_TAPS + 7]
                    .try_into()
                    .expect("fir8 window");
                preds = fir8_taps48(weights, w0);
            } else {
                for (b, pred) in preds.iter_mut().enumerate().take(blk) {
                    let ws = first_win + i + b;
                    let x: &[f32; FILTER_TAPS] = ref_norm[ws..ws + FILTER_TAPS]
                        .try_into()
                        .expect("window len");
                    *pred = dot_taps48(weights, x);
                }
            }
            let inv_blk_mu = NLMS_MU / blk as f32;
            for b in 0..blk {
                let idx = i + b;
                let ws = first_win + idx;
                if idx > 0 {
                    let old = f64::from(ref_norm[ws - 1]);
                    let new_x = f64::from(ref_norm[ws + FILTER_TAPS - 1]);
                    sliding_norm = (sliding_norm + new_x * new_x - old * old).max(0.0);
                }
                let e_prior = mic[idx] - preds[b];
                let denom = NLMS_EPS + sliding_norm as f32;
                steps[b] = inv_blk_mu * e_prior / denom;
                sum_sq += e_prior * e_prior;
                out[idx] = e_prior;
            }
            let win = &ref_norm[first_win + i..first_win + i + FILTER_TAPS + blk - 1];
            let mut dw = [0.0f32; FILTER_TAPS];
            for b in 0..blk {
                let sb = steps[b];
                let x = &win[b..b + FILTER_TAPS];
                for k in 0..FILTER_TAPS {
                    dw[k] += sb * x[k];
                }
            }
            for k in 0..FILTER_TAPS {
                weights[k] = (weights[k] + dw[k]).clamp(-2.5, 2.5);
            }
            i += blk;
        }
        return (sum_sq / n as f32).sqrt() * 32768.0;
    }
    out.resize(n, 0.0);
    let mut sum_sq = 0.0f32;
    for (i, &d) in mic.iter().enumerate() {
        let base = ref_start + i;
        let count = (base + 1).min(FILTER_TAPS);
        let w_off = FILTER_TAPS - count;
        let x_off = base + 1 - count;
        let mut y_hat = 0.0f32;
        let mut norm_sq = NLMS_EPS;
        for j in 0..count {
            let xj = ref_norm[x_off + j];
            y_hat += weights[w_off + j] * xj;
            norm_sq += xj * xj;
        }
        let e_prior = d - y_hat;
        let step = (NLMS_MU * e_prior) / norm_sq;
        for j in 0..count {
            weights[w_off + j] =
                (weights[w_off + j] + step * ref_norm[x_off + j]).clamp(-2.5, 2.5);
        }
        sum_sq += e_prior * e_prior;
        out[i] = e_prior;
    }
    (sum_sq / n as f32).sqrt() * 32768.0
}

pub(super) fn decode_norm_samples_into(pcm: &[u8], out: &mut Vec<f32>) -> (usize, f32) {
    let n = pcm.len() / 2;
    if n == 0 {
        out.clear();
        return (0, 0.0);
    }
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
        out.clear();
        out.reserve(n);
        // SAFETY: AVX2+FMA checked; `pcm.len() >= n * 2`; `out` capacity >= `n`.
        let energy = unsafe {
            let e = aec_simd::decode_norm_samples_avx2(pcm, out.as_mut_ptr(), n);
            out.set_len(n);
            e
        };
        return (n, energy);
    }
    const INV_I16: f32 = 1.0 / 32768.0;
    let pairs = pcm.as_chunks::<2>().0;
    out.clear();
    out.reserve(pairs.len());
    let mut energy = 0.0f32;
    for &p in pairs {
        let s = f32::from(i16::from_le_bytes(p)) * INV_I16;
        out.push(s);
        energy += s * s;
    }
    (pairs.len(), energy)
}

pub(super) fn encode_norm_samples(samples: &[f32], gain: f32) -> Vec<u8> {
    #[cfg(target_arch = "x86_64")]
    if samples.len() >= 16 && std::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 support verified above.
        return unsafe { aec_simd::encode_norm_samples_avx2(samples, gain) };
    }
    let scale = 32768.0 * gain;
    let mut out = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        let v = (s * scale).clamp(-32768.0, 32767.0);
        out.extend_from_slice(&((v + 0.5f32.copysign(v)) as i16).to_le_bytes());
    }
    out
}
