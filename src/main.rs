//! Unified standalone `xconsoler` binary entry point:
//! 1. Headless CLI commands (`--help`, `--internal-clipboard-serve`, `--set-*`,
//!    `--print-*`) always run without requiring a TTY or Wayland compositor.
//! 2. Explicit `--tui`, `--summon`, or non-Wayland sessions run the terminal
//!    TUI ([`tui_runner`]).
//! 3. Graphical Wayland sessions (or `--gui` / `--toggle` / `--dismiss`) run
//!    the zero-system-widget self-drawn CUI overlay via `xconsoler-wayland`.

mod cli;
#[cfg(feature = "tui")]
mod tui_runner;

use cli::{
    parse_args, run_print_app, run_print_bind, run_print_pass, run_print_rows, run_set_command_key,
    run_set_wake_key, select_frontend, Cli, Frontend, USAGE,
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

    let has_wayland = std::env::var_os("WAYLAND_DISPLAY")
        .is_some_and(|v| !v.is_empty());

    match select_frontend(&cli, has_wayland) {
        Frontend::WaylandGui => run_wayland_gui(&cli),
        Frontend::Tui => run_terminal_tui(&cli),
    }
}

#[cfg(feature = "tui")]
fn run_terminal_tui(cli: &Cli) -> ! {
    tui_runner::run_tui(cli)
}

#[cfg(not(feature = "tui"))]
fn run_terminal_tui(_cli: &Cli) -> ! {
    eprintln!("xconsoler: built without `tui` feature; pass --gui on Wayland");
    std::process::exit(2);
}

#[cfg(feature = "wayland")]
fn run_wayland_gui(cli: &Cli) -> ! {
    use std::path::PathBuf;
    use cli::ThemeChoice;
    use xconsoler_cui::{glass_dark, glass_light, kanagawa_wave};
    use xconsoler_wayland::singleton::{self, Acquisition, Intent, IpcRequest};
    use xconsoler_wayland::{default_runtime_config, run_overlay, SurfaceMode};

    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let display = std::env::var("WAYLAND_DISPLAY").ok();
    let sock = singleton::socket_path(runtime_dir, display.as_deref());
    let token = std::env::var("XDG_ACTIVATION_TOKEN").ok();

    if cli.dismiss {
        if let Some(path) = sock.as_deref() {
            let req = IpcRequest {
                intent: Intent::Dismiss,
                token,
            };
            if let Err(e) = singleton::send_if_running(path, &req) {
                eprintln!("xconsoler: dismiss failed: {e}");
                std::process::exit(1);
            }
        }
        std::process::exit(0);
    }

    // Scripted injection tests run isolated without grabbing the user's live socket.
    let isolated_test = cli.inject_keys.is_some() || cli.inject_text.is_some();
    let singleton_owner = if isolated_test {
        None
    } else if let Some(path) = sock.as_deref() {
        let intent = if cli.settings {
            Intent::Settings
        } else if cli.toggle {
            Intent::Toggle
        } else {
            Intent::Show
        };
        let req = IpcRequest {
            intent,
            token: token.clone(),
        };
        match singleton::acquire(path, &req) {
            Ok(Acquisition::Owner(owner)) => Some(owner),
            Ok(Acquisition::Forwarded) => std::process::exit(0),
            Err(e) => {
                eprintln!("xconsoler: singleton warning: {e}");
                None
            }
        }
    } else {
        None
    };

    let mut cfg = default_runtime_config(cli.store.clone());
    cfg.surface.mode = if cli.mode == "window" {
        SurfaceMode::Window
    } else {
        SurfaceMode::Overlay
    };
    cfg.surface.app_id = cli.app_id.clone();
    cfg.theme = match cli.theme {
        ThemeChoice::Kanagawa => kanagawa_wave(),
        ThemeChoice::GlassDark => glass_dark(84, true),
        ThemeChoice::GlassLight => glass_light(88, true),
    };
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

#[cfg(not(feature = "wayland"))]
fn run_wayland_gui(_cli: &Cli) -> ! {
    eprintln!("xconsoler: built without `wayland` feature; use --tui");
    std::process::exit(2);
}
