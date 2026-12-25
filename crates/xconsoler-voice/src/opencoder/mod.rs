//! Continuous OpenCoder CLI full-duplex voice-control runtime (`Ctrl+K`).
//!
//! Spawns a hands-free full-duplex voice session bound to one persistent
//! OpenCoder CLI session (`-s <session_id>`):
//! - Continuous mic capture + dual-layer AEC (PipeWire WebRTC + software NLMS)
//!   + VAD segmentation + live ASR preview (`xc-oc-capture`);
//! - Concurrent final ASR + personal lexicon correction + echo-text guard
//!   (`xc-oc-asr`);
//! - Streaming `opencoder run` execution + preemptive `steer` (`xc-oc-exec`);
//! - Incremental sentence-chunked TTS synthesis + 20 ms interruptible playback
//!   with soft ducking and sub-20 ms human barge-in (`xc-oc-tts`).

pub mod asr_stage;
pub mod capture_duplex;
pub mod capture_loop;
pub mod desktop_ctx;
pub mod desktop_prompt;
pub mod echo_guard;
pub mod exec_loop;
pub mod live_preview;
pub mod notify;
pub mod oc_env;
pub mod oc_env_doc;
pub mod parse;
pub mod runner;
pub mod settings;
pub mod signals;
pub mod state;
pub mod tts_stage;

use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use crate::audio::echo_ref::{self, EchoRefBuffer};
use crate::audio::pcm_stream::{self, PcmFeed, PcmReader};

pub use settings::{OpencoderSettings, VoiceSettings};
pub use signals::{OcEvent, OcSignals};

/// OpenCoder session phase codes.
pub const STATE_IDLE: u32 = 0;
pub const STATE_LISTENING: u32 = 1;
pub const STATE_TRANSCRIBING: u32 = 2;
pub const STATE_RUNNING: u32 = 3;
pub const STATE_ERROR: u32 = 4;
pub const STATE_SPEAKING: u32 = 5;

/// Live OpenCoder voice-control runtime.
pub struct OpencoderRuntime {
    pub settings: OpencoderSettings,
    pub voice: VoiceSettings,
    pub view: state::OcView,
    signals: Option<Arc<OcSignals>>,
    rx: Option<Receiver<OcEvent>>,
    capture_handle: Option<JoinHandle<()>>,
    exec_handle: Option<JoinHandle<()>>,
    zombies: Vec<JoinHandle<()>>,
    host_capture_enabled: bool,
    pcm_feed: Mutex<Option<PcmFeed>>,
    echo_ref: Option<Arc<EchoRefBuffer>>,
}

/// Initializes an idle [`OpencoderRuntime`] with frozen settings.
pub fn new_runtime(settings: OpencoderSettings, voice: VoiceSettings) -> OpencoderRuntime {
    OpencoderRuntime {
        settings,
        voice,
        view: state::new_view(),
        signals: None,
        rx: None,
        capture_handle: None,
        exec_handle: None,
        zombies: Vec::new(),
        host_capture_enabled: false,
        pcm_feed: Mutex::new(None),
        echo_ref: None,
    }
}

pub fn phase(runtime: &OpencoderRuntime) -> u32 { runtime.view.phase }
pub fn is_session_open(runtime: &OpencoderRuntime) -> bool { runtime.view.session_open }
pub fn is_speaking(runtime: &OpencoderRuntime) -> bool { runtime.view.speaking }
pub fn is_tts_playing(runtime: &OpencoderRuntime) -> bool { runtime.view.tts_playing }
pub fn turn_count(runtime: &OpencoderRuntime) -> u32 { runtime.view.turn_count }
pub fn queued_count(runtime: &OpencoderRuntime) -> u32 { runtime.view.queued_count }
pub fn barge_in_count(runtime: &OpencoderRuntime) -> u32 { runtime.view.barge_in_count }
pub fn session_id(runtime: &OpencoderRuntime) -> &str { &runtime.view.session_id }
pub fn live_transcript(runtime: &OpencoderRuntime) -> &str { &runtime.view.live_transcript }
pub fn command_text(runtime: &OpencoderRuntime) -> &str { &runtime.view.command }
pub fn output_text(runtime: &OpencoderRuntime) -> &str { state::output_text(&runtime.view) }
pub fn tts_text(runtime: &OpencoderRuntime) -> &str { &runtime.view.tts_text }
pub fn aec_mode(runtime: &OpencoderRuntime) -> &str { &runtime.view.aec_mode }
pub fn last_error(runtime: &OpencoderRuntime) -> &str { &runtime.view.last_error }

pub fn is_duplex_enabled(runtime: &OpencoderRuntime) -> bool {
    if runtime.view.session_open {
        runtime.view.duplex_enabled
    } else {
        settings::duplex_active(&runtime.settings)
    }
}

