//! Pluggable pure-functional platform hooks (`PlatformHooks`) and normalized
//! desktop application candidate metadata (`AppCandidateMeta`).
//!
//! Standalone `xconsoler` uses [`standalone_hooks`] backed by built-in desktop
//! scanning and clipboard modules; embedded hosts such as `linuxrui` inject
//! their own `desktop-entry` / `launch-core` / `xdg-activation-v1` closures
//! without touching core ranking or state logic.

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use crate::clipboard;
use crate::exec::ExecOutcome;
use crate::launch::{self, desktop, pinyin, Outcome, Resolved};
use crate::platform::Platform;

/// Normalized application entry used by live candidate matching and launch hooks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppCandidateMeta {
    pub id: String,
    pub name: String,
    pub generic_name: Option<String>,
    pub exec_hint: Option<String>,
    pub icon_name: Option<String>,
    pub source: String,
    pub keywords: Vec<String>,
    pub pinyin_initials: Vec<String>,
    /// Precomputed lowercase match keys (names, id segments, exec basename,
    /// keywords, and pinyin acronyms) so per-keystroke matching stays O(N) string scans.
    pub keys: Vec<String>,
    pub no_display: bool,
}

pub type ListAppsFn = Arc<dyn Fn() -> Vec<AppCandidateMeta> + Send + Sync>;
pub type LaunchAppFn =
    Arc<dyn Fn(&AppCandidateMeta, Option<&str>) -> ExecOutcome + Send + Sync>;
pub type OpenUrlFn = Arc<dyn Fn(&str) -> ExecOutcome + Send + Sync>;
pub type CopyClipboardFn = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

/// Pure-functional hook table injected by standalone or host runtimes.
#[derive(Clone)]
pub struct PlatformHooks {
    pub list_apps: ListAppsFn,
    pub launch_app: LaunchAppFn,
    pub open_url: OpenUrlFn,
    pub copy_clipboard: CopyClipboardFn,
}

impl fmt::Debug for PlatformHooks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlatformHooks").finish_non_exhaustive()
    }
}

/// Extract the executable basename from a Desktop Entry `Exec=` value,
/// borrowing directly on the common unquoted path (zero allocation, single pass).
pub(crate) fn exec_basename_cow(exec: &str) -> Option<std::borrow::Cow<'_, str>> {
    let trimmed = exec.trim_start();
    let bytes = trimmed.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut i = 0usize;
    let len = bytes.len();
    let mut in_env = false;
    let mut saw_quote_or_esc = false;
    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let start = i;
        let mut last_slash: Option<usize> = None;
        let mut has_eq = false;
        while i < len && !bytes[i].is_ascii_whitespace() {
            let b = bytes[i];
            if b == b'"' || b == b'\\' {
                saw_quote_or_esc = true;
                break;
            }
            if b == b'/' {
                last_slash = Some(i);
            } else if b == b'=' {
                has_eq = true;
            }
            i += 1;
        }
        if saw_quote_or_esc {
            break;
        }
        let mut end = i;
        while end > start && bytes[end - 1] == b'/' {
            end -= 1;
        }
        if end == start {
            continue;
        }
        let base_start = if let Some(sl) = last_slash {
            if sl < end {
                sl + 1
            } else {
                bytes[start..end]
                    .iter()
                    .rposition(|&b| b == b'/')
                    .map_or(start, |p| start + p + 1)
            }
        } else {
            start
        };
        let base = &trimmed[base_start..end];
        if in_env {
            if bytes[start] == b'-' || has_eq {
                continue;
            }
            in_env = false;
        }
        if base == "env" {
            in_env = true;
            continue;
        }
        if has_eq && bytes[start] != b'/' {
            continue;
        }
        return (!base.is_empty()).then_some(std::borrow::Cow::Borrowed(base));
    }
    if !saw_quote_or_esc {
        return None;
    }
    let tokens = desktop_exec_tokens(trimmed);
    let mut idx = 0;
    while idx < tokens.len() {
        let tok = tokens[idx].as_str();
        let base = Path::new(tok)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if base == "env" {
            idx += 1;
            while idx < tokens.len() {
                let next = tokens[idx].as_str();
                if next.starts_with('-') || next.contains('=') {
                    idx += 1;
                } else {
                    break;
                }
            }
            continue;
        }
        if tok.contains('=') && !tok.starts_with('/') {
            idx += 1;
            continue;
        }
        return (!base.is_empty()).then_some(std::borrow::Cow::Owned(base));
    }
    None
}

