//! Layered configuration loader for `xconsoler-voice`.
//!
//! Resolution order (later layers win):
//! 1. Built-in defaults (node02 ASR, node03 Qwen4 Env `ior-desktop-ui`, duplex TTS)
//! 2. Existing `ior` user config (`~/.config/fcitx5/ior/config.toml` or `~/.config/ior/config.toml`)
//!    so migrating from `ior Ctrl+K` requires zero manual re-configuration
//! 3. Native `~/.config/xconsoler/opencoder.toml`
//! 4. Explicit `--opencoder-config <path>` or `$XCONSOLER_OPENCODER_CONFIG`

use std::fs;
use std::path::{Path, PathBuf};

use super::toml_parse::{self, Table};
use super::{AecMode, VoiceOpencoderConfig};
use crate::audio::asr_hotwords::HotwordsMode;
use crate::audio::engine::EnginePolicy;
use crate::audio::tts_engine::TtsPolicy;
use crate::audio::tts_remote::TtsWireFormat;

/// Loads the merged [`VoiceOpencoderConfig`] from standard paths plus optional
/// explicit path override. Parse errors in optional files log a warning and
/// preserve already-loaded layers.
pub fn load_config(explicit_path: Option<&Path>) -> VoiceOpencoderConfig {
    let mut cfg = VoiceOpencoderConfig::default();

    for path in legacy_ior_config_paths() {
        if path.is_file() {
            apply_file(&mut cfg, &path);
            break;
        }
    }
    if let Some(native) = native_config_path() {
        if native.is_file() {
            apply_file(&mut cfg, &native);
        }
    }
    if let Some(env_path) = std::env::var_os("XCONSOLER_OPENCODER_CONFIG")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
    {
        if env_path.is_file() {
            apply_file(&mut cfg, &env_path);
        }
    }
    if let Some(path) = explicit_path {
        if path.is_file() {
            apply_file(&mut cfg, path);
        } else {
            eprintln!(
                "xconsoler-voice: config file not found: {}",
                path.display()
            );
        }
    }
    cfg
}

/// Applies one TOML string onto `cfg` (pure, testable).
pub fn apply_toml_str(cfg: &mut VoiceOpencoderConfig, raw: &str) -> Result<(), String> {
    let table = toml_parse::parse(raw)?;
    apply_table(cfg, &table);
    Ok(())
}

fn apply_file(cfg: &mut VoiceOpencoderConfig, path: &Path) {
    let Ok(raw) = fs::read_to_string(path) else {
        return;
    };
    if let Err(err) = apply_toml_str(cfg, &raw) {
        eprintln!(
            "xconsoler-voice: failed to parse {}: {err}",
            path.display()
        );
    }
}

fn apply_table(cfg: &mut VoiceOpencoderConfig, root: &Table) {
    if let Some(voice) = root.get_table("voice") {
        apply_voice(cfg, voice);
    }
    if let Some(asr) = root.get_table("asr") {
        apply_asr(cfg, asr);
    } else if let Some(llm_asr) = root.get_table("llm").and_then(|t| t.get_table("asr")) {
        apply_asr(cfg, llm_asr);
    }
    if let Some(tts) = root.get_table("tts") {
        apply_tts(cfg, tts);
    }
    if let Some(oc) = root.get_table("opencoder") {
        apply_opencoder(cfg, oc);
    }
}

fn apply_voice(cfg: &mut VoiceOpencoderConfig, t: &Table) {
    if let Some(v) = t.get_str("capture_command") {
        cfg.voice.capture_command = v.to_string();
    }
    if let Some(v) = t.get_u32("sample_rate") {
        cfg.voice.sample_rate = v.clamp(8_000, 48_000);
    }
    if let Some(v) = t.get_bool("live") {
        cfg.voice.live = v;
    }
    if let Some(v) = t.get_u32("live_interval_ms") {
        cfg.voice.live_interval_ms = v.clamp(500, 10_000);
    }
    if let Some(v) = t.get_bool("lexicon_correction") {
        cfg.voice.lexicon_correction = v;
    }
    if let Some(asr) = t.get_table("asr") {
        if let Some(v) = asr.get_str("engine").and_then(EnginePolicy::parse) {
            cfg.voice.asr.engine = v;
        }
        if let Some(v) = asr.get_bool("fallback") {
            cfg.voice.asr.fallback = v;
        }
        if let Some(v) = asr.get_str("sensevoice_command") {
            cfg.voice.asr.sensevoice_command = v.to_string();
        }
        if let Some(v) = asr.get_str("sensevoice_model_dir") {
            cfg.voice.asr.sensevoice_model_dir = v.to_string();
        }
        if let Some(v) = asr.get_u32("sensevoice_threads") {
            cfg.voice.asr.sensevoice_threads = v.clamp(1, 32);
        }
        if let Some(v) = asr.get_u32("timeout_ms") {
            cfg.voice.asr.timeout_ms = v.clamp(1_000, 300_000);
        }
    }
}

