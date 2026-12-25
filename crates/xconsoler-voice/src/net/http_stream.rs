//! Low-level O(N) TCP socket exchange with keep-alive pooling and ≤200 ms
//! cancellation polling for [`super::http`].

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use super::chunked::{feed_chunked_counted, new_chunked_decoder};
use super::conn_pool;
use super::http::{find_subslice, parse_content_length_header, Response, Url};

/// Longest single read/write wait so `should_stop` fires promptly on stalled servers.
const READ_POLL: Duration = Duration::from_millis(200);
const READ_BUF_BYTES: usize = 32_768;
const WRITE_CHUNK_BYTES: usize = 32_768;
const MAX_HEADER_BYTES: usize = 64 * 1024;
/// Hard cap on buffered text HTTP response bytes (16 MiB).
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Cap eager `Vec::with_capacity` pre-allocation so forged headers cannot trigger OOM.
const MAX_EAGER_ALLOC: usize = 256 * 1024;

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

/// Writes `request` in bounded chunks while polling `should_stop` every ≤200 ms.
pub(super) fn write_all_until(
    stream: &mut TcpStream,
    request: &[u8],
    deadline: Instant,
    timeout_ms: u64,
    should_stop: &mut dyn FnMut() -> bool,
) -> Result<(), std::io::Error> {
    let mut off = 0usize;
    while off < request.len() {
        if should_stop() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "http send: stopped",
            ));
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("http send: timed out after {timeout_ms} ms"),
            ));
        }
        stream.set_write_timeout(Some(rem.min(READ_POLL)))?;
        let end = (off + WRITE_CHUNK_BYTES).min(request.len());
        match stream.write(&request[off..end]) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "http send: connection closed",
                ));
            }
            Ok(n) => off += n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) if is_would_block(&err) => {
                if Instant::now() >= deadline {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!("http send: timed out after {timeout_ms} ms"),
                    ));
                }
                continue;
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Parses HTTP/1.1 `Connection` header tokens safely (comma-separated,
/// `close` always takes precedence over `keep-alive`).
pub(super) fn update_connection_tokens(value: &str, saw_close: &mut bool, saw_keep_alive: &mut bool) {
    for tok in value.split(',') {
        let t = tok.trim();
        if t.eq_ignore_ascii_case("close") {
            *saw_close = true;
        } else if t.eq_ignore_ascii_case("keep-alive") {
            *saw_keep_alive = true;
        }
    }
}

/// Connects to `addr` non-blockingly on Linux while polling `should_stop` every ≤200 ms.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
fn connect_addr_cancellable(
    addr: &std::net::SocketAddr,
    addr_deadline: Instant,
    timeout_ms: u64,
    should_stop: &mut dyn FnMut() -> bool,
) -> Result<TcpStream, String> {
    use std::net::SocketAddr;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    const AF_INET: std::os::raw::c_int = 2;
    const AF_INET6: std::os::raw::c_int = 10;
    const SOCK_STREAM: std::os::raw::c_int = 1;
    const SOCK_NONBLOCK: std::os::raw::c_int = 0o4000;
    const SOCK_CLOEXEC: std::os::raw::c_int = 0o2_000_000;
    const EINPROGRESS: i32 = 115;
    const SOL_SOCKET: std::os::raw::c_int = 1;
    const SO_ERROR: std::os::raw::c_int = 4;
    const POLLOUT: i16 = 0x0004;

    #[repr(C)]
    struct SockAddrIn {
        sin_family: u16,
        sin_port: u16,
        sin_addr: [u8; 4],
        sin_zero: [u8; 8],
    }

    #[repr(C)]
    struct SockAddrIn6 {
        sin6_family: u16,
        sin6_port: u16,
        sin6_flowinfo: u32,
        sin6_addr: [u8; 16],
        sin6_scope_id: u32,
    }

    #[repr(C)]
    struct PollFd {
        fd: std::os::raw::c_int,
        events: i16,
        revents: i16,
    }

    extern "C" {
        fn socket(
            domain: std::os::raw::c_int,
            ty: std::os::raw::c_int,
            protocol: std::os::raw::c_int,
        ) -> std::os::raw::c_int;
        fn connect(
            sockfd: std::os::raw::c_int,
            addr: *const u8,
            addrlen: u32,
        ) -> std::os::raw::c_int;
        fn poll(
            fds: *mut PollFd,
            nfds: std::os::raw::c_ulong,
            timeout: std::os::raw::c_int,
        ) -> std::os::raw::c_int;
        fn getsockopt(
            sockfd: std::os::raw::c_int,
            level: std::os::raw::c_int,
            optname: std::os::raw::c_int,
            optval: *mut std::os::raw::c_int,
            optlen: *mut u32,
        ) -> std::os::raw::c_int;
    }

    let domain = match addr {
        SocketAddr::V4(_) => AF_INET,
        SocketAddr::V6(_) => AF_INET6,
    };
    // SAFETY: valid POSIX `socket` parameters; fd immediately wrapped in `OwnedFd`.
    let raw_fd = unsafe { socket(domain, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0) };
    if raw_fd < 0 {
        return Err(format!(
            "http connect {addr}: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: `raw_fd` is a newly created valid file descriptor owned exclusively here.
    let owned = unsafe { OwnedFd::from_raw_fd(raw_fd) };

    let rc = match addr {
        SocketAddr::V4(v4) => {
            let sa = SockAddrIn {
                sin_family: AF_INET as u16,
                sin_port: v4.port().to_be(),
                sin_addr: v4.ip().octets(),
                sin_zero: [0; 8],
            };
            // SAFETY: `sa` matches Linux `struct sockaddr_in` layout and size.
            unsafe {
                connect(
                    owned.as_raw_fd(),
                    (&raw const sa).cast::<u8>(),
                    std::mem::size_of::<SockAddrIn>() as u32,
                )
            }
        }
        SocketAddr::V6(v6) => {
            let sa = SockAddrIn6 {
                sin6_family: AF_INET6 as u16,
                sin6_port: v6.port().to_be(),
                sin6_flowinfo: v6.flowinfo().to_be(),
                sin6_addr: v6.ip().octets(),
                sin6_scope_id: v6.scope_id(),
            };
            // SAFETY: `sa` matches Linux `struct sockaddr_in6` layout and size.
            unsafe {
                connect(
                    owned.as_raw_fd(),
                    (&raw const sa).cast::<u8>(),
                    std::mem::size_of::<SockAddrIn6>() as u32,
                )
            }
        }
    };

    if rc < 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(EINPROGRESS) {
            return Err(format!("http connect {addr}: {err}"));
        }
        loop {
            if should_stop() {
                return Err("http recv: stopped".to_string());
            }
            let rem = addr_deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(timed_out(timeout_ms));
            }
            let wait_ms = rem.min(READ_POLL).as_millis().clamp(1, i32::MAX as u128) as i32;
            let mut pfd = PollFd {
                fd: owned.as_raw_fd(),
                events: POLLOUT,
                revents: 0,
            };
            // SAFETY: `pfd` holds a live open fd and array length is 1.
            let prc = unsafe { poll(&raw mut pfd, 1, wait_ms) };
            if prc < 0 {
                let perr = std::io::Error::last_os_error();
                if perr.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(format!("http connect {addr}: {perr}"));
            }
            if prc == 0 {
                continue;
            }
            let mut so_err: std::os::raw::c_int = 0;
            let mut len = std::mem::size_of::<std::os::raw::c_int>() as u32;
            // SAFETY: valid pointers to `so_err` and `len`.
            let grc = unsafe {
                getsockopt(
                    owned.as_raw_fd(),
                    SOL_SOCKET,
                    SO_ERROR,
                    &raw mut so_err,
                    &raw mut len,
                )
            };
            if grc < 0 {
                return Err(format!(
                    "http connect {addr}: {}",
                    std::io::Error::last_os_error()
                ));
            }
            if so_err != 0 {
                return Err(format!(
                    "http connect {addr}: {}",
                    std::io::Error::from_raw_os_error(so_err)
                ));
            }
            break;
        }
    }

    let stream = TcpStream::from(owned);
    stream
        .set_nonblocking(false)
        .map_err(|err| format!("http socket: {err}"))?;
    Ok(stream)
}

#[cfg(not(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64"))))]
fn connect_addr_cancellable(
    addr: &std::net::SocketAddr,
    addr_deadline: Instant,
    timeout_ms: u64,
    should_stop: &mut dyn FnMut() -> bool,
) -> Result<TcpStream, String> {
    if should_stop() {
        return Err("http recv: stopped".to_string());
    }
    let rem = addr_deadline.saturating_duration_since(Instant::now());
    if rem.is_zero() {
        return Err(timed_out(timeout_ms));
    }
    TcpStream::connect_timeout(addr, rem).map_err(|err| format!("http connect {addr}: {err}"))
}

/// Connects to the first reachable resolved address for `url` within `deadline`,
/// splitting the timeout fairly across addresses and polling `should_stop` every ≤200 ms.
pub(super) fn connect_any(
    url: &Url,
    deadline: Instant,
    timeout_ms: u64,
    should_stop: &mut dyn FnMut() -> bool,
) -> Result<TcpStream, String> {
    if let Ok(ip) = url.host.parse::<std::net::IpAddr>() {
        if should_stop() {
            return Err("http recv: stopped".to_string());
        }
        let _ = budget_left(deadline, timeout_ms)?;
        let addr = std::net::SocketAddr::new(ip, url.port);
        return connect_addr_cancellable(&addr, deadline, timeout_ms, should_stop);
    }
    let addrs: Vec<_> = (url.host.as_str(), url.port)
        .to_socket_addrs()
        .map_err(|err| format!("http dns {}: {err}", url.host))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("http host {} resolved to nothing", url.host));
    }
    let total = addrs.len();
    let mut last_err = None;
    for (idx, addr) in addrs.iter().enumerate() {
        if should_stop() {
            return Err("http recv: stopped".to_string());
        }
        let rem = budget_left(deadline, timeout_ms)?;
        let left_addrs = (total - idx) as u32;
        let share = if left_addrs > 1 {
            (rem / left_addrs).max(READ_POLL).min(rem)
        } else {
            rem
        };
        let addr_deadline = Instant::now() + share;
        match connect_addr_cancellable(addr, addr_deadline, timeout_ms, should_stop) {
            Ok(stream) => return Ok(stream),
            Err(err) if should_stop() => return Err(err),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| format!("http connect {} failed", url.host)))
}

