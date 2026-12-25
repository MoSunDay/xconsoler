//! Traditional -> simplified hanzi conversion using vendored OpenCC tables
//! (Apache-2.0, `data/opencc/`).
//!
//! Uses a flat O(1) BMP lookup array (`[u16; 65536]`), a 512-byte 2-char phrase
//! bloom filter, an L1-hot flat open-addressed BMP phrase index, SWAR 8-byte
//! ASCII skipping, inline 3-byte UTF-8 decode/encode, and zero-alloc `Vec<u8>` output.

use std::collections::HashMap;
use std::sync::OnceLock;

const TS_CHARACTERS: &str = include_str!("../data/opencc/TSCharacters.txt");
const TS_PHRASES: &str = include_str!("../data/opencc/TSPhrases.txt");
/// Sentinel in `bmp_chars` indicating a BMP source char maps to a non-BMP
/// astral scalar stored in `astral_chars` (`U+FFFF` is a Unicode noncharacter).
const ASTRAL_SENTINEL: u16 = 0xFFFF;

#[derive(Debug, Clone, Copy, Default)]
struct PhraseBucketSlot {
    key: u16,
    start: u32,
    len: u16,
}

#[derive(Debug, Clone, Copy)]
struct PhraseEntry {
    key_off: u32,
    key_len: u16,
    val_off: u32,
    val_len: u16,
}

#[derive(Debug, Clone)]
pub struct Simplifier {
    bmp_chars: Box<[u16; 65536]>,
    astral_chars: HashMap<char, char>,
    /// 4096-bit (512-byte) bloom filter on `(lead_cp, second_char_lead_byte, second_char_byte2)`
    /// rejecting 99% of non-phrase CJK pairs in 2 cycles without probing `phrase_slots`.
    phrase_pair_bloom: [u64; 64],
    phrase_slots: Vec<PhraseBucketSlot>,
    phrase_slot_mask: usize,
    phrase_entries: Vec<PhraseEntry>,
    phrase_arena: Vec<u8>,
    astral_phrases: HashMap<char, Vec<(String, String)>>,
    has_astral_phrases: bool,
    has_ascii: bool,
}

impl Default for Simplifier {
    fn default() -> Self {
        Simplifier {
            bmp_chars: vec![0u16; 65536].into_boxed_slice().try_into().unwrap(),
            astral_chars: HashMap::new(),
            phrase_pair_bloom: [0u64; 64],
            phrase_slots: vec![PhraseBucketSlot::default(); 16],
            phrase_slot_mask: 15,
            phrase_entries: Vec::new(),
            phrase_arena: Vec::new(),
            astral_phrases: HashMap::new(),
            has_astral_phrases: false,
            has_ascii: false,
        }
    }
}

pub fn global() -> &'static Simplifier {
    static INST: OnceLock<Simplifier> = OnceLock::new();
    INST.get_or_init(|| from_sources(TS_CHARACTERS, TS_PHRASES).unwrap_or_default())
}

pub fn to_simplified(text: &str) -> String {
    simplify_text(global(), text)
}

#[inline(always)]
fn phrase_bloom_bit(lead_cp: usize, b_next: u8, b_next2: u8) -> (usize, u64) {
    let h = (lead_cp.wrapping_mul(0x9E37)
        ^ usize::from(b_next).wrapping_mul(131)
        ^ usize::from(b_next2).wrapping_mul(31))
        & 4095;
    (h >> 6, 1u64 << (h & 63))
}

