//! Single-instance Unix domain socket IPC for the `xconsoler-voice` overlay.
//!
//! Kept strictly separate from the `xconsoler` launcher socket (`xconsoler-<display>.sock`)
//! so `Super+Space` launcher latency and `Ctrl+K` voice sessions never interfere.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::raw::c_int;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_IPC_LINE_BYTES: u64 = 512;
const MAX_REPLY_BYTES: u64 = 4096;
const LOCK_EX: c_int = 2;

extern "C" {
    fn flock(fd: c_int, operation: c_int) -> c_int;
}

struct SocketLock(#[allow(dead_code)] File);

fn lock_socket_path(path: &Path) -> Option<SocketLock> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut lock_os = path.as_os_str().to_os_string();
    lock_os.push(".lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(PathBuf::from(lock_os))
        .ok()?;
    // SAFETY: valid open fd; `LOCK_EX` is identical on Linux and macOS.
    loop {
        let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX) };
        if rc == 0 {
            break;
        }
        if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return None;
    }
    Some(SocketLock(file))
}

fn path_inode(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

/// Control commands exchanged over `xconsoler-voice-<display>.sock`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceIpcCommand {
    Toggle,
    Stop,
    Cancel,
    Flush,
    Status,
}

impl VoiceIpcCommand {
    pub fn wire_str(self) -> &'static str {
        match self {
            VoiceIpcCommand::Toggle => "toggle",
            VoiceIpcCommand::Stop => "stop",
            VoiceIpcCommand::Cancel => "cancel",
            VoiceIpcCommand::Flush => "flush",
            VoiceIpcCommand::Status => "status",
        }
    }

    pub fn parse(line: &str) -> Option<Self> {
        match line.trim().to_ascii_lowercase().as_str() {
            "toggle" => Some(VoiceIpcCommand::Toggle),
            "stop" | "quit" | "close" => Some(VoiceIpcCommand::Stop),
            "cancel" | "esc" => Some(VoiceIpcCommand::Cancel),
            "flush" | "enter" => Some(VoiceIpcCommand::Flush),
            "status" => Some(VoiceIpcCommand::Status),
            _ => None,
        }
    }
}

/// Guard holding a bound Unix socket and removing it on drop only when the
/// path still refers to the same `(dev, ino)` it created.
pub struct VoiceIpcServer {
    listener: UnixListener,
    path: PathBuf,
    inode: Option<(u64, u64)>,
}

impl VoiceIpcServer {
    pub fn listener(&self) -> &UnixListener {
        &self.listener
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for VoiceIpcServer {
    fn drop(&mut self) {
        if let Some(expected) = self.inode {
            if path_inode(&self.path) == Some(expected) {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }
}

/// Computes `$XDG_RUNTIME_DIR/xconsoler-voice-<display>.sock`.
pub fn voice_socket_path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let display = std::env::var("WAYLAND_DISPLAY")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("DISPLAY").ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| "default".to_string());
    let safe_display: String = display
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    dir.join(format!("xconsoler-voice-{safe_display}.sock"))
}

/// Sends a command to an already-running voice overlay instance.
/// Returns `Ok(Some(reply_line))` if a live peer handled it, or `Ok(None)` if
/// no active peer is listening (removing any stale socket best-effort).
pub fn send_command(path: &Path, cmd: VoiceIpcCommand) -> io::Result<Option<String>> {
    match UnixStream::connect(path) {
        Ok(mut stream) => {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
            let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
            stream.write_all(cmd.wire_str().as_bytes())?;
            stream.write_all(b"\n")?;
            stream.flush()?;
            let mut reader = BufReader::new(stream.take(MAX_REPLY_BYTES));
            let mut reply = String::new();
            let _ = reader.read_line(&mut reply);
            Ok(Some(reply.trim().to_string()))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) if err.kind() == io::ErrorKind::ConnectionRefused => {
            let _guard = lock_socket_path(path);
            if matches!(
                UnixStream::connect(path),
                Err(e) if e.kind() == io::ErrorKind::ConnectionRefused
            ) {
                let _ = std::fs::remove_file(path);
            }
            Ok(None)
        }
        Err(err) if err.kind() == io::ErrorKind::ConnectionReset => Ok(None),
        Err(err) => Err(err),
    }
}

/// Binds a non-blocking single-instance voice IPC server socket (`0600`).
/// Refuses to clobber an already-live voice instance (`ErrorKind::AddrInUse`),
/// recovering only genuinely stale sockets under an advisory `flock`.
pub fn bind_server(path: PathBuf) -> io::Result<VoiceIpcServer> {
    let _guard = lock_socket_path(&path);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(err) if err.kind() == io::ErrorKind::AddrInUse => match UnixStream::connect(&path) {
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "voice ipc server already running",
                ));
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound) => {
                let _ = std::fs::remove_file(&path);
                UnixListener::bind(&path)?
            }
            Err(e) => return Err(e),
        },
        Err(err) => return Err(err),
    };
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    listener.set_nonblocking(true)?;
    let inode = path_inode(&path);
    Ok(VoiceIpcServer {
        listener,
        path,
        inode,
    })
}

