//! Binary-safe, cancellable HTTP/HTTPS POST client for audio payloads
//! (e.g. OpenAI-compatible `/v1/audio/speech` returning WAV or raw PCM).

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use super::http::{build_request_bytes, find_subslice, Post, Url};
use super::https;

const READ_POLL: Duration = Duration::from_millis(200);
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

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
    if req.url.https {
        let mut raw_body = Vec::new();
        let mut overflow = false;
        let resp = https::post_stream_until(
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
        let ct = infer_content_type(&raw_body);
        return Ok(RawResponse {
            status: resp.status,
            content_type: ct,
            body: raw_body,
        });
    }
    let request = build_request_bytes(&req.url, &req.content_type, &req.headers, &req.body);
    exchange_raw_until(&req.url, &request, req.timeout_ms, should_stop)
}

fn exchange_raw_until(
    url: &Url,
    request: &[u8],
    timeout_ms: u64,
    should_stop: &mut dyn FnMut() -> bool,
) -> Result<RawResponse, String> {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1));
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
    let header_end = loop {
        if let Some(idx) = find_subslice(&raw, b"\r\n\r\n") {
            break idx + 4;
        }
        if raw.len() > MAX_HEADER_BYTES {
            return Err("http recv: response headers too large".to_string());
        }
        if should_stop() {
            return Err("http recv: stopped".to_string());
        }
        let wait = budget_left(deadline, timeout_ms)?.min(READ_POLL);
        stream
            .set_read_timeout(Some(wait))
            .map_err(|err| format!("http socket: {err}"))?;
        match stream.read(&mut chunk) {
            Ok(0) => return Err("http recv: closed before headers".to_string()),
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
    };

    let head = std::str::from_utf8(&raw[..header_end - 4])
        .map_err(|_| "response headers not UTF-8".to_string())?;
    let (status, content_type, content_length, chunked) = parse_head(head)?;
    let mut raw_body = raw.split_off(header_end);

    loop {
        if let Some(done) = try_finish_body(&raw_body, content_length, chunked)? {
            return Ok(RawResponse {
                status,
                content_type,
                body: done,
            });
        }
        if raw_body.len() > MAX_BODY_BYTES {
            return Err("http recv: binary response exceeded 32 MiB cap".to_string());
        }
        if should_stop() {
            return Err("http recv: stopped".to_string());
        }
        let wait = budget_left(deadline, timeout_ms)?.min(READ_POLL);
        stream
            .set_read_timeout(Some(wait))
            .map_err(|err| format!("http socket: {err}"))?;
        match stream.read(&mut chunk) {
            Ok(0) => {
                if chunked {
                    return Err(format!(
                        "http recv: closed mid-chunked-body ({} bytes)",
                        raw_body.len()
                    ));
                }
                if let Some(len) = content_length {
                    if raw_body.len() < len {
                        return Err(format!(
                            "http recv: closed before content-length ({} of {len})",
                            raw_body.len()
                        ));
                    }
                    raw_body.truncate(len);
                }
                return Ok(RawResponse {
                    status,
                    content_type,
                    body: raw_body,
                });
            }
            Ok(n) => raw_body.extend_from_slice(&chunk[..n]),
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

fn try_finish_body(
    raw_body: &[u8],
    content_length: Option<usize>,
    chunked: bool,
) -> Result<Option<Vec<u8>>, String> {
    if chunked {
        return decode_chunked_opt(raw_body);
    }
    if let Some(len) = content_length {
        if raw_body.len() >= len {
            return Ok(Some(raw_body[..len].to_vec()));
        }
    }
    Ok(None)
}

fn decode_chunked_opt(bytes: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let mut out = Vec::new();
    let mut rest = bytes;
    loop {
        let Some(line_end) = find_subslice(rest, b"\r\n") else {
            return Ok(None);
        };
        let size_text = std::str::from_utf8(&rest[..line_end])
            .map_err(|_| "http recv: bad chunk size".to_string())?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| format!("http recv: bad chunk size {size_text:?}"))?;
        rest = &rest[line_end + 2..];
        if size == 0 {
            return Ok(Some(out));
        }
        let end = size
            .checked_add(2)
            .ok_or_else(|| "http recv: chunk size overflow".to_string())?;
        if rest.len() < end {
            return Ok(None);
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[end..];
    }
}

fn parse_head(head: &str) -> Result<(u16, String, Option<usize>, bool), String> {
    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or("empty response")?;
    let status = status_line
        .split_ascii_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| format!("bad status line {status_line:?}"))?;
    let mut content_length = None;
    let mut chunked = false;
    let mut content_type = String::new();
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim();
        if name == "content-length" {
            content_length = value.parse::<usize>().ok();
        } else if name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked") {
            chunked = true;
        } else if name == "content-type" {
            content_type = value.to_string();
        }
    }
    Ok((status, content_type, content_length, chunked))
}

fn infer_content_type(body: &[u8]) -> String {
    if body.len() >= 12 && &body[0..4] == b"RIFF" && &body[8..12] == b"WAVE" {
        "audio/wav".to_string()
    } else if body.first().copied() == Some(b'{') {
        "application/json".to_string()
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
}
