//! Concurrent ASR intake stage (`xc-oc-asr`) for OpenCoder full-duplex mode.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

use crate::audio::asr::AsrRequestOptions;
use crate::audio::capture;
use crate::audio::engine;
use crate::config::lexicon;

use super::echo_guard::{self, RecentSpokenLog};
use super::notify;
use super::settings::{OpencoderSettings, VoiceSettings};
use super::signals::{self, OcEvent, OcSignals, Utterance};

const RECV_POLL: Duration = Duration::from_millis(50);

/// A transcribed voice command handed from `xc-oc-asr` to `xc-oc-exec`.
#[derive(Debug, Clone)]
pub struct TranscribedCommand {
    pub gen: u64,
    pub text: String,
    pub steered: bool,
}

/// Entry point for the `xc-oc-asr` worker thread.
pub fn run(
    oc: &OpencoderSettings,
    voice: &VoiceSettings,
    signals: &Arc<OcSignals>,
    event_tx: &Sender<OcEvent>,
    utterance_rx: Receiver<Utterance>,
    cmd_tx: Sender<TranscribedCommand>,
    spoken_log: Arc<RecentSpokenLog>,
) {
    loop {
        if signals::is_exited(signals) {
            break;
        }
        let utt = match utterance_rx.recv_timeout(RECV_POLL) {
            Ok(utt) => utt,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let remaining = signals::dec_queued(signals);
        let _ = event_tx.send(OcEvent::QueuedChanged(remaining));
        if signals::is_exited(signals) {
            break;
        }
        if utt.gen != signals::turn_gen(signals) {
            continue;
        }

        let was_running = signals::is_running(signals);
        if !was_running && !signals::is_tts_playing(signals) {
            let _ = event_tx.send(OcEvent::Transcribing { queued: remaining });
        }

        match transcribe_utterance(voice, &utt.pcm, signals, utt.gen) {
            Ok(Some(text)) => {
                if signals::is_exited(signals) || utt.gen != signals::turn_gen(signals) {
                    continue;
                }
                let tts_active = signals::is_tts_playing(signals);
                let echo_window = oc.echo_tail_ms.saturating_add(3_000);
                if oc.duplex
                    && echo_guard::is_likely_self_echo(&text, &spoken_log, tts_active, echo_window)
                {
                    eprintln!("xconsoler-voice: dropped self-echo transcript -> {text}");
                    if !signals::is_running(signals) {
                        let _ = event_tx.send(OcEvent::IdleListening);
                    }
                    continue;
                }
                if tts_active {
                    let count = signals::request_barge_in(signals);
                    let _ = event_tx.send(OcEvent::BargeIn { count });
                }
                let running_now = signals::is_running(signals);
                if running_now {
                    // Increment `steer_seq` BEFORE pushing to `cmd_tx` so
                    // `xc-oc-exec` cannot miss the steer signal if it reads
                    // or checks cancellation right as the command lands.
                    signals::request_steer(signals);
                }
                let _ = cmd_tx.send(TranscribedCommand {
                    gen: utt.gen,
                    text: text.clone(),
                    steered: running_now,
                });
                if running_now {
                    eprintln!("xconsoler-voice: steer requested -> {text}");
                    let _ = event_tx.send(OcEvent::Steering {
                        command: text.clone(),
                    });
                    notify::send(
                        oc.notify,
                        "OpenCoder 强制补充 (Steer)",
                        &format!("补充指令：{text}"),
                        4_000,
                        false,
                    );
                }
            }
            Ok(None) => {
                if !signals::is_exited(signals) && !signals::is_running(signals) {
                    let _ = event_tx.send(OcEvent::IdleListening);
                }
            }
            Err(AsrErr::Cancelled) => {
                if !signals::is_exited(signals) && !signals::is_running(signals) {
                    let _ = event_tx.send(OcEvent::TurnCancelled);
                }
            }
            Err(AsrErr::Failed(err)) => {
                if !signals::is_exited(signals) {
                    eprintln!("xconsoler-voice: asr failed: {err}");
                    notify::send(oc.notify, "OpenCoder 识别失败", &err, 4_000, true);
                    if !signals::is_running(signals) {
                        let _ = event_tx.send(OcEvent::TurnError {
                            turn: 0,
                            command: String::new(),
                            error: err,
                        });
                    }
                }
            }
        }
    }
    drop(cmd_tx);
}

enum AsrErr {
    Cancelled,
    Failed(String),
}

fn transcribe_utterance(
    voice: &VoiceSettings,
    pcm: &[u8],
    signals: &Arc<OcSignals>,
    gen: u64,
) -> Result<Option<String>, AsrErr> {
    if signals::is_exited(signals) || signals::turn_gen(signals) != gen {
        return Err(AsrErr::Cancelled);
    }
    let wav = capture::wav_bytes(pcm, voice.sample_rate);
    let hotwords = voice
        .lexicon
        .as_deref()
        .map_or(&[][..], |l| l.hotwords.as_slice());
    let req_opts = AsrRequestOptions {
        prompt: "",
        hotwords,
    };
    let transcription =
        engine::transcribe_best_with_options_and_cancel(&voice.asr, &wav, &req_opts, &|| {
            signals::is_exited(signals) || signals::turn_gen(signals) != gen
        })
        .map_err(|err| {
            if err == "cancelled"
                || signals::is_exited(signals)
                || signals::turn_gen(signals) != gen
            {
                AsrErr::Cancelled
            } else {
                AsrErr::Failed(err)
            }
        })?;
    for line in &transcription.journal {
        eprintln!("xconsoler-voice: {line}");
    }
    if signals::is_exited(signals) || signals::turn_gen(signals) != gen {
        return Err(AsrErr::Cancelled);
    }
    let text = lexicon::postprocess_transcript(
        voice.lexicon_correction,
        voice.lexicon.as_deref(),
        &transcription.text,
    );
    let trimmed = text.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed.to_string()))
    }
}
