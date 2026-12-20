//! Live desktop-application candidate ranking and inline ghost-completion
//! hints. Split out of [`crate::matcher`] so both files stay well below the
//! size budget and application matching stays decoupled from alias/shortcut logic.

use std::collections::HashSet;

use crate::alias::{self, AliasDef};
use crate::commands;
use crate::fuzzy;
use crate::hooks::AppCandidateMeta;
use crate::launch;
use crate::matcher::Candidate;
use crate::state::App;

/// Normalize a search string for case/separator-insensitive matching.
fn normalize(s: &str) -> String {
    s.trim().to_lowercase()
}

/// Score a single lowercase key against an already-normalized lowercase `token`:
/// 4 = exact key, 3 = prefix match, 2 = substring match, 1 = fuzzy match, 0 = miss.
fn key_score(key: &str, token: &str, tok_chars: usize, first_char: char) -> u8 {
    if key == token {
        return 4;
    }
    if key.starts_with(token) {
        return 3;
    }
    if tok_chars >= 2 && token.starts_with(key) {
        return 3;
    }
    if tok_chars >= 2 && key.contains(token) {
        return 2;
    }
    if tok_chars >= 3 && key.contains(first_char) && fuzzy::score(token, key).is_some() {
        return 1;
    }
    0
}

/// Match quality of `query` against one [`AppCandidateMeta`] (`0..=5`).
pub fn score_app(meta: &AppCandidateMeta, query: &str) -> u8 {
    let token = normalize(query);
    if token.is_empty() {
        return 0;
    }
    score_app_norm(meta, &token)
}

fn score_app_norm(meta: &AppCandidateMeta, token: &str) -> u8 {
    let Some(first_char) = token.chars().next() else {
        return 0;
    };
    let tok_chars = token.chars().count();
    let name_trimmed = meta.name.trim();
    if name_trimmed.eq_ignore_ascii_case(token) {
        return 5;
    }
    if let Some(generic) = meta.generic_name.as_deref() {
        let g = generic.trim();
        if g.eq_ignore_ascii_case(token) || (!g.is_ascii() && normalize(g) == token) {
            return 5;
        }
    }
    let mut best = if !name_trimmed.is_ascii() {
        let name_norm = normalize(name_trimmed);
        if name_norm == token {
            return 5;
        }
        key_score(&name_norm, token, tok_chars, first_char)
    } else {
        0
    };
    if best == 4 {
        return 4;
    }
    for k in meta.keys.iter().chain(meta.pinyin_initials.iter()) {
        let s = key_score(k, token, tok_chars, first_char);
        if s > best {
            best = s;
            if best == 4 {
                return 4;
            }
        }
    }
    best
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

/// Rank installed applications matching `query`, returning `(score, Candidate)`
/// pairs (visible apps before `no_display`, then name, then id).
pub fn rank_apps_scored(
    apps: &[AppCandidateMeta],
    query: &str,
    limit: usize,
    list_all_if_empty: bool,
) -> Vec<(u8, Candidate)> {
    if apps.is_empty() || limit == 0 {
        return Vec::new();
    }
    let token = normalize(query);
    let mut scored: Vec<(u8, bool, String, &AppCandidateMeta)> = if token.is_empty() {
        if !list_all_if_empty {
            return Vec::new();
        }
        apps.iter()
            .filter(|m| !m.no_display)
            .map(|m| (1u8, false, m.name.to_lowercase(), m))
            .collect()
    } else {
        apps.iter()
            .filter_map(|m| {
                let s = score_app_norm(m, &token);
                if s == 0 {
                    return None;
                }
                if m.no_display && s < 4 {
                    return None;
                }
                Some((s, m.no_display, m.name.to_lowercase(), m))
            })
            .collect()
    };

    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.id.cmp(&b.3.id))
    });

    let mut seen = HashSet::new();
    scored
        .into_iter()
        .filter(|(_, _, name_l, m)| seen.insert((name_l.clone(), m.source.clone())))
        .take(limit)
        .map(|(score, _, _, m)| {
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

/// Detect `<app-alias> <rest>` where `<app-alias>` resolves to `@native app`.
/// Returns `Some((canonical_alias_name, rest))` when the user has typed the
/// alias plus a space (e.g. `"app "` or `"app wx"`).
pub fn split_app_alias_query<'a>(
    aliases: &[AliasDef],
    raw_input: &'a str,
) -> Option<(String, &'a str)> {
    let mut parts = raw_input.splitn(2, char::is_whitespace);
    let head = parts.next().unwrap_or("");
    let rest = parts.next()?;
    let def = alias::resolve(aliases, head)?;
    let is_app = def
        .linux
        .as_deref()
        .is_some_and(launch::is_native)
        || def.macos.as_deref().is_some_and(launch::is_native);
    is_app.then(|| (def.name.clone(), rest))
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
    let is_app = def
        .linux
        .as_deref()
        .is_some_and(launch::is_native)
        || def.macos.as_deref().is_some_and(launch::is_native);
    !is_app
}

/// Canonical completion text for `cand`, respecting whether the user typed an
/// explicit `app ` prefix for `Candidate::App`.
pub fn completion_text(app: &App, cand: &Candidate) -> Option<String> {
    match cand {
        Candidate::Shortcut { alias, key } => Some(format!("{alias} {key}")),
        Candidate::History { idx } => app.store.history.get(*idx).map(|entry| {
            let label = match alias::resolve(&app.aliases, &entry.alias) {
                Some(def) => alias::entry_label(def).to_string(),
                None => entry.alias.clone(),
            };
            let input = entry.input();
            if input.is_empty() {
                label
            } else {
                format!("{label} {input}")
            }
        }),
        Candidate::App { name, .. } => {
            if let Some((alias_name, _)) = split_app_alias_query(&app.aliases, &app.input) {
                Some(format!("{alias_name} {name}"))
            } else {
                Some(name.clone())
            }
        }
    }
}

/// Inline ghost-completion suffix to paint after the caret in muted ink.
/// Only returned when the input is non-empty, caret sits at the end, and the
/// highlighted candidate (or palette row) extends `app.input` by a clean prefix.
pub fn ghost_completion(app: &App, cands: &[Candidate]) -> Option<String> {
    if app.input.is_empty() || app.caret != app.input.chars().count() {
        return None;
    }
    let full = if let Some(sel) = app.palette {
        let items = commands::palette_items(&app.input);
        items.get(sel).map(|spec| commands::insert_text(spec))?
    } else {
        let idx = if app.cursor < cands.len() {
            app.cursor
        } else {
            0
        };
        completion_text(app, cands.get(idx)?)?
    };
    prefix_suffix(&app.input, &full)
}

/// Case-insensitive char-prefix remainder: if `full` starts with `typed` (by
/// lowercase chars) and is strictly longer, return the remaining tail of `full`.
fn prefix_suffix(typed: &str, full: &str) -> Option<String> {
    let typed_chars: Vec<char> = typed.chars().collect();
    let full_chars: Vec<char> = full.chars().collect();
    if typed_chars.is_empty() || full_chars.len() <= typed_chars.len() {
        return None;
    }
    for (a, b) in typed_chars.iter().zip(full_chars.iter()) {
        if a.to_lowercase().ne(b.to_lowercase()) {
            return None;
        }
    }
    Some(full_chars[typed_chars.len()..].iter().collect())
}

#[cfg(test)]
mod tests;
