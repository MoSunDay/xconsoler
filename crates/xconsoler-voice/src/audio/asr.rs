//! OpenAI-compatible `/v1/audio/transcriptions` ASR client (node02 Qwen3-ASR
//! and compatible vLLM / Fun-ASR / Whisper endpoints).

use std::borrow::Cow;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::net::http::{self, Post, Url};
use crate::net::{auth, json};

pub use super::asr_hotwords::{
    apply_request_options, format_hotwords, model_supports_hotwords_field, resolve_effective_mode,
    AsrRequestOptions, HotwordsMode, DEFAULT_HOTWORDS_MAX_COUNT,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsrSettings {
    pub endpoint: String,
    pub model: String,
    pub api_key: auth::Secret,
    pub api_key_env: String,
    pub language: String,
    pub timeout_ms: u64,
    pub hotwords_mode: HotwordsMode,
    pub hotwords_max_count: usize,
}

pub const MODEL_AUTO: &str = "auto";
pub const MODEL_FALLBACK: &str = "Qwen/Qwen3-ASR-1.7B";
const MODEL_PROBE_TIMEOUT_MS: u64 = 1_500;
const MODEL_NEG_CACHE_TTL: Duration = Duration::from_secs(30);

fn error_envelope(body: &str) -> Option<String> {
    let is_error = json::has_truthy_error_key(body)
        || json::extract_string_field(body, "object").as_deref() == Some("error");
    if !is_error {
        return None;
    }
    Some(
        json::extract_string_field(body, "error")
            .or_else(|| json::extract_string_field(body, "message"))
            .unwrap_or_else(|| body.to_string()),
    )
}

/// POSTs `wav` with engine-aware hotwords and ≤200 ms cancellation polling.
pub fn transcribe_with_options_and_cancel(
    settings: &AsrSettings,
    wav: &[u8],
    options: &AsrRequestOptions<'_>,
    should_stop: &dyn Fn() -> bool,
) -> Result<String, String> {
    if should_stop() {
        return Err("cancelled".to_string());
    }
    let effective = resolve_effective_settings(settings, should_stop)?;
    let url: Url = http::parse_url(&effective.endpoint)?;
    let boundary = make_boundary();
    let mut fields = vec![
        ("model".to_string(), effective.model.clone()),
        ("response_format".to_string(), "text".to_string()),
    ];
    let language = effective.language.trim();
    if !language.is_empty() && !language.eq_ignore_ascii_case("auto") {
        fields.push(("language".to_string(), language.to_string()));
    }
    apply_request_options(&mut fields, &effective, options);
    let body = multipart_body(&boundary, &fields, "file", "audio.wav", "audio/wav", wav);
    let mut stop = || should_stop();
    let response = http::post_until(
        &Post {
            url,
            content_type: format!("multipart/form-data; boundary={boundary}"),
            headers: auth::bearer_headers_for(&effective.api_key, &effective.api_key_env),
            body,
            timeout_ms: effective.timeout_ms,
        },
        &mut stop,
    )?;
    if response.status != 200 {
        return Err(format!(
            "asr http {}: {}",
            response.status,
            response.body.trim()
        ));
    }
    let body = response.body.trim();
    let text = if body.starts_with('{') {
        if let Some(envelope) = error_envelope(body) {
            return Err(format!("asr http 200 error envelope: {envelope}"));
        }
        json::extract_string_field(body, "text")
            .map(|text| text.trim().to_string())
            .unwrap_or_else(|| body.to_string())
    } else {
        body.to_string()
    };
    if text.is_empty() {
        return Err("asr returned an empty transcript".to_string());
    }
    Ok(text)
}

pub fn models_url(endpoint: &str) -> Result<Url, String> {
    let url = http::parse_url(endpoint)?;
    let path = match url.path.find("/v1/") {
        Some(idx) => format!("{}/v1/models", &url.path[..idx]),
        None => "/v1/models".to_string(),
    };
    Ok(Url {
        https: url.https,
        host: url.host,
        port: url.port,
        path,
    })
}

pub fn resolve_auto_model(remote: &AsrSettings) -> Result<String, String> {
    let url = models_url(&remote.endpoint)?;
    let timeout = MODEL_PROBE_TIMEOUT_MS.min(remote.timeout_ms.max(1));
    let response = http::get(
        &url,
        &auth::bearer_headers_for(&remote.api_key, &remote.api_key_env),
        timeout,
    )?;
    if response.status != 200 {
        return Err(format!(
            "asr models http {}: {}",
            response.status,
            response.body.trim()
        ));
    }
    let ids = json::extract_string_fields(&response.body, "id");
    pick_audio_model(&ids).ok_or_else(|| "asr models response had no model ids".to_string())
}

enum CachedAutoModel {
    Resolved(String),
    FailedAt(Instant),
}

fn auto_model_cache() -> &'static Mutex<Vec<(String, CachedAutoModel)>> {
    static CACHE: OnceLock<Mutex<Vec<(String, CachedAutoModel)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

fn resolve_effective_settings<'a>(
    settings: &'a AsrSettings,
    should_stop: &dyn Fn() -> bool,
) -> Result<Cow<'a, AsrSettings>, String> {
    if !settings.model.trim().eq_ignore_ascii_case(MODEL_AUTO) {
        return Ok(Cow::Borrowed(settings));
    }
    if should_stop() {
        return Err("cancelled".to_string());
    }
    let key = settings.endpoint.trim();
    if let Ok(guard) = auto_model_cache().lock() {
        if let Some((_, entry)) = guard.iter().find(|(ep, _)| ep == key) {
            match entry {
                CachedAutoModel::Resolved(cached) => {
                    let mut cloned = settings.clone();
                    cloned.model = cached.clone();
                    return Ok(Cow::Owned(cloned));
                }
                CachedAutoModel::FailedAt(at) if at.elapsed() < MODEL_NEG_CACHE_TTL => {
                    let mut cloned = settings.clone();
                    cloned.model = MODEL_FALLBACK.to_string();
                    return Ok(Cow::Owned(cloned));
                }
                CachedAutoModel::FailedAt(_) => {}
            }
        }
    }
    let resolved = match resolve_auto_model(settings) {
        Ok(model) => {
            let shown = models_url(&settings.endpoint)
                .map(|url| url.to_url_string())
                .unwrap_or_else(|_| format!("{}/v1/models", settings.endpoint));
            eprintln!("xconsoler-voice: asr model auto -> {model} (from {shown})");
            if let Ok(mut guard) = auto_model_cache().lock() {
                if let Some((_, slot)) = guard.iter_mut().find(|(ep, _)| ep == key) {
                    *slot = CachedAutoModel::Resolved(model.clone());
                } else {
                    guard.push((key.to_string(), CachedAutoModel::Resolved(model.clone())));
                }
            }
            model
        }
        Err(reason) => {
            if should_stop() {
                return Err("cancelled".to_string());
            }
            eprintln!(
                "xconsoler-voice: asr model auto not resolved ({reason}); using {MODEL_FALLBACK}"
            );
            if let Ok(mut guard) = auto_model_cache().lock() {
                if let Some((_, slot)) = guard.iter_mut().find(|(ep, _)| ep == key) {
                    *slot = CachedAutoModel::FailedAt(Instant::now());
                } else {
                    guard.push((key.to_string(), CachedAutoModel::FailedAt(Instant::now())));
                }
            }
            MODEL_FALLBACK.to_string()
        }
    };
    let mut cloned = settings.clone();
    cloned.model = resolved;
    Ok(Cow::Owned(cloned))
}

