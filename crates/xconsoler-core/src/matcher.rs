//! Candidate ranking: history always outranks shortcuts (newest first), then
//! the shortcut rows - alias-scoped for `<alias> <partial>`, fuzzy scored
//! otherwise - fill only the slots history leaves. Rows resolving to the same
//! target value appear once ([`dedup_by_value`]): history wins, aliases drop.

use std::collections::HashSet;

use crate::alias::{self, AliasDef};
use crate::exec;
use crate::fuzzy;
use crate::hooks::AppCandidateMeta;
use crate::matcher_app;
use crate::storage::Store;

/// A selectable completion candidate.
#[derive(Debug, Clone, PartialEq)]
pub enum Candidate {
    History {
        idx: usize,
    },
    /// Concrete registered shortcut: `key` is one of the alias's shortcuts
    /// (`<alias> <partial>` narrows the list, a full-query hit offers them
    /// directly).
    Shortcut {
        alias: String,
        key: String,
    },
    /// Live installed desktop application match (for `app <query>` or bare
    /// application search queries).
    App {
        id: String,
        name: String,
        detail: String,
        source: String,
    },
}

/// The single ranking rule, for a raw (untrimmed) `input`:
///
/// * Empty/whitespace input: the most recent history entries only (newest
///   first, no shortcut rows), up to `limit`.
/// * Otherwise: every history entry whose `"<entry label> <input>"`
///   fuzzy-matches the trimmed input comes first, in store order (newest
///   first, no score sort); the shortcut rows follow, and the whole list is
///   capped at `limit`. Those rows are the alias's concrete shortcut keys when
///   the input is `<alias> <partial>` (see [`shortcut_candidates`]), otherwise
///   every shortcut whose `"<name> <triggers> <key> <value>"` fuzzy-matches,
///   by score descending, ties by alias order then key order.
///
/// History keeps the top slots even in the `<alias> <partial>` case: what was
/// actually run predicts the next run better than a registry lookup that
/// merely shares the same letters, so retyping `br b` re-offers the recorded
/// `br baidu` first instead of burying it under the alias's key list.
///
/// The merged list (and the empty-query recency list) is deduplicated by
/// resolved target value before the cap: a value already shown as history
/// never repeats as a shortcut row, and equal-value history rows collapse to
/// the newest one.
pub fn ranked_candidates(
    store: &Store,
    aliases: &[AliasDef],
    input: &str,
    limit: usize,
) -> Vec<Candidate> {
    ranked_candidates_with_apps(store, aliases, &[], input, limit)
}

/// Unified ranking across history, registered shortcuts, and cached installed
/// desktop applications (`apps`, kept in memory so keystrokes never touch disk):
///
/// * Empty input: recent history only.
/// * `<app-alias> <query>`: matching history first, then alias shortcuts, then
///   live desktop app matches (or top visible apps when `<query>` is blank).
/// * `<other-alias> <query>`: matching history first, then that alias's
///   shortcuts (desktop apps stay out of the way).
/// * Bare query: matching history first, then fuzzy shortcuts, then live
///   desktop app matches (deduplicated against history and capped at `limit`).
pub fn ranked_candidates_with_apps(
    store: &Store,
    aliases: &[AliasDef],
    apps: &[AppCandidateMeta],
    input: &str,
    limit: usize,
) -> Vec<Candidate> {
    ranked_candidates_with_apps_fp(store, aliases, apps, input, limit, None)
}