enum StreamErr {
    StaleRetry,
    Fatal(String),
}

/// Connects (reusing a pooled keep-alive socket when `allow_pool` is true),
/// writes `request`, and reads incrementally in O(N) until complete or cancelled.
pub(super) fn exchange_until(
    url: &Url,
    request: &[u8],
    timeout_ms: u64,
    allow_pool: bool,
    should_stop: &mut dyn FnMut() -> bool,
) -> Result<Response, String> {
    let deadline = deadline_after(timeout_ms);
    if should_stop() {
        return Err("http recv: stopped".to_string());
    }
    if allow_pool {
        if let Some(pooled) = conn_pool::take_conn(&url.host, url.port) {
            match exchange_on_stream(
                url,
                pooled,
                request,
                deadline,
                timeout_ms,
                true,
                true,
                should_stop,
            ) {
                Ok(resp) => return Ok(resp),
                Err(StreamErr::StaleRetry) => {}
                Err(StreamErr::Fatal(e)) => return Err(e),
            }
        }
    }
    let stream = connect_any(url, deadline, timeout_ms, should_stop)?;
    match exchange_on_stream(
        url,
        stream,
        request,
        deadline,
        timeout_ms,
        false,
        allow_pool,
        should_stop,
    ) {
        Ok(resp) => Ok(resp),
        Err(StreamErr::StaleRetry) => Err("response headers incomplete".to_string()),
        Err(StreamErr::Fatal(e)) => Err(e),
    }
}

