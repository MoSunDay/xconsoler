//! Local offline CLI TTS backends (`sherpa-onnx-offline-tts`, `piper`,
//! `espeak-ng`, macOS `say`, and user custom commands).

use std::fs;
use std::path::{Path, PathBuf};

use super::capture;
use super::tts_local_proc::{
    alloc_temp_wav, find_first_with_ext, resolve_piper_model, resolve_sherpa_dir,
    run_cli_capture_stdout,
};
use super::tts_remote::{decode_audio_bytes, parse_wav_to_mono_s16le, TtsAudio, TtsWireFormat};

/// Local CLI TTS backend specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalTtsBackend {
    Sherpa {
        command: String,
        model_dir: PathBuf,
        timeout_ms: u64,
    },
    Piper {
        command: String,
        model_path: PathBuf,
        sample_rate: u32,
        timeout_ms: u64,
    },
    Espeak {
        command: String,
        voice: String,
        speed_percent: u32,
        timeout_ms: u64,
    },
    Say {
        command: String,
        voice: String,
        speed_percent: u32,
        timeout_ms: u64,
    },
    Custom {
        argv: Vec<String>,
        sample_rate: u32,
        timeout_ms: u64,
    },
}

impl LocalTtsBackend {
    pub fn label(&self) -> &'static str {
        match self {
            LocalTtsBackend::Sherpa { .. } => "sherpa-tts",
            LocalTtsBackend::Piper { .. } => "piper",
            LocalTtsBackend::Espeak { .. } => "espeak-ng",
            LocalTtsBackend::Say { .. } => "macos-say",
            LocalTtsBackend::Custom { .. } => "custom-tts",
        }
    }
}

/// Synthesizes `text` using one frozen local CLI backend.
pub fn synthesize_local_with_cancel(
    backend: &LocalTtsBackend,
    text: &str,
    should_stop: &dyn Fn() -> bool,
) -> Result<TtsAudio, String> {
    if should_stop() {
        return Err("cancelled".to_string());
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("tts local: empty text".to_string());
    }
    match backend {
        LocalTtsBackend::Sherpa {
            command,
            model_dir,
            timeout_ms,
        } => run_sherpa(command, model_dir, trimmed, *timeout_ms, should_stop),
        LocalTtsBackend::Piper {
            command,
            model_path,
            sample_rate,
            timeout_ms,
        } => run_piper(
            command,
            model_path,
            *sample_rate,
            trimmed,
            *timeout_ms,
            should_stop,
        ),
        LocalTtsBackend::Espeak {
            command,
            voice,
            speed_percent,
            timeout_ms,
        } => run_espeak(
            command,
            voice,
            *speed_percent,
            trimmed,
            *timeout_ms,
            should_stop,
        ),
        LocalTtsBackend::Say {
            command,
            voice,
            speed_percent,
            timeout_ms,
        } => run_say(
            command,
            voice,
            *speed_percent,
            trimmed,
            *timeout_ms,
            should_stop,
        ),
        LocalTtsBackend::Custom {
            argv,
            sample_rate,
            timeout_ms,
        } => run_custom(argv, *sample_rate, trimmed, *timeout_ms, should_stop),
    }
}

/// Picks `cmn` for CJK-bearing Chinese utterances when voice is generic.
pub fn resolve_espeak_voice(configured: &str, text: &str) -> String {
    let v = configured.trim();
    let has_cjk = text.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c));
    if v.is_empty()
        || v.eq_ignore_ascii_case("auto")
        || v.eq_ignore_ascii_case("alloy")
        || v.eq_ignore_ascii_case("default")
        || v.eq_ignore_ascii_case("zh")
    {
        if has_cjk {
            "cmn".to_string()
        } else {
            "en".to_string()
        }
    } else {
        v.to_string()
    }
}

/// Probes whether `sherpa-onnx-offline-tts` and a model directory exist.
pub fn probe_sherpa(
    command: &str,
    model_dir_spec: &str,
    timeout_ms: u64,
) -> Option<LocalTtsBackend> {
    let bin = if command == "auto" {
        "sherpa-onnx-offline-tts"
    } else {
        command
    };
    capture::find_in_path(bin)?;
    let dir = resolve_sherpa_dir(model_dir_spec)?;
    if dir.join("tokens.txt").is_file() && find_first_with_ext(&dir, "onnx").is_some() {
        Some(LocalTtsBackend::Sherpa {
            command: bin.to_string(),
            model_dir: dir,
            timeout_ms,
        })
    } else {
        None
    }
}

/// Probes whether `piper` and a `.onnx` voice model exist.
pub fn probe_piper(
    command: &str,
    model_spec: &str,
    sample_rate: u32,
    timeout_ms: u64,
) -> Option<LocalTtsBackend> {
    let bin = if command == "auto" { "piper" } else { command };
    capture::find_in_path(bin)?;
    let model = resolve_piper_model(model_spec)?;
    Some(LocalTtsBackend::Piper {
        command: bin.to_string(),
        model_path: model,
        sample_rate,
        timeout_ms,
    })
}