fn apply_asr(cfg: &mut VoiceOpencoderConfig, t: &Table) {
    if let Some(v) = t.get_str("endpoint") {
        cfg.asr.endpoint = v.to_string();
    }
    if let Some(v) = t.get_str("model") {
        cfg.asr.model = v.to_string();
    }
    if let Some(v) = t.get_str("api_key") {
        cfg.asr.api_key = v.to_string();
    }
    if let Some(v) = t.get_str("api_key_env") {
        cfg.asr.api_key_env = v.to_string();
    }
    if let Some(v) = t.get_str("language") {
        cfg.asr.language = v.to_string();
    }
    if let Some(v) = t.get_u32("timeout_ms") {
        cfg.asr.timeout_ms = v.clamp(1_000, 300_000);
    }
    if let Some(v) = t.get_str("hotwords_mode").and_then(parse_hotwords_mode) {
        cfg.asr.hotwords_mode = v;
    }
    if let Some(v) = t.get_u32("hotwords_max_count") {
        cfg.asr.hotwords_max_count = v.min(500);
    }
}

fn parse_hotwords_mode(text: &str) -> Option<HotwordsMode> {
    match text.trim().to_ascii_lowercase().as_str() {
        "auto" => Some(HotwordsMode::Auto),
        "hotwords" => Some(HotwordsMode::Hotwords),
        "prompt" => Some(HotwordsMode::Prompt),
        "off" => Some(HotwordsMode::Off),
        _ => None,
    }
}

fn apply_tts(cfg: &mut VoiceOpencoderConfig, t: &Table) {
    if let Some(v) = t.get_bool("enabled") {
        cfg.tts.enabled = v;
    }
    if let Some(v) = t.get_str("engine").and_then(TtsPolicy::parse) {
        cfg.tts.engine = v;
    }
    if let Some(v) = t.get_bool("fallback") {
        cfg.tts.fallback = v;
    }
    if let Some(v) = t.get_str("endpoint") {
        cfg.tts.endpoint = v.to_string();
    }
    if let Some(v) = t.get_str("model") {
        cfg.tts.model = v.to_string();
    }
    if let Some(v) = t.get_str("voice") {
        cfg.tts.voice = v.to_string();
    }
    if let Some(v) = t.get_str("api_key") {
        cfg.tts.api_key = v.to_string();
    }
    if let Some(v) = t.get_str("api_key_env") {
        cfg.tts.api_key_env = v.to_string();
    }
    if let Some(v) = t.get_str("response_format") {
        match v.trim().to_ascii_lowercase().as_str() {
            "wav" => cfg.tts.response_format = TtsWireFormat::Wav,
            "pcm" => cfg.tts.response_format = TtsWireFormat::Pcm,
            _ => {}
        }
    }
    if let Some(v) = t.get_u32("speed_percent") {
        cfg.tts.speed_percent = v.clamp(50, 200);
    }
    if let Some(v) = t.get_u32("sample_rate") {
        cfg.tts.sample_rate = v.clamp(8_000, 48_000);
    }
    if let Some(v) = t.get_u32("timeout_ms") {
        cfg.tts.timeout_ms = v.clamp(1_000, 120_000);
    }
    if let Some(v) = t.get_str("playback_command") {
        cfg.tts.playback_command = v.to_string();
    }
    if let Some(v) = t.get_str("local_command") {
        cfg.tts.local_command = v.to_string();
    }
    if let Some(v) = t.get_str("sherpa_model_dir") {
        cfg.tts.sherpa_model_dir = v.to_string();
    }
    if let Some(v) = t.get_str("piper_model") {
        cfg.tts.piper_model = v.to_string();
    }
}

