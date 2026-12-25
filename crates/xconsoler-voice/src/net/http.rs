//! Minimal HTTP/1.1 client over `std::net` for `http://` endpoints, with
//! `https://` delegated to [`super::https`] (zero external crates, zero `unsafe`).

use std::borrow::Cow;
use std::fmt;

use super::chunked::{feed_chunked, new_chunked_decoder};
use super::http_stream;
use super::https;

/// Parsed `http://` or `https://` URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    pub https: bool,
    pub host: String,
    pub port: u16,
    pub path: String,
}

impl Url {
    pub fn to_url_string(&self) -> String {
        let scheme = if self.https { "https" } else { "http" };
        let default_port = if self.https { 443 } else { 80 };
        let host = if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        if self.port == default_port {
            format!("{scheme}://{host}{}", self.path)
        } else {
            format!("{scheme}://{host}:{}{}", self.port, self.path)
        }
    }
}

/// Parses an `http://` or `https://` URL.
pub fn parse_url(url: &str) -> Result<Url, String> {
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!("invalid whitespace or control char in {url:?}"));
    }
    let (https, default_port, rest) = if let Some(rest) = url.strip_prefix("http://") {
        (false, 80u16, rest)
    } else if let Some(rest) = url.strip_prefix("https://") {
        (true, 443u16, rest)
    } else {
        return Err(format!(
            "http client speaks http:// or https:// only, got {url:?}"
        ));
    };
    let sep = rest.find(['/', '?', '#']);
    let (authority, path) = match sep {
        Some(idx) if rest.as_bytes()[idx] == b'/' => {
            let p = rest[idx..].split('#').next().unwrap_or("/");
            (&rest[..idx], Cow::Borrowed(p))
        }
        Some(idx) if rest.as_bytes()[idx] == b'?' => {
            let q = rest[idx..].split('#').next().unwrap_or("");
            (&rest[..idx], Cow::Owned(format!("/{q}")))
        }
        Some(idx) => (&rest[..idx], Cow::Borrowed("/")),
        None => (rest, Cow::Borrowed("/")),
    };
    let authority = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = bracketed.split_once(']') else {
            return Err(format!("unclosed IPv6 host in {url:?}"));
        };
        let port = if tail.is_empty() {
            default_port
        } else if let Some(p) = tail.strip_prefix(':') {
            p.parse::<u16>()
                .map_err(|_| format!("bad port in {url:?}"))?
        } else {
            return Err(format!("bad authority in {url:?}"));
        };
        (ipv6, port)
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (
                host,
                port.parse::<u16>()
                    .map_err(|_| format!("bad port in {url:?}"))?,
            ),
            None => (authority, default_port),
        }
    };
    if host.is_empty() {
        return Err(format!("missing host in {url:?}"));
    }
    Ok(Url {
        https,
        host: host.to_string(),
        port,
        path: path.into_owned(),
    })
}

/// One POST request (redacts header values and body in `Debug`).
#[derive(Clone, PartialEq, Eq)]
pub struct Post {
    pub url: Url,
    pub content_type: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub timeout_ms: u64,
}

impl fmt::Debug for Post {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Post")
            .field("url", &self.url)
            .field("content_type", &self.content_type)
            .field(
                "headers",
                &self
                    .headers
                    .iter()
                    .map(|(name, _)| name)
                    .collect::<Vec<_>>(),
            )
            .field("body_len", &self.body.len())
            .field("timeout_ms", &self.timeout_ms)
            .finish()
    }
}

/// An HTTP response: status code plus decoded body (UTF-8, lossy).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: String,
}

/// Sends `req` and waits for the full response.
pub fn post(req: &Post) -> Result<Response, String> {
    post_until(req, &mut || false)
}

/// Formats the HTTP/1.1 `Host` header value, bracketing IPv6 literals.
pub(super) fn host_header(url: &Url) -> String {
    let default_port = if url.https { 443 } else { 80 };
    let host = if url.host.contains(':') && !url.host.starts_with('[') {
        format!("[{}]", url.host)
    } else {
        url.host.clone()
    };
    if url.port == default_port {
        host
    } else {
        format!("{host}:{}", url.port)
    }
}

/// Validates that no header name/value or content-type contains CRLF/NUL injection bytes.
pub(super) fn validate_headers(
    content_type: Option<&str>,
    headers: &[(String, String)],
) -> Result<(), String> {
    let has_ctl = |s: &str| s.bytes().any(|b| b == b'\r' || b == b'\n' || b == b'\0');
    if let Some(ct) = content_type {
        if has_ctl(ct) {
            return Err("http invalid control character in Content-Type".to_string());
        }
    }
    for (name, value) in headers {
        if name.trim().is_empty() || has_ctl(name) || name.contains(':') || has_ctl(value) {
            return Err("http invalid control character in request header".to_string());
        }
    }
    Ok(())
}

/// Like [`post`], polling `should_stop` before connect and between ≤200 ms reads.
pub fn post_until(req: &Post, should_stop: &mut dyn FnMut() -> bool) -> Result<Response, String> {
    validate_headers(Some(&req.content_type), &req.headers)?;
    if req.url.https {
        return https::post_until(req, should_stop);
    }
    let request =
        build_request_bytes_with_conn(&req.url, &req.content_type, &req.headers, &req.body, "keep-alive");
    http_stream::exchange_until(&req.url, &request, req.timeout_ms, true, should_stop)
}

