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
    let mut guard = buf.inner.lock().unwrap_or_else(|e| e.into_inner());
    for pair in pairs {
        if guard.samples.len() >= MAX_REF_SAMPLES {
            guard.samples.pop_front();
        }
        guard.samples.push_back(i16::from_le_bytes(*pair));
        guard.total_pushed = guard.total_pushed.saturating_add(1);
    }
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

pub fn clear_echo_ref(buf: &EchoRefBuffer) {
    buf.active.store(false, Ordering::Release);
    buf.level_packed.store(0, Ordering::Relaxed);
    let mut guard = buf.inner.lock().unwrap_or_else(|e| e.into_inner());
    guard.samples.clear();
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
    let ratio = src_rate as f64 / dst_rate as f64;
    let mut out = Vec::with_capacity(dst_len * 2);
    for i in 0..dst_len {
        let pos = i as f64 * ratio;
        let idx = (pos as usize).min(src_len - 1);
        let next = (idx + 1).min(src_len - 1);
        let frac = pos - idx as f64;
        let s0 = f64::from(i16::from_le_bytes(pairs[idx]));
        let s1 = f64::from(i16::from_le_bytes(pairs[next]));
        let val = (s0 + (s1 - s0) * frac).round().clamp(-32768.0, 32767.0) as i16;
        out.extend_from_slice(&val.to_le_bytes());
    }
    out
}

pub fn apply_gain_s16le(pcm: &[u8], gain: f32) -> Vec<u8> {
    if (gain - 1.0).abs() < 0.005 {
        return pcm.to_vec();
    }
    let g = gain.clamp(0.0, 1.0);
    let pairs = pcm.as_chunks::<2>().0;
    let mut out = Vec::with_capacity(pairs.len() * 2);
    for pair in pairs {
        let s = f32::from(i16::from_le_bytes(*pair)) * g;
        let clamped = s.round().clamp(-32768.0, 32767.0) as i16;
        out.extend_from_slice(&clamped.to_le_bytes());
    }
    out
}
