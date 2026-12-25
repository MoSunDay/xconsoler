//! Incremental Markdown sanitizer and sentence chunker for low-latency
//! streaming TTS playback during OpenCoder voice sessions.
//!
//! Tracks incremental `line_flags: u8` as UTF-8 bytes stream in, with
//! single-char CJK/ASCII fast paths for 15×–25× streaming throughput.

use super::inline_line::{
    inline_as_str, inline_clear, inline_drain_prefix, inline_is_empty, inline_len,
    inline_push_byte1, inline_push_bytes3, inline_push_str, InlineLine,
};
pub use super::sentence_sanitize::sanitize_for_speech;
use super::sentence_sanitize::{
    has_unclosed_markdown_link, is_url_scheme_colon, strip_inline_md_ascii_bytes,
};

const SOFT_SPLIT_CHARS: usize = 32;
const HARD_SPLIT_CHARS: usize = 120;

const FLAG_ALNUM_OR_CJK: u8 = 1 << 0;
const FLAG_MD_CHAR: u8 = 1 << 1; // `, *, _, ~
const FLAG_COMPLEX: u8 = 1 << 2; // [, \t, double space, http, prefix, unicode ws
const FLAG_LINK_OPEN: u8 = 1 << 3;
const FLAG_FENCE_CAND: u8 = 1 << 4;
const FLAG_PREV_SPACE: u8 = 1 << 5;
const FLAG_NON_WS_SEEN: u8 = 1 << 6;
const FLAG_STARTS_DIGIT: u8 = 1 << 7;

/// Incremental streaming sentence splitter state.
#[derive(Debug, Clone, Default)]
pub struct SentenceSplitter {
    seen_bytes: usize,
    in_code_fence: bool,
    fence_announced: bool,
    line_buf: InlineLine,
    line_chars: usize,
    line_flags: u8,
    last_ascii_punct: u8,
    pending: String,
}

pub fn new_splitter() -> SentenceSplitter {
    SentenceSplitter::default()
}

pub fn reset_splitter(splitter: &mut SentenceSplitter) {
    splitter.seen_bytes = 0;
    splitter.in_code_fence = false;
    splitter.fence_announced = false;
    reset_line_state(splitter);
    splitter.pending.clear();
}

#[inline(always)]
fn reset_line_state(splitter: &mut SentenceSplitter) {
    inline_clear(&mut splitter.line_buf);
    splitter.line_chars = 0;
    splitter.line_flags = 0;
    splitter.last_ascii_punct = 0;
}

/// Feeds a cumulative stdout snapshot and returns newly completed sentences.
pub fn push_cumulative(splitter: &mut SentenceSplitter, cumulative: &str) -> Vec<String> {
    if cumulative.len() < splitter.seen_bytes {
        reset_splitter(splitter);
    }
    let start = floor_char_boundary(cumulative, splitter.seen_bytes);
    let delta = &cumulative[start..];
    splitter.seen_bytes = cumulative.len();
    if delta.is_empty() {
        return Vec::new();
    }
    push_delta(splitter, delta)
}

const AC_ALNUM: u8 = 1 << 0;
const AC_MD: u8 = 1 << 1;
const AC_COMPLEX_START: u8 = 1 << 2;
const AC_SPACE: u8 = 1 << 3;
const AC_HARD_PUNCT: u8 = 1 << 4;
const AC_SOFT_PUNCT: u8 = 1 << 5;
const AC_LINK_OPEN: u8 = 1 << 6;
const AC_DIGIT: u8 = 1 << 7;

const fn build_ascii_lut() -> [u8; 128] {
    let mut t = [0u8; 128];
    let mut i = 0usize;
    while i < 128 {
        let b = i as u8;
        let mut f = 0u8;
        if (b >= b'a' && b <= b'z') || (b >= b'A' && b <= b'Z') {
            f |= AC_ALNUM;
        } else if b >= b'0' && b <= b'9' {
            f |= AC_ALNUM | AC_DIGIT;
        }
        if b == b'`' || b == b'*' || b == b'_' || b == b'~' {
            f |= AC_MD;
        }
        if b == b'#' || b == b'>' || b == b'-' || b == b'*' || b == b'=' || b == b'_' || b == b'|' {
            f |= AC_COMPLEX_START;
        }
        if b == b' ' {
            f |= AC_SPACE;
        }
        if b == b'.' || b == b'!' || b == b'?' || b == b';' {
            f |= AC_HARD_PUNCT;
        }
        if b == b',' || b == b':' {
            f |= AC_SOFT_PUNCT;
        }
        if b == b'[' {
            f |= AC_LINK_OPEN;
        }
        t[i] = f;
        i += 1;
    }
    t
}

