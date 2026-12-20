//! Lightweight read-only personal lexicon loader for ASR hotwords and
//! deterministic L1 alias correction (compatible with `ior`'s `lexicon.tsv`).

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

/// Immutable lexicon snapshot shared across live/final ASR threads.
#[derive(Debug, Clone, Default)]
pub struct VoiceLexicon {
    /// Ordered hotword terms eligible for ASR biasing (pinned & highest priority first).
    pub hotwords: Vec<String>,
    /// Deterministic `(alias, canonical_term)` pairs sorted longest-alias-first.
    pub alias_rules: Vec<(String, String)>,
}

/// Loads the optional personal lexicon TSV from `xconsoler` or `ior` user data dirs.
pub fn load_default_lexicon() -> Option<Arc<VoiceLexicon>> {
    for path in candidate_lexicon_paths() {
        if path.is_file() {
            if let Ok(raw) = fs::read_to_string(&path) {
                let lex = parse_lexicon_tsv(&raw);
                if !lex.hotwords.is_empty() || !lex.alias_rules.is_empty() {
                    return Some(Arc::new(lex));
                }
            }
        }
    }
    None
}

/// Parses `# ior lexicon v1` TSV rows (`term\treading\taliases\tscopes\tpriority\tpinned\tdescription`).
pub fn parse_lexicon_tsv(raw: &str) -> VoiceLexicon {
    let mut ranked: Vec<(bool, u32, String)> = Vec::new();
    let mut alias_rules: Vec<(String, String)> = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        let term = cols.first().map(|s| s.trim()).unwrap_or("");
        if term.is_empty() {
            continue;
        }
        let aliases_raw = cols.get(2).map(|s| s.trim()).unwrap_or("");
        let scopes = cols.get(3).map(|s| s.trim()).unwrap_or("voice_asr");
        let priority = cols
            .get(4)
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(100);
        let pinned = cols
            .get(5)
            .map(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);

        let voice_enabled = scopes.is_empty()
            || scopes
                .split(',')
                .any(|sc| matches!(sc.trim(), "voice_asr" | "voice" | "all" | "*"));
        if !voice_enabled {
            continue;
        }
        ranked.push((pinned, priority, term.to_string()));
        for alias in aliases_raw.split([',', '，', '|']) {
            let a = alias.trim();
            if a.chars().count() >= 2 && a != term {
                alias_rules.push((a.to_string(), term.to_string()));
            }
        }
    }

    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    let mut hotwords = Vec::with_capacity(ranked.len());
    for (_, _, term) in ranked {
        if !hotwords.contains(&term) {
            hotwords.push(term);
        }
    }
    alias_rules.sort_by(|a, b| {
        b.0.chars()
            .count()
            .cmp(&a.0.chars().count())
            .then_with(|| a.0.cmp(&b.0))
    });
    alias_rules.dedup_by(|a, b| a.0 == b.0);

    VoiceLexicon {
        hotwords,
        alias_rules,
    }
}

/// Applies `t2s` simplification followed by deterministic L1 alias correction.
pub fn postprocess_transcript(
    lexicon_correction: bool,
    lexicon: Option<&VoiceLexicon>,
    raw: &str,
) -> String {
    let mut text = crate::t2s::to_simplified(raw.trim());
    if !lexicon_correction {
        return text;
    }
    let Some(lex) = lexicon else {
        return text;
    };
    for (alias, canonical) in &lex.alias_rules {
        if text.contains(alias.as_str()) {
            text = text.replace(alias.as_str(), canonical.as_str());
        }
    }
    text
}

fn candidate_lexicon_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if cfg!(target_os = "macos") {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            out.push(
                home.join("Library")
                    .join("Application Support")
                    .join("xconsoler")
                    .join("lexicon.tsv"),
            );
            out.push(
                home.join("Library")
                    .join("Application Support")
                    .join("ior")
                    .join("lexicon.tsv"),
            );
        }
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.trim().is_empty() {
            let base = PathBuf::from(xdg);
            out.push(base.join("xconsoler/lexicon.tsv"));
            out.push(base.join("fcitx5/ior/lexicon.tsv"));
            out.push(base.join("ior/lexicon.tsv"));
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let base = home.join(".local/share");
        out.push(base.join("xconsoler/lexicon.tsv"));
        out.push(base.join("fcitx5/ior/lexicon.tsv"));
        out.push(base.join("ior/lexicon.tsv"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tsv_hotwords_and_replaces_aliases() {
        let tsv = "# ior lexicon v1\nOpenCoder\t\t欧盆口德,open coder\tvoice_asr\t200\ttrue\t\nWayfire\t\t歪火\tvoice_asr\t100\tfalse\t\n";
        let lex = parse_lexicon_tsv(tsv);
        assert_eq!(lex.hotwords, vec!["OpenCoder", "Wayfire"]);
        let fixed = postprocess_transcript(true, Some(&lex), "讓歐盆口德打開歪火");
        assert_eq!(fixed, "让OpenCoder打开Wayfire");
    }
}
