//! Case-insensitive subsequence fuzzy scoring.
//!
//! Scoring rules (applied per matched needle character):
//!
//! * +3 for every matched character
//! * +1 extra when the hit directly follows the previous hit (consecutive)
//! * +5 extra when the hit starts a word (previous haystack char is a space,
//!   `-`, `_`, `/`, `.`, or the haystack start)
//! * +8 extra when the haystack starts with the whole needle
//!   (case-insensitive)
//!
//! A non-matching needle yields `None`; an empty needle yields `Some(0)`.

#[inline(always)]
fn ascii_pair(b: u8) -> (u8, u8) {
    let lo = b.to_ascii_lowercase();
    if lo.is_ascii_lowercase() {
        (lo, lo - 32)
    } else {
        (lo, lo)
    }
}

/// Fast case-insensitive subsequence check with zero heap allocations.
#[inline]
pub fn is_subsequence(needle: &str, haystack: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.is_ascii() && haystack.is_ascii() {
        let nb = needle.as_bytes();
        let hb = haystack.as_bytes();
        if nb.len() > hb.len() {
            return false;
        }
        let mut hi = 0usize;
        let hlen = hb.len();
        let nlen = nb.len();
        for (ni, &nc) in nb.iter().enumerate() {
            if hlen - hi < nlen - ni {
                return false;
            }
            let (lo, up) = ascii_pair(nc);
            let mut found = false;
            while hi < hlen {
                let b = hb[hi];
                hi += 1;
                if b == lo || b == up {
                    found = true;
                    break;
                }
            }
            if !found {
                return false;
            }
        }
        return true;
    }
    let mut h_chars = haystack.chars();
    for nc in needle.chars() {
        if !h_chars.any(|hc| hc.to_lowercase().eq(nc.to_lowercase())) {
            return false;
        }
    }
    true
}

/// Score `needle` against `haystack` (both compared case-insensitively) with
/// zero heap allocations and a single-pass ASCII byte fast path.
pub fn score(needle: &str, haystack: &str) -> Option<i32> {
    if needle.is_empty() {
        return Some(0);
    }

    if needle.is_ascii() && haystack.is_ascii() {
        let nb = needle.as_bytes();
        let hb = haystack.as_bytes();
        let nlen = nb.len();
        let hlen = hb.len();
        if nlen > hlen {
            return None;
        }
        let mut total = if hb[..nlen].eq_ignore_ascii_case(nb) {
            8i32
        } else {
            0i32
        };
        let mut hi = 0usize;
        let mut prev_hit = usize::MAX;
        for (ni, &nc) in nb.iter().enumerate() {
            if hlen - hi < nlen - ni {
                return None;
            }
            let (lo, up) = ascii_pair(nc);
            let mut found = usize::MAX;
            while hi < hlen {
                let b = hb[hi];
                if b == lo || b == up {
                    found = hi;
                    hi += 1;
                    break;
                }
                hi += 1;
            }
            if found == usize::MAX {
                return None;
            }
            let mut s = 3i32;
            if found > 0 && prev_hit.wrapping_add(1) == found {
                s += 1;
            }
            if found == 0 || matches!(hb[found - 1], b' ' | b'-' | b'_' | b'/' | b'.') {
                s += 5;
            }
            total += s;
            prev_hit = found;
        }
        return Some(total);
    }

    let mut is_prefix = true;
    let mut h_pref = haystack.chars();
    for nc in needle.chars() {
        match h_pref.next() {
            Some(hc) if hc.to_lowercase().eq(nc.to_lowercase()) => {}
            _ => {
                is_prefix = false;
                break;
            }
        }
    }
    let mut total = if is_prefix { 8i32 } else { 0i32 };

    let mut h_chars = haystack.chars().enumerate();
    let mut prev_hit: Option<usize> = None;
    let mut prev_char: Option<char> = None;
    for nc in needle.chars() {
        let mut matched = None;
        for (pos, hc) in h_chars.by_ref() {
            let before = prev_char;
            prev_char = Some(hc);
            if hc.to_lowercase().eq(nc.to_lowercase()) {
                matched = Some((pos, before));
                break;
            }
        }
        let (pos, before) = matched?;
        let mut s = 3i32;
        if let Some(prev) = prev_hit {
            if pos == prev + 1 {
                s += 1; // consecutive hit
            }
        }
        if pos == 0 || matches!(before, Some(' ' | '-' | '_' | '/' | '.')) {
            s += 5; // word start
        }
        total += s;
        prev_hit = Some(pos);
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_match_returns_none() {
        assert_eq!(score("zzz", "browser br"), None);
        assert_eq!(score("rx", "browser"), None); // order must be respected
    }

    #[test]
    fn empty_needle_returns_zero() {
        assert_eq!(score("", "anything"), Some(0));
    }

    #[test]
    fn matching_is_case_insensitive() {
        assert_eq!(score("br", "browser br"), score("BR", "Browser BR"));
        assert!(score("Br", "BROWSER").is_some());
    }

    #[test]
    fn consecutive_hits_beat_jumps() {
        // 'ab' in "xab": a at 1 (3), b at 2 (3+1) = 7
        assert_eq!(score("ab", "xab"), Some(7));
        // 'ab' in "xaxb": a at 1 (3), b at 3 (3) = 6
        assert_eq!(score("ab", "xaxb"), Some(6));
        assert!(score("ab", "xab") > score("ab", "xaxb"));
    }

    #[test]
    fn word_start_bonus() {
        // 'f' follows '-' in "my-file": 3 + 5
        assert_eq!(score("f", "my-file"), Some(8));
        // 'l' is mid-word: 3
        assert_eq!(score("l", "my-file"), Some(3));
        // 'a' after a space: 3 + 5
        assert_eq!(score("g", "say go"), Some(8));
        // greedy matching: first 'a' in "say alpha" is mid-word, so no bonus
        assert_eq!(score("a", "say alpha"), Some(3));
        // leading char counts as word start AND triggers prefix bonus:
        // m(3+5) + prefix(8) = 16
        assert_eq!(score("m", "my-file"), Some(16));
    }

    #[test]
    fn prefix_bonus_stacks() {
        // "my" is a prefix of "my-file": m(3+5) + y(3+1) + prefix(8) = 20
        assert_eq!(score("my", "my-file"), Some(20));
        assert!(score("my", "my-file") > score("my", "say my-file"));
    }
}
