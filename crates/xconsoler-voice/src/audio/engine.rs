//! ASR engine selection: pure data enum plus fallback chain executor.

use super::asr::{self, AsrRequestOptions, AsrSettings};
use super::sensevoice::{self, SenseVoiceConfig, SenseVoiceSettings};
use super::sherpa_hotwords;

/// `voice.asr.engine`: which engine(s) to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EnginePolicy {
    #[default]
    Auto,
    SenseVoice,
    Remote,
}

impl EnginePolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            EnginePolicy::Auto => "auto",
            EnginePolicy::SenseVoice => "sensevoice",
            EnginePolicy::Remote => "remote",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(EnginePolicy::Auto),
            "sensevoice" => Some(EnginePolicy::SenseVoice),
            "remote" => Some(EnginePolicy::Remote),
            _ => None,
        }
    }
}

/// One frozen ASR engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineConfig {
    SenseVoice(SenseVoiceSettings),
    Remote(AsrSettings),
}

impl EngineConfig {
    pub fn label(&self) -> &'static str {
        match self {
            EngineConfig::SenseVoice(_) => "sensevoice",
            EngineConfig::Remote(_) => "remote",
        }
    }
}

/// Inputs to [`resolve_chain`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineOptions {
    pub policy: EnginePolicy,
    pub fallback: bool,
    pub sensevoice: SenseVoiceConfig,
    pub remote: AsrSettings,
}

/// Resolves policy + host probes into an ordered engine chain.
pub fn resolve_chain(options: &EngineOptions) -> Vec<EngineConfig> {
    let local = sensevoice::resolve(&options.sensevoice);
    match options.policy {
        EnginePolicy::Remote => vec![EngineConfig::Remote(options.remote.clone())],
        EnginePolicy::SenseVoice => match local {
            Some(local) => with_optional_remote(local, options),
            None if options.fallback => vec![EngineConfig::Remote(options.remote.clone())],
            None => Vec::new(),
        },
        EnginePolicy::Auto => match local {
            Some(local) => with_optional_remote(local, options),
            None => vec![EngineConfig::Remote(options.remote.clone())],
        },
    }
}

fn with_optional_remote(local: SenseVoiceSettings, options: &EngineOptions) -> Vec<EngineConfig> {
    let mut chain = vec![EngineConfig::SenseVoice(local)];
    if options.fallback {
        chain.push(EngineConfig::Remote(options.remote.clone()));
    }
    chain
}

/// `"sensevoice -> remote"` summary string.
pub fn chain_summary(chain: &[EngineConfig]) -> String {
    chain
        .iter()
        .map(EngineConfig::label)
        .collect::<Vec<_>>()
        .join(" -> ")
}

/// One successful transcription plus degradation lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transcription {
    pub text: String,
    pub journal: Vec<String>,
}

/// Runs the chain with optional per-request prompt and hotwords plus cancel polling.
pub fn transcribe_best_with_options_and_cancel<F: Fn() -> bool>(
    chain: &[EngineConfig],
    wav: &[u8],
    options: &AsrRequestOptions<'_>,
    cancelled: &F,
) -> Result<Transcription, String> {
    if chain.is_empty() {
        return Err("no ASR engine available".to_string());
    }
    let mut journal = Vec::new();
    let mut failures = Vec::new();
    for (idx, engine) in chain.iter().enumerate() {
        if cancelled() {
            return Err("cancelled".to_string());
        }
        let result = match engine {
            EngineConfig::SenseVoice(settings) => {
                let hw = sherpa_hotwords::entries_from_terms(
                    options.hotwords,
                    sherpa_hotwords::DEFAULT_HOTWORDS_SCORE,
                );
                sensevoice::transcribe_with_hotwords_and_cancel(settings, wav, &hw, cancelled)
            }
            EngineConfig::Remote(settings) => {
                asr::transcribe_with_options_and_cancel(settings, wav, options, cancelled)
            }
        };
        if cancelled() {
            return Err("cancelled".to_string());
        }
        match result {
            Ok(text) if !text.trim().is_empty() => {
                return Ok(Transcription { text, journal });
            }
            Ok(_) => {
                let failure = format!("asr engine {}: empty transcript", engine.label());
                record_failure(failure, idx, chain, &mut journal, &mut failures);
            }
            Err(err) => {
                let failure = format!("asr engine {}: {err}", engine.label());
                record_failure(failure, idx, chain, &mut journal, &mut failures);
            }
        }
    }
    Err(format!("all ASR engines failed: {}", failures.join("; ")))
}

fn record_failure(
    failure: String,
    idx: usize,
    chain: &[EngineConfig],
    journal: &mut Vec<String>,
    failures: &mut Vec<String>,
) {
    match chain.get(idx + 1) {
        Some(next) => journal.push(format!("{failure}; fallback -> {}", next.label())),
        None => journal.push(failure.clone()),
    }
    failures.push(failure);
}
