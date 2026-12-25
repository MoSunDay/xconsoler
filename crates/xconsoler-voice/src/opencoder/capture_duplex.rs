//! Full-duplex AEC gating, soft ducking, and barge-in handling for `capture_loop`.

use std::sync::mpsc::Sender;
use std::sync::Arc;

use crate::audio::aec::{self, AecConfig, AecState};
use crate::audio::echo_ref::EchoRefBuffer;
use crate::audio::pipewire_aec::AecPreference;
use crate::audio::vad::{self, VadState, FRAME_MS};

use super::live_preview::{self, LivePreview};
use super::settings::{self, OpencoderSettings, VoiceSettings};
use super::signals::{self, OcEvent, OcSignals, Utterance};

pub struct DuplexGate {
    pub enabled: bool,
    pub barge_in_enabled: bool,
    pub barge_in_ms: u32,
    pub frame_bytes: usize,
    pub pending: Vec<u8>,
    pub barge_in_acc_ms: u32,
    pub barge_in_buf: Vec<u8>,
    pub aec: AecState,
}

pub fn new_duplex_gate(
    oc: &OpencoderSettings,
    sample_rate: u32,
    hardware_aec: bool,
) -> DuplexGate {
    let rate = sample_rate.max(8_000);
    let frame_bytes = ((u64::from(rate) * u64::from(FRAME_MS) / 1_000).max(1) as usize) * 2;
    let enabled = settings::duplex_active(oc);
    DuplexGate {
        enabled,
        barge_in_enabled: oc.barge_in,
        barge_in_ms: oc.barge_in_ms,
        frame_bytes,
        pending: Vec::with_capacity(frame_bytes * 2),
        barge_in_acc_ms: 0,
        barge_in_buf: Vec::new(),
        aec: aec::new_aec(AecConfig {
            sample_rate: rate,
            vad_threshold: oc.vad_threshold,
            barge_in_threshold_boost: oc.barge_in_threshold_boost,
            echo_tail_ms: oc.echo_tail_ms,
            hardware_aec,
            enabled: enabled && oc.aec_mode != AecPreference::Off,
        }),
    }
}

pub fn reset_duplex_barge(gate: &mut DuplexGate, signals: &OcSignals) {
    gate.pending.clear();
    gate.barge_in_acc_ms = 0;
    gate.barge_in_buf.clear();
    signals::set_tts_ducked(signals, false);
    aec::reset_aec(&mut gate.aec);
}

