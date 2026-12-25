//! Command-line parsing, cross-platform frontend routing (`--gui` / `--tui` /
//! graphical session auto-detection on Linux Wayland & macOS), and fully
//! headless subcommands (`--set-*`, `--print-*`).

use std::path::{Path, PathBuf};

use anyhow::Result;

use xconsoler::keyspec::{self, KeySpec};
use xconsoler::launch;
use xconsoler::matcher;
use xconsoler::platform;
use xconsoler::state;
use xconsoler::storage;

pub const USAGE: &str = "\
xconsoler — self-drawn pure-CUI launcher & terminal command bar

USAGE:
    xconsoler [OPTIONS]

GUI OPTIONS (Linux Wayland & macOS self-drawn pure-CUI):
    --gui                 force self-drawn pure-CUI overlay (Linux/macOS)
    --tui                 force terminal TUI mode
    --toggle              single-instance toggle (open if closed, dismiss if open)
    --dismiss             dismiss active overlay if running and exit 0
    --settings            open directly on the /settings page
    --mode <overlay|window>
                          surface mode (default: overlay)
    --close-on-focus-loss close overlay when keyboard focus leaves (IME-safe)
    --theme <kanagawa|glass-dark|glass-light>
                          CUI color theme preset (default: kanagawa)
    --app-id <id>         Wayland app_id / window title identifier (default: xconsoler)
    --inject-keys <spec>  scripted key sequence for automated testing (Linux)
    --inject-text <spec>  scripted IME preedit/commit sequence for testing (Linux)
    --inject-delay-ms <n> initial delay before scripted injection (default: 80)

OPENCODER VOICE MODE (Ctrl+K full-duplex voice-control overlay):
    --opencoder-toggle    toggle continuous full-duplex OpenCoder voice session
    --opencoder-stop      stop active OpenCoder voice session and exit 0
    --opencoder-cancel    cancel active speech/turn/TTS while keeping session
    --opencoder-flush     immediately submit currently spoken utterance
    --opencoder-status    print active OpenCoder voice session JSON status
    --opencoder-config <path>
                          override voice/OpenCoder TOML config file path

LEGACY / TUI / HEADLESS OPTIONS:
    --summon              shell-keybind TUI mode: starts shown, wake key/Esc quits
    --wake-key <spec>     wake key for this run only (e.g. alt+d, ctrl+g)
    --set-wake-key <spec> save wake key to store and exit
    --command-key <spec>  command-palette key for this run only
    --set-command-key <spec>
                          save command-palette key to store and exit
    --print-bind          print shell binding line for the wake key, exit
    --print-rows          print desktop bar height in rows for the store, exit
    --print-app <name>    resolve installed app and print match, exit
    --print-pass [spec]   print generated password ([simple|medium|complex] [len])
    --shell <bash|zsh>    shell flavour for --print-bind (default: bash)
    --store <path>        store.json location (default: $HOME/xconsoler/store.json)
    -h, --help            show this help";

/// Target frontend selected after headless flags are handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frontend {
    Gui,
    Tui,
}

/// Built-in CUI color theme choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeChoice {
    Kanagawa,
    GlassDark,
    GlassLight,
}

/// Optional OpenCoder full-duplex voice-control sub-action (`Ctrl+K`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpencoderAction {
    Toggle,
    Stop,
    Cancel,
    Flush,
    Status,
}

/// Parsed command line (plain data).
#[derive(Debug)]
pub struct Cli {
    pub store: PathBuf,
    pub summon: bool,
    pub wake_key: Option<String>,
    pub set_wake_key: Option<String>,
    pub command_key: Option<String>,
    pub set_command_key: Option<String>,
    pub print_bind: bool,
    pub print_rows: bool,
    pub print_app: Option<String>,
    pub print_pass: Option<String>,
    pub shell: String,
    pub gui: bool,
    pub tui: bool,
    pub toggle: bool,
    pub dismiss: bool,
    pub settings: bool,
    pub mode: String,
    pub close_on_focus_loss: bool,
    pub theme: ThemeChoice,
    pub app_id: String,
    pub inject_keys: Option<String>,
    pub inject_text: Option<String>,
    pub inject_delay_ms: u64,
    pub opencoder_action: Option<OpencoderAction>,
    pub opencoder_config: Option<PathBuf>,
}