/// Same as [`ranked_candidates_with_apps`], reusing a caller-supplied
/// precomputed `apps_fp` so `AppSearchIndex` skips a second 500-app scan.
pub(crate) fn ranked_candidates_with_apps_fp(
    store: &Store,
    aliases: &[AliasDef],
    apps: &[AppCandidateMeta],
    input: &str,
    limit: usize,
    apps_fp: Option<u64>,
) -> Vec<Candidate> {
    if limit == 0 {
        return Vec::new();
    }
    let query = input.trim();
    if query.is_empty() {
        let all_history: Vec<Candidate> = (0..store.history.len())
            .map(|idx| Candidate::History { idx })
            .collect();
        return dedup_by_value(store, aliases, &[], all_history, limit);
    }
    let mut out = Vec::with_capacity(limit);
    let mut seen: Vec<std::borrow::Cow<'_, str>> = Vec::with_capacity(limit);
    let mut app_history_targets: Vec<String> = Vec::new();
    let mut cached_alias_key: Option<&str> = None;
    let mut cached_alias_def: Option<&AliasDef> = None;
    let mut cached_label = "";
    let mut cached_label_ascii = true;
    let mut cached_label_has_first = false;
    let mut cached_label_has_last = false;
    let mut stack_hay = [0u8; 192];
    let mut heap_hay = String::new();
    let make_pair = |b: u8| {
        let lo = b.to_ascii_lowercase();
        let safe_non_ascii = !matches!(lo, b'k' | b's' | b'i');
        let up = if lo.is_ascii_lowercase() { lo - 32 } else { lo };
        (lo, up, safe_non_ascii)
    };
    let first_ascii_pair = query
        .as_bytes()
        .first()
        .copied()
        .filter(|&b| b < 128)
        .map(make_pair);
    let last_ascii_pair = (query.len() >= 2)
        .then(|| query.as_bytes().last().copied().filter(|&b| b < 128))
        .flatten()
        .map(make_pair);
    let has_ci_byte = |bytes: &[u8], lo: u8, up: u8| -> bool {
        if lo != up {
            bytes.iter().any(|&b| (b | 0x20) == lo)
        } else {
            bytes.contains(&lo)
        }
    };
    for (idx, entry) in store.history.iter().enumerate() {
        let (resolved_def, label) = if cached_alias_key == Some(entry.alias.as_str()) {
            (cached_alias_def, cached_label)
        } else {
            let def = alias::resolve(aliases, &entry.alias);
            let lbl = match def {
                Some(d) => alias::entry_label(d),
                None => entry.alias.as_str(),
            };
            cached_alias_key = Some(entry.alias.as_str());
            cached_alias_def = def;
            cached_label = lbl;
            cached_label_ascii = lbl.is_ascii();
            cached_label_has_last = last_ascii_pair
                .is_some_and(|(lo, up, _)| has_ci_byte(lbl.as_bytes(), lo, up));
            cached_label_has_first = first_ascii_pair
                .is_some_and(|(lo, up, _)| has_ci_byte(lbl.as_bytes(), lo, up));
            (def, lbl)
        };
        let inp = entry.input_str();
        let ib = inp.as_bytes();
        if let Some((lo, up, safe_non_ascii)) = last_ascii_pair {
            if !cached_label_has_last
                && (safe_non_ascii || (cached_label_ascii && inp.is_ascii()))
                && !has_ci_byte(ib, lo, up)
            {
                continue;
            }
        }
        if let Some((lo, up, safe_non_ascii)) = first_ascii_pair {
            if !cached_label_has_first
                && (safe_non_ascii || (cached_label_ascii && inp.is_ascii()))
                && !has_ci_byte(ib, lo, up)
            {
                continue;
            }
        }
        let total_len = label.len() + 1 + inp.len();
        let hay: &str = if total_len <= stack_hay.len() {
            stack_hay[..label.len()].copy_from_slice(label.as_bytes());
            stack_hay[label.len()] = b' ';
            stack_hay[label.len() + 1..total_len].copy_from_slice(ib);
            // SAFETY: `label`, `' '`, and `inp` are valid UTF-8.
            unsafe { std::str::from_utf8_unchecked(&stack_hay[..total_len]) }
        } else {
            heap_hay.clear();
            heap_hay.push_str(label);
            heap_hay.push(' ');
            heap_hay.push_str(inp);
            heap_hay.as_str()
        };
        if fuzzy::score(query, hay).is_none() {
            continue;
        }
        let val = match resolved_def {
            Some(def) => exec::resolve_shortcuts_cow(def, inp),
            None => std::borrow::Cow::Borrowed(inp),
        };
        if seen.iter().any(|s| s.as_ref() == val.as_ref()) {
            continue;
        }
        if let Some(def) = resolved_def {
            if is_app_alias(def) {
                let target = val.trim().to_lowercase();
                if !target.is_empty() {
                    app_history_targets.push(target);
                }
            }
        }
        seen.push(val);
        out.push(Candidate::History { idx });
        if out.len() >= limit {
            return out;
        }
    }

    let app_scoped = matcher_app::split_app_alias_query_ref(aliases, input);
    let need = limit.saturating_add(seen.len());
    let (direct_shortcuts, weak_shortcuts) = if let Some((def, _)) = app_scoped {
        if def.shortcuts.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            (shortcut_candidates(aliases, input, need), Vec::new())
        }
    } else {
        let scoped = shortcut_candidates(aliases, input, need);
        if !scoped.is_empty() {
            (scoped, Vec::new())
        } else {
            fuzzy_shortcuts_partitioned(aliases, query, need)
        }
    };

    for c in direct_shortcuts {
        if out.len() >= limit {
            return out;
        }
        let keep = match value_of(store, aliases, &c) {
            Some(v) => {
                if seen.iter().any(|s| s.as_ref() == v.as_str()) {
                    false
                } else {
                    seen.push(std::borrow::Cow::Owned(v));
                    true
                }
            }
            None => true,
        };
        if keep {
            out.push(c);
        }
    }
    if out.len() >= limit {
        return out;
    }

    let app_limit = limit
        .saturating_add(app_history_targets.len())
        .saturating_add(seen.len());
    let app_hits = if let Some((_, rest)) = app_scoped {
        matcher_app::rank_apps_scored_with_fp(apps, rest, app_limit, true, apps_fp)
    } else if matcher_app::is_scoped_non_app_alias(aliases, input) {
        Vec::new()
    } else {
        matcher_app::rank_apps_scored_with_fp(apps, query, app_limit, false, apps_fp)
    };

    // Ultra-fast zero-alloc path when no app history targets and no weak shortcuts exist:
    // `app_hits` is already sorted by score desc, and `out` has `<= limit` items.
    if app_history_targets.is_empty() && weak_shortcuts.is_empty() {
        for (_, c) in app_hits {
            if out.len() >= limit {
                break;
            }
            if let Candidate::App {
                ref id,
                ref name,
                ref source,
                ..
            } = c
            {
                let unique_src = is_unique_app_source(source);
                let dup = (unique_src && seen.iter().any(|s| s.as_ref() == source.as_str()))
                    || out.iter().any(|existing| {
                        matches!(existing, Candidate::App { id: eid, name: ename, source: esrc, .. }
                            if eq_ci_str(eid, id)
                                || eq_ci_str(ename, name)
                                || (unique_src && esrc == source))
                    });
                if dup {
                    continue;
                }
            }
            out.push(c);
        }
        return out;
    }

    let mut seen_apps: HashSet<String> = HashSet::new();
    if !app_hits.is_empty() && !app_history_targets.is_empty() {
        for target in &app_history_targets {
            seen_apps.insert(target.clone());
            for meta in apps {
                if app_meta_matches_target(meta, target) {
                    seen_apps.insert(meta.name.to_lowercase());
                    seen_apps.insert(meta.id.to_lowercase());
                    if is_unique_app_source(&meta.source) {
                        seen_apps.insert(meta.source.clone());
                    }
                }
            }
        }
    }

    let (strong_apps, other_apps): (Vec<_>, Vec<_>) = if weak_shortcuts.is_empty() {
        (app_hits, Vec::new())
    } else {
        app_hits.into_iter().partition(|(score, _)| *score >= 4)
    };

    for c in strong_apps
        .into_iter()
        .map(|(_, c)| c)
        .chain(weak_shortcuts)
        .chain(other_apps.into_iter().map(|(_, c)| c))
    {
        if out.len() >= limit {
            break;
        }
        let keep = match &c {
            Candidate::Shortcut { .. } => match value_of(store, aliases, &c) {
                Some(v) => {
                    if seen.iter().any(|s| s.as_ref() == v.as_str()) {
                        false
                    } else {
                        seen.push(std::borrow::Cow::Owned(v));
                        true
                    }
                }
                None => true,
            },
            Candidate::App {
                id, name, source, ..
            } => {
                let id_l = id.to_lowercase();
                let name_l = name.to_lowercase();
                let unique_src = is_unique_app_source(source);
                if seen_apps.contains(&id_l)
                    || seen_apps.contains(&name_l)
                    || (unique_src
                        && (seen_apps.contains(source)
                            || seen.iter().any(|s| s.as_ref() == source.as_str())))
                {
                    false
                } else {
                    seen_apps.insert(id_l);
                    seen_apps.insert(name_l);
                    if unique_src {
                        seen_apps.insert(source.clone());
                        seen.push(std::borrow::Cow::Owned(source.clone()));
                    }
                    true
                }
            }
            Candidate::History { .. } => true,
        };
        if keep {
            out.push(c);
        }
    }
    out
}