#[allow(clippy::too_many_arguments)]
pub fn ingest_pcm_through_duplex(
    pcm: &[u8],
    gate: &mut DuplexGate,
    vad: &mut VadState,
    live: &mut LivePreview,
    voice: &VoiceSettings,
    echo_ref: &EchoRefBuffer,
    signals: &Arc<OcSignals>,
    was_speaking: &mut bool,
    event_tx: &Sender<OcEvent>,
    utterance_tx: &Sender<Utterance>,
) {
    if !gate.enabled {
        feed_vad_and_emit(
            pcm,
            vad,
            live,
            voice,
            signals,
            was_speaking,
            event_tx,
            utterance_tx,
        );
        return;
    }

    let fbytes = gate.frame_bytes;
    let mut pending = std::mem::take(&mut gate.pending);
    pending.extend_from_slice(pcm);
    let mut consumed = 0usize;
    while pending.len().saturating_sub(consumed) >= fbytes {
        let frame = &pending[consumed..consumed + fbytes];
        consumed += fbytes;
        let out = aec::process_frame(&mut gate.aec, frame, echo_ref);

        if !out.far_end_active {
            gate.barge_in_acc_ms = 0;
            if !gate.barge_in_buf.is_empty() {
                let queued = std::mem::take(&mut gate.barge_in_buf);
                feed_vad_and_emit(
                    &queued,
                    vad,
                    live,
                    voice,
                    signals,
                    was_speaking,
                    event_tx,
                    utterance_tx,
                );
            }
            signals::set_tts_ducked(signals, false);
            feed_vad_and_emit(
                frame,
                vad,
                live,
                voice,
                signals,
                was_speaking,
                event_tx,
                utterance_tx,
            );
            continue;
        }

        if !gate.barge_in_enabled {
            // Flush/reset any in-progress VAD speech before dropping frames
            // while non-barge-in TTS is active so VAD never stays stuck speaking.
            if vad::is_speaking(vad) || *was_speaking {
                if let Some(utt) = vad::flush(vad, true) {
                    dispatch_utterance(signals, event_tx, utterance_tx, utt);
                } else {
                    vad::discard(vad);
                }
                live_preview::set_speaking(live, false);
                *was_speaking = false;
                let _ = event_tx.send(OcEvent::Speaking(false));
            }
            continue;
        }

        if vad::is_speaking(vad) {
            feed_vad_and_emit(
                &out.cleaned_pcm,
                vad,
                live,
                voice,
                signals,
                was_speaking,
                event_tx,
                utterance_tx,
            );
            continue;
        }

        if out.near_end_speech_likely {
            gate.barge_in_acc_ms = gate.barge_in_acc_ms.saturating_add(FRAME_MS);
            gate.barge_in_buf.extend_from_slice(&out.cleaned_pcm);
            if gate.barge_in_acc_ms >= 40 {
                signals::set_tts_ducked(signals, true);
            }
            if gate.barge_in_acc_ms >= gate.barge_in_ms {
                if signals::is_tts_playing(signals) {
                    let count = signals::request_barge_in(signals);
                    eprintln!(
                        "xconsoler-voice: barge-in #{count} (near_rms={:.0}, corr={:.2})",
                        out.residual_rms, out.echo_correlation
                    );
                    let _ = event_tx.send(OcEvent::BargeIn { count });
                }
                let buffered = std::mem::take(&mut gate.barge_in_buf);
                gate.barge_in_acc_ms = 0;
                feed_vad_and_emit(
                    &buffered,
                    vad,
                    live,
                    voice,
                    signals,
                    was_speaking,
                    event_tx,
                    utterance_tx,
                );
            }
        } else {
            gate.barge_in_acc_ms = 0;
            gate.barge_in_buf.clear();
            signals::set_tts_ducked(signals, false);
        }
    }
    if consumed > 0 {
        pending.drain(..consumed);
    }
    gate.pending = pending;
}

#[allow(clippy::too_many_arguments)]
pub fn feed_vad_and_emit(
    pcm: &[u8],
    vad: &mut VadState,
    live: &mut LivePreview,
    voice: &VoiceSettings,
    signals: &Arc<OcSignals>,
    was_speaking: &mut bool,
    event_tx: &Sender<OcEvent>,
    utterance_tx: &Sender<Utterance>,
) {
    let step = vad::push_pcm(vad, pcm);
    if step.speaking != *was_speaking {
        *was_speaking = step.speaking;
        live_preview::set_speaking(live, step.speaking);
        let _ = event_tx.send(OcEvent::Speaking(step.speaking));
    }
    for utt in step.utterances {
        dispatch_utterance(signals, event_tx, utterance_tx, utt);
    }
    if step.speaking {
        live_preview::maybe_trigger(live, voice, vad, step.speech_pcm_len, signals, event_tx);
    }
}

pub fn dispatch_utterance(
    signals: &Arc<OcSignals>,
    event_tx: &Sender<OcEvent>,
    utterance_tx: &Sender<Utterance>,
    pcm: Vec<u8>,
) {
    if pcm.is_empty() || signals::is_exited(signals) {
        return;
    }
    let gen = signals::turn_gen(signals);
    let queued = signals::inc_queued(signals);
    let _ = event_tx.send(OcEvent::QueuedChanged(queued));
    let _ = utterance_tx.send(Utterance { gen, pcm });
}