/// Lock-free packed audio energy telemetry for the active OpenCoder session:
/// returns live TTS playback envelope while speaking aloud without barge-in,
/// otherwise live microphone energy (`0` when idle).
pub fn audio_level_packed(runtime: &OpencoderRuntime) -> u64 {
    if runtime.view.phase == STATE_IDLE {
        return 0;
    }
    if runtime.view.tts_playing && !runtime.view.speaking {
        if let Some(ref echo) = runtime.echo_ref {
            let tts = echo_ref::echo_ref_level_packed(echo);
            if tts != 0 {
                return tts;
            }
        }
    }
    runtime
        .signals
        .as_ref()
        .map_or(0, |s| signals::audio_level(s))
}

/// Formats a compact JSON status report for `--opencoder-status`.
pub fn status_json(runtime: &OpencoderRuntime) -> String {
    state::format_status_json(&runtime.view, is_duplex_enabled(runtime))
}

/// Enables/disables native host PCM capture (e.g. macOS `AVAudioEngine`).
pub fn set_host_capture(runtime: &mut OpencoderRuntime, enabled: bool) {
    runtime.host_capture_enabled = enabled;
}

pub fn uses_host_capture(runtime: &OpencoderRuntime) -> bool {
    runtime.host_capture_enabled && runtime.voice.capture_command.trim() == "auto"
}

pub fn push_pcm(runtime: &OpencoderRuntime, bytes: &[u8]) -> bool {
    let guard = runtime.pcm_feed.lock().unwrap_or_else(|e| e.into_inner());
    match guard.as_ref() {
        Some(feed) => pcm_stream::push(feed, bytes),
        None => false,
    }
}

pub fn host_capture_eof(runtime: &OpencoderRuntime, error: Option<&str>) {
    let mut guard = runtime.pcm_feed.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(feed) = guard.take() {
        match error {
            Some(msg) if !msg.is_empty() => pcm_stream::fail(&feed, msg.to_string()),
            _ => pcm_stream::close(&feed),
        }
    }
}

/// Starts a fresh continuous OpenCoder voice session.
pub fn start(runtime: &mut OpencoderRuntime) -> u32 {
    if runtime.view.session_open {
        return runtime.view.phase;
    }
    if runtime.view.phase == STATE_ERROR {
        state::clear_view(&mut runtime.view);
        runtime.view.phase = STATE_IDLE;
    }
    if let Err(msg) = settings::preflight_check(&runtime.settings, &runtime.voice) {
        note_fatal_error(runtime, &msg);
        return runtime.view.phase;
    }

    reap_finished(runtime);
    stash_old_handles(runtime);
    close_pcm_feed(runtime);
    // Synchronize teardown of any previous stopped session's threads before
    // opening a new recorder / PipeWire AEC module so rapid stop->start cannot
    // race two capture pipelines on the same microphone device.
    for h in runtime.zombies.drain(..) {
        let _ = h.join();
    }
    state::clear_view(&mut runtime.view);

    let signals = Arc::new(signals::new_signals());
    let shared_echo_ref = Arc::new(echo_ref::new_echo_ref(runtime.voice.sample_rate));
    let (event_tx, event_rx) = mpsc::channel();
    let (utt_tx, utt_rx) = mpsc::channel();
    let host_reader = uses_host_capture(runtime).then(|| open_pcm_reader(&runtime.pcm_feed));

    let cap_handle = {
        let (oc, voice, sig, ev, echo) = (
            runtime.settings.clone(),
            runtime.voice.clone(),
            Arc::clone(&signals),
            event_tx.clone(),
            Arc::clone(&shared_echo_ref),
        );
        match std::thread::Builder::new()
            .name("xc-oc-capture".to_string())
            .spawn(move || capture_loop::run(&oc, &voice, &sig, &ev, utt_tx, host_reader, echo))
        {
            Ok(h) => h,
            Err(err) => {
                close_pcm_feed(runtime);
                note_fatal_error(runtime, &format!("opencoder capture spawn: {err}"));
                return runtime.view.phase;
            }
        }
    };

    let exec_handle = {
        let (oc, voice, sig, echo) = (
            runtime.settings.clone(),
            runtime.voice.clone(),
            Arc::clone(&signals),
            Arc::clone(&shared_echo_ref),
        );
        match std::thread::Builder::new()
            .name("xc-oc-exec".to_string())
            .spawn(move || exec_loop::run(&oc, &voice, &sig, &event_tx, utt_rx, echo))
        {
            Ok(h) => h,
            Err(err) => {
                signals::request_exit(&signals);
                close_pcm_feed(runtime);
                runtime.zombies.push(cap_handle);
                note_fatal_error(runtime, &format!("opencoder executor spawn: {err}"));
                return runtime.view.phase;
            }
        }
    };

    let duplex_on = settings::duplex_active(&runtime.settings);
    runtime.signals = Some(signals);
    runtime.rx = Some(event_rx);
    runtime.capture_handle = Some(cap_handle);
    runtime.exec_handle = Some(exec_handle);
    runtime.echo_ref = Some(shared_echo_ref);
    runtime.view.session_open = true;
    runtime.view.duplex_enabled = duplex_on;
    runtime.view.phase = STATE_LISTENING;

    let (title, body) = if duplex_on {
        (
            "OpenCoder 语音全双工已开启",
            "直接说话即可对话，播报时开口随时打断，再按 Ctrl+K 退出",
        )
    } else {
        (
            "OpenCoder 语音控制已开启",
            "直接说话即可执行，停顿自动提交，再按 Ctrl+K 退出",
        )
    };
    notify::send(runtime.settings.notify, title, body, 3_500, false);
    runtime.view.phase
}

