//! Live desktop-application candidate ranking and inline ghost-completion
//! hints. Split out of [`crate::matcher`] so both files stay well below the
//! size budget and application matching stays decoupled from alias/shortcut logic.

use std::cmp::Ordering;

use crate::alias::{self, AliasDef};
use crate::fuzzy;
use crate::hooks::AppCandidateMeta;
use crate::matcher::Candidate;
use crate::matcher_app_index;
pub use crate::matcher_complete::{completion_text, ghost_completion};
#[cfg(test)]
use crate::matcher_complete::prefix_suffix;

/// Normalize a search string for case/separator-insensitive matching.
fn normalize(s: &str) -> String {
    s.trim().to_lowercase()
}

/// Normalize `s` onto a stack `[u8; 128]` buffer for ASCII queries, avoiding
/// heap allocation on every keystroke.
#[inline]
fn normalize_ascii_stack<'a>(s: &str, buf: &'a mut [u8; 128]) -> Option<&'a str> {
    let trimmed = s.trim();
    if !trimmed.is_ascii() || trimmed.len() > buf.len() {
        return None;
    }
    for (dst, &src) in buf.iter_mut().zip(trimmed.as_bytes()) {
        *dst = src.to_ascii_lowercase();
    }
    // SAFETY: every input byte is ASCII (< 0x80), so lowercased bytes are valid UTF-8.
    Some(unsafe { std::str::from_utf8_unchecked(&buf[..trimmed.len()]) })
}

/// Score a single lowercase key against an already-normalized lowercase `token`:
/// 4 = exact key, 3 = prefix match, 2 = substring match, 1 = fuzzy match, 0 = miss.
#[inline]
fn bytes_contains_fast(hay: &[u8], needle: &[u8], b0: u8) -> bool {
    let nlen = needle.len();
    if nlen > hay.len() {
        return false;
    }
    let end = hay.len() - nlen + 1;
    let mut i = 0;
    while i < end {
        if hay[i] == b0 && &hay[i..i + nlen] == needle {
            return true;
        }
        i += 1;
    }
    false
}

#[inline]
fn key_score_floor(
    key: &str,
    token: &str,
    tok_chars: usize,
    first_char: char,
    tok_b0: u8,
    min_needed: u8,
) -> u8 {
    let kb = key.as_bytes();
    let tb = token.as_bytes();
    if !kb.is_empty() && kb[0] == tok_b0 {
        if kb == tb {
            return 4;
        }
        if min_needed <= 3 {
            if kb.starts_with(tb) {
                return 3;
            }
            if tok_chars >= 2 && tb.starts_with(kb) && !crate::hooks::is_rdns_noise(key) {
                return 3;
            }
        }
    }
    if min_needed >= 3 {
        return 0;
    }
    if tok_chars >= 2 && bytes_contains_fast(kb, tb, tok_b0) {
        return 2;
    }
    if min_needed >= 2 {
        return 0;
    }
    if tok_chars >= 3 && key.contains(first_char) && fuzzy::is_subsequence(token, key) {
        return 1;
    }
    0
}

/// Match quality of `query` against one [`AppCandidateMeta`] (`0..=5`).
pub fn score_app(meta: &AppCandidateMeta, query: &str) -> u8 {
    let mut stack = [0u8; 128];
    if let Some(tok) = normalize_ascii_stack(query, &mut stack) {
        if tok.is_empty() {
            return 0;
        }
        return score_app_norm_floor(meta, tok, 1, 5);
    }
    let token = normalize(query);
    if token.is_empty() {
        return 0;
    }
    score_app_norm_floor(meta, &token, 1, 5)
}

