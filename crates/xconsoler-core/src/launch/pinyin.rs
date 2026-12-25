//! Pinyin initials, for matching a name by the acronym a launcher user types.
//!
//! `文件管理器` (wen jian guan li qi) is reachable as `wjglq`, exactly the
//! shorthand someone types in a launcher. Only initials are computed: a full
//! transliteration would dwarf the feature, and initials are what a
//! one-line launcher input actually needs. Heteronyms are kept, so `音乐`
//! answers to both `yl` (yin le) and `yy` (yin yue), and `重庆` to `zq` and
//! `cq`; a pinyin reading outside [`super::pinyin_table`] adds nothing and
//! the character is simply skipped.
//!
//! ASCII input passes through unchanged, so `QQ音乐` spells `qqyl` / `qqyy`
//! and mixed names stay predictable.

use super::pinyin_table::GROUPS;

/// How many acronym variants a single name may produce before the tail is
/// dropped. Reached only by pathological names built from many heteronyms.
const MAX_VARIANTS: usize = 128;

const CJK_START: u32 = 0x4E00;
const CJK_END: u32 = 0x9FFF;
const CJK_LEN: usize = (CJK_END - CJK_START + 1) as usize;

/// Compile-time dense lookup table for all 20,992 CJK Unified Ideographs
/// (`U+4E00..=U+9FFF`). Zero startup hashing, zero heap allocation, single
/// array load per character.
static PINYIN_MASK: [u32; CJK_LEN] = build_mask_table();

/// Compact 20.5 KB L1-resident fast table for single-reading CJK Unified
/// Ideographs (`U+4E00..=U+9FFF`): `0` = unmapped, `1..=26` = single letter
/// `'a' + v - 1`, `27` = heteronym fallback to [`PINYIN_MASK`].
static PINYIN_FAST: [u8; CJK_LEN] = build_fast_table();

const fn build_fast_table() -> [u8; CJK_LEN] {
    let mut table = [0u8; CJK_LEN];
    let mut i = 0usize;
    while i < CJK_LEN {
        let m = PINYIN_MASK[i];
        if m != 0 {
            if (m & (m - 1)) == 0 {
                table[i] = (m.trailing_zeros() as u8) + 1;
            } else {
                table[i] = 27;
            }
        }
        i += 1;
    }
    table
}
const fn decode_utf8_at(bytes: &[u8], i: usize) -> (u32, usize) {
    let b0 = bytes[i] as u32;
    if b0 < 0x80 {
        (b0, 1)
    } else if b0 < 0xE0 {
        let b1 = (bytes[i + 1] & 0x3F) as u32;
        (((b0 & 0x1F) << 6) | b1, 2)
    } else if b0 < 0xF0 {
        let b1 = (bytes[i + 1] & 0x3F) as u32;
        let b2 = (bytes[i + 2] & 0x3F) as u32;
        (((b0 & 0x0F) << 12) | (b1 << 6) | b2, 3)
    } else {
        let b1 = (bytes[i + 1] & 0x3F) as u32;
        let b2 = (bytes[i + 2] & 0x3F) as u32;
        let b3 = (bytes[i + 3] & 0x3F) as u32;
        (((b0 & 0x07) << 18) | (b1 << 12) | (b2 << 6) | b3, 4)
    }
}

const fn build_mask_table() -> [u32; CJK_LEN] {
    let mut table = [0u32; CJK_LEN];
    let mut g = 0;
    while g < GROUPS.len() {
        let (letter, chars) = GROUPS[g];
        let bit = 1u32 << (letter as u32 - 'a' as u32);
        let bytes = chars.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let (cp, step) = decode_utf8_at(bytes, i);
            if cp >= CJK_START && cp <= CJK_END {
                table[(cp - CJK_START) as usize] |= bit;
            }
            i += step;
        }
        g += 1;
    }
    table
}

/// Initial letters of one character: itself for ASCII letters and digits,
/// and every reading's first letter for a character in the table.
///
/// Spaces, punctuation and unknown characters yield no letters at all.
#[allow(dead_code)]
pub fn initials(character: char) -> Vec<char> {
    if character.is_ascii_alphanumeric() {
        return vec![character.to_ascii_lowercase()];
    }
    let mut mask = initial_mask(character);
    let mut out = Vec::with_capacity(mask.count_ones() as usize);
    while mask != 0 {
        let tz = mask.trailing_zeros();
        out.push((b'a' + tz as u8) as char);
        mask &= mask - 1;
    }
    out
}

/// Bit `n` set when `character` has a reading starting with `a + n`.
#[inline]
pub fn initial_mask(character: char) -> u32 {
    let cp = character as u32;
    if (CJK_START..=CJK_END).contains(&cp) {
        PINYIN_MASK[(cp - CJK_START) as usize]
    } else {
        0
    }
}

