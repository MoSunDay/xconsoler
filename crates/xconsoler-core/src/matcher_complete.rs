//! Canonical Tab-completion and inline ghost-completion helpers split out of
//! [`crate::matcher_app`] to keep module sizes well within the line budget.

use crate::alias;
use crate::commands;
use crate::matcher::Candidate;
use crate::matcher_app::{split_app_alias_query, split_app_alias_query_ref};
use crate::state::App;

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
    if app.input.is_empty()
        || (if app.input.is_ascii() {
            app.caret != app.input.len()
        } else {
            app.caret != app.input.chars().count()
        })
    {
        return None;
    }
    if let Some(sel) = app.palette {
        let items = commands::palette_items(&app.input);
        let full = items.get(sel).map(|spec| commands::insert_text(spec))?;
        return prefix_suffix(&app.input, &full);
    }
    let idx = if app.cursor < cands.len() {
        app.cursor
    } else {
        0
    };
    match cands.get(idx)? {
        Candidate::App { name, .. } => {
            if let Some((def, rest)) = split_app_alias_query_ref(&app.aliases, &app.input) {
                let prefix_len = app.input.len() - rest.len();
                let typed_head = app.input[..prefix_len].trim_end();
                if typed_head.eq_ignore_ascii_case(&def.name)
                    && prefix_len == def.name.len() + 1
                    && app.input.as_bytes()[def.name.len()] == b' '
                {
                    return if rest.is_empty() {
                        (!name.is_empty()).then(|| name.clone())
                    } else {
                        prefix_suffix(rest, name)
                    };
                }
                let full = format!("{} {name}", def.name);
                prefix_suffix(&app.input, &full)
            } else {
                prefix_suffix(&app.input, name)
            }
        }
        Candidate::History { idx } => {
            let entry = app.store.history.get(*idx)?;
            let label = match alias::resolve(&app.aliases, &entry.alias) {
                Some(def) => alias::entry_label(def),
                None => entry.alias.as_str(),
            };
            let input = entry.input_str();
            if input.is_empty() {
                prefix_suffix(&app.input, label)
            } else {
                let mut stack = [0u8; 192];
                let total = label.len() + 1 + input.len();
                if total <= stack.len() {
                    stack[..label.len()].copy_from_slice(label.as_bytes());
                    stack[label.len()] = b' ';
                    stack[label.len() + 1..total].copy_from_slice(input.as_bytes());
                    // SAFETY: `label`, `' '`, and `input` are valid UTF-8.
                    let full = unsafe { std::str::from_utf8_unchecked(&stack[..total]) };
                    prefix_suffix(&app.input, full)
                } else {
                    let full = format!("{label} {input}");
                    prefix_suffix(&app.input, &full)
                }
            }
        }
        cand => {
            let full = completion_text(app, cand)?;
            prefix_suffix(&app.input, &full)
        }
    }
}

/// Case-insensitive char-prefix remainder: if `full` starts with `typed` (by
/// lowercase chars) and is strictly longer, return the remaining tail of `full`.
pub(crate) fn prefix_suffix(typed: &str, full: &str) -> Option<String> {
    if typed.is_empty() {
        return None;
    }
    if typed.is_ascii() && full.is_ascii() {
        let tb = typed.as_bytes();
        let fb = full.as_bytes();
        if fb.len() <= tb.len() || !fb[..tb.len()].eq_ignore_ascii_case(tb) {
            return None;
        }
        return Some(full[tb.len()..].to_string());
    }
    let mut full_iter = full.char_indices();
    for a in typed.chars() {
        let (_, b) = full_iter.next()?;
        if a.to_lowercase().ne(b.to_lowercase()) {
            return None;
        }
    }
    let (rest_start, _) = full_iter.next()?;
    Some(full[rest_start..].to_string())
}