fn pick_audio_model(ids: &[String]) -> Option<String> {
    ids.iter()
        .find(|id| is_audio_model(id))
        .cloned()
        .or_else(|| ids.first().cloned())
}

fn is_audio_model(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    ["whisper", "asr", "sensevoice", "paraformer"]
        .iter()
        .any(|keyword| id.contains(keyword))
}

pub fn make_boundary() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("xc-voice-{nanos:x}-{seq:x}")
}

pub fn multipart_body(
    boundary: &str,
    fields: &[(String, String)],
    file_field: &str,
    filename: &str,
    content_type: &str,
    data: &[u8],
) -> Vec<u8> {
    let b = boundary.as_bytes();
    let fields_est: usize = fields
        .iter()
        .map(|(k, v)| b.len() + k.len() + v.len() + 64)
        .sum();
    let mut out = Vec::with_capacity(
        fields_est + b.len() * 2 + file_field.len() + filename.len() + content_type.len() + data.len() + 128,
    );
    for (name, value) in fields {
        out.extend_from_slice(b"--");
        out.extend_from_slice(b);
        out.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(b"\"\r\n\r\n");
        out.extend_from_slice(value.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"--");
    out.extend_from_slice(b);
    out.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
    out.extend_from_slice(file_field.as_bytes());
    out.extend_from_slice(b"\"; filename=\"");
    out.extend_from_slice(filename.as_bytes());
    out.extend_from_slice(b"\"\r\nContent-Type: ");
    out.extend_from_slice(content_type.as_bytes());
    out.extend_from_slice(b"\r\n\r\n");
    out.extend_from_slice(data);
    out.extend_from_slice(b"\r\n--");
    out.extend_from_slice(b);
    out.extend_from_slice(b"--\r\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn transcribes_json_envelope_and_rejects_error_envelope() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            for body in [
                r#"{"text":"你好世界"}"#,
                r#"{"error":{"message":"audio too short"}}"#,
            ] {
                let (mut sock, _) = listener.accept().expect("accept");
                let mut buf = vec![0u8; 8192];
                let _ = sock.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).expect("write");
            }
        });
        let cfg = AsrSettings {
            endpoint: format!("http://{addr}/v1/audio/transcriptions"),
            model: "Qwen/Qwen3-ASR-1.7B".to_string(),
            api_key: auth::Secret::default(),
            api_key_env: String::new(),
            language: "zh".to_string(),
            timeout_ms: 2_000,
            hotwords_mode: HotwordsMode::Auto,
            hotwords_max_count: DEFAULT_HOTWORDS_MAX_COUNT,
        };
        assert_eq!(
            transcribe_with_options_and_cancel(&cfg, b"RIFF", &AsrRequestOptions::default(), &|| false)
                .unwrap(),
            "你好世界"
        );
        let err =
            transcribe_with_options_and_cancel(&cfg, b"RIFF", &AsrRequestOptions::default(), &|| false)
                .unwrap_err();
        assert!(err.contains("error envelope"), "{err}");
        srv.join().expect("srv");
    }

    #[test]
    fn auto_model_resolves_via_models_endpoint_and_caches() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            let (mut s1, _) = listener.accept().expect("accept models");
            let mut buf = vec![0u8; 4096];
            let n = s1.read(&mut buf).unwrap_or(0);
            let req1 = String::from_utf8_lossy(&buf[..n]).into_owned();
            assert!(req1.starts_with("GET /v1/models "), "{req1}");
            let m_body = r#"{"data":[{"id":"Qwen/Qwen3-ASR-1.7B"}]}"#;
            let resp1 = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{m_body}",
                m_body.len()
            );
            s1.write_all(resp1.as_bytes()).expect("write models");

            let (mut s2, _) = listener.accept().expect("accept transcribe");
            let n2 = s2.read(&mut buf).unwrap_or(0);
            let req2 = String::from_utf8_lossy(&buf[..n2]).into_owned();
            assert!(req2.contains("Qwen/Qwen3-ASR-1.7B"), "{req2}");
            let t_body = r#"{"text":"自动解析成功"}"#;
            let resp2 = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{t_body}",
                t_body.len()
            );
            s2.write_all(resp2.as_bytes()).expect("write transcribe");
        });
        let cfg = AsrSettings {
            endpoint: format!("http://{addr}/v1/audio/transcriptions"),
            model: MODEL_AUTO.to_string(),
            api_key: auth::Secret::default(),
            api_key_env: String::new(),
            language: "zh".to_string(),
            timeout_ms: 2_000,
            hotwords_mode: HotwordsMode::Auto,
            hotwords_max_count: DEFAULT_HOTWORDS_MAX_COUNT,
        };
        let text = transcribe_with_options_and_cancel(
            &cfg,
            b"RIFF",
            &AsrRequestOptions::default(),
            &|| false,
        )
        .expect("transcribe");
        assert_eq!(text, "自动解析成功");
        srv.join().expect("srv");
    }
}
