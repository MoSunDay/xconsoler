//! Round-4 regression tests for `xconsoler-core` bug fixes.

use std::collections::BTreeMap;
use crate::alias::AliasDef;
use crate::app;
use crate::hooks::{self, AppCandidateMeta};
use crate::matcher::Candidate;
use crate::matcher_app;
use crate::platform::Platform;
use crate::run_resolve::{self, ResolvedTarget};
use crate::state;
use crate::storage::{self, Store};

fn app_meta(id: &str, name: &str, exec: Option<&str>, keywords: Vec<&str>) -> AppCandidateMeta {
    hooks::build_app_meta(
        id.to_string(),
        name.to_string(),
        None,
        exec.map(String::from),
        None,
        format!("/usr/share/applications/{id}.desktop"),
        keywords.into_iter().map(String::from).collect(),
        false,
    )
}

#[test]
fn fullwidth_latin_and_mixed_cjk_word_pinyin_are_indexed_and_scored() {
    let qq = app_meta("qqmusic", "ＱＱ音乐", Some("qqmusic"), vec![]);
    assert!(
        qq.keys.iter().any(|k| k == "ｑｑ音乐"),
        "fullwidth uppercase must be lowercased in keys: {:?}",
        qq.keys
    );
    assert!(
        matcher_app::score_app(&qq, "ｑｑ") >= 3,
        "fullwidth query should match fullwidth app"
    );

    let pro_wx = app_meta("pro-wx", "Pro 微信", Some("wechat"), vec![]);
    assert!(
        pro_wx.pinyin_initials.iter().any(|p| p == "wx"),
        "single CJK word in mixed ASCII+CJK name must emit per-word pinyin: {:?}",
        pro_wx.pinyin_initials
    );
    assert!(matcher_app::score_app(&pro_wx, "wx") >= 4);
}

#[test]
fn indexed_ranking_preserves_score4_embedded_ascii_word_in_cjk_name() {
    let mut apps = Vec::with_capacity(30);
    apps.push(app_meta("wx-chat", "微信Chat", Some("wechat"), vec![]));
    for i in 0..26 {
        apps.push(app_meta(
            &format!("ch-app-{i}"),
            &format!("ChApp{i}"),
            Some("chapp"),
            vec![],
        ));
    }
    let ranked = matcher_app::rank_apps_scored(&apps, "chat", 5, false);
    assert!(
        ranked
            .iter()
            .any(|(score, c)| *score >= 4 && matches!(c, Candidate::App { id, .. } if id == "wx-chat")),
        "indexed ranking dropped score-4 unspaced CJK+ASCII match: {ranked:?}"
    );
}

#[test]
fn app_history_dedup_does_not_suppress_unrelated_apps_sharing_keyword() {
    let mut store = Store::default();
    crate::history::record(&mut store, "app", "editor", 100);
    let apps = vec![
        app_meta("code", "VSCode", Some("code"), vec!["editor"]),
        app_meta("nvim", "Neovim", Some("nvim"), vec!["editor"]),
    ];
    let mut a = state::new(store, false);
    a.apps = apps;
    app::set_input(&mut a, "editor".to_string());
    let cands = state::candidates(&a);
    let app_rows: Vec<_> = cands
        .iter()
        .filter(|c| matches!(c, Candidate::App { .. }))
        .collect();
    assert_eq!(
        app_rows.len(),
        2,
        "generic keyword history must not suppress live apps: {cands:?}"
    );
}

#[test]
fn platform_override_on_app_alias_and_bare_history_alias_name_are_respected() {
    let mut store = Store::default();
    // Override Linux `app` with a custom command while keeping macOS `@native app`.
    if let Some(def) = store.aliases.iter_mut().find(|d| d.name == "app") {
        def.linux = Some("rofi-run {input}".to_string());
        def.macos = Some("@native app".to_string());
    }
    store.aliases.push(AliasDef {
        name: "open".to_string(),
        triggers: vec![],
        linux: Some("@native app".to_string()),
        macos: Some("@native app".to_string()),
        shortcuts: BTreeMap::new(),
    });
    crate::history::record(&mut store, "app", "Firefox", 10);
    crate::history::record(&mut store, "open", "Firefox", 20);
    let apps = vec![app_meta("firefox", "Firefox", Some("firefox"), vec![])];
    let mut a = state::new(store, false);
    a.apps = apps;
    app::set_input(&mut a, "fire".to_string());

    // Selected history entry belongs to `"open"`, so bare Enter must preserve alias `"open"`.
    let resolved = run_resolve::resolve_execution(&a, Platform::Linux);
    match resolved.target {
        ResolvedTarget::LaunchApp { alias_name, meta } => {
            assert_eq!(alias_name, "open");
            assert_eq!(meta.id, "firefox");
        }
        other => panic!("expected LaunchApp via `open`, got {other:?}"),
    }

    // Selecting the `"app"` history row on Linux must NOT take native LaunchApp since Linux is overridden.
    let app_hist_idx = state::candidates(&a)
        .iter()
        .position(|c| matches!(c, Candidate::History { idx } if a.store.history[*idx].alias == "app"));
    if let Some(pos) = app_hist_idx {
        a.cursor = pos;
        let res_override = run_resolve::resolve_selected_candidate(&a, Platform::Linux);
        assert!(
            matches!(res_override.target, ResolvedTarget::Alias { .. }),
            "Linux custom override for `app` should dispatch Alias, got {:?}",
            res_override.target
        );
    }
}

#[test]
fn newer_schema_preserves_version_and_save_sets_private_permissions() {
    let dir = std::env::temp_dir().join(format!("xc-r4-store-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let newer = dir.join("newer.json");
    std::fs::write(&newer, r#"{"version": 9, "aliases": "not-an-array"}"#).unwrap();
    let loaded = storage::load(&newer);
    assert!(loaded.from_newer_version);
    assert_eq!(loaded.version, 9);
    let err = storage::save(&newer, &loaded).unwrap_err().to_string();
    assert!(err.contains("store version 9"), "{err}");

    let priv_path = dir.join("store.json");
    storage::save(&priv_path, &Store::default()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&priv_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "store.json must be 0o600, got {:o}", mode);
    }

    // Verify aliases_fingerprint invalidates when a middle shortcut (>32 entries) mutates.
    let mut store = Store::default();
    if let Some(br) = store.aliases.iter_mut().find(|d| d.name == "br") {
        for i in 0..40 {
            br.shortcuts
                .insert(format!("k{i:02}"), format!("https://example.com/{i}"));
        }
    }
    let mut a = state::new(store, false);
    app::set_input(&mut a, "br k20".to_string());
    let before = state::candidates(&a);
    assert!(!before.is_empty());
    if let Some(br) = a.aliases.iter_mut().find(|d| d.name == "br") {
        br.shortcuts.remove("k20");
        br.shortcuts
            .insert("k20_renamed".to_string(), "https://example.com/20".to_string());
    }
    let after = state::candidates(&a);
    assert!(
        after
            .iter()
            .any(|c| matches!(c, Candidate::Shortcut { key, .. } if key == "k20_renamed")),
        "CAND_CACHE served stale >32 shortcut entry: {after:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
