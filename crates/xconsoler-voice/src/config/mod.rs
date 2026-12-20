//! Zero-dependency configuration and optional personal-lexicon loading for
//! `xconsoler-voice` full-duplex OpenCoder voice sessions.

pub mod lexicon;
pub mod load;
pub mod toml_lex;
pub mod toml_parse;

use crate::audio::asr_hotwords::HotwordsMode;
use crate::audio::engine::EnginePolicy;
use crate::audio::tts_engine::TtsPolicy;
use crate::audio::tts_remote::TtsWireFormat;

/// Acoustic echo cancellation mode for full-duplex voice sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AecMode {
    #[default]
    Auto,
    Pipewire,
    Software,
    Off,
}

impl AecMode {
    pub fn as_str(self) -> &'static str {
        match self {
            AecMode::Auto => "auto",
            AecMode::Pipewire => "pipewire",
            AecMode::Software => "software",
            AecMode::Off => "off",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(AecMode::Auto),
            "pipewire" => Some(AecMode::Pipewire),
            "software" => Some(AecMode::Software),
            "off" => Some(AecMode::Off),
            _ => None,
        }
    }
}

/// `[voice]` capture knobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceCaptureCfg {
    pub capture_command: String,
    pub sample_rate: u32,
    pub live: bool,
    pub live_interval_ms: u32,
    pub lexicon_correction: bool,
    pub asr: VoiceAsrCfg,
}

impl Default for VoiceCaptureCfg {
    fn default() -> Self {
        VoiceCaptureCfg {
            capture_command: "auto".to_string(),
            sample_rate: 16_000,
            live: true,
            live_interval_ms: 2_000,
            lexicon_correction: true,
            asr: VoiceAsrCfg::default(),
        }
    }
}

/// `[voice.asr]` engine selection and local SenseVoice knobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceAsrCfg {
    pub engine: EnginePolicy,
    pub fallback: bool,
    pub sensevoice_command: String,
    pub sensevoice_model_dir: String,
    pub sensevoice_threads: u32,
    pub timeout_ms: u32,
}

impl Default for VoiceAsrCfg {
    fn default() -> Self {
        VoiceAsrCfg {
            engine: EnginePolicy::Auto,
            fallback: true,
            sensevoice_command: "auto".to_string(),
            sensevoice_model_dir: "auto".to_string(),
            sensevoice_threads: 2,
            timeout_ms: 20_000,
        }
    }
}

/// `[asr]` remote OpenAI-compatible transcription service.
#[derive(Clone, PartialEq, Eq)]
pub struct AsrCfg {
    pub endpoint: String,
    pub model: String,
    pub api_key: String,
    pub api_key_env: String,
    pub language: String,
    pub timeout_ms: u32,
    pub hotwords_mode: HotwordsMode,
    pub hotwords_max_count: u32,
}

impl Default for AsrCfg {
    fn default() -> Self {
        AsrCfg {
            endpoint: "http://node02:8000/v1/audio/transcriptions".to_string(),
            model: "auto".to_string(),
            api_key: String::new(),
            api_key_env: "IOR_ASR_API_KEY".to_string(),
            language: "zh".to_string(),
            timeout_ms: 15_000,
            hotwords_mode: HotwordsMode::Auto,
            hotwords_max_count: 50,
        }
    }
}

impl std::fmt::Debug for AsrCfg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AsrCfg")
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("api_key", &secret_marker(&self.api_key))
            .field("api_key_env", &self.api_key_env)
            .field("language", &self.language)
            .field("timeout_ms", &self.timeout_ms)
            .field("hotwords_mode", &self.hotwords_mode)
            .field("hotwords_max_count", &self.hotwords_max_count)
            .finish()
    }
}

/// `[tts]` speech synthesis and playback chain settings.
#[derive(Clone, PartialEq, Eq)]
pub struct TtsCfg {
    pub enabled: bool,
    pub engine: TtsPolicy,
    pub fallback: bool,
    pub endpoint: String,
    pub model: String,
    pub voice: String,
    pub api_key: String,
    pub api_key_env: String,
    pub response_format: TtsWireFormat,
    pub speed_percent: u32,
    pub sample_rate: u32,
    pub timeout_ms: u32,
    pub playback_command: String,
    pub local_command: String,
    pub sherpa_model_dir: String,
    pub piper_model: String,
}

