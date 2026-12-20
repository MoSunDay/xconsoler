//! CJK-aware East Asian line wrapping helpers for voice transcript & reply blocks.

/// Collapses ASCII control characters and space runs into single spaces.
pub fn normalize_inline_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut pending_space = false;
    for ch in input.chars() {
        if ch.is_ascii_control() || ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    out
}

/// Conservative East Asian display column width (0 combining, 2 CJK/fullwidth/emoji, 1 narrow).
pub fn char_display_cols(ch: char) -> usize {
    let cp = ch as u32;
    if (0x0300..=0x036F).contains(&cp)
        || (0x200B..=0x200F).contains(&cp)
        || (0xFE00..=0xFE0F).contains(&cp)
        || cp == 0xFEFF
    {
        return 0;
    }
    if (0x1100..=0x115F).contains(&cp)
        || cp == 0x2014
        || cp == 0x2026
        || (0x2E80..=0x303E).contains(&cp)
        || (0x3040..=0xA4CF).contains(&cp)
        || (0xAC00..=0xD7A3).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
        || (0xFE10..=0xFE6F).contains(&cp)
        || (0xFF00..=0xFF60).contains(&cp)
        || (0xFFE0..=0xFFE6).contains(&cp)
        || (0x1F300..=0x1FAFF).contains(&cp)
        || (0x20000..=0x3FFFD).contains(&cp)
    {
        return 2;
    }
    1
}

pub fn text_display_cols(text: &str) -> usize {
    text.chars().map(char_display_cols).sum()
}

fn is_ascii_word(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '\'')
}

fn is_closing_punct(ch: char) -> bool {
    matches!(
        ch,
        ',' | '.'
            | '!'
            | '?'
            | ';'
            | ':'
            | ')'
            | ']'
            | '}'
            | '’'
            | '”'
            | '、'
            | '。'
            | '〉'
            | '》'
            | '」'
            | '』'
            | '】'
            | '！'
            | '）'
            | '，'
            | '：'
            | '；'
            | '？'
    )
}

fn trim_front_to_cols(s: &str, budget_cols: usize) -> String {
    let mut cols = text_display_cols(s);
    let mut byte_idx = 0usize;
    for (idx, ch) in s.char_indices() {
        if cols <= budget_cols {
            byte_idx = idx;
            break;
        }
        cols = cols.saturating_sub(char_display_cols(ch));
        byte_idx = idx + ch.len_utf8();
    }
    s[byte_idx..].trim_start_matches(' ').to_string()
}

fn trim_back_to_cols(s: &str, budget_cols: usize) -> String {
    let mut cols = 0usize;
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let w = char_display_cols(ch);
        if cols + w > budget_cols {
            break;
        }
        cols += w;
        end = idx + ch.len_utf8();
    }
    s[..end].trim_end_matches(' ').to_string()
}

/// Wraps UTF-8 text into display lines capped by `max_cols` and `max_lines`.
pub fn wrap_text_lines(
    text: &str,
    max_cols: usize,
    first_prefix_cols: usize,
    max_lines: usize,
    keep_tail: bool,
) -> Vec<String> {
    let clean = normalize_inline_text(text);
    if clean.is_empty() || max_lines == 0 {
        return Vec::new();
    }
    let safe_max = max_cols.max(6);
    let mut lines: Vec<String> = Vec::new();
    let bytes = clean.as_bytes();
    let mut pos = 0usize;

    while pos < clean.len() {
        while pos < clean.len() && bytes[pos] == b' ' {
            pos += 1;
        }
        if pos >= clean.len() {
            break;
        }
        let prefix = if lines.is_empty() {
            first_prefix_cols
        } else {
            0
        };
        let limit = safe_max.saturating_sub(prefix).max(4);
        let line_start = pos;
        let mut cols = 0usize;
        let mut last_space: Option<(usize, usize)> = None;

        while pos < clean.len() {
            let ch = clean[pos..].chars().next().expect("valid utf8");
            let w = char_display_cols(ch);
            if cols > 0 && cols + w > limit {
                if is_closing_punct(ch) && cols + w <= limit + 2 {
                    pos += ch.len_utf8();
                } else if is_ascii_word(ch) {
                    if let Some((sp_pos, sp_cols)) = last_space {
                        if sp_cols * 2 >= limit {
                            pos = sp_pos;
                        }
                    }
                }
                break;
            }
            if ch == ' ' {
                last_space = Some((pos, cols));
            }
            cols += w;
            pos += ch.len_utf8();
        }
        if pos == line_start {
            let ch = clean[pos..].chars().next().expect("valid utf8");
            pos += ch.len_utf8();
        }
        lines.push(clean[line_start..pos].trim_matches(' ').to_string());
    }

    if lines.len() > max_lines {
        const ELLIPSIS_COLS: usize = 2;
        if keep_tail {
            let drop_n = lines.len() - max_lines;
            lines.drain(..drop_n);
            let budget = safe_max
                .saturating_sub(first_prefix_cols)
                .saturating_sub(ELLIPSIS_COLS);
            let trimmed = trim_front_to_cols(&lines[0], budget);
            lines[0] = format!("…{trimmed}");
        } else {
            lines.truncate(max_lines);
            let last_prefix = if max_lines == 1 { first_prefix_cols } else { 0 };
            let budget = safe_max
                .saturating_sub(last_prefix)
                .saturating_sub(ELLIPSIS_COLS);
            let last = lines.last_mut().expect("non-empty");
            *last = format!("{}…", trim_back_to_cols(last, budget));
        }
    }
    lines
}
