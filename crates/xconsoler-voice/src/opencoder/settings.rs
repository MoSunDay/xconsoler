//! Frozen settings snapshots for the continuous OpenCoder full-duplex runtime.

use std::path::PathBuf;
use std::sync::Arc;

use crate::audio::asr::AsrSettings;
use crate::audio::capture;
use crate::audio::engine::{self, EngineConfig, EngineOptions};
use crate::audio::pipewire_aec::AecPreference;
use crate::audio::sensevoice::SenseVoiceConfig;
use crate::audio::tts_engine::{self, TtsEngineConfig, TtsEngineOptions};
use crate::audio::tts_remote::RemoteTtsSettings;
use crate::config::lexicon::{self, VoiceLexicon};
use crate::config::{AecMode, VoiceOpencoderConfig};
use crate::net::auth::Secret;

use super::oc_env;

/// Frozen `[voice]` + `[asr]` settings handed to worker threads.
#[derive(Debug, Clone)]
pub struct VoiceSettings {
    pub capture_command: String,
    pub sample_rate: u32,
    pub live: bool,
    pub live_interval_ms: u32,
    pub lexicon_correction: bool,
    pub asr: Vec<EngineConfig>,
    pub lexicon: Option<Arc<VoiceLexicon>>,
}

/// Frozen `[opencoder]` + `[tts]` settings handed to worker threads.
#[derive(Debug, Clone)]
pub struct OpencoderSettings {
    pub enabled: bool,
    pub command_argv: Vec<String>,
    pub workdir: PathBuf,
    pub uses_dedicated_env: bool,
    pub env_spec: oc_env::DedicatedEnvSpec,
    pub model: String,
    pub agent: String,
    pub system_prompt: String,
    pub silence_ms: u32,
    pub vad_threshold: u32,
    pub min_speech_ms: u32,
    pub max_utterance_ms: u32,
    pub timeout_ms: u64,
    pub notify: bool,
    pub duplex: bool,
    pub aec_mode: AecPreference,
    pub barge_in: bool,
    pub barge_in_ms: u32,
    pub barge_in_threshold_boost: u32,
    pub echo_tail_ms: u32,
    pub speak_progress: bool,
    pub tts_enabled: bool,
    pub tts_chain: Vec<TtsEngineConfig>,
    pub tts_playback_command: String,
}

/// True when full-duplex streaming TTS + AEC is genuinely active for this session.
pub fn duplex_active(oc: &OpencoderSettings) -> bool {
    oc.duplex && oc.tts_enabled && !oc.tts_chain.is_empty()
}

/// Freezes both [`OpencoderSettings`] and [`VoiceSettings`] from merged config.
pub fn freeze_settings(config: &VoiceOpencoderConfig) -> (OpencoderSettings, VoiceSettings) {
    let voice = voice_settings_from_config(config);
    let oc = opencoder_settings_from_config(config);
    (oc, voice)
}

pub fn voice_settings_from_config(config: &VoiceOpencoderConfig) -> VoiceSettings {
    let v = &config.voice;
    let a = &config.asr;
    let asr_chain = engine::resolve_chain(&EngineOptions {
        policy: v.asr.engine,
        fallback: v.asr.fallback,
        sensevoice: SenseVoiceConfig {
            command: v.asr.sensevoice_command.clone(),
            model_dir: v.asr.sensevoice_model_dir.clone(),
            num_threads: v.asr.sensevoice_threads,
            timeout_ms: u64::from(v.asr.timeout_ms),
        },
        remote: AsrSettings {
            endpoint: a.endpoint.clone(),
            model: a.model.clone(),
            language: a.language.clone(),
            timeout_ms: u64::from(a.timeout_ms),
            api_key: Secret::new(a.api_key.clone()),
            api_key_env: a.api_key_env.clone(),
            hotwords_mode: a.hotwords_mode,
            hotwords_max_count: a.hotwords_max_count as usize,
        },
    });
    VoiceSettings {
        capture_command: v.capture_command.clone(),
        sample_rate: v.sample_rate,
        live: v.live,
        live_interval_ms: v.live_interval_ms,
        lexicon_correction: v.lexicon_correction,
        asr: asr_chain,
        lexicon: lexicon::load_default_lexicon(),
    }
}

