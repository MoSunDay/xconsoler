//! Cross-thread signals and worker-to-runtime event types for OpenCoder
//! full-duplex voice-control mode.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;

/// One captured spoken utterance handed from capture thread to ASR thread.
#[derive(Debug, Clone)]
pub struct Utterance {
    pub gen: u64,
    pub pcm: Vec<u8>,
}

/// One incremental spoken sentence handed from exec to TTS.
#[derive(Debug, Clone)]
pub struct TtsJob {
    pub gen: u64,
    pub epoch: u64,
    pub text: String,
}

/// Worker-to-runtime messages drained by [`super::poll`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OcEvent {
    AecReady(String),
    Speaking(bool),
    LiveTranscript(String),
    QueuedChanged(u32),
    Transcribing {
        queued: u32,
    },
    Running {
        turn: u32,
        command: String,
        queued: u32,
    },
    Steering {
        command: String,
    },
    RunProgress(String),
    RunOutput(String),
    TtsSpeaking {
        active: bool,
        text: String,
    },
    BargeIn {
        count: u32,
    },
    TurnDone {
        turn: u32,
        session_id: String,
        command: String,
        reply: String,
    },
    TurnCancelled,
    TurnError {
        turn: u32,
        command: String,
        error: String,
    },
    IdleListening,
    FatalError(String),
}

/// Lock-free cross-thread control flags shared by capture, ASR, exec, and TTS.
pub struct OcSignals {
    exited: AtomicBool,
    turn_gen: AtomicU64,
    steer_seq: AtomicU64,
    running: AtomicBool,
    flush_requested: AtomicBool,
    queued: AtomicU32,
    tts_epoch: AtomicU64,
    tts_playing: AtomicBool,
    tts_ducked: AtomicBool,
    barge_in_count: AtomicU32,
    audio_level: AtomicU64,
    playback_target: Mutex<Option<String>>,
}

/// Initializes a fresh signal bundle for one `Ctrl+K` OpenCoder session.
pub fn new_signals() -> OcSignals {
    OcSignals {
        exited: AtomicBool::new(false),
        turn_gen: AtomicU64::new(0),
        steer_seq: AtomicU64::new(0),
        running: AtomicBool::new(false),
        flush_requested: AtomicBool::new(false),
        queued: AtomicU32::new(0),
        tts_epoch: AtomicU64::new(0),
        tts_playing: AtomicBool::new(false),
        tts_ducked: AtomicBool::new(false),
        barge_in_count: AtomicU32::new(0),
        audio_level: AtomicU64::new(0),
        playback_target: Mutex::new(None),
    }
}

pub fn request_exit(s: &OcSignals) {
    s.exited.store(true, Ordering::Release);
    s.tts_ducked.store(false, Ordering::Release);
    s.tts_playing.store(false, Ordering::Release);
    s.audio_level.store(0, Ordering::Relaxed);
    s.tts_epoch.fetch_add(1, Ordering::AcqRel);
    s.turn_gen.fetch_add(1, Ordering::AcqRel);
}

pub fn is_exited(s: &OcSignals) -> bool {
    s.exited.load(Ordering::Acquire)
}

pub fn cancel_current_turn(s: &OcSignals) -> u64 {
    s.flush_requested.store(false, Ordering::Release);
    s.queued.store(0, Ordering::Release);
    s.tts_ducked.store(false, Ordering::Release);
    s.tts_epoch.fetch_add(1, Ordering::AcqRel);
    s.turn_gen.fetch_add(1, Ordering::AcqRel) + 1
}

pub fn turn_gen(s: &OcSignals) -> u64 {
    s.turn_gen.load(Ordering::Acquire)
}

pub fn set_running(s: &OcSignals, active: bool) {
    s.running.store(active, Ordering::Release);
}

pub fn is_running(s: &OcSignals) -> bool {
    s.running.load(Ordering::Acquire)
}

pub fn request_steer(s: &OcSignals) -> u64 {
    s.tts_ducked.store(false, Ordering::Release);
    s.tts_epoch.fetch_add(1, Ordering::AcqRel);
    s.steer_seq.fetch_add(1, Ordering::AcqRel) + 1
}

pub fn steer_seq(s: &OcSignals) -> u64 {
    s.steer_seq.load(Ordering::Acquire)
}

pub fn request_flush(s: &OcSignals) {
    s.flush_requested.store(true, Ordering::Release);
}

pub fn take_flush(s: &OcSignals) -> bool {
    s.flush_requested.swap(false, Ordering::AcqRel)
}

pub fn inc_queued(s: &OcSignals) -> u32 {
    s.queued.fetch_add(1, Ordering::AcqRel) + 1
}

pub fn dec_queued(s: &OcSignals) -> u32 {
    let mut cur = s.queued.load(Ordering::Acquire);
    while cur > 0 {
        match s
            .queued
            .compare_exchange_weak(cur, cur - 1, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => return cur - 1,
            Err(next) => cur = next,
        }
    }
    0
}

pub fn queued(s: &OcSignals) -> u32 {
    s.queued.load(Ordering::Acquire)
}

pub fn tts_epoch(s: &OcSignals) -> u64 {
    s.tts_epoch.load(Ordering::Acquire)
}

pub fn bump_tts_epoch(s: &OcSignals) -> u64 {
    s.tts_ducked.store(false, Ordering::Release);
    s.tts_epoch.fetch_add(1, Ordering::AcqRel) + 1
}

pub fn set_tts_playing(s: &OcSignals, active: bool) {
    s.tts_playing.store(active, Ordering::Release);
    if !active {
        s.tts_ducked.store(false, Ordering::Release);
    }
}

pub fn is_tts_playing(s: &OcSignals) -> bool {
    s.tts_playing.load(Ordering::Acquire)
}

pub fn set_tts_ducked(s: &OcSignals, ducked: bool) {
    s.tts_ducked.store(ducked, Ordering::Release);
}

pub fn is_tts_ducked(s: &OcSignals) -> bool {
    s.tts_ducked.load(Ordering::Acquire)
}

pub fn request_barge_in(s: &OcSignals) -> u32 {
    s.tts_ducked.store(false, Ordering::Release);
    s.tts_epoch.fetch_add(1, Ordering::AcqRel);
    s.barge_in_count.fetch_add(1, Ordering::AcqRel) + 1
}

pub fn barge_in_count(s: &OcSignals) -> u32 {
    s.barge_in_count.load(Ordering::Acquire)
}

pub fn set_playback_target(s: &OcSignals, target: Option<String>) {
    let mut guard = s.playback_target.lock().unwrap_or_else(|e| e.into_inner());
    *guard = target;
}

pub fn playback_target(s: &OcSignals) -> Option<String> {
    s.playback_target
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

pub fn set_audio_level(s: &OcSignals, packed: u64) {
    s.audio_level.store(packed, Ordering::Relaxed);
}

pub fn audio_level(s: &OcSignals) -> u64 {
    if s.exited.load(Ordering::Acquire) {
        return 0;
    }
    s.audio_level.load(Ordering::Relaxed)
}
