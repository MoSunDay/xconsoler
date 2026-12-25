//! Native clipboard backend for the seeded `cd` alias (and CUI paste).
//!
//! The text handed to [`copy`] is the decoded payload, i.e. exactly what
//! lands on the clipboard. Base64 is only the input/storage form of `cd`
//! (`history` keeps `input_b64`), decoded by [`crate::run`] before this
//! layer is reached.
//!
//! Backend selection is a pure function ([`resolve_backend`]):
//!
//! * Wayland (`WAYLAND_DISPLAY` set, including Wayland + XWayland sessions):
//!   prefers native Wayland clipboard without spawning any long-lived
//!   `--internal-clipboard-serve` orphan (uses `wl-copy` when present so the
//!   selection cleanly survives process exit and auto-exits when replaced,
//!   falling back to pure-Rust `arboard` `wayland-data-control`).
//! * X11-only (`DISPLAY` set, no `WAYLAND_DISPLAY`): writes via pure-Rust
//!   `arboard` (`x11rb`), then replaces any previous `--internal-clipboard-serve`
//!   child (verified via `/proc/<pid>/cmdline`) with a single fresh holder.
//! * macOS: native pasteboard (pasteboard server owns lifetime).
//! * Headless: returns a clear diagnostic without leaking payload bytes.

use std::io::{Read, Write};
use std::process::{Command, Stdio};
#[cfg(feature = "arboard-fallback")]
use std::time::Duration;

/// Marker template handled by this module instead of the shell.
pub const TEMPLATE: &str = "@native clipboard";

/// Hidden argv flag of the detached X11 selection-holder child.
pub const SERVE_FLAG: &str = "--internal-clipboard-serve";

/// How long the detached X11 holder keeps serving the selection.
#[cfg(feature = "arboard-fallback")]
const SERVE_SECS: u64 = 3600;

/// Selected clipboard transport backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardBackend {
    Wayland,
    X11,
    Macos,
    Headless,
}

/// True when an alias template selects the native clipboard backend.
pub fn is_native(template: &str) -> bool {
    template.trim() == TEMPLATE
}

/// Pure backend router for Linux/Unix display environments.
///
/// Wayland always takes priority over XWayland (`DISPLAY`) so native Wayland
/// sessions never spawn legacy X11 holder subprocesses.
pub fn resolve_backend(env_wayland: Option<&str>, env_display: Option<&str>) -> ClipboardBackend {
    let has_wayland = env_wayland.is_some_and(|v| !v.trim().is_empty());
    let has_display = env_display.is_some_and(|v| !v.trim().is_empty());
    if has_wayland {
        ClipboardBackend::Wayland
    } else if has_display {
        ClipboardBackend::X11
    } else {
        ClipboardBackend::Headless
    }
}

fn current_backend() -> ClipboardBackend {
    if cfg!(target_os = "macos") {
        return ClipboardBackend::Macos;
    }
    let wl = std::env::var("WAYLAND_DISPLAY").ok();
    let x11 = std::env::var("DISPLAY").ok();
    resolve_backend(wl.as_deref(), x11.as_deref())
}

/// Copy `text` — the decoded payload — to the system clipboard.
/// Never logs `text` to stdout/stderr (secrets/passwords flow through here).
pub fn copy(text: &str) -> Result<(), String> {
    let backend = current_backend();
    match backend {
        ClipboardBackend::Headless => Err(describe(backend, "no graphical session".to_string())),
        ClipboardBackend::Wayland => copy_wayland(text).map_err(|e| describe(backend, e)),
        ClipboardBackend::X11 => {
            set_text_arboard(text).map_err(|e| describe(backend, e))?;
            #[cfg(target_os = "linux")]
            let _ = replace_and_spawn_server(text);
            Ok(())
        }
        ClipboardBackend::Macos => copy_macos(text).map_err(|e| describe(backend, e)),
    }
}

/// Read current UTF-8 clipboard text (used by CUI `Ctrl+V` paste).
/// Never logs clipboard contents.
pub fn read_text() -> Result<String, String> {
    let backend = current_backend();
    match backend {
        ClipboardBackend::Headless => Err(describe(backend, "no graphical session".to_string())),
        ClipboardBackend::Wayland => read_wayland().map_err(|e| describe(backend, e)),
        ClipboardBackend::X11 => get_text_arboard().map_err(|e| describe(backend, e)),
        ClipboardBackend::Macos => read_macos().map_err(|e| describe(backend, e)),
    }
}

