//! Interruptible 20 ms-chunked PCM audio playback with software ducking and a
//! time-aligned far-end reference feed into `EchoRefBuffer`.

use std::io::Write;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use super::capture;
pub use super::echo_ref::{
    apply_gain_s16le, clear_echo_ref, echo_ref_sample_rate, is_echo_active_or_tail, new_echo_ref,
    push_echo_ref_pcm, resample_s16le_mono, set_echo_active, snapshot_echo_ref, EchoRefBuffer,
};
use super::tts_remote::TtsAudio;

/// Playback chunk cadence in milliseconds (aligned with VAD/AEC 20 ms frames).
pub const CHUNK_MS: u32 = 20;
const DUCK_TARGET_GAIN: f32 = 0.22;
const GAIN_RAMP_STEP: f32 = 0.35;

/// Live playback interruption & ducking callbacks.
pub struct PlaybackControls<'a> {
    pub should_stop: &'a dyn Fn() -> bool,
    pub is_ducked: &'a dyn Fn() -> bool,
}

/// Outcome of one [`play_pcm_chunked`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackOutcome {
    Completed,
    Interrupted,
}

/// Resolved playback subprocess command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaybackSpec {
    pub argv: Vec<String>,
    pub needs_wav_header: bool,
}

/// Resolves `tts.playback_command` for `sample_rate` and optional `target_sink`.
pub fn resolve_playback_command(
    spec: &str,
    sample_rate: u32,
    target_sink: Option<&str>,
) -> Option<PlaybackSpec> {
    let trimmed = spec.trim();
    if trimmed != "auto" {
        let argv: Vec<String> = trimmed.split_whitespace().map(String::from).collect();
        return (!argv.is_empty()).then_some(PlaybackSpec {
            argv,
            needs_wav_header: false,
        });
    }
    let rate = sample_rate.max(8_000).to_string();
    #[cfg(not(target_os = "macos"))]
    {
        if capture::find_in_path("pw-play").is_some() {
            let mut argv = vec![
                "pw-play".into(),
                "--media-role=Communication".into(),
                "--latency=20ms".into(),
            ];
            if let Some(sink) = target_sink.filter(|s| !s.trim().is_empty()) {
                argv.push("--target".into());
                argv.push(sink.to_string());
            }
            argv.push("-".into());
            return Some(PlaybackSpec {
                argv,
                needs_wav_header: true,
            });
        }
        if capture::find_in_path("paplay").is_some() {
            let mut argv = vec![
                "paplay".into(),
                "--raw".into(),
                "--format=s16le".into(),
                "--channels=1".into(),
                "--latency-msec=25".into(),
                format!("--rate={rate}"),
            ];
            if let Some(sink) = target_sink.filter(|s| !s.trim().is_empty()) {
                argv.push(format!("--device={sink}"));
            }
            return Some(PlaybackSpec {
                argv,
                needs_wav_header: false,
            });
        }
        if capture::find_in_path("aplay").is_some() {
            return Some(PlaybackSpec {
                argv: vec![
                    "aplay".into(),
                    "-q".into(),
                    "-t".into(),
                    "raw".into(),
                    "-f".into(),
                    "S16_LE".into(),
                    "-c".into(),
                    "1".into(),
                    "--buffer-time=40000".into(),
                    "-r".into(),
                    rate,
                ],
                needs_wav_header: false,
            });
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        let _ = target_sink;
        if capture::find_in_path("sox").is_some() {
            return Some(PlaybackSpec {
                argv: vec![
                    "sox".into(),
                    "-q".into(),
                    "-t".into(),
                    "raw".into(),
                    "-e".into(),
                    "signed-integer".into(),
                    "-b".into(),
                    "16".into(),
                    "-c".into(),
                    "1".into(),
                    "-r".into(),
                    rate,
                    "-".into(),
                    "-d".into(),
                ],
                needs_wav_header: false,
            });
        }
        None
    }
}

/// Reusable raw-PCM playback session kept open across consecutive TTS
/// sentences in a turn (zero subprocess spawn latency between sentences),
/// killed immediately on barge-in or cancel.
pub struct PersistentPlayer {
    child: Child,
    stdin: Option<std::process::ChildStdin>,
    sample_rate: u32,
    gain: f32,
    reaped: bool,
}

impl Drop for PersistentPlayer {
    fn drop(&mut self) {
        self.stdin.take();
        if !self.reaped {
            kill_player(&mut self.child);
            self.reaped = true;
        }
    }
}

/// Opens a persistent raw-PCM playback process if the resolved player accepts
/// raw headerless PCM (`!spec.needs_wav_header`). Returns `Ok(None)` when the
/// player requires per-utterance WAV framing (e.g. `pw-play`), in which case
/// callers fall back to [`play_pcm_chunked`].
pub fn open_persistent_player(
    playback_command: &str,
    sample_rate: u32,
    target_sink: Option<&str>,
) -> Result<Option<PersistentPlayer>, String> {
    let spec = resolve_playback_command(playback_command, sample_rate, target_sink)
        .ok_or_else(|| {
            "no audio player found (install pipewire/pulseaudio-utils/alsa-utils)".to_string()
        })?;
    if spec.needs_wav_header {
        return Ok(None);
    }
    let mut child = spawn_player(&spec.argv)?;
    let stdin = child.stdin.take().expect("player stdin piped");
    Ok(Some(PersistentPlayer {
        child,
        stdin: Some(stdin),
        sample_rate: sample_rate.max(8_000),
        gain: 1.0,
        reaped: false,
    }))
}

pub fn persistent_sample_rate(player: &PersistentPlayer) -> u32 {
    player.sample_rate
}

/// Streams one sentence's PCM through an already-open [`PersistentPlayer`] in
/// paced 20 ms chunks with live ducking and far-end `echo_ref` feeding.
pub fn stream_into_persistent_player(
    player: &mut PersistentPlayer,
    audio: &TtsAudio,
    echo_ref: &EchoRefBuffer,
    controls: &PlaybackControls<'_>,
) -> Result<PlaybackOutcome, String> {
    if (controls.should_stop)() {
        return Ok(PlaybackOutcome::Interrupted);
    }
    if audio.pcm_s16le.is_empty() {
        return Ok(PlaybackOutcome::Completed);
    }
    let Some(stdin) = player.stdin.as_mut() else {
        return Err("playback persistent stdin closed".to_string());
    };
    let rate = player.sample_rate;
    let capture_rate = echo_ref_sample_rate(echo_ref);
    let chunk_bytes = ((u64::from(rate) * 2 * u64::from(CHUNK_MS)) / 1_000).max(2) as usize & !1;
    let chunk_dur = Duration::from_millis(u64::from(CHUNK_MS));

    set_echo_active(echo_ref, true);
    let start = Instant::now();
    let mut offset = 0usize;
    let mut chunk_idx = 0u64;

    while offset < audio.pcm_s16le.len() {
        if (controls.should_stop)() {
            kill_persistent_player(player, echo_ref);
            return Ok(PlaybackOutcome::Interrupted);
        }
        let end = (offset + chunk_bytes).min(audio.pcm_s16le.len()) & !1;
        let slice = &audio.pcm_s16le[offset..end];
        offset = end;
        if slice.is_empty() {
            break;
        }
        let target_gain = if (controls.is_ducked)() {
            DUCK_TARGET_GAIN
        } else {
            1.0
        };
        player.gain = step_gain(player.gain, target_gain);
        let scaled = apply_gain_s16le(slice, player.gain);
        let ref_pcm = resample_s16le_mono(&scaled, rate, capture_rate);
        push_echo_ref_pcm(echo_ref, &ref_pcm);

        if let Err(err) = stdin.write_all(&scaled) {
            kill_persistent_player(player, echo_ref);
            if (controls.should_stop)() {
                return Ok(PlaybackOutcome::Interrupted);
            }
            return Err(format!("playback write: {err}"));
        }
        let _ = stdin.flush();

        chunk_idx += 1;
        let target_time = start + chunk_dur * (chunk_idx as u32);
        while Instant::now() < target_time {
            if (controls.should_stop)() {
                kill_persistent_player(player, echo_ref);
                return Ok(PlaybackOutcome::Interrupted);
            }
            let left = target_time.saturating_duration_since(Instant::now());
            std::thread::sleep(left.min(Duration::from_millis(8)));
        }
    }
    Ok(PlaybackOutcome::Completed)
}

/// Gracefully closes stdin and waits for the persistent player to drain.
pub fn finish_persistent_player(
    mut player: PersistentPlayer,
    echo_ref: &EchoRefBuffer,
    should_stop: &dyn Fn() -> bool,
) -> PlaybackOutcome {
    player.stdin.take();
    let outcome = if player.reaped {
        PlaybackOutcome::Completed
    } else {
        let o = wait_player_drain(&mut player.child, should_stop);
        player.reaped = true;
        o
    };
    set_echo_active(echo_ref, false);
    outcome
}

/// Immediately kills a persistent playback session (e.g. on barge-in or cancel).
pub fn kill_persistent_player(player: &mut PersistentPlayer, echo_ref: &EchoRefBuffer) {
    player.stdin.take();
    if !player.reaped {
        kill_player(&mut player.child);
        player.reaped = true;
    }
    set_echo_active(echo_ref, false);
}

/// Plays `audio` in real-time 20 ms chunks, applying live ducking and feeding `echo_ref`.
pub fn play_pcm_chunked(
    audio: &TtsAudio,
    playback_command: &str,
    target_sink: Option<&str>,
    echo_ref: &EchoRefBuffer,
    controls: &PlaybackControls<'_>,
) -> Result<PlaybackOutcome, String> {
    if (controls.should_stop)() {
        return Ok(PlaybackOutcome::Interrupted);
    }
    if audio.pcm_s16le.is_empty() {
        return Ok(PlaybackOutcome::Completed);
    }
    let rate = audio.sample_rate.max(8_000);
    let even_len = audio.pcm_s16le.len() & !1;
    if even_len == 0 {
        return Ok(PlaybackOutcome::Completed);
    }
    let spec = resolve_playback_command(playback_command, rate, target_sink)
        .ok_or_else(|| {
            "no audio player found (install pipewire/pulseaudio-utils/alsa-utils)".to_string()
        })?;
    let mut child = spawn_player(&spec.argv)?;
    let mut stdin = child.stdin.take().expect("player stdin piped");

    if spec.needs_wav_header {
        let hdr = wav_header_only(even_len as u32, rate);
        if let Err(err) = stdin.write_all(&hdr) {
            kill_player(&mut child);
            return Err(format!("playback wav header write: {err}"));
        }
    }

    let capture_rate = echo_ref_sample_rate(echo_ref);
    let chunk_bytes = ((u64::from(rate) * 2 * u64::from(CHUNK_MS)) / 1_000).max(2) as usize & !1;
    let chunk_dur = Duration::from_millis(u64::from(CHUNK_MS));

    set_echo_active(echo_ref, true);
    let mut gain = 1.0f32;
    let start = Instant::now();
    let mut offset = 0usize;
    let mut chunk_idx = 0u64;

    while offset < audio.pcm_s16le.len() {
        if (controls.should_stop)() {
            drop(stdin);
            kill_player(&mut child);
            set_echo_active(echo_ref, false);
            return Ok(PlaybackOutcome::Interrupted);
        }
        let end = (offset + chunk_bytes).min(audio.pcm_s16le.len()) & !1;
        let slice = &audio.pcm_s16le[offset..end];
        offset = end;
        if slice.is_empty() {
            break;
        }
        let target_gain = if (controls.is_ducked)() {
            DUCK_TARGET_GAIN
        } else {
            1.0
        };
        gain = step_gain(gain, target_gain);
        let scaled = apply_gain_s16le(slice, gain);
        let ref_pcm = resample_s16le_mono(&scaled, rate, capture_rate);
        push_echo_ref_pcm(echo_ref, &ref_pcm);

        if let Err(err) = stdin.write_all(&scaled) {
            drop(stdin);
            kill_player(&mut child);
            set_echo_active(echo_ref, false);
            if (controls.should_stop)() {
                return Ok(PlaybackOutcome::Interrupted);
            }
            return Err(format!("playback write: {err}"));
        }
        let _ = stdin.flush();

        chunk_idx += 1;
        let target_time = start + chunk_dur * (chunk_idx as u32);
        while Instant::now() < target_time {
            if (controls.should_stop)() {
                drop(stdin);
                kill_player(&mut child);
                set_echo_active(echo_ref, false);
                return Ok(PlaybackOutcome::Interrupted);
            }
            let left = target_time.saturating_duration_since(Instant::now());
            std::thread::sleep(left.min(Duration::from_millis(8)));
        }
    }

    drop(stdin);
    let outcome = wait_player_drain(&mut child, controls.should_stop);
    set_echo_active(echo_ref, false);
    Ok(outcome)
}

fn wait_player_drain(child: &mut Child, should_stop: &dyn Fn() -> bool) -> PlaybackOutcome {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if should_stop() {
            kill_player(child);
            return PlaybackOutcome::Interrupted;
        }
        match child.try_wait() {
            Ok(Some(_)) => return PlaybackOutcome::Completed,
            Ok(None) if Instant::now() >= deadline => {
                kill_player(child);
                return PlaybackOutcome::Completed;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(12)),
            Err(_) => {
                kill_player(child);
                return PlaybackOutcome::Completed;
            }
        }
    }
}

