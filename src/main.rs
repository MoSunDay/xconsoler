//! Unified cross-platform standalone `xconsoler` binary entry point:
//! 1. Headless CLI commands (`--help`, `--internal-clipboard-serve`, `--set-*`,
//!    `--print-*`) always run without requiring a TTY or display server.
//! 2. Explicit `--tui`, `--summon`, or non-graphical sessions run the terminal
//!    TUI ([`tui_runner`]).
//! 3. Local graphical sessions (or `--gui` / `--toggle` / `--dismiss` /
//!    `--settings`) run the zero-system-widget self-drawn pure-CUI overlay:
//!    - Linux: `xconsoler-wayland` (native Layer-Shell / XDG `wl_shm`)
//!    - macOS: `xconsoler-desktop` (native Cocoa `NSWindow` + `softbuffer` +
//!      `NSTextInputClient` IME)
//!
//! Both hosts share 100% of `xconsoler-core`, `xconsoler-core::ipc`,
//! `xconsoler-cui`, and `xconsoler-cui::interaction`.

mod cli;
mod opencoder_cmd;
#[cfg(feature = "tui")]
mod tui_runner;

use cli::{
    has_graphical_session, parse_args, run_print_app, run_print_bind, run_print_pass,
    run_print_rows, run_set_command_key, run_set_wake_key, select_frontend, Cli, Frontend, USAGE,
};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().skip(1).any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        std::process::exit(0);
    }
    if args
        .iter()
        .skip(1)
        .any(|a| a == xconsoler::clipboard::SERVE_FLAG)
    {
        xconsoler::clipboard::serve();
        std::process::exit(0);
    }

    let cli = match parse_args(&args) {
        Ok(cli) => cli,
        Err(e) => {
            eprintln!("xconsoler: {e}\n\n{USAGE}");
            std::process::exit(2);
        }
    };

    // Headless subcommands first (SSH / scripts / shell integration).
    if let Some(spec) = cli.set_wake_key.clone() {
        run_set_wake_key(&cli.store, &spec);
    }
    if let Some(spec) = cli.set_command_key.clone() {
        run_set_command_key(&cli.store, &spec);
    }
    if cli.print_bind {
        run_print_bind(&cli);
    }
    if cli.print_rows {
        run_print_rows(&cli.store);
    }
    if let Some(name) = cli.print_app.clone() {
        run_print_app(&name);
    }
    if let Some(spec) = cli.print_pass.clone() {
        run_print_pass(&spec);
    }
    if let Some(action) = cli.opencoder_action {
        opencoder_cmd::run_opencoder_action(&cli, action);
    }

    match select_frontend(&cli, has_graphical_session()) {
        Frontend::Gui => run_gui(&cli),
        Frontend::Tui => run_terminal_tui(&cli),
    }
}

#[cfg(feature = "tui")]
fn run_terminal_tui(cli: &Cli) -> ! {
    tui_runner::run_tui(cli)
}

#[cfg(not(feature = "tui"))]
fn run_terminal_tui(_cli: &Cli) -> ! {
    eprintln!("xconsoler: built without `tui` feature; pass --gui");
    std::process::exit(2);
}

#[cfg(any(
    all(target_os = "linux", feature = "wayland"),
    all(not(target_os = "linux"), feature = "desktop")
))]
fn resolve_theme(choice: cli::ThemeChoice) -> xconsoler_cui::CuiTheme {
    use cli::ThemeChoice;
    use xconsoler_cui::{glass_dark, glass_light, kanagawa_wave};
    match choice {
        ThemeChoice::Kanagawa => kanagawa_wave(),
        ThemeChoice::GlassDark => glass_dark(84, true),
        ThemeChoice::GlassLight => glass_light(88, true),
    }
}

#[cfg(any(
    all(target_os = "linux", feature = "wayland"),
    all(not(target_os = "linux"), feature = "desktop")
))]
fn handle_ipc_or_acquire(cli: &Cli, token: Option<String>) -> Option<xconsoler_core::ipc::Owner> {
    use xconsoler_core::ipc::{self, Acquisition, Intent, IpcRequest};

    let sock = ipc::default_socket_path();
    if cli.dismiss {
        if let Some(path) = sock.as_deref() {
            let req = IpcRequest {
                intent: Intent::Dismiss,
                token,
            };
            if let Err(e) = ipc::send_if_running(path, &req) {
                eprintln!("xconsoler: dismiss failed: {e}");
                std::process::exit(1);
            }
        }
        std::process::exit(0);
    }

    // Scripted injection tests run isolated without grabbing the user's live socket.
    let isolated_test = cli.inject_keys.is_some() || cli.inject_text.is_some();
    if isolated_test {
        return None;
    }
    let path = sock.as_deref()?;
    let intent = if cli.settings {
        Intent::Settings
    } else if cli.toggle {
        Intent::Toggle
    } else {
        Intent::Show
    };
    let req = IpcRequest { intent, token };
    match ipc::acquire(path, &req) {
        Ok(Acquisition::Owner(owner)) => Some(owner),
        Ok(Acquisition::Forwarded) => std::process::exit(0),
        Err(e) => {
            eprintln!("xconsoler: singleton warning: {e}");
            None
        }
    }
}

#[cfg(all(target_os = "linux", feature = "wayland"))]
fn run_gui(cli: &Cli) -> ! {
    use xconsoler_wayland::{default_runtime_config, run_overlay, SurfaceMode};

    let token = std::env::var("XDG_ACTIVATION_TOKEN").ok();
    let singleton_owner = handle_ipc_or_acquire(cli, token.clone());

    let mut cfg = default_runtime_config(cli.store.clone());
    cfg.surface.mode = if cli.mode == "window" {
        SurfaceMode::Window
    } else {
        SurfaceMode::Overlay
    };
    cfg.surface.app_id = cli.app_id.clone();
    cfg.theme = resolve_theme(cli.theme);
    cfg.surface.blur = cfg.theme.palette.blur;
    cfg.close_on_focus_loss = cli.close_on_focus_loss;
    cfg.initial_settings = cli.settings;
    cfg.initial_token = token;
    cfg.singleton_owner = singleton_owner;
    cfg.inject_keys = cli.inject_keys.clone();
    cfg.inject_text = cli.inject_text.clone();
    cfg.inject_delay_ms = cli.inject_delay_ms;

    match run_overlay(cfg) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("xconsoler: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(all(not(target_os = "linux"), feature = "desktop"))]
fn run_gui(cli: &Cli) -> ! {
    use xconsoler_desktop::{default_desktop_config, run_desktop};

    let singleton_owner = handle_ipc_or_acquire(cli, None);

    let mut cfg = default_desktop_config(cli.store.clone());
    cfg.title = cli.app_id.clone();
    cfg.overlay_mode = cli.mode != "window";
    cfg.theme = resolve_theme(cli.theme);
    cfg.close_on_focus_loss = cli.close_on_focus_loss;
    cfg.initial_settings = cli.settings;
    cfg.singleton_owner = singleton_owner;

    match run_desktop(cfg) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("xconsoler: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(not(any(
    all(target_os = "linux", feature = "wayland"),
    all(not(target_os = "linux"), feature = "desktop")
)))]
fn run_gui(_cli: &Cli) -> ! {
    eprintln!("xconsoler: built without a GUI feature for this OS; use --tui");
    std::process::exit(2);
}