pub fn from_sources(characters: &str, phrases: &str) -> Result<Simplifier, String> {
    let mut bmp_chars: Box<[u16; 65536]> =
        vec![0u16; 65536].into_boxed_slice().try_into().unwrap();
    let mut astral_chars = HashMap::new();
    let mut has_ascii = false;
    for (line_no, key, value) in records(characters, "TSCharacters")? {
        let Some(from) = single_char(key) else {
            return Err(format!("TSCharacters line {line_no}: key '{key}'"));
        };
        let Some(to) = single_char(value) else {
            return Err(format!("TSCharacters line {line_no}: value '{value}'"));
        };
        let (fu, tu) = (from as u32, to as u32);
        if fu < 128 {
            has_ascii = true;
        }
        if fu < 65536 && tu < 65536 && tu != 0 && tu != u32::from(ASTRAL_SENTINEL) {
            bmp_chars[fu as usize] = tu as u16;
        } else {
            if fu < 65536 {
                bmp_chars[fu as usize] = ASTRAL_SENTINEL;
            }
            astral_chars.insert(from, to);
        }
    }

    let mut phrase_pair_bloom = [0u64; 64];
    let mut bmp_groups: HashMap<u16, Vec<(String, String)>> = HashMap::new();
    let mut astral_phrases: HashMap<char, Vec<(String, String)>> = HashMap::new();
    let mut has_astral_phrases = false;
    for (line_no, key, value) in records(phrases, "TSPhrases")? {
        let Some(first) = key.chars().next() else {
            return Err(format!("TSPhrases line {line_no}: empty key"));
        };
        if key.chars().count() < 2 {
            return Err(format!("TSPhrases line {line_no}: short key '{key}'"));
        }
        let u = first as u32;
        if u < 128 {
            has_ascii = true;
        }
        if u > 0 && u < 65536 {
            let kb = key.as_bytes();
            let flen = first.len_utf8();
            if flen < kb.len() {
                let bn0 = kb[flen];
                let bn1 = if bn0 >= 0x80 {
                    kb.get(flen + 1).copied().unwrap_or(0)
                } else {
                    0
                };
                let (w, bit) = phrase_bloom_bit(u as usize, bn0, bn1);
                phrase_pair_bloom[w] |= bit;
            }
            bmp_groups
                .entry(u as u16)
                .or_default()
                .push((key.to_string(), value.to_string()));
        } else {
            has_astral_phrases = true;
            astral_phrases
                .entry(first)
                .or_default()
                .push((key.to_string(), value.to_string()));
        }
    }

    let cap = (bmp_groups.len().saturating_mul(2) + 8)
        .next_power_of_two()
        .max(16);
    let mask = cap - 1;
    let mut phrase_slots = vec![PhraseBucketSlot::default(); cap];
    let mut phrase_entries = Vec::new();
    let mut phrase_arena = Vec::new();

    for (lead_u16, mut list) in bmp_groups {
        list.sort_by(|a, b| {
            b.0.chars()
                .count()
                .cmp(&a.0.chars().count())
                .then_with(|| a.0.cmp(&b.0))
        });
        let start = phrase_entries.len() as u32;
        let len = list.len() as u16;
        for (k, v) in list {
            let key_off = phrase_arena.len() as u32;
            phrase_arena.extend_from_slice(k.as_bytes());
            let val_off = phrase_arena.len() as u32;
            phrase_arena.extend_from_slice(v.as_bytes());
            phrase_entries.push(PhraseEntry {
                key_off,
                key_len: k.len() as u16,
                val_off,
                val_len: v.len() as u16,
            });
        }
        let mut slot = ((usize::from(lead_u16)).wrapping_mul(0x9E37)) & mask;
        while phrase_slots[slot].key != 0 {
            slot = (slot + 1) & mask;
        }
        phrase_slots[slot] = PhraseBucketSlot {
            key: lead_u16,
            start,
            len,
        };
    }

    for list in astral_phrases.values_mut() {
        list.sort_by(|a, b| {
            b.0.chars()
                .count()
                .cmp(&a.0.chars().count())
                .then_with(|| a.0.cmp(&b.0))
        });
    }

    Ok(Simplifier {
        bmp_chars,
        astral_chars,
        phrase_pair_bloom,
        phrase_slots,
        phrase_slot_mask: mask,
        phrase_entries,
        phrase_arena,
        astral_phrases,
        has_astral_phrases,
        has_ascii,
    })
}