fn score_app_norm_floor(
    meta: &AppCandidateMeta,
    token: &str,
    min_needed: u8,
    max_possible: u8,
) -> u8 {
    if min_needed > max_possible {
        return 0;
    }
    let Some(first_char) = token.chars().next() else {
        return 0;
    };
    let tok_b0 = token.as_bytes()[0];
    let tok_chars = if token.is_ascii() {
        token.len()
    } else {
        token.chars().count()
    };
    let name_trimmed = meta.name.trim();
    if max_possible >= 5 {
        if eq_str_ci_lower(name_trimmed, token) {
            return 5;
        }
        if let Some(generic) = meta.generic_name.as_deref() {
            if eq_str_ci_lower(generic.trim(), token) {
                return 5;
            }
        }
    }
    if min_needed >= 5 {
        return 0;
    }
    let cap = max_possible.min(4);
    let mut best = 0u8;
    // `build_app_meta` and cached desktop entries already fold lowercase
    // `name` and `pinyin_initials` into `keys`.
    for k in &meta.keys {
        let need = min_needed.max(best.saturating_add(1));
        let s = key_score_floor(k, token, tok_chars, first_char, tok_b0, need);
        if s > best {
            best = s;
            if best >= cap {
                return best;
            }
        }
    }
    if meta.keys.is_empty() {
        let need = min_needed.max(best.saturating_add(1));
        let mut name_stack = [0u8; 128];
        let s = if let Some(name_norm) = normalize_ascii_stack(name_trimmed, &mut name_stack) {
            key_score_floor(name_norm, token, tok_chars, first_char, tok_b0, need)
        } else {
            let name_norm = normalize(name_trimmed);
            key_score_floor(&name_norm, token, tok_chars, first_char, tok_b0, need)
        };
        if s > best {
            best = s;
            if best >= cap {
                return best;
            }
        }
    }
    if best < cap {
        for k in &meta.pinyin_initials {
            let need = min_needed.max(best.saturating_add(1));
            let s = key_score_floor(k, token, tok_chars, first_char, tok_b0, need);
            if s > best {
                best = s;
                if best >= cap {
                    return best;
                }
            }
        }
    }
    if best < cap {
        let tok_ascii = token.is_ascii();
        for_each_derived_key_for(meta, tok_ascii, |k| {
            if best >= cap {
                return;
            }
            let need = min_needed.max(best.saturating_add(1));
            let s = key_score_floor(k, token, tok_chars, first_char, tok_b0, need);
            if s > best {
                best = s;
            }
        });
    }
    best
}

/// Zero-allocation stack-buffered enumeration of derived lowercase keys
/// (`id` + non-noise `.` segments, `name` words/compact, `generic_name`
/// whole/words/compact) so `build_app_meta` stays minimal without losing any
/// search recall.
pub(crate) fn for_each_derived_key(meta: &AppCandidateMeta, f: impl FnMut(&str)) {
    for_each_derived_key_for(meta, false, f);
}

fn for_each_derived_key_for(
    meta: &AppCandidateMeta,
    ascii_token_only: bool,
    mut f: impl FnMut(&str),
) {
    let mut stack = [0u8; 128];
    let mut emit_lower = |raw: &str, f: &mut dyn FnMut(&str)| {
        let trimmed = raw.trim();
        if trimmed.len() < 2 {
            return;
        }
        if let Some(low) = normalize_ascii_stack(trimmed, &mut stack) {
            f(low);
        } else if !ascii_token_only {
            let low = normalize(trimmed);
            if low.chars().count() >= 2 {
                f(&low);
            }
        }
    };

    // 1. `id` and non-noise `.` segments.
    emit_lower(&meta.id, &mut f);
    if meta.id.as_bytes().contains(&b'.') {
        for seg in meta.id.split('.').map(str::trim).filter(|s| s.len() >= 2) {
            if let Some(low) = normalize_ascii_stack(seg, &mut stack) {
                if !crate::hooks::is_rdns_noise(low) {
                    f(low);
                }
            } else if !ascii_token_only {
                let low = normalize(seg);
                if !crate::hooks::is_rdns_noise(&low) && low.chars().count() >= 2 {
                    f(&low);
                }
            }
        }
    }

    // 2. `name` words and compact form (only when separators are present).
    emit_words_and_compact(&meta.name, false, ascii_token_only, &mut f);

    // 3. `generic_name` whole, words, and compact form.
    if let Some(generic) = meta.generic_name.as_deref() {
        emit_words_and_compact(generic, true, ascii_token_only, &mut f);
    }
}

