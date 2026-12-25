//! Installed applications: reading desktop entries and matching a name.
//!
//! The `app` alias resolves its input against what the desktop menu would
//! show. Reading the files is the cheap half ([`scan`]); [`keys`] is what
//! makes a name reachable the way a launcher user types it (initials, no
//! punctuation, pinyin), and [`score`]/[`best`] keep the ranking predictable
//! so the caller can either launch one match or report the ambiguity.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::pinyin;

mod cache;
mod scan;

pub use scan::{on_path, scan};

/// One installed application, as read from disk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Desktop id: file name minus ".desktop" (`org.gnome.Nautilus`).
    pub id: String,
    /// Full path to the `.desktop` file (the `.app` bundle on macOS).
    pub path: PathBuf,
    /// Display label: `Name[<locale>]` when present, else `Name`, else the id.
    pub name: String,
    /// The plain name and the translations that fit the user's locale.
    pub names: Vec<String>,
    /// Raw `Exec=` value (`/usr/bin/code %F`), field codes included.
    pub exec: Option<String>,
    /// `Keywords` values (plain and the user's locale), split on `;`.
    pub keywords: Vec<String>,
    /// `NoDisplay=true` or `Hidden=true`.
    pub no_display: bool,
    /// Lowercase match keys for this entry, computed once at parse time by
    /// [`keys`] (see [`keys`] for what they spell).
    pub keys: Vec<String>,
}

/// Parse one `.desktop` file into an [`Entry`]. Unknown and malformed lines
/// are ignored, so a partially understood file still answers to the keys it
/// does carry.
pub fn parse(text: &str, id: &str, path: &Path) -> Entry {
    parse_with_locale(text, id, path, locale().as_deref())
}

/// [`parse`] with an explicit locale, so the process-global environment
/// lookup stays out of the unit tests.
///
/// Only the plain name and the translations for the user's locale are kept:
/// a file lists ninety-odd locales, and each of them would otherwise answer
/// in its own spelling (the Japanese `詳細` spells `xx`) and hide the app the
/// user actually meant.
fn parse_with_locale(text: &str, id: &str, path: &Path, locale: Option<&str>) -> Entry {
    entry_from(collect(text, locale), id, path)
}

/// Every `[Desktop Entry]` field read in one pass over the file, before the
/// menu rules (label choice, visibility) are applied. Splitting the read
/// from the post-processing lets the scanner filter on the raw fields
/// without walking the text twice.
struct Raw {
    /// `Name[<locale>]`, the exact-locale translation.
    localized: Option<String>,
    /// `Name[<language>]`, the bare-language fallback translation.
    language: Option<String>,
    /// The plain `Name`.
    plain: Option<String>,
    /// `Keywords` values (plain and the user's locale), split on `;`.
    keywords: Vec<String>,
    /// Raw `Exec=` value, field codes included.
    exec: Option<String>,
    /// `NoDisplay=true`.
    no_display: bool,
    /// `Hidden=true`.
    hidden: bool,
    /// `DBusActivatable=true`.
    dbus: bool,
    /// First `TryExec=` value, when the key is present.
    try_exec: Option<String>,
}

/// Read every `[Desktop Entry]` field `text` carries, in a single pass.
/// Booleans OR across occurrences, later `Name`/`Exec` lines overwrite
/// earlier ones, keywords accumulate, and only the first `TryExec` counts.
fn collect(text: &str, locale: Option<&str>) -> Raw {
    let mut raw = Raw {
        localized: None,
        language: None,
        plain: None,
        keywords: Vec::new(),
        exec: None,
        no_display: false,
        hidden: false,
        dbus: false,
        try_exec: None,
    };
    for line in entry_lines(text) {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if key == "Name" {
            raw.plain = Some(value.to_string());
        } else if let Some(tag) = key.strip_prefix("Name[").and_then(|k| k.strip_suffix(']')) {
            if Some(tag) == locale {
                raw.localized = Some(value.to_string());
            } else if raw.language.is_none() && wanted_tag(locale, tag) {
                raw.language = Some(value.to_string());
            }
        } else if key == "Keywords"
            || key
                .strip_prefix("Keywords[")
                .and_then(|k| k.strip_suffix(']'))
                .is_some_and(|tag| wanted_tag(locale, tag))
        {
            for word in value.split(';').map(str::trim).filter(|w| !w.is_empty()) {
                raw.keywords.push(word.to_string());
            }
        } else if key == "Exec" {
            raw.exec = Some(value.to_string());
        } else if key == "TryExec" {
            if raw.try_exec.is_none() {
                raw.try_exec = Some(value.to_string());
            }
        } else if key == "NoDisplay" {
            raw.no_display |= value.eq_ignore_ascii_case("true");
        } else if key == "Hidden" {
            raw.hidden |= value.eq_ignore_ascii_case("true");
        } else if key == "DBusActivatable" {
            raw.dbus |= value.eq_ignore_ascii_case("true");
        }
    }
    raw
}

