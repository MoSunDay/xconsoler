//! Thread-safe far-end playback reference ring buffer (`EchoRefBuffer`) and
//! mono s16le PCM resampling / software ducking gain helpers shared between
//! [`super::playback`] and [`super::aec`].

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::level::{self, AudioMeterState};

const MAX_REF_SAMPLES: usize = 19_200;

struct EchoRefInner {
    sample_rate: u32,
    samples: VecDeque<i16>,
    samples_f32: VecDeque<f32>,
    last_active_at: Option<Instant>,
    total_pushed: u64,
    meter: AudioMeterState,
}

pub struct EchoRefBuffer {
    active: AtomicBool,
    level_packed: AtomicU64,
    inner: Mutex<EchoRefInner>,
}

pub fn new_echo_ref(sample_rate: u32) -> EchoRefBuffer {
    let rate = sample_rate.max(8_000);
    EchoRefBuffer {
        active: AtomicBool::new(false),
        level_packed: AtomicU64::new(0),
        inner: Mutex::new(EchoRefInner {
            sample_rate: rate,
            samples: VecDeque::with_capacity(MAX_REF_SAMPLES + 512),
            samples_f32: VecDeque::with_capacity(MAX_REF_SAMPLES + 512),
            last_active_at: None,
            total_pushed: 0,
            meter: level::new_meter(rate, true),
        }),
    }
}

pub fn set_echo_active(buf: &EchoRefBuffer, active: bool) {
    buf.active.store(active, Ordering::Release);
    let mut guard = buf.inner.lock().unwrap_or_else(|e| e.into_inner());
    guard.last_active_at = Some(Instant::now());
    if !active {
        // Clear stale far-end PCM on playback stop so frozen TTS samples cannot
        // corrupt near-end user speech during the `echo_tail_ms` window.
        guard.samples.clear();
        guard.samples_f32.clear();
        level::reset_meter(&mut guard.meter);
        buf.level_packed.store(0, Ordering::Relaxed);
    }
}

pub fn is_echo_active_or_tail(buf: &EchoRefBuffer, tail_ms: u32) -> bool {
    if buf.active.load(Ordering::Acquire) {
        return true;
    }
    if tail_ms == 0 {
        return false;
    }
    let guard = buf.inner.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .last_active_at
        .is_some_and(|t| t.elapsed() < Duration::from_millis(u64::from(tail_ms)))
}

pub fn push_echo_ref_pcm(buf: &EchoRefBuffer, pcm_s16le: &[u8]) {
    let pairs = pcm_s16le.as_chunks::<2>().0;
    if pairs.is_empty() {
        return;
    }
    const INV_I16: f32 = 1.0 / 32768.0;
    let mut guard = buf.inner.lock().unwrap_or_else(|e| e.into_inner());
    let incoming = pairs.len();
    let keep_pairs = if incoming >= MAX_REF_SAMPLES {
        guard.samples.clear();
        guard.samples_f32.clear();
        &pairs[incoming - MAX_REF_SAMPLES..]
    } else {
        let total = guard.samples.len() + incoming;
        if total > MAX_REF_SAMPLES {
            let excess = total - MAX_REF_SAMPLES;
            guard.samples.drain(..excess);
            guard.samples_f32.drain(..excess);
        }
        pairs
    };
    for pair in keep_pairs {
        let s = i16::from_le_bytes(*pair);
        guard.samples.push_back(s);
        guard.samples_f32.push_back(f32::from(s) * INV_I16);
    }
    guard.total_pushed = guard.total_pushed.saturating_add(incoming as u64);
    let frame = level::ingest_pcm_bytes(&mut guard.meter, pcm_s16le);
    buf.level_packed
        .store(level::pack_level_u64(frame), Ordering::Relaxed);
    guard.last_active_at = Some(Instant::now());
}

pub fn echo_ref_level_packed(buf: &EchoRefBuffer) -> u64 {
    if !buf.active.load(Ordering::Acquire) {
        return 0;
    }
    buf.level_packed.load(Ordering::Relaxed)
}

pub fn snapshot_echo_ref(buf: &EchoRefBuffer, max_samples: usize) -> Vec<i16> {
    let guard = buf.inner.lock().unwrap_or_else(|e| e.into_inner());
    let len = guard.samples.len();
    let take = len.min(max_samples);
    let start = len - take;
    guard.samples.iter().skip(start).copied().collect()
}

/// Zero-allocation bulk copy of `count` pre-normalized `f32` far-end samples
/// ending `skip_newest` samples before the newest sample in `buf`.
pub fn snapshot_echo_ref_f32_window_into(
    buf: &EchoRefBuffer,
    skip_newest: usize,
    count: usize,
    out: &mut Vec<f32>,
) -> usize {
    out.clear();
    let guard = buf.inner.lock().unwrap_or_else(|e| e.into_inner());
    let len = guard.samples_f32.len();
    if len <= skip_newest || count == 0 {
        return len;
    }
    let end = len - skip_newest;
    let start = end.saturating_sub(count);
    let (a, b) = guard.samples_f32.as_slices();
    if start < a.len() {
        let a_end = end.min(a.len());
        out.extend_from_slice(&a[start..a_end]);
        if end > a.len() {
            out.extend_from_slice(&b[..end - a.len()]);
        }
    } else {
        out.extend_from_slice(&b[start - a.len()..end - a.len()]);
    }
    len
}