fn emit_words_and_compact(
    label: &str,
    emit_whole: bool,
    ascii_token_only: bool,
    f: &mut impl FnMut(&str),
) {
    let trimmed = label.trim();
    if trimmed.len() < 2 {
        return;
    }
    if trimmed.is_ascii() {
        let mut stack = [0u8; 128];
        let owned;
        let low = if let Some(s) = normalize_ascii_stack(trimmed, &mut stack) {
            s
        } else {
            owned = trimmed.to_ascii_lowercase();
            &owned
        };
        if emit_whole {
            f(low);
        }
        if low.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return;
        }
        let mut comp = [0u8; 128];
        let mut n = 0usize;
        for &b in low.as_bytes() {
            if b.is_ascii_alphanumeric() && n < comp.len() {
                comp[n] = b;
                n += 1;
            }
        }
        if n >= 2 {
            // SAFETY: all bytes are ASCII alphanumerics.
            f(unsafe { std::str::from_utf8_unchecked(&comp[..n]) });
        }
        for word in low
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| w.len() >= 2)
        {
            f(word);
        }
        return;
    }
    if ascii_token_only {
        // Pure-ASCII tokens can still match ASCII sub-words inside a mixed
        // CJK/ASCII label (e.g. "微信 Chat") without heap-lowercasing CJK text.
        let mut stack = [0u8; 128];
        for word in trimmed
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| w.len() >= 2)
        {
            if let Some(low) = normalize_ascii_stack(word, &mut stack) {
                f(low);
            }
        }
        return;
    }
    let low = normalize(trimmed);
    if emit_whole && low.chars().count() >= 2 {
        f(&low);
    }
    if low.chars().any(|c| !c.is_alphanumeric()) {
        let comp: String = low.chars().filter(|c| c.is_alphanumeric()).collect();
        if comp.chars().count() >= 2 {
            f(&comp);
        }
        for word in low
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.chars().count() >= 2)
        {
            f(word);
        }
    }
    // Also emit embedded ASCII alphanumeric runs (e.g. `"chat"` in `"微信Chat"`,
    // `"qq"` in `"腾讯QQ"`) so indexed and unindexed scoring derive identical keys.
    for word in low
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.len() >= 2)
    {
        f(word);
    }
}

/// Zero-allocation case-insensitive equality against an already-lowercased `token_lower`.
#[inline]
fn eq_str_ci_lower(hay: &str, token_lower: &str) -> bool {
    if token_lower.is_ascii() {
        return hay.len() == token_lower.len() && hay.eq_ignore_ascii_case(token_lower);
    }
    if hay.is_ascii() {
        return false;
    }
    let mut hc = hay.chars().flat_map(|c| c.to_lowercase());
    let mut tc = token_lower.chars();
    loop {
        match (hc.next(), tc.next()) {
            (Some(a), Some(b)) if a == b => continue,
            (None, None) => return true,
            _ => return false,
        }
    }
}

/// Format the concise secondary detail shown beside an app candidate name.
pub fn app_detail(meta: &AppCandidateMeta) -> String {
    if let Some(generic) = meta
        .generic_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(&meta.name))
    {
        return generic.to_string();
    }
    if let Some(exec) = meta
        .exec_hint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return exec.to_string();
    }
    meta.id.clone()
}

#[inline]
fn cmp_str_ci(a: &str, b: &str) -> Ordering {
    if a.is_ascii() && b.is_ascii() {
        for (&ab, &bb) in a.as_bytes().iter().zip(b.as_bytes().iter()) {
            let ord = ab.to_ascii_lowercase().cmp(&bb.to_ascii_lowercase());
            if ord != Ordering::Equal {
                return ord;
            }
        }
        return a.len().cmp(&b.len());
    }
    a.to_lowercase().cmp(&b.to_lowercase())
}

#[inline]
fn eq_str_ci(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(b)
    } else {
        a.to_lowercase() == b.to_lowercase()
    }
}

#[inline]
fn cmp_app_rank(a: (u8, bool, &AppCandidateMeta), b: (u8, bool, &AppCandidateMeta)) -> Ordering {
    b.0.cmp(&a.0)
        .then(a.1.cmp(&b.1))
        .then_with(|| cmp_str_ci(&a.2.name, &b.2.name))
        .then_with(|| a.2.id.cmp(&b.2.id))
}

#[inline]
fn insert_top_app<'a>(
    top: &mut Vec<(u8, bool, &'a AppCandidateMeta)>,
    limit: usize,
    s: u8,
    m: &'a AppCandidateMeta,
) {
    let entry = (s, m.no_display, m);
    if top.len() == limit && cmp_app_rank(entry, top[limit - 1]) != Ordering::Less {
        return;
    }
    if let Some(pos) = top
        .iter()
        .position(|(_, _, existing)| existing.source == m.source && eq_str_ci(&existing.name, &m.name))
    {
        if cmp_app_rank(entry, top[pos]) == Ordering::Less {
            top.remove(pos);
        } else {
            return;
        }
    }
    let ins = top
        .binary_search_by(|probe| cmp_app_rank(*probe, entry))
        .unwrap_or_else(|e| e);
    if ins < limit {
        top.insert(ins, entry);
        if top.len() > limit {
            top.pop();
        }
    }
}

/// Rank installed applications matching `query`, returning up to `limit`
/// `(score, Candidate)` pairs using an inverted first-byte + 64-bit char-mask
/// index and a fixed top-K insertion buffer.
pub fn rank_apps_scored(
    apps: &[AppCandidateMeta],
    query: &str,
    limit: usize,
    list_all_if_empty: bool,
) -> Vec<(u8, Candidate)> {
    rank_apps_scored_with_fp(apps, query, limit, list_all_if_empty, None)
}