/// Pure graphical-session detector shared across Linux and macOS:
/// - macOS: graphical unless invoked over an SSH session (`SSH_CONNECTION`/`SSH_TTY`).
/// - Linux: graphical when `WAYLAND_DISPLAY` is set and non-empty.
pub fn has_graphical_session_for(
    is_macos: bool,
    wayland_display: Option<&str>,
    ssh_connection: Option<&str>,
    ssh_tty: Option<&str>,
) -> bool {
    if is_macos {
        let over_ssh = ssh_connection.is_some_and(|s| !s.trim().is_empty())
            || ssh_tty.is_some_and(|s| !s.trim().is_empty());
        !over_ssh
    } else {
        wayland_display.is_some_and(|s| !s.trim().is_empty())
    }
}

/// Inspect the current OS & environment to determine whether a local graphical
/// pure-CUI session is available.
pub fn has_graphical_session() -> bool {
    let wayland = std::env::var("WAYLAND_DISPLAY").ok();
    let ssh_conn = std::env::var("SSH_CONNECTION").ok();
    let ssh_tty = std::env::var("SSH_TTY").ok();
    has_graphical_session_for(
        cfg!(target_os = "macos"),
        wayland.as_deref(),
        ssh_conn.as_deref(),
        ssh_tty.as_deref(),
    )
}

/// Pure routing decision between self-drawn pure-CUI GUI and terminal TUI:
/// `--tui` wins explicitly; explicit GUI/IPC/inject flags select GUI;
/// `--summon` or non-graphical sessions route to TUI; otherwise GUI.
pub fn select_frontend(cli: &Cli, has_gui_session: bool) -> Frontend {
    if cli.tui {
        return Frontend::Tui;
    }
    let wants_gui = cli.gui
        || cli.toggle
        || cli.dismiss
        || cli.settings
        || cli.inject_keys.is_some()
        || cli.inject_text.is_some();
    if wants_gui {
        return Frontend::Gui;
    }
    if cli.summon || !has_gui_session {
        Frontend::Tui
    } else {
        Frontend::Gui
    }
}

