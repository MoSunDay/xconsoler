//! Cross-platform per-session single-instance Unix socket IPC (`xc-ipc-1`).
//!
//! Shared identically by Linux (`xconsoler-wayland` / `m0-panel` / `m0-xconsoler`)
//! and macOS (`xconsoler-desktop`), supporting `toggle`, `show`, `dismiss`, and
//! `settings` intents plus an optional activation token, with automatic stale
//! socket recovery.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

const PROTO_HEADER: &str = "xc-ipc-1";
const DEFAULT_SOCKET_PREFIX: &str = "xconsoler";

/// High-level single-instance control intent sent over the session socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    /// Open when hidden/closed, IME-safe dismiss when already open.
    Toggle,
    /// Ensure the launcher is visible (deduped no-op if already open).
    Show,
    /// Dismiss/hide the active launcher if running (never spawns a new one).
    Dismiss,
    /// Open or switch directly into the `/settings` view.
    Settings,
}

/// Canonical wire name of `intent`.
pub fn intent_name(intent: Intent) -> &'static str {
    match intent {
        Intent::Toggle => "toggle",
        Intent::Show => "show",
        Intent::Dismiss => "dismiss",
        Intent::Settings => "settings",
    }
}

/// One single-line framed IPC request sent from a second invocation to the owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpcRequest {
    pub intent: Intent,
    /// Optional compositor activation token (never logged in full).
    pub token: Option<String>,
}

fn clean_token(token: Option<&str>) -> Option<&str> {
    token
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "-" && !s.contains(['\t', '\r', '\n']))
}

/// Encode `request` as one newline-terminated wire line.
pub fn encode(request: &IpcRequest) -> String {
    let tok = clean_token(request.token.as_deref()).unwrap_or("-");
    format!("{PROTO_HEADER}\t{}\t{tok}\n", intent_name(request.intent))
}

/// Decode one wire line back into an [`IpcRequest`].
pub fn decode(line: &str) -> Result<IpcRequest, String> {
    let bad = |why: &str| format!("bad xconsoler ipc message ({why}): {line:?}");
    let mut parts = line.trim_end_matches(['\r', '\n']).split('\t');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(PROTO_HEADER), Some(kind), Some(tok), None) => {
            let intent = match kind {
                "toggle" => Intent::Toggle,
                "show" => Intent::Show,
                "dismiss" => Intent::Dismiss,
                "settings" => Intent::Settings,
                other => return Err(bad(&format!("unknown intent {other:?}"))),
            };
            let token = clean_token(Some(tok)).map(str::to_string);
            Ok(IpcRequest { intent, token })
        }
        _ => Err(bad("wrong shape")),
    }
}

/// Resolve the isolated per-session socket path
/// `<runtime_dir>/xconsoler-<session>.sock`.
pub fn socket_path(runtime_dir: Option<PathBuf>, session_id: Option<&str>) -> Option<PathBuf> {
    socket_path_with_prefix(runtime_dir, session_id, DEFAULT_SOCKET_PREFIX)
}

/// Resolve an isolated socket path with a custom filename prefix.
pub fn socket_path_with_prefix(
    runtime_dir: Option<PathBuf>,
    session_id: Option<&str>,
    prefix: &str,
) -> Option<PathBuf> {
    let display = session_id?.trim();
    if display.is_empty() || prefix.is_empty() {
        return None;
    }
    let key: String = display
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut path = runtime_dir?;
    path.push(format!("{prefix}-{key}.sock"));
    Some(path)
}

/// Resolve the current platform's default session socket path:
/// - Linux: `$XDG_RUNTIME_DIR/xconsoler-<WAYLAND_DISPLAY|DISPLAY>.sock`
/// - macOS: `$XDG_RUNTIME_DIR` or `$TMPDIR` -> `xconsoler-macos.sock`
pub fn default_socket_path() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        return socket_path(Some(dir), Some("macos"));
    }
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let disp = std::env::var("WAYLAND_DISPLAY")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("DISPLAY")
                .ok()
                .filter(|s| !s.trim().is_empty())
        });
    socket_path(dir, disp.as_deref())
}

/// Result of attempting to become the session owner via [`acquire`].
pub enum Acquisition {
    /// This process owns the listening socket and should map the UI surface.
    Owner(Owner),
    /// A live owner received the forwarded intent; caller should exit 0.
    Forwarded,
}

