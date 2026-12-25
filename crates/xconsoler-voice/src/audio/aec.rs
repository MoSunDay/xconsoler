//! Pure-Rust, zero-dependency Acoustic Echo Cancellation (Fast Block-16 NLMS
//! adaptive filter) and Double-Talk Detector (DTD) for full-duplex voice.
//!
//! Optimized for real-time 20 ms frames:
//! - Zero per-frame internal heap allocations via reusable scratch buffers;
//! - Minimal-window pre-normalized `f32` far-end copy when delay-locked;
//! - Fast 1-lag locked verification & local-window delay tracking (`±12`);
//! - Chronologically ordered `[f32; 48]` taps with 8-wide × 2-tap register-blocked
//!   FIR prediction, Block-16 NLMS updates, and 1-in-16 steady-state refresh.

use super::aec_dsp::{
    adapt_block_nlms_into, build_sq_prefix, corr_decimated4_with_energy,
    corr_with_known_energies, corr_with_known_mic_energy, decode_norm_samples_into,
    decimated_corr_known_a, decimated_energy, encode_norm_samples, predict_nlms_into, FILTER_TAPS,
};
use super::echo_ref::{
    is_echo_active_or_tail, snapshot_echo_ref_f32_into, snapshot_echo_ref_f32_window_into,
    EchoRefBuffer,
};
use super::vad::frame_rms_s16le;

const MAX_DELAY_MS: u32 = 160;
const MIN_FAR_END_RMS: f32 = 120.0;
const DELAY_LOCK_CORR: f32 = 0.35;
const DELAY_KEEP_CORR: f32 = 0.42;
const DELAY_REACQUIRE_CORR: f32 = 0.25;
const LOCAL_WINDOW: usize = 12;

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
    frame_counter: u32,
    residual_noise_floor: f32,
    mic_buf: Vec<f32>,
    ref_buf: Vec<f32>,
    ref_sq_prefix: Vec<f32>,
    frozen_err: Vec<f32>,
    trial_err: Vec<f32>,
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
    let frame_samples = (u64::from(rate) * 20 / 1_000).max(160) as usize;
    let ref_cap = max_delay_samples + frame_samples + FILTER_TAPS + 64;
    AecState {
        config: AecConfig {
            sample_rate: rate,
            ..config
        },
        max_delay_samples,
        weights: [0.0; FILTER_TAPS],
        estimated_delay: 0,
        delay_locked: false,
        frame_counter: 0,
        residual_noise_floor: (config.vad_threshold as f32 * 0.4).clamp(60.0, 1_200.0),
        mic_buf: Vec::with_capacity(frame_samples),
        ref_buf: Vec::with_capacity(ref_cap),
        ref_sq_prefix: Vec::with_capacity(ref_cap + 1),
        frozen_err: Vec::with_capacity(frame_samples),
        trial_err: Vec::with_capacity(frame_samples),
    }
}

pub fn reset_aec(state: &mut AecState) {
    state.weights = [0.0; FILTER_TAPS];
    state.estimated_delay = 0;
    state.delay_locked = false;
    state.frame_counter = 0;
}

