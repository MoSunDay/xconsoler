//! Engine-aware remote ASR hotword injection helpers (pure functions).

use std::collections::HashSet;

use super::asr::AsrSettings;

pub const DEFAULT_HOTWORDS_MAX_COUNT: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HotwordsMode {
    #[default]
    Auto,
    Hotwords,
    Prompt,
    Off,
}

impl HotwordsMode {
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "auto" => Some(HotwordsMode::Auto),
            "hotwords" => Some(HotwordsMode::Hotwords),
            "prompt" => Some(HotwordsMode::Prompt),
            "off" => Some(HotwordsMode::Off),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AsrRequestOptions<'a> {
    pub prompt: &'a str,
    pub hotwords: &'a [String],
}

pub fn resolve_effective_mode(mode: HotwordsMode, model: &str) -> HotwordsMode {
    match mode {
        HotwordsMode::Auto => {
            if model_supports_hotwords_field(model) {
                HotwordsMode::Hotwords
            } else {
                HotwordsMode::Off
            }
        }
        other => other,
    }
}

pub fn model_supports_hotwords_field(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    lower.contains("fun-asr") || lower.contains("funasr") || lower.contains("paraformer")
}

pub fn format_hotwords(terms: &[String], max_count: usize) -> String {
    if max_count == 0 || terms.is_empty() {
        return String::new();
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in terms {
        if out.len() >= max_count {
            break;
        }
        let cleaned: String = raw
            .chars()
            .filter(|c| !c.is_control())
            .collect::<String>()
            .trim()
            .to_string();
        if cleaned.is_empty() {
            continue;
        }
        if seen.insert(cleaned.to_ascii_lowercase()) {
            out.push(cleaned);
        }
    }
    out.join(" ")
}

pub fn apply_request_options(
    fields: &mut Vec<(String, String)>,
    settings: &AsrSettings,
    options: &AsrRequestOptions<'_>,
) {
    let base_prompt = options.prompt.trim();
    let effective = resolve_effective_mode(settings.hotwords_mode, &settings.model);
    let formatted_hotwords = match effective {
        HotwordsMode::Hotwords | HotwordsMode::Prompt => {
            format_hotwords(options.hotwords, settings.hotwords_max_count)
        }
        HotwordsMode::Auto | HotwordsMode::Off => String::new(),
    };

    match effective {
        HotwordsMode::Hotwords => {
            if !base_prompt.is_empty() {
                fields.push(("prompt".to_string(), base_prompt.to_string()));
            }
            if !formatted_hotwords.is_empty() {
                fields.push(("hotwords".to_string(), formatted_hotwords));
            }
        }
        HotwordsMode::Prompt => {
            let combined = match (base_prompt.is_empty(), formatted_hotwords.is_empty()) {
                (true, true) => String::new(),
                (false, true) => base_prompt.to_string(),
                (true, false) => formatted_hotwords,
                (false, false) => format!("{base_prompt} {formatted_hotwords}"),
            };
            if !combined.is_empty() {
                fields.push(("prompt".to_string(), combined));
            }
        }
        HotwordsMode::Auto | HotwordsMode::Off => {
            if !base_prompt.is_empty() {
                fields.push(("prompt".to_string(), base_prompt.to_string()));
            }
        }
    }
}
