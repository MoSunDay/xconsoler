//! Continuous microphone capture loop (`xc-oc-capture`) for OpenCoder
//! full-duplex voice-control.

use std::borrow::Cow;
use std::io::Read;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::audio::capture::{self, Recorder};
use crate::audio::echo_ref::EchoRefBuffer;
use crate::audio::level;
use crate::audio::pcm_stream::{self, PcmReader};
use crate::audio::pipewire_aec::{self, AecAudioSession, AecPreference};
use crate::audio::vad::{self, VadConfig, VadState};

use super::capture_duplex::{
    dispatch_utterance, ingest_pcm_through_duplex, new_duplex_gate, reset_duplex_barge, DuplexGate,
};
use super::live_preview::{self, LivePreview};
use super::settings::{self, OpencoderSettings, VoiceSettings};
use super::signals::{self, OcEvent, OcSignals, Utterance};

const READ_CHUNK_BYTES: usize = 1280;
const SESSION_CAPTURE_HOURS: u64 = 24;

struct HeaderStripper {
    done: bool,
    buf: Vec<u8>,
}

fn new_header_stripper() -> HeaderStripper {
    HeaderStripper {
        done: false,
        buf: Vec::with_capacity(44),
    }
}

fn strip_stream_header<'a>(stripper: &mut HeaderStripper, chunk: &'a [u8]) -> Cow<'a, [u8]> {
    if stripper.done {
        return Cow::Borrowed(chunk);
    }
    stripper.buf.extend_from_slice(chunk);
    match crate::audio::capture_wav::find_wav_data_offset(&stripper.buf) {
        crate::audio::capture_wav::WavHeaderProbe::Ready(offset) => {
            stripper.done = true;
            let raw = std::mem::take(&mut stripper.buf);
            Cow::Owned(raw[offset..].to_vec())
        }
        crate::audio::capture_wav::WavHeaderProbe::NeedMore if stripper.buf.len() < 4096 => {
            Cow::Borrowed(&[])
        }
        _ => {
            stripper.done = true;
            Cow::Owned(std::mem::take(&mut stripper.buf))
        }
    }
}

enum CaptureSource {
    Subprocess(Recorder),
    HostStream(PcmReader),
}

/// Entry point for the `xc-oc-capture` worker thread.
pub fn run(
    oc: &OpencoderSettings,
    voice: &VoiceSettings,
    signals: &Arc<OcSignals>,
    event_tx: &Sender<OcEvent>,
    utterance_tx: Sender<Utterance>,
    host_reader: Option<PcmReader>,
    echo_ref: Arc<EchoRefBuffer>,
) {
    let is_auto_subproc = host_reader.is_none() && voice.capture_command.trim() == "auto";
    let duplex_on = settings::duplex_active(oc);
    let aec_session = if duplex_on && is_auto_subproc && oc.tts_playback_command.trim() == "auto" {
        pipewire_aec::start_aec_session(oc.aec_mode, voice.sample_rate)
    } else {
        AecAudioSession::software_only(duplex_on && oc.aec_mode != AecPreference::Off)
    };
    signals::set_playback_target(signals, aec_session.playback_target.clone());
    let _ = event_tx.send(OcEvent::AecReady(aec_session.mode_label.clone()));

    let mut source = match open_source(
        voice,
        signals,
        host_reader,
        aec_session.capture_target.as_deref(),
    ) {
        Ok(src) => src,
        Err(err) => {
            let _ = event_tx.send(OcEvent::FatalError(err));
            return;
        }
    };

    let mut vad = vad::new(VadConfig {
        sample_rate: voice.sample_rate,
        silence_ms: oc.silence_ms,
        min_speech_ms: oc.min_speech_ms,
        max_utterance_ms: oc.max_utterance_ms,
        threshold: oc.vad_threshold,
    });
    let mut gate = new_duplex_gate(oc, voice.sample_rate, aec_session.hardware_aec);
    let mut live = live_preview::new_live_preview(voice);
    let mut stripper = new_header_stripper();
    let mut meter = level::new_meter(voice.sample_rate, false);
    let mut saw_any_audio = false;
    let mut restarted_once = false;
    let mut was_speaking = false;
    let mut seen_gen = signals::turn_gen(signals);
    let mut buf = [0u8; READ_CHUNK_BYTES];

    loop {
        if signals::is_exited(signals) {
            break;
        }
        sync_control_flags(
            signals,
            &mut seen_gen,
            &mut vad,
            &mut gate,
            &mut live,
            &mut was_speaking,
            event_tx,
            &utterance_tx,
        );

        match read_next_chunk(&mut source, &mut buf, signals) {
            Ok(Some(bytes)) => {
                sync_turn_gen(
                    signals,
                    &mut seen_gen,
                    &mut vad,
                    &mut gate,
                    &mut live,
                    &mut was_speaking,
                    event_tx,
                );
                if bytes.is_empty() {
                    continue;
                }
                saw_any_audio = true;
                let pcm = strip_stream_header(&mut stripper, &bytes);
                if pcm.is_empty() {
                    continue;
                }
                let level_frame = level::ingest_pcm_bytes(&mut meter, &pcm);
                signals::set_audio_level(signals, level::pack_level_u64(level_frame));
                ingest_pcm_through_duplex(
                    &pcm,
                    &mut gate,
                    &mut vad,
                    &mut live,
                    voice,
                    &echo_ref,
                    signals,
                    &mut was_speaking,
                    event_tx,
                    &utterance_tx,
                );
            }
            Ok(None) => {
                if signals::is_exited(signals) {
                    break;
                }
                if let Some(utt) = vad::flush(&mut vad, true) {
                    live_preview::set_speaking(&mut live, false);
                    was_speaking = false;
                    let _ = event_tx.send(OcEvent::Speaking(false));
                    dispatch_utterance(signals, event_tx, &utterance_tx, utt);
                }
                if !saw_any_audio {
                    let _ = event_tx.send(OcEvent::FatalError(
                        "captured no audio (silent recorder?)".to_string(),
                    ));
                    break;
                }
                if is_auto_subproc && !restarted_once {
                    restarted_once = true;
                    std::thread::sleep(Duration::from_millis(200));
                    if signals::is_exited(signals) {
                        break;
                    }
                    match open_source(voice, signals, None, aec_session.capture_target.as_deref()) {
                        Ok(next) => {
                            source = next;
                            stripper = new_header_stripper();
                            continue;
                        }
                        Err(err) => {
                            let _ = event_tx.send(OcEvent::FatalError(err));
                            break;
                        }
                    }
                }
                wait_until_exit(signals);
                break;
            }
            Err(err) => {
                if !signals::is_exited(signals) {
                    let _ = event_tx.send(OcEvent::FatalError(err));
                }
                break;
            }
        }
    }

    signals::set_audio_level(signals, 0);
    signals::set_tts_ducked(signals, false);
    signals::set_playback_target(signals, None);
    live_preview::finish(&mut live);
    drop(source);
    drop(aec_session);
    drop(utterance_tx);
}

