//! End-to-end Wayland overlay injection verification (`--inject-keys` +
//! `--inject-text` preedit/focus-loss/commit) against the active Wayland
//! compositor using an isolated temp `store.json`.

#![cfg(target_os = "linux")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use xconsoler_wayland::{default_runtime_config, run_overlay, SurfaceHooks, SurfaceMode};

#[test]
fn live_wayland_overlay_scripted_ime_and_keys_exit_cleanly() {
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        eprintln!("SKIP: WAYLAND_DISPLAY not set");
        return;
    }

    let tmp_dir = std::env::temp_dir().join(format!("xc-wayland-inject-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let store_path = tmp_dir.join("store.json");

    let created = Arc::new(AtomicUsize::new(0));
    let destroyed = Arc::new(AtomicUsize::new(0));
    let created_c = Arc::clone(&created);
    let destroyed_c = Arc::clone(&destroyed);

    let mut cfg = default_runtime_config(store_path);
    cfg.surface.mode = SurfaceMode::Overlay;
    cfg.surface.app_id = "xconsoler-test-overlay".to_string();
    cfg.close_on_focus_loss = true;
    cfg.inject_delay_ms = 60;
    // Exercise IME preedit -> focus-loss guard (must NOT close!) -> commit -> key nav -> Esc exit.
    cfg.inject_text = Some("preedit:wx;sleep0.05;focus-loss;sleep0.05;commit:微信".to_string());
    cfg.inject_keys = Some("sleep0.22,Down,Shift+Tab,Esc".to_string());
    cfg.surface_hooks = SurfaceHooks {
        on_created: Some(Box::new(move |_, _, _| {
            created_c.fetch_add(1, Ordering::SeqCst);
        })),
        on_resized: None,
        on_destroy: Some(Box::new(move |_| {
            destroyed_c.fetch_add(1, Ordering::SeqCst);
        })),
    };

    let code = run_overlay(cfg).expect("live Wayland overlay run");
    assert_eq!(code, 0);
    assert_eq!(created.load(Ordering::SeqCst), 1, "surface created once");
    assert_eq!(destroyed.load(Ordering::SeqCst), 1, "surface destroyed cleanly");
    let _ = std::fs::remove_dir_all(&tmp_dir);
}
