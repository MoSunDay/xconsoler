//! Candidate ranking: history always outranks shortcuts (newest first), then
//! the shortcut rows - alias-scoped for `<alias> <partial>`, fuzzy scored
//! otherwise - fill only the slots history leaves. Rows resolving to the same
//! target value appear once ([`dedup_by_value`]): history wins, aliases drop.

use std::collections::HashSet;

use crate::alias::{self, AliasDef};
use crate::exec;
use crate::fuzzy;
use crate::hooks::AppCandidateMeta;
use crate::launch;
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
    let query = input.trim();
    if query.is_empty() {
        return dedup_by_value(store, aliases, &[], recent_history(store, limit), limit);
    }

    let app_scoped = matcher_app::split_app_alias_query(aliases, input);
    let scoped = shortcut_candidates(aliases, input, limit);
    let has_scoped = !scoped.is_empty();
    let shortcuts = if !has_scoped {
        if app_scoped.is_some() {
            Vec::new()
        } else {
            fuzzy_shortcuts(aliases, query)
        }
    } else {
        scoped
    };

    let app_hits = if let Some((_, rest)) = app_scoped.as_ref() {
        matcher_app::rank_apps_scored(apps, rest, limit, true)
    } else if matcher_app::is_scoped_non_app_alias(aliases, input) {
        Vec::new()
    } else {
        matcher_app::rank_apps_scored(apps, query, limit, false)
    };

    let (strong_apps, other_apps): (Vec<_>, Vec<_>) =
        app_hits.into_iter().partition(|(score, _)| *score >= 4);
    let q_low = query.to_lowercase();
    let q_ascii = q_low.is_ascii();
    let starts_ci = |hay: &str| {
        if q_ascii && hay.is_ascii() {
            hay.len() >= q_low.len() && hay.as_bytes()[..q_low.len()].eq_ignore_ascii_case(q_low.as_bytes())
        } else {
            hay.to_lowercase().starts_with(&q_low)
        }
    };
    let (direct_shortcuts, weak_shortcuts): (Vec<_>, Vec<_>) = if has_scoped {
        (shortcuts, Vec::new())
    } else {
        shortcuts.into_iter().partition(|c| match c {
            Candidate::Shortcut { alias, key } => starts_ci(alias) || starts_ci(key),
            _ => false,
        })
    };

    dedup_by_value(
        store,
        aliases,
        apps,
        history_hits(store, aliases, query)
            .into_iter()
            .chain(direct_shortcuts)
            .chain(strong_apps.into_iter().map(|(_, c)| c))
            .chain(weak_shortcuts)
            .chain(other_apps.into_iter().map(|(_, c)| c)),
        limit,
    )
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