fn run_espeak(
    command: &str,
    voice: &str,
    speed_percent: u32,
    text: &str,
    timeout_ms: u64,
    should_stop: &dyn Fn() -> bool,
) -> Result<TtsAudio, String> {
    let wpm = ((165u32 * speed_percent.clamp(50, 200)) / 100).clamp(80, 360);
    let espeak_voice = resolve_espeak_voice(voice, text);
    let argv = vec![
        command.to_string(),
        "--stdout".to_string(),
        "-v".to_string(),
        espeak_voice,
        "-s".to_string(),
        wpm.to_string(),
        "--stdin".to_string(),
    ];
    let bytes = run_cli_capture_stdout(&argv, Some(text.as_bytes()), timeout_ms, should_stop)?;
    parse_wav_to_mono_s16le(&bytes)
}

fn run_piper(
    command: &str,
    model_path: &Path,
    sample_rate: u32,
    text: &str,
    timeout_ms: u64,
    should_stop: &dyn Fn() -> bool,
) -> Result<TtsAudio, String> {
    let argv = vec![
        command.to_string(),
        "--model".to_string(),
        model_path.to_string_lossy().into_owned(),
        "--output-raw".to_string(),
    ];
    let mut input = text.as_bytes().to_vec();
    input.push(b'\n');
    let bytes = run_cli_capture_stdout(&argv, Some(&input), timeout_ms, should_stop)?;
    decode_audio_bytes(&bytes, TtsWireFormat::Pcm, sample_rate)
}

fn run_sherpa(
    command: &str,
    model_dir: &Path,
    text: &str,
    timeout_ms: u64,
    should_stop: &dyn Fn() -> bool,
) -> Result<TtsAudio, String> {
    let tmp = alloc_temp_wav("sherpa")?;
    let model = find_first_with_ext(model_dir, "onnx")
        .ok_or_else(|| format!("sherpa-tts: no .onnx model in {}", model_dir.display()))?;
    let tokens = model_dir.join("tokens.txt");
    let mut argv = vec![
        command.to_string(),
        format!("--vits-model={}", model.display()),
        format!("--vits-tokens={}", tokens.display()),
        format!("--output-filename={}", tmp.path.display()),
    ];
    let lexicon = model_dir.join("lexicon.txt");
    if lexicon.is_file() {
        argv.push(format!("--vits-lexicon={}", lexicon.display()));
    }
    let data_dir = model_dir.join("espeak-ng-data");
    if data_dir.is_dir() {
        argv.push(format!("--vits-data-dir={}", data_dir.display()));
    }
    argv.push("--".to_string());
    argv.push(text.to_string());
    let _ = run_cli_capture_stdout(&argv, None, timeout_ms, should_stop)?;
    let wav = fs::read(&tmp.path).map_err(|err| format!("sherpa-tts read wav: {err}"))?;
    parse_wav_to_mono_s16le(&wav)
}

fn run_say(
    command: &str,
    voice: &str,
    speed_percent: u32,
    text: &str,
    timeout_ms: u64,
    should_stop: &dyn Fn() -> bool,
) -> Result<TtsAudio, String> {
    let tmp = alloc_temp_wav("say")?;
    let rate = ((180u32 * speed_percent.clamp(50, 200)) / 100).clamp(90, 360);
    let mut argv = vec![
        command.to_string(),
        "-o".to_string(),
        tmp.path.to_string_lossy().into_owned(),
        "--file-format=WAVE".to_string(),
        "--data-format=LEI16@16000".to_string(),
        "-r".to_string(),
        rate.to_string(),
    ];
    let v = voice.trim();
    if !v.is_empty() && !matches!(v, "auto" | "zh" | "alloy" | "default") {
        argv.push("-v".to_string());
        argv.push(v.to_string());
    }
    argv.push("--".to_string());
    argv.push(text.to_string());
    let _ = run_cli_capture_stdout(&argv, None, timeout_ms, should_stop)?;
    let wav = fs::read(&tmp.path).map_err(|err| format!("macos say read wav: {err}"))?;
    parse_wav_to_mono_s16le(&wav)
}

fn run_custom(
    argv: &[String],
    sample_rate: u32,
    text: &str,
    timeout_ms: u64,
    should_stop: &dyn Fn() -> bool,
) -> Result<TtsAudio, String> {
    if argv.is_empty() {
        return Err("custom tts: empty command".to_string());
    }
    let bytes = run_cli_capture_stdout(argv, Some(text.as_bytes()), timeout_ms, should_stop)?;
    decode_audio_bytes(&bytes, TtsWireFormat::Pcm, sample_rate)
}
