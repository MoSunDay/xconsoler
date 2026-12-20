//! Minimal HTTP/1.1 client over `std::net` for `http://` endpoints, with
//! `https://` delegated to [`super::https`] (zero external crates, zero `unsafe`).

use std::fmt;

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
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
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
        path: path.to_string(),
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

/// Like [`post`], polling `should_stop` before connect and between ≤200 ms reads.
pub fn post_until(req: &Post, should_stop: &mut dyn FnMut() -> bool) -> Result<Response, String> {
    if req.url.https {
        return https::post_until(req, should_stop);
    }
    let request = build_request_bytes(&req.url, &req.content_type, &req.headers, &req.body);
    http_stream::exchange_until(&req.url, &request, req.timeout_ms, should_stop)
}

/// One GET request with extra headers and no body (e.g. `/v1/models` probe).
pub fn get(url: &Url, headers: &[(String, String)], timeout_ms: u64) -> Result<Response, String> {
    if url.https {
        return https::get(url, headers, timeout_ms);
    }
    let host = if url.port == 80 {
        url.host.clone()
    } else {
        format!("{}:{}", url.host, url.port)
    };
    let mut head = format!(
        "GET {} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n",
        url.path
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    http_stream::exchange_until(url, head.as_bytes(), timeout_ms, &mut || false)
}

/// Request bytes: `Host`, `Content-Type`, `Content-Length`, `Connection: close`,
/// extra headers, then body. Pure.
pub fn build_request_bytes(
    url: &Url,
    content_type: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Vec<u8> {
    let host = if url.port == 80 {
        url.host.clone()
    } else {
        format!("{}:{}", url.host, url.port)
    };
    let mut out = format!(
        "POST {} HTTP/1.1\r\nHost: {host}\r\nContent-Type: {content_type}\r\n\
         Content-Length: {}\r\nConnection: close\r\n",
        url.path,
        body.len()
    );
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str("\r\n");
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

/// Parses one complete response (`Content-Length` or chunked). Errors on partial input.
pub fn parse_response(bytes: &[u8]) -> Result<Response, String> {
    let header_end = find_subslice(bytes, b"\r\n\r\n").ok_or("response headers incomplete")?;
    let head = std::str::from_utf8(&bytes[..header_end])
        .map_err(|_| "response headers not UTF-8".to_string())?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or("empty response")?;
    let status = status_line
        .split_ascii_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| format!("bad status line {status_line:?}"))?;
    let mut content_length = None;
    let mut chunked = false;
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
        }
    }
    let raw_body = &bytes[header_end + 4..];
    let body_bytes = if chunked {
        decode_chunked(raw_body)?
    } else {
        let len = content_length.ok_or("response body incomplete (no length)")?;
        if raw_body.len() < len {
            return Err("response body incomplete".to_string());
        }
        raw_body[..len].to_vec()
    };
    Ok(Response {
        status,
        body: String::from_utf8_lossy(&body_bytes).to_string(),
    })
}

fn decode_chunked(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut rest = bytes;
    loop {
        let line_end = find_subslice(rest, b"\r\n").ok_or("chunked response incomplete")?;
        let size_text = std::str::from_utf8(&rest[..line_end])
            .map_err(|_| "bad chunk size".to_string())?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| format!("bad chunk size {size_text:?}"))?;
        rest = &rest[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        let end = size.checked_add(2).ok_or("chunk size overflow")?;
        if rest.len() < end {
            return Err("chunked response incomplete".to_string());
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[end..];
    }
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
    }
}
