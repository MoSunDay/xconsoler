//! Pure-Rust, zero-dependency Acoustic Echo Cancellation (NLMS adaptive filter)
//! and Double-Talk Detector (DTD) for full-duplex voice conversations.

use super::echo_ref::{is_echo_active_or_tail, snapshot_echo_ref, EchoRefBuffer};
use super::vad::frame_rms_s16le;

const FILTER_TAPS: usize = 48;
const MAX_DELAY_MS: u32 = 160;
const NLMS_MU: f32 = 0.72;
const NLMS_EPS: f32 = 1e-4;
const MIN_FAR_END_RMS: f32 = 120.0;
const DELAY_LOCK_CORR: f32 = 0.35;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AecConfig {
    pub sample_rate: u32,
    pub vad_threshold: u32,
    pub barge_in_threshold_boost: u32,
    pub echo_tail_ms: u32,
    pub hardware_aec: bool,
    pub enabled: bool,
}

impl Default for AecConfig {
    fn default() -> Self {
        AecConfig {
            sample_rate: 16_000,
            vad_threshold: 450,
            barge_in_threshold_boost: 180,
            echo_tail_ms: 250,
            hardware_aec: false,
            enabled: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AecState {
    config: AecConfig,
    max_delay_samples: usize,
    weights: [f32; FILTER_TAPS],
    estimated_delay: usize,
    delay_locked: bool,
    residual_noise_floor: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AecFrameOutcome {
    pub cleaned_pcm: Vec<u8>,
    pub far_end_active: bool,
    pub mic_rms: f32,
    pub far_end_rms: f32,
    pub residual_rms: f32,
    pub echo_correlation: f32,
    pub near_end_speech_likely: bool,
}

pub fn new_aec(config: AecConfig) -> AecState {
    let rate = config.sample_rate.max(8_000);
    let max_delay_samples = (u64::from(rate) * u64::from(MAX_DELAY_MS) / 1_000) as usize;
    AecState {
        config: AecConfig {
            sample_rate: rate,
            ..config
        },
        max_delay_samples,
        weights: [0.0; FILTER_TAPS],
        estimated_delay: 0,
        delay_locked: false,
        residual_noise_floor: (config.vad_threshold as f32 * 0.4).clamp(60.0, 1_200.0),
    }
}

pub fn reset_aec(state: &mut AecState) {
    state.weights = [0.0; FILTER_TAPS];
    state.estimated_delay = 0;
    state.delay_locked = false;
}

pub fn process_frame(
    state: &mut AecState,
    mic_pcm: &[u8],
    echo_ref: &EchoRefBuffer,
) -> AecFrameOutcome {
    let mic_rms = frame_rms_s16le(mic_pcm);
    let far_active = is_echo_active_or_tail(echo_ref, state.config.echo_tail_ms);
    if !state.config.enabled || !far_active {
        return passthrough_outcome(
            mic_pcm,
            far_active,
            mic_rms,
            state.config.vad_threshold as f32,
        );
    }

    let mic_samples = decode_norm_samples(mic_pcm);
    let n = mic_samples.len();
    if n == 0 {
        return passthrough_outcome(&[], true, 0.0, state.config.vad_threshold as f32);
    }

    let need_ref = state.max_delay_samples + n + FILTER_TAPS;
    let ref_raw = snapshot_echo_ref(echo_ref, need_ref);
    if ref_raw.len() < n {
        return passthrough_outcome(mic_pcm, true, mic_rms, effective_near_threshold(state));
    }

    let ref_norm: Vec<f32> = ref_raw.iter().map(|&s| f32::from(s) / 32768.0).collect();
    let max_lag = ref_norm
        .len()
        .saturating_sub(n)
        .min(state.max_delay_samples);
    let (best_lag, best_corr) = estimate_delay(&mic_samples, &ref_norm, max_lag);
    if best_corr >= DELAY_LOCK_CORR || !state.delay_locked {
        if state.delay_locked && state.estimated_delay.abs_diff(best_lag) > 12 {
            state.weights = [0.0; FILTER_TAPS];
        }
        state.estimated_delay = best_lag;
        state.delay_locked = best_corr >= DELAY_LOCK_CORR;
    }

    let lag = state.estimated_delay.min(max_lag);
    let ref_end = ref_norm.len() - lag;
    let ref_start = ref_end - n;
    let aligned_ref = &ref_norm[ref_start..ref_end];
    let far_end_rms = slice_rms_s16(aligned_ref);
    let corr = normalized_corr(&mic_samples, aligned_ref).max(best_corr);
    if far_end_rms < MIN_FAR_END_RMS {
        return passthrough_outcome(mic_pcm, true, mic_rms, effective_near_threshold(state));
    }

    let frozen_err = predict_nlms(&state.weights, &mic_samples, &ref_norm, ref_start);
    let frozen_rms = slice_rms_s16(&frozen_err);

    let mut trial_weights = state.weights;
    adapt_nlms(&mut trial_weights, &mic_samples, &ref_norm, ref_start);
    let trial_err = predict_nlms(&trial_weights, &mic_samples, &ref_norm, ref_start);
    let trial_rms = slice_rms_s16(&trial_err);

    let (best_err, residual_rms) = if trial_rms < frozen_rms {
        (&trial_err, trial_rms)
    } else {
        (&frozen_err, frozen_rms)
    };

    let near_thresh = effective_near_threshold(state);
    let residual_ratio = residual_rms / (mic_rms + 1.0);
    let trial_ratio = trial_rms / (mic_rms + 1.0);
    let strong_echo_collapse = trial_ratio < 0.32 && corr >= 0.45;
    let near_end_speech_likely = !strong_echo_collapse
        && residual_rms >= near_thresh
        && (residual_ratio >= 0.38 || corr < 0.55 || state.config.hardware_aec);

    let final_samples: Vec<f32> = if near_end_speech_likely {
        frozen_err
    } else {
        state.weights = trial_weights;
        state.residual_noise_floor =
            state.residual_noise_floor * 0.90 + trial_rms.clamp(40.0, 2_000.0) * 0.10;
        let atten = if corr >= 0.45 { 0.10 } else { 0.28 };
        best_err.iter().map(|&s| s * atten).collect()
    };

    AecFrameOutcome {
        cleaned_pcm: encode_norm_samples(&final_samples),
        far_end_active: true,
        mic_rms,
        far_end_rms,
        residual_rms,
        echo_correlation: corr,
        near_end_speech_likely,
    }
}

fn passthrough_outcome(
    mic_pcm: &[u8],
    far_end_active: bool,
    mic_rms: f32,
    threshold: f32,
) -> AecFrameOutcome {
    AecFrameOutcome {
        cleaned_pcm: mic_pcm.to_vec(),
        far_end_active,
        mic_rms,
        far_end_rms: 0.0,
        residual_rms: mic_rms,
        echo_correlation: 0.0,
        near_end_speech_likely: mic_rms >= threshold,
    }
}

fn effective_near_threshold(state: &AecState) -> f32 {
    let base = state.config.vad_threshold as f32;
    let boost = if state.config.hardware_aec {
        (state.config.barge_in_threshold_boost as f32 / 100.0).min(1.25)
    } else {
        (state.config.barge_in_threshold_boost as f32 / 100.0).max(1.1)
    };
    (base * boost).max(state.residual_noise_floor * 2.2)
}

fn estimate_delay(mic: &[f32], ref_norm: &[f32], max_lag: usize) -> (usize, f32) {
    let n = mic.len();
    if max_lag == 0 || ref_norm.len() < n {
        return (0, normalized_corr(mic, &ref_norm[ref_norm.len() - n..]));
    }
    let mut best_lag = 0usize;
    let mut best_corr = -1.0f32;
    let mut lag = 0usize;
    while lag <= max_lag {
        let end = ref_norm.len() - lag;
        let c = decimated_corr(mic, &ref_norm[end - n..end], 4);
        if c > best_corr {
            best_corr = c;
            best_lag = lag;
        }
        lag += 4;
    }
    let lo = best_lag.saturating_sub(4);
    let hi = (best_lag + 4).min(max_lag);
    let mut fine_lag = best_lag;
    let mut fine_corr = -1.0f32;
    for candidate in lo..=hi {
        let end = ref_norm.len() - candidate;
        let c = normalized_corr(mic, &ref_norm[end - n..end]);
        if c > fine_corr {
            fine_corr = c;
            fine_lag = candidate;
        }
    }
    (fine_lag, fine_corr.max(0.0))
}

fn decimated_corr(a: &[f32], b: &[f32], step: usize) -> f32 {
    let (mut dot, mut ea, mut eb, mut i) = (0.0f32, 0.0f32, 0.0f32, 0usize);
    while i < a.len() && i < b.len() {
        let (x, y) = (a[i], b[i]);
        dot += x * y;
        ea += x * x;
        eb += y * y;
        i += step;
    }
    let denom = (ea * eb).sqrt();
    if denom < 1e-8 {
        0.0
    } else {
        (dot.abs() / denom).clamp(0.0, 1.0)
    }
}

fn normalized_corr(a: &[f32], b: &[f32]) -> f32 {
    decimated_corr(a, b, 1)
}

fn predict_nlms(
    weights: &[f32; FILTER_TAPS],
    mic: &[f32],
    ref_norm: &[f32],
    ref_start: usize,
) -> Vec<f32> {
    let mut out = Vec::with_capacity(mic.len());
    for (i, &d) in mic.iter().enumerate() {
        let base = ref_start + i;
        let mut y_hat = 0.0f32;
        for (k, &w) in weights.iter().enumerate() {
            if let Some(idx) = base.checked_sub(k) {
                y_hat += w * ref_norm[idx];
            }
        }
        out.push(d - y_hat);
    }
    out
}

fn adapt_nlms(weights: &mut [f32; FILTER_TAPS], mic: &[f32], ref_norm: &[f32], ref_start: usize) {
    for (i, &d) in mic.iter().enumerate() {
        let base = ref_start + i;
        let mut y_hat = 0.0f32;
        let mut norm_sq = NLMS_EPS;
        for (k, &w) in weights.iter().enumerate() {
            if let Some(idx) = base.checked_sub(k) {
                let x = ref_norm[idx];
                y_hat += w * x;
                norm_sq += x * x;
            }
        }
        let step = (NLMS_MU * (d - y_hat)) / norm_sq;
        for (k, w) in weights.iter_mut().enumerate() {
            if let Some(idx) = base.checked_sub(k) {
                *w = (*w + step * ref_norm[idx]).clamp(-2.5, 2.5);
            }
        }
    }
}

fn decode_norm_samples(pcm: &[u8]) -> Vec<f32> {
    pcm.as_chunks::<2>()
        .0
        .iter()
        .map(|p| f32::from(i16::from_le_bytes(*p)) / 32768.0)
        .collect()
}

fn encode_norm_samples(samples: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        let v = (s * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

fn slice_rms_s16(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = f64::from(s) * 32768.0;
            v * v
        })
        .sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}