#[allow(clippy::too_many_arguments)]
fn exchange_on_stream(
    url: &Url,
    mut stream: TcpStream,
    request: &[u8],
    deadline: Instant,
    timeout_ms: u64,
    is_pooled: bool,
    allow_pool: bool,
    should_stop: &mut dyn FnMut() -> bool,
) -> Result<Response, StreamErr> {
    let timeout = budget_left(deadline, timeout_ms).map_err(StreamErr::Fatal)?;
    let _ = stream.set_nodelay(true);
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|err| StreamErr::Fatal(format!("http socket: {err}")))?;
    if let Err(err) = write_all_until(&mut stream, request, deadline, timeout_ms, should_stop) {
        if should_stop() {
            return Err(StreamErr::Fatal("http recv: stopped".to_string()));
        }
        if is_pooled && err.kind() != std::io::ErrorKind::TimedOut {
            return Err(StreamErr::StaleRetry);
        }
        return Err(StreamErr::Fatal(format!("http send: {err}")));
    }

    let mut raw = Vec::with_capacity(2048);
    let mut chunk = vec![0u8; READ_BUF_BYTES];
    let (status, content_length, chunked, keep_alive, header_end) = loop {
        if let Some(parsed) = parse_non_interim(&raw).map_err(StreamErr::Fatal)? {
            break parsed;
        }
        if raw.len() > MAX_HEADER_BYTES {
            return Err(StreamErr::Fatal(
                "http recv: response headers too large".to_string(),
            ));
        }
        if should_stop() {
            return Err(StreamErr::Fatal("http recv: stopped".to_string()));
        }
        let wait = read_wait(deadline, timeout_ms).map_err(StreamErr::Fatal)?;
        stream
            .set_read_timeout(Some(wait))
            .map_err(|err| StreamErr::Fatal(format!("http socket: {err}")))?;
        match stream.read(&mut chunk) {
            Ok(0) => {
                if is_pooled && raw.is_empty() {
                    return Err(StreamErr::StaleRetry);
                }
                return Err(StreamErr::Fatal("response headers incomplete".to_string()));
            }
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) if is_would_block(&err) => {
                if Instant::now() >= deadline {
                    return Err(StreamErr::Fatal(timed_out(timeout_ms)));
                }
                continue;
            }
            Err(err) => {
                if is_pooled && raw.is_empty() {
                    return Err(StreamErr::StaleRetry);
                }
                return Err(StreamErr::Fatal(format!("http recv: {err}")));
            }
        }
    };

    let tail = &raw[header_end..];
    let (body_bytes, stream_clean) = if chunked {
        let mut dec = new_chunked_decoder();
        let mut out = Vec::with_capacity(tail.len().max(1024));
        let (done, used) = feed_chunked_counted(&mut dec, tail, &mut out, MAX_RESPONSE_BYTES)
            .map_err(StreamErr::Fatal)?;
        let clean = if done {
            used == tail.len()
        } else {
            loop {
                if should_stop() {
                    return Err(StreamErr::Fatal("http recv: stopped".to_string()));
                }
                let wait = read_wait(deadline, timeout_ms).map_err(StreamErr::Fatal)?;
                stream
                    .set_read_timeout(Some(wait))
                    .map_err(|err| StreamErr::Fatal(format!("http socket: {err}")))?;
                match stream.read(&mut chunk) {
                    Ok(0) => {
                        return Err(StreamErr::Fatal("chunked response incomplete".to_string()))
                    }
                    Ok(n) => {
                        let (d, u) =
                            feed_chunked_counted(&mut dec, &chunk[..n], &mut out, MAX_RESPONSE_BYTES)
                                .map_err(StreamErr::Fatal)?;
                        if d {
                            break u == n;
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(err) if is_would_block(&err) => {
                        if Instant::now() >= deadline {
                            return Err(StreamErr::Fatal(timed_out(timeout_ms)));
                        }
                        continue;
                    }
                    Err(err) => return Err(StreamErr::Fatal(format!("http recv: {err}"))),
                }
            }
        };
        (out, clean)
    } else if let Some(len) = content_length {
        if len > MAX_RESPONSE_BYTES {
            return Err(StreamErr::Fatal(
                "http recv: response exceeded 16 MiB cap".to_string(),
            ));
        }
        let clean = tail.len() <= len;
        let mut out = Vec::with_capacity(len.min(MAX_EAGER_ALLOC));
        out.extend_from_slice(&tail[..tail.len().min(len)]);
        while out.len() < len {
            if should_stop() {
                return Err(StreamErr::Fatal("http recv: stopped".to_string()));
            }
            let wait = read_wait(deadline, timeout_ms).map_err(StreamErr::Fatal)?;
            stream
                .set_read_timeout(Some(wait))
                .map_err(|err| StreamErr::Fatal(format!("http socket: {err}")))?;
            let need = (len - out.len()).min(chunk.len());
            match stream.read(&mut chunk[..need]) {
                Ok(0) => return Err(StreamErr::Fatal("response body incomplete".to_string())),
                Ok(n) => out.extend_from_slice(&chunk[..n]),
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) if is_would_block(&err) => {
                    if Instant::now() >= deadline {
                        return Err(StreamErr::Fatal(timed_out(timeout_ms)));
                    }
                    continue;
                }
                Err(err) => return Err(StreamErr::Fatal(format!("http recv: {err}"))),
            }
        }
        (out, clean)
    } else if matches!(status, 204 | 304) {
        (Vec::new(), tail.is_empty())
    } else {
        let mut out = tail.to_vec();
        loop {
            if out.len() > MAX_RESPONSE_BYTES {
                return Err(StreamErr::Fatal(
                    "http recv: response exceeded 16 MiB cap".to_string(),
                ));
            }
            if should_stop() {
                return Err(StreamErr::Fatal("http recv: stopped".to_string()));
            }
            let wait = read_wait(deadline, timeout_ms).map_err(StreamErr::Fatal)?;
            stream
                .set_read_timeout(Some(wait))
                .map_err(|err| StreamErr::Fatal(format!("http socket: {err}")))?;
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => out.extend_from_slice(&chunk[..n]),
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) if is_would_block(&err) => {
                    if Instant::now() >= deadline {
                        return Err(StreamErr::Fatal(timed_out(timeout_ms)));
                    }
                    continue;
                }
                Err(err) => return Err(StreamErr::Fatal(format!("http recv: {err}"))),
            }
        }
        (out, false)
    };

    if allow_pool
        && keep_alive
        && stream_clean
        && (chunked || content_length.is_some() || matches!(status, 204 | 304))
    {
        conn_pool::put_conn(&url.host, url.port, stream);
    }

    Ok(Response {
        status,
        body: String::from_utf8_lossy(&body_bytes).to_string(),
    })
}