pub fn process_frame(
    state: &mut AecState,
    mic_pcm: &[u8],
    echo_ref: &EchoRefBuffer,
) -> AecFrameOutcome {
    let far_active = is_echo_active_or_tail(echo_ref, state.config.echo_tail_ms);
    if !state.config.enabled || !far_active {
        let mic_rms = frame_rms_s16le(mic_pcm);
        return passthrough_outcome(
            mic_pcm,
            far_active,
            mic_rms,
            state.config.vad_threshold as f32,
        );
    }

    let (n, mic_energy) = decode_norm_samples_into(mic_pcm, &mut state.mic_buf);
    if n == 0 {
        return passthrough_outcome(&[], true, 0.0, state.config.vad_threshold as f32);
    }
    let mic_rms = ((mic_energy / n as f32).sqrt()) * 32768.0;

    let full_need = state.max_delay_samples + n + FILTER_TAPS;
    // Fast locked-delay path: copy ONLY the exact `n + FILTER_TAPS` far-end
    // window ending at `estimated_delay` (~368 floats instead of ~780) and
    // verify correlation in O(n/4); fall back to full delay tracking only if
    // lock breaks!
    let mut ref_start_opt: Option<(usize, f32, f32)> = None;
    if state.delay_locked {
        let win_need = n + FILTER_TAPS;
        let total_avail = snapshot_echo_ref_f32_window_into(
            echo_ref,
            state.estimated_delay,
            win_need,
            &mut state.ref_buf,
        );
        if total_avail >= state.estimated_delay + n && state.ref_buf.len() >= n {
            let rs = state.ref_buf.len() - n;
            let (c0, eb0) =
                corr_decimated4_with_energy(&state.mic_buf[..n], &state.ref_buf[rs..]);
            if c0 >= DELAY_KEEP_CORR {
                ref_start_opt = Some((rs, c0, eb0));
            }
        }
    }

    let (ref_start, corr, far_end_energy) = if let Some(fast) = ref_start_opt {
        fast
    } else {
        let locked_need = if state.delay_locked {
            (state.estimated_delay + LOCAL_WINDOW + n + FILTER_TAPS).min(full_need)
        } else {
            full_need
        };
        snapshot_echo_ref_f32_into(echo_ref, locked_need, &mut state.ref_buf);
        if state.ref_buf.len() < n {
            return passthrough_outcome(mic_pcm, true, mic_rms, effective_near_threshold(state));
        }

        let (best_lag, best_corr, ref_energy_at_lag) =
            track_delay(state, echo_ref, n, mic_energy, full_need);

        if best_corr >= DELAY_LOCK_CORR || !state.delay_locked {
            if state.delay_locked && state.estimated_delay.abs_diff(best_lag) > 12 {
                state.weights = [0.0; FILTER_TAPS];
            }
            state.estimated_delay = best_lag;
            state.delay_locked = best_corr >= DELAY_LOCK_CORR;
        }

        let ref_len = state.ref_buf.len();
        let max_lag = ref_len.saturating_sub(n).min(state.max_delay_samples);
        let lag = state.estimated_delay.min(max_lag);
        let ref_end = ref_len - lag;
        let rs = ref_end - n;
        let (c, fe) = if lag == best_lag {
            (best_corr, ref_energy_at_lag)
        } else {
            corr_with_known_mic_energy(
                &state.mic_buf[..n],
                &state.ref_buf[rs..ref_end],
                mic_energy,
            )
        };
        (rs, c, fe)
    };
    let far_end_rms = ((far_end_energy / n as f32).sqrt()) * 32768.0;
    if far_end_rms < MIN_FAR_END_RMS {
        return passthrough_outcome(mic_pcm, true, mic_rms, effective_near_threshold(state));
    }

    let frozen_rms = predict_nlms_into(
        &state.weights,
        &state.mic_buf[..n],
        &state.ref_buf,
        ref_start,
        &mut state.frozen_err,
    );

    let near_thresh = effective_near_threshold(state);
    state.frame_counter = state.frame_counter.wrapping_add(1);

    // Steady-state fast path: when the current weights already collapse echo
    // deeply, skip trial adaptation on 31 out of 32 frames (refreshing weights
    // every 640 ms to track slow room-impulse drift).
    let frozen_ratio = frozen_rms / (mic_rms + 1.0);
    let already_converged = corr >= 0.45
        && frozen_rms < near_thresh * 0.6
        && frozen_ratio < 0.25
        && (state.frame_counter & 31) != 0;

    if already_converged {
        state.residual_noise_floor =
            state.residual_noise_floor * 0.90 + frozen_rms.clamp(40.0, 2_000.0) * 0.10;
        let cleaned_pcm = encode_norm_samples(&state.frozen_err, 0.10);
        return AecFrameOutcome {
            cleaned_pcm,
            far_end_active: true,
            mic_rms,
            far_end_rms,
            residual_rms: frozen_rms,
            echo_correlation: corr,
            near_end_speech_likely: false,
        };
    }

    let mut trial_weights = state.weights;
    let trial_rms = adapt_block_nlms_into(
        &mut trial_weights,
        &state.mic_buf[..n],
        &state.ref_buf,
        ref_start,
        &mut state.trial_err,
    );

    let (use_trial, residual_rms) = if trial_rms < frozen_rms {
        (true, trial_rms)
    } else {
        (false, frozen_rms)
    };

    let residual_ratio = residual_rms / (mic_rms + 1.0);
    let trial_ratio = trial_rms / (mic_rms + 1.0);
    let strong_echo_collapse =
        (trial_ratio < 0.32 && corr >= 0.45) || (corr >= 0.65 && trial_rms < frozen_rms * 0.85);
    let near_end_speech_likely = !strong_echo_collapse
        && residual_rms >= near_thresh
        && (residual_ratio >= 0.38 || corr < 0.55 || state.config.hardware_aec);

    let cleaned_pcm = if near_end_speech_likely {
        encode_norm_samples(&state.frozen_err, 1.0)
    } else {
        state.weights = trial_weights;
        state.residual_noise_floor =
            state.residual_noise_floor * 0.90 + trial_rms.clamp(40.0, 2_000.0) * 0.10;
        let atten = if corr >= 0.45 { 0.10 } else { 0.28 };
        let src = if use_trial {
            &state.trial_err
        } else {
            &state.frozen_err
        };
        encode_norm_samples(src, atten)
    };

    AecFrameOutcome {
        cleaned_pcm,
        far_end_active: true,
        mic_rms,
        far_end_rms,
        residual_rms,
        echo_correlation: corr,
        near_end_speech_likely,
    }
}