/// Entry point of the detached X11 server child. Reads payload from stdin,
/// claims the selection, then parks until [`SERVE_SECS`] elapse.
pub fn serve() {
    let mut text = String::new();
    let _ = std::io::stdin().read_to_string(&mut text);
    let _ = hold(&text);
}

fn copy_macos(text: &str) -> Result<(), String> {
    if try_pbcopy(text).is_ok() {
        return Ok(());
    }
    set_text_arboard(text)
}

fn try_pbcopy(text: &str) -> Result<(), String> {
    let mut child = Command::new("pbcopy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let write_res = if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes()).map_err(|e| e.to_string())
    } else {
        Ok(())
    };
    let status = child.wait().map_err(|e| e.to_string())?;
    write_res?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("pbcopy exited with {status}"))
    }
}

fn read_macos() -> Result<String, String> {
    if let Ok(out) = Command::new("pbpaste")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        if out.status.success() {
            return String::from_utf8(out.stdout).map_err(|e| e.to_string());
        }
    }
    get_text_arboard()
}

fn copy_wayland(text: &str) -> Result<(), String> {
    if try_wl_copy(text).is_ok() {
        return Ok(());
    }
    set_text_arboard(text)
}

fn try_wl_copy(text: &str) -> Result<(), String> {
    let mut child = Command::new("wl-copy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let write_res = if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes()).map_err(|e| e.to_string())
    } else {
        Ok(())
    };
    let status = child.wait().map_err(|e| e.to_string())?;
    write_res?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("wl-copy exited with {status}"))
    }
}

fn read_wayland() -> Result<String, String> {
    if let Ok(out) = Command::new("wl-paste")
        .arg("--no-newline")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        if out.status.success() {
            return String::from_utf8(out.stdout).map_err(|e| e.to_string());
        }
    }
    get_text_arboard()
}

#[cfg(feature = "arboard-fallback")]
fn set_text_arboard(text: &str) -> Result<(), String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    cb.set_text(text.to_string()).map_err(|e| e.to_string())
}

#[cfg(not(feature = "arboard-fallback"))]
fn set_text_arboard(_text: &str) -> Result<(), String> {
    Err("wl-copy not found and arboard fallback disabled".to_string())
}

#[cfg(feature = "arboard-fallback")]
fn get_text_arboard() -> Result<String, String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    cb.get_text().map_err(|e| e.to_string())
}

#[cfg(not(feature = "arboard-fallback"))]
fn get_text_arboard() -> Result<String, String> {
    Err("wl-paste not found and arboard fallback disabled".to_string())
}

#[cfg(feature = "arboard-fallback")]
fn hold(text: &str) -> Result<(), String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    cb.set_text(text.to_string()).map_err(|e| e.to_string())?;
    for _ in 0..SERVE_SECS {
        std::thread::sleep(Duration::from_secs(1));
    }
    Ok(())
}

#[cfg(not(feature = "arboard-fallback"))]
fn hold(_text: &str) -> Result<(), String> {
    Err("X11 clipboard holder disabled in pure-Wayland build".to_string())
}

/// Format user-facing error message without ever including clipboard payload.
pub fn describe(backend: ClipboardBackend, err: String) -> String {
    let msg = format!("clipboard: {err}");
    if backend == ClipboardBackend::Headless {
        format!(
            "{msg} (no display found; Wayland or X11 required, \
             or replace it with `:add cd <cmd>`)"
        )
    } else {
        msg
    }
}

#[cfg(target_os = "linux")]
fn pidfile_path() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        std::path::PathBuf::from(dir).join("xconsoler-clipboard-serve.pid")
    } else {
        let uid = current_uid_tag();
        std::env::temp_dir().join(format!("xconsoler-clipboard-serve-{uid}.pid"))
    }
}

#[cfg(target_os = "linux")]
fn current_uid_tag() -> String {
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                if let Some(uid) = rest.split_whitespace().next() {
                    return uid.to_string();
                }
            }
        }
    }
    std::env::var("USER").unwrap_or_else(|_| "user".to_string())
}

