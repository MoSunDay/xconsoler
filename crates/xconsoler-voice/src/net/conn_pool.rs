//! Lightweight zero-dependency HTTP/1.1 keep-alive `TcpStream` pool for
//! `http://` LAN ASR/TTS endpoints (eliminates repeated TCP handshakes).

use std::io;
use std::net::TcpStream;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_POOLED_CONNS: usize = 8;
const IDLE_TTL: Duration = Duration::from_secs(30);

struct PooledConn {
    host: String,
    port: u16,
    stream: TcpStream,
    parked_at: Instant,
}

fn pool() -> &'static Mutex<Vec<PooledConn>> {
    static POOL: OnceLock<Mutex<Vec<PooledConn>>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(Vec::new()))
}

/// Checks whether a parked idle socket is still alive and has zero unexpected
/// unread bytes waiting on the wire.
fn is_idle_socket_clean(stream: &TcpStream) -> bool {
    if stream.set_nonblocking(true).is_err() {
        return false;
    }
    let mut byte = [0u8; 1];
    let alive = matches!(
        stream.peek(&mut byte),
        Err(err) if err.kind() == io::ErrorKind::WouldBlock
    );
    if !alive {
        return false;
    }
    stream.set_nonblocking(false).is_ok()
}

/// Borrows a live, clean idle keep-alive TCP connection for `(host, port)`.
pub(super) fn take_conn(host: &str, port: u16) -> Option<TcpStream> {
    let mut guard = pool().lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|c| c.parked_at.elapsed() < IDLE_TTL);
    while let Some(idx) = guard
        .iter()
        .rposition(|c| c.port == port && c.host.eq_ignore_ascii_case(host))
    {
        let conn = guard.swap_remove(idx);
        if is_idle_socket_clean(&conn.stream) {
            return Some(conn.stream);
        }
    }
    None
}

/// Returns a clean, reusable HTTP/1.1 keep-alive connection to the pool.
pub(super) fn put_conn(host: &str, port: u16, stream: TcpStream) {
    let mut guard = pool().lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|c| c.parked_at.elapsed() < IDLE_TTL);
    if guard.len() >= MAX_POOLED_CONNS {
        guard.remove(0);
    }
    guard.push(PooledConn {
        host: host.to_string(),
        port,
        stream,
        parked_at: Instant::now(),
    });
}
