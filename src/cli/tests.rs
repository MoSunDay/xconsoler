use super::*;

fn args(list: &[&str]) -> Vec<String> {
    std::iter::once("xconsoler".to_string())
        .chain(list.iter().map(|s| s.to_string()))
        .collect()
}

#[test]
fn shell_bind_lines_stay_backward_compatible() {
    let d = keyspec::parse("alt+d").unwrap();
    assert_eq!(
        build_bind_lines("bash", &d).unwrap(),
        "bind -x '\"\\ed\": \"xconsoler --summon\"' 2>/dev/null || true\n"
    );
    let g = keyspec::parse("ctrl+g").unwrap();
    assert_eq!(
        build_bind_lines("bash", &g).unwrap(),
        "bind -x '\"\\C-g\": \"xconsoler --summon\"' 2>/dev/null || true\n"
    );
    assert_eq!(
        build_bind_lines("zsh", &d).unwrap(),
        "xconsoler_invoke() { zle -I; xconsoler --summon \"$@\" </dev/tty; zle reset-prompt }\n\
         zle -N xconsoler_invoke\n\
         bindkey '\\ed' xconsoler_invoke\n"
    );
    assert!(build_bind_lines("fish", &d).is_err());
}

#[test]
fn parse_args_preserves_legacy_and_adds_cui_flags() {
    let def = parse_args(&args(&[])).unwrap();
    assert_eq!(def.store, storage::default_path());
    assert!(!def.summon && !def.gui && !def.tui && !def.toggle && !def.dismiss);
    assert_eq!(def.mode, "overlay");
    assert_eq!(def.theme, ThemeChoice::Kanagawa);
    assert_eq!(def.app_id, "xconsoler");
    assert_eq!(def.inject_delay_ms, 80);

    let gui = parse_args(&args(&[
        "--gui",
        "--toggle",
        "--settings",
        "--mode",
        "window",
        "--close-on-focus-loss",
        "--theme",
        "glass-light",
        "--app-id",
        "custom-xc",
        "--inject-keys",
        "Down,Esc",
        "--inject-text",
        "commit:微信",
        "--inject-delay-ms",
        "120",
    ]))
    .unwrap();
    assert!(gui.gui && gui.toggle && gui.settings && gui.close_on_focus_loss);
    assert_eq!(gui.mode, "window");
    assert_eq!(gui.theme, ThemeChoice::GlassLight);
    assert_eq!(gui.app_id, "custom-xc");
    assert_eq!(gui.inject_keys.as_deref(), Some("Down,Esc"));
    assert_eq!(gui.inject_text.as_deref(), Some("commit:微信"));
    assert_eq!(gui.inject_delay_ms, 120);
}

#[test]
fn parse_args_print_pass_and_validation() {
    let p1 = parse_args(&args(&["--print-pass", "medium 16"])).unwrap();
    assert_eq!(p1.print_pass.as_deref(), Some("medium 16"));
    let p2 = parse_args(&args(&["--print-pass", "--summon"])).unwrap();
    assert_eq!(p2.print_pass.as_deref(), Some(""));
    assert!(p2.summon);

    for bad in [
        &["--gui", "--tui"][..],
        &["--mode", "floating"][..],
        &["--theme", "neon"][..],
        &["--inject-delay-ms", "abc"][..],
        &["--shell", "fish"][..],
        &["--bogus"][..],
    ] {
        assert!(parse_args(&args(bad)).is_err(), "expected err for {bad:?}");
    }
}

#[test]
fn select_frontend_routes_wayland_tui_and_summon_accurately() {
    let plain = parse_args(&args(&[])).unwrap();
    assert_eq!(select_frontend(&plain, true), Frontend::WaylandGui);
    assert_eq!(select_frontend(&plain, false), Frontend::Tui);

    let summon = parse_args(&args(&["--summon"])).unwrap();
    assert_eq!(select_frontend(&summon, true), Frontend::Tui);

    let tui = parse_args(&args(&["--tui"])).unwrap();
    assert_eq!(select_frontend(&tui, true), Frontend::Tui);

    let toggle = parse_args(&args(&["--toggle"])).unwrap();
    assert_eq!(select_frontend(&toggle, false), Frontend::WaylandGui);
}