fn records<'a>(
    source: &'a str,
    table: &str,
) -> Result<impl Iterator<Item = (usize, &'a str, &'a str)> + 'a, String> {
    let mut parsed = Vec::new();
    for (index, raw_line) in source.lines().enumerate() {
        let line = raw_line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line_no = index + 1;
        let Some((key, values)) = line.split_once('\t') else {
            return Err(format!("{table} line {line_no}: missing tab"));
        };
        if key.is_empty() {
            return Err(format!("{table} line {line_no}: empty key"));
        }
        let Some(value) = values.split_whitespace().next() else {
            return Err(format!("{table} line {line_no}: empty value"));
        };
        parsed.push((line_no, key, value));
    }
    Ok(parsed.into_iter())
}

fn single_char(text: &str) -> Option<char> {
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) => Some(ch),
        _ => None,
    }
}

#[inline(always)]
fn lookup_bmp_phrase<'a>(
    simplifier: &'a Simplifier,
    lead: u16,
    rest: &[u8],
) -> Option<(usize, &'a [u8])> {
    let mask = simplifier.phrase_slot_mask;
    let mut slot = ((usize::from(lead)).wrapping_mul(0x9E37)) & mask;
    loop {
        let entry = simplifier.phrase_slots[slot];
        if entry.key == lead {
            let start = entry.start as usize;
            let end = start + usize::from(entry.len);
            let arena = &simplifier.phrase_arena;
            for pe in &simplifier.phrase_entries[start..end] {
                let k_off = pe.key_off as usize;
                let k_len = usize::from(pe.key_len);
                if rest.len() >= k_len && rest[..k_len] == arena[k_off..k_off + k_len] {
                    let v_off = pe.val_off as usize;
                    let v_len = usize::from(pe.val_len);
                    return Some((k_len, &arena[v_off..v_off + v_len]));
                }
            }
            return None;
        }
        if entry.key == 0 {
            return None;
        }
        slot = (slot + 1) & mask;
    }
}

/// Result of fast stack-buffered T2S conversion so callers distinguish
/// genuinely unchanged text from stack-overflow / non-3-byte fallback.
pub(crate) enum StackSimplify {
    Changed(usize),
    Unchanged,
    Fallback,
}

