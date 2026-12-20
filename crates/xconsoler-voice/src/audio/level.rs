//! Lock-free real-time audio energy and 4-band spectral envelope analyzer.
//!
//! Pure functional DSP (zero external crates, zero heap allocations) turning
//! raw s16le mono PCM chunks into smoothed perceptual levels (`0.0..=1.0`)
//! driving the 60fps Siri fluid orb and silk wave overlay.

/// Normalized audio telemetry for one animation frame (`0.0..=1.0`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AudioLevelFrame {
    pub rms: f32,
    pub peak: f32,
    pub bands: [f32; 4],
    pub voiced: bool,
    pub is_tts: bool,
}

#[derive(Debug, Clone, Copy)]
struct BandFilter {
    k: f32,
    a1: f32,
    a2: f32,
    a3: f32,
    ic1: f32,
    ic2: f32,
}

fn new_band_filter(center_hz: f32, q: f32, sample_rate: f32) -> BandFilter {
    let f = center_hz.min(sample_rate * 0.44);
    let g = (std::f32::consts::PI * f / sample_rate).tan();
    let k = 1.0 / q;
    let a1 = 1.0 / (1.0 + g * (g + k));
    let a2 = g * a1;
    let a3 = g * a2;
    BandFilter {
        k,
        a1,
        a2,
        a3,
        ic1: 0.0,
        ic2: 0.0,
    }
}

#[inline]
fn step_bandpass(f: &mut BandFilter, v0: f32) -> f32 {
    let v3 = v0 - f.ic2;
    let v1 = f.a1 * f.ic1 + f.a2 * v3;
    let v2 = f.ic2 + f.a2 * f.ic1 + f.a3 * v3;
    f.ic1 = 2.0 * v1 - f.ic1;
    f.ic2 = 2.0 * v2 - f.ic2;
    f.k * v1
}

/// Stateful 4-band TPT SVF bandpass bank + asymmetric envelope follower.
#[derive(Debug, Clone)]
pub struct AudioMeterState {
    sample_rate: f32,
    is_tts: bool,
    header_done: bool,
    header_seen: usize,
    filters: [BandFilter; 4],
    smooth_rms: f32,
    smooth_peak: f32,
    smooth_bands: [f32; 4],
    carry_byte: Option<u8>,
}

/// Initializes a meter calibrated for `sample_rate` Hz mono s16le PCM.
pub fn new_meter(sample_rate: u32, is_tts: bool) -> AudioMeterState {
    let sr = (sample_rate.max(8_000)) as f32;
    AudioMeterState {
        sample_rate: sr,
        is_tts,
        header_done: false,
        header_seen: 0,
        filters: [
            new_band_filter(180.0, 1.25, sr),
            new_band_filter(650.0, 1.25, sr),
            new_band_filter(1_850.0, 1.25, sr),
            new_band_filter(4_600.0, 1.25, sr),
        ],
        smooth_rms: 0.0,
        smooth_peak: 0.0,
        smooth_bands: [0.0; 4],
        carry_byte: None,
    }
}

pub fn reset_meter(state: &mut AudioMeterState) {
    state.header_done = false;
    state.header_seen = 0;
    for f in &mut state.filters {
        f.ic1 = 0.0;
        f.ic2 = 0.0;
    }
    state.smooth_rms = 0.0;
    state.smooth_peak = 0.0;
    state.smooth_bands = [0.0; 4];
    state.carry_byte = None;
}

/// Feeds raw s16le mono PCM (or RIFF/WAVE-prefixed stream) and updates telemetry.
pub fn ingest_pcm_bytes(state: &mut AudioMeterState, raw: &[u8]) -> AudioLevelFrame {
    let pcm = skip_initial_wav_header(state, raw);
    if pcm.is_empty() {
        return current_frame(state);
    }

    let mut sum_sq = 0.0_f64;
    let mut peak = 0.0_f32;
    let mut band_sq = [0.0_f64; 4];
    let mut count = 0usize;

    let mut idx = 0usize;
    if let Some(prev) = state.carry_byte.take() {
        let sample = i16::from_le_bytes([prev, pcm[0]]) as f32 / 32_768.0;
        accumulate_sample(state, sample, &mut sum_sq, &mut peak, &mut band_sq);
        count += 1;
        idx = 1;
    }

    let rest = &pcm[idx..];
    let (pairs, rem) = rest.as_chunks::<2>();
    if let Some(&odd) = rem.first() {
        state.carry_byte = Some(odd);
    }
    for pair in pairs {
        let sample = i16::from_le_bytes(*pair) as f32 / 32_768.0;
        accumulate_sample(state, sample, &mut sum_sq, &mut peak, &mut band_sq);
        count += 1;
    }

    if count == 0 {
        return current_frame(state);
    }

    let inv_n = 1.0 / (count as f64);
    let raw_rms = compress_level((sum_sq * inv_n).sqrt() as f32);
    let raw_peak = compress_level(peak);
    let mut raw_bands = [0.0_f32; 4];
    const BAND_GAIN: [f32; 4] = [1.10, 1.15, 1.25, 1.35];
    for i in 0..4 {
        let b_rms = (band_sq[i] * inv_n).sqrt() as f32 * BAND_GAIN[i];
        raw_bands[i] = compress_level(b_rms);
    }

    let dt_sec = (count as f32) / state.sample_rate;
    let attack = exp_coeff(dt_sec, 0.032);
    let release = exp_coeff(dt_sec, 0.145);

    state.smooth_rms = smooth_asymmetric(state.smooth_rms, raw_rms, attack, release);
    state.smooth_peak = smooth_asymmetric(state.smooth_peak, raw_peak, attack, release);
    for i in 0..4 {
        state.smooth_bands[i] =
            smooth_asymmetric(state.smooth_bands[i], raw_bands[i], attack, release);
    }

    current_frame(state)
}