#[inline]
fn eq_ci_str(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(b)
    } else {
        a.chars()
            .flat_map(char::to_lowercase)
            .eq(b.chars().flat_map(char::to_lowercase))
    }
}

/// The target text a candidate would run: a history entry resolves its
/// recorded shorthand through the alias's shortcuts (exactly what a replay
/// executes - `br baidu` and a raw `br https://…` are the same target), a
/// shortcut row carries its expansion directly. `None` only for a shortcut
/// row whose alias (or key) is gone; a history row with a dangling alias
/// still yields its raw input, so identical inputs keep deduplicating.
/// `None` rows dedup against nothing.
fn value_of(store: &Store, aliases: &[AliasDef], cand: &Candidate) -> Option<String> {
    match cand {
        Candidate::History { idx } => {
            let entry = store.history.get(*idx)?;
            let raw = entry.input_str();
            Some(match alias::resolve(aliases, &entry.alias) {
                Some(def) => exec::resolve_shortcuts(def, raw),
                None => raw.to_string(),
            })
        }
        Candidate::Shortcut { alias, key } => alias::resolve(aliases, alias)
            .and_then(|def| def.shortcuts.get(key))
            .map(|v| v.trim().to_string()),
        Candidate::App { source, .. } => Some(source.clone()),
    }
}