pub(crate) fn rank_apps_scored_with_fp(
    apps: &[AppCandidateMeta],
    query: &str,
    limit: usize,
    list_all_if_empty: bool,
    apps_fp: Option<u64>,
) -> Vec<(u8, Candidate)> {
    if apps.is_empty() || limit == 0 {
        return Vec::new();
    }
    let mut stack = [0u8; 128];
    let owned_token: String;
    let token: &str = if let Some(tok) = normalize_ascii_stack(query, &mut stack) {
        tok
    } else {
        owned_token = normalize(query);
        &owned_token
    };
    if token.is_empty() && !list_all_if_empty {
        return Vec::new();
    }
    let mut top: Vec<(u8, bool, &AppCandidateMeta)> = Vec::with_capacity(limit + 1);
    if token.is_empty() {
        for m in apps {
            if !m.no_display {
                insert_top_app(&mut top, limit, 1, m);
            }
        }
    } else if token.is_ascii() && apps.len() >= 24 && apps.len() <= u16::MAX as usize {
        let q_mask = matcher_app_index::str_char_mask(token);
        let run_indexed = |idx: &matcher_app_index::AppSearchIndex| {
            let mut visited_stack = [0u64; 16];
            let mut visited_heap: Vec<u64> = Vec::new();
            let visited: &mut [u64] = if apps.len() <= 1024 {
                &mut visited_stack
            } else {
                visited_heap.resize(apps.len().div_ceil(64), 0);
                &mut visited_heap
            };

            // Phase 0a: O(1) exact name/generic matches (score 5), pre-sorted by tiebreak.
            for &app_idx in idx.exact_name_bucket(token) {
                let i = app_idx as usize;
                let m = &apps[i];
                if top.len() == limit
                    && top[limit - 1].0 >= 5
                    && cmp_app_rank((5, m.no_display, m), top[limit - 1]) != Ordering::Less
                {
                    break;
                }
                let (word, bit) = (i >> 6, 1u64 << (i & 63));
                if (visited[word] & bit) != 0 {
                    continue;
                }
                visited[word] |= bit;
                let s = score_app_norm_floor(m, token, 5, 5);
                if s >= 5 {
                    insert_top_app(&mut top, limit, s, m);
                }
            }

            // Phase 0b: O(1) exact key matches (score <= 4), pre-sorted by tiebreak.
            for &app_idx in idx.exact_key_bucket(token) {
                let i = app_idx as usize;
                let m = &apps[i];
                if top.len() == limit
                    && top[limit - 1].0 >= 4
                    && cmp_app_rank((4, m.no_display, m), top[limit - 1]) != Ordering::Less
                {
                    break;
                }
                let (word, bit) = (i >> 6, 1u64 << (i & 63));
                if (visited[word] & bit) != 0 {
                    continue;
                }
                visited[word] |= bit;
                let min_needed = if top.len() == limit { top[limit - 1].0 } else { 1 };
                let floor = if m.no_display { min_needed.max(4) } else { min_needed };
                let s = score_app_norm_floor(m, token, floor, 4);
                if s > 0 && (!m.no_display || s >= 4) {
                    insert_top_app(&mut top, limit, s, m);
                }
            }

            // If Phase 0 already filled `limit` with score >= 4, Phase 1 (<= 3) and Phase 2 (<= 2)
            // cannot improve `top`; skip directly to exit (exact matches were all in Phase 0).
            if top.len() == limit && top[limit - 1].0 >= 4 {
                return;
            }

            // Phase 1: pre-sorted 2-byte prefix bucket (max remaining score is 3).
            for &app_idx in idx.prefix_bucket(token) {
                let i = app_idx as usize;
                let m = &apps[i];
                if top.len() == limit
                    && top[limit - 1].0 >= 3
                    && cmp_app_rank((3, m.no_display, m), top[limit - 1]) != Ordering::Less
                {
                    break;
                }
                let (word, bit) = (i >> 6, 1u64 << (i & 63));
                if (visited[word] & bit) != 0 {
                    continue;
                }
                visited[word] |= bit;
                if m.no_display {
                    continue;
                }
                let min_needed = if top.len() == limit {
                    let tail = top[limit - 1];
                    if cmp_app_rank((tail.0, m.no_display, m), tail) != Ordering::Less {
                        tail.0.saturating_add(1)
                    } else {
                        tail.0
                    }
                } else {
                    1
                };
                if min_needed > 3 {
                    continue;
                }
                let s = score_app_norm_floor(m, token, min_needed, 3);
                if s > 0 {
                    insert_top_app(&mut top, limit, s, m);
                }
            }

            // Phase 1b: rare 1-char keys.
            for &app_idx in idx.short_key_apps() {
                let i = app_idx as usize;
                let (word, bit) = (i >> 6, 1u64 << (i & 63));
                if (visited[word] & bit) != 0 {
                    continue;
                }
                visited[word] |= bit;
                let m = &apps[i];
                let min_needed = if top.len() == limit { top[limit - 1].0 } else { 1 };
                let floor = if m.no_display { min_needed.max(4) } else { min_needed };
                let s = score_app_norm_floor(m, token, floor, 5);
                if s > 0 && (!m.no_display || s >= 4) {
                    insert_top_app(&mut top, limit, s, m);
                }
            }

            if top.len() == limit && top[limit - 1].0 >= 3 {
                return;
            }

            // Phase 2: char-mask filter over remaining unvisited visible apps (score <= 2).
            for (i, &app_mask) in idx.char_masks().iter().enumerate() {
                if (visited[i >> 6] & (1u64 << (i & 63))) != 0 || (app_mask & q_mask) != q_mask {
                    continue;
                }
                let m = &apps[i];
                if m.no_display {
                    continue;
                }
                let min_needed = if top.len() == limit { top[limit - 1].0 } else { 1 };
                if min_needed > 2 {
                    continue;
                }
                let s = score_app_norm_floor(m, token, min_needed, 2);
                if s > 0 {
                    insert_top_app(&mut top, limit, s, m);
                }
            }
        };
        match apps_fp {
            Some(fp) => matcher_app_index::with_index_fp(apps, fp, run_indexed),
            None => matcher_app_index::with_index(apps, run_indexed),
        }
    } else {
        for m in apps {
            let min_needed = if top.len() == limit { top[limit - 1].0 } else { 1 };
            let floor = if m.no_display { min_needed.max(4) } else { min_needed };
            let s = score_app_norm_floor(m, token, floor, 5);
            if s > 0 && (!m.no_display || s >= 4) {
                insert_top_app(&mut top, limit, s, m);
            }
        }
    }

    top.into_iter()
        .map(|(score, _, m)| {
            (
                score,
                Candidate::App {
                    id: m.id.clone(),
                    name: m.name.clone(),
                    detail: app_detail(m),
                    source: m.source.clone(),
                },
            )
        })
        .collect()
}