/// Fast stack-buffered T2S conversion for short ASR utterances (`<= 384` bytes):
/// writes directly into caller-provided `buf` (`>= 512` bytes) with zero TLS,
/// zero `RefCell`, and zero heap allocation.
pub(crate) fn simplify_into_stack(
    simplifier: &Simplifier,
    text: &str,
    buf: &mut [std::mem::MaybeUninit<u8>; 512],
) -> StackSimplify {
    let bytes = text.as_bytes();
    if bytes.len() > 384 || simplifier.has_ascii {
        return StackSimplify::Fallback;
    }
    let dst = buf.as_mut_ptr() as *mut u8;
    let mut changed = false;
    let mut run_start = 0usize;
    let mut w = 0usize;
    let mut pos = 0usize;

    while pos < bytes.len() {
        while pos + 8 <= bytes.len() {
            let word = u64::from_ne_bytes([
                bytes[pos],
                bytes[pos + 1],
                bytes[pos + 2],
                bytes[pos + 3],
                bytes[pos + 4],
                bytes[pos + 5],
                bytes[pos + 6],
                bytes[pos + 7],
            ]);
            if (word & 0x8080_8080_8080_8080) != 0 {
                break;
            }
            pos += 8;
        }
        while pos < bytes.len() && bytes[pos] < 0x80 {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }

        let b0 = bytes[pos];
        if (0xE0..=0xEF).contains(&b0) && pos + 2 < bytes.len() {
            let cp = ((u32::from(b0 & 0x0F) << 12)
                | (u32::from(bytes[pos + 1] & 0x3F) << 6)
                | u32::from(bytes[pos + 2] & 0x3F)) as usize;
            if pos + 3 < bytes.len() {
                let bn0 = bytes[pos + 3];
                let bn1 = if bn0 >= 0x80 {
                    bytes.get(pos + 4).copied().unwrap_or(0)
                } else {
                    0
                };
                let (bw, bbit) = phrase_bloom_bit(cp, bn0, bn1);
                if (simplifier.phrase_pair_bloom[bw] & bbit) != 0 {
                    if let Some((k_len, val)) =
                        lookup_bmp_phrase(simplifier, cp as u16, &bytes[pos..])
                    {
                        let copy_len = pos - run_start;
                        if w + copy_len + val.len() > 512 {
                            return StackSimplify::Fallback;
                        }
                        changed = true;
                        if copy_len > 0 {
                            // SAFETY: `w + copy_len <= 512`, non-overlapping stack buffer.
                            unsafe {
                                std::ptr::copy_nonoverlapping(
                                    bytes.as_ptr().add(run_start),
                                    dst.add(w),
                                    copy_len,
                                );
                            }
                            w += copy_len;
                        }
                        // SAFETY: `w + val.len() <= 512`, non-overlapping stack buffer.
                        unsafe {
                            std::ptr::copy_nonoverlapping(val.as_ptr(), dst.add(w), val.len());
                        }
                        w += val.len();
                        pos += k_len;
                        run_start = pos;
                        continue;
                    }
                }
            }
            let m = simplifier.bmp_chars[cp];
            if m == 0 {
                pos += 3;
                continue;
            }
            let copy_len = pos - run_start;
            if w + copy_len + 4 > 512 {
                return StackSimplify::Fallback;
            }
            changed = true;
            if copy_len > 0 {
                // SAFETY: `w + copy_len <= 512`, non-overlapping stack buffer.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        bytes.as_ptr().add(run_start),
                        dst.add(w),
                        copy_len,
                    );
                }
                w += copy_len;
            }
            if m >= 0x0800 && m != ASTRAL_SENTINEL {
                // SAFETY: `w + 3 <= 512`.
                unsafe {
                    *dst.add(w) = 0xE0 | ((m >> 12) as u8);
                    *dst.add(w + 1) = 0x80 | (((m >> 6) & 0x3F) as u8);
                    *dst.add(w + 2) = 0x80 | ((m & 0x3F) as u8);
                }
                w += 3;
            } else {
                let mapped = if m == ASTRAL_SENTINEL {
                    let first = char::from_u32(cp as u32).unwrap_or('\u{FFFD}');
                    simplifier.astral_chars.get(&first).copied().unwrap_or(first)
                } else {
                    char::from_u32(u32::from(m)).unwrap_or('\u{FFFD}')
                };
                let mut enc = [0u8; 4];
                let eb = mapped.encode_utf8(&mut enc).as_bytes();
                // SAFETY: `w + eb.len() <= 512`.
                unsafe {
                    std::ptr::copy_nonoverlapping(eb.as_ptr(), dst.add(w), eb.len());
                }
                w += eb.len();
            }
            pos += 3;
            run_start = pos;
            continue;
        }

        // Rare non-3-byte UTF-8 char (2-byte / 4-byte): fall back via `simplify_into_vec`
        // if any change occurs, or advance if unmapped.
        let rest = &text[pos..];
        let Some(first) = rest.chars().next() else {
            break;
        };
        let flen = first.len_utf8();
        let u = first as u32;
        if u < 65536 {
            if simplifier.bmp_chars[u as usize] != 0 || pos + flen < bytes.len() {
                return StackSimplify::Fallback;
            }
        } else if simplifier.has_astral_phrases || simplifier.astral_chars.contains_key(&first) {
            return StackSimplify::Fallback;
        }
        pos += flen;
    }

    if !changed {
        return StackSimplify::Unchanged;
    }
    let tail = bytes.len() - run_start;
    if w + tail > 512 {
        return StackSimplify::Fallback;
    }
    if tail > 0 {
        // SAFETY: `w + tail <= 512`, non-overlapping stack buffer.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr().add(run_start), dst.add(w), tail);
        }
        w += tail;
    }
    StackSimplify::Changed(w)
}

