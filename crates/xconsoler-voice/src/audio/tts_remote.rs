//! Remote OpenAI-compatible `/v1/audio/speech` TTS client.

use crate::net::auth::{bearer_headers_for, Secret};
use crate::net::http::{parse_url, Post};
use crate::net::http_raw;
use crate::net::json;

/// Wire audio format requested from `/v1/audio/speech`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TtsWireFormat {
    #[default]
    Wav,
    Pcm,
}

impl TtsWireFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            TtsWireFormat::Wav => "wav",
            TtsWireFormat::Pcm => "pcm",
        }
    }
}

/// Canonical synthesized speech buffer: raw s16le mono PCM + sample rate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TtsAudio {
    pub pcm_s16le: Vec<u8>,
    pub sample_rate: u32,
}

/// Frozen remote `/v1/audio/speech` endpoint settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteTtsSettings {
    pub endpoint: String,
    pub model: String,
    pub voice: String,
    pub api_key: Secret,
    pub api_key_env: String,
    pub format: TtsWireFormat,
    pub speed_percent: u32,
    pub sample_rate: u32,
    pub timeout_ms: u64,
}

/// Builds the JSON payload for an OpenAI-compatible `/v1/audio/speech` request.
pub fn build_speech_json(cfg: &RemoteTtsSettings, text: &str) -> String {
    let speed = format!("{:.2}", (cfg.speed_percent.clamp(50, 200) as f32) / 100.0);
    let voice = if cfg.voice.trim().is_empty() {
        "alloy"
    } else {
        cfg.voice.trim()
    };
    let model = if cfg.model.trim().is_empty() {
        "tts-1"
    } else {
        cfg.model.trim()
    };
    format!(
        "{{\"model\":\"{}\",\"input\":\"{}\",\"voice\":\"{}\",\"response_format\":\"{}\",\"speed\":{speed}}}",
        json::escape_string(model),
        json::escape_string(text),
        json::escape_string(voice),
        json::escape_string(cfg.format.as_str()),
    )
}

/// Calls `/v1/audio/speech` with cancellation polling.
pub fn synthesize_remote_with_cancel(
    cfg: &RemoteTtsSettings,
    text: &str,
    should_stop: &dyn Fn() -> bool,
) -> Result<TtsAudio, String> {
    if should_stop() {
        return Err("cancelled".to_string());
    }
    let endpoint = cfg.endpoint.trim();
    if endpoint.is_empty() {
        return Err("tts remote: empty endpoint".to_string());
    }
    let url = parse_url(endpoint).map_err(|err| format!("tts remote url: {err}"))?;
    let body = build_speech_json(cfg, text).into_bytes();
    let headers = bearer_headers_for(&cfg.api_key, &cfg.api_key_env);
    let post = Post {
        url,
        content_type: "application/json".to_string(),
        headers,
        body,
        timeout_ms: cfg.timeout_ms.max(1_000),
    };
    let mut stop_fn = || should_stop();
    let resp = http_raw::post_raw_until(&post, &mut stop_fn).map_err(|err| {
        if should_stop() || err.contains("stopped") {
            "cancelled".to_string()
        } else {
            format!("tts remote: {err}")
        }
    })?;
    if should_stop() {
        return Err("cancelled".to_string());
    }
    if !(200..300).contains(&resp.status) {
        let preview = truncate_error(&resp.body);
        return Err(format!("tts remote HTTP {}: {preview}", resp.status));
    }
    if resp.content_type.to_ascii_lowercase().contains("json")
        || resp.body.first().copied() == Some(b'{')
    {
        let preview = truncate_error(&resp.body);
        return Err(format!("tts remote returned JSON error: {preview}"));
    }
    if resp.body.is_empty() {
        return Err("tts remote returned empty audio".to_string());
    }
    decode_audio_bytes(&resp.body, cfg.format, cfg.sample_rate)
}

/// Decodes either RIFF/WAVE or raw s16le mono PCM bytes into [`TtsAudio`].
pub fn decode_audio_bytes(
    bytes: &[u8],
    hint: TtsWireFormat,
    fallback_rate: u32,
) -> Result<TtsAudio, String> {
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        return parse_wav_to_mono_s16le(bytes);
    }
    if hint == TtsWireFormat::Wav && bytes.len() >= 4 && &bytes[0..4] == b"RIFF" {
        return parse_wav_to_mono_s16le(bytes);
    }
    let aligned_len = bytes.len() & !1;
    if aligned_len == 0 {
        return Err("tts audio: empty PCM payload".to_string());
    }
    Ok(TtsAudio {
        pcm_s16le: bytes[..aligned_len].to_vec(),
        sample_rate: fallback_rate.max(8_000),
    })
}

