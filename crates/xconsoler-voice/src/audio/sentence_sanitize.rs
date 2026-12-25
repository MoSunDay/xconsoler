//! Pure Markdown sanitization and URL/link detection helpers for
//! [`super::sentence_split`].

use std::borrow::Cow;

/// Strips `` ` ``, `*`, `_`, `~` and collapses any resulting double ASCII spaces
/// in a single byte-span pass (guaranteed valid UTF-8 since only ASCII bytes are removed).
pub(super) fn strip_inline_md_ascii_bytes(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut span_start = 0usize;
    let mut prev_space = true;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'`' | b'*' | b'_' | b'~' => {
                if i > span_start {
                    out.extend_from_slice(&bytes[span_start..i]);
                }
                span_start = i + 1;
            }
            b' ' => {
                if prev_space {
                    if i > span_start {
                        out.extend_from_slice(&bytes[span_start..i]);
                    }
                    span_start = i + 1;
                } else {
                    prev_space = true;
                }
            }
            _ => prev_space = false,
        }
    }
    if span_start < bytes.len() {
        out.extend_from_slice(&bytes[span_start..]);
    }
    while out.last() == Some(&b' ') {
        out.pop();
    }
    // SAFETY: `s` is valid UTF-8 and we only omitted single ASCII bytes (`< 0x80`).
    unsafe { String::from_utf8_unchecked(out) }
}

/// Cleans Markdown syntax, links, bare URLs, and decorative symbols into spoken text.
pub fn sanitize_for_speech(raw: &str) -> String {
    let trimmed_raw = raw.trim();
    if trimmed_raw.is_empty() {
        return String::new();
    }
    if is_plain_clean_speech(trimmed_raw) {
        return trimmed_raw.to_string();
    }
    let stripped_links: Cow<'_, str> = if raw.contains("](") {
        Cow::Owned(rewrite_markdown_links(raw))
    } else {
        Cow::Borrowed(raw)
    };
    let stripped_urls: Cow<'_, str> = if find_http_url_start(&stripped_links).is_some() {
        Cow::Owned(replace_bare_urls(&stripped_links))
    } else {
        stripped_links
    };
    let mut cleaned = String::with_capacity(stripped_urls.len());
    let mut prev_space = true;
    let mut speakable = false;
    for line in stripped_urls.lines() {
        let trimmed = strip_line_markdown_prefix(line.trim());
        if trimmed.is_empty() || is_decorative_rule(trimmed) {
            continue;
        }
        if !cleaned.is_empty() && !prev_space {
            cleaned.push(' ');
            prev_space = true;
        }
        for ch in trimmed.chars() {
            match ch {
                '`' | '*' | '_' | '~' => {}
                c if c.is_whitespace() => {
                    if !prev_space {
                        cleaned.push(' ');
                        prev_space = true;
                    }
                }
                c => {
                    if !speakable && (c.is_alphanumeric() || ('\u{4E00}'..='\u{9FFF}').contains(&c))
                    {
                        speakable = true;
                    }
                    cleaned.push(c);
                    prev_space = false;
                }
            }
        }
    }
    if !speakable {
        return String::new();
    }
    let trimmed_end = cleaned.trim_end().len();
    cleaned.truncate(trimmed_end);
    cleaned
}

pub(super) fn has_unclosed_markdown_link(line: &str) -> bool {
    let Some(open) = line.rfind('[') else {
        return false;
    };
    let tail = &line[open + 1..];
    if tail.len() > 120 {
        return false;
    }
    match tail.find(']') {
        None => true,
        Some(close_bracket) => {
            let after = &tail[close_bracket + 1..];
            after.starts_with('(') && !after.contains(')')
        }
    }
}