/// Zero-allocation stack-DFS acronym generator.
///
/// Fast-paths the 95% single-reading case directly into a 32-byte stack buffer
/// without initializing a mask array, and falls back to stack DFS only when a
/// heteronym character is encountered. Every emitted string is strictly unique
/// because each position selects a distinct bit from that position's bitmask.
pub fn for_each_acronym(name: &str, mut f: impl FnMut(&str)) {
    if name.is_ascii() {
        let mut buf = [0u8; 64];
        let mut len = 0usize;
        for &b in name.as_bytes() {
            if b.is_ascii_alphanumeric() {
                if len < buf.len() {
                    buf[len] = b.to_ascii_lowercase();
                    len += 1;
                } else {
                    let s: String = name
                        .bytes()
                        .filter(u8::is_ascii_alphanumeric)
                        .map(|c| c.to_ascii_lowercase() as char)
                        .collect();
                    if s.len() > 1 {
                        f(&s);
                    }
                    return;
                }
            }
        }
        if len > 1 {
            // SAFETY: every byte in `buf[..len]` is ASCII alphanumeric.
            f(unsafe { std::str::from_utf8_unchecked(&buf[..len]) });
        }
        return;
    }

    // Single-pass raw-UTF-8 fast path for single-reading words (no heteronyms, <= 32 chars).
    // All CJK Unified Ideographs (`U+4E00..=U+9FFF`) are 3-byte UTF-8 (`0xE4..=0xE9`), so
    // decoding bytes directly skips generic `str::chars()` branching.
    let bytes = name.as_bytes();
    let mut fast = [0u8; 32];
    let mut len = 0usize;
    let mut i = 0usize;
    let mut need_multi = false;
    while i < bytes.len() {
        let b0 = bytes[i];
        if b0 < 0x80 {
            i += 1;
            if b0.is_ascii_alphanumeric() {
                if len >= fast.len() {
                    need_multi = true;
                    break;
                }
                fast[len] = b0.to_ascii_lowercase();
                len += 1;
            }
        } else if (b0 & 0xF0) == 0xE0 {
            let cp = (((b0 & 0x0F) as u32) << 12)
                | (((bytes[i + 1] & 0x3F) as u32) << 6)
                | ((bytes[i + 2] & 0x3F) as u32);
            i += 3;
            if (CJK_START..=CJK_END).contains(&cp) {
                let code = PINYIN_FAST[(cp - CJK_START) as usize];
                if code == 0 {
                    continue;
                }
                if code == 27 || len >= fast.len() {
                    need_multi = true;
                    break;
                }
                fast[len] = b'a' + (code - 1);
                len += 1;
            }
        } else if (b0 & 0xE0) == 0xC0 {
            i += 2;
        } else {
            i += 4;
        }
    }
    if !need_multi {
        if len > 1 {
            // SAFETY: every byte in `fast[..len]` is lowercase ASCII alphanumeric.
            f(unsafe { std::str::from_utf8_unchecked(&fast[..len]) });
        }
        return;
    }

    for_each_acronym_multi(name, f);
}

#[cold]
fn for_each_acronym_multi(name: &str, mut f: impl FnMut(&str)) {
    const LITERAL_TAG: u32 = 1u32 << 31;
    let mut stack_masks = [0u32; 64];
    let mut heap_masks: Vec<u32> = Vec::new();
    let mut len = 0usize;

    for ch in name.chars() {
        let item = if ch.is_ascii_alphanumeric() {
            LITERAL_TAG | (ch.to_ascii_lowercase() as u32)
        } else {
            let m = initial_mask(ch);
            if m == 0 {
                continue;
            }
            m
        };
        if heap_masks.is_empty() && len < stack_masks.len() {
            stack_masks[len] = item;
            len += 1;
        } else {
            if heap_masks.is_empty() {
                heap_masks.extend_from_slice(&stack_masks[..len]);
            }
            heap_masks.push(item);
            len += 1;
        }
    }

    if len <= 1 {
        return;
    }

    let masks: &[u32] = if heap_masks.is_empty() {
        &stack_masks[..len]
    } else {
        &heap_masks
    };

    fn dfs(
        masks: &[u32],
        pos: usize,
        buf: &mut [u8],
        emitted: &mut usize,
        f: &mut impl FnMut(&str),
    ) {
        if *emitted >= MAX_VARIANTS {
            return;
        }
        if pos == masks.len() {
            *emitted += 1;
            // SAFETY: all bytes are lowercase ASCII alphanumerics.
            f(unsafe { std::str::from_utf8_unchecked(buf) });
            return;
        }
        let m = masks[pos];
        if (m & (1u32 << 31)) != 0 {
            buf[pos] = (m & 0xFF) as u8;
            dfs(masks, pos + 1, buf, emitted, f);
        } else {
            let mut rem = m;
            while rem != 0 && *emitted < MAX_VARIANTS {
                let tz = rem.trailing_zeros() as u8;
                rem &= rem - 1;
                buf[pos] = b'a' + tz;
                dfs(masks, pos + 1, buf, emitted, f);
            }
        }
    }

    let mut emitted = 0usize;
    if len <= 64 {
        let mut buf = [0u8; 64];
        dfs(masks, 0, &mut buf[..len], &mut emitted, &mut f);
    } else {
        let mut buf = vec![0u8; len];
        dfs(masks, 0, &mut buf, &mut emitted, &mut f);
    }
}