/// Extract the executable basename from a Desktop Entry `Exec=` value,
/// honoring double-quoted paths and skipping leading `env` / `KEY=VAL` wrappers.
pub(crate) fn exec_basename(exec: &str) -> Option<String> {
    exec_basename_cow(exec).map(std::borrow::Cow::into_owned)
}

/// Tokenize a Desktop Entry `Exec=` line per Freedesktop quoting rules.
pub(crate) fn desktop_exec_tokens(exec: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        if in_quotes {
            match c {
                '\\' => {
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    }
                }
                '"' => in_quotes = false,
                _ => cur.push(c),
            }
        } else {
            match c {
                '"' => in_quotes = true,
                '\\' => {
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    }
                }
                c if c.is_whitespace() => {
                    if !cur.is_empty() {
                        tokens.push(std::mem::take(&mut cur));
                    }
                }
                _ => cur.push(c),
            }
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

pub(crate) fn is_rdns_noise(seg: &str) -> bool {
    matches!(
        seg,
        "com"
            | "org"
            | "net"
            | "io"
            | "app"
            | "dev"
            | "me"
            | "cn"
            | "edu"
            | "gov"
            | "freedesktop"
            | "github"
            | "gitlab"
    )
}

/// Convert a scanned [`desktop::Entry`] into [`AppCandidateMeta`].
pub fn app_meta_from_entry(entry: &desktop::Entry) -> AppCandidateMeta {
    // Preserve full `Exec=` in `exec_hint` so Linux fallback launching retains
    // absolute paths and flags (matching `build_app_meta` callers); search keys
    // extract the unwrapped executable basename via `exec_basename`.
    let exec_hint = entry.exec.clone();
    // When `entry.keys` is already populated (including cached pinyin acronyms
    // from `app-scan.json`), skip recomputing pinyin tables on warm startup.
    let mut pinyin_initials = Vec::new();
    if entry.keys.is_empty() {
        for name in &entry.names {
            if !name.is_ascii() {
                for ac in pinyin::acronyms(&name.to_lowercase()) {
                    if !pinyin_initials.contains(&ac) {
                        pinyin_initials.push(ac);
                    }
                }
            }
        }
    }
    AppCandidateMeta {
        id: entry.id.clone(),
        name: entry.name.clone(),
        generic_name: None,
        exec_hint,
        icon_name: None,
        source: entry.path.display().to_string(),
        keywords: entry.keywords.clone(),
        pinyin_initials,
        keys: entry.keys.clone(),
        no_display: entry.no_display,
    }
}

/// Build an [`AppCandidateMeta`] from host-provided fields (e.g. `linuxrui`'s
/// `desktop-entry` scanner), storing minimal canonical keys (`name`, unwrapped
/// `exec_hint` basename or last non-noise `id` segment, `keywords`, and CJK
/// `name` pinyin acronyms). Derived `id` segments, `name`/`generic_name` words
/// and compact forms are indexed/scored zero-alloc on the fly in `matcher_app`.
#[allow(clippy::too_many_arguments)]
pub fn build_app_meta(
    id: String,
    name: String,
    generic_name: Option<String>,
    exec_hint: Option<String>,
    icon_name: Option<String>,
    source: String,
    keywords: Vec<String>,
    no_display: bool,
) -> AppCandidateMeta {
    let mut keys: Vec<String> = Vec::with_capacity(if name.is_ascii() {
        2 + keywords.len()
    } else {
        5 + keywords.len()
    });
    let mut bloom: u64 = 0;
    let mut pinyin_initials: Vec<String> = Vec::new();

    if name.len() >= 2 {
        push_lower_first(&mut keys, &mut bloom, &name);
    }

    if !name.is_ascii() {
        let mut total_words = 0usize;
        let mut non_ascii_words = 0usize;
        let mut first_non_ascii: Option<&str> = None;
        for word in name
            .split(|c: char| !is_fast_alnum(c))
            .filter(|w| !w.is_empty())
        {
            total_words += 1;
            if !word.is_ascii() {
                non_ascii_words += 1;
                if non_ascii_words == 1 {
                    first_non_ascii = Some(word);
                } else {
                    if let Some(first) = first_non_ascii.take() {
                        push_pinyin_keys_bloom(first, &mut keys, &mut bloom, &mut pinyin_initials);
                    }
                    push_pinyin_keys_bloom(word, &mut keys, &mut bloom, &mut pinyin_initials);
                }
            }
        }
        if total_words > 1 {
            if let Some(first) = first_non_ascii.take() {
                push_pinyin_keys_bloom(first, &mut keys, &mut bloom, &mut pinyin_initials);
            }
        }
        push_pinyin_keys_bloom(&name, &mut keys, &mut bloom, &mut pinyin_initials);
    }

    if let Some(base) = exec_hint.as_deref().and_then(exec_basename_cow) {
        if base.len() >= 2 {
            push_lower_bloom(&mut keys, &mut bloom, &base);
        }
    } else if let Some(seg) = id
        .rsplit('.')
        .map(str::trim)
        .find(|s| s.len() >= 2 && !is_rdns_noise(s))
    {
        push_lower_bloom(&mut keys, &mut bloom, seg);
    }

    for kw in &keywords {
        if kw.len() >= 2 {
            push_lower_bloom(&mut keys, &mut bloom, kw);
        }
    }

    AppCandidateMeta {
        id,
        name,
        generic_name,
        exec_hint,
        icon_name,
        source,
        keywords,
        pinyin_initials,
        keys,
        no_display,
    }
}