/// Walks a RIFF/WAVE container and downmixes multi-channel audio to mono s16le.
pub fn parse_wav_to_mono_s16le(wav: &[u8]) -> Result<TtsAudio, String> {
    if wav.len() < 44 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return Err("wav decode: missing RIFF/WAVE header".to_string());
    }
    let mut pos = 12usize;
    let mut fmt_audio: Option<u16> = None;
    let mut channels: u16 = 0;
    let mut sample_rate: u32 = 0;
    let mut bits_per_sample: u16 = 0;
    let mut data_slice: Option<&[u8]> = None;

    while pos + 8 <= wav.len() {
        let id = &wav[pos..pos + 4];
        let size =
            u32::from_le_bytes([wav[pos + 4], wav[pos + 5], wav[pos + 6], wav[pos + 7]]) as usize;
        pos += 8;
        if id == b"fmt " {
            if size < 16 || pos + 16 > wav.len() {
                return Err("wav decode: truncated fmt chunk".to_string());
            }
            fmt_audio = Some(u16::from_le_bytes([wav[pos], wav[pos + 1]]));
            channels = u16::from_le_bytes([wav[pos + 2], wav[pos + 3]]);
            sample_rate =
                u32::from_le_bytes([wav[pos + 4], wav[pos + 5], wav[pos + 6], wav[pos + 7]]);
            bits_per_sample = u16::from_le_bytes([wav[pos + 14], wav[pos + 15]]);
        } else if id == b"data" {
            let remaining = wav.len() - pos;
            let take = if size == 0 || size >= 0x7fff_0000 {
                remaining
            } else {
                size.min(remaining)
            };
            data_slice = Some(&wav[pos..pos + take]);
            break;
        }
        let step = size.saturating_add(size & 1);
        if pos.saturating_add(step) > wav.len() {
            break;
        }
        pos += step;
    }

    if fmt_audio != Some(1) {
        return Err(format!(
            "wav decode: unsupported audio format {fmt_audio:?} (need PCM=1)"
        ));
    }
    if bits_per_sample != 16 || channels == 0 || sample_rate < 8_000 {
        return Err(format!(
            "wav decode: unsupported PCM layout ({channels}ch, {bits_per_sample}bit, {sample_rate}Hz)"
        ));
    }
    let data = data_slice.ok_or_else(|| "wav decode: missing data chunk".to_string())?;
    let pcm_s16le = if channels == 1 {
        let even = data.len() & !1;
        data[..even].to_vec()
    } else {
        downmix_to_mono_s16le(data, usize::from(channels))
    };
    if pcm_s16le.is_empty() {
        return Err("wav decode: empty PCM data".to_string());
    }
    Ok(TtsAudio {
        pcm_s16le,
        sample_rate,
    })
}

fn downmix_to_mono_s16le(data: &[u8], channels: usize) -> Vec<u8> {
    let frame_bytes = channels * 2;
    let frames = data.len() / frame_bytes;
    let mut out = Vec::with_capacity(frames * 2);
    for f in 0..frames {
        let base = f * frame_bytes;
        let mut sum: i32 = 0;
        for c in 0..channels {
            let off = base + c * 2;
            sum += i32::from(i16::from_le_bytes([data[off], data[off + 1]]));
        }
        let avg = (sum / channels as i32).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        out.extend_from_slice(&avg.to_le_bytes());
    }
    out
}

fn truncate_error(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let compact: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.len() <= 160 {
        compact
    } else {
        let mut end = 160;
        while end > 0 && !compact.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &compact[..end])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::capture::wav_bytes;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn parses_standard_and_streaming_placeholder_wav() {
        let pcm = vec![0x10, 0x00, 0x20, 0x00, 0x30, 0x00, 0x40, 0x00];
        let wav = wav_bytes(&pcm, 22_050);
        let parsed = parse_wav_to_mono_s16le(&wav).expect("mono wav");
        assert_eq!(parsed.sample_rate, 22_050);
        assert_eq!(parsed.pcm_s16le, pcm);

        let mut stream_wav = wav.clone();
        stream_wav[40..44].copy_from_slice(&0x7fff_f000u32.to_le_bytes());
        let parsed_stream = parse_wav_to_mono_s16le(&stream_wav).expect("stream wav");
        assert_eq!(parsed_stream.pcm_s16le, pcm);
    }

    #[test]
    fn remote_tts_posts_json_with_auth_and_decodes_wav() {
        let pcm = vec![0x01, 0x02, 0x03, 0x04, 0x05, 0x06];
        let wav = wav_bytes(&pcm, 24_000);
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let wav_resp = wav.clone();
        let srv = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).expect("read");
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            assert!(req.contains("Authorization: Bearer k1"), "{req}");
            assert!(req.contains("\"model\":\"kokoro\""), "{req}");
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                wav_resp.len()
            );
            stream.write_all(head.as_bytes()).expect("head");
            stream.write_all(&wav_resp).expect("body");
        });
        let cfg = RemoteTtsSettings {
            endpoint: format!("http://{addr}/v1/audio/speech"),
            model: "kokoro".to_string(),
            voice: "zf_xiaoxiao".to_string(),
            api_key: Secret::new("k1"),
            api_key_env: String::new(),
            format: TtsWireFormat::Wav,
            speed_percent: 110,
            sample_rate: 24_000,
            timeout_ms: 3_000,
        };
        let audio = synthesize_remote_with_cancel(&cfg, "你好世界", &|| false).expect("synth");
        assert_eq!(audio.sample_rate, 24_000);
        assert_eq!(audio.pcm_s16le, pcm);
        srv.join().expect("srv");
    }
}
