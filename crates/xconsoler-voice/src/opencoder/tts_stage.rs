//! Full-duplex TTS synthesis & interruptible playback worker (`xc-oc-tts`),
//! pipelining sentence `N+1` synthesis on a background thread while sentence
//! `N` plays and reusing a persistent raw-PCM player session across sentences.

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::audio::echo_ref::{self, EchoRefBuffer};
use crate::audio::playback::{self, PersistentPlayer, PlaybackControls, PlaybackOutcome};
use crate::audio::tts_engine::{self, TtsResult};

use super::echo_guard::{self, RecentSpokenLog};
use super::settings::OpencoderSettings;
use super::signals::{self, OcEvent, OcSignals, TtsJob};

const RECV_POLL: Duration = Duration::from_millis(30);
/// Keep `STATE_SPEAKING` stable across short inter-sentence synthesis gaps so
/// the voice overlay never flickers `SPEAKING <-> LISTENING` every 30 ms.
const INTER_SENTENCE_GRACE: Duration = Duration::from_millis(260);

struct PrefetchedJob {
    job: TtsJob,
    handle: JoinHandle<Result<TtsResult, String>>,
}

/// Entry point for the `xc-oc-tts` worker thread.
pub fn run(
    oc: &OpencoderSettings,
    signals: &Arc<OcSignals>,
    event_tx: &Sender<OcEvent>,
    job_rx: Receiver<TtsJob>,
    echo_ref: Arc<EchoRefBuffer>,
    spoken_log: Arc<RecentSpokenLog>,
) {
    let mut speaking_announced = false;
    let mut last_gen_epoch: Option<(u64, u64)> = None;
    let mut idle_since: Option<Instant> = None;
    let mut pending_jobs: VecDeque<TtsJob> = VecDeque::new();
    let mut prefetched: Option<PrefetchedJob> = None;
    let mut player: Option<PersistentPlayer> = None;

    loop {
        if signals::is_exited(signals) {
            break;
        }
        drain_incoming(&job_rx, &mut pending_jobs);

        let next_prefetched = if let Some(pf) = prefetched.take() {
            Some(pf)
        } else if let Some(job) = pop_valid_job(&mut pending_jobs, signals) {
            Some(spawn_prefetch(oc, signals, job))
        } else {
            match job_rx.recv_timeout(RECV_POLL) {
                Ok(j) => {
                    idle_since = None;
                    pending_jobs.push_back(j);
                    drain_incoming(&job_rx, &mut pending_jobs);
                    pop_valid_job(&mut pending_jobs, signals)
                        .map(|job| spawn_prefetch(oc, signals, job))
                }
                Err(RecvTimeoutError::Timeout) => {
                    if speaking_announced || player.is_some() {
                        let cancelled = last_gen_epoch
                            .is_some_and(|(g, e)| is_stale(signals, g, e));
                        let idle_elapsed = idle_since
                            .get_or_insert_with(Instant::now)
                            .elapsed();
                        if cancelled {
                            close_player_kill(&mut player, &echo_ref);
                            finish_speaking(signals, event_tx, &mut speaking_announced);
                            idle_since = None;
                        } else if idle_elapsed >= INTER_SENTENCE_GRACE {
                            close_player_drain(&mut player, &echo_ref, signals, last_gen_epoch);
                            finish_speaking(signals, event_tx, &mut speaking_announced);
                            idle_since = None;
                        }
                    }
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        };

        let Some(current) = next_prefetched else {
            if speaking_announced
                && last_gen_epoch.is_some_and(|(g, e)| is_stale(signals, g, e))
            {
                close_player_kill(&mut player, &echo_ref);
                finish_speaking(signals, event_tx, &mut speaking_announced);
            }
            continue;
        };
        idle_since = None;
        let job = current.job;
        last_gen_epoch = Some((job.gen, job.epoch));

        // Immediately start synthesizing sentence N+1 in parallel if queued!
        drain_incoming(&job_rx, &mut pending_jobs);
        if prefetched.is_none() {
            if let Some(next_job) = pop_valid_job(&mut pending_jobs, signals) {
                prefetched = Some(spawn_prefetch(oc, signals, next_job));
            }
        }

        let synth = match current.handle.join() {
            Ok(res) => res,
            Err(_) => Err("tts synth worker panicked".to_string()),
        };

        let tts_res = match synth {
            Ok(res) => res,
            Err(err) if err == "cancelled" => {
                close_player_kill(&mut player, &echo_ref);
                if speaking_announced {
                    finish_speaking(signals, event_tx, &mut speaking_announced);
                }
                continue;
            }
            Err(err) => {
                eprintln!("xconsoler-voice: tts synth failed: {err}");
                close_player_drain(&mut player, &echo_ref, signals, last_gen_epoch);
                if speaking_announced {
                    finish_speaking(signals, event_tx, &mut speaking_announced);
                }
                continue;
            }
        };

        for line in &tts_res.journal {
            eprintln!("xconsoler-voice: tts: {line}");
        }
        if is_stale(signals, job.gen, job.epoch) {
            close_player_kill(&mut player, &echo_ref);
            if speaking_announced {
                finish_speaking(signals, event_tx, &mut speaking_announced);
            }
            continue;
        }

        // Check once more if sentence N+1 arrived while sentence N was synthesizing.
        drain_incoming(&job_rx, &mut pending_jobs);
        if prefetched.is_none() {
            if let Some(next_job) = pop_valid_job(&mut pending_jobs, signals) {
                prefetched = Some(spawn_prefetch(oc, signals, next_job));
            }
        }

        echo_guard::record_spoken(&spoken_log, &job.text);
        signals::set_tts_playing(signals, true);
        speaking_announced = true;
        let _ = event_tx.send(OcEvent::TtsSpeaking {
            active: true,
            text: job.text.clone(),
        });

        let target_sink = signals::playback_target(signals);
        let controls = PlaybackControls {
            should_stop: &|| is_stale(signals, job.gen, job.epoch),
            is_ducked: &|| signals::is_tts_ducked(signals),
        };

        let play_res = play_with_persistent(
            &mut player,
            &tts_res.audio,
            &oc.tts_playback_command,
            target_sink.as_deref(),
            &echo_ref,
            &controls,
        );
        match play_res {
            Ok(PlaybackOutcome::Interrupted) => {
                close_player_kill(&mut player, &echo_ref);
                finish_speaking(signals, event_tx, &mut speaking_announced);
            }
            Ok(PlaybackOutcome::Completed) => {}
            Err(err) => {
                eprintln!("xconsoler-voice: tts playback failed: {err}");
                close_player_kill(&mut player, &echo_ref);
                finish_speaking(signals, event_tx, &mut speaking_announced);
            }
        }
    }

    close_player_kill(&mut player, &echo_ref);
    if let Some(pf) = prefetched.take() {
        let _ = pf.handle.join();
    }
    if speaking_announced || signals::is_tts_playing(signals) {
        finish_speaking(signals, event_tx, &mut speaking_announced);
    }
    echo_ref::clear_echo_ref(&echo_ref);
    echo_guard::clear_spoken(&spoken_log);
}

fn play_with_persistent(
    player_slot: &mut Option<PersistentPlayer>,
    audio: &crate::audio::tts_remote::TtsAudio,
    playback_command: &str,
    target_sink: Option<&str>,
    echo_ref: &EchoRefBuffer,
    controls: &PlaybackControls<'_>,
) -> Result<PlaybackOutcome, String> {
    if let Some(p) = player_slot.as_ref() {
        if playback::persistent_sample_rate(p) != audio.sample_rate.max(8_000) {
            if let Some(old) = player_slot.take() {
                let _ = playback::finish_persistent_player(old, echo_ref, controls.should_stop);
            }
        }
    }
    if player_slot.is_none() {
        if let Some(opened) =
            playback::open_persistent_player(playback_command, audio.sample_rate, target_sink)?
        {
            *player_slot = Some(opened);
        }
    }
    if let Some(p) = player_slot.as_mut() {
        playback::stream_into_persistent_player(p, audio, echo_ref, controls)
    } else {
        playback::play_pcm_chunked(audio, playback_command, target_sink, echo_ref, controls)
    }
}

fn close_player_drain(
    player_slot: &mut Option<PersistentPlayer>,
    echo_ref: &EchoRefBuffer,
    signals: &Arc<OcSignals>,
    last_ge: Option<(u64, u64)>,
) {
    if let Some(p) = player_slot.take() {
        let _ = playback::finish_persistent_player(p, echo_ref, &|| {
            last_ge.is_some_and(|(g, e)| is_stale(signals, g, e)) || signals::is_exited(signals)
        });
    }
}

fn close_player_kill(player_slot: &mut Option<PersistentPlayer>, echo_ref: &EchoRefBuffer) {
    if let Some(mut p) = player_slot.take() {
        playback::kill_persistent_player(&mut p, echo_ref);
    }
}

fn drain_incoming(rx: &Receiver<TtsJob>, queue: &mut VecDeque<TtsJob>) {
    while let Ok(j) = rx.try_recv() {
        queue.push_back(j);
    }
}

fn pop_valid_job(queue: &mut VecDeque<TtsJob>, signals: &Arc<OcSignals>) -> Option<TtsJob> {
    while let Some(job) = queue.pop_front() {
        if !is_stale(signals, job.gen, job.epoch) && !job.text.trim().is_empty() {
            return Some(job);
        }
    }
    None
}

fn spawn_prefetch(
    oc: &OpencoderSettings,
    signals: &Arc<OcSignals>,
    job: TtsJob,
) -> PrefetchedJob {
    let chain = oc.tts_chain.clone();
    let text = job.text.clone();
    let sig = Arc::clone(signals);
    let gen = job.gen;
    let epoch = job.epoch;
    let handle = std::thread::Builder::new()
        .name("xc-oc-tts-synth".to_string())
        .spawn(move || {
            tts_engine::synthesize_best_with_cancel(&chain, &text, &|| is_stale(&sig, gen, epoch))
        })
        .expect("spawn tts synth");
    PrefetchedJob { job, handle }
}

fn is_stale(signals: &OcSignals, gen: u64, epoch: u64) -> bool {
    signals::is_exited(signals)
        || signals::turn_gen(signals) != gen
        || signals::tts_epoch(signals) != epoch
}

fn finish_speaking(signals: &OcSignals, event_tx: &Sender<OcEvent>, speaking_announced: &mut bool) {
    signals::set_tts_playing(signals, false);
    if *speaking_announced {
        *speaking_announced = false;
        let _ = event_tx.send(OcEvent::TtsSpeaking {
            active: false,
            text: String::new(),
        });
    }
}
