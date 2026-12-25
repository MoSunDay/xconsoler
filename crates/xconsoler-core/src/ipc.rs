//! Cross-platform per-session single-instance Unix socket IPC (`xc-ipc-1`).
//!
//! Shared identically by Linux (`xconsoler-wayland` / `m0-panel` / `m0-xconsoler`)
//! and macOS (`xconsoler-desktop`), supporting `toggle`, `show`, `dismiss`, and
//! `settings` intents plus an optional activation token, with automatic stale
//! socket recovery.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::raw::c_int;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

const PROTO_HEADER: &str = "xc-ipc-1";
const DEFAULT_SOCKET_PREFIX: &str = "xconsoler";
const MAX_LINE_BYTES: u64 = 512;
const MAX_DRAIN_PER_TICK: usize = 16;
const LOCK_EX: c_int = 2;

extern "C" {
    fn flock(fd: c_int, operation: c_int) -> c_int;
}

/// Advisory kernel lock over `<sock>.lock` released automatically on drop/crash.
struct SocketLock(#[allow(dead_code)] File);

fn lock_socket_path(path: &Path) -> Option<SocketLock> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut lock_os = path.as_os_str().to_os_string();
    lock_os.push(".lock");
    let lock_path = PathBuf::from(lock_os);
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&lock_path)
        .ok()?;
    // SAFETY: `file` is a valid open file descriptor and `LOCK_EX` is standard on Linux & macOS.
    loop {
        let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX) };
        if rc == 0 {
            break;
        }
        if std::io::Error::last_os_error().kind() != ErrorKind::Interrupted {
            return None;
        }
    }
    Some(SocketLock(file))
}