/// Single-pass byte classification for fast lowercasing:
/// returns `0` = already lowercase ASCII/CJK, `1` = ASCII with uppercase, `2` = needs Unicode lowercase.
#[inline]
fn classify_case_bytes(bytes: &[u8]) -> u8 {
    let mut has_ascii_upper = false;
    let mut has_non_ascii = false;
    for &b in bytes {
        if b < 0x80 {
            if b.is_ascii_uppercase() {
                has_ascii_upper = true;
            }
        } else {
            has_non_ascii = true;
            if (b & 0xC0) != 0x80 && !matches!(b, 0xE4..=0xE9) {
                return 2;
            }
        }
    }
    if !has_ascii_upper {
        0
    } else if !has_non_ascii {
        1
    } else {
        2
    }
}

/// Push the first key (`name`) directly without duplicate checks.
#[inline]
fn push_lower_first(keys: &mut Vec<String>, bloom: &mut u64, src: &str) {
    let bytes = src.as_bytes();
    if bytes.len() < 2 {
        return;
    }
    let kind = classify_case_bytes(bytes);
    let owned = match kind {
        0 => {
            if bytes.len() < 6 && !src.is_ascii() && src.chars().count() < 2 {
                return;
            }
            src.to_string()
        }
        1 => {
            let mut buf = bytes.to_vec();
            buf.make_ascii_lowercase();
            // SAFETY: every byte is ASCII (< 0x80).
            unsafe { String::from_utf8_unchecked(buf) }
        }
        _ => {
            if bytes.len() < 6 && src.chars().count() < 2 {
                return;
            }
            to_lower_non_ascii(src)
        }
    };
    *bloom = bloom_bit(owned.as_bytes());
    keys.push(owned);
}

/// Fast-path lowercase + bloom dedup: avoids allocating a `String` for duplicates
/// or copying already-lowercase ASCII/CJK strings byte-by-byte.
#[inline]
fn push_lower_bloom(keys: &mut Vec<String>, bloom: &mut u64, src: &str) {
    let bytes = src.as_bytes();
    match classify_case_bytes(bytes) {
        0 => push_key_bloom(keys, bloom, src),
        1 => {
            let mut buf = bytes.to_vec();
            buf.make_ascii_lowercase();
            // SAFETY: every byte is ASCII (< 0x80).
            let owned = unsafe { String::from_utf8_unchecked(buf) };
            push_owned_bloom(keys, bloom, owned);
        }
        _ => {
            let owned = to_lower_non_ascii(src);
            push_owned_bloom(keys, bloom, owned);
        }
    }
}

