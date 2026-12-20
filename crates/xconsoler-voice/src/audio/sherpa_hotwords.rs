//! Local `sherpa-onnx-offline` hotwords export & capability detection.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::temp_wav;

/// Default global `--hotwords-score` passed to `sherpa-onnx-offline`.
pub const DEFAULT_HOTWORDS_SCORE: f32 = 1.5;

/// Default cap on hotword lines exported into a `sherpa-onnx` hotwords file.
pub const DEFAULT_LOCAL_HOTWORDS_MAX: usize = 100;

/// One weighted personal-lexicon term for `sherpa-onnx` hotword boosting.
#[derive(Debug, Clone, PartialEq)]
pub struct SherpaHotwordEntry {
    pub term: String,
    pub score: f32,
}

/// Whether a local `sherpa-onnx-offline` model directory natively accepts
/// decoding-time `--hotwords-file` biasing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotwordSupport {
    Supported {
        modeling_unit: String,
        bpe_vocab: Option<PathBuf>,
    },
    Unsupported {
        reason: &'static str,
    },
}

impl HotwordSupport {
    pub fn is_supported(&self) -> bool {
        matches!(self, HotwordSupport::Supported { .. })
    }

    pub fn unsupported_reason(&self) -> Option<&'static str> {
        match self {
            HotwordSupport::Supported { .. } => None,
            HotwordSupport::Unsupported { reason } => Some(*reason),
        }
    }
}

/// Converts plain hotword strings into weighted entries with `default_score`.
pub fn entries_from_terms(terms: &[String], default_score: f32) -> Vec<SherpaHotwordEntry> {
    let score = (default_score.clamp(0.5, 5.0) * 10.0).round() / 10.0;
    terms
        .iter()
        .map(|term| SherpaHotwordEntry {
            term: term.clone(),
            score,
        })
        .collect()
}

/// Inspects `model_dir` for native `--hotwords-file` decoding bias support.
pub fn detect_model_support(model_dir: &Path) -> HotwordSupport {
    let mut has_encoder = false;
    let mut has_decoder = false;
    let mut has_joiner = false;
    let mut bpe_vocab: Option<PathBuf> = None;

    if let Ok(read_dir) = fs::read_dir(model_dir) {
        for entry in read_dir.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".onnx") {
                if name.starts_with("encoder") {
                    has_encoder = true;
                } else if name.starts_with("decoder") {
                    has_decoder = true;
                } else if name.starts_with("joiner") {
                    has_joiner = true;
                }
            } else if name == "bpe.vocab" {
                bpe_vocab = Some(entry.path());
            }
        }
    }

    if has_encoder && has_decoder && has_joiner {
        let modeling_unit = if bpe_vocab.is_some() {
            "cjkchar+bpe".to_string()
        } else {
            "cjkchar".to_string()
        };
        return HotwordSupport::Supported {
            modeling_unit,
            bpe_vocab,
        };
    }

    HotwordSupport::Unsupported {
        reason: "SenseVoice CTC models do not support sherpa-onnx --hotwords-file; \
                 personal lexicon biasing falls back to post-ASR correction",
    }
}

/// Formats personal-lexicon entries into `sherpa-onnx` `cjkchar` hotwords file format.
pub fn format_hotwords_file(entries: &[SherpaHotwordEntry], max_entries: usize) -> String {
    if max_entries == 0 || entries.is_empty() {
        return String::new();
    }
    let mut cleaned: Vec<(String, f32)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for entry in entries {
        let term: String = entry
            .term
            .chars()
            .filter(|c| !c.is_control() && *c != ':' && *c != '\t')
            .collect::<String>()
            .trim()
            .to_string();
        if term.is_empty() {
            continue;
        }
        let key = term.to_ascii_lowercase();
        if seen.insert(key) {
            let score = (entry.score.clamp(0.5, 5.0) * 10.0).round() / 10.0;
            cleaned.push((term, score));
        }
    }
    cleaned.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    cleaned.truncate(max_entries);

    let mut out = String::new();
    for (term, score) in cleaned {
        out.push_str(&format!("{term} :{score:.1}\n"));
    }
    out
}

/// Writes `content` to a mode-0600, process-unique temp file.
pub fn write_private_hotwords_file(content: &str) -> io::Result<PathBuf> {
    temp_wav::write_named("xconsoler-hotwords", "txt", content.as_bytes())
}

/// Appends `sherpa-onnx-offline` hotwords flags when supported.
pub fn append_hotwords_argv(
    argv: &mut Vec<String>,
    support: &HotwordSupport,
    hotwords_path: &Path,
    default_score: f32,
) -> bool {
    let HotwordSupport::Supported {
        modeling_unit,
        bpe_vocab,
    } = support
    else {
        return false;
    };
    let score = (default_score.clamp(0.5, 5.0) * 10.0).round() / 10.0;
    argv.push("--decoding-method=modified_beam_search".to_string());
    argv.push(format!("--modeling-unit={modeling_unit}"));
    if let Some(vocab) = bpe_vocab {
        argv.push(format!("--bpe-vocab={}", vocab.display()));
    }
    argv.push(format!("--hotwords-file={}", hotwords_path.display()));
    argv.push(format!("--hotwords-score={score:.1}"));
    true
}