impl Default for TtsCfg {
    fn default() -> Self {
        TtsCfg {
            enabled: true,
            engine: TtsPolicy::Auto,
            fallback: true,
            endpoint: String::new(),
            model: "tts-1".to_string(),
            voice: "zh".to_string(),
            api_key: String::new(),
            api_key_env: "IOR_TTS_API_KEY".to_string(),
            response_format: TtsWireFormat::Wav,
            speed_percent: 100,
            sample_rate: 24_000,
            timeout_ms: 15_000,
            playback_command: "auto".to_string(),
            local_command: "auto".to_string(),
            sherpa_model_dir: "auto".to_string(),
            piper_model: "auto".to_string(),
        }
    }
}

impl std::fmt::Debug for TtsCfg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TtsCfg")
            .field("enabled", &self.enabled)
            .field("engine", &self.engine)
            .field("fallback", &self.fallback)
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("voice", &self.voice)
            .field("api_key", &secret_marker(&self.api_key))
            .field("api_key_env", &self.api_key_env)
            .field("response_format", &self.response_format)
            .field("speed_percent", &self.speed_percent)
            .field("sample_rate", &self.sample_rate)
            .field("timeout_ms", &self.timeout_ms)
            .field("playback_command", &self.playback_command)
            .field("local_command", &self.local_command)
            .field("sherpa_model_dir", &self.sherpa_model_dir)
            .field("piper_model", &self.piper_model)
            .finish()
    }
}

/// `[opencoder]` hands-free voice-to-OpenCoder CLI execution controls.
#[derive(Clone, PartialEq, Eq)]
pub struct OpencoderCfg {
    pub enabled: bool,
    pub command: String,
    pub workdir: String,
    pub env: String,
    pub env_provider: String,
    pub env_base_url: String,
    pub env_model: String,
    pub env_api_key: String,
    pub env_api_key_env: String,
    pub env_context_limit: u32,
    pub model: String,
    pub agent: String,
    pub system_prompt: String,
    pub silence_ms: u32,
    pub vad_threshold: u32,
    pub min_speech_ms: u32,
    pub max_utterance_ms: u32,
    pub timeout_ms: u32,
    pub notify: bool,
    pub duplex: bool,
    pub aec_mode: AecMode,
    pub barge_in: bool,
    pub barge_in_ms: u32,
    pub barge_in_threshold_boost: u32,
    pub echo_tail_ms: u32,
    pub speak_progress: bool,
}

impl Default for OpencoderCfg {
    fn default() -> Self {
        OpencoderCfg {
            enabled: true,
            command: "opencoder".to_string(),
            workdir: String::new(),
            env: "ior-desktop-ui".to_string(),
            env_provider: "node03-qwen4".to_string(),
            env_base_url: "http://node03:9001/v1".to_string(),
            env_model: "Qwen4-35B-A3B-FP8".to_string(),
            env_api_key: String::new(),
            env_api_key_env: String::new(),
            env_context_limit: 312_000,
            model: String::new(),
            agent: String::new(),
            system_prompt: String::new(),
            silence_ms: 1_500,
            vad_threshold: 450,
            min_speech_ms: 300,
            max_utterance_ms: 30_000,
            timeout_ms: 180_000,
            notify: false,
            duplex: true,
            aec_mode: AecMode::Auto,
            barge_in: true,
            barge_in_ms: 160,
            barge_in_threshold_boost: 180,
            echo_tail_ms: 250,
            speak_progress: false,
        }
    }
}

impl std::fmt::Debug for OpencoderCfg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpencoderCfg")
            .field("enabled", &self.enabled)
            .field("command", &self.command)
            .field("workdir", &self.workdir)
            .field("env", &self.env)
            .field("env_provider", &self.env_provider)
            .field("env_base_url", &self.env_base_url)
            .field("env_model", &self.env_model)
            .field("env_api_key", &secret_marker(&self.env_api_key))
            .field("env_api_key_env", &self.env_api_key_env)
            .field("env_context_limit", &self.env_context_limit)
            .field("model", &self.model)
            .field("agent", &self.agent)
            .field("silence_ms", &self.silence_ms)
            .field("vad_threshold", &self.vad_threshold)
            .field("duplex", &self.duplex)
            .field("aec_mode", &self.aec_mode)
            .field("barge_in", &self.barge_in)
            .field("notify", &self.notify)
            .finish()
    }
}

/// Complete layered voice-OpenCoder configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VoiceOpencoderConfig {
    pub voice: VoiceCaptureCfg,
    pub asr: AsrCfg,
    pub tts: TtsCfg,
    pub opencoder: OpencoderCfg,
}

fn secret_marker(s: &str) -> &'static str {
    if s.trim().is_empty() {
        "<unset>"
    } else {
        "<set>"
    }
}