/// Parse argv (skipping argv[0]); `-h/--help` is handled by the caller.
pub fn parse_args(args: &[String]) -> Result<Cli, String> {
    let mut cli = Cli {
        store: storage::default_path(),
        summon: false,
        wake_key: None,
        set_wake_key: None,
        command_key: None,
        set_command_key: None,
        print_bind: false,
        print_rows: false,
        print_app: None,
        print_pass: None,
        shell: "bash".to_string(),
        gui: false,
        tui: false,
        toggle: false,
        dismiss: false,
        settings: false,
        mode: "overlay".to_string(),
        close_on_focus_loss: false,
        theme: ThemeChoice::Kanagawa,
        app_id: "xconsoler".to_string(),
        inject_keys: None,
        inject_text: None,
        inject_delay_ms: 80,
        opencoder_action: None,
        opencoder_config: None,
    };
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--store" => cli.store = PathBuf::from(next_value(args, &mut i, "--store")?),
            "--summon" => cli.summon = true,
            "--wake-key" => cli.wake_key = Some(next_value(args, &mut i, "--wake-key")?),
            "--set-wake-key" => {
                cli.set_wake_key = Some(next_value(args, &mut i, "--set-wake-key")?)
            }
            "--command-key" => cli.command_key = Some(next_value(args, &mut i, "--command-key")?),
            "--set-command-key" => {
                cli.set_command_key = Some(next_value(args, &mut i, "--set-command-key")?)
            }
            "--print-bind" => cli.print_bind = true,
            "--print-rows" => cli.print_rows = true,
            "--print-app" => cli.print_app = Some(next_value(args, &mut i, "--print-app")?),
            "--print-pass" => {
                let mut spec = match args.get(i + 1) {
                    Some(spec) if !spec.starts_with("--") => {
                        i += 1;
                        spec.clone()
                    }
                    _ => String::new(),
                };
                if !spec.is_empty() {
                    if let Some(second) = args.get(i + 1) {
                        let first_is_num = spec.parse::<u128>().is_ok();
                        let second_is_num = second.parse::<u128>().is_ok();
                        if !second.starts_with("--") && first_is_num != second_is_num {
                            i += 1;
                            spec.push(' ');
                            spec.push_str(second);
                        }
                    }
                }
                cli.print_pass = Some(spec);
            }
            "--shell" => {
                let shell = next_value(args, &mut i, "--shell")?;
                if shell != "bash" && shell != "zsh" {
                    return Err(format!("unsupported shell {shell:?} (use \"bash\" or \"zsh\")"));
                }
                cli.shell = shell;
            }
            "--gui" => cli.gui = true,
            "--tui" => cli.tui = true,
            "--toggle" => cli.toggle = true,
            "--dismiss" => cli.dismiss = true,
            "--settings" => cli.settings = true,
            "--close-on-focus-loss" => cli.close_on_focus_loss = true,
            "--mode" => {
                let m = next_value(args, &mut i, "--mode")?;
                if m != "overlay" && m != "window" {
                    return Err(format!("unsupported mode {m:?} (use \"overlay\" or \"window\")"));
                }
                cli.mode = m;
            }
            "--theme" => {
                let th = next_value(args, &mut i, "--theme")?;
                cli.theme = match th.as_str() {
                    "kanagawa" => ThemeChoice::Kanagawa,
                    "glass-dark" => ThemeChoice::GlassDark,
                    "glass-light" => ThemeChoice::GlassLight,
                    _ => {
                        return Err(format!(
                            "unsupported theme {th:?} (use \"kanagawa\", \"glass-dark\", or \"glass-light\")"
                        ))
                    }
                };
            }
            "--app-id" => cli.app_id = next_value(args, &mut i, "--app-id")?,
            "--inject-keys" => cli.inject_keys = Some(next_value(args, &mut i, "--inject-keys")?),
            "--inject-text" => cli.inject_text = Some(next_value(args, &mut i, "--inject-text")?),
            "--inject-delay-ms" => {
                let raw = next_value(args, &mut i, "--inject-delay-ms")?;
                cli.inject_delay_ms = raw
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --inject-delay-ms value {raw:?}"))?;
            }
            "--opencoder-toggle" | "--opencoder" => {
                cli.opencoder_action = Some(OpencoderAction::Toggle);
            }
            "--opencoder-stop" => cli.opencoder_action = Some(OpencoderAction::Stop),
            "--opencoder-cancel" => cli.opencoder_action = Some(OpencoderAction::Cancel),
            "--opencoder-flush" => cli.opencoder_action = Some(OpencoderAction::Flush),
            "--opencoder-status" => cli.opencoder_action = Some(OpencoderAction::Status),
            "--opencoder-config" => {
                cli.opencoder_config = Some(PathBuf::from(next_value(
                    args,
                    &mut i,
                    "--opencoder-config",
                )?));
            }
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }
    if cli.gui && cli.tui {
        return Err("--gui and --tui cannot be combined".to_string());
    }
    Ok(cli)
}

/// Consume the value following a flag at index `i` (advancing `i`).
pub fn next_value(args: &[String], i: &mut usize, flag: &str) -> Result<String, String> {
    *i += 1;
    args.get(*i)
        .cloned()
        .ok_or_else(|| format!("{flag} requires a value"))
}

pub fn run_set_wake_key(path: &Path, spec: &str) -> ! {
    let mut store = storage::load(path);
    if let Err(e) = storage::set_wake_key(&mut store, spec) {
        eprintln!("xconsoler: {e}");
        std::process::exit(2);
    }
    if let Err(e) = storage::save(path, &store) {
        eprintln!("xconsoler: {e:#}");
        std::process::exit(1);
    }
    println!("wake key saved: {}", store.config.wake_key);
    println!("re-generate your shell binding and reload your rc file, e.g.:");
    println!("  xconsoler --print-bind --shell bash");
    std::process::exit(0);
}