/// Turn the one-pass read into an [`Entry`]: pick the label, keep the
/// user-reachable names, fold the visibility flags, and precompute the
/// match keys so [`score`] never rebuilds them per query.
fn entry_from(raw: Raw, id: &str, path: &Path) -> Entry {
    let localized = non_empty(raw.localized);
    let language = non_empty(raw.language);
    let plain = non_empty(raw.plain);
    let label = localized.or(language).or(plain.clone());
    let mut names: Vec<String> = Vec::new();
    if let Some(label) = label.clone() {
        push_unique(&mut names, &label);
    }
    if let Some(plain) = plain {
        push_unique(&mut names, &plain);
    }
    let mut entry = Entry {
        id: id.to_string(),
        path: path.to_path_buf(),
        name: label.unwrap_or_else(|| id.to_string()),
        names,
        exec: raw.exec,
        keywords: raw.keywords,
        no_display: raw.no_display || raw.hidden,
        keys: Vec::new(),
    };
    entry.keys = keys(&entry);
    entry
}

/// Lowercase match keys for `entry`, deduped, one-character keys dropped.
///
/// The id (whole and dot-separated, so `org.gnome.Nautilus` answers to
/// `nautilus`), each name (whole, word by word, and with separators removed,
/// so `google chrome` also spells `googlechrome`), pinyin acronyms (`wjglq`
/// for `wen jian guan li qi`) and the executable's base name all point at the
/// entry: whatever the user calls the app, it is reachable. Keys shorter than
/// two characters are noise - the full name is already a key.
pub fn keys(entry: &Entry) -> Vec<String> {
    let mut keys: Vec<String> = Vec::with_capacity(8 + entry.keywords.len());
    let mut bloom: u64 = 0;
    let id = entry.id.to_lowercase();
    push_key_bloom(&mut keys, &mut bloom, id.clone());
    for segment in id.split('.').map(str::trim).filter(|s| !s.is_empty()) {
        push_key_bloom(&mut keys, &mut bloom, segment.to_string());
    }
    for name in &entry.names {
        let lower = name.to_lowercase();
        push_key_bloom(&mut keys, &mut bloom, lower.clone());
        push_key_bloom(
            &mut keys,
            &mut bloom,
            lower.chars().filter(|c| c.is_alphanumeric()).collect(),
        );
        let mut word_count = 0usize;
        for word in words(&lower) {
            word_count += 1;
            push_key_bloom(&mut keys, &mut bloom, word.to_string());
            if !word.is_ascii() {
                pinyin::for_each_acronym(word, |ac| {
                    push_key_bloom(&mut keys, &mut bloom, ac.to_string());
                });
            }
        }
        if word_count > 1 && !lower.is_ascii() {
            pinyin::for_each_acronym(&lower, |ac| {
                push_key_bloom(&mut keys, &mut bloom, ac.to_string());
            });
        }
    }
    if let Some(base) = entry
        .exec
        .as_deref()
        .and_then(crate::hooks::exec_basename_cow)
    {
        push_key_bloom(&mut keys, &mut bloom, base.to_lowercase());
    }
    for keyword in &entry.keywords {
        let lower = keyword.to_lowercase();
        push_key_bloom(&mut keys, &mut bloom, lower.clone());
        for word in words(&lower) {
            push_key_bloom(&mut keys, &mut bloom, word.to_string());
        }
    }
    keys
}

#[inline]
fn push_key_bloom(keys: &mut Vec<String>, bloom: &mut u64, key: String) {
    let b = key.as_bytes();
    if b.len() < 2 || (b.len() < 6 && !key.is_ascii() && key.chars().count() < 2) {
        return;
    }
    let h = (b[0] as u32).wrapping_mul(31)
        ^ (b[b.len() - 1] as u32).wrapping_mul(17)
        ^ (b[b.len() >> 1] as u32).wrapping_mul(13)
        ^ (b.len() as u32).wrapping_mul(7);
    let bit = 1u64 << (h & 63);
    if (*bloom & bit) == 0 {
        *bloom |= bit;
        keys.push(key);
        return;
    }
    if !keys.iter().any(|existing| existing == &key) {
        keys.push(key);
    }
}

