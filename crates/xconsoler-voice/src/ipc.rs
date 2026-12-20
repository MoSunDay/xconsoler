//! Single-instance Unix domain socket IPC for the `xconsoler-voice` overlay.
//!
//! Kept strictly separate from the `xconsoler` launcher socket (`xconsoler-<display>.sock`)
//! so `Super+Space` launcher latency and `Ctrl+K` voice sessions never interfere.

use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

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

/// Guard holding a bound Unix socket and removing it on drop.
pub struct VoiceIpcServer {
    listener: UnixListener,
    path: PathBuf,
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
        let _ = std::fs::remove_file(&self.path);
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
            let mut reader = BufReader::new(stream);
            let mut reply = String::new();
            let _ = reader.read_line(&mut reply);
            Ok(Some(reply.trim().to_string()))
        }
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::ConnectionReset
            ) =>
        {
            if path.exists() {
                let _ = std::fs::remove_file(path);
            }
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

/// Binds a non-blocking single-instance voice IPC server socket (`0600`).
pub fn bind_server(path: PathBuf) -> io::Result<VoiceIpcServer> {
    if path.exists() {
        let _ = std::fs::remove_file(&path);
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let listener = UnixListener::bind(&path)?;
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    listener.set_nonblocking(true)?;
    Ok(VoiceIpcServer { listener, path })
}

/// Reads one command line from an accepted peer and returns `(stream, command)`.
pub fn read_request(stream: UnixStream) -> Option<(UnixStream, VoiceIpcCommand)> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader.read_line(&mut line).ok()?;
    if n == 0 {
        return None;
    }
    let cmd = VoiceIpcCommand::parse(&line)?;
    Some((reader.into_inner(), cmd))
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
}
