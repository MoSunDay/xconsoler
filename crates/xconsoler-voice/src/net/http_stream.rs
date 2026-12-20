//! Low-level TCP socket exchange with ≤200 ms cancellation polling for [`super::http`].

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use super::http::{parse_response, Response, Url};

/// Longest single read wait so `should_stop` fires promptly on stalled servers.
const READ_POLL: Duration = Duration::from_millis(200);

fn deadline_after(timeout_ms: u64) -> Instant {
    Instant::now() + Duration::from_millis(timeout_ms.max(1))
}

fn budget_left(deadline: Instant, timeout_ms: u64) -> Result<Duration, String> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(timed_out(timeout_ms));
    }
    Ok(remaining)
}

fn read_wait(deadline: Instant, timeout_ms: u64) -> Result<Duration, String> {
    Ok(budget_left(deadline, timeout_ms)?.min(READ_POLL))
}

fn timed_out(timeout_ms: u64) -> String {
    format!("http recv: timed out after {timeout_ms} ms")
}

fn is_would_block(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

/// Connects, writes `request`, and reads until a complete response parses or
/// `should_stop` / `timeout_ms` triggers.
pub(super) fn exchange_until(
    url: &Url,
    request: &[u8],
    timeout_ms: u64,
    should_stop: &mut dyn FnMut() -> bool,
) -> Result<Response, String> {
    let deadline = deadline_after(timeout_ms);
    if should_stop() {
        return Err("http recv: stopped".to_string());
    }
    let addr = (url.host.as_str(), url.port)
        .to_socket_addrs()
        .map_err(|err| format!("http dns {}: {err}", url.host))?
        .next()
        .ok_or_else(|| format!("http host {} resolved to nothing", url.host))?;
    let timeout = budget_left(deadline, timeout_ms)?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .map_err(|err| format!("http connect {addr}: {err}"))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|err| format!("http socket: {err}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|err| format!("http socket: {err}"))?;
    stream
        .write_all(request)
        .map_err(|err| format!("http send: {err}"))?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if let Ok(response) = parse_response(&raw) {
            return Ok(response);
        }
        if should_stop() {
            return Err("http recv: stopped".to_string());
        }
        let wait = read_wait(deadline, timeout_ms)?;
        stream
            .set_read_timeout(Some(wait))
            .map_err(|err| format!("http socket: {err}"))?;
        match stream.read(&mut chunk) {
            Ok(0) => return parse_response(&raw),
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) if is_would_block(&err) => {
                if Instant::now() >= deadline {
                    return Err(timed_out(timeout_ms));
                }
                continue;
            }
            Err(err) => return Err(format!("http recv: {err}")),
        }
    }
}
