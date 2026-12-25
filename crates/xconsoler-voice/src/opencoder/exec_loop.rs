//! OpenCoder session executor thread (`xc-oc-exec`): spawns the concurrent
//! ASR intake stage (`asr_stage`) and full-duplex streaming TTS stage
//! (`tts_stage`), maintains persistent `-s <session_id>`, streams sentences to
//! TTS, and forcibly steers an in-flight turn on supplementary speech.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

use crate::audio::echo_ref::EchoRefBuffer;
use crate::audio::sentence_split;

use super::asr_stage::{self, TranscribedCommand};
use super::desktop_ctx;
use super::desktop_prompt;
use super::echo_guard;
use super::notify;
use super::oc_env;
use super::runner::{self, CancelReason, TurnError, TurnRequest};
use super::settings::{self, OpencoderSettings, VoiceSettings};
use super::signals::{self, OcEvent, OcSignals, TtsJob, Utterance};
use super::tts_stage;

const RECV_POLL: Duration = Duration::from_millis(50);
const STEER_PREFIX: &str = "[补充指令 / Steer] 请按用户最新强制补充立刻调整并执行：";

struct TempPromptFile {
    path: PathBuf,
}

impl Drop for TempPromptFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Entry point for the `xc-oc-exec` worker thread.
pub fn run(
    oc: &OpencoderSettings,
    voice: &VoiceSettings,
    signals: &Arc<OcSignals>,
    event_tx: &Sender<OcEvent>,
    utterance_rx: Receiver<Utterance>,
    echo_ref: Arc<EchoRefBuffer>,
) {
    let spoken_log = Arc::new(echo_guard::new_spoken_log());
    let (cmd_tx, cmd_rx) = mpsc::channel::<TranscribedCommand>();
    let asr_oc = oc.clone();
    let asr_voice = voice.clone();
    let asr_sig = Arc::clone(signals);
    let asr_ev = event_tx.clone();
    let asr_spoken = Arc::clone(&spoken_log);
    let asr_handle = std::thread::Builder::new()
        .name("xc-oc-asr".to_string())
        .spawn(move || {
            asr_stage::run(
                &asr_oc,
                &asr_voice,
                &asr_sig,
                &asr_ev,
                utterance_rx,
                cmd_tx,
                asr_spoken,
            )
        })
        .expect("spawn xc-oc-asr");

    let (tts_tx, tts_handle) = if settings::duplex_active(oc) {
        let (tx, rx) = mpsc::channel::<TtsJob>();
        let tts_oc = oc.clone();
        let tts_sig = Arc::clone(signals);
        let tts_ev = event_tx.clone();
        let tts_ref = Arc::clone(&echo_ref);
        let tts_spoken = Arc::clone(&spoken_log);
        let handle = std::thread::Builder::new()
            .name("xc-oc-tts".to_string())
            .spawn(move || tts_stage::run(&tts_oc, &tts_sig, &tts_ev, rx, tts_ref, tts_spoken))
            .expect("spawn xc-oc-tts");
        (Some(tx), Some(handle))
    } else {
        (None, None)
    };

    if oc.uses_dedicated_env && !cfg!(test) {
        oc_env::ensure_dedicated_env_with_spec(&oc.workdir, &oc.env_spec);
    }
    let live_env = desktop_ctx::capture_live_env();
    let startup_prompt = desktop_prompt::build_startup_system_prompt(&live_env, &oc.system_prompt);
    let prompt_file = stage_prompt_file(&startup_prompt);
    let mut session_id: Option<String> = None;
    let mut turn_count: u32 = 0;
    let mut carry_unpersisted: Option<String> = None;

    loop {
        if signals::is_exited(signals) {
            break;
        }
        let first = match cmd_rx.recv_timeout(RECV_POLL) {
            Ok(cmd) => cmd,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if signals::is_exited(signals) {
            break;
        }
        let cur_gen = signals::turn_gen(signals);
        if first.gen != cur_gen {
            continue;
        }

        let mut combined = first.text;
        let mut is_steer = first.steered;
        while let Ok(extra) = cmd_rx.try_recv() {
            if extra.gen == cur_gen && !extra.text.is_empty() {
                combined.push('\n');
                combined.push_str(&extra.text);
                is_steer |= extra.steered;
            }
        }

        let turn_tts_epoch = signals::bump_tts_epoch(signals);
        let mut splitter = sentence_split::new_splitter();

        turn_count = turn_count.saturating_add(1);
        let queued_now = signals::queued(signals);
        let display_cmd = combined.clone();
        let fallback_preamble =
            (session_id.is_none() && prompt_file.is_none()).then_some(startup_prompt.as_str());
        let carried_for_turn = carry_unpersisted.take();
        let prompt = format_turn_prompt(
            &combined,
            fallback_preamble,
            is_steer,
            carried_for_turn.as_deref(),
        );
        eprintln!(
            "xconsoler-voice: turn #{turn_count} {} (session={}) -> {display_cmd}",
            if is_steer { "steer" } else { "dispatch" },
            session_id.as_deref().unwrap_or("<new>")
        );
        let _ = event_tx.send(OcEvent::Running {
            turn: turn_count,
            command: display_cmd.clone(),
            queued: queued_now,
        });
        notify::send(
            oc.notify,
            &format!(
                "OpenCoder {} (#{turn_count})",
                if is_steer {
                    "强制补充执行中"
                } else {
                    "执行中"
                }
            ),
            &format!("指令：{display_cmd}"),
            5_000,
            false,
        );

        let req = TurnRequest {
            settings: oc,
            session_id: session_id.as_deref(),
            prompt: &prompt,
            prompt_file: prompt_file.as_ref().map(|f| f.path.as_path()),
        };

        let start_steer = signals::steer_seq(signals);
        signals::set_running(signals, true);
        let result = runner::run_turn(
            &req,
            |text| {
                let _ = event_tx.send(OcEvent::RunOutput(text.to_string()));
                if let Some(tx) = tts_tx.as_ref() {
                    if signals::tts_epoch(signals) == turn_tts_epoch {
                        for sentence in sentence_split::push_cumulative(&mut splitter, text) {
                            let _ = tx.send(TtsJob {
                                gen: cur_gen,
                                epoch: turn_tts_epoch,
                                text: sentence,
                            });
                        }
                    }
                }
            },
            |prog| {
                let _ = event_tx.send(OcEvent::RunProgress(prog.to_string()));
                if oc.speak_progress {
                    if let Some(tx) = tts_tx.as_ref() {
                        if signals::tts_epoch(signals) == turn_tts_epoch {
                            let clean = sentence_split::sanitize_for_speech(prog);
                            if !clean.is_empty() {
                                let _ = tx.send(TtsJob {
                                    gen: cur_gen,
                                    epoch: turn_tts_epoch,
                                    text: clean,
                                });
                            }
                        }
                    }
                }
            },
            || {
                if signals::is_exited(signals) {
                    Some(CancelReason::Exit)
                } else if signals::turn_gen(signals) != cur_gen {
                    Some(CancelReason::CancelTurn)
                } else if signals::steer_seq(signals) != start_steer {
                    Some(CancelReason::Steer)
                } else {
                    None
                }
            },
        );
        signals::set_running(signals, false);

        if signals::is_exited(signals) {
            break;
        }

        match result {
            Ok(done) => {
                if let Some(sid) = done.session_id {
                    session_id = Some(sid);
                }
                let sid_str = session_id.clone().unwrap_or_default();
                let reply = if done.output.is_empty() {
                    "已完成".to_string()
                } else {
                    done.output
                };
                if let Some(tx) = tts_tx.as_ref() {
                    if signals::tts_epoch(signals) == turn_tts_epoch {
                        for sentence in sentence_split::push_cumulative(&mut splitter, &reply) {
                            let _ = tx.send(TtsJob {
                                gen: cur_gen,
                                epoch: turn_tts_epoch,
                                text: sentence,
                            });
                        }
                        if let Some(tail) = sentence_split::flush(&mut splitter) {
                            let _ = tx.send(TtsJob {
                                gen: cur_gen,
                                epoch: turn_tts_epoch,
                                text: tail,
                            });
                        }
                    }
                }
                eprintln!("xconsoler-voice: turn #{turn_count} done (session={sid_str})");
                notify::send(
                    oc.notify,
                    &format!("OpenCoder 完成 (#{turn_count})"),
                    &reply,
                    5_000,
                    false,
                );
                let _ = event_tx.send(OcEvent::TurnDone {
                    turn: turn_count,
                    session_id: sid_str,
                    command: display_cmd,
                    reply,
                });
            }
            Err(TurnError::Steered { session_id: sid }) => {
                let _ = signals::bump_tts_epoch(signals);
                if let Some(s) = sid {
                    session_id = Some(s);
                }
                if session_id.is_none() {
                    carry_unpersisted = Some(match carried_for_turn {
                        Some(prev) => format!("{prev}\n{display_cmd}"),
                        None => display_cmd,
                    });
                }
                eprintln!(
                    "xconsoler-voice: turn #{turn_count} steered (session={})",
                    session_id.as_deref().unwrap_or("<carry>")
                );
            }
            Err(TurnError::Cancelled { session_id: sid }) => {
                let _ = signals::bump_tts_epoch(signals);
                if let Some(s) = sid {
                    session_id = Some(s);
                }
                eprintln!("xconsoler-voice: turn #{turn_count} cancelled (context kept)");
                notify::send(
                    oc.notify,
                    "OpenCoder 已中断当前指令",
                    "上下文保留，可继续说话",
                    3_000,
                    false,
                );
                let _ = event_tx.send(OcEvent::TurnCancelled);
            }
            Err(TurnError::TimedOut) => {
                let _ = signals::bump_tts_epoch(signals);
                let msg = format!("执行超时 ({}s)", oc.timeout_ms / 1_000);
                eprintln!("xconsoler-voice: turn #{turn_count} {msg}");
                notify::send(oc.notify, "OpenCoder 执行超时", &msg, 5_000, true);
                let _ = event_tx.send(OcEvent::TurnError {
                    turn: turn_count,
                    command: display_cmd,
                    error: msg,
                });
            }
            Err(TurnError::SpawnFailed(msg)) => {
                let _ = signals::bump_tts_epoch(signals);
                eprintln!("xconsoler-voice: {msg}");
                notify::send(oc.notify, "OpenCoder 启动失败", &msg, 5_000, true);
                let _ = event_tx.send(OcEvent::TurnError {
                    turn: turn_count,
                    command: display_cmd,
                    error: msg,
                });
            }
            Err(TurnError::NonZero {
                detail,
                session_id: err_sid,
                ..
            }) => {
                let _ = signals::bump_tts_epoch(signals);
                if let Some(sid) = err_sid {
                    session_id = Some(sid);
                }
                eprintln!("xconsoler-voice: turn #{turn_count} failed: {detail}");
                notify::send(oc.notify, "OpenCoder 执行出错", &detail, 5_000, true);
                let _ = event_tx.send(OcEvent::TurnError {
                    turn: turn_count,
                    command: display_cmd,
                    error: detail,
                });
            }
        }
    }

    signals::set_running(signals, false);
    drop(tts_tx);
    if let Some(handle) = tts_handle {
        let _ = handle.join();
    }
    let _ = asr_handle.join();
}

pub fn format_turn_prompt(
    transcript: &str,
    fallback_preamble: Option<&str>,
    is_steer: bool,
    carried_original: Option<&str>,
) -> String {
    let body = match (is_steer, carried_original) {
        (true, Some(orig)) => format!("原指令：{orig}\n{STEER_PREFIX}{transcript}"),
        (true, None) => format!("{STEER_PREFIX}{transcript}"),
        (false, _) => transcript.to_string(),
    };
    match fallback_preamble.map(str::trim).filter(|s| !s.is_empty()) {
        Some(pre) => format!("{pre}\n\nVoice command: {body}"),
        None => body,
    }
}

fn stage_prompt_file(prompt: &str) -> Option<TempPromptFile> {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return None;
    }
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let dir = std::env::temp_dir();
    for _ in 0..32 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("xconsoler-opencoder-prompt-{pid}-{seq}.txt"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&path) {
            Ok(mut file) => {
                if file.write_all(trimmed.as_bytes()).is_err() {
                    let _ = fs::remove_file(&path);
                    return None;
                }
                return Some(TempPromptFile { path });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}