/// True when `def` is an `@native app` alias on the active platform.
fn is_app_alias(def: &AliasDef) -> bool {
    exec::uses_native_app(def, crate::platform::current())
}

/// Exact same target-resolution predicate as `run::find_app_meta` (`name`, `id`,
/// `exec_hint`, or `exec_basename`), avoiding false suppression via generic `meta.keys`.
fn app_meta_matches_target(meta: &AppCandidateMeta, target_lower: &str) -> bool {
    let eq_low = |s: &str| {
        if s.is_ascii() && target_lower.is_ascii() {
            s.eq_ignore_ascii_case(target_lower)
        } else {
            s.chars()
                .flat_map(char::to_lowercase)
                .eq(target_lower.chars())
        }
    };
    eq_low(&meta.name)
        || eq_low(&meta.id)
        || meta.exec_hint.as_deref().is_some_and(|e| {
            eq_low(e)
                || crate::hooks::exec_basename(e)
                    .as_deref()
                    .is_some_and(eq_low)
        })
}

/// True when `source` uniquely identifies a desktop entry or bundle path rather
/// than a shared generic origin label such as `"desktop"` or `"bench"`.
#[inline]
fn is_unique_app_source(source: &str) -> bool {
    source.contains('/') || source.ends_with(".desktop") || source.ends_with(".app")
}