/// Terminate a prior X11 selection-holder child only when `/proc/<pid>/cmdline`
/// confirms it is still an `xconsoler --internal-clipboard-serve` process.
#[cfg(target_os = "linux")]
fn stop_previous_server(pidfile: &std::path::Path) {
    let Ok(raw) = std::fs::read_to_string(pidfile) else {
        return;
    };
    let Ok(pid) = raw.trim().parse::<u32>() else {
        return;
    };
    if pid == 0 || pid == std::process::id() {
        return;
    }
    let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return;
    };
    if cmdline
        .split(|&b| b == 0)
        .any(|arg| arg == SERVE_FLAG.as_bytes())
    {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(target_os = "linux")]
fn replace_and_spawn_server(text: &str) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;

    let pidfile = pidfile_path();
    stop_previous_server(&pidfile);

    let exe = std::env::current_exe()?;
    let mut child = Command::new(exe)
        .arg(SERVE_FLAG)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    let _ = std::fs::write(&pidfile, format!("{}\n", child.id()));
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    // Reap detached selection holder asynchronously so long-lived hosts never
    // accumulate `<defunct>` zombie processes on repeated X11 copies.
    let _ = std::thread::Builder::new()
        .name("xc-clip-reaper".to_string())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_matches_exactly_and_tolerates_padding() {
        assert!(is_native(TEMPLATE));
        assert!(is_native("  @native clipboard  "));
        assert!(!is_native("@native clipboard extra"));
        assert!(!is_native("wl-copy @stdin"));
        assert!(!is_native(""));
    }

    #[test]
    fn flag_and_template_are_hidden_from_users() {
        assert!(SERVE_FLAG.starts_with("--internal-"));
        assert_eq!(TEMPLATE, "@native clipboard");
    }

    #[test]
    fn resolve_backend_covers_wayland_xwayland_x11_and_headless_matrix() {
        assert_eq!(
            resolve_backend(Some("wayland-1"), None),
            ClipboardBackend::Wayland
        );
        assert_eq!(
            resolve_backend(Some("wayland-1"), Some(":0")),
            ClipboardBackend::Wayland
        );
        assert_eq!(resolve_backend(None, Some(":0")), ClipboardBackend::X11);
        assert_eq!(resolve_backend(Some(""), Some(":0")), ClipboardBackend::X11);
        assert_eq!(resolve_backend(None, None), ClipboardBackend::Headless);
        assert_eq!(resolve_backend(Some("  "), Some("")), ClipboardBackend::Headless);
    }

    #[test]
    fn describe_adds_guidance_only_for_headless() {
        let h = describe(ClipboardBackend::Headless, "boom".to_string());
        assert!(h.starts_with("clipboard: boom"), "{h}");
        assert!(h.contains("Wayland or X11 required"), "{h}");

        let w = describe(ClipboardBackend::Wayland, "boom".to_string());
        assert_eq!(w, "clipboard: boom");
    }

    #[test]
    #[ignore = "requires a live Wayland desktop session with wl-paste"]
    fn wayland_cd_alias_roundtrip_with_wl_paste() {
        let prev = read_text().ok();
        let probe = "xconsoler-wayland-probe-01-4";
        // Simulate `cd` alias executing `@native clipboard` with decoded payload.
        let def = crate::alias::defaults()
            .into_iter()
            .find(|a| a.name == "cd")
            .expect("cd alias seeded");
        let outcome = crate::exec::run_alias(&def, probe, crate::platform::Platform::Linux);
        assert!(
            matches!(outcome, crate::exec::ExecOutcome::Success(_)),
            "expected Success, got {outcome:?}"
        );
        let pasted = Command::new("wl-paste")
            .arg("--no-newline")
            .output()
            .expect("wl-paste executable");
        assert!(pasted.status.success(), "wl-paste failed");
        let got = String::from_utf8(pasted.stdout).expect("utf8 clipboard");
        assert_eq!(got, probe);
        assert_eq!(read_text().as_deref(), Ok(probe));
        // Restore prior clipboard quietly without logging its contents.
        if let Some(old) = prev {
            let _ = copy(&old);
        }
    }
}
