//! Pure-Rust zero-dependency audio pipeline: microphone capture, 4-band level
//! telemetry, VAD segmentation, PipeWire/NLMS dual-layer AEC, multi-engine ASR
//! and streaming TTS, and 20 ms interruptible playback with soft ducking.

pub mod aec;
mod aec_dsp;
mod aec_simd;
pub mod asr;
pub mod asr_hotwords;
pub mod capture;
pub mod capture_wav;
pub mod echo_ref;
pub mod engine;
mod inline_line;
pub mod level;
pub mod pcm_stream;
pub mod pipewire_aec;
pub mod playback;
pub mod sensevoice;
mod sentence_sanitize;
pub mod sentence_split;
pub mod sherpa_hotwords;
pub mod temp_wav;
pub mod tts_engine;
pub mod tts_local;
pub mod tts_local_proc;
pub mod tts_remote;
pub mod vad;