fn track_delay(
    state: &mut AecState,
    echo_ref: &EchoRefBuffer,
    n: usize,
    mic_energy: f32,
    full_need: usize,
) -> (usize, f32, f32) {
    let mut ref_len = state.ref_buf.len();
    let mut max_lag = ref_len.saturating_sub(n).min(state.max_delay_samples);
    if max_lag == 0 {
        let (c, eb) = corr_with_known_mic_energy(
            &state.mic_buf[..n],
            &state.ref_buf[ref_len - n..],
            mic_energy,
        );
        return (0, c, eb);
    }

    if state.delay_locked {
        let cur = state.estimated_delay.min(max_lag);
        let end = ref_len - cur;
        let (c0, eb0) =
            corr_decimated4_with_energy(&state.mic_buf[..n], &state.ref_buf[end - n..end]);
        if c0 >= DELAY_KEEP_CORR {
            return (cur, c0, eb0);
        }
        let lo = cur.saturating_sub(LOCAL_WINDOW);
        let hi = (cur + LOCAL_WINDOW).min(max_lag);
        let mut best_lag = cur;
        let mut best_corr = c0;
        let mut best_eb = eb0;
        for cand in lo..=hi {
            if cand == cur {
                continue;
            }
            let ce = ref_len - cand;
            let (c, eb) = corr_with_known_mic_energy(
                &state.mic_buf[..n],
                &state.ref_buf[ce - n..ce],
                mic_energy,
            );
            if c > best_corr {
                best_corr = c;
                best_lag = cand;
                best_eb = eb;
            }
        }
        if best_corr >= DELAY_REACQUIRE_CORR {
            return (best_lag, best_corr, best_eb);
        }
        if ref_len < full_need {
            snapshot_echo_ref_f32_into(echo_ref, full_need, &mut state.ref_buf);
            ref_len = state.ref_buf.len();
            max_lag = ref_len.saturating_sub(n).min(state.max_delay_samples);
        }
    }

    build_sq_prefix(&state.ref_buf, &mut state.ref_sq_prefix);
    let prefix = &state.ref_sq_prefix;
    let mic = &state.mic_buf[..n];
    let mic_e4 = decimated_energy(mic, 4);
    let mut best_lag = 0usize;
    let mut best_corr = -1.0f32;
    let mut lag = 0usize;
    while lag <= max_lag {
        let end = ref_len - lag;
        let c = decimated_corr_known_a(mic, &state.ref_buf[end - n..end], mic_e4, 4);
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
    let mut fine_eb = 0.0f32;
    for cand in lo..=hi {
        let end = ref_len - cand;
        let start = end - n;
        let eb = (prefix[end] - prefix[start]).max(0.0);
        let c = corr_with_known_energies(mic, &state.ref_buf[start..end], mic_energy, eb);
        if c > fine_corr {
            fine_corr = c;
            fine_lag = cand;
            fine_eb = eb;
        }
    }
    (fine_lag, fine_corr.max(0.0), fine_eb)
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