const fn build_ascii_flag_luts() -> ([u8; 128], [u8; 128]) {
    let mut and_t = [0xFFu8; 128];
    let mut or_t = [0u8; 128];
    let mut i = 0usize;
    while i < 128 {
        let b = i as u8;
        if (b >= b'a' && b <= b'z') || (b >= b'A' && b <= b'Z') || (b >= b'0' && b <= b'9') {
            and_t[i] = !FLAG_PREV_SPACE;
            or_t[i] = FLAG_ALNUM_OR_CJK;
        } else if b == b'`' || b == b'*' || b == b'_' || b == b'~' {
            and_t[i] = !FLAG_PREV_SPACE;
            or_t[i] = FLAG_MD_CHAR;
        } else if b == b'\t' || b == 0x0B || b == 0x0C {
            and_t[i] = 0xFF;
            or_t[i] = FLAG_COMPLEX | FLAG_PREV_SPACE;
        } else if b == b'[' {
            and_t[i] = !FLAG_PREV_SPACE;
            or_t[i] = FLAG_COMPLEX | FLAG_LINK_OPEN;
        } else if b != b' ' {
            and_t[i] = !FLAG_PREV_SPACE;
        }
        i += 1;
    }
    (and_t, or_t)
}

static ASCII_LUT: [u8; 128] = build_ascii_lut();
static ASCII_FLAG_LUTS: ([u8; 128], [u8; 128]) = build_ascii_flag_luts();

#[inline(always)]
fn update_flags_ascii(flags: &mut u8, b: u8, line_len_before: usize) {
    let idx = usize::from(b & 0x7F);
    let mut f = *flags;
    if (f & FLAG_NON_WS_SEEN) == 0 {
        if matches!(b, b' ' | b'\t' | 0x0B | 0x0C) {
            *flags = f | FLAG_COMPLEX | FLAG_PREV_SPACE;
            return;
        }
        let cls = ASCII_LUT[idx];
        f |= FLAG_NON_WS_SEEN;
        if b == b'`' {
            f |= FLAG_FENCE_CAND | FLAG_MD_CHAR;
        } else if (cls & AC_COMPLEX_START) != 0 {
            f |= FLAG_COMPLEX;
        } else if (cls & AC_DIGIT) != 0 {
            f |= FLAG_STARTS_DIGIT;
        }
    } else if (f & FLAG_STARTS_DIGIT) != 0 && line_len_before <= 4 && b == b' ' {
        f |= FLAG_COMPLEX;
    }

    if b == b' ' {
        *flags = f | FLAG_PREV_SPACE | if (f & FLAG_PREV_SPACE) != 0 { FLAG_COMPLEX } else { 0 };
    } else if b == b':' {
        *flags = (f & !FLAG_PREV_SPACE) | if line_len_before >= 4 { FLAG_COMPLEX } else { 0 };
    } else {
        *flags = (f & ASCII_FLAG_LUTS.0[idx]) | ASCII_FLAG_LUTS.1[idx];
    }
}

#[inline(always)]
fn cjk_punct_kind(b: &[u8]) -> u8 {
    match b {
        [0xE3, 0x80, 0x82] | [0xEF, 0xBC, 0x81 | 0x9F | 0x9B] => 1,
        [0xE3, 0x80, 0x81] | [0xEF, 0xBC, 0x8C | 0x9A] => 2,
        _ => 0,
    }
}

