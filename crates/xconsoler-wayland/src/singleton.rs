//! Per-session single-instance Unix socket IPC keyed by
//! `($XDG_RUNTIME_DIR, $WAYLAND_DISPLAY)` → `xconsoler-<display>.sock`.
//!
//! Supports `toggle`, `show`, `dismiss`, and `settings` intents plus an
//! optional `$XDG_ACTIVATION_TOKEN`. Crashed owners leaving a stale socket
//! file behind are detected on connect failure, unlinked, and rebound
//! automatically.

use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use calloop::generic::Generic;
use calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};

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
    /// Optional compositor-injected `$XDG_ACTIVATION_TOKEN` (never logged in full).
    pub token: Option<String>,
}

/// Sanitize an optional activation token so it cannot corrupt tab-framed IPC.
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
/// `$XDG_RUNTIME_DIR/xconsoler-<display>.sock` (or `None` when session identity
/// is unavailable).
pub fn socket_path(runtime_dir: Option<PathBuf>, wayland_display: Option<&str>) -> Option<PathBuf> {
    socket_path_with_prefix(runtime_dir, wayland_display, DEFAULT_SOCKET_PREFIX)
}

/// Resolve an isolated socket path with a custom filename prefix.
pub fn socket_path_with_prefix(
    runtime_dir: Option<PathBuf>,
    wayland_display: Option<&str>,
    prefix: &str,
) -> Option<PathBuf> {
    let display = wayland_display?.trim();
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
/// A dead socket file left by a crashed process is automatically removed and
/// rebound (`owner.recovered == true`).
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
/// Returns `Ok(true)` if delivered, `Ok(false)` if no live owner exists (also
/// cleans up a dead stale socket file if present). Ideal for `--dismiss`.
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

/// Read one framed [`IpcRequest`] from an accepted peer stream.
pub fn read_request(stream: &mut UnixStream) -> Result<IpcRequest, String> {
    stream
        .set_read_timeout(Some(Duration::from_millis(250)))
        .map_err(|e| format!("read timeout: {e}"))?;
    let mut buf = String::new();
    stream
        .read_to_string(&mut buf)
        .map_err(|e| format!("forward read: {e}"))?;
    decode(&buf)
}

/// Non-blocking drain of all pending peer requests on `owner` (for `calloop`).
pub fn drain_requests(owner: &Owner) -> Vec<IpcRequest> {
    let mut out = Vec::new();
    while let Ok((mut stream, _)) = owner.listener.accept() {
        if let Ok(req) = read_request(&mut stream) {
            out.push(req);
        }
    }
    out
}

/// Register the session owner's listening socket into a `calloop` event loop
/// for zero-polling event-driven wakeup whenever a peer connects.
pub fn register_owner_source<D: 'static, F>(
    handle: &LoopHandle<'_, D>,
    owner: &Owner,
    mut on_readable: F,
) -> Result<RegistrationToken, String>
where
    F: FnMut(&mut D) + 'static,
{
    let dup = owner
        .listener
        .as_fd()
        .try_clone_to_owned()
        .map_err(|e| format!("dup singleton fd: {e}"))?;
    let source = Generic::new(dup, Interest::READ, Mode::Level);
    handle
        .insert_source(source, move |_, _, state| {
            on_readable(state);
            Ok(PostAction::Continue)
        })
        .map_err(|e| format!("insert singleton calloop source: {e}"))
}

/// Pure owner-side action decision for a received [`Intent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcResolution {
    /// IME-safe dismiss (Toggle while shown, or explicit Dismiss).
    Dismiss { ime_safe: bool },
    /// Keep open without dismissing (Show while already visible).
    ShowDedup,
    /// Open or switch to `/settings`.
    OpenSettings,
    /// Dropped because owner is already shutting down (prevents close races).
    Dropped,
}

/// Pure resolution of `intent` given whether the owner is already `quitting`.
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

#[cfg(test)]
mod tests;
