//! Terminal (TUI) event loop, window auto-fit, and ESC-tail disambiguation
//! split out of `src/main.rs` so `main.rs` stays focused on routing between
//! headless CLI, self-drawn Wayland CUI, and terminal fallback.

use std::io::{stdout, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{self, Event, KeyEvent};
use crossterm::tty::IsTty;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use xconsoler::action;
use xconsoler::app;
use xconsoler::escguard::{self, EscGuard};
use xconsoler::fit;
use xconsoler::fit_tmux;
use xconsoler::hooks;
use xconsoler::input::KeyPress;
use xconsoler::keyspec::{self, KeySpec};
use xconsoler::platform;
use xconsoler::render;
use xconsoler::state::{self, App, Mode};
use xconsoler::storage;
use xconsoler::term::TerminalGuard;
use xconsoler::tui_input;

use crate::cli::Cli;

const POLL_TIMEOUT: Duration = Duration::from_millis(250);

/// Validate interactive TTY + key overrides and run the terminal TUI loop.
pub fn run_tui(cli: &Cli) -> ! {
    if !std::io::stdin().is_tty()
        && std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .is_err()
    {
        eprintln!("xconsoler: stdin is not a terminal; run me in an interactive shell");
        std::process::exit(2);
    }
    let wake_override = match cli.wake_key.as_deref().map(keyspec::parse) {
        Some(Ok(k)) => Some(k),
        Some(Err(e)) => {
            eprintln!("xconsoler: {e}");
            std::process::exit(2);
        }
        None => None,
    };
    let command_override = match cli.command_key.as_deref().map(keyspec::parse) {
        Some(Ok(k)) => Some(k),
        Some(Err(e)) => {
            eprintln!("xconsoler: {e}");
            std::process::exit(2);
        }
        None => None,
    };

    let result = (|| -> Result<()> {
        let _guard = TerminalGuard::enter()?;
        run_loop(&cli.store, cli.summon, wake_override, command_override)
    })();
    if let Err(e) = result {
        eprintln!("xconsoler: {e:#}");
        std::process::exit(1);
    }
    std::process::exit(0);
}

pub(crate) fn settings_page_owns(app: &App, key: &KeyPress) -> bool {
    matches!(app.visibility, xconsoler_core::state::Visibility::Shown)
        && matches!(&app.mode, Mode::Settings(_))
        && !keyspec::matches(&app.wake, key)
}

fn run_loop(
    path: &Path,
    summon: bool,
    wake_override: Option<KeySpec>,
    command_override: Option<KeySpec>,
) -> Result<()> {
    let pf = platform::current();
    let hooks = hooks::standalone_hooks(pf);
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
    let mut app: App = state::new(storage::load(path), summon);
    let (apps_tx, apps_rx) = std::sync::mpsc::channel();
    {
        let list_apps = hooks.list_apps.clone();
        std::thread::spawn(move || {
            let _ = apps_tx.send(list_apps());
        });
    }
    if let Some(k) = wake_override {
        app.wake = k;
    }
    if let Some(k) = command_override {
        app.command = k;
    }
    let mut guard = EscGuard::new();

    let env = |key: &str| std::env::var_os(key).and_then(|v| v.into_string().ok());
    let fit_on = fit::enabled(env("XC_ROWS").as_deref(), env("XC_NO_FIT").as_deref());
    let pane = if fit_on {
        fit_tmux::session(env("TMUX").as_deref(), env("TMUX_PANE").as_deref())
    } else {
        None
    };
    let fit = Fit {
        on: fit_on,
        wm: fit_on
            && pane.is_none()
            && fit::wm_resize_applies(
                env("DISPLAY").as_deref(),
                env("WAYLAND_DISPLAY").as_deref(),
                fit::which("xdotool", env("PATH").as_deref()).is_some(),
            ),
        pane,
    };
    let passthrough = fit.pane.as_deref().and_then(fit_tmux::allow_passthrough);
    let baseline = crossterm::terminal::size()?.1;
    let mut cleanup = TerminalFitGuard {
        fit,
        baseline,
        passthrough,
    };
    let mut pending: Option<Asked> = None;
    let mut last_sent_want: Option<u16> = None;
    let mut dirty = true;

    loop {
        if let Ok(apps) = apps_rx.try_recv() {
            if !apps.is_empty() {
                state::set_apps(&mut app, apps);
                if matches!(app.mode, Mode::Normal)
                    && app.palette.is_none()
                    && !app.input.trim().is_empty()
                {
                    dirty = true;
                }
            }
        }
        if (dirty || pending.is_some_and(|p| p.tries < fit::MAX_ASKS))
            && fit_window(&cleanup.fit, &mut pending, &app, Instant::now())?
        {
            if let Some(asked) = pending {
                last_sent_want = Some(asked.want);
            }
        }
        if dirty {
            terminal.draw(|f| render::draw(f, &app))?;
            dirty = false;
        }
        if event::poll(POLL_TIMEOUT)? {
            match event::read()? {
                Event::Resize(_, rows) => {
                    apply_resize_event(rows, &app, &mut cleanup.baseline, &mut pending, last_sent_want);
                    dirty = true;
                }
                Event::Key(key) => {
                    let mut events = guard.feed(key);
                    let (held_keys, deferred_resize) = resolve_held(&mut guard)?;
                    events.extend(held_keys);
                    if let Some(rows) = deferred_resize {
                        apply_resize_event(
                            rows,
                            &app,
                            &mut cleanup.baseline,
                            &mut pending,
                            last_sent_want,
                        );
                        dirty = true;
                        if app.quit {
                            break;
                        }
                    }
                    for raw_key in events {
                        let Some(key) = tui_input::from_crossterm_key(raw_key) else {
                            continue;
                        };
                        if settings_page_owns(&app, &key) {
                            app::apply_settings(&mut app, key, path);
                            dirty = true;
                        } else {
                            let act = action::on_key(&app, key);
                            if !matches!(act, action::Action::Nop) {
                                app::apply_with_hooks(&mut app, act, pf, path, &hooks, None);
                                dirty = true;
                            }
                        }
                        if app.quit {
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
        if app.quit {
            break;
        }
    }
    drop(cleanup);
    Ok(())
}

struct TerminalFitGuard {
    fit: Fit,
    baseline: u16,
    passthrough: Option<String>,
}

impl Drop for TerminalFitGuard {
    fn drop(&mut self) {
        fit_restore(&self.fit, self.baseline);
        if let Some(pane) = self.fit.pane.as_deref() {
            fit_tmux::restore_passthrough(pane, self.passthrough.as_deref());
        }
    }
}

fn apply_resize_event(
    rows: u16,
    app: &App,
    baseline: &mut u16,
    pending: &mut Option<Asked>,
    last_sent_want: Option<u16>,
) {
    let want_now = fit::desired_rows(app);
    // Distinguish user-driven resizes from our own in-flight resize requests so
    // an older async resize arriving after a keystroke never corrupts `baseline`.
    if rows != want_now && Some(rows) != last_sent_want {
        *baseline = rows;
    }
    if rows == want_now {
        fit_adopt(pending);
    }
}

struct Fit {
    on: bool,
    wm: bool,
    pane: Option<String>,
}

#[derive(Clone, Copy, Debug)]
struct Asked {
    want: u16,
    tries: u8,
    at: Instant,
    seen: Instant,
}

fn fit_window(fit: &Fit, pending: &mut Option<Asked>, app: &App, now: Instant) -> Result<bool> {
    if !fit.on {
        return Ok(false);
    }
    let want = fit::desired_rows(app);
    let opening = pending.is_none();
    let mut asked = match *pending {
        Some(asked) if asked.want == want => asked,
        _ => Asked {
            want,
            tries: 0,
            at: now,
            seen: now,
        },
    };
    if !fit::may_switch(now.duration_since(asked.seen), opening)
        || !fit::may_ask(asked.tries, now.duration_since(asked.at))
    {
        *pending = Some(asked);
        return Ok(false);
    }
    let (cols, rows) = crossterm::terminal::size()?;
    if cols == 0 {
        return Ok(false);
    }
    if rows == want {
        asked.tries = fit::MAX_ASKS;
        *pending = Some(asked);
        return Ok(false);
    }
    let escape = match &fit.pane {
        Some(pane) => match fit_tmux::outer_request(pane, want) {
            Some(outer) => fit_tmux::passthrough(&fit::resize_escape(outer, cols)),
            None => {
                asked.tries = fit::MAX_ASKS;
                *pending = Some(asked);
                return Ok(false);
            }
        },
        None => fit::resize_escape(want, cols),
    };
    let mut out = stdout();
    out.write_all(escape.as_bytes())?;
    out.flush()?;
    if fit.wm && focused_window_is_ours() {
        let argv = fit::wm_resize_argv(want, cols);
        let _ = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    asked.tries += 1;
    asked.at = now;
    *pending = Some(asked);
    Ok(true)
}

fn fit_restore(fit: &Fit, baseline: u16) {
    if !fit.on {
        return;
    }
    let Ok((cols, rows)) = crossterm::terminal::size() else {
        return;
    };
    if cols == 0 || rows == baseline {
        return;
    }
    let escape = match &fit.pane {
        Some(pane) => match fit_tmux::outer_request(pane, baseline) {
            Some(outer) => fit_tmux::passthrough(&fit::resize_escape(outer, cols)),
            None => return,
        },
        None => fit::resize_escape(baseline, cols),
    };
    let mut out = stdout();
    let _ = out.write_all(escape.as_bytes());
    let _ = out.flush();
    if fit.wm && focused_window_is_ours() {
        let argv = fit::wm_resize_argv(baseline, cols);
        let _ = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

#[cfg(unix)]
fn focused_window_pid() -> Option<u32> {
    let out = std::process::Command::new("xdotool")
        .args(["getactivewindow", "getwindowpid"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    std::str::from_utf8(&out.stdout).ok()?.trim().parse().ok()
}

#[cfg(unix)]
fn focused_window_is_ours() -> bool {
    match focused_window_pid() {
        Some(pid) => fit::pid_in_ancestry(pid, std::process::id(), fit::parent_pid),
        None => false,
    }
}

#[cfg(not(unix))]
fn focused_window_is_ours() -> bool {
    false
}

fn fit_adopt(pending: &mut Option<Asked>) {
    if let Some(asked) = pending.as_mut() {
        asked.tries = fit::MAX_ASKS;
    }
}

fn resolve_held(guard: &mut EscGuard) -> Result<(Vec<KeyEvent>, Option<u16>)> {
    let mut out = Vec::new();
    let mut deferred_resize = None;
    while guard.is_holding() {
        if event::poll(Duration::from_millis(escguard::HOLD_MS))? {
            match event::read()? {
                Event::Key(key) => out.extend(guard.feed(key)),
                Event::Resize(_, rows) => {
                    deferred_resize = Some(rows);
                    out.extend(guard.flush());
                }
                _ => out.extend(guard.flush()),
            }
        } else {
            out.extend(guard.flush());
        }
    }
    Ok((out, deferred_resize))
}

#[cfg(test)]
mod tests {
    use super::*;
    use xconsoler::input::{key_press, KeyCode, KeyMods};

    #[test]
    fn wake_key_stays_global_on_the_settings_page() {
        let mut app = state::new(storage::Store::default(), false);
        app.mode = Mode::Settings(Box::new(xconsoler::settings::new()));
        let d = |mods| key_press(KeyCode::Char('d'), mods);
        assert!(!settings_page_owns(&app, &d(KeyMods::ALT)));
        assert!(settings_page_owns(&app, &d(KeyMods::NONE)));
        app.command = keyspec::parse("ctrl+k").unwrap();
        assert!(settings_page_owns(
            &app,
            &key_press(KeyCode::Char('k'), KeyMods::CONTROL)
        ));
        app.mode = Mode::Normal;
        assert!(!settings_page_owns(&app, &d(KeyMods::NONE)));
    }
}