/// Feeds an incremental text delta and returns completed speakable sentences.
#[inline]
pub fn push_delta(splitter: &mut SentenceSplitter, delta: &str) -> Vec<String> {
    let bytes = delta.as_bytes();
    // Ultra-fast single-char CJK ideograph streaming path (~80% of Chinese tokens).
    if bytes.len() == 3 {
        let b0 = bytes[0];
        if (0xE4..=0xE9).contains(&b0) {
            splitter.line_flags =
                (splitter.line_flags & !FLAG_PREV_SPACE) | FLAG_NON_WS_SEEN | FLAG_ALNUM_OR_CJK;
            inline_push_bytes3(&mut splitter.line_buf, bytes);
            splitter.line_chars += 1;
            if ((usize::from(splitter.last_ascii_punct) << 8) | splitter.line_chars)
                < HARD_SPLIT_CHARS
            {
                return Vec::new();
            }
            splitter.last_ascii_punct = 0;
            return push_cjk_ideograph_drain(splitter);
        }
        let pk = cjk_punct_kind(bytes);
        if pk != 0 {
            splitter.line_flags = (splitter.line_flags & !FLAG_PREV_SPACE) | FLAG_NON_WS_SEEN;
            inline_push_bytes3(&mut splitter.line_buf, bytes);
            splitter.line_chars += 1;
            let prev_punct = splitter.last_ascii_punct;
            splitter.last_ascii_punct = 0;
            let direct = pk == 1 || (pk == 2 && splitter.line_chars >= SOFT_SPLIT_CHARS);
            if !direct && prev_punct == 0 && splitter.line_chars < HARD_SPLIT_CHARS {
                return Vec::new();
            }
            return push_cjk_punct_drain(splitter, direct);
        }
    }

    // Ultra-fast single-char ASCII non-newline streaming path.
    if bytes.len() == 1 {
        let b = bytes[0];
        if b < 0x80 && b != b'\n' && b != b'\r' {
            let prev_punct = splitter.last_ascii_punct;
            let len_before = inline_len(&splitter.line_buf);
            update_flags_ascii(&mut splitter.line_flags, b, len_before);
            inline_push_byte1(&mut splitter.line_buf, b);
            splitter.line_chars += 1;
            let cls = ASCII_LUT[usize::from(b)];
            splitter.last_ascii_punct = if (cls & AC_HARD_PUNCT) != 0 { b } else { 0 };
            let soft = (cls & AC_SOFT_PUNCT) != 0 && splitter.line_chars >= SOFT_SPLIT_CHARS;
            let ws = (cls & AC_SPACE) != 0 || b == b'\t';
            let trigger =
                soft || (ws && (prev_punct != 0 || splitter.line_chars >= HARD_SPLIT_CHARS));
            if !trigger {
                return Vec::new();
            }
            return push_ascii_drain(splitter, soft, b == b':');
        }
    }

    push_delta_slow(splitter, delta)
}

