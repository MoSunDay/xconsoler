//! Standalone integration tests verifying the independent `xconsoler` binary's
//! CLI contracts, backward compatibility, isolated singleton `--dismiss`, and
//! live Wayland CUI overlay execution (zero dependency on `linuxrui`).

use std::process::Command;

use tempfile::TempDir;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_xconsoler"))
}

#[test]
fn help_lists_legacy_and_cui_flags() {
    let out = bin().arg("--help").output().expect("run --help");
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    for flag in [
        "--gui",
        "--tui",
        "--toggle",
        "--dismiss",
        "--mode",
        "--theme",
        "--app-id",
        "--close-on-focus-loss",
        "--summon",
        "--print-bind",
        "--print-rows",
        "--print-app",
        "--print-pass",
    ] {
        assert!(text.contains(flag), "missing {flag} in --help:\n{text}");
    }
}

#[test]
fn headless_commands_stay_backward_compatible_on_isolated_store() {
    let dir = TempDir::new().unwrap();
    let store = dir.path().join("store.json");

    // --print-rows on fresh store -> 4
    let rows = bin()
        .args(["--store", store.to_str().unwrap(), "--print-rows"])
        .output()
        .unwrap();
    assert!(rows.status.success());
    assert_eq!(String::from_utf8_lossy(&rows.stdout).trim(), "4");

    // --set-wake-key + --print-bind roundtrip
    let set = bin()
        .args([
            "--store",
            store.to_str().unwrap(),
            "--set-wake-key",
            "ctrl+g",
        ])
        .output()
        .unwrap();
    assert!(set.status.success());

    let bind = bin()
        .args([
            "--store",
            store.to_str().unwrap(),
            "--print-bind",
            "--shell",
            "bash",
        ])
        .output()
        .unwrap();
    assert!(bind.status.success());
    assert!(String::from_utf8_lossy(&bind.stdout).contains("\\C-g"));

    // --print-pass
    let pw = bin().args(["--print-pass", "medium 16"]).output().unwrap();
    assert!(pw.status.success());
    assert_eq!(String::from_utf8_lossy(&pw.stdout).trim().len(), 16);
}

#[test]
fn invalid_flag_combinations_exit_2_and_dismiss_without_owner_exits_0() {
    let bad = bin().args(["--gui", "--tui"]).output().unwrap();
    assert_eq!(bad.status.code(), Some(2));

    let bad_theme = bin().args(["--theme", "neon"]).output().unwrap();
    assert_eq!(bad_theme.status.code(), Some(2));

    // --dismiss with isolated runtime dir exits 0 cleanly without mapping a surface.
    let rt = TempDir::new().unwrap();
    let dis = bin()
        .env("XDG_RUNTIME_DIR", rt.path())
        .env("WAYLAND_DISPLAY", "wayland-test-empty")
        .arg("--dismiss")
        .output()
        .unwrap();
    assert!(dis.status.success());
}

#[test]
fn standalone_gui_overlay_runs_scripted_ime_and_keys_on_wayland() {
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        eprintln!("SKIP: WAYLAND_DISPLAY not set");
        return;
    }
    let dir = TempDir::new().unwrap();
    let store = dir.path().join("store.json");
    let out = bin()
        .args([
            "--gui",
            "--store",
            store.to_str().unwrap(),
            "--mode",
            "overlay",
            "--theme",
            "kanagawa",
            "--app-id",
            "xconsoler-standalone-test",
            "--close-on-focus-loss",
            "--inject-delay-ms",
            "60",
            "--inject-text",
            "preedit:wx;sleep0.05;focus-loss;sleep0.05;commit:微信",
            "--inject-keys",
            "sleep0.2,Down,Shift+Tab,Esc",
        ])
        .output()
        .expect("run standalone --gui");
    assert!(
        out.status.success(),
        "standalone --gui failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