pub(super) fn is_url_scheme_colon(text: &str, colon_byte_pos: usize) -> bool {
    let prefix = &text.as_bytes()[..colon_byte_pos];
    let tail_matches = |pat: &[u8]| {
        prefix.len() >= pat.len()
            && prefix[prefix.len() - pat.len()..].eq_ignore_ascii_case(pat)
            && (prefix.len() == pat.len()
                || !prefix[prefix.len() - pat.len() - 1].is_ascii_alphanumeric())
    };
    tail_matches(b"http") || tail_matches(b"https")
}

fn is_plain_clean_speech(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty()
        || matches!(bytes[0], b'#' | b'>' | b'-' | b'*' | b'=' | b'_' | b'|')
        || s.starts_with("• ")
        || s.starts_with('─')
        || s.starts_with('═')
        || (bytes[0].is_ascii_digit()
            && bytes[..bytes.len().min(5)].windows(2).any(|w| w == b". "))
    {
        return false;
    }
    let mut prev_space = false;
    let mut has_alnum_or_cjk = false;
    let mut maybe_unicode_ws = false;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'\n' | b'\r' | b'\t' | 0x0B | 0x0C | b'`' | b'*' | b'_' | b'~' | b'[' => return false,
            b' ' => {
                if prev_space {
                    return false;
                }
                prev_space = true;
            }
            b'h' | b'H' => {
                let tail = &bytes[i..];
                if (tail.len() >= 7 && tail[..7].eq_ignore_ascii_case(b"http://"))
                    || (tail.len() >= 8 && tail[..8].eq_ignore_ascii_case(b"https://"))
                {
                    return false;
                }
                prev_space = false;
                has_alnum_or_cjk = true;
            }
            0xC2 | 0xE1 | 0xE2 | 0xE3 => {
                maybe_unicode_ws = true;
                prev_space = false;
            }
            _ => {
                prev_space = false;
                if b.is_ascii_alphanumeric() || (0xE4..=0xE9).contains(&b) {
                    has_alnum_or_cjk = true;
                }
            }
        }
    }
    (!maybe_unicode_ws || !s.chars().any(|c| c != ' ' && c.is_whitespace())) && has_alnum_or_cjk
}

fn strip_line_markdown_prefix(line: &str) -> &str {
    let mut s = line.trim_start_matches(['#', '>', ' ']);
    if let Some(rest) = s
        .strip_prefix("- ")
        .or_else(|| s.strip_prefix("* "))
        .or_else(|| s.strip_prefix("• "))
    {
        s = rest;
    } else if let Some(dot) = s.find(". ") {
        if dot > 0 && dot <= 3 && s[..dot].bytes().all(|b| b.is_ascii_digit()) {
            s = &s[dot + 2..];
        }
    }
    s.trim()
}

fn is_decorative_rule(line: &str) -> bool {
    line.chars().count() >= 3
        && line
            .chars()
            .all(|c| matches!(c, '-' | '=' | '_' | '*' | '|' | '─' | '═'))
}

fn rewrite_markdown_links(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        if let Some(mid) = after_open.find("](") {
            let after_mid = &after_open[mid + 2..];
            if let Some(close) = after_mid.find(')') {
                out.push_str(&after_open[..mid]);
                rest = &after_mid[close + 1..];
                continue;
            }
        }
        out.push('[');
        rest = after_open;
    }
    out.push_str(rest);
    out
}

fn find_http_url_start(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i + 7 <= bytes.len() {
        if bytes[i] == b'h' || bytes[i] == b'H' {
            let tail = &bytes[i..];
            if (tail.len() >= 7 && tail[..7].eq_ignore_ascii_case(b"http://"))
                || (tail.len() >= 8 && tail[..8].eq_ignore_ascii_case(b"https://"))
            {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn replace_bare_urls(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    loop {
        let Some(idx) = find_http_url_start(rest) else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..idx]);
        let tail = &rest[idx..];
        let end = tail
            .find(|c: char| {
                c.is_whitespace() || !c.is_ascii() || matches!(c, ')' | ']' | '>' | '"' | '\'')
            })
            .unwrap_or(tail.len());
        out.push_str("链接");
        rest = &tail[end..];
    }
    out
}
