//! Live graphical desktop UI environment detection for OpenCoder sessions.

use std::process::Command;
#[cfg(target_os = "linux")]
use std::process::Stdio;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::audio::capture;

#[cfg(target_os = "linux")]
const WINDOW_PROBE_TIMEOUT: Duration = Duration::from_millis(300);
#[cfg(target_os = "linux")]
const WINDOW_POLL_TICK: Duration = Duration::from_millis(10);
const MAX_SNAPSHOT_WINDOWS: usize = 24;

#[cfg(target_os = "linux")]
const LINUX_UI_TOOLS: &[&str] = &[
    "ior-desktop",
    "wl-copy",
    "wl-paste",
    "grim",
    "slurp",
    "xdotool",
    "ydotool",
    "wtype",
    "notify-send",
    "xdg-open",
    "m0-firefox-launch",
    "m0-chrome-launch",
    "m0-file-manager",
    "m0-settings",
];

#[cfg(target_os = "macos")]
const MACOS_UI_TOOLS: &[&str] = &["open", "osascript", "pbcopy", "pbpaste", "screencapture"];

/// Pure snapshot of the user's graphical desktop UI environment at session start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopEnvSnapshot {
    pub os: &'static str,
    pub session_type: String,
    pub desktop: String,
    pub wayland_display: String,
    pub x11_display: String,
    pub screen_geometry: String,
    pub has_ior_desktop: bool,
    pub desktop_tools: Vec<String>,
    pub open_windows: Vec<String>,
}

/// Captures live graphical desktop metadata for the current process environment.
pub fn capture_live_env() -> DesktopEnvSnapshot {
    #[cfg(target_os = "linux")]
    {
        capture_linux_env()
    }
    #[cfg(target_os = "macos")]
    {
        capture_macos_env()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        DesktopEnvSnapshot {
            os: std::env::consts::OS,
            session_type: "desktop-gui".to_string(),
            desktop: String::new(),
            wayland_display: String::new(),
            x11_display: String::new(),
            screen_geometry: String::new(),
            has_ior_desktop: false,
            desktop_tools: Vec::new(),
            open_windows: Vec::new(),
        }
    }
}

/// Ensures Wayland/X11/D-Bus desktop variables are populated for `opencoder`.
pub fn ensure_desktop_env(cmd: &mut Command) {
    #[cfg(target_os = "linux")]
    {
        let runtime_dir = non_empty_env("XDG_RUNTIME_DIR").or_else(probe_linux_runtime_dir);
        let mut wayland_present = non_empty_env("WAYLAND_DISPLAY").is_some();
        if let Some(rt) = &runtime_dir {
            if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
                cmd.env("XDG_RUNTIME_DIR", rt);
            }
            if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
                let bus = format!("{rt}/bus");
                if std::path::Path::new(&bus).exists() {
                    cmd.env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={bus}"));
                }
            }
            if !wayland_present {
                if let Some(wl) = probe_wayland_socket(rt) {
                    cmd.env("WAYLAND_DISPLAY", wl);
                    cmd.env("MOZ_ENABLE_WAYLAND", "1");
                    wayland_present = true;
                }
            }
        }
        if wayland_present && std::env::var_os("XDG_SESSION_TYPE").is_none() {
            cmd.env("XDG_SESSION_TYPE", "wayland");
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = cmd;
    }
}

#[cfg(target_os = "linux")]
fn capture_linux_env() -> DesktopEnvSnapshot {
    let runtime_dir = non_empty_env("XDG_RUNTIME_DIR").or_else(probe_linux_runtime_dir);
    let wayland_display = non_empty_env("WAYLAND_DISPLAY")
        .or_else(|| runtime_dir.as_deref().and_then(probe_wayland_socket))
        .unwrap_or_default();
    let x11_display = non_empty_env("DISPLAY").unwrap_or_default();
    let session_type = non_empty_env("XDG_SESSION_TYPE").unwrap_or_else(|| {
        if !wayland_display.is_empty() {
            "wayland".to_string()
        } else if !x11_display.is_empty() {
            "x11".to_string()
        } else {
            "desktop-gui".to_string()
        }
    });
    let desktop = non_empty_env("XDG_CURRENT_DESKTOP")
        .or_else(|| non_empty_env("DESKTOP_SESSION"))
        .unwrap_or_default();
    let desktop_tools = detect_tools(LINUX_UI_TOOLS);
    let has_ior_desktop = desktop_tools.iter().any(|t| t == "ior-desktop");
    let open_windows = if has_ior_desktop && !cfg!(test) {
        probe_open_windows()
    } else {
        Vec::new()
    };
    let screen_geometry = if has_ior_desktop && !cfg!(test) {
        probe_screen_geometry()
    } else {
        String::new()
    };
    DesktopEnvSnapshot {
        os: "linux",
        session_type,
        desktop,
        wayland_display,
        x11_display,
        screen_geometry,
        has_ior_desktop,
        desktop_tools,
        open_windows,
    }
}