/// Reads one bounded command line from an accepted peer and returns `(stream, command)`.
pub fn read_request(stream: UnixStream) -> Option<(UnixStream, VoiceIpcCommand)> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(50)));
    let mut line = String::new();
    let n = {
        let mut reader = BufReader::new((&stream).take(MAX_IPC_LINE_BYTES));
        reader.read_line(&mut line).ok()?
    };
    if n == 0 {
        return None;
    }
    let cmd = VoiceIpcCommand::parse(&line)?;
    Some((stream, cmd))
}

/// Writes one line reply to a client stream.
pub fn write_reply(mut stream: UnixStream, reply: &str) {
    let _ = stream.write_all(reply.as_bytes());
    let _ = stream.write_all(b"\n");
    let _ = stream.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_ipc_commands_and_recovers_stale_socket() {
        let sock = std::env::temp_dir().join(format!(
            "xconsoler-voice-ipc-test-{}.sock",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&sock);
        assert_eq!(send_command(&sock, VoiceIpcCommand::Status).unwrap(), None);

        let srv = bind_server(sock.clone()).expect("bind");
        let sock_client = sock.clone();
        let cli = std::thread::spawn(move || {
            send_command(&sock_client, VoiceIpcCommand::Status).expect("send")
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            match srv.listener().accept() {
                Ok((stream, _)) => {
                    let (s, cmd) = read_request(stream).expect("req");
                    assert_eq!(cmd, VoiceIpcCommand::Status);
                    write_reply(s, "{\"active\":true}");
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    assert!(std::time::Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => panic!("accept: {e}"),
            }
        }
        assert_eq!(cli.join().unwrap(), Some("{\"active\":true}".to_string()));
        drop(srv);
        assert!(!sock.exists());
    }

    #[test]
    fn bind_server_refuses_to_clobber_live_instance_and_caps_line_reads() {
        let sock = std::env::temp_dir().join(format!(
            "xconsoler-voice-ipc-live-{}.sock",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&sock);
        let srv1 = bind_server(sock.clone()).expect("first bind");
        let err = bind_server(sock.clone()).err().expect("second bind must fail");
        assert_eq!(err.kind(), io::ErrorKind::AddrInUse);

        // Oversized garbage line must be bounded and rejected quickly.
        let sock_cli = sock.clone();
        let peer = std::thread::spawn(move || {
            let mut s = UnixStream::connect(&sock_cli).unwrap();
            let _ = s.write_all(&vec![b'x'; 8192]);
            let _ = s.write_all(b"\n");
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let stream = loop {
            match srv1.listener().accept() {
                Ok((s, _)) => break s,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    assert!(std::time::Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("{e}"),
            }
        };
        assert!(read_request(stream).is_none());
        let _ = peer.join();
        drop(srv1);
        assert!(!sock.exists());
    }
}