/// Zero-allocation bulk copy of the latest `max_samples` pre-normalized `f32`
/// far-end reference samples into `out` via contiguous `VecDeque` slice copies.
pub fn snapshot_echo_ref_f32_into(buf: &EchoRefBuffer, max_samples: usize, out: &mut Vec<f32>) {
    let _ = snapshot_echo_ref_f32_window_into(buf, 0, max_samples, out);
}

pub fn clear_echo_ref(buf: &EchoRefBuffer) {
    buf.active.store(false, Ordering::Release);
    buf.level_packed.store(0, Ordering::Relaxed);
    let mut guard = buf.inner.lock().unwrap_or_else(|e| e.into_inner());
    guard.samples.clear();
    guard.samples_f32.clear();
    guard.last_active_at = None;
    level::reset_meter(&mut guard.meter);
}

pub fn echo_ref_sample_rate(buf: &EchoRefBuffer) -> u32 {
    buf.inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .sample_rate
}

pub fn resample_s16le_mono(pcm: &[u8], src_rate: u32, dst_rate: u32) -> Vec<u8> {
    let pairs = pcm.as_chunks::<2>().0;
    if pairs.is_empty() || src_rate == 0 || dst_rate == 0 {
        return Vec::new();
    }
    if src_rate == dst_rate {
        let even = pcm.len() & !1;
        return pcm[..even].to_vec();
    }
    let src_len = pairs.len();
    let dst_len = ((src_len as u64 * u64::from(dst_rate)) / u64::from(src_rate)).max(1) as usize;
    // Q16.16 fixed-point linear interpolation (zero per-sample f64/round calls).
    // Clamp step to >=1 so extreme upsampling never stalls at index 0, and use i64
    // for the (s1 - s0) * frac product so full-scale swings (65535 * 65535 > i32::MAX) never wrap.
    let step_q16 =
        (((u64::from(src_rate) << 16) + (u64::from(dst_rate) / 2)) / u64::from(dst_rate)).max(1);
    let max_idx = src_len - 1;
    let mut out = vec![0u8; dst_len * 2];
    let dst_pairs = out.as_chunks_mut::<2>().0;
    let mut pos_q16 = 0u64;
    for dst in dst_pairs.iter_mut() {
        let idx = ((pos_q16 >> 16) as usize).min(max_idx);
        let next = (idx + 1).min(max_idx);
        let frac = i64::from((pos_q16 & 0xFFFF) as u32);
        let s0 = i32::from(i16::from_le_bytes(pairs[idx]));
        let s1 = i32::from(i16::from_le_bytes(pairs[next]));
        let interp = s0 + (((i64::from(s1 - s0) * frac + 32_768) >> 16) as i32);
        *dst = (interp.clamp(-32_768, 32_767) as i16).to_le_bytes();
        pos_q16 = pos_q16.saturating_add(step_q16);
    }
    out
}

pub fn apply_gain_s16le(pcm: &[u8], gain: f32) -> Vec<u8> {
    if (gain - 1.0).abs() < 0.005 {
        return pcm.to_vec();
    }
    // Q15 fixed-point integer gain scaling.
    let g_q15 = (gain.clamp(0.0, 1.0) * 32_768.0).round() as i32;
    let pairs = pcm.as_chunks::<2>().0;
    let mut out = vec![0u8; pairs.len() * 2];
    let dst_pairs = out.as_chunks_mut::<2>().0;
    for (pair, dst) in pairs.iter().zip(dst_pairs.iter_mut()) {
        let s = i32::from(i16::from_le_bytes(*pair));
        let scaled = ((s * g_q15 + 16_384) >> 15).clamp(-32_768, 32_767) as i16;
        *dst = scaled.to_le_bytes();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_handles_full_scale_swing_without_i32_overflow() {
        let mut pcm = Vec::new();
        pcm.extend_from_slice(&i16::MIN.to_le_bytes());
        pcm.extend_from_slice(&i16::MAX.to_le_bytes());
        pcm.extend_from_slice(&i16::MIN.to_le_bytes());
        let up = resample_s16le_mono(&pcm, 16_000, 48_000);
        let samples: Vec<i16> = up
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| i16::from_le_bytes(*p))
            .collect();
        // Interpolated samples between -32768 and +32767 must rise monotonically toward +32767.
        assert!(samples[0] == i16::MIN);
        assert!(samples[1] > samples[0] && samples[1] < 0, "{samples:?}");
        assert!(samples[2] > 0 && samples[2] < i16::MAX, "{samples:?}");
    }
}