fn step_gain(current: f32, target: f32) -> f32 {
    if current < target {
        (current + GAIN_RAMP_STEP).min(target)
    } else if current > target {
        (current - GAIN_RAMP_STEP).max(target)
    } else {
        current
    }
}

fn wav_header_only(data_len: u32, sample_rate: u32) -> [u8; 44] {
    let full = capture::wav_bytes(&[], sample_rate);
    let mut hdr = [0u8; 44];
    hdr.copy_from_slice(&full[..44]);
    hdr[4..8].copy_from_slice(&(36u32.saturating_add(data_len)).to_le_bytes());
    hdr[40..44].copy_from_slice(&data_len.to_le_bytes());
    hdr
}

fn spawn_player(argv: &[String]) -> Result<Child, String> {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn()
        .map_err(|err| format!("playback spawn {}: {err}", argv[0]))
}

#[cfg(unix)]
extern "C" {
    fn kill(pid: std::os::raw::c_int, sig: std::os::raw::c_int) -> std::os::raw::c_int;
}

fn kill_player(child: &mut Child) {
    #[cfg(unix)]
    {
        let pid = child.id();
        if pid > 0 && pid <= i32::MAX as u32 {
            // SAFETY: valid negative process-group id created via `process_group(0)`
            // and standard POSIX `SIGKILL` (9) before reaping `child`.
            unsafe {
                let _ = kill(-(pid as std::os::raw::c_int), 9);
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[test]
    fn resamples_and_ducks_and_interrupts_playback_fast() {
        let mut pcm = Vec::new();
        for _ in 0..8_000 {
            pcm.extend_from_slice(&10_000i16.to_le_bytes());
        }
        let audio = TtsAudio {
            pcm_s16le: pcm,
            sample_rate: 16_000,
        };
        let echo_ref = new_echo_ref(16_000);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            stop_bg.store(true, Ordering::Release);
        });
        let t0 = Instant::now();
        let outcome = play_pcm_chunked(
            &audio,
            "cat",
            None,
            &echo_ref,
            &PlaybackControls {
                should_stop: &|| stop.load(Ordering::Acquire),
                is_ducked: &|| true,
            },
        )
        .expect("play");
        assert_eq!(outcome, PlaybackOutcome::Interrupted);
        assert!(t0.elapsed() < Duration::from_millis(350));
    }
}