pub fn run_set_command_key(path: &Path, spec: &str) -> ! {
    let mut store = storage::load(path);
    if let Err(e) = storage::set_command_key(&mut store, spec) {
        eprintln!("xconsoler: {e}");
        std::process::exit(2);
    }
    if let Err(e) = storage::save(path, &store) {
        eprintln!("xconsoler: {e:#}");
        std::process::exit(1);
    }
    println!("command key saved: {}", store.config.command_key);
    if store.config.command_key == store.config.wake_key {
        println!(
            "note: this equals the wake key - while hidden / in summon mode the \
             wake key keeps priority"
        );
    }
    std::process::exit(0);
}

pub fn run_print_rows(path: &Path) -> ! {
    let store = storage::load(path);
    let rows = matcher::ranked_candidates(&store, &store.aliases, "", state::RECENT_LIMIT).len();
    println!("{}", state::bar_rows(rows));
    std::process::exit(0);
}

pub fn run_print_app(name: &str) -> ! {
    let name = name.trim();
    if name.is_empty() {
        eprintln!("xconsoler: --print-app requires a non-empty name");
        std::process::exit(2);
    }
    match launch::resolve(name, platform::current()) {
        launch::Match::One(target) => {
            println!("{}", launch::describe(&target));
            if let Some(exec) = target.exec.as_deref() {
                println!("exec: {exec}");
            }
            std::process::exit(0);
        }
        launch::Match::Ambiguous(labels) => {
            eprintln!("xconsoler: {}", launch::ambiguous_message(name, &labels));
            for label in &labels {
                eprintln!("  {label}");
            }
            std::process::exit(2);
        }
        launch::Match::None => {
            eprintln!("xconsoler: no app matches: {name}");
            std::process::exit(2);
        }
    }
}

pub fn run_print_pass(spec: &str) -> ! {
    let req = match xconsoler::plugins::pw::parse(spec) {
        Ok(req) => req,
        Err(e) => {
            eprintln!("xconsoler: {e}");
            std::process::exit(2);
        }
    };
    match xconsoler::plugins::pw::generate(&req) {
        Ok(password) => {
            println!("{password}");
            std::process::exit(0);
        }
        Err(e) => {
            eprintln!("xconsoler: {e}");
            std::process::exit(2);
        }
    }
}

pub fn run_print_bind(cli: &Cli) -> ! {
    let store = storage::load(&cli.store);
    let spec = cli.wake_key.as_deref().unwrap_or(&store.config.wake_key);
    let key = match keyspec::parse(spec) {
        Ok(k) => k,
        Err(e) => {
            eprintln!("xconsoler: {e}");
            std::process::exit(2);
        }
    };
    match build_bind_lines(&cli.shell, &key) {
        Ok(lines) => {
            print!("{lines}");
            std::process::exit(0);
        }
        Err(e) => {
            eprintln!("xconsoler: {e}");
            std::process::exit(2);
        }
    }
}

pub fn build_bind_lines(shell: &str, spec: &KeySpec) -> Result<String, String> {
    let seq = keyspec::readline_seq(spec);
    match shell {
        "bash" => Ok(format!(
            "bind -x '\"{seq}\": \"xconsoler --summon\"' 2>/dev/null || true\n"
        )),
        "zsh" => Ok(format!(
            "xconsoler_invoke() {{ zle -I; xconsoler --summon \"$@\" </dev/tty; zle reset-prompt }}\n\
             zle -N xconsoler_invoke\n\
             bindkey '{seq}' xconsoler_invoke\n"
        )),
        other => Err(format!("unsupported shell {other:?} (use \"bash\" or \"zsh\")")),
    }
}

#[cfg(test)]
mod tests;
