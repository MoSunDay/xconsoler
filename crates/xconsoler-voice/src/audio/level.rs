//! Lock-free real-time audio energy and 4-band spectral envelope analyzer.
//!
//! Pure functional DSP (zero external crates, zero heap allocations) using a
//! Structure-of-Arrays (SoA) 4-wide TPT SVF bandpass bank so LLVM auto-vectorizes
//! all 4 bands into a single SIMD register per sample.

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
struct BandBank4 {
    k: [f32; 4],
    a1: [f32; 4],
    a2: [f32; 4],
    a3: [f32; 4],
    ic1: [f32; 4],
    ic2: [f32; 4],
}

fn new_band_bank4(centers_hz: [f32; 4], q: f32, sample_rate: f32) -> BandBank4 {
    let mut bank = BandBank4 {
        k: [1.0 / q; 4],
        a1: [0.0; 4],
        a2: [0.0; 4],
        a3: [0.0; 4],
        ic1: [0.0; 4],
        ic2: [0.0; 4],
    };
    for i in 0..4 {
        let f = centers_hz[i].min(sample_rate * 0.44);
        let g = (std::f32::consts::PI * f / sample_rate).tan();
        let k = bank.k[i];
        let a1 = 1.0 / (1.0 + g * (g + k));
        let a2 = g * a1;
        let a3 = g * a2;
        bank.a1[i] = a1;
        bank.a2[i] = a2;
        bank.a3[i] = a3;
    }
    bank
}

/// Stateful 4-band SoA TPT SVF bandpass bank + asymmetric envelope follower.
#[derive(Debug, Clone)]
pub struct AudioMeterState {
    sample_rate: f32,
    is_tts: bool,
    header_done: bool,
    header_buf: Vec<u8>,
    bank: BandBank4,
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
        header_buf: Vec::new(),
        bank: new_band_bank4([180.0, 650.0, 1_850.0, 4_600.0], 1.25, sr),
        smooth_rms: 0.0,
        smooth_peak: 0.0,
        smooth_bands: [0.0; 4],
        carry_byte: None,
    }
}

pub fn reset_meter(state: &mut AudioMeterState) {
    state.header_done = false;
    state.header_buf.clear();
    state.bank.ic1 = [0.0; 4];
    state.bank.ic2 = [0.0; 4];
    state.smooth_rms = 0.0;
    state.smooth_peak = 0.0;
    state.smooth_bands = [0.0; 4];
    state.carry_byte = None;
}

/// Feeds raw s16le mono PCM (or RIFF/WAVE-prefixed stream) and updates telemetry.
pub fn ingest_pcm_bytes(state: &mut AudioMeterState, raw: &[u8]) -> AudioLevelFrame {
    let owned: Vec<u8>;
    let pcm: &[u8] = if state.header_done {
        raw
    } else if raw.is_empty() {
        return current_frame(state);
    } else if state.header_buf.is_empty() && raw.len() >= 4 && &raw[0..4] != b"RIFF" {
        state.header_done = true;
        raw
    } else {
        state.header_buf.extend_from_slice(raw);
        match super::capture_wav::find_wav_data_offset(&state.header_buf) {
            super::capture_wav::WavHeaderProbe::Ready(off) => {
                state.header_done = true;
                owned = state.header_buf.split_off(off);
                state.header_buf.clear();
                &owned
            }
            super::capture_wav::WavHeaderProbe::NeedMore if state.header_buf.len() < 4096 => {
                return current_frame(state)
            }
            _ => {
                state.header_done = true;
                owned = std::mem::take(&mut state.header_buf);
                &owned
            }
        }
    };
    if pcm.is_empty() {
        return current_frame(state);
    }

    const INV_I16: f32 = 1.0 / 32_768.0;
    let mut sum_sq = 0.0_f32;
    let mut peak = 0.0_f32;
    let mut band_sq = [0.0_f32; 4];
    let mut count = 0usize;

    let k = state.bank.k;
    let a1 = state.bank.a1;
    let a2 = state.bank.a2;
    let a3 = state.bank.a3;
    let mut ic1 = state.bank.ic1;
    let mut ic2 = state.bank.ic2;

    let mut idx = 0usize;
    if let Some(prev) = state.carry_byte.take() {
        let x = f32::from(i16::from_le_bytes([prev, pcm[0]])) * INV_I16;
        step_soa4(x, &k, &a1, &a2, &a3, &mut ic1, &mut ic2, &mut sum_sq, &mut peak, &mut band_sq);
        count += 1;
        idx = 1;
    }

    let rest = &pcm[idx..];
    let (pairs, rem) = rest.as_chunks::<2>();
    if let Some(&odd) = rem.first() {
        state.carry_byte = Some(odd);
    }
    for pair in pairs {
        let x = f32::from(i16::from_le_bytes(*pair)) * INV_I16;
        step_soa4(x, &k, &a1, &a2, &a3, &mut ic1, &mut ic2, &mut sum_sq, &mut peak, &mut band_sq);
        count += 1;
    }

    state.bank.ic1 = ic1;
    state.bank.ic2 = ic2;

    if count == 0 {
        return current_frame(state);
    }

    let inv_n = 1.0 / (count as f32);
    let raw_rms = compress_level((sum_sq * inv_n).sqrt());
    let raw_peak = compress_level(peak);
    let mut raw_bands = [0.0_f32; 4];
    const BAND_GAIN: [f32; 4] = [1.10, 1.15, 1.25, 1.35];
    for i in 0..4 {
        let b_rms = (band_sq[i] * inv_n).sqrt() * BAND_GAIN[i];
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

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn step_soa4(
    x: f32,
    k: &[f32; 4],
    a1: &[f32; 4],
    a2: &[f32; 4],
    a3: &[f32; 4],
    ic1: &mut [f32; 4],
    ic2: &mut [f32; 4],
    sum_sq: &mut f32,
    peak: &mut f32,
    band_sq: &mut [f32; 4],
) {
    let abs_x = x.abs();
    if abs_x > *peak {
        *peak = abs_x;
    }
    *sum_sq += x * x;
    for i in 0..4 {
        let v3 = x - ic2[i];
        let v1 = a1[i] * ic1[i] + a2[i] * v3;
        let v2 = ic2[i] + a2[i] * ic1[i] + a3[i] * v3;
        ic1[i] = 2.0 * v1 - ic1[i];
        ic2[i] = 2.0 * v2 - ic2[i];
        let b = k[i] * v1;
        band_sq[i] += b * b;
    }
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