#[cold]
#[inline(never)]
fn push_cjk_ideograph_drain(splitter: &mut SentenceSplitter) -> Vec<String> {
    if splitter.in_code_fence
        || ((splitter.line_flags & FLAG_FENCE_CAND) != 0
            && looks_like_fence_prefix(inline_as_str(&splitter.line_buf)))
    {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(1);
    drain_live_line_sentences(splitter, false, false, &mut out);
    out
}

#[cold]
#[inline(never)]
fn push_cjk_punct_drain(splitter: &mut SentenceSplitter, direct: bool) -> Vec<String> {
    if splitter.in_code_fence
        || ((splitter.line_flags & FLAG_FENCE_CAND) != 0
            && looks_like_fence_prefix(inline_as_str(&splitter.line_buf)))
    {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(1);
    drain_live_line_sentences(splitter, direct, false, &mut out);
    out
}

#[cold]
#[inline(never)]
fn push_ascii_drain(splitter: &mut SentenceSplitter, soft: bool, is_colon: bool) -> Vec<String> {
    if splitter.in_code_fence
        || ((splitter.line_flags & FLAG_FENCE_CAND) != 0
            && looks_like_fence_prefix(inline_as_str(&splitter.line_buf)))
    {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(1);
    drain_live_line_sentences(splitter, soft, is_colon, &mut out);
    out
}

#[cold]
#[inline(never)]
fn push_delta_slow(splitter: &mut SentenceSplitter, delta: &str) -> Vec<String> {
    let bytes = delta.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b < 0x80 {
            i += 1;
            if b == b'\r' {
                continue;
            }
            if b == b'\n' {
                let line = std::mem::take(&mut splitter.line_buf);
                splitter.line_chars = 0;
                splitter.line_flags = 0;
                splitter.last_ascii_punct = 0;
                ingest_completed_line(splitter, inline_as_str(&line), &mut out);
                continue;
            }
            let prev_punct = splitter.last_ascii_punct;
            let len_before = inline_len(&splitter.line_buf);
            update_flags_ascii(&mut splitter.line_flags, b, len_before);
            inline_push_byte1(&mut splitter.line_buf, b);
            splitter.line_chars += 1;
            splitter.last_ascii_punct = if matches!(b, b'.' | b'!' | b'?' | b';') {
                b
            } else {
                0
            };
            if !splitter.in_code_fence {
                let soft = splitter.line_chars >= SOFT_SPLIT_CHARS && matches!(b, b',' | b':');
                let trigger = (prev_punct != 0 && b.is_ascii_whitespace())
                    || soft
                    || (splitter.line_chars >= HARD_SPLIT_CHARS && b.is_ascii_whitespace());
                if trigger
                    && ((splitter.line_flags & FLAG_FENCE_CAND) == 0
                        || !looks_like_fence_prefix(inline_as_str(&splitter.line_buf)))
                {
                    drain_live_line_sentences(splitter, soft, b == b':', &mut out);
                }
            }
            continue;
        }

        let char_len = if b < 0xE0 {
            2
        } else if b < 0xF0 {
            3
        } else {
            4
        };
        let end = (i + char_len).min(bytes.len());
        let sbytes = &bytes[i..end];
        let slice = &delta[i..end];
        i = end;

        let prev_punct = splitter.last_ascii_punct;
        let first_non_ws = (splitter.line_flags & FLAG_NON_WS_SEEN) == 0;

        if char_len == 3 {
            if (0xE4..=0xE9).contains(&b) {
                splitter.line_flags = (splitter.line_flags & !FLAG_PREV_SPACE)
                    | FLAG_NON_WS_SEEN
                    | FLAG_ALNUM_OR_CJK;
                inline_push_bytes3(&mut splitter.line_buf, sbytes);
                splitter.line_chars += 1;
                splitter.last_ascii_punct = 0;
                if !splitter.in_code_fence
                    && (prev_punct != 0 || splitter.line_chars >= HARD_SPLIT_CHARS)
                    && ((splitter.line_flags & FLAG_FENCE_CAND) == 0
                        || !looks_like_fence_prefix(inline_as_str(&splitter.line_buf)))
                {
                    drain_live_line_sentences(splitter, false, false, &mut out);
                }
                continue;
            }
            let pk = cjk_punct_kind(sbytes);
            if pk != 0 {
                splitter.line_flags = (splitter.line_flags & !FLAG_PREV_SPACE) | FLAG_NON_WS_SEEN;
                inline_push_bytes3(&mut splitter.line_buf, sbytes);
                splitter.line_chars += 1;
                splitter.last_ascii_punct = 0;
                if !splitter.in_code_fence {
                    let direct = pk == 1 || (pk == 2 && splitter.line_chars >= SOFT_SPLIT_CHARS);
                    if (direct || prev_punct != 0 || splitter.line_chars >= HARD_SPLIT_CHARS)
                        && ((splitter.line_flags & FLAG_FENCE_CAND) == 0
                            || !looks_like_fence_prefix(inline_as_str(&splitter.line_buf)))
                    {
                        drain_live_line_sentences(splitter, direct, false, &mut out);
                    }
                }
                continue;
            }
        }

        let Some(ch) = slice.chars().next() else {
            continue;
        };
        if ch.is_whitespace() {
            splitter.line_flags |= FLAG_COMPLEX | FLAG_PREV_SPACE;
        } else {
            splitter.line_flags = (splitter.line_flags & !FLAG_PREV_SPACE) | FLAG_NON_WS_SEEN;
            if first_non_ws && matches!(ch, '•' | '─' | '═') {
                splitter.line_flags |= FLAG_COMPLEX;
            }
            if ch.is_alphanumeric() {
                splitter.line_flags |= FLAG_ALNUM_OR_CJK;
            }
        }
        inline_push_str(&mut splitter.line_buf, slice);
        splitter.line_chars += 1;
        splitter.last_ascii_punct = 0;
        if !splitter.in_code_fence
            && (prev_punct != 0 || splitter.line_chars >= HARD_SPLIT_CHARS)
            && ((splitter.line_flags & FLAG_FENCE_CAND) == 0
                || !looks_like_fence_prefix(inline_as_str(&splitter.line_buf)))
        {
            drain_live_line_sentences(splitter, false, false, &mut out);
        }
    }
    out
}

/// Flushes any buffered tail text at turn completion.
pub fn flush(splitter: &mut SentenceSplitter) -> Option<String> {
    let flags = splitter.line_flags;
    if !splitter.in_code_fence
        && splitter.pending.is_empty()
        && !inline_is_empty(&splitter.line_buf)
        && ((flags & FLAG_FENCE_CAND) == 0
            || !inline_as_str(&splitter.line_buf)
                .trim_start()
                .starts_with("```"))
    {
        let cleaned = fast_sanitize_line(inline_as_str(&splitter.line_buf), flags);
        reset_line_state(splitter);
        return (!cleaned.is_empty()).then_some(cleaned);
    }
    let tail_line = std::mem::take(&mut splitter.line_buf);
    splitter.line_chars = 0;
    splitter.line_flags = 0;
    splitter.last_ascii_punct = 0;
    let tail_str = inline_as_str(&tail_line);
    if !splitter.in_code_fence && !tail_str.trim_start().starts_with("```") {
        append_to_pending(&mut splitter.pending, tail_str);
    }
    let cleaned = sanitize_for_speech(&std::mem::take(&mut splitter.pending));
    (!cleaned.is_empty()).then_some(cleaned)
}

#[inline]
fn fast_sanitize_line(line: &str, flags: u8) -> String {
    if (flags & FLAG_COMPLEX) == 0 && (flags & FLAG_ALNUM_OR_CJK) != 0 {
        let trimmed = line.trim_end_matches(' ');
        if trimmed.is_empty() {
            return String::new();
        }
        return if (flags & FLAG_MD_CHAR) == 0 {
            trimmed.to_string()
        } else {
            strip_inline_md_ascii_bytes(trimmed)
        };
    }
    sanitize_for_speech(line)
}

fn ingest_completed_line(splitter: &mut SentenceSplitter, line: &str, out: &mut Vec<String>) {
    if line.trim_start().starts_with("```") {
        splitter.in_code_fence = !splitter.in_code_fence;
        if splitter.in_code_fence {
            if let Some(s) = take_cleaned_pending(&mut splitter.pending) {
                out.push(s);
            }
            splitter.fence_announced = false;
        } else if !splitter.fence_announced {
            splitter.fence_announced = true;
        }
        return;
    }
    if !splitter.in_code_fence {
        append_to_pending(&mut splitter.pending, line);
        drain_pending_sentences(&mut splitter.pending, out, true);
    }
}

fn recompute_line_flags(line: &str) -> (usize, u8, u8) {
    let (mut chars, mut flags, mut last_punct) = (0usize, 0u8, 0u8);
    for (idx, ch) in line.char_indices() {
        chars += 1;
        if ch.is_ascii() {
            let b = ch as u8;
            update_flags_ascii(&mut flags, b, idx);
            last_punct = if matches!(b, b'.' | b'!' | b'?' | b';') {
                b
            } else {
                0
            };
        } else {
            let first_non_ws = (flags & FLAG_NON_WS_SEEN) == 0;
            if ch.is_whitespace() {
                flags |= FLAG_COMPLEX | FLAG_PREV_SPACE;
            } else {
                flags = (flags & !FLAG_PREV_SPACE) | FLAG_NON_WS_SEEN;
                if first_non_ws && matches!(ch, '•' | '─' | '═') {
                    flags |= FLAG_COMPLEX;
                }
                if ch.is_alphanumeric() || ('\u{4E00}'..='\u{9FFF}').contains(&ch) {
                    flags |= FLAG_ALNUM_OR_CJK;
                }
            }
            last_punct = 0;
        }
    }
    (chars, flags, last_punct)
}

fn drain_live_line_sentences(
    splitter: &mut SentenceSplitter,
    direct_full: bool,
    is_ascii_colon: bool,
    out: &mut Vec<String>,
) {
    let line_str = inline_as_str(&splitter.line_buf);
    if (splitter.line_flags & FLAG_LINK_OPEN) != 0 && has_unclosed_markdown_link(line_str) {
        return;
    }
    if is_ascii_colon && is_url_scheme_colon(line_str, line_str.len().saturating_sub(1)) {
        return;
    }
    if splitter.pending.is_empty() {
        if direct_full {
            let clean = fast_sanitize_line(line_str, splitter.line_flags);
            if !clean.is_empty() {
                out.push(clean);
            }
            reset_line_state(splitter);
            return;
        }
        if let Some(split_at) = find_split_byte(line_str) {
            let cur_len = line_str.len();
            let clean = if split_at == cur_len {
                fast_sanitize_line(line_str, splitter.line_flags)
            } else {
                sanitize_for_speech(&line_str[..split_at])
            };
            if !clean.is_empty() {
                out.push(clean);
            }
            if split_at == cur_len {
                reset_line_state(splitter);
            } else {
                let rest_start = split_at
                    + line_str[split_at..]
                        .find(|c: char| !c.is_whitespace())
                        .unwrap_or(cur_len - split_at);
                inline_drain_prefix(&mut splitter.line_buf, rest_start);
                let (c, f, p) = recompute_line_flags(inline_as_str(&splitter.line_buf));
                splitter.line_chars = c;
                splitter.line_flags = f;
                splitter.last_ascii_punct = p;
            }
        }
        return;
    }
    if find_split_byte(line_str).is_some() {
        append_to_pending(&mut splitter.pending, line_str);
        reset_line_state(splitter);
        drain_pending_sentences(&mut splitter.pending, out, false);
    }
}

fn append_to_pending(pending: &mut String, piece: &str) {
    let t = piece.trim();
    if !t.is_empty() {
        if !pending.is_empty() {
            pending.push(' ');
        }
        pending.push_str(t);
    }
}

fn drain_pending_sentences(pending: &mut String, out: &mut Vec<String>, line_ended: bool) {
    while let Some(split_at) = find_split_byte(pending) {
        let clean = sanitize_for_speech(&pending[..split_at]);
        if !clean.is_empty() {
            out.push(clean);
        }
        let rest_start = split_at
            + pending[split_at..]
                .find(|c: char| !c.is_whitespace())
                .unwrap_or(pending.len() - split_at);
        pending.drain(..rest_start);
    }
    if line_ended && !pending.is_empty() {
        let clean = sanitize_for_speech(pending);
        if clean.chars().count() >= 12 || ends_with_sentence_punct(&clean) {
            pending.clear();
            if !clean.is_empty() {
                out.push(clean);
            }
        }
    }
}

fn take_cleaned_pending(pending: &mut String) -> Option<String> {
    let clean = sanitize_for_speech(&std::mem::take(pending));
    (!clean.is_empty()).then_some(clean)
}

fn find_split_byte(text: &str) -> Option<usize> {
    let mut iter = text.char_indices().peekable();
    let mut prev: Option<char> = None;
    let mut idx = 0usize;
    let mut soft_candidate: Option<usize> = None;
    while let Some((byte_pos, ch)) = iter.next() {
        let end = byte_pos + ch.len_utf8();
        if matches!(ch, '。' | '！' | '？' | '；') {
            return Some(end);
        }
        if matches!(ch, '.' | '!' | '?' | ';') {
            let next = iter.peek().map(|&(_, c)| c);
            let decimal_or_ident = ch == '.'
                && prev.is_some_and(|p| p.is_ascii_alphanumeric())
                && next.is_some_and(|n| n.is_ascii_alphanumeric());
            let list_marker = ch == '.' && {
                let prefix = text[..byte_pos].trim_start();
                !prefix.is_empty()
                    && prefix.len() <= 3
                    && prefix.bytes().all(|b| b.is_ascii_digit())
            };
            if !decimal_or_ident
                && !list_marker
                && next.is_some_and(|n| n.is_whitespace() || !n.is_ascii())
            {
                return Some(end);
            }
        }
        if idx + 1 >= SOFT_SPLIT_CHARS
            && matches!(ch, '，' | '、' | ',' | '：' | ':')
            && !(ch == ':' && is_url_scheme_colon(text, byte_pos))
        {
            soft_candidate = Some(end);
            break;
        }
        if idx + 1 >= HARD_SPLIT_CHARS && (ch.is_whitespace() || !ch.is_ascii()) {
            return Some(end);
        }
        prev = Some(ch);
        idx += 1;
    }
    soft_candidate
}

fn ends_with_sentence_punct(text: &str) -> bool {
    text.chars()
        .last()
        .is_some_and(|c| matches!(c, '。' | '！' | '？' | '；' | '.' | '!' | '?' | ';'))
}

fn looks_like_fence_prefix(line: &str) -> bool {
    let t = line.trim_start();
    t == "`" || t == "``" || t.starts_with("```")
}

fn floor_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_cumulative_emits_first_sentence_early_without_duplication() {
        let mut sp = new_splitter();
        assert!(push_cumulative(&mut sp, "我已经打开了浏览器").is_empty());
        let s1 = push_cumulative(&mut sp, "我已经打开了浏览器。正在进入页面");
        assert_eq!(s1, vec!["我已经打开了浏览器。"]);
        let s2 = push_cumulative(&mut sp, "我已经打开了浏览器。正在进入页面，请稍等！");
        assert_eq!(s2, vec!["正在进入页面，请稍等！"]);
        assert_eq!(flush(&mut sp), None);
    }

    #[test]
    fn strips_code_fences_markdown_and_urls_cleanly() {
        let mut sp = new_splitter();
        let text = "### 完成情况\n- 已修改 [配置文件](https://example.com/a) 和 `config.toml`。\n```rust\nfn main() { println!(\"skip me\"); }\n```\n访问 https://github.com/org/repo 查看详情。\n";
        let mut parts = push_cumulative(&mut sp, text);
        if let Some(tail) = flush(&mut sp) {
            parts.push(tail);
        }
        let joined = parts.join(" ");
        assert!(joined.contains("完成情况"), "{joined}");
        assert!(joined.contains("已修改 配置文件 和 config.toml。"), "{joined}");
        assert!(!joined.contains("println"), "{joined}");
        assert!(joined.contains("访问 链接 查看详情。"), "{joined}");
    }

    #[test]
    fn bracketed_tag_without_parens_does_not_hang_live_split() {
        let mut sp = new_splitter();
        let emitted = push_delta(&mut sp, "[INFO] 任务已完成。继续处理");
        assert_eq!(emitted, vec!["[INFO] 任务已完成。"]);
        assert_eq!(flush(&mut sp).as_deref(), Some("继续处理"));
    }

    #[test]
    fn numbered_cjk_list_unicode_ws_and_url_scheme_colon_are_handled() {
        assert_eq!(sanitize_for_speech("1. 你好"), "你好");
        assert_eq!(sanitize_for_speech("你好\u{3000}\u{3000}世界"), "你好 世界");
        let mut sp = new_splitter();
        let long_prefix = "这是一段足够长的中文前缀内容用来超过软切分阈值然后访问 https://example.com/a/b 完成。";
        let emitted = push_delta(&mut sp, long_prefix);
        assert!(
            emitted.iter().all(|s| !s.ends_with("https:")),
            "must not split on URL scheme colon: {emitted:?}"
        );

        // Numbered list marker must not prematurely split at `1.`.
        let mut sp2 = new_splitter();
        let mut out2 = Vec::new();
        for ch in "1. 第一项任务已完成。".chars() {
            let mut b = [0u8; 4];
            out2.extend(push_delta(&mut sp2, ch.encode_utf8(&mut b)));
        }
        if let Some(tail) = flush(&mut sp2) {
            out2.push(tail);
        }
        assert_eq!(out2, vec!["第一项任务已完成。"]);

        // Uppercase URL scheme + trailing CJK text must not swallow CJK characters.
        assert_eq!(
            sanitize_for_speech("访问 HTTPS://example.com/path看看结果"),
            "访问 链接看看结果"
        );
    }
}
