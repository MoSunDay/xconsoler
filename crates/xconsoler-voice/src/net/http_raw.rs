//! Binary-safe, cancellable O(N) HTTP/HTTPS POST client for audio payloads
//! (e.g. OpenAI-compatible `/v1/audio/speech` returning WAV or raw PCM).

use std::cell::RefCell;
use std::io::Read;
use std::net::TcpStream;
use std::time::{Duration, Instant};

use super::chunked::{feed_chunked_counted, new_chunked_decoder};
use super::conn_pool;
use super::http::{
    build_request_bytes_with_conn, find_subslice, parse_content_length_header, validate_headers,
    Post, Url,
};
use super::http_stream::{self, update_connection_tokens, write_all_until};
use super::https;

const READ_POLL: Duration = Duration::from_millis(200);
const READ_BUF_BYTES: usize = 131_072;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
const MAX_EAGER_ALLOC: usize = 256 * 1024;

thread_local! {
    /// Reusable 128 KiB socket read scratch buffer: eliminates per-request
    /// glibc `mmap`/`munmap` + 32 kernel minor page faults.
    static RAW_READ_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

fn with_read_buf<T>(f: impl FnOnce(&mut [u8]) -> T) -> T {
    RAW_READ_BUF.with(|cell| {
        if let Ok(mut buf) = cell.try_borrow_mut() {
            if buf.len() != READ_BUF_BYTES {
                buf.resize(READ_BUF_BYTES, 0);
            }
            f(&mut buf)
        } else {
            let mut fallback = vec![0u8; READ_BUF_BYTES];
            f(&mut fallback)
        }
    })
}

#[inline]
fn set_read_timeout_cached(
    stream: &TcpStream,
    wait: Duration,
    last_ms: &mut u64,
) -> Result<(), String> {
    let ms = wait.as_millis().max(1) as u64;
    if *last_ms != ms {
        stream
            .set_read_timeout(Some(wait))
            .map_err(|err| format!("http socket: {err}"))?;
        *last_ms = ms;
    }
    Ok(())
}

/// Binary HTTP response preserving exact payload bytes and `Content-Type`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawResponse {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
}

/// Sends `req` and returns exact raw response bytes, polling `should_stop` every ≤200 ms.
pub fn post_raw_until(
    req: &Post,
    should_stop: &mut dyn FnMut() -> bool,
) -> Result<RawResponse, String> {
    if should_stop() {
        return Err("http recv: stopped".to_string());
    }
    validate_headers(Some(&req.content_type), &req.headers)?;
    if req.url.https {
        let mut raw_body = Vec::new();
        let mut overflow = false;
        let (status, header_ct) = https::post_stream_raw_until(
            req,
            &mut |chunk| {
                if raw_body.len().saturating_add(chunk.len()) > MAX_BODY_BYTES {
                    overflow = true;
                    return false;
                }
                raw_body.extend_from_slice(chunk);
                true
            },
            should_stop,
        )?;
        if overflow {
            return Err("http recv: binary response exceeded 32 MiB cap".to_string());
        }
        if should_stop() {
            return Err("http recv: stopped".to_string());
        }
        let ct = if header_ct.is_empty() {
            infer_content_type(&raw_body)
        } else {
            header_ct
        };
        return Ok(RawResponse {
            status,
            content_type: ct,
            body: raw_body,
        });
    }
    let request = build_request_bytes_with_conn(
        &req.url,
        &req.content_type,
        &req.headers,
        &req.body,
        "keep-alive",
    );
    exchange_raw_until(&req.url, &request, req.timeout_ms, should_stop)
}

fn exchange_raw_until(
    url: &Url,
    request: &[u8],
    timeout_ms: u64,
    should_stop: &mut dyn FnMut() -> bool,
) -> Result<RawResponse, String> {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1));
    if let Some(pooled) = conn_pool::take_conn(&url.host, url.port) {
        match exchange_on_stream(url, pooled, request, deadline, timeout_ms, true, should_stop) {
            Ok(resp) => return Ok(resp),
            Err(ExchangeErr::StaleRetry) => {}
            Err(ExchangeErr::Fatal(e)) => return Err(e),
        }
    }
    let stream = http_stream::connect_any(url, deadline, timeout_ms, should_stop)?;
    match exchange_on_stream(url, stream, request, deadline, timeout_ms, false, should_stop) {
        Ok(resp) => Ok(resp),
        Err(ExchangeErr::StaleRetry) => Err("http recv: closed before headers".to_string()),
        Err(ExchangeErr::Fatal(e)) => Err(e),
    }
}

enum ExchangeErr {
    StaleRetry,
    Fatal(String),
}