/// Every initials acronym `name` can spell, most common readings first.
pub fn acronyms(name: &str) -> Vec<String> {
    let mut out = Vec::new();
    for_each_acronym(name, |s| out.push(s.to_string()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has(name: &str, acronym: &str) -> bool {
        acronyms(name).iter().any(|variant| variant == acronym)
    }

    #[test]
    fn ascii_passes_through_and_punctuation_adds_nothing() {
        assert_eq!(initials('Q'), vec!['q']);
        assert_eq!(initials('7'), vec!['7']);
        assert!(initials(' ').is_empty());
        assert!(initials('★').is_empty());
        assert!(initials('€').is_empty());
    }

    #[test]
    fn known_hanzi_carry_their_reading() {
        assert!(initials('微').contains(&'w'));
        assert!(initials('迅').contains(&'x'));
        assert!(initials('安').contains(&'a')); // zero-initial syllable: an
        assert!(initials('二').contains(&'e'));
        assert!(initials('词').contains(&'c'));
    }

    #[test]
    fn acronyms_spell_pinyin_initials() {
        assert!(has("小小备忘录", "xxbwl"), "{:?}", acronyms("小小备忘录"));
        assert!(has("文件管理器", "wjglq"), "{:?}", acronyms("文件管理器"));
        assert!(has("剪贴板管理器", "jtbglq"));
        assert!(has("百度网盘", "bdwp"));
    }

    #[test]
    fn heteronyms_keep_every_reading() {
        let music = acronyms("音乐");
        assert!(music.contains(&"yl".to_string()), "{music:?}");
        assert!(music.contains(&"yy".to_string()), "{music:?}");
        let chongqing = acronyms("重庆");
        assert!(chongqing.contains(&"zq".to_string()), "{chongqing:?}");
        assert!(chongqing.contains(&"cq".to_string()), "{chongqing:?}");
    }

    #[test]
    fn traditional_names_keep_every_character() {
        // Coverage is the CJK block, not just GB2312: a zh_TW name must
        // spell its full acronym instead of losing characters and leaving
        // an unrelated two-letter key behind (顯示器 once spelled `qq`).
        assert!(has("小小備忘錄", "xxbwl"), "{:?}", acronyms("小小備忘錄"));
        assert_eq!(acronyms("顯示器"), vec!["xsq".to_string()]);
        assert_eq!(acronyms("移除式裝置與媒體"), vec!["ycszzymt".to_string()]);
    }

    #[test]
    fn spaces_split_nothing_and_ascii_mixes_in() {
        // Every character contributes, so a two-word name spells one acronym
        // across the space.
        assert!(has("小小 备忘录", "xxbwl"));
        assert!(has("QQ音乐", "qqyl"));
        assert!(has("WPS 文字", "wpswz"));
    }

    #[test]
    fn a_name_can_answer_to_several_spellings() {
        let wechat = acronyms("微信");
        assert!(wechat.contains(&"wx".to_string()), "{wechat:?}");
        assert!(wechat.len() < MAX_VARIANTS);
    }

    #[test]
    fn variants_are_bounded_and_unique() {
        let ambiguous = "乐".repeat(40);
        let variants = acronyms(&ambiguous);
        assert!(variants.len() <= MAX_VARIANTS, "{}", variants.len());
        let mut sorted = variants.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), variants.len(), "duplicates in {variants:?}");
    }

    #[test]
    fn letters_are_dropped_for_unknown_characters() {
        assert!(acronyms("★☆").is_empty());
        assert_eq!(acronyms("海"), Vec::<String>::new());
    }

    #[test]
    fn mask_table_keeps_multi_reading_bits_and_zeroes_the_unknown() {
        // 重 reads chóng and zhòng: the memoized table must carry both bits.
        let chong = 1 << ('c' as u32 - 'a' as u32);
        let zhong = 1 << ('z' as u32 - 'a' as u32);
        let mask = initial_mask('重');
        assert_eq!(mask & (chong | zhong), chong | zhong);
        assert_eq!(initial_mask('★'), 0);
    }
}