pub fn current_frame(state: &AudioMeterState) -> AudioLevelFrame {
    AudioLevelFrame {
        rms: state.smooth_rms,
        peak: state.smooth_peak,
        bands: state.smooth_bands,
        voiced: state.smooth_rms >= 0.08,
        is_tts: state.is_tts,
    }
}

/// Packs [`AudioLevelFrame`] into a single `u64` for lock-free `AtomicU64` transport.
pub fn pack_level_u64(frame: AudioLevelFrame) -> u64 {
    let q = |v: f32| -> u64 {
        if !v.is_finite() {
            return 0;
        }
        (v.clamp(0.0, 1.0) * 4095.0).round() as u64
    };
    let mut bits = q(frame.rms);
    bits |= q(frame.bands[0]) << 12;
    bits |= q(frame.bands[1]) << 24;
    bits |= q(frame.bands[2]) << 36;
    bits |= q(frame.bands[3]) << 48;
    if frame.voiced {
        bits |= 1u64 << 60;
    }
    if frame.is_tts {
        bits |= 1u64 << 61;
    }
    bits
}

/// Unpacks a `u64` produced by [`pack_level_u64`] back into [`AudioLevelFrame`].
pub fn unpack_level_u64(bits: u64) -> AudioLevelFrame {
    let u = |shift: u32| -> f32 { (((bits >> shift) & 0x0FFF) as f32) / 4095.0 };
    let rms = u(0);
    let bands = [u(12), u(24), u(36), u(48)];
    let peak = rms.max(bands[0]).max(bands[1]).max(bands[2]).max(bands[3]);
    AudioLevelFrame {
        rms,
        peak,
        bands,
        voiced: ((bits >> 60) & 1) != 0,
        is_tts: ((bits >> 61) & 1) != 0,
    }
}

fn exp_coeff(dt_sec: f32, tau_sec: f32) -> f32 {
    if dt_sec <= 0.0 || tau_sec <= 0.0 {
        return 1.0;
    }
    (1.0 - (-dt_sec / tau_sec).exp()).clamp(0.02, 1.0)
}

fn smooth_asymmetric(prev: f32, target: f32, attack: f32, release: f32) -> f32 {
    let alpha = if target >= prev { attack } else { release };
    let next = prev + (target - prev) * alpha;
    if next < 0.0015 {
        0.0
    } else {
        next.clamp(0.0, 1.0)
    }
}

fn compress_level(linear: f32) -> f32 {
    if !linear.is_finite() || linear <= 1e-5 {
        return 0.0;
    }
    let db = 20.0 * linear.log10();
    let norm = ((db + 54.0) / 48.0).clamp(0.0, 1.0);
    norm.powf(1.15)
}

#[inline]
fn accumulate_sample(
    state: &mut AudioMeterState,
    x: f32,
    sum_sq: &mut f64,
    peak: &mut f32,
    band_sq: &mut [f64; 4],
) {
    let abs_x = x.abs();
    if abs_x > *peak {
        *peak = abs_x;
    }
    let xf = f64::from(x);
    *sum_sq += xf * xf;

    for (i, filt) in state.filters.iter_mut().enumerate() {
        let b = f64::from(step_bandpass(filt, x));
        band_sq[i] += b * b;
    }
}

fn skip_initial_wav_header<'a>(state: &mut AudioMeterState, raw: &'a [u8]) -> &'a [u8] {
    if state.header_done || raw.is_empty() {
        return raw;
    }
    const MAGIC: &[u8; 4] = b"RIFF";
    if state.header_seen < 4 {
        let check_len = raw.len().min(4 - state.header_seen);
        if raw[..check_len] != MAGIC[state.header_seen..state.header_seen + check_len] {
            state.header_done = true;
            return raw;
        }
    }
    let need = 44usize.saturating_sub(state.header_seen);
    if raw.len() <= need {
        state.header_seen += raw.len();
        if state.header_seen >= 44 {
            state.header_done = true;
        }
        return &[];
    }
    state.header_seen = 44;
    state.header_done = true;
    &raw[need..]
}