fn apply_opencoder(cfg: &mut VoiceOpencoderConfig, t: &Table) {
    if let Some(v) = t.get_bool("enabled") {
        cfg.opencoder.enabled = v;
    }
    if let Some(v) = t.get_str("command") {
        cfg.opencoder.command = v.to_string();
    }
    if let Some(v) = t.get_str("workdir") {
        cfg.opencoder.workdir = v.to_string();
    }
    if let Some(v) = t.get_str("env") {
        cfg.opencoder.env = v.to_string();
    }
    if let Some(v) = t.get_str("env_provider") {
        cfg.opencoder.env_provider = v.to_string();
    }
    if let Some(v) = t.get_str("env_base_url") {
        cfg.opencoder.env_base_url = v.to_string();
    }
    if let Some(v) = t.get_str("env_model") {
        cfg.opencoder.env_model = v.to_string();
    }
    if let Some(v) = t.get_str("env_api_key") {
        cfg.opencoder.env_api_key = v.to_string();
    }
    if let Some(v) = t.get_str("env_api_key_env") {
        cfg.opencoder.env_api_key_env = v.to_string();
    }
    if let Some(v) = t.get_u32("env_context_limit") {
        cfg.opencoder.env_context_limit = v;
    }
    if let Some(v) = t.get_str("model") {
        cfg.opencoder.model = v.to_string();
    }
    if let Some(v) = t.get_str("agent") {
        cfg.opencoder.agent = v.to_string();
    }
    if let Some(v) = t.get_str("system_prompt") {
        cfg.opencoder.system_prompt = v.to_string();
    }
    if let Some(v) = t.get_u32("silence_ms") {
        cfg.opencoder.silence_ms = v.clamp(200, 10_000);
    }
    if let Some(v) = t.get_u32("vad_threshold") {
        cfg.opencoder.vad_threshold = v.clamp(50, 10_000);
    }
    if let Some(v) = t.get_u32("min_speech_ms") {
        cfg.opencoder.min_speech_ms = v.clamp(60, 5_000);
    }
    if let Some(v) = t.get_u32("max_utterance_ms") {
        cfg.opencoder.max_utterance_ms = v.clamp(2_000, 120_000);
    }
    if let Some(v) = t.get_u32("timeout_ms") {
        cfg.opencoder.timeout_ms = v.clamp(5_000, 600_000);
    }
    if let Some(v) = t.get_bool("notify") {
        cfg.opencoder.notify = v;
    }
    if let Some(v) = t.get_bool("duplex") {
        cfg.opencoder.duplex = v;
    }
    if let Some(v) = t.get_str("aec_mode").and_then(AecMode::parse) {
        cfg.opencoder.aec_mode = v;
    }
    if let Some(v) = t.get_bool("barge_in") {
        cfg.opencoder.barge_in = v;
    }
    if let Some(v) = t.get_u32("barge_in_ms") {
        cfg.opencoder.barge_in_ms = v.clamp(60, 1_000);
    }
    if let Some(v) = t.get_u32("barge_in_threshold_boost") {
        cfg.opencoder.barge_in_threshold_boost = v.clamp(100, 400);
    }
    if let Some(v) = t.get_u32("echo_tail_ms") {
        cfg.opencoder.echo_tail_ms = v.min(1_500);
    }
    if let Some(v) = t.get_bool("speak_progress") {
        cfg.opencoder.speak_progress = v;
    }
}

/// Native `~/.config/xconsoler/opencoder.toml` path.
pub fn native_config_path() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            let p = home
                .join("Library")
                .join("Application Support")
                .join("xconsoler")
                .join("opencoder.toml");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    config_root().map(|dir| dir.join("xconsoler").join("opencoder.toml"))
}

fn legacy_ior_config_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if cfg!(target_os = "macos") {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            paths.push(
                home.join("Library")
                    .join("Application Support")
                    .join("ior")
                    .join("config.toml"),
            );
        }
    }
    if let Some(cfg_dir) = config_root() {
        paths.push(cfg_dir.join("fcitx5").join("ior").join("config.toml"));
        paths.push(cfg_dir.join("ior").join("config.toml"));
    }
    paths
}

fn config_root() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return Some(PathBuf::from(xdg));
        }
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_legacy_ior_and_native_sections() {
        let mut cfg = VoiceOpencoderConfig::default();
        let src = r#"
[voice]
capture_command = "pw-record"
live = true
live_interval_ms = 1500

[voice.asr]
engine = "remote"
fallback = true

[asr]
endpoint = "http://node02:8000/v1/audio/transcriptions"
language = "zh"

[tts]
enabled = true
engine = "espeak"
speed_percent = 120

[opencoder]
duplex = true
aec_mode = "pipewire"
silence_ms = 1200
notify = false
"#;
        apply_toml_str(&mut cfg, src).expect("parse");
        assert_eq!(cfg.voice.capture_command, "pw-record");
        assert_eq!(cfg.voice.live_interval_ms, 1500);
        assert_eq!(cfg.voice.asr.engine, EnginePolicy::Remote);
        assert_eq!(cfg.tts.engine, TtsPolicy::Espeak);
        assert_eq!(cfg.tts.speed_percent, 120);
        assert_eq!(cfg.opencoder.aec_mode, AecMode::Pipewire);
        assert_eq!(cfg.opencoder.silence_ms, 1200);
        assert!(!cfg.opencoder.notify);
    }
}
