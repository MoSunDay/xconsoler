//! Unit tests for `matcher` (split out to stay under file size budget).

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
