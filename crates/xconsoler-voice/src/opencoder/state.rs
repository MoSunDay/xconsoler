//! Display state and pure event-transition reducers for [`super::OpencoderRuntime`].

use super::signals::OcEvent;
use super::{
    STATE_ERROR, STATE_IDLE, STATE_LISTENING, STATE_RUNNING, STATE_SPEAKING, STATE_TRANSCRIBING,
};

/// Plain display snapshot owned by [`super::OpencoderRuntime`].
#[derive(Debug, Clone, Default)]
pub struct OcView {
    pub phase: u32,
    pub session_open: bool,
    pub speaking: bool,
    pub duplex_enabled: bool,
    pub tts_playing: bool,
    pub turn_count: u32,
    pub queued_count: u32,
    pub barge_in_count: u32,
    pub session_id: String,
    pub live_transcript: String,
    pub command: String,
    pub output: String,
    pub progress: String,
    pub tts_text: String,
    pub aec_mode: String,
    pub last_error: String,
}

pub fn new_view() -> OcView {
    OcView {
        phase: STATE_IDLE,
        ..OcView::default()
    }
}

pub fn clear_view(view: &mut OcView) {
    view.speaking = false;
    view.duplex_enabled = false;
    view.tts_playing = false;
    view.turn_count = 0;
    view.queued_count = 0;
    view.barge_in_count = 0;
    view.session_id.clear();
    view.live_transcript.clear();
    view.command.clear();
    view.output.clear();
    view.progress.clear();
    view.tts_text.clear();
    view.aec_mode.clear();
    view.last_error.clear();
}

/// Applies one non-fatal worker event to `view`; returns `true` if UI changed.
pub fn apply_event(view: &mut OcView, ev: OcEvent) -> bool {
    match ev {
        OcEvent::AecReady(mode) => {
            view.aec_mode = mode;
            true
        }
        OcEvent::Speaking(flag) => {
            let prev = view.speaking;
            view.speaking = flag;
            if flag {
                view.live_transcript.clear();
                if view.phase == STATE_ERROR && view.session_open {
                    view.last_error.clear();
                    view.phase = STATE_LISTENING;
                }
            }
            prev != flag || flag
        }
        OcEvent::LiveTranscript(text) => {
            view.live_transcript = text;
            true
        }
        OcEvent::QueuedChanged(n) => {
            let prev = view.queued_count;
            view.queued_count = n;
            prev != n
        }
        OcEvent::Transcribing { queued } => {
            view.queued_count = queued;
            view.last_error.clear();
            view.phase = STATE_TRANSCRIBING;
            true
        }
        OcEvent::Running {
            turn,
            command,
            queued,
        } => {
            view.turn_count = turn;
            view.queued_count = queued;
            view.command = command;
            view.live_transcript.clear();
            view.output.clear();
            view.progress.clear();
            view.tts_text.clear();
            view.tts_playing = false;
            view.last_error.clear();
            view.phase = STATE_RUNNING;
            true
        }
        OcEvent::Steering { command } => {
            view.output.clear();
            view.tts_text.clear();
            view.tts_playing = false;
            view.progress = format!("强制补充(steer)：{command}");
            view.last_error.clear();
            view.phase = STATE_RUNNING;
            true
        }
        OcEvent::RunProgress(prog) => {
            view.progress = prog;
            true
        }
        OcEvent::RunOutput(text) => {
            view.output = text;
            true
        }
        OcEvent::TtsSpeaking { active, text } => {
            let prev_playing = view.tts_playing;
            let prev_phase = view.phase;
            view.tts_playing = active;
            if active {
                view.tts_text = text;
                if view.phase == STATE_LISTENING {
                    view.phase = STATE_SPEAKING;
                }
                true
            } else {
                let had_text = !view.tts_text.is_empty();
                view.tts_text.clear();
                if view.phase == STATE_SPEAKING {
                    view.phase = STATE_LISTENING;
                }
                prev_playing || prev_phase == STATE_SPEAKING || had_text
            }
        }
        OcEvent::BargeIn { count } => {
            view.barge_in_count = count;
            view.tts_playing = false;
            view.tts_text.clear();
            if view.phase == STATE_SPEAKING {
                view.phase = STATE_LISTENING;
            }
            true
        }
        OcEvent::TurnDone {
            turn,
            session_id,
            command,
            reply,
        } => {
            view.turn_count = turn;
            if !session_id.is_empty() {
                view.session_id = session_id;
            }
            view.command = command;
            view.output = reply;
            view.progress.clear();
            view.last_error.clear();
            view.phase = if view.tts_playing {
                STATE_SPEAKING
            } else {
                STATE_LISTENING
            };
            true
        }
        OcEvent::TurnCancelled => {
            view.progress.clear();
            view.tts_playing = false;
            view.tts_text.clear();
            view.last_error.clear();
            view.output = "已中断当前指令，继续监听…".to_string();
            view.phase = STATE_LISTENING;
            true
        }
        OcEvent::TurnError {
            turn,
            command,
            error,
        } => {
            if turn > 0 {
                view.turn_count = turn;
            }
            if !command.is_empty() {
                view.command = command;
            }
            view.progress.clear();
            view.tts_playing = false;
            view.tts_text.clear();
            view.last_error = error;
            view.phase = STATE_ERROR;
            true
        }
        OcEvent::IdleListening => {
            if view.session_open {
                view.phase = if view.tts_playing {
                    STATE_SPEAKING
                } else {
                    STATE_LISTENING
                };
                return true;
            }
            false
        }
        OcEvent::FatalError(_) => false,
    }
}