type HeadMeta = (u16, Option<usize>, bool, bool, usize);

fn parse_non_interim(raw: &[u8]) -> Result<Option<HeadMeta>, String> {
    let mut offset = 0usize;
    loop {
        let Some(rel_end) = find_subslice(&raw[offset..], b"\r\n\r\n") else {
            return Ok(None);
        };
        let head = std::str::from_utf8(&raw[offset..offset + rel_end])
            .map_err(|_| "response headers not UTF-8".to_string())?;
        let mut lines = head.split("\r\n");
        let status_line = lines.next().ok_or("empty response")?;
        let status = status_line
            .split_ascii_whitespace()
            .nth(1)
            .and_then(|code| code.parse::<u16>().ok())
            .ok_or_else(|| format!("bad status line {status_line:?}"))?;
        offset += rel_end + 4;
        if (100..200).contains(&status) {
            continue;
        }
        let default_keep_alive = status_line.starts_with("HTTP/1.1");
        let mut content_length = None;
        let mut chunked = false;
        let mut saw_close = false;
        let mut saw_keep_alive = false;
        for line in lines {
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim();
            if name == "content-length" {
                parse_content_length_header(&mut content_length, value)?;
            } else if name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            } else if name == "connection" {
                update_connection_tokens(value, &mut saw_close, &mut saw_keep_alive);
            }
        }
        let keep_alive = !saw_close && (default_keep_alive || saw_keep_alive);
        return Ok(Some((status, content_length, chunked, keep_alive, offset)));
    }
}
