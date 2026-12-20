//! Traditional -> simplified hanzi conversion using vendored OpenCC tables
//! (Apache-2.0, `data/opencc/`).

use std::collections::HashMap;
use std::sync::OnceLock;

const TS_CHARACTERS: &str = include_str!("../data/opencc/TSCharacters.txt");
const TS_PHRASES: &str = include_str!("../data/opencc/TSPhrases.txt");

#[derive(Debug, Clone, Default)]
pub struct Simplifier {
    characters: HashMap<char, char>,
    phrases: HashMap<char, Vec<(String, String)>>,
}

/// Process-wide lazily initialized OpenCC t2s simplifier.
pub fn global() -> &'static Simplifier {
    static INST: OnceLock<Simplifier> = OnceLock::new();
    INST.get_or_init(|| from_sources(TS_CHARACTERS, TS_PHRASES).unwrap_or_default())
}

/// Converts traditional hanzi to simplified hanzi using the bundled OpenCC tables.
pub fn to_simplified(text: &str) -> String {
    simplify_text(global(), text)
}

/// Parses OpenCC `key<TAB>value(s)` tables.
pub fn from_sources(characters: &str, phrases: &str) -> Result<Simplifier, String> {
    let mut char_map = HashMap::new();
    for (line_no, key, value) in records(characters, "TSCharacters")? {
        let Some(from) = single_char(key) else {
            return Err(format!("TSCharacters line {line_no}: key '{key}'"));
        };
        let Some(to) = single_char(value) else {
            return Err(format!("TSCharacters line {line_no}: value '{value}'"));
        };
        char_map.insert(from, to);
    }
    let mut phrase_map: HashMap<char, Vec<(String, String)>> = HashMap::new();
    for (line_no, key, value) in records(phrases, "TSPhrases")? {
        let Some(first) = key.chars().next() else {
            return Err(format!("TSPhrases line {line_no}: empty key"));
        };
        if key.chars().count() < 2 {
            return Err(format!("TSPhrases line {line_no}: short key '{key}'"));
        }
        phrase_map
            .entry(first)
            .or_default()
            .push((key.to_string(), value.to_string()));
    }
    for list in phrase_map.values_mut() {
        list.sort_by(|a, b| {
            b.0.chars()
                .count()
                .cmp(&a.0.chars().count())
                .then_with(|| a.0.cmp(&b.0))
        });
    }
    Ok(Simplifier {
        characters: char_map,
        phrases: phrase_map,
    })
}

fn records<'a>(
    source: &'a str,
    table: &str,
) -> Result<impl Iterator<Item = (usize, &'a str, &'a str)> + 'a, String> {
    let mut parsed = Vec::new();
    for (index, raw_line) in source.lines().enumerate() {
        let line = raw_line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line_no = index + 1;
        let Some((key, values)) = line.split_once('\t') else {
            return Err(format!("{table} line {line_no}: missing tab"));
        };
        if key.is_empty() {
            return Err(format!("{table} line {line_no}: empty key"));
        }
        let Some(value) = values.split_whitespace().next() else {
            return Err(format!("{table} line {line_no}: empty value"));
        };
        parsed.push((line_no, key, value));
    }
    Ok(parsed.into_iter())
}

fn single_char(text: &str) -> Option<char> {
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) => Some(ch),
        _ => None,
    }
}

/// Converts traditional hanzi to simplified hanzi (ASCII passes through untouched).
pub fn simplify_text(simplifier: &Simplifier, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let phrase = simplifier
            .phrases
            .get(&first)
            .and_then(|list| list.iter().find(|(key, _)| rest.starts_with(key.as_str())));
        if let Some((key, value)) = phrase {
            out.push_str(value);
            rest = &rest[key.len()..];
        } else {
            out.push(simplifier.characters.get(&first).copied().unwrap_or(first));
            rest = &rest[first.len_utf8()..];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_simplifier_normalizes_asr_transcripts() {
        let s = global();
        assert_eq!(simplify_text(s, "今天天氣不錯，打開瀏覽器"), "今天天气不错，打开浏览器");
        assert_eq!(simplify_text(s, "乾隆乾杯"), "乾隆干杯");
    }
}
