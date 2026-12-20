//! Incremental Markdown sanitizer and sentence chunker for low-latency
//! streaming TTS playback during OpenCoder voice sessions.

const SOFT_SPLIT_CHARS: usize = 32;
const HARD_SPLIT_CHARS: usize = 120;

/// Incremental streaming sentence splitter state.
#[derive(Debug, Clone, Default)]
pub struct SentenceSplitter {
    seen_bytes: usize,
    in_code_fence: bool,
    fence_announced: bool,
    line_buf: String,
    pending: String,
}

/// Initializes a fresh [`SentenceSplitter`].
pub fn new_splitter() -> SentenceSplitter {
    SentenceSplitter::default()
}

/// Resets `splitter` for a new OpenCoder turn.
pub fn reset_splitter(splitter: &mut SentenceSplitter) {
    *splitter = SentenceSplitter::default();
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

/// Feeds an incremental text delta and returns completed speakable sentences.
pub fn push_delta(splitter: &mut SentenceSplitter, delta: &str) -> Vec<String> {
    let mut out = Vec::new();
    for ch in delta.chars() {
        if ch == '\r' {
            continue;
        }
        if ch == '\n' {
            let line = std::mem::take(&mut splitter.line_buf);
            ingest_completed_line(splitter, &line, &mut out);
        } else {
            splitter.line_buf.push(ch);
            if !splitter.in_code_fence && !looks_like_fence_prefix(&splitter.line_buf) {
                drain_live_line_sentences(splitter, &mut out);
            }
        }
    }
    out
}

/// Flushes any buffered tail text at turn completion.
pub fn flush(splitter: &mut SentenceSplitter) -> Option<String> {
    let tail_line = std::mem::take(&mut splitter.line_buf);
    if !splitter.in_code_fence && !tail_line.trim_start().starts_with("```") {
        append_to_pending(&mut splitter.pending, &tail_line);
    }
    let cleaned = sanitize_for_speech(&std::mem::take(&mut splitter.pending));
    (!cleaned.is_empty()).then_some(cleaned)
}

/// Cleans Markdown syntax, links, bare URLs, and decorative symbols into spoken text.
pub fn sanitize_for_speech(raw: &str) -> String {
    let stripped_links = rewrite_markdown_links(raw);
    let stripped_urls = replace_bare_urls(&stripped_links);
    let mut cleaned = String::with_capacity(stripped_urls.len());
    let mut prev_space = true;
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
                    cleaned.push(c);
                    prev_space = false;
                }
            }
        }
    }
    let result = cleaned.trim().to_string();
    if has_speakable_content(&result) {
        result
    } else {
        String::new()
    }
}

fn ingest_completed_line(splitter: &mut SentenceSplitter, line: &str, out: &mut Vec<String>) {
    let trimmed = line.trim_start();
    if trimmed.starts_with("```") {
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
    if splitter.in_code_fence {
        return;
    }
    append_to_pending(&mut splitter.pending, line);
    drain_pending_sentences(&mut splitter.pending, out, true);
}

fn drain_live_line_sentences(splitter: &mut SentenceSplitter, out: &mut Vec<String>) {
    if splitter.line_buf.contains('[') && !splitter.line_buf.contains(')') {
        return;
    }
    if find_split_byte(&splitter.line_buf).is_some() {
        let chunk = std::mem::take(&mut splitter.line_buf);
        append_to_pending(&mut splitter.pending, &chunk);
        drain_pending_sentences(&mut splitter.pending, out, false);
    }
}

fn append_to_pending(pending: &mut String, piece: &str) {
    let t = piece.trim();
    if t.is_empty() {
        return;
    }
    if !pending.is_empty() {
        pending.push(' ');
    }
    pending.push_str(t);
}

fn drain_pending_sentences(pending: &mut String, out: &mut Vec<String>, line_ended: bool) {
    while let Some(split_at) = find_split_byte(pending) {
        let head = pending[..split_at].to_string();
        *pending = pending[split_at..].trim_start().to_string();
        let clean = sanitize_for_speech(&head);
        if !clean.is_empty() {
            out.push(clean);
        }
    }
    if line_ended && !pending.is_empty() {
        let clean = sanitize_for_speech(pending);
        let chars = clean.chars().count();
        if chars >= 12 || ends_with_sentence_punct(&clean) {
            pending.clear();
            if !clean.is_empty() {
                out.push(clean);
            }
        }
    }
}

fn take_cleaned_pending(pending: &mut String) -> Option<String> {
    let raw = std::mem::take(pending);
    let clean = sanitize_for_speech(&raw);
    (!clean.is_empty()).then_some(clean)
}

fn find_split_byte(text: &str) -> Option<usize> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut soft_candidate: Option<usize> = None;
    for (idx, &(byte_pos, ch)) in chars.iter().enumerate() {
        let end = byte_pos + ch.len_utf8();
        if matches!(ch, '。' | '！' | '？' | '；') {
            return Some(end);
        }
        if matches!(ch, '.' | '!' | '?' | ';') {
            let prev = idx.checked_sub(1).map(|i| chars[i].1);
            let next = chars.get(idx + 1).map(|(_, c)| *c);
            let decimal_or_ident = ch == '.'
                && prev.is_some_and(|p| p.is_ascii_alphanumeric())
                && next.is_some_and(|n| n.is_ascii_alphanumeric());
            if !decimal_or_ident && next.is_some_and(|n| n.is_whitespace() || !n.is_ascii()) {
                return Some(end);
            }
        }
        if idx + 1 >= SOFT_SPLIT_CHARS && matches!(ch, '，' | '、' | ',' | '：' | ':') {
            soft_candidate = Some(end);
            break;
        }
        if idx + 1 >= HARD_SPLIT_CHARS && (ch.is_whitespace() || !ch.is_ascii()) {
            return Some(end);
        }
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
    let count = line.chars().count();
    count >= 3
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
            let label = &after_open[..mid];
            let after_mid = &after_open[mid + 2..];
            if let Some(close) = after_mid.find(')') {
                out.push_str(label);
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

fn replace_bare_urls(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    loop {
        let next_http = rest.find("http://");
        let next_https = rest.find("https://");
        let pos = match (next_http, next_https) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let Some(idx) = pos else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..idx]);
        let tail = &rest[idx..];
        let end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | '>' | '"' | '\''))
            .unwrap_or(tail.len());
        out.push_str("链接");
        rest = &tail[end..];
    }
    out
}

fn has_speakable_content(text: &str) -> bool {
    text.chars().any(|c| c.is_alphanumeric() || !c.is_ascii())
        && text
            .chars()
            .any(|c| c.is_alphanumeric() || ('\u{4E00}'..='\u{9FFF}').contains(&c))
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
        assert!(
            joined.contains("已修改 配置文件 和 config.toml。"),
            "{joined}"
        );
        assert!(!joined.contains("println"), "{joined}");
        assert!(joined.contains("访问 链接 查看详情。"), "{joined}");
    }
}