#[cold]
fn to_lower_non_ascii(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    for c in src.chars() {
        let cp = c as u32;
        if cp < 128 {
            out.push((cp as u8).to_ascii_lowercase() as char);
        } else if (0x4E00..=0x9FFF).contains(&cp) {
            out.push(c);
        } else {
            for lc in c.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

#[inline(always)]
fn is_fast_alnum(c: char) -> bool {
    let cp = c as u32;
    if cp < 128 {
        (cp as u8).is_ascii_alphanumeric()
    } else if (0x4E00..=0x9FFF).contains(&cp) {
        true
    } else {
        c.is_alphanumeric()
    }
}

#[inline(always)]
fn bloom_bit(bytes: &[u8]) -> u64 {
    let n = bytes.len();
    let b0 = bytes[0] as u32;
    let b1 = bytes[n - 1] as u32;
    let mid = bytes[n >> 1] as u32;
    let h = b0
        .wrapping_mul(31)
        ^ b1.wrapping_mul(17)
        ^ mid.wrapping_mul(13)
        ^ (n as u32).wrapping_mul(7);
    1u64 << (h & 63)
}

#[inline]
fn push_owned_bloom(keys: &mut Vec<String>, bloom: &mut u64, candidate: String) {
    let len = candidate.len();
    if len < 2 || (len < 6 && !candidate.is_ascii() && candidate.chars().count() < 2) {
        return;
    }
    let bit = bloom_bit(candidate.as_bytes());
    if (*bloom & bit) == 0 {
        *bloom |= bit;
        keys.push(candidate);
        return;
    }
    if !keys.iter().any(|k| k == &candidate) {
        keys.push(candidate);
    }
}

fn push_key_bloom(keys: &mut Vec<String>, bloom: &mut u64, candidate: &str) {
    let len = candidate.len();
    if len < 2 || (len < 6 && !candidate.is_ascii() && candidate.chars().count() < 2) {
        return;
    }
    let bit = bloom_bit(candidate.as_bytes());
    if (*bloom & bit) == 0 {
        *bloom |= bit;
        keys.push(candidate.to_string());
        return;
    }
    if !keys.iter().any(|k| k == candidate) {
        keys.push(candidate.to_string());
    }
}

fn push_pinyin_keys_bloom(
    text: &str,
    keys: &mut Vec<String>,
    bloom: &mut u64,
    pinyin_initials: &mut Vec<String>,
) {
    pinyin::for_each_acronym(text, |ac| {
        push_key_bloom(keys, bloom, ac);
        if pinyin_initials.is_empty() || !pinyin_initials.iter().any(|p| p == ac) {
            pinyin_initials.push(ac.to_string());
        }
    });
}

fn map_launch_outcome(out: Outcome) -> ExecOutcome {
    match out {
        Outcome::Launched(msg) => ExecOutcome::Success(msg),
        Outcome::Started(msg) => ExecOutcome::Started(msg),
        Outcome::Failed(msg) => ExecOutcome::Failure(msg),
    }
}

/// Default standalone hook implementation using `xconsoler-core`'s built-in
/// desktop scanner, launcher, and native clipboard.
pub fn standalone_hooks(platform: Platform) -> PlatformHooks {
    PlatformHooks {
        list_apps: Arc::new(move || {
            desktop::scan(platform)
                .iter()
                .map(app_meta_from_entry)
                .collect()
        }),
        launch_app: Arc::new(move |meta, activation_token| {
            let resolved = Resolved {
                label: meta.name.clone(),
                source: meta.source.clone(),
                exec: meta.exec_hint.clone(),
            };
            map_launch_outcome(launch::spawn_resolved(&resolved, platform, activation_token))
        }),
        open_url: Arc::new(move |url| {
            let resolved = Resolved {
                label: url.to_string(),
                source: url.to_string(),
                exec: None,
            };
            map_launch_outcome(launch::spawn_resolved(&resolved, platform, None))
        }),
        copy_clipboard: Arc::new(clipboard::copy),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_app_meta_computes_pinyin_and_exec_keys() {
        let meta = build_app_meta(
            "com.tencent.WeChat".to_string(),
            "微信".to_string(),
            Some("即时通讯".to_string()),
            Some("/opt/wechat/wechat".to_string()),
            Some("wechat".to_string()),
            "/usr/share/applications/wechat.desktop".to_string(),
            vec!["chat".to_string()],
            false,
        );
        assert!(meta.pinyin_initials.contains(&"wx".to_string()));
        assert!(meta.keys.contains(&"wx".to_string()));
        assert!(meta.keys.contains(&"wechat".to_string()));
        assert!(meta.keys.contains(&"微信".to_string()));
        assert!(meta.keys.contains(&"chat".to_string()));
    }
}
