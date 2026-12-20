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

/// Strips a canonical 44-byte WAV header; non-RIFF streams pass through unchanged.
pub fn strip_wav_header(stream: &[u8]) -> Result<&[u8], String> {
    let is_wav = stream.len() >= 44
        && &stream[0..4] == b"RIFF"
        && &stream[8..12] == b"WAVE"
        && &stream[36..40] == b"data";
    if is_wav {
        Ok(&stream[44..])
    } else if stream.len() >= 12 && &stream[0..4] == b"RIFF" {
        Err("RIFF stream without a canonical data chunk at byte 36".to_string())
    } else {
        Ok(stream)
    }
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