/// One GET request with extra headers and no body (e.g. `/v1/models` probe).
/// Uses `Connection: close` so one-shot probes never pin server handlers open.
pub fn get(url: &Url, headers: &[(String, String)], timeout_ms: u64) -> Result<Response, String> {
    validate_headers(None, headers)?;
    if url.https {
        return https::get(url, headers, timeout_ms);
    }
    let host = host_header(url);
    let mut head = format!(
        "GET {} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n",
        url.path
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    http_stream::exchange_until(url, head.as_bytes(), timeout_ms, false, &mut || false)
}

/// Request bytes: `Host`, `Content-Type`, `Content-Length`, `Connection: close`,
/// extra headers, then body. Pure.
pub fn build_request_bytes(
    url: &Url,
    content_type: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Vec<u8> {
    build_request_bytes_with_conn(url, content_type, headers, body, "close")
}

pub(super) fn build_request_bytes_with_conn(
    url: &Url,
    content_type: &str,
    headers: &[(String, String)],
    body: &[u8],
    connection: &str,
) -> Vec<u8> {
    let host = host_header(url);
    let sanitize = |s: &str| s.replace(['\r', '\n', '\0'], "");
    let mut out = format!(
        "POST {} HTTP/1.1\r\nHost: {host}\r\nContent-Type: {}\r\n\
         Content-Length: {}\r\nConnection: {connection}\r\n",
        url.path,
        sanitize(content_type),
        body.len()
    );
    for (name, value) in headers {
        out.push_str(&format!("{}: {}\r\n", sanitize(name), sanitize(value)));
    }
    out.push_str("\r\n");
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

/// Strictly parses an HTTP `Content-Length` header value (ASCII digits only)
/// and rejects conflicting duplicate `Content-Length` headers.
pub(super) fn parse_content_length_header(
    current: &mut Option<usize>,
    value: &str,
) -> Result<(), String> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("bad Content-Length {value:?}"));
    }
    let parsed = value
        .parse::<usize>()
        .map_err(|_| format!("bad Content-Length {value:?}"))?;
    if let Some(prev) = *current {
        if prev != parsed {
            return Err("conflicting Content-Length headers".to_string());
        }
    } else {
        *current = Some(parsed);
    }
    Ok(())
}
/// Parses one complete response (`Content-Length` or chunked). Errors on partial input.
pub fn parse_response(bytes: &[u8]) -> Result<Response, String> {
    parse_response_with_eof(bytes, false)
}

/// Parses an HTTP/1.1 response, skipping `1xx` interim status blocks and
/// accepting EOF-delimited bodies when `eof` is true (e.g. `Connection: close`).
pub(super) fn parse_response_with_eof(bytes: &[u8], eof: bool) -> Result<Response, String> {
    let mut offset = 0usize;
    let (status, content_length, chunked, body_start) = loop {
        let rel_end =
            find_subslice(&bytes[offset..], b"\r\n\r\n").ok_or("response headers incomplete")?;
        let head = std::str::from_utf8(&bytes[offset..offset + rel_end])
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
        let mut content_length = None;
        let mut chunked = false;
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
            }
        }
        break (status, content_length, chunked, offset);
    };
    let raw_body = &bytes[body_start..];
    let body_bytes = if chunked {
        decode_chunked(raw_body)?
    } else if let Some(len) = content_length {
        if raw_body.len() < len {
            return Err("response body incomplete".to_string());
        }
        raw_body[..len].to_vec()
    } else if matches!(status, 204 | 304) {
        Vec::new()
    } else if eof {
        raw_body.to_vec()
    } else {
        return Err("response body incomplete (no length)".to_string());
    };
    Ok(Response {
        status,
        body: String::from_utf8_lossy(&body_bytes).to_string(),
    })
}

fn decode_chunked(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut dec = new_chunked_decoder();
    let mut out = Vec::new();
    let done = feed_chunked(&mut dec, bytes, &mut out, bytes.len().max(16 * 1024 * 1024))?;
    if !done {
        return Err("chunked response incomplete".to_string());
    }
    Ok(out)
}

pub(super) fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_urls_and_chunked_and_fixed_responses() {
        let u = parse_url("http://node02:8000/v1/audio/transcriptions").unwrap();
        assert!(!u.https && u.host == "node02" && u.port == 8000);
        assert_eq!(
            u.to_url_string(),
            "http://node02:8000/v1/audio/transcriptions"
        );
        let s = parse_url("https://api.example.com/v1/models").unwrap();
        assert!(s.https && s.port == 443);

        let resp = parse_response(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n0\r\n\r\n",
        )
        .unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, "ok");

        // Query without slash, IPv6 Host header, 100 Continue, EOF-delimited body, header injection.
        let q = parse_url("http://host:8000?k=v#frag").unwrap();
        assert_eq!(q.host, "host");
        assert_eq!(q.port, 8000);
        assert_eq!(q.path, "/?k=v");
        let v6 = parse_url("http://[::1]:8000/v1").unwrap();
        assert_eq!(host_header(&v6), "[::1]:8000");

        let interim = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nConnection: close\r\n\r\nhello";
        assert!(parse_response_with_eof(interim, false).is_err());
        let eof_resp = parse_response_with_eof(interim, true).unwrap();
        assert_eq!(eof_resp.status, 200);
        assert_eq!(eof_resp.body, "hello");

        assert!(validate_headers(Some("text/plain\r\nX-Bad: 1"), &[]).is_err());
        assert!(parse_response(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nokXX0\r\n\r\n"
        )
        .is_err());
        // Reject signed Content-Length (`+2`) and conflicting duplicate Content-Length headers.
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: +2\r\n\r\nok").is_err());
        assert!(parse_response(
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 4\r\n\r\nokay"
        )
        .is_err());
    }
}
