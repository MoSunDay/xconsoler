//! Zero-dependency energy-based Voice Activity Detector (VAD) and utterance
//! segmenter over raw s16le mono PCM streams.

use std::collections::VecDeque;

/// Fixed analysis frame duration in milliseconds.
pub const FRAME_MS: u32 = 20;
const PREROLL_FRAMES: usize = 15;
const ONSET_FRAMES: u32 = 2;
const KEEP_TAIL_SILENCE_FRAMES: usize = 13;
const NOISE_EMA_ALPHA: f32 = 0.05;
const NOISE_FLOOR_MIN: f32 = 50.0;
const NOISE_FLOOR_MAX: f32 = 3_500.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VadConfig {
    pub sample_rate: u32,
    pub silence_ms: u32,
    pub min_speech_ms: u32,
    pub max_utterance_ms: u32,
    pub threshold: u32,
}

impl Default for VadConfig {
    fn default() -> Self {
        VadConfig {
            sample_rate: 16_000,
            silence_ms: 1_500,
            min_speech_ms: 300,
            max_utterance_ms: 30_000,
            threshold: 450,
        }
    }
}

#[derive(Debug, Clone)]
pub struct VadState {
    config: VadConfig,
    frame_bytes: usize,
    max_utterance_bytes: usize,
    pending: Vec<u8>,
    preroll: VecDeque<Vec<u8>>,
    utterance: Vec<u8>,
    noise_floor: f32,
    in_speech: bool,
    onset_frames: u32,
    speech_ms: u32,
    trailing_silence_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VadStep {
    pub utterances: Vec<Vec<u8>>,
    pub speaking: bool,
    pub speech_pcm_len: usize,
}

pub fn new(config: VadConfig) -> VadState {
    let rate = config.sample_rate.max(8_000);
    let samples_per_frame = (u64::from(rate) * u64::from(FRAME_MS) / 1_000).max(1) as usize;
    let frame_bytes = samples_per_frame * 2;
    let max_bytes =
        (u64::from(rate) * 2 * u64::from(config.max_utterance_ms.max(1_000)) / 1_000) as usize & !1;
    let init_noise = (config.threshold as f32 * 0.5).clamp(NOISE_FLOOR_MIN, 1_500.0);
    VadState {
        config: VadConfig {
            sample_rate: rate,
            ..config
        },
        frame_bytes,
        max_utterance_bytes: max_bytes.max(frame_bytes),
        pending: Vec::with_capacity(frame_bytes * 2),
        preroll: VecDeque::with_capacity(PREROLL_FRAMES + 1),
        utterance: Vec::new(),
        noise_floor: init_noise,
        in_speech: false,
        onset_frames: 0,
        speech_ms: 0,
        trailing_silence_ms: 0,
    }
}

/// Computes the RMS amplitude (`0.0..=32768.0`) of an s16le mono PCM slice.
pub fn frame_rms_s16le(frame: &[u8]) -> f32 {
    let pairs = frame.as_chunks::<2>().0;
    if pairs.is_empty() {
        return 0.0;
    }
    let mut sum_sq = 0.0f64;
    for pair in pairs {
        let sample = i16::from_le_bytes(*pair) as f64;
        sum_sq += sample * sample;
    }
    (sum_sq / pairs.len() as f64).sqrt() as f32
}

pub fn push_pcm(state: &mut VadState, pcm: &[u8]) -> VadStep {
    state.pending.extend_from_slice(pcm);
    let mut utterances = Vec::new();
    let frame_bytes = state.frame_bytes;
    let mut consumed = 0usize;
    while state.pending.len().saturating_sub(consumed) >= frame_bytes {
        let frame = state.pending[consumed..consumed + frame_bytes].to_vec();
        consumed += frame_bytes;
        if let Some(done) = process_frame(state, &frame) {
            utterances.push(done);
        }
    }
    if consumed > 0 {
        state.pending.drain(..consumed);
    }
    VadStep {
        utterances,
        speaking: state.in_speech,
        speech_pcm_len: state.utterance.len(),
    }
}

pub fn flush(state: &mut VadState, require_min_speech: bool) -> Option<Vec<u8>> {
    if !state.in_speech || state.utterance.is_empty() {
        discard(state);
        return None;
    }
    let enough = !require_min_speech || state.speech_ms >= state.config.min_speech_ms;
    let out = enough.then(|| take_trimmed_utterance(state));
    reset_utterance(state);
    out
}

pub fn discard(state: &mut VadState) {
    reset_utterance(state);
    state.preroll.clear();
}

pub fn current_speech(state: &VadState) -> &[u8] {
    if state.in_speech {
        &state.utterance
    } else {
        &[]
    }
}

pub fn is_speaking(state: &VadState) -> bool {
    state.in_speech
}

fn process_frame(state: &mut VadState, frame: &[u8]) -> Option<Vec<u8>> {
    let rms = frame_rms_s16le(frame);
    let start_thresh = (state.config.threshold as f32).max(state.noise_floor * 2.5);
    let keep_thresh = (state.config.threshold as f32 * 0.65).max(state.noise_floor * 1.7);

    if !state.in_speech {
        if rms >= start_thresh {
            state.onset_frames = state.onset_frames.saturating_add(1);
            if state.onset_frames >= ONSET_FRAMES {
                state.in_speech = true;
                state.speech_ms = state.onset_frames.saturating_mul(FRAME_MS);
                state.trailing_silence_ms = 0;
                state.utterance.clear();
                for pre in state.preroll.drain(..) {
                    state.utterance.extend_from_slice(&pre);
                }
                state.utterance.extend_from_slice(frame);
                return None;
            }
            push_preroll(&mut state.preroll, frame);
            return None;
        }
        state.onset_frames = 0;
        let target = rms.clamp(NOISE_FLOOR_MIN, NOISE_FLOOR_MAX);
        state.noise_floor = state.noise_floor * (1.0 - NOISE_EMA_ALPHA) + target * NOISE_EMA_ALPHA;
        push_preroll(&mut state.preroll, frame);
        return None;
    }

    state.utterance.extend_from_slice(frame);
    if rms >= keep_thresh {
        state.speech_ms = state.speech_ms.saturating_add(FRAME_MS);
        state.trailing_silence_ms = 0;
    } else {
        state.trailing_silence_ms = state.trailing_silence_ms.saturating_add(FRAME_MS);
    }

    if state.utterance.len() >= state.max_utterance_bytes
        || state.trailing_silence_ms >= state.config.silence_ms
    {
        let out =
            (state.speech_ms >= state.config.min_speech_ms).then(|| take_trimmed_utterance(state));
        reset_utterance(state);
        return out;
    }
    None
}

fn push_preroll(preroll: &mut VecDeque<Vec<u8>>, frame: &[u8]) {
    if preroll.len() >= PREROLL_FRAMES {
        preroll.pop_front();
    }
    preroll.push_back(frame.to_vec());
}

fn take_trimmed_utterance(state: &mut VadState) -> Vec<u8> {
    let mut pcm = std::mem::take(&mut state.utterance);
    let trailing_frames = (state.trailing_silence_ms / FRAME_MS) as usize;
    if trailing_frames > KEEP_TAIL_SILENCE_FRAMES {
        let drop_bytes = (trailing_frames - KEEP_TAIL_SILENCE_FRAMES) * state.frame_bytes;
        let keep = pcm.len().saturating_sub(drop_bytes) & !1;
        pcm.truncate(keep);
    }
    pcm
}

fn reset_utterance(state: &mut VadState) {
    state.in_speech = false;
    state.onset_frames = 0;
    state.speech_ms = 0;
    state.trailing_silence_ms = 0;
    state.utterance.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm_constant(sample_rate: u32, duration_ms: u32, amplitude: i16) -> Vec<u8> {
        let count = (u64::from(sample_rate) * u64::from(duration_ms) / 1_000) as usize;
        let mut out = Vec::with_capacity(count * 2);
        for i in 0..count {
            let val = if i % 2 == 0 { amplitude } else { -amplitude };
            out.extend_from_slice(&val.to_le_bytes());
        }
        out
    }

    #[test]
    fn segments_utterances_and_supports_flush_and_discard() {
        let mut vad = new(VadConfig {
            sample_rate: 16_000,
            silence_ms: 400,
            min_speech_ms: 200,
            max_utterance_ms: 10_000,
            threshold: 400,
        });
        let s1 = push_pcm(&mut vad, &pcm_constant(16_000, 300, 3_000));
        assert!(s1.speaking && s1.utterances.is_empty());
        let s2 = push_pcm(&mut vad, &pcm_constant(16_000, 500, 20));
        assert!(!s2.speaking && s2.utterances.len() == 1);

        let _ = push_pcm(&mut vad, &pcm_constant(16_000, 160, 2_500));
        assert!(flush(&mut vad, false).is_some());
        let _ = push_pcm(&mut vad, &pcm_constant(16_000, 300, 2_500));
        discard(&mut vad);
        assert!(!is_speaking(&vad));
    }
}