/// Stops capture, kills any running `opencoder` / TTS task, clears context,
/// and returns to `STATE_IDLE`.
pub fn stop(runtime: &mut OpencoderRuntime) -> u32 {
    let was_open = runtime.view.session_open;
    if let Some(sig) = &runtime.signals {
        signals::request_exit(sig);
    }
    close_pcm_feed(runtime);
    stash_old_handles(runtime);
    runtime.rx = None;
    runtime.signals = None;
    runtime.echo_ref = None;
    runtime.view.session_open = false;
    state::clear_view(&mut runtime.view);
    runtime.view.phase = STATE_IDLE;
    if was_open {
        notify::send(
            runtime.settings.notify,
            "OpenCoder 语音控制已退出",
            "会话上下文已清理",
            2_500,
            false,
        );
    }
    STATE_IDLE
}

/// Cancels only the active utterance, TTS playback, or running `opencoder` turn
/// while preserving the `Ctrl+K` session & `session_id`.
pub fn cancel_turn(runtime: &mut OpencoderRuntime) -> bool {
    if runtime.view.phase == STATE_IDLE {
        return false;
    }
    if !runtime.view.session_open {
        state::clear_view(&mut runtime.view);
        runtime.view.phase = STATE_IDLE;
        return true;
    }
    if let Some(sig) = &runtime.signals {
        signals::cancel_current_turn(sig);
    }
    state::reset_turn_view(&mut runtime.view);
    true
}

/// Immediately flushes active speech to ASR + OpenCoder (`Enter`).
pub fn flush_utterance(runtime: &mut OpencoderRuntime) -> bool {
    if !runtime.view.session_open || !runtime.view.speaking {
        return false;
    }
    if let Some(sig) = &runtime.signals {
        signals::request_flush(sig);
        return true;
    }
    false
}

/// Drains worker events into display state. Returns `true` when UI changed.
pub fn poll(runtime: &mut OpencoderRuntime) -> bool {
    reap_finished(runtime);
    let mut changed = false;
    while let Some(rx) = runtime.rx.as_ref() {
        match rx.try_recv() {
            Ok(OcEvent::FatalError(err)) => {
                stop_as_fatal(runtime, &err);
                changed = true;
                break;
            }
            Ok(ev) => {
                changed |= state::apply_event(&mut runtime.view, ev);
            }
            Err(mpsc::TryRecvError::Empty) => break,
            Err(mpsc::TryRecvError::Disconnected) => {
                if runtime.view.session_open {
                    stop_as_fatal(runtime, "opencoder worker exited unexpectedly");
                    changed = true;
                }
                break;
            }
        }
    }
    changed
}

fn stop_as_fatal(runtime: &mut OpencoderRuntime, msg: &str) {
    if let Some(sig) = &runtime.signals {
        signals::request_exit(sig);
    }
    close_pcm_feed(runtime);
    stash_old_handles(runtime);
    runtime.rx = None;
    runtime.signals = None;
    runtime.echo_ref = None;
    note_fatal_error(runtime, msg);
}

fn note_fatal_error(runtime: &mut OpencoderRuntime, msg: &str) {
    eprintln!("xconsoler-voice: opencoder: {msg}");
    notify::send(
        runtime.settings.notify,
        "OpenCoder 启动失败",
        msg,
        5_000,
        true,
    );
    state::mark_fatal_error(&mut runtime.view, msg);
}

fn stash_old_handles(runtime: &mut OpencoderRuntime) {
    if let Some(h) = runtime.capture_handle.take() {
        runtime.zombies.push(h);
    }
    if let Some(h) = runtime.exec_handle.take() {
        runtime.zombies.push(h);
    }
}

fn reap_finished(runtime: &mut OpencoderRuntime) {
    runtime.zombies.retain(|h| !h.is_finished());
}

fn open_pcm_reader(slot: &Mutex<Option<PcmFeed>>) -> PcmReader {
    let (feed, reader) = pcm_stream::channel();
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(prev) = guard.replace(feed) {
        pcm_stream::close(&prev);
    }
    reader
}

fn close_pcm_feed(runtime: &OpencoderRuntime) {
    let mut guard = runtime.pcm_feed.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(feed) = guard.take() {
        pcm_stream::close(&feed);
    }
}

impl Drop for OpencoderRuntime {
    fn drop(&mut self) {
        if let Some(sig) = &self.signals {
            signals::request_exit(sig);
        }
        close_pcm_feed(self);
        stash_old_handles(self);
        for h in self.zombies.drain(..) {
            let _ = h.join();
        }
    }
}
