//! Pure helpers for [`super::https`]: private `0600` temp body files,
//! `curl -K -` config formatting, and `curl -i` header parsing.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Method {
    Get,
    Post,
}

pub(super) struct CurlRequest<'a> {
    pub(super) method: Method,
    pub(super) url: String,
    pub(super) content_type: Option<&'a str>,
    pub(super) headers: &'a [(String, String)],
    pub(super) body: &'a [u8],
    pub(super) timeout_ms: u64,
}

pub(super) struct TempBody {
    path: PathBuf,
}

impl TempBody {
    pub(super) fn create(bytes: &[u8]) -> Result<Self, String> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir();
        let pid = std::process::id();
        for _ in 0..32 {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("xc-voice-body-{pid}-{seq}.bin"));
            match create_private_file(&path) {
                Ok(mut file) => {
                    if let Err(err) = file.write_all(bytes) {
                        let _ = fs::remove_file(&path);
                        return Err(format!("http https temp body write: {err}"));
                    }
                    return Ok(TempBody { path });
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(format!("http https temp body: {err}")),
            }
        }
        Err("http https temp body: could not allocate unique file".to_string())
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempBody {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(unix)]
fn create_private_file(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn create_private_file(path: &Path) -> io::Result<fs::File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

fn escape_curl_value(value: &str) -> Result<String, String> {
    if value
        .bytes()
        .any(|b| b == b'\r' || b == b'\n' || b == b'\0')
    {
        return Err("http invalid control character in request metadata".to_string());
    }
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            other => out.push(other),
        }
    }
    Ok(out)
}

pub(super) fn build_curl_config(
    req: &CurlRequest<'_>,
    body_path: Option<&Path>,
) -> Result<String, String> {
    let mut cfg = String::new();
    cfg.push_str(&format!("url = \"{}\"\n", escape_curl_value(&req.url)?));
    cfg.push_str("header = \"Expect:\"\n");
    if req.method == Method::Post {
        cfg.push_str("request = \"POST\"\n");
        if let Some(ct) = req.content_type {
            cfg.push_str(&format!(
                "header = \"Content-Type: {}\"\n",
                escape_curl_value(ct)?
            ));
        }
        if let Some(path) = body_path {
            let text = path.to_string_lossy();
            cfg.push_str(&format!(
                "data-binary = \"@{}\"\n",
                escape_curl_value(&text)?
            ));
        } else {
            cfg.push_str("data-binary = \"\"\n");
        }
    }
    for (name, value) in req.headers {
        cfg.push_str(&format!(
            "header = \"{}: {}\"\n",
            escape_curl_value(name)?,
            escape_curl_value(value)?
        ));
    }
    Ok(cfg)
}

const MAX_HEADER_BYTES: usize = 256 * 1024;

pub(super) fn parse_curl_headers(raw: &[u8]) -> Result<Option<(u16, String, usize)>, String> {
    let mut offset = 0;
    loop {
        let Some(rel_end) = find_subslice(&raw[offset..], b"\r\n\r\n") else {
            if raw.len().saturating_sub(offset) > MAX_HEADER_BYTES {
                return Err("http recv: response headers too large".to_string());
            }
            return Ok(None);
        };
        let head = String::from_utf8_lossy(&raw[offset..offset + rel_end]);
        let mut lines = head.split("\r\n");
        let status_line = lines.next().ok_or("empty response")?;
        let status = status_line
            .split_ascii_whitespace()
            .nth(1)
            .and_then(|code| code.parse::<u16>().ok())
            .ok_or_else(|| format!("bad status line {status_line:?}"))?;
        let mut content_type = String::new();
        for line in lines {
            if let Some((name, val)) = line.split_once(':') {
                if name.trim().eq_ignore_ascii_case("content-type") {
                    content_type = val.trim().to_string();
                }
            }
        }
        offset += rel_end + 4;
        if (100..200).contains(&status) {
            continue;
        }
        return Ok(Some((status, content_type, offset)));
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}