/// Simplifies `text` into a reusable `out: &mut Vec<u8>` buffer (zero heap
/// allocation when `out` already has capacity). Returns `true` if `out` was
/// written, or `false` if `text` is 100% unchanged.
pub(crate) fn simplify_into_vec(simplifier: &Simplifier, text: &str, out: &mut Vec<u8>) -> bool {
    let bytes = text.as_bytes();
    out.clear();
    let mut changed = false;
    let mut run_start = 0usize;
    let mut pos = 0usize;

    while pos < bytes.len() {
        if !simplifier.has_ascii {
            while pos + 8 <= bytes.len() {
                let word = u64::from_ne_bytes([
                    bytes[pos],
                    bytes[pos + 1],
                    bytes[pos + 2],
                    bytes[pos + 3],
                    bytes[pos + 4],
                    bytes[pos + 5],
                    bytes[pos + 6],
                    bytes[pos + 7],
                ]);
                if (word & 0x8080_8080_8080_8080) != 0 {
                    break;
                }
                pos += 8;
            }
            while pos < bytes.len() && bytes[pos] < 0x80 {
                pos += 1;
            }
            if pos >= bytes.len() {
                break;
            }
        }

        let b0 = bytes[pos];
        if (0xE0..=0xEF).contains(&b0) && pos + 2 < bytes.len() {
            let cp = ((u32::from(b0 & 0x0F) << 12)
                | (u32::from(bytes[pos + 1] & 0x3F) << 6)
                | u32::from(bytes[pos + 2] & 0x3F)) as usize;
            if pos + 3 < bytes.len() {
                let bn0 = bytes[pos + 3];
                let bn1 = if bn0 >= 0x80 {
                    bytes.get(pos + 4).copied().unwrap_or(0)
                } else {
                    0
                };
                let (bw, bbit) = phrase_bloom_bit(cp, bn0, bn1);
                if (simplifier.phrase_pair_bloom[bw] & bbit) != 0 {
                    if let Some((k_len, val)) =
                        lookup_bmp_phrase(simplifier, cp as u16, &bytes[pos..])
                    {
                        if !changed {
                            out.reserve(bytes.len() + 16);
                            changed = true;
                        }
                        if pos > run_start {
                            out.extend_from_slice(&bytes[run_start..pos]);
                        }
                        out.extend_from_slice(val);
                        pos += k_len;
                        run_start = pos;
                        continue;
                    }
                }
            }
            let m = simplifier.bmp_chars[cp];
            if m == 0 {
                pos += 3;
                continue;
            }
            if !changed {
                out.reserve(bytes.len() + 16);
                changed = true;
            }
            if pos > run_start {
                out.extend_from_slice(&bytes[run_start..pos]);
            }
            if m == ASTRAL_SENTINEL {
                let first = char::from_u32(cp as u32).unwrap_or('\u{FFFD}');
                let mapped = simplifier.astral_chars.get(&first).copied().unwrap_or(first);
                let mut enc = [0u8; 4];
                out.extend_from_slice(mapped.encode_utf8(&mut enc).as_bytes());
            } else if m >= 0x0800 {
                out.extend_from_slice(&[
                    0xE0 | ((m >> 12) as u8),
                    0x80 | (((m >> 6) & 0x3F) as u8),
                    0x80 | ((m & 0x3F) as u8),
                ]);
            } else {
                let mapped = char::from_u32(u32::from(m)).unwrap_or('\u{FFFD}');
                let mut enc = [0u8; 4];
                out.extend_from_slice(mapped.encode_utf8(&mut enc).as_bytes());
            }
            pos += 3;
            run_start = pos;
            continue;
        }

        let rest = &text[pos..];
        let Some(first) = rest.chars().next() else {
            break;
        };
        let flen = first.len_utf8();
        let u = first as u32;
        if u < 65536 {
            if pos + flen < bytes.len() {
                let bn0 = bytes[pos + flen];
                let bn1 = if bn0 >= 0x80 {
                    bytes.get(pos + flen + 1).copied().unwrap_or(0)
                } else {
                    0
                };
                let (bw, bbit) = phrase_bloom_bit(u as usize, bn0, bn1);
                if (simplifier.phrase_pair_bloom[bw] & bbit) != 0 {
                    if let Some((k_len, val)) =
                        lookup_bmp_phrase(simplifier, u as u16, &bytes[pos..])
                    {
                        if !changed {
                            out.reserve(bytes.len() + 16);
                            changed = true;
                        }
                        if pos > run_start {
                            out.extend_from_slice(&bytes[run_start..pos]);
                        }
                        out.extend_from_slice(val);
                        pos += k_len;
                        run_start = pos;
                        continue;
                    }
                }
            }
            let m = simplifier.bmp_chars[u as usize];
            if m != 0 {
                if !changed {
                    out.reserve(bytes.len() + 16);
                    changed = true;
                }
                if pos > run_start {
                    out.extend_from_slice(&bytes[run_start..pos]);
                }
                let mapped = if m == ASTRAL_SENTINEL {
                    simplifier.astral_chars.get(&first).copied().unwrap_or(first)
                } else {
                    char::from_u32(u32::from(m)).unwrap_or(first)
                };
                let mut enc = [0u8; 4];
                out.extend_from_slice(mapped.encode_utf8(&mut enc).as_bytes());
                pos += flen;
                run_start = pos;
                continue;
            }
        } else {
            if simplifier.has_astral_phrases {
                if let Some((key, value)) = simplifier
                    .astral_phrases
                    .get(&first)
                    .and_then(|list| list.iter().find(|(k, _)| rest.starts_with(k.as_str())))
                {
                    if !changed {
                        out.reserve(bytes.len() + 16);
                        changed = true;
                    }
                    if pos > run_start {
                        out.extend_from_slice(&bytes[run_start..pos]);
                    }
                    out.extend_from_slice(value.as_bytes());
                    pos += key.len();
                    run_start = pos;
                    continue;
                }
            }
            if let Some(&mapped) = simplifier.astral_chars.get(&first) {
                if !changed {
                    out.reserve(bytes.len() + 16);
                    changed = true;
                }
                if pos > run_start {
                    out.extend_from_slice(&bytes[run_start..pos]);
                }
                let mut enc = [0u8; 4];
                out.extend_from_slice(mapped.encode_utf8(&mut enc).as_bytes());
                pos += flen;
                run_start = pos;
                continue;
            }
        }
        pos += flen;
    }

    if changed && run_start < bytes.len() {
        out.extend_from_slice(&bytes[run_start..]);
    }
    changed
}