/// Active session-owner socket handle. Unlinks its socket file on [`Drop`].
pub struct Owner {
    pub listener: UnixListener,
    pub path: PathBuf,
    /// True when a stale socket left by a crashed predecessor was cleaned up.
    pub recovered: bool,
}

impl Drop for Owner {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Acquire ownership of `path`, or forward `request` to the live owner.
pub fn acquire(path: &Path, request: &IpcRequest) -> Result<Acquisition, String> {
    match UnixListener::bind(path) {
        Ok(listener) => {
            listener
                .set_nonblocking(true)
                .map_err(|e| format!("nonblocking socket: {e}"))?;
            Ok(Acquisition::Owner(Owner {
                listener,
                path: path.to_path_buf(),
                recovered: false,
            }))
        }
        Err(err) if err.kind() == ErrorKind::AddrInUse => match UnixStream::connect(path) {
            Ok(mut stream) => {
                send_request(&mut stream, request)?;
                Ok(Acquisition::Forwarded)
            }
            Err(_) => {
                std::fs::remove_file(path).map_err(|e| format!("remove stale socket: {e}"))?;
                let listener = UnixListener::bind(path)
                    .map_err(|e| format!("rebind singleton socket: {e}"))?;
                listener
                    .set_nonblocking(true)
                    .map_err(|e| format!("nonblocking socket: {e}"))?;
                Ok(Acquisition::Owner(Owner {
                    listener,
                    path: path.to_path_buf(),
                    recovered: true,
                }))
            }
        },
        Err(err) => Err(format!("bind singleton socket: {err}")),
    }
}

/// Forward `request` only if a live owner is already listening at `path`.
pub fn send_if_running(path: &Path, request: &IpcRequest) -> Result<bool, String> {
    match UnixStream::connect(path) {
        Ok(mut stream) => {
            send_request(&mut stream, request)?;
            Ok(true)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) if e.kind() == ErrorKind::ConnectionRefused => {
            let _ = std::fs::remove_file(path);
            Ok(false)
        }
        Err(e) => Err(format!("connect singleton socket: {e}")),
    }
}

fn send_request(stream: &mut UnixStream, request: &IpcRequest) -> Result<(), String> {
    stream
        .set_write_timeout(Some(Duration::from_millis(250)))
        .map_err(|e| format!("write timeout: {e}"))?;
    stream
        .write_all(encode(request).as_bytes())
        .map_err(|e| format!("forward write: {e}"))?;
    stream
        .shutdown(std::net::Shutdown::Write)
        .map_err(|e| format!("forward shutdown: {e}"))?;
    Ok(())
}

/// Read one framed [`IpcRequest`] from an accepted peer stream with a tight
/// local-socket read timeout and bounded line read so slow or misbehaving
/// peers never stall the UI.
pub fn read_request(stream: &mut UnixStream) -> Result<IpcRequest, String> {
    stream
        .set_read_timeout(Some(Duration::from_millis(30)))
        .map_err(|e| format!("read timeout: {e}"))?;
    let mut buf = String::new();
    let mut reader = BufReader::new(stream.take(512));
    reader
        .read_line(&mut buf)
        .map_err(|e| format!("forward read: {e}"))?;
    decode(&buf)
}

/// Non-blocking drain of all pending peer requests on `owner`.
pub fn drain_requests(owner: &Owner) -> Vec<IpcRequest> {
    let mut out = Vec::new();
    while let Ok((mut stream, _)) = owner.listener.accept() {
        if let Ok(req) = read_request(&mut stream) {
            out.push(req);
        }
    }
    out
}

/// Pure resolution of an incoming [`Intent`] while an owner surface is live.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcResolution {
    /// Dismiss the live surface (`ime_safe = true` commits active preedit first).
    Dismiss { ime_safe: bool },
    /// Switch the live surface directly into `/settings`.
    OpenSettings,
    /// Deduped `Show` while already open: keep visible.
    ShowDedup,
    /// Owner is already shutting down: ignore.
    Dropped,
}

pub fn resolve_intent(intent: Intent, quitting: bool) -> IpcResolution {
    if quitting {
        return IpcResolution::Dropped;
    }
    match intent {
        Intent::Toggle => IpcResolution::Dismiss { ime_safe: true },
        Intent::Dismiss => IpcResolution::Dismiss { ime_safe: false },
        Intent::Show => IpcResolution::ShowDedup,
        Intent::Settings => IpcResolution::OpenSettings,
    }
}