fn exchange_on_stream(
    url: &Url,
    mut stream: TcpStream,
    request: &[u8],
    deadline: Instant,
    timeout_ms: u64,
    is_pooled: bool,
    should_stop: &mut dyn FnMut() -> bool,
) -> Result<RawResponse, ExchangeErr> {
    let timeout = budget_left(deadline, timeout_ms).map_err(ExchangeErr::Fatal)?;
    let _ = stream.set_nodelay(true);
    let mut last_read_ms = 0u64;
    set_read_timeout_cached(&stream, timeout.min(READ_POLL), &mut last_read_ms)
        .map_err(ExchangeErr::Fatal)?;
    if let Err(err) = write_all_until(&mut stream, request, deadline, timeout_ms, should_stop) {
        if should_stop() {
            return Err(ExchangeErr::Fatal("http recv: stopped".to_string()));
        }
        if is_pooled && err.kind() != std::io::ErrorKind::TimedOut {
            return Err(ExchangeErr::StaleRetry);
        }
        return Err(ExchangeErr::Fatal(format!("http send: {err}")));
    }

    with_read_buf(|chunk| {
        // Fast single-packet header parse directly on `chunk[..n]` without
        // allocating or copying into `raw` when `\r\n\r\n` arrives in read #1.
        let mut raw: Vec<u8> = Vec::new();
        let mut first_pkt_len = 0usize;
        let (status, content_type, content_length, chunked, keep_alive, header_end) = loop {
            if raw.is_empty() && first_pkt_len > 0 {
                if let Some(parsed) =
                    parse_non_interim_headers(&chunk[..first_pkt_len]).map_err(ExchangeErr::Fatal)?
                {
                    break parsed;
                }
                raw.reserve(first_pkt_len.max(4096));
                raw.extend_from_slice(&chunk[..first_pkt_len]);
                first_pkt_len = 0;
            } else if !raw.is_empty() {
                if let Some(parsed) =
                    parse_non_interim_headers(&raw).map_err(ExchangeErr::Fatal)?
                {
                    break parsed;
                }
            }
            if raw.len() > MAX_HEADER_BYTES {
                return Err(ExchangeErr::Fatal(
                    "http recv: response headers too large".to_string(),
                ));
            }
            if should_stop() {
                return Err(ExchangeErr::Fatal("http recv: stopped".to_string()));
            }
            let wait = budget_left(deadline, timeout_ms)
                .map_err(ExchangeErr::Fatal)?
                .min(READ_POLL);
            set_read_timeout_cached(&stream, wait, &mut last_read_ms)
                .map_err(ExchangeErr::Fatal)?;
            match stream.read(chunk) {
                Ok(0) => {
                    if is_pooled && raw.is_empty() && first_pkt_len == 0 {
                        return Err(ExchangeErr::StaleRetry);
                    }
                    return Err(ExchangeErr::Fatal(
                        "http recv: closed before headers".to_string(),
                    ));
                }
                Ok(n) => {
                    if raw.is_empty() && first_pkt_len == 0 {
                        first_pkt_len = n;
                    } else {
                        raw.extend_from_slice(&chunk[..n]);
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) if is_would_block(&err) => {
                    if Instant::now() >= deadline {
                        return Err(ExchangeErr::Fatal(timed_out(timeout_ms)));
                    }
                    continue;
                }
                Err(err) => {
                    if is_pooled && raw.is_empty() && first_pkt_len == 0 {
                        return Err(ExchangeErr::StaleRetry);
                    }
                    return Err(ExchangeErr::Fatal(format!("http recv: {err}")));
                }
            }
        };

        // Feed initial tail bytes before reusing `chunk` for subsequent reads.
        let (body, stream_clean) = if chunked {
            let mut dec = new_chunked_decoder();
            let initial_tail = if raw.is_empty() {
                &chunk[header_end..first_pkt_len]
            } else {
                &raw[header_end..]
            };
            let mut out = Vec::with_capacity(initial_tail.len().max(65_536));
            let (done, used) =
                feed_chunked_counted(&mut dec, initial_tail, &mut out, MAX_BODY_BYTES)
                    .map_err(ExchangeErr::Fatal)?;
            if done {
                (out, used == initial_tail.len())
            } else {
                read_chunked_body_rest(
                    &mut stream,
                    &mut dec,
                    out,
                    chunk,
                    deadline,
                    timeout_ms,
                    &mut last_read_ms,
                    should_stop,
                )
                .map_err(ExchangeErr::Fatal)?
            }
        } else if let Some(len) = content_length {
            if len > MAX_BODY_BYTES {
                return Err(ExchangeErr::Fatal(
                    "http recv: binary response exceeded 32 MiB cap".to_string(),
                ));
            }
            let initial_tail = if raw.is_empty() {
                &chunk[header_end..first_pkt_len]
            } else {
                &raw[header_end..]
            };
            let clean = initial_tail.len() <= len;
            let mut out = Vec::with_capacity(len.min(MAX_EAGER_ALLOC));
            let take_init = initial_tail.len().min(len);
            out.extend_from_slice(&initial_tail[..take_init]);
            let data = read_fixed_body_rest(
                &mut stream,
                out,
                len,
                chunk,
                deadline,
                timeout_ms,
                &mut last_read_ms,
                should_stop,
            )
            .map_err(ExchangeErr::Fatal)?;
            (data, clean)
        } else if matches!(status, 204 | 304) {
            let tail_empty = if raw.is_empty() {
                header_end >= first_pkt_len
            } else {
                header_end >= raw.len()
            };
            (Vec::new(), tail_empty)
        } else {
            let initial_tail = if raw.is_empty() {
                &chunk[header_end..first_pkt_len]
            } else {
                &raw[header_end..]
            };
            let out = initial_tail.to_vec();
            let data = read_eof_body_rest(
                &mut stream,
                out,
                chunk,
                deadline,
                timeout_ms,
                &mut last_read_ms,
                should_stop,
            )
            .map_err(ExchangeErr::Fatal)?;
            (data, false)
        };

        if keep_alive
            && stream_clean
            && (chunked || content_length.is_some() || matches!(status, 204 | 304))
        {
            conn_pool::put_conn(&url.host, url.port, stream);
        }

        Ok(RawResponse {
            status,
            content_type,
            body,
        })
    })
}

#[allow(clippy::too_many_arguments)]
fn read_chunked_body_rest(
    stream: &mut TcpStream,
    dec: &mut super::chunked::ChunkedDecoder,
    mut out: Vec<u8>,
    chunk: &mut [u8],
    deadline: Instant,
    timeout_ms: u64,
    last_read_ms: &mut u64,
    should_stop: &mut dyn FnMut() -> bool,
) -> Result<(Vec<u8>, bool), String> {
    loop {
        if should_stop() {
            return Err("http recv: stopped".to_string());
        }
        let wait = budget_left(deadline, timeout_ms)?.min(READ_POLL);
        set_read_timeout_cached(stream, wait, last_read_ms)?;
        match stream.read(chunk) {
            Ok(0) => {
                return Err(format!(
                    "http recv: closed mid-chunked-body ({} bytes)",
                    out.len()
                ));
            }
            Ok(n) => {
                let (d, u) = feed_chunked_counted(dec, &chunk[..n], &mut out, MAX_BODY_BYTES)?;
                if d {
                    return Ok((out, u == n));
                }
            }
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

#[allow(clippy::too_many_arguments)]
fn read_fixed_body_rest(
    stream: &mut TcpStream,
    mut out: Vec<u8>,
    len: usize,
    chunk: &mut [u8],
    deadline: Instant,
    timeout_ms: u64,
    last_read_ms: &mut u64,
    should_stop: &mut dyn FnMut() -> bool,
) -> Result<Vec<u8>, String> {
    while out.len() < len {
        if should_stop() {
            return Err("http recv: stopped".to_string());
        }
        let wait = budget_left(deadline, timeout_ms)?.min(READ_POLL);
        set_read_timeout_cached(stream, wait, last_read_ms)?;
        let need = (len - out.len()).min(chunk.len());
        match stream.read(&mut chunk[..need]) {
            Ok(0) => {
                return Err(format!(
                    "http recv: closed before content-length ({} of {len})",
                    out.len()
                ));
            }
            Ok(n) => out.extend_from_slice(&chunk[..n]),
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
    Ok(out)
}

fn read_eof_body_rest(
    stream: &mut TcpStream,
    mut out: Vec<u8>,
    chunk: &mut [u8],
    deadline: Instant,
    timeout_ms: u64,
    last_read_ms: &mut u64,
    should_stop: &mut dyn FnMut() -> bool,
) -> Result<Vec<u8>, String> {
    if out.len() > MAX_BODY_BYTES {
        return Err("http recv: binary response exceeded 32 MiB cap".to_string());
    }
    loop {
        if should_stop() {
            return Err("http recv: stopped".to_string());
        }
        let wait = budget_left(deadline, timeout_ms)?.min(READ_POLL);
        set_read_timeout_cached(stream, wait, last_read_ms)?;
        match stream.read(chunk) {
            Ok(0) => return Ok(out),
            Ok(n) => {
                if out.len().saturating_add(n) > MAX_BODY_BYTES {
                    return Err("http recv: binary response exceeded 32 MiB cap".to_string());
                }
                out.extend_from_slice(&chunk[..n]);
            }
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

type ParsedHeaders = (u16, String, Option<usize>, bool, bool, usize);

fn parse_non_interim_headers(raw: &[u8]) -> Result<Option<ParsedHeaders>, String> {
    let mut offset = 0usize;
    loop {
        let Some(rel_end) = find_subslice(&raw[offset..], b"\r\n\r\n") else {
            return Ok(None);
        };
        let head = std::str::from_utf8(&raw[offset..offset + rel_end])
            .map_err(|_| "response headers not UTF-8".to_string())?;
        let (status, content_type, content_length, chunked, keep_alive) = parse_head(head)?;
        offset += rel_end + 4;
        if (100..200).contains(&status) {
            continue;
        }
        return Ok(Some((
            status,
            content_type,
            content_length,
            chunked,
            keep_alive,
            offset,
        )));
    }
}

fn parse_head(head: &str) -> Result<(u16, String, Option<usize>, bool, bool), String> {
    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or("empty response")?;
    let status = status_line
        .split_ascii_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| format!("bad status line {status_line:?}"))?;
    let default_keep_alive = status_line.starts_with("HTTP/1.1");
    let mut content_length = None;
    let mut chunked = false;
    let mut content_type = String::new();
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
        } else if name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked") {
            chunked = true;
        } else if name == "content-type" {
            content_type = value.to_string();
        } else if name == "connection" {
            update_connection_tokens(value, &mut saw_close, &mut saw_keep_alive);
        }
    }
    let keep_alive = !saw_close && (default_keep_alive || saw_keep_alive);
    Ok((status, content_type, content_length, chunked, keep_alive))
}

fn infer_content_type(body: &[u8]) -> String {
    if body.len() >= 12 && &body[0..4] == b"RIFF" && &body[8..12] == b"WAVE" {
        "audio/wav".to_string()
    } else if body.first().copied() == Some(b'{') {
        let sample = &body[..body.len().min(256)];
        let mut end = sample.len();
        while end > 0 && (sample[end - 1] & 0xC0) == 0x80 && end > sample.len().saturating_sub(4) {
            end -= 1;
        }
        if end > 0 && sample[end - 1] >= 0xC0 {
            end -= 1;
        }
        if std::str::from_utf8(&sample[..end]).is_ok_and(|p| p.contains(':') && p.contains('"')) {
            "application/json".to_string()
        } else {
            "application/octet-stream".to_string()
        }
    } else {
        "application/octet-stream".to_string()
    }
}

fn budget_left(deadline: Instant, timeout_ms: u64) -> Result<Duration, String> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(timed_out(timeout_ms));
    }
    Ok(remaining)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::http::parse_url;
    use std::io::Write;
    use std::net::TcpListener;

    #[test]
    fn preserves_non_utf8_binary_wav_and_content_type() {
        let payload: Vec<u8> = vec![
            b'R', b'I', b'F', b'F', 0xFF, 0xFE, 0x00, 0x80, b'W', b'A', b'V', b'E', 0x81, 0xFF,
        ];
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let expected = payload.clone();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut sink = [0u8; 512];
            let _ = stream.read(&mut sink);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                expected.len()
            );
            stream.write_all(head.as_bytes()).expect("head");
            stream.write_all(&expected).expect("body");
        });
        let req = Post {
            url: parse_url(&format!("http://{addr}/v1/audio/speech")).expect("url"),
            content_type: "application/json".to_string(),
            headers: Vec::new(),
            body: b"{}".to_vec(),
            timeout_ms: 3_000,
        };
        let resp = post_raw_until(&req, &mut || false).expect("raw post");
        assert_eq!(resp.status, 200);
        assert_eq!(resp.content_type, "audio/wav");
        assert_eq!(resp.body, payload);
        server.join().expect("server");
    }

    #[test]
    fn handles_204_no_content_without_hanging_on_eof() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut sink = [0u8; 512];
            let _ = stream.read(&mut sink);
            stream
                .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
                .expect("204");
            // Keep socket open briefly to ensure client doesn't block waiting for EOF.
            std::thread::sleep(Duration::from_millis(300));
        });
        let req = Post {
            url: parse_url(&format!("http://{addr}/v1/empty")).expect("url"),
            content_type: "application/json".to_string(),
            headers: Vec::new(),
            body: b"{}".to_vec(),
            timeout_ms: 2_000,
        };
        let t0 = Instant::now();
        let resp = post_raw_until(&req, &mut || false).expect("204 post");
        assert_eq!(resp.status, 204);
        assert!(resp.body.is_empty());
        assert!(t0.elapsed() < Duration::from_millis(250));
        server.join().expect("server");
    }
}