/// Rank installed applications matching `query` without exposing raw scores.
pub fn rank_apps(
    apps: &[AppCandidateMeta],
    query: &str,
    limit: usize,
    list_all_if_empty: bool,
) -> Vec<Candidate> {
    rank_apps_scored(apps, query, limit, list_all_if_empty)
        .into_iter()
        .map(|(_, c)| c)
        .collect()
}

/// Zero-allocation internal helper borrowing `&AliasDef` for `<app-alias> <rest>`.
pub(crate) fn split_app_alias_query_ref<'a, 'b>(
    aliases: &'a [AliasDef],
    raw_input: &'b str,
) -> Option<(&'a AliasDef, &'b str)> {
    let mut parts = raw_input.splitn(2, char::is_whitespace);
    let head = parts.next().unwrap_or("");
    let rest = parts.next()?;
    let def = alias::resolve(aliases, head)?;
    crate::exec::uses_native_app(def, crate::platform::current()).then_some((def, rest))
}

/// Detect `<app-alias> <rest>` where `<app-alias>` resolves to `@native app`.
/// Returns `Some((canonical_alias_name, rest))` when the user has typed the
/// alias plus a space (e.g. `"app "` or `"app wx"`).
pub fn split_app_alias_query<'a>(
    aliases: &[AliasDef],
    raw_input: &'a str,
) -> Option<(String, &'a str)> {
    split_app_alias_query_ref(aliases, raw_input).map(|(def, rest)| (def.name.clone(), rest))
}

/// True when `raw_input` is scoped to a non-app alias (`<alias> <rest>`),
/// meaning bare desktop-app discovery should stay out of the way.
pub fn is_scoped_non_app_alias(aliases: &[AliasDef], raw_input: &str) -> bool {
    let mut parts = raw_input.splitn(2, char::is_whitespace);
    let head = parts.next().unwrap_or("");
    if parts.next().is_none() {
        return false;
    }
    let Some(def) = alias::resolve(aliases, head) else {
        return false;
    };
    !crate::exec::uses_native_app(def, crate::platform::current())
}

#[cfg(test)]
mod tests;
