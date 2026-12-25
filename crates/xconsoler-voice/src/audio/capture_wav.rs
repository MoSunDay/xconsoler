//! Canonical 44-byte RIFF/WAVE framing helpers and capture unit tests.

/// Mono recording, fixed by the pipeline.
pub const CHANNELS: u16 = 1;
/// 16-bit signed little-endian samples, fixed by the pipeline.
pub const BITS_PER_SAMPLE: u16 = 16;

/// Wraps raw s16le mono PCM into a canonical 44-byte WAV header.
pub fn wav_bytes(pcm: &[u8], sample_rate: u32) -> Vec<u8> {
    let data_len = pcm.len() as u32;
    let block_align = CHANNELS * BITS_PER_SAMPLE / 8;
    let byte_rate = sample_rate * u32::from(block_align);
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&CHANNELS.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&BITS_PER_SAMPLE.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

/// Strips a RIFF/WAVE header by walking sub-chunks dynamically until `"data"`;
/// non-RIFF streams pass through unchanged.
pub fn strip_wav_header(stream: &[u8]) -> Result<&[u8], String> {
    if stream.len() < 4 || &stream[0..4] != b"RIFF" {
        return Ok(stream);
    }
    if stream.len() < 12 || &stream[8..12] != b"WAVE" {
        return Err("RIFF stream without a WAVE header".to_string());
    }
    let mut pos = 12usize;
    while pos + 8 <= stream.len() {
        let id = &stream[pos..pos + 4];
        let size = u32::from_le_bytes([
            stream[pos + 4],
            stream[pos + 5],
            stream[pos + 6],
            stream[pos + 7],
        ]) as usize;
        pos += 8;
        if id == b"data" {
            if size > 0 && size != u32::MAX as usize {
                let end = pos.saturating_add(size).min(stream.len());
                return Ok(&stream[pos..end]);
            }
            return Ok(&stream[pos..]);
        }
        let step = size.saturating_add(size & 1);
        if pos.saturating_add(step) > stream.len() {
            break;
        }
        pos += step;
    }
    Err("RIFF/WAVE stream missing data chunk".to_string())
}

/// Incremental result of scanning a partial/streaming RIFF/WAVE header prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WavHeaderProbe {
    /// Located the `"data"` chunk payload start at this byte offset.
    Ready(usize),
    /// Looks like a RIFF/WAVE header, but more bytes are needed.
    NeedMore,
    /// Not a valid RIFF/WAVE header; treat the stream as raw PCM.
    NotWav,
}

/// Finds the byte offset right after the `"data"` chunk header (`id + size`) in
/// a partial/streaming RIFF/WAVE prefix.
pub fn find_wav_data_offset(buf: &[u8]) -> WavHeaderProbe {
    if buf.len() < 4 {
        return WavHeaderProbe::NeedMore;
    }
    if &buf[0..4] != b"RIFF" {
        return WavHeaderProbe::NotWav;
    }
    if buf.len() < 12 {
        return WavHeaderProbe::NeedMore;
    }
    if &buf[8..12] != b"WAVE" {
        return WavHeaderProbe::NotWav;
    }
    let mut pos = 12usize;
    while pos + 8 <= buf.len() {
        let id = &buf[pos..pos + 4];
        let size = u32::from_le_bytes([buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]])
            as usize;
        pos += 8;
        if id == b"data" {
            return WavHeaderProbe::Ready(pos);
        }
        let step = size.saturating_add(size & 1);
        if step > 16 * 1024 {
            return WavHeaderProbe::NotWav;
        }
        let Some(next) = pos.checked_add(step) else {
            return WavHeaderProbe::NotWav;
        };
        if next > buf.len() {
            return WavHeaderProbe::NeedMore;
        }
        pos = next;
    }
    WavHeaderProbe::NeedMore
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::capture;
    use std::io::Read;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[test]
    fn wav_header_roundtrips_and_rejects_broken_riff() {
        let pcm = vec![1u8, 2, 3, 4, 5, 6, 7, 8];
        let wav = wav_bytes(&pcm, 16_000);
        assert_eq!(wav.len(), 44 + pcm.len());
        assert_eq!(strip_wav_header(&wav).unwrap(), pcm.as_slice());

        let raw = vec![9u8, 9, 9];
        assert_eq!(strip_wav_header(&raw).unwrap(), raw.as_slice());

        let mut broken = vec![0u8; 44];
        broken[0..4].copy_from_slice(b"RIFF");
        assert!(strip_wav_header(&broken).is_err());

        // Non-canonical WAV with an extra LIST chunk before `data`.
        let mut with_list = Vec::new();
        with_list.extend_from_slice(b"RIFF");
        with_list.extend_from_slice(&64u32.to_le_bytes());
        with_list.extend_from_slice(b"WAVE");
        with_list.extend_from_slice(b"fmt ");
        with_list.extend_from_slice(&16u32.to_le_bytes());
        with_list.extend_from_slice(&[0u8; 16]);
        with_list.extend_from_slice(b"LIST");
        with_list.extend_from_slice(&4u32.to_le_bytes());
        with_list.extend_from_slice(b"INFO");
        with_list.extend_from_slice(b"data");
        with_list.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
        with_list.extend_from_slice(&pcm);
        // Trailing metadata chunk after `data` must be excluded from PCM.
        with_list.extend_from_slice(b"LIST");
        with_list.extend_from_slice(&4u32.to_le_bytes());
        with_list.extend_from_slice(b"TAIL");
        assert_eq!(strip_wav_header(&with_list).unwrap(), pcm.as_slice());
    }

    #[test]
    fn guarded_recorder_kills_silent_process_promptly() {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let argv = vec!["sleep".to_string(), "30".to_string()];
        let mut rec = capture::start_guarded(
            &argv,
            Instant::now() + Duration::from_secs(30),
            Arc::new(move || flag.load(Ordering::Acquire)),
        )
        .expect("spawn sleep");
        stop.store(true, Ordering::Release);
        let mut buf = [0u8; 64];
        let n = rec.stdout.read(&mut buf).expect("read eof");
        assert_eq!(n, 0);
        capture::stop(&mut rec);
    }
}