#[cfg(target_os = "macos")]
fn capture_macos_env() -> DesktopEnvSnapshot {
    DesktopEnvSnapshot {
        os: "macos",
        session_type: "macos-gui".to_string(),
        desktop: "Aqua".to_string(),
        wayland_display: String::new(),
        x11_display: String::new(),
        screen_geometry: String::new(),
        has_ior_desktop: false,
        desktop_tools: detect_tools(MACOS_UI_TOOLS),
        open_windows: Vec::new(),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn detect_tools(candidates: &[&str]) -> Vec<String> {
    candidates
        .iter()
        .filter(|tool| capture::find_in_path(tool).is_some())
        .map(|tool| (*tool).to_string())
        .collect()
}

#[cfg(target_os = "linux")]
fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

#[cfg(target_os = "linux")]
fn probe_linux_runtime_dir() -> Option<String> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            let uid = rest.split_whitespace().next()?;
            let dir = format!("/run/user/{uid}");
            if std::path::Path::new(&dir).is_dir() {
                return Some(dir);
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn probe_wayland_socket(runtime_dir: &str) -> Option<String> {
    let entries = std::fs::read_dir(runtime_dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("wayland-") && !name.ends_with(".lock") {
            return Some(name);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn run_ior_desktop_probe(subcmd: &str) -> Option<String> {
    use std::io::Read;
    use std::os::unix::process::CommandExt;

    let mut cmd = Command::new("ior-desktop");
    cmd.arg(subcmd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    ensure_desktop_env(&mut cmd);
    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    // Drain stdout concurrently on a background thread so outputs > 64 KiB
    // cannot fill the OS pipe buffer and deadlock `try_wait()`.
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.by_ref().take(512 * 1024).read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + WINDOW_PROBE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    kill_probe_group(&mut child);
                    let _ = reader.join();
                    return None;
                }
                std::thread::sleep(WINDOW_POLL_TICK);
            }
            Err(_) => {
                kill_probe_group(&mut child);
                let _ = reader.join();
                return None;
            }
        }
    };
    let bytes = reader.join().ok()?;
    if !status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(target_os = "linux")]
fn kill_probe_group(child: &mut std::process::Child) {
    let pgid = format!("-{}", child.id());
    let _ = Command::new("kill")
        .args(["-KILL", "--", pgid.as_str()])
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(target_os = "linux")]
fn probe_open_windows() -> Vec<String> {
    run_ior_desktop_probe("windows")
        .map(|s| parse_window_lines(&s))
        .unwrap_or_default()
}

#[cfg(target_os = "linux")]
fn probe_screen_geometry() -> String {
    run_ior_desktop_probe("screen")
        .and_then(|s| parse_screen_geometry(&s))
        .unwrap_or_default()
}

/// Extracts logical desktop bounds from `ior-desktop screen` output.
pub fn parse_screen_geometry(raw: &str) -> Option<String> {
    for line in raw.lines() {
        let parts: Vec<&str> = line.trim().split('\t').collect();
        if parts.first() == Some(&"desktop") && parts.len() >= 3 {
            return Some(format!("{} ({})", parts[1], parts[2]));
        }
    }
    None
}

/// Parses tab-separated lines emitted by `ior-desktop windows`.
pub fn parse_window_lines(raw: &str) -> Vec<String> {
    raw.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(MAX_SNAPSHOT_WINDOWS)
        .map(|line| {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() >= 3 {
                format!("{} [{}] — {}", parts[0], parts[1], parts[2])
            } else {
                line.to_string()
            }
        })
        .collect()
}
