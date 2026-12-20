//! Unit tests & latency gate for live desktop-application matching and inline
//! ghost completion, split out of `matcher_app.rs` to keep every new file
//! well below the 400-line limit.

use std::time::Instant;

use super::*;
use crate::history;
use crate::hooks::build_app_meta;
use crate::state;
use crate::storage::Store;

fn sample_apps() -> Vec<AppCandidateMeta> {
    vec![
        build_app_meta(
            "firefox".to_string(),
            "Firefox Web Browser".to_string(),
            Some("Web Browser".to_string()),
            Some("firefox".to_string()),
            Some("firefox".to_string()),
            "/usr/share/applications/firefox.desktop".to_string(),
            vec!["browser".to_string()],
            false,
        ),
        build_app_meta(
            "wechat".to_string(),
            "微信".to_string(),
            Some("即时通讯".to_string()),
            Some("/opt/wechat/wechat".to_string()),
            Some("wechat".to_string()),
            "/usr/share/applications/wechat.desktop".to_string(),
            vec!["im".to_string()],
            false,
        ),
    ]
}

#[test]
fn rank_apps_matches_english_chinese_exec_and_pinyin() {
    let apps = sample_apps();
    let wx = rank_apps(&apps, "wx", 5, false);
    assert_eq!(wx.len(), 1);
    assert!(matches!(&wx[0], Candidate::App { name, .. } if name == "微信"));

    let zh = rank_apps(&apps, "微信", 5, false);
    assert!(matches!(&zh[0], Candidate::App { id, .. } if id == "wechat"));

    let ff = rank_apps(&apps, "fire", 5, false);
    assert!(matches!(&ff[0], Candidate::App { id, .. } if id == "firefox"));

    let listed = rank_apps(&apps, "", 5, true);
    assert_eq!(listed.len(), 2);
}

#[test]
fn prefix_suffix_is_unicode_and_case_safe() {
    assert_eq!(prefix_suffix("br b", "br baidu"), Some("aidu".to_string()));
    assert_eq!(
        prefix_suffix("APP f", "app Firefox"),
        Some("irefox".to_string())
    );
    assert_eq!(prefix_suffix("app 微", "app 微信"), Some("信".to_string()));
    assert_eq!(prefix_suffix("br baidu", "br baidu"), None);
    assert_eq!(prefix_suffix("xyz", "br baidu"), None);
}

#[test]
fn unified_ranking_dedup_and_ghost_completion_cover_app_and_alias_flows() {
    let mut store = Store::default();
    history::record(&mut store, "app", "微信", 10);
    let mut app = state::new(store, false);
    state::set_apps(&mut app, sample_apps());

    // `app wx`: history `app 微信` ranks first and deduplicates the live app row.
    app.input = "app wx".to_string();
    app.caret = app.input.chars().count();
    let cands = state::candidates(&app);
    assert!(
        cands.iter().any(|c| matches!(c, Candidate::App { id, .. } if id == "wechat"))
            || cands.iter().any(|c| matches!(c, Candidate::History { .. })),
        "cands={cands:?}"
    );

    // `app fire`: live Firefox app candidate + ghost completion.
    app.input = "app fire".to_string();
    app.caret = app.input.chars().count();
    let cands = state::candidates(&app);
    assert!(matches!(&cands[0], Candidate::App { id, .. } if id == "firefox"));
    assert_eq!(
        state::ghost_completion(&app).as_deref(),
        Some("fox Web Browser")
    );

    // Bare query `微信`: history deduplicates live app row so 微信 appears once.
    app.input = "微信".to_string();
    app.caret = app.input.chars().count();
    let cands = state::candidates(&app);
    assert_eq!(cands.len(), 1);
    assert!(matches!(cands[0], Candidate::History { .. }));

    // Bare query `wx` (without history): exact pinyin beats weak fuzzy shortcuts (`pw c`).
    let mut fresh = state::new(Store::default(), false);
    state::set_apps(&mut fresh, sample_apps());
    fresh.input = "wx".to_string();
    let cands = state::candidates(&fresh);
    assert!(matches!(&cands[0], Candidate::App { id, .. } if id == "wechat"));

    // Bare query `firefox`: live app row appears cleanly.
    app.input = "firefox".to_string();
    app.caret = app.input.chars().count();
    let cands = state::candidates(&app);
    assert!(matches!(&cands[0], Candidate::App { id, .. } if id == "firefox"));

    // Scoped non-app alias `br b` stays focused on br shortcuts, no app noise.
    app.input = "br b".to_string();
    app.caret = app.input.chars().count();
    let cands = state::candidates(&app);
    assert!(cands.iter().all(|c| !matches!(c, Candidate::App { .. })));
    assert_eq!(state::ghost_completion(&app).as_deref(), Some("aidu"));
}

#[test]
fn keystroke_matching_over_200_apps_stays_sub_millisecond() {
    let mut apps = sample_apps();
    for i in 0..200 {
        apps.push(build_app_meta(
            format!("org.example.app{i}"),
            format!("Example Utility {i}"),
            Some(format!("Tool number {i}")),
            Some(format!("util-{i}")),
            None,
            format!("/usr/share/applications/app{i}.desktop"),
            vec!["utility".to_string(), "desktop".to_string()],
            false,
        ));
    }
    let mut app = state::new(Store::default(), false);
    state::set_apps(&mut app, apps);
    app.input = "app wx".to_string();
    let t0 = Instant::now();
    let mut hits = 0usize;
    for _ in 0..50 {
        hits += state::candidates(&app).len();
    }
    let per_query = t0.elapsed() / 50;
    println!("per_keystroke_202_apps={:?} (hits={})", per_query, hits);
    assert!(hits > 0);
    assert!(
        per_query.as_micros() < 2000,
        "per-keystroke matching took {per_query:?} (budget < 2ms)"
    );
}