/// True when `def` is an `@native app` alias on either platform.
fn is_app_alias(def: &AliasDef) -> bool {
    def.linux.as_deref().is_some_and(launch::is_native)
        || def.macos.as_deref().is_some_and(launch::is_native)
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
                                let ascii = target.is_ascii();
                                for meta in apps {
                                    let matched = if ascii {
                                        meta.name.eq_ignore_ascii_case(&target)
                                            || meta.id.eq_ignore_ascii_case(&target)
                                            || meta
                                                .exec_hint
                                                .as_deref()
                                                .is_some_and(|e| e.eq_ignore_ascii_case(&target))
                                            || meta.keys.iter().any(|k| k == &target)
                                    } else {
                                        meta.keys.iter().any(|k| k == &target)
                                            || meta.name.to_lowercase() == target
                                    };
                                    if matched {
                                        seen_apps.insert(meta.name.to_lowercase());
                                        seen_apps.insert(meta.id.to_lowercase());
                                        seen_apps.insert(meta.source.clone());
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
                if seen_apps.contains(&id_l)
                    || seen_apps.contains(&name_l)
                    || seen_apps.contains(source)
                {
                    false
                } else {
                    seen_apps.insert(id_l);
                    seen_apps.insert(name_l);
                    seen_apps.insert(source.clone());
                    seen.insert(source.clone())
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

/// The most recent history entries, newest first. An empty bar shows what was
/// run last, never shortcuts (they come back as soon as a character is typed).
/// The caller deduplicates equal-value entries, keeping the newest.
fn recent_history(store: &Store, limit: usize) -> Vec<Candidate> {
    (0..store.history.len().min(limit))
        .map(|idx| Candidate::History { idx })
        .collect()
}

/// History entries fuzzy-matching `query` on `"<entry label> <input>"`, in
/// store order (newest first). No score sort: recency is the whole point.
fn history_hits(store: &Store, aliases: &[AliasDef], query: &str) -> Vec<Candidate> {
    let mut haystack = String::with_capacity(64);
    store
        .history
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            let label = match alias::resolve(aliases, &entry.alias) {
                Some(def) => alias::entry_label(def),
                None => entry.alias.as_str(),
            };
            haystack.clear();
            haystack.push_str(label);
            haystack.push(' ');
            haystack.push_str(entry.input_str());
            fuzzy::score(query, &haystack).is_some()
        })
        .map(|(idx, _)| Candidate::History { idx })
        .collect()
}

/// Concrete shortcuts fuzzy-matching `query`, by score descending, ties by
/// alias order then key order. Uncapped: the caller owns the limit.
fn fuzzy_shortcuts(aliases: &[AliasDef], query: &str) -> Vec<Candidate> {
    // Reuse one scratch haystack buffer and sort borrowed slices before
    // cloning only the winning Candidate strings.
    let mut ranked: Vec<(i32, usize, &str, &str)> = Vec::new();
    let mut haystack = String::with_capacity(128);
    for (order, def) in aliases.iter().enumerate() {
        if def.shortcuts.is_empty() {
            continue;
        }
        let triggers_joined = def.triggers.join(" ");
        for (key, value) in &def.shortcuts {
            haystack.clear();
            haystack.push_str(&def.name);
            haystack.push(' ');
            haystack.push_str(&triggers_joined);
            haystack.push(' ');
            haystack.push_str(key);
            haystack.push(' ');
            haystack.push_str(value);
            if let Some(s) = fuzzy::score(query, &haystack) {
                ranked.push((s, order, def.name.as_str(), key.as_str()));
            }
        }
    }
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.3.cmp(b.3)));
    ranked
        .into_iter()
        .map(|(_, _, alias, key)| Candidate::Shortcut {
            alias: alias.to_string(),
            key: key.to_string(),
        })
        .collect()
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
    let mut scored: Vec<(i32, &String)> = def
        .shortcuts
        .keys()
        .filter_map(|k| {
            if partial.is_empty() {
                Some((0, k))
            } else {
                fuzzy::score(partial, k).map(|s| (s, k))
            }
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, k)| Candidate::Shortcut {
            alias: def.name.clone(),
            key: k.clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::HistoryEntry;

    fn history(alias: &str, input: &str, ts: u64) -> HistoryEntry {
        HistoryEntry::new(alias, input, ts)
    }

    fn with_shortcuts() -> Vec<AliasDef> {
        let mut def = alias::defaults().remove(0); // br (seeded default)
        def.shortcuts.clear(); // fixture: exactly the shortcuts below
        def.shortcuts
            .insert("baidu".to_string(), "https://www.baidu.com".to_string());
        def.shortcuts
            .insert("gh".to_string(), "https://github.com".to_string());
        vec![def]
    }

    #[test]
    fn shortcut_candidates_need_a_space_after_the_trigger() {
        let aliases = with_shortcuts();
        assert!(
            shortcut_candidates(&aliases, "br", 8).is_empty(),
            "bare alias"
        );
        assert!(
            shortcut_candidates(&aliases, "nope x", 8).is_empty(),
            "unknown head"
        );
        assert!(
            shortcut_candidates(&alias::defaults(), "cd x", 8).is_empty(),
            "no shortcuts"
        );
    }

    #[test]
    fn shortcut_candidates_list_and_filter_keys() {
        let aliases = with_shortcuts();
        assert_eq!(
            shortcut_candidates(&aliases, "br ", 8),
            vec![
                Candidate::Shortcut {
                    alias: "br".to_string(),
                    key: "baidu".to_string()
                },
                Candidate::Shortcut {
                    alias: "br".to_string(),
                    key: "gh".to_string()
                },
            ],
            "empty partial lists every key, ties by key order"
        );
        assert_eq!(
            shortcut_candidates(&aliases, "br bai", 8),
            vec![Candidate::Shortcut {
                alias: "br".to_string(),
                key: "baidu".to_string()
            }]
        );
        assert!(
            shortcut_candidates(&aliases, "br zzz", 8).is_empty(),
            "no key matches"
        );
        assert_eq!(
            shortcut_candidates(&aliases, "br ", 1).len(),
            1,
            "limit applies"
        );
    }

    /// Empty input shows the recent history only - no shortcut rows, even
    /// though the limit would leave room for them. Whitespace counts as
    /// empty.
    #[test]
    fn empty_query_lists_recent_history_only() {
        let mut store = Store::default();
        store.history.push(history("br", "a", 2));
        store.history.push(history("br", "b", 1));
        let aliases = alias::defaults();

        let out = candidates(&store, &aliases, "   ", 10);
        assert_eq!(
            out,
            vec![Candidate::History { idx: 0 }, Candidate::History { idx: 1 },]
        );
        assert!(
            out.iter().all(|c| !matches!(c, Candidate::Shortcut { .. })),
            "shortcuts stay out of the empty-input list: {out:?}"
        );
    }

    #[test]
    fn empty_query_without_history_is_empty_even_with_aliases() {
        let store = Store::default();
        for query in ["", "  "] {
            assert_eq!(
                candidates(&store, &alias::defaults(), query, 10),
                Vec::new(),
                "query {query:?}"
            );
        }
    }

    #[test]
    fn empty_query_limit_one_history_only() {
        let mut store = Store::default();
        store.history.push(history("br", "a", 2));
        store.history.push(history("br", "b", 1));
        let out = candidates(&store, &alias::defaults(), "", 1);
        assert_eq!(out, vec![Candidate::History { idx: 0 }]);
    }

    #[test]
    fn empty_query_caps_the_recent_history_at_the_limit() {
        let mut store = Store::default();
        for i in 0..12 {
            store.history.push(history("br", &format!("x{i}"), 12 - i));
        }
        let out = candidates(&store, &alias::defaults(), "", 10);
        assert_eq!(out.len(), 10, "limit caps the recent list: {out:?}");
        assert_eq!(out[0], Candidate::History { idx: 0 }, "newest first");
        assert_eq!(out[9], Candidate::History { idx: 9 });
    }

    #[test]
    fn newer_history_outranks_older_and_shortcuts() {
        let mut store = Store::default();
        store.history.push(history("br", "newest", 20));
        store.history.push(history("br", "older", 10));
        let out = candidates(&store, &alias::defaults(), "br", 10);
        assert_eq!(
            out,
            vec![
                Candidate::History { idx: 0 },
                Candidate::History { idx: 1 },
                Candidate::Shortcut {
                    alias: "br".to_string(),
                    key: "baidu".to_string()
                },
                Candidate::Shortcut {
                    alias: "br".to_string(),
                    key: "gm".to_string()
                },
            ]
        );
    }

    /// History order wins over fuzzy score: the older `gm` entry scores a
    /// prefix bonus, yet the newer `br gm` entry is emitted first.
    #[test]
    fn newer_history_beats_higher_fuzzy_score() {
        let mut store = Store::default();
        store.history.push(history("br", "gm", 2));
        store.history.push(history("gm", "x", 1));
        let out = candidates(&store, &alias::defaults(), "gm", 10);
        // The `gm` key row resolves to the same target as `br gm`: dedup
        // drops it, history order is the whole list.
        assert_eq!(
            out,
            vec![Candidate::History { idx: 0 }, Candidate::History { idx: 1 }]
        );
    }

    /// Shortcuts only fill the slots history leaves: with one matching
    /// history entry, `limit = 1` hides them and `limit = 2` shows the first.
    #[test]
    fn shortcuts_only_fill_the_slots_history_leaves() {
        let mut store = Store::default();
        store.history.push(history("br", "baidu", 1));
        let aliases = alias::defaults();

        assert_eq!(
            candidates(&store, &aliases, "br", 1),
            vec![Candidate::History { idx: 0 }]
        );
        // The `baidu` key row resolves to the same target as the recorded
        // `br baidu` and is deduplicated away *before* the cap, so the `gm`
        // row (a different value) slides into the slot it freed.
        assert_eq!(
            candidates(&store, &aliases, "br", 2),
            vec![
                Candidate::History { idx: 0 },
                Candidate::Shortcut {
                    alias: "br".to_string(),
                    key: "gm".to_string()
                },
            ]
        );
    }

    /// The `<alias> <partial>` case narrows the shortcut rows to that alias's
    /// own keys, but history still owns the top slots: a run the user actually
    /// made predicts the next run better than a registry lookup that merely
    /// shares the same letters.
    #[test]
    fn history_outranks_alias_scoped_shortcuts() {
        let aliases = with_shortcuts();

        // The scoped `baidu` key row resolves to the same target as the
        // recorded `br baidu`: the value shows once, as history.
        let mut store = Store::default();
        store.history.push(history("br", "baidu", 1));
        assert_eq!(
            ranked_candidates(&store, &aliases, "br b", 5),
            vec![Candidate::History { idx: 0 }],
            "history wins, the duplicate key row drops"
        );

        // A recorded run with a different target leaves the narrowed keys in
        // place, after history.
        let mut store = Store::default();
        store.history.push(history("br", "bb", 1));
        assert_eq!(
            ranked_candidates(&store, &aliases, "br b", 5),
            vec![
                Candidate::History { idx: 0 },
                Candidate::Shortcut {
                    alias: "br".to_string(),
                    key: "baidu".to_string()
                },
            ],
            "history first, then the alias's narrowed keys"
        );
    }

    /// History alone can fill the whole cap: the alias-scoped shortcut rows are
    /// pushed out entirely, exactly like the fuzzy-scored ones already were.
    #[test]
    fn history_can_fill_the_cap_before_alias_scoped_shortcuts() {
        let mut store = Store::default();
        store.history.push(history("br", "baidu", 3));
        store.history.push(history("br", "bai", 2));
        store.history.push(history("br", "b", 1));
        let aliases = with_shortcuts();

        let out = ranked_candidates(&store, &aliases, "br b", 2);
        assert_eq!(
            out,
            vec![Candidate::History { idx: 0 }, Candidate::History { idx: 1 }],
            "newest first, no slot left for the shortcuts"
        );
        assert!(
            out.iter().all(|c| !matches!(c, Candidate::Shortcut { .. })),
            "no shortcut row survives a full history: {out:?}"
        );
    }

    /// `candidates` is the very same rule as `ranked_candidates`, so the
    /// empty bar and the typed bar cannot drift apart.
    #[test]
    fn candidates_is_the_ranked_rule() {
        let mut store = Store::default();
        store.history.push(history("br", "baidu", 1));
        let aliases = with_shortcuts();
        for input in ["", "   ", "br", "br b", "baidu", "zzz"] {
            assert_eq!(
                candidates(&store, &aliases, input, 5),
                ranked_candidates(&store, &aliases, input, 5),
                "input {input:?}"
            );
        }
    }

    /// Only concrete registered shortcuts become rows: a single letter can
    /// hit several rows (the alias name is part of every haystack), `baidu`
    /// hits only the baidu row, while plain aliases (`cd`) yield nothing.
    #[test]
    fn single_letter_query_matches_concrete_shortcuts_only() {
        let store = Store::default();
        assert_eq!(
            candidates(&store, &alias::defaults(), "b", 5),
            vec![
                Candidate::Shortcut {
                    alias: "br".to_string(),
                    key: "baidu".to_string()
                },
                Candidate::Shortcut {
                    alias: "br".to_string(),
                    key: "gm".to_string()
                },
            ],
            "the alias name makes every br row carry a 'b'"
        );
        assert_eq!(
            candidates(&store, &alias::defaults(), "baidu", 5),
            vec![Candidate::Shortcut {
                alias: "br".to_string(),
                key: "baidu".to_string()
            }],
            "only the baidu key/value matches its own name"
        );
        assert_eq!(
            candidates(&store, &alias::defaults(), "br", 5),
            vec![
                Candidate::Shortcut {
                    alias: "br".to_string(),
                    key: "baidu".to_string()
                },
                Candidate::Shortcut {
                    alias: "br".to_string(),
                    key: "gm".to_string()
                },
            ],
            "both br urls are hit, key order breaks the score tie"
        );
        assert!(
            candidates(&store, &alias::defaults(), "cd", 5).is_empty(),
            "bare aliases without concrete shortcuts never become rows"
        );
    }

    #[test]
    fn unknown_history_alias_uses_own_name() {
        let mut store = Store::default();
        store.history.push(history("mytool", "arg", 1));
        let out = candidates(&store, &alias::defaults(), "mytool", 5);
        assert_eq!(out, vec![Candidate::History { idx: 0 }]);
    }

    #[test]
    fn limit_truncates_ranked_results() {
        let mut store = Store::default();
        for i in 0..5 {
            store.history.push(history("br", &format!("x{i}"), i));
        }
        let out = candidates(&store, &alias::defaults(), "x", 2);
        assert_eq!(
            out,
            vec![Candidate::History { idx: 0 }, Candidate::History { idx: 1 }]
        );
    }

    /// A fuzzy-ranked shortcut row whose expansion equals a shown history
    /// target is a duplicate: it drops, other fuzzy rows stay.
    #[test]
    fn fuzzy_shortcut_duplicate_of_history_drops() {
        let mut store = Store::default();
        store.history.push(history("br", "baidu", 1));
        let aliases = with_shortcuts();

        assert_eq!(
            ranked_candidates(&store, &aliases, "baidu", 5),
            vec![Candidate::History { idx: 0 }],
            "the baidu key row shares the history target and drops"
        );
    }

    /// `br baidu` and a recorded raw `br https://www.baidu.com` run the same
    /// target: the empty bar shows the value once, as the newest entry.
    #[test]
    fn equal_value_history_rows_collapse_to_newest() {
        let mut store = Store::default();
        store.history.push(history("br", "baidu", 2));
        store
            .history
            .push(history("br", "https://www.baidu.com", 1));
        let aliases = with_shortcuts();

        assert_eq!(
            ranked_candidates(&store, &aliases, "", 5),
            vec![Candidate::History { idx: 0 }],
            "same target once, newest first"
        );
    }

    /// Rows that cannot be evaluated (the alias was deleted) never dedup
    /// against anything - dropping them would hide replayable history.
    #[test]
    fn unevaluable_history_rows_are_kept() {
        let mut store = Store::default();
        store.history.push(history("gone", "x", 1));
        let aliases = with_shortcuts();

        assert_eq!(
            ranked_candidates(&store, &aliases, "", 5),
            vec![Candidate::History { idx: 0 }]
        );
    }
}