/// Match quality of `token` against `entry`: 5 whole name, 4 exact key,
/// 3 prefix in either direction, 2 substring, 0 no match.
///
/// The whole name is the strongest signal there is, and the one that keeps a
/// name from ending in an ambiguity it does not deserve: `app 文件管理器`
/// must pick the entry *called* that, not one that merely carries the words
/// as a key. The length floors keep one- and two-letter fragments from
/// matching half the machine: a two-letter token only prefixes, and a
/// substring needs three. Keys come precomputed on the entry, so scoring
/// stays a lookup rather than a rebuild.
pub fn score(entry: &Entry, token: &str) -> u8 {
    let token = normalize(token);
    if token.is_empty() {
        return 0;
    }
    let whole_name = normalize(&entry.name);
    if whole_name == token || entry.names.iter().any(|name| normalize(name) == token) {
        return 5;
    }
    entry
        .keys
        .iter()
        .map(|key| key_score(key, &token))
        .max()
        .unwrap_or(0)
}

/// Top-scoring entries for `token`, visible ones first, then label, then id.
///
/// The order is stable, so "first match wins" never depends on directory
/// listing order. An empty result means nothing matched.
pub fn best<'a>(entries: &'a [Entry], token: &str) -> Vec<&'a Entry> {
    let token = normalize(token);
    if token.is_empty() {
        return Vec::new();
    }
    let mut matches: Vec<(u8, &'a Entry)> = entries
        .iter()
        .map(|entry| (score(entry, &token), entry))
        .filter(|(score, _)| *score > 0)
        .collect();
    let Some(top) = matches.iter().map(|(score, _)| *score).max() else {
        return Vec::new();
    };
    matches.retain(|(score, _)| *score == top);
    matches.sort_by(|(_, a), (_, b)| {
        a.no_display
            .cmp(&b.no_display)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    matches.into_iter().map(|(_, entry)| entry).collect()
}

/// Keys of the `[Desktop Entry]` group only: desktop actions and KDE extras
/// carry their own `Name`/`Exec` that must never win over the main one.
fn entry_lines(text: &str) -> impl Iterator<Item = &str> {
    let mut in_entry = true;
    text.lines().filter_map(move |line| {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_entry = trimmed == "[Desktop Entry]";
            return None;
        }
        (in_entry && !trimmed.is_empty() && !trimmed.starts_with('#')).then_some(trimmed)
    })
}

/// Locale tag for `Name[<locale>]` lookup: `LC_ALL` wins over `LANG`, and
/// `zh_CN.UTF-8` is reduced to `zh_CN`.
fn locale() -> Option<String> {
    ["LC_ALL", "LANG"].iter().find_map(|var| {
        std::env::var(var)
            .ok()
            .and_then(|value| normalize_locale(&value))
    })
}

/// Whether a `Name[tag]` translation belongs to the user's locale: the exact
/// tag, or its bare language (`zh_CN` also accepts a lone `Name[zh]`).
fn wanted_tag(locale: Option<&str>, tag: &str) -> bool {
    locale.is_some_and(|l| l == tag || l.split('_').next() == Some(tag))
}

/// Treat an empty assignment (`Name[zh_CN]=`) as absent.
fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.trim().is_empty())
}

/// Strip codeset and modifier off an environment locale value.
fn normalize_locale(value: &str) -> Option<String> {
    let base = value
        .trim()
        .split(['.', '@'])
        .next()
        .unwrap_or("")
        .to_string();
    if base.is_empty() || base == "C" || base == "POSIX" {
        None
    } else {
        Some(base)
    }
}

/// Fold input and keys the same way: lowercase, trimmed, whitespace runs
/// collapsed to single spaces.
fn normalize(input: &str) -> String {
    input
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn key_score(key: &str, token: &str) -> u8 {
    if key == token {
        return 4;
    }
    if key.starts_with(token) && token.chars().count() >= 2 {
        return 3;
    }
    if token.starts_with(key) && key.chars().count() >= 3 {
        return 3;
    }
    if key.contains(token) && token.chars().count() >= 3 {
        return 2;
    }
    0
}

/// Words of `text`, split on every non-alphanumeric character (spaces,
/// punctuation, dashes), so `Foo-Bar 2` spells `foo`, `bar` and `2`.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

fn push_unique(values: &mut Vec<String>, value: &str) {
    if !value.is_empty() && !values.iter().any(|v| v == value) {
        values.push(value.to_string());
    }
}

#[cfg(test)]
mod tests;
