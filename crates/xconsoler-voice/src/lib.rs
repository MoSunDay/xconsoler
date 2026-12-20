//! Zero-dependency full-duplex OpenCoder voice-control runtime for `xconsoler`.
//!
//! Provides continuous microphone capture, dual-layer AEC (PipeWire WebRTC +
//! pure-Rust adaptive NLMS/DTD), 20 ms VAD, live ASR preview, concurrent multi-engine
//! ASR + OpenCC `t2s` + optional personal lexicon correction, semantic self-echo
//! guard, streaming `opencoder run` with persistent `-s <session_id>` and mid-run
//! preemptive `steer`, dedicated `ior-desktop-ui` OpenCoder Env provisioning,
//! incremental sentence-split streaming TTS + 20 ms interruptible playback with
//! soft ducking & barge-in, and single-instance Unix socket IPC.

pub mod audio;
pub mod config;
pub mod ipc;
pub mod net;
pub mod opencoder;
pub mod t2s;

pub use config::load::load_config;
pub use config::VoiceOpencoderConfig;
pub use ipc::{VoiceIpcCommand, VoiceIpcServer};
pub use opencoder::{
    OpencoderRuntime, STATE_ERROR, STATE_IDLE, STATE_LISTENING, STATE_RUNNING, STATE_SPEAKING,
    STATE_TRANSCRIBING,
};
