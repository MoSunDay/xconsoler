//! Secondary semantic/text self-echo guard for full-duplex voice mode.
//!
//! Pre-normalized static barge-in phrases (zero runtime normalization) and a
//! packed 64-bit bigram bloom filter per spoken entry for O(1) miss rejection.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const MAX_SPOKEN_HISTORY: usize = 16;

/// Pre-normalized (lowercase, alphanumeric/CJK only) protected barge-in phrases
/// paired with their char lengths.
const PROTECTED_BARGE_IN_PHRASES: &[(&str, usize)] = &[
    ("停", 1),
    ("停下", 2),
    ("停一下", 3),
    ("先停", 2),
    ("先停一下", 4),
    ("停止", 2),
    ("别说了", 3),
    ("不要说了", 4),
    ("别读了", 3),
    ("闭嘴", 2),
    ("安静", 2),
    ("静音", 2),
    ("等等", 2),
    ("等一下", 3),
    ("稍等", 2),
    ("暂停", 2),
    ("请暂停", 3),
    ("取消", 2),
    ("请取消", 3),
    ("中断", 2),
    ("不对", 2),
    ("不是", 2),
    ("换一个", 3),
    ("重写", 2),
    ("重新来", 3),
    ("stop", 4),
    ("pleasestop", 10),
    ("wait", 4),
    ("holdon", 6),
    ("cancel", 6),
    ("pause", 5),
    ("quiet", 5),
    ("shutup", 6),
    ("no", 2),
];

const MAX_ACTIVE_TTS_WINDOW_MS: u64 = 20_000;

struct SpokenEntry {
    at: Instant,
    norm: String,
    chars: Vec<char>,
    bigram_bloom: u64,
}

/// Thread-safe ring buffer of recently spoken TTS sentences.
pub struct RecentSpokenLog {
    entries: Mutex<VecDeque<SpokenEntry>>,
}

pub fn new_spoken_log() -> RecentSpokenLog {
    RecentSpokenLog {
        entries: Mutex::new(VecDeque::with_capacity(MAX_SPOKEN_HISTORY + 1)),
    }
}

#[inline(always)]
fn bigram_bit(a: char, b: char) -> u64 {
    let h = (a as u32).wrapping_mul(2654435761) ^ (b as u32).wrapping_mul(40503);
    1u64 << (h & 63)
}

fn compute_bigram_bloom(chars: &[char]) -> u64 {
    let mut mask = 0u64;
    for w in chars.windows(2) {
        mask |= bigram_bit(w[0], w[1]);
    }
    mask
}

pub fn record_spoken(log: &RecentSpokenLog, text: &str) {
    let norm = normalize_text(text);
    if norm.is_empty() {
        return;
    }
    let chars: Vec<char> = norm.chars().collect();
    let bigram_bloom = compute_bigram_bloom(&chars);
    let mut guard = log.entries.lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= MAX_SPOKEN_HISTORY {
        guard.pop_front();
    }
    guard.push_back(SpokenEntry {
        at: Instant::now(),
        norm,
        chars,
        bigram_bloom,
    });
}

pub fn clear_spoken(log: &RecentSpokenLog) {
    log.entries
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

pub fn is_likely_self_echo(
    asr_text: &str,
    log: &RecentSpokenLog,
    tts_playing: bool,
    window_ms: u32,
) -> bool {
    let norm = normalize_text(asr_text);
    let asr_chars: Vec<char> = norm.chars().collect();
    if asr_chars.len() < 2 {
        return false;
    }
    if is_protected_barge_in(&norm, asr_chars.len()) {
        return false;
    }
    let base_ms = u64::from(window_ms);
    let cutoff = Duration::from_millis(if tts_playing {
        base_ms.max(MAX_ACTIVE_TTS_WINDOW_MS)
    } else {
        base_ms
    });
    let guard = log.entries.lock().unwrap_or_else(|e| e.into_inner());
    for entry in guard.iter() {
        if entry.at.elapsed() > cutoff {
            continue;
        }
        if entry.norm.contains(&norm) {
            return true;
        }
        if asr_chars.len() >= 3 && bigram_containment(&asr_chars, &entry.chars, entry.bigram_bloom) >= 0.72 {
            return true;
        }
    }
    false
}

fn is_protected_barge_in(norm: &str, char_len: usize) -> bool {
    PROTECTED_BARGE_IN_PHRASES
        .iter()
        .any(|&(pn, plen)| norm == pn || (char_len <= 6 && plen >= 2 && norm.contains(pn)))
}

fn bigram_containment(asr_chars: &[char], spoken_chars: &[char], spoken_bloom: u64) -> f32 {
    if asr_chars.len() < 2 || spoken_chars.len() < 2 {
        return 0.0;
    }
    let total = asr_chars.len() - 1;
    let mut hits = 0usize;
    let max_misses = total - ((total as f32 * 0.72).ceil() as usize).min(total);
    let mut misses = 0usize;
    for w in asr_chars.windows(2) {
        if (spoken_bloom & bigram_bit(w[0], w[1])) != 0
            && spoken_chars.windows(2).any(|sw| sw == w)
        {
            hits += 1;
        } else {
            misses += 1;
            if misses > max_misses {
                return 0.0;
            }
        }
    }
    hits as f32 / total as f32
}

pub fn normalize_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if c.is_alphanumeric() || ('\u{4E00}'..='\u{9FFF}').contains(&c) {
            if c.is_ascii() {
                out.push(c.to_ascii_lowercase());
            } else {
                for lc in c.to_lowercase() {
                    out.push(lc);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_self_echo_while_allowing_protected_barge_in() {
        let log = new_spoken_log();
        record_spoken(&log, "请稍等，正在暂停并取消当前下载任务。");
        assert!(is_likely_self_echo(
            "正在暂停并取消当前下载",
            &log,
            true,
            3_000
        ));
        assert!(!is_likely_self_echo("暂停", &log, true, 3_000));
        assert!(!is_likely_self_echo("请暂停", &log, true, 3_000));
        assert!(!is_likely_self_echo("停一下", &log, true, 3_000));
        assert!(!is_likely_self_echo("取消", &log, true, 3_000));
        assert!(!is_likely_self_echo("停", &log, true, 3_000));
    }
}