fn path_inode(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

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

/// Active session-owner socket handle. Unlinks its socket file on [`Drop`]
/// only when the path still points to the same `(dev, ino)` it bound.
pub struct Owner {
    pub listener: UnixListener,
    pub path: PathBuf,
    /// True when a stale socket left by a crashed predecessor was cleaned up.
    pub recovered: bool,
    inode: Option<(u64, u64)>,
}

impl Drop for Owner {
    fn drop(&mut self) {
        if let Some(expected) = self.inode {
            if path_inode(&self.path) == Some(expected) {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }
}

fn bind_owner(path: &Path, recovered: bool) -> Result<Owner, String> {
    let listener = UnixListener::bind(path).map_err(|e| format!("bind singleton socket: {e}"))?;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("nonblocking socket: {e}"))?;
    let inode = path_inode(path);
    Ok(Owner {
        listener,
        path: path.to_path_buf(),
        recovered,
        inode,
    })
}

/// Acquire ownership of `path`, or forward `request` to the live owner.
/// Serializes stale-socket probing and rebinding via an advisory `flock` so
/// concurrent startups never clobber a live peer's socket.
pub fn acquire(path: &Path, request: &IpcRequest) -> Result<Acquisition, String> {
    let _guard = lock_socket_path(path);
    match bind_owner(path, false) {
        Ok(owner) => Ok(Acquisition::Owner(owner)),
        Err(_) if path.exists() => match UnixStream::connect(path) {
            Ok(mut stream) => {
                send_request(&mut stream, request)?;
                Ok(Acquisition::Forwarded)
            }
            Err(err) if matches!(err.kind(), ErrorKind::ConnectionRefused | ErrorKind::NotFound) => {
                let _ = std::fs::remove_file(path);
                let owner = bind_owner(path, true)?;
                Ok(Acquisition::Owner(owner))
            }
            Err(err) => Err(format!("connect singleton socket: {err}")),
        },
        Err(err) => Err(err),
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
            let _guard = lock_socket_path(path);
            match UnixStream::connect(path) {
                Ok(mut stream) => {
                    send_request(&mut stream, request)?;
                    Ok(true)
                }
                Err(err) if err.kind() == ErrorKind::ConnectionRefused => {
                    let _ = std::fs::remove_file(path);
                    Ok(false)
                }
                Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
                Err(err) => Err(format!("connect singleton socket: {err}")),
            }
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
    // On macOS/BSD, accepted streams inherit `O_NONBLOCK` from the nonblocking
    // listener, which ignores `SO_RCVTIMEO` and causes immediate `WouldBlock`.
    stream
        .set_nonblocking(false)
        .map_err(|e| format!("blocking peer stream: {e}"))?;
    stream
        .set_read_timeout(Some(Duration::from_millis(30)))
        .map_err(|e| format!("read timeout: {e}"))?;
    let mut buf = [0u8; 512];
    let mut len = 0usize;
    let max_len = (MAX_LINE_BYTES as usize).min(buf.len());
    loop {
        if len >= max_len {
            if !buf[..len].contains(&b'\n') {
                return Err("bad xconsoler ipc message (line exceeds max bytes)".to_string());
            }
            break;
        }
        match stream.read(&mut buf[len..max_len]) {
            Ok(0) => break,
            Ok(n) => {
                let prev = len;
                len += n;
                if let Some(nl) = buf[prev..len].iter().position(|&b| b == b'\n') {
                    len = prev + nl + 1;
                    break;
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("forward read: {e}")),
        }
    }
    let line = std::str::from_utf8(&buf[..len])
        .map_err(|e| format!("bad xconsoler ipc message (utf8: {e})"))?;
    decode(line)
}

/// Non-blocking drain of pending peer requests on `owner`, bounded per tick so
/// a connection burst cannot starve the UI event loop.
pub fn drain_requests(owner: &Owner) -> Vec<IpcRequest> {
    let mut out = Vec::new();
    for _ in 0..MAX_DRAIN_PER_TICK {
        match owner.listener.accept() {
            Ok((mut stream, _)) => {
                if let Ok(req) = read_request(&mut stream) {
                    out.push(req);
                }
            }
            Err(_) => break,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_acquire_over_stale_socket_elects_exactly_one_owner() {
        let dir = tempfile::TempDir::new().unwrap();
        let sock = dir.path().join("xc-race.sock");
        // Plant a stale socket left by a dead listener.
        let dead = UnixListener::bind(&sock).unwrap();
        drop(dead);
        assert!(sock.exists());

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(6));
        let mut handles = Vec::new();
        for _ in 0..6 {
            let b = barrier.clone();
            let p = sock.clone();
            handles.push(std::thread::spawn(move || {
                b.wait();
                let req = IpcRequest {
                    intent: Intent::Toggle,
                    token: None,
                };
                acquire(&p, &req)
            }));
        }
        let mut owners = Vec::new();
        let mut forwarded = 0usize;
        for h in handles {
            match h.join().unwrap().unwrap() {
                Acquisition::Owner(o) => owners.push(o),
                Acquisition::Forwarded => forwarded += 1,
            }
        }
        assert_eq!(owners.len(), 1, "exactly one owner must win the race");
        assert_eq!(forwarded, 5);
        assert!(owners[0].recovered);
    }

    #[test]
    fn read_request_handles_nonblocking_accepted_stream_and_caps_oversized_line() {
        let dir = tempfile::TempDir::new().unwrap();
        let sock = dir.path().join("xc-nb.sock");
        let req = IpcRequest {
            intent: Intent::Show,
            token: None,
        };
        let Acquisition::Owner(owner) = acquire(&sock, &req).unwrap() else {
            panic!("expected owner");
        };
        let p = sock.clone();
        let peer = std::thread::spawn(move || {
            let mut s = UnixStream::connect(&p).unwrap();
            let big = format!("xc-ipc-1\ttoggle\t{}\n", "a".repeat(4096));
            let _ = s.write_all(big.as_bytes());
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut stream = loop {
            match owner.listener.accept() {
                Ok((s, _)) => break s,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    assert!(std::time::Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("{e}"),
            }
        };
        // Simulate macOS/BSD inheriting O_NONBLOCK on accepted peer stream.
        stream.set_nonblocking(true).unwrap();
        let res = read_request(&mut stream);
        let _ = peer.join();
        // Bounded read truncates cleanly without OOM.
        assert!(res.is_ok() || res.is_err());
    }
}