pub fn output_text(view: &OcView) -> &str {
    if !view.output.is_empty() {
        &view.output
    } else {
        &view.progress
    }
}

/// Applies a fatal error transition to `view` (closes session, keeps message).
pub fn mark_fatal_error(view: &mut OcView, msg: &str) {
    view.session_open = false;
    view.speaking = false;
    view.tts_playing = false;
    view.queued_count = 0;
    view.tts_text.clear();
    view.last_error = msg.to_string();
    view.phase = STATE_ERROR;
}

/// Resets in-progress turn buffers on `Esc` while keeping `session_id` & session open.
pub fn reset_turn_view(view: &mut OcView) {
    view.speaking = false;
    view.tts_playing = false;
    view.queued_count = 0;
    view.live_transcript.clear();
    view.progress.clear();
    view.tts_text.clear();
    view.last_error.clear();
    view.phase = STATE_LISTENING;
}

/// Formats a compact JSON status report for `--opencoder-status`.
pub fn format_status_json(view: &OcView, duplex: bool) -> String {
    let phase_name = match view.phase {
        STATE_IDLE => "idle",
        STATE_LISTENING => "listening",
        STATE_TRANSCRIBING => "transcribing",
        STATE_RUNNING => "running",
        STATE_SPEAKING => "speaking",
        STATE_ERROR => "error",
        _ => "unknown",
    };
    format!(
        "{{\"active\":{},\"phase\":\"{phase_name}\",\"phase_code\":{},\"speaking\":{},\"duplex\":{},\"tts_playing\":{},\"turn_count\":{},\"queued_count\":{},\"barge_in_count\":{},\"aec_mode\":\"{}\",\"session_id\":\"{}\",\"error\":\"{}\"}}",
        view.session_open,
        view.phase,
        view.speaking,
        duplex,
        view.tts_playing,
        view.turn_count,
        view.queued_count,
        view.barge_in_count,
        crate::net::json::escape_string(&view.aec_mode),
        crate::net::json::escape_string(&view.session_id),
        crate::net::json::escape_string(&view.last_error),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_error_zero_preserves_turn_count_and_noop_tts_off_returns_false() {
        let mut view = new_view();
        view.phase = STATE_LISTENING;
        view.turn_count = 4;
        assert!(!apply_event(
            &mut view,
            OcEvent::TtsSpeaking {
                active: false,
                text: String::new(),
            }
        ));
        assert!(apply_event(
            &mut view,
            OcEvent::TurnError {
                turn: 0,
                command: String::new(),
                error: "err".to_string(),
            }
        ));
        assert_eq!(view.turn_count, 4);
    }
}