pub fn simplify_text(simplifier: &Simplifier, text: &str) -> String {
    let mut buf = Vec::new();
    if simplify_into_vec(simplifier, text, &mut buf) {
        // SAFETY: input and all OpenCC table outputs are valid UTF-8.
        unsafe { String::from_utf8_unchecked(buf) }
    } else {
        text.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_simplifier_normalizes_asr_transcripts() {
        let s = global();
        assert_eq!(
            simplify_text(s, "今天天氣不錯，打開瀏覽器"),
            "今天天气不错，打开浏览器"
        );
        assert_eq!(simplify_text(s, "乾隆乾杯"), "乾隆干杯");
        assert_eq!(simplify_text(s, "pure ascii 123"), "pure ascii 123");

        let custom = from_sources("\u{4E00}\t\u{20000}\n", "").unwrap();
        assert_eq!(simplify_text(&custom, "\u{4E00}"), "\u{20000}");

        // ASCII 2nd-char phrase followed by another char must not bloom-miss; ASCII-lead phrases work.
        let mixed = from_sources("", "乾A\t干A\nAB\tCD\n").unwrap();
        assert_eq!(simplify_text(&mixed, "乾AB"), "干AB");
        assert_eq!(simplify_text(&mixed, "xABy"), "xCDy");
    }
}