#[allow(clippy::too_many_arguments)]
fn sync_turn_gen(
    signals: &Arc<OcSignals>,
    seen_gen: &mut u64,
    vad: &mut VadState,
    gate: &mut DuplexGate,
    live: &mut LivePreview,
    was_speaking: &mut bool,
    event_tx: &Sender<OcEvent>,
) {
    let cur = signals::turn_gen(signals);
    if cur == *seen_gen {
        return;
    }
    *seen_gen = cur;
    vad::discard(vad);
    reset_duplex_barge(gate, signals);
    live_preview::set_speaking(live, false);
    if *was_speaking {
        *was_speaking = false;
        let _ = event_tx.send(OcEvent::Speaking(false));
    }
    let _ = event_tx.send(OcEvent::LiveTranscript(String::new()));
}

#[allow(clippy::too_many_arguments)]
fn sync_control_flags(
    signals: &Arc<OcSignals>,
    seen_gen: &mut u64,
    vad: &mut VadState,
    gate: &mut DuplexGate,
    live: &mut LivePreview,
    was_speaking: &mut bool,
    event_tx: &Sender<OcEvent>,
    utterance_tx: &Sender<Utterance>,
) {
    sync_turn_gen(signals, seen_gen, vad, gate, live, was_speaking, event_tx);
    if signals::take_flush(signals) {
        gate.barge_in_acc_ms = 0;
        if !gate.barge_in_buf.is_empty() {
            let buffered = std::mem::take(&mut gate.barge_in_buf);
            let step = vad::push_pcm(vad, &buffered);
            for utt in step.utterances {
                dispatch_utterance(signals, event_tx, utterance_tx, utt);
            }
        }
        if let Some(utt) = vad::flush(vad, false) {
            live_preview::set_speaking(live, false);
            if *was_speaking {
                *was_speaking = false;
                let _ = event_tx.send(OcEvent::Speaking(false));
            }
            dispatch_utterance(signals, event_tx, utterance_tx, utt);
        }
    }
}

fn open_source(
    voice: &VoiceSettings,
    signals: &Arc<OcSignals>,
    host_reader: Option<PcmReader>,
    capture_target: Option<&str>,
) -> Result<CaptureSource, String> {
    if let Some(reader) = host_reader {
        return Ok(CaptureSource::HostStream(reader));
    }
    let argv = capture::resolve_capture_command_with_target(
        &voice.capture_command,
        voice.sample_rate,
        capture_target,
    )
    .ok_or_else(|| {
        "no recorder: install pipewire/pulseaudio-utils/alsa-utils or set voice.capture_command"
            .to_string()
    })?;
    let sig = Arc::clone(signals);
    let should_kill: Arc<dyn Fn() -> bool + Send + Sync> =
        Arc::new(move || signals::is_exited(&sig));
    let deadline = Instant::now() + Duration::from_secs(SESSION_CAPTURE_HOURS * 3600);
    capture::start_guarded(&argv, deadline, should_kill)
        .map(CaptureSource::Subprocess)
        .map_err(|err| format!("capture spawn {}: {err}", argv[0]))
}

fn read_next_chunk<'a>(
    source: &mut CaptureSource,
    buf: &'a mut [u8],
    signals: &Arc<OcSignals>,
) -> Result<Option<Cow<'a, [u8]>>, String> {
    match source {
        CaptureSource::Subprocess(rec) => loop {
            if signals::is_exited(signals) {
                capture::stop(rec);
                return Ok(None);
            }
            match rec.stdout.read(buf) {
                Ok(0) => return Ok(None),
                Ok(n) => return Ok(Some(Cow::Borrowed(&buf[..n]))),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("capture read: {e}")),
            }
        },
        CaptureSource::HostStream(reader) => pcm_stream::read_chunk(
            reader,
            Duration::from_millis(40),
            Some(&|| signals::is_exited(signals)),
        )
        .map(|opt| opt.map(Cow::Owned)),
    }
}

fn wait_until_exit(signals: &Arc<OcSignals>) {
    while !signals::is_exited(signals) {
        std::thread::sleep(Duration::from_millis(50));
    }
}