pub fn opencoder_settings_from_config(config: &VoiceOpencoderConfig) -> OpencoderSettings {
    let oc = &config.opencoder;
    let tts = &config.tts;
    let command_argv = parse_command_argv(&oc.command);
    let uses_dedicated_env = oc.workdir.trim().is_empty();
    let workdir = resolve_workdir(&oc.workdir);
    let env_spec = oc_env::DedicatedEnvSpec {
        env_name: oc.env.trim().to_string(),
        provider: oc.env_provider.trim().to_string(),
        base_url: oc.env_base_url.trim().to_string(),
        model: oc.env_model.trim().to_string(),
        api_key: oc.env_api_key.trim().to_string(),
        api_key_env: oc.env_api_key_env.trim().to_string(),
        context_limit: oc.env_context_limit,
    };
    let tts_chain = tts_engine::resolve_tts_chain(&TtsEngineOptions {
        enabled: tts.enabled,
        policy: tts.engine,
        fallback: tts.fallback,
        remote: RemoteTtsSettings {
            endpoint: tts.endpoint.clone(),
            model: tts.model.clone(),
            voice: tts.voice.clone(),
            api_key: Secret::new(tts.api_key.clone()),
            api_key_env: tts.api_key_env.clone(),
            format: tts.response_format,
            speed_percent: tts.speed_percent,
            sample_rate: tts.sample_rate,
            timeout_ms: u64::from(tts.timeout_ms),
        },
        local_command: tts.local_command.clone(),
        sherpa_model_dir: tts.sherpa_model_dir.clone(),
        piper_model: tts.piper_model.clone(),
    });
    OpencoderSettings {
        enabled: oc.enabled,
        command_argv,
        workdir,
        uses_dedicated_env,
        env_spec,
        model: oc.model.trim().to_string(),
        agent: oc.agent.trim().to_string(),
        system_prompt: oc.system_prompt.trim().to_string(),
        silence_ms: oc.silence_ms,
        vad_threshold: oc.vad_threshold,
        min_speech_ms: oc.min_speech_ms,
        max_utterance_ms: oc.max_utterance_ms,
        timeout_ms: u64::from(oc.timeout_ms),
        notify: oc.notify,
        duplex: oc.duplex,
        aec_mode: map_aec_mode(oc.aec_mode),
        barge_in: oc.barge_in,
        barge_in_ms: oc.barge_in_ms,
        barge_in_threshold_boost: oc.barge_in_threshold_boost,
        echo_tail_ms: oc.echo_tail_ms,
        speak_progress: oc.speak_progress,
        tts_enabled: tts.enabled,
        tts_chain,
        tts_playback_command: tts.playback_command.trim().to_string(),
    }
}

fn map_aec_mode(mode: AecMode) -> AecPreference {
    match mode {
        AecMode::Auto => AecPreference::Auto,
        AecMode::Pipewire => AecPreference::Pipewire,
        AecMode::Software => AecPreference::Software,
        AecMode::Off => AecPreference::Off,
    }
}

pub fn parse_command_argv(spec: &str) -> Vec<String> {
    let argv: Vec<String> = spec.split_whitespace().map(String::from).collect();
    if argv.is_empty() {
        vec!["opencoder".to_string()]
    } else {
        argv
    }
}

pub fn resolve_workdir(spec: &str) -> PathBuf {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return oc_env::default_ui_workspace_dir();
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if trimmed == "~" {
        return home.unwrap_or_else(|| PathBuf::from(trimmed));
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Some(h) = home {
            return h.join(rest);
        }
    }
    PathBuf::from(trimmed)
}

/// Validates that OpenCoder CLI voice mode can launch with `oc` and `voice`.
pub fn preflight_check(oc: &OpencoderSettings, voice: &VoiceSettings) -> Result<(), String> {
    if !oc.enabled {
        return Err("opencoder voice mode disabled (opencoder.enabled = false)".to_string());
    }
    if voice.asr.is_empty() {
        return Err("no ASR engine available (configure [asr] or install SenseVoice)".to_string());
    }
    let cmd_bin = oc
        .command_argv
        .first()
        .map(String::as_str)
        .unwrap_or("opencoder");
    if capture::find_in_path(cmd_bin).is_none() {
        return Err(format!("opencoder CLI '{cmd_bin}' not found on PATH"));
    }
    Ok(())
}