/// Keep the first `limit` rows per resolved value and drop duplicates - history
/// rows come first, so a value history already shows never repeats as a shortcut
/// or live desktop-app row. Unevaluable rows ([`value_of`] returned `None`)
/// always stay.
fn dedup_by_value(
    store: &Store,
    aliases: &[AliasDef],
    apps: &[AppCandidateMeta],
    cands: impl IntoIterator<Item = Candidate>,
    limit: usize,
) -> Vec<Candidate> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut seen_apps: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(limit);
    for c in cands {
        if out.len() >= limit {
            break;
        }
        let keep = match &c {
            Candidate::History { idx } => {
                if let Some(entry) = store.history.get(*idx) {
                    if let Some(def) = alias::resolve(aliases, &entry.alias) {
                        if is_app_alias(def) {
                            let target = exec::resolve_shortcuts(def, entry.input_str())
                                .trim()
                                .to_lowercase();
                            if !target.is_empty() {
                                seen_apps.insert(target.clone());
                                for meta in apps {
                                    if app_meta_matches_target(meta, &target) {
                                        seen_apps.insert(meta.name.to_lowercase());
                                        seen_apps.insert(meta.id.to_lowercase());
                                        if is_unique_app_source(&meta.source) {
                                            seen_apps.insert(meta.source.clone());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                match value_of(store, aliases, &c) {
                    Some(v) => seen.insert(v),
                    None => true,
                }
            }
            Candidate::Shortcut { .. } => match value_of(store, aliases, &c) {
                Some(v) => seen.insert(v),
                None => true,
            },
            Candidate::App {
                id, name, source, ..
            } => {
                let id_l = id.to_lowercase();
                let name_l = name.to_lowercase();
                let unique_src = is_unique_app_source(source);
                if seen_apps.contains(&id_l)
                    || seen_apps.contains(&name_l)
                    || (unique_src && seen_apps.contains(source))
                {
                    false
                } else {
                    seen_apps.insert(id_l);
                    seen_apps.insert(name_l);
                    if unique_src {
                        seen_apps.insert(source.clone());
                        seen.insert(source.clone())
                    } else {
                        true
                    }
                }
            }
        };
        if keep {
            out.push(c);
        }
    }
    out
}

/// Rank candidates for `query` (whitespace-trimmed): the same rule as
/// [`ranked_candidates`], for callers that already hold a trimmed query.
pub fn candidates(
    store: &Store,
    aliases: &[AliasDef],
    query: &str,
    limit: usize,
) -> Vec<Candidate> {
    ranked_candidates(store, aliases, query, limit)
}

#[inline]
fn push_top_shortcut<'a>(
    top: &mut Vec<(i32, usize, &'a str, &'a str)>,
    limit: usize,
    entry: (i32, usize, &'a str, &'a str),
) {
    if limit == 0 {
        return;
    }
    let cmp_entry = |a: &(i32, usize, &str, &str), b: &(i32, usize, &str, &str)| {
        b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.3.cmp(b.3))
    };
    if top.len() == limit && cmp_entry(&entry, &top[limit - 1]) != std::cmp::Ordering::Less {
        return;
    }
    let ins = top
        .binary_search_by(|probe| cmp_entry(probe, &entry))
        .unwrap_or_else(|e| e);
    if ins < limit {
        top.insert(ins, entry);
        if top.len() > limit {
            top.pop();
        }
    }
}

/// Bounded Top-K fuzzy shortcuts partitioned directly into `(direct, weak)`
/// while keeping borrowed slices until the final `<= limit` winners are cloned.
fn fuzzy_shortcuts_partitioned(
    aliases: &[AliasDef],
    query: &str,
    limit: usize,
) -> (Vec<Candidate>, Vec<Candidate>) {
    let q_ascii = query.is_ascii();
    let q_bytes = query.as_bytes();
    let q_low_owned = if q_ascii {
        String::new()
    } else {
        query.to_lowercase()
    };
    let starts_ci = |hay: &str| {
        if q_ascii && hay.is_ascii() {
            hay.len() >= q_bytes.len() && hay.as_bytes()[..q_bytes.len()].eq_ignore_ascii_case(q_bytes)
        } else if q_ascii {
            hay.chars()
                .take(q_bytes.len())
                .zip(q_bytes.iter())
                .all(|(c, &b)| c.is_ascii() && (c as u8).eq_ignore_ascii_case(&b))
                && hay.chars().count() >= q_bytes.len()
        } else {
            hay.to_lowercase().starts_with(&q_low_owned)
        }
    };

    let first_ascii_pair = query.as_bytes().first().copied().filter(|&b| b < 128).map(|b| {
        let lo = b.to_ascii_lowercase();
        if lo.is_ascii_lowercase() {
            (lo, lo - 32)
        } else {
            (lo, lo)
        }
    });
    let last_ascii_pair = (query.len() >= 2)
        .then(|| query.as_bytes().last().copied().filter(|&b| b < 128))
        .flatten()
        .map(|b| {
            let lo = b.to_ascii_lowercase();
            if lo.is_ascii_lowercase() {
                (lo, lo - 32)
            } else {
                (lo, lo)
            }
        });
    let mut top_direct: Vec<(i32, usize, &str, &str)> = Vec::with_capacity(limit + 1);
    let mut top_weak: Vec<(i32, usize, &str, &str)> = Vec::with_capacity(limit + 1);
    let mut haystack = String::with_capacity(128);
    for (order, def) in aliases.iter().enumerate() {
        if def.shortcuts.is_empty() {
            continue;
        }
        let alias_starts = starts_ci(&def.name);
        haystack.clear();
        haystack.push_str(&def.name);
        haystack.push(' ');
        for (ti, trig) in def.triggers.iter().enumerate() {
            if ti > 0 {
                haystack.push(' ');
            }
            haystack.push_str(trig);
        }
        haystack.push(' ');
        let prefix_len = haystack.len();
        let prefix_ascii = haystack.is_ascii();
        let prefix_has_first = first_ascii_pair.is_some_and(|(lo, up)| {
            haystack.as_bytes().iter().any(|&b| b == lo || b == up)
        });
        let prefix_has_last = last_ascii_pair.is_some_and(|(lo, up)| {
            haystack.as_bytes().iter().any(|&b| b == lo || b == up)
        });
        for (key, value) in &def.shortcuts {
            if prefix_ascii && key.is_ascii() && value.is_ascii() {
                if let Some((lo, up)) = last_ascii_pair {
                    if !prefix_has_last
                        && !key.as_bytes().iter().any(|&b| b == lo || b == up)
                        && !value.as_bytes().iter().any(|&b| b == lo || b == up)
                    {
                        continue;
                    }
                }
                if let Some((lo, up)) = first_ascii_pair {
                    if !prefix_has_first
                        && !key.as_bytes().iter().any(|&b| b == lo || b == up)
                        && !value.as_bytes().iter().any(|&b| b == lo || b == up)
                    {
                        continue;
                    }
                }
            }
            haystack.truncate(prefix_len);
            haystack.push_str(key);
            haystack.push(' ');
            haystack.push_str(value);
            if let Some(s) = fuzzy::score(query, &haystack) {
                let entry = (s, order, def.name.as_str(), key.as_str());
                if alias_starts || starts_ci(key) {
                    push_top_shortcut(&mut top_direct, limit, entry);
                } else {
                    push_top_shortcut(&mut top_weak, limit, entry);
                }
            }
        }
    }
    let to_cands = |v: Vec<(i32, usize, &str, &str)>| -> Vec<Candidate> {
        v.into_iter()
            .map(|(_, _, alias, key)| Candidate::Shortcut {
                alias: alias.to_string(),
                key: key.to_string(),
            })
            .collect()
    };
    (to_cands(top_direct), to_cands(top_weak))
}

/// Concrete-shortcut sub-candidates for a raw input of the form
/// `<alias> <partial>`. A bare `br` (no whitespace yet) yields nothing, so
/// [`ranked_candidates`] falls back to the fuzzy-scored shortcut rows; once
/// there is a space the alias's own shortcuts take over those rows, ranked by
/// fuzzy score on the key (every key when the partial is empty), ties by key
/// order. Matching history entries still outrank them.
pub fn shortcut_candidates(aliases: &[AliasDef], input: &str, limit: usize) -> Vec<Candidate> {
    let mut parts = input.splitn(2, char::is_whitespace);
    let head = parts.next().unwrap_or("");
    let Some(rest) = parts.next() else {
        return Vec::new();
    };
    let Some(def) = alias::resolve(aliases, head) else {
        return Vec::new();
    };
    if def.shortcuts.is_empty() {
        return Vec::new();
    }
    let partial = rest.trim();
    if limit == 0 {
        return Vec::new();
    }
    if partial.is_empty() {
        return def
            .shortcuts
            .keys()
            .take(limit)
            .map(|k| Candidate::Shortcut {
                alias: def.name.clone(),
                key: k.clone(),
            })
            .collect();
    }
    let first_ascii_pair = partial.as_bytes().first().copied().filter(|&b| b < 128).map(|b| {
        let lo = b.to_ascii_lowercase();
        if lo.is_ascii_lowercase() {
            (lo, lo - 32)
        } else {
            (lo, lo)
        }
    });
    let last_ascii_pair = (partial.len() >= 2)
        .then(|| partial.as_bytes().last().copied().filter(|&b| b < 128))
        .flatten()
        .map(|b| {
            let lo = b.to_ascii_lowercase();
            if lo.is_ascii_lowercase() {
                (lo, lo - 32)
            } else {
                (lo, lo)
            }
        });
    let mut top: Vec<(i32, &String)> = Vec::with_capacity(limit + 1);
    for k in def.shortcuts.keys() {
        if k.is_ascii() {
            if let Some((lo, up)) = last_ascii_pair {
                if !k.as_bytes().iter().any(|&b| b == lo || b == up) {
                    continue;
                }
            }
            if let Some((lo, up)) = first_ascii_pair {
                if !k.as_bytes().iter().any(|&b| b == lo || b == up) {
                    continue;
                }
            }
        }
        let Some(s) = fuzzy::score(partial, k) else {
            continue;
        };
        if top.len() == limit && (s < top[limit - 1].0 || (s == top[limit - 1].0 && k >= top[limit - 1].1)) {
            continue;
        }
        let ins = top
            .binary_search_by(|(ps, pk)| s.cmp(ps).then_with(|| pk.cmp(&k)))
            .unwrap_or_else(|e| e);
        if ins < limit {
            top.insert(ins, (s, k));
            if top.len() > limit {
                top.pop();
            }
        }
    }
    top.into_iter()
        .map(|(_, k)| Candidate::Shortcut {
            alias: def.name.clone(),
            key: k.clone(),
        })
        .collect()
}

#[cfg(test)]
#[path = "matcher_tests.rs"]
mod tests;
