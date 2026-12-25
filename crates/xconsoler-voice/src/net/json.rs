//! Minimal JSON string codec: escape Rust strings into JSON literals and
//! extract string fields without a full parser.

/// Renders `text` as the contents of a JSON string literal (no outer quotes).
pub fn escape_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Extracts the string value of the shallowest (preferring top-level) entry
/// whose key matches `key` exactly.
pub fn extract_string_field(text: &str, key: &str) -> Option<String> {
    let mut best: Option<(usize, String)> = None;
    for (depth, value) in extract_string_fields_with_depth(text, key) {
        if depth <= 1 {
            return Some(value);
        }
        if best.as_ref().is_none_or(|(d, _)| depth < *d) {
            best = Some((depth, value));
        }
    }
    best.map(|(_, v)| v)
}

/// Every string value of entries named `key`, in document order.
pub fn extract_string_fields(text: &str, key: &str) -> Vec<String> {
    extract_string_fields_with_depth(text, key)
        .into_iter()
        .map(|(_, v)| v)
        .collect()
}

fn extract_string_fields_with_depth(text: &str, key: &str) -> Vec<(usize, String)> {
    let bytes = text.as_bytes();
    let needle = format!("\"{key}\"");
    let needle = needle.as_bytes();
    let mut out = Vec::new();
    let mut idx = 0;
    let mut depth = 0usize;
    let mut in_string = false;
    while idx < bytes.len() {
        let byte = bytes[idx];
        if in_string {
            if byte == b'\\' {
                idx += 2;
                continue;
            }
            if byte == b'"' {
                in_string = false;
            }
            idx += 1;
            continue;
        }
        match byte {
            b'{' => depth += 1,
            b'}' => depth = depth.saturating_sub(1),
            b'"' => {
                if bytes[idx..].starts_with(needle) && opens_object_entry(bytes, idx) {
                    if let Some(val_start) = skip_colon(bytes, idx + needle.len()) {
                        if let Some((value, end)) = parse_string_spanning(bytes, val_start) {
                            out.push((depth, value));
                            idx = end;
                            continue;
                        }
                    }
                }
                in_string = true;
            }
            _ => {}
        }
        idx += 1;
    }
    out
}

/// True when the document contains an object entry named `key` of any value type.
pub fn has_key(text: &str, key: &str) -> bool {
    find_key_value_offset(text, key).is_some()
}

/// True when the document contains an `"error"` object entry whose value is
/// truthy (i.e. NOT `null`, `false`, `""`, or `{}`).
pub fn has_truthy_error_key(text: &str) -> bool {
    let bytes = text.as_bytes();
    let needle = b"\"error\"";
    let mut idx = 0;
    let mut in_string = false;
    while idx < bytes.len() {
        let byte = bytes[idx];
        if in_string {
            if byte == b'\\' {
                idx += 2;
                continue;
            }
            if byte == b'"' {
                in_string = false;
            }
            idx += 1;
            continue;
        }
        if byte == b'"' {
            if bytes[idx..].starts_with(needle) && opens_object_entry(bytes, idx) {
                if let Some(val) = skip_colon(bytes, idx + needle.len()) {
                    if !is_falsy_error_value(bytes, val) {
                        return true;
                    }
                }
            }
            in_string = true;
        }
        idx += 1;
    }
    false
}

fn is_falsy_error_value(bytes: &[u8], idx: usize) -> bool {
    let rest = &bytes[idx..];
    if rest.starts_with(b"null") && is_delim(rest.get(4).copied()) {
        return true;
    }
    if rest.starts_with(b"false") && is_delim(rest.get(5).copied()) {
        return true;
    }
    if rest.starts_with(b"\"\"") {
        return true;
    }
    if rest.first() == Some(&b'{') {
        let mut j = 1;
        while j < rest.len() && matches!(rest[j], b' ' | b'\t' | b'\n' | b'\r') {
            j += 1;
        }
        if rest.get(j) == Some(&b'}') {
            return true;
        }
    }
    false
}

fn is_delim(b: Option<u8>) -> bool {
    matches!(b, None | Some(b' ' | b'\t' | b'\n' | b'\r' | b',' | b'}' | b']'))
}

fn find_key_value_offset(text: &str, key: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let needle = format!("\"{key}\"");
    let needle = needle.as_bytes();
    let mut idx = 0;
    let mut in_string = false;
    while idx < bytes.len() {
        let byte = bytes[idx];
        if in_string {
            if byte == b'\\' {
                idx += 2;
                continue;
            }
            if byte == b'"' {
                in_string = false;
            }
            idx += 1;
            continue;
        }
        if byte == b'"' {
            if bytes[idx..].starts_with(needle) && opens_object_entry(bytes, idx) {
                if let Some(val) = skip_colon(bytes, idx + needle.len()) {
                    return Some(val);
                }
            }
            in_string = true;
        }
        idx += 1;
    }
    None
}

fn opens_object_entry(bytes: &[u8], needle_start: usize) -> bool {
    let mut idx = needle_start;
    while idx > 0 {
        idx -= 1;
        match bytes[idx] {
            b' ' | b'\t' | b'\n' | b'\r' => continue,
            b'{' | b',' => return true,
            _ => return false,
        }
    }
    false
}

fn skip_colon(bytes: &[u8], mut idx: usize) -> Option<usize> {
    while idx < bytes.len() && matches!(bytes[idx], b' ' | b'\t' | b'\n' | b'\r') {
        idx += 1;
    }
    if idx >= bytes.len() || bytes[idx] != b':' {
        return None;
    }
    idx += 1;
    while idx < bytes.len() && matches!(bytes[idx], b' ' | b'\t' | b'\n' | b'\r') {
        idx += 1;
    }
    Some(idx)
}

fn parse_string_spanning(bytes: &[u8], idx: usize) -> Option<(String, usize)> {
    if idx >= bytes.len() || bytes[idx] != b'"' {
        return None;
    }
    let mut out = String::new();
    let mut i = idx + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return Some((out, i + 1)),
            b'\\' => {
                i += 1;
                match *bytes.get(i)? {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{8}'),
                    b'f' => out.push('\u{c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let hex = bytes.get(i + 1..i + 5)?;
                        if !hex.iter().all(|b| b.is_ascii_hexdigit()) {
                            return None;
                        }
                        let code = u32::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?;
                        i += 4;
                        if (0xD800..0xDC00).contains(&code) {
                            if bytes.get(i + 1)? != &b'\\' || bytes.get(i + 2)? != &b'u' {
                                return None;
                            }
                            let hex2 = bytes.get(i + 3..i + 7)?;
                            if !hex2.iter().all(|b| b.is_ascii_hexdigit()) {
                                return None;
                            }
                            let low =
                                u32::from_str_radix(std::str::from_utf8(hex2).ok()?, 16).ok()?;
                            if !(0xDC00..0xE000).contains(&low) {
                                return None;
                            }
                            let combined = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                            out.push(char::from_u32(combined)?);
                            i += 6;
                        } else {
                            out.push(char::from_u32(code)?);
                        }
                    }
                    _ => return None,
                }
                i += 1;
            }
            _ => {
                let start = i;
                i += 1;
                while i < bytes.len() && (bytes[i] & 0xC0) == 0x80 {
                    i += 1;
                }
                out.push_str(&String::from_utf8_lossy(&bytes[start..i]));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_and_extracts_fields_ignoring_substrings() {
        assert_eq!(escape_string("a\"b\\c\n中"), "a\\\"b\\\\c\\n中");
        let body = r#"{"choices":[{"message":{"reasoning_content":"\"content\":\"X\"","content":"你好"}}]}"#;
        assert_eq!(extract_string_field(body, "content").as_deref(), Some("你好"));
        assert!(has_key(r#"{"error":{"message":"bad"}}"#, "error"));
        assert!(!has_key(r#"{"error_code":1}"#, "error"));
    }

    #[test]
    fn prefers_top_level_field_and_distinguishes_falsy_errors() {
        let nested = r#"{"segments":[{"text":"seg1"}],"text":"完整转写"}"#;
        assert_eq!(extract_string_field(nested, "text").as_deref(), Some("完整转写"));
        assert!(!has_truthy_error_key(r#"{"error":null,"text":"ok"}"#));
        assert!(!has_truthy_error_key(r#"{"error":false,"text":"ok"}"#));
        assert!(!has_truthy_error_key(r#"{"error":"","text":"ok"}"#));
        assert!(!has_truthy_error_key(r#"{"error":{},"text":"ok"}"#));
        assert!(has_truthy_error_key(r#"{"error":{"message":"bad"}}"#));
        assert!(has_truthy_error_key(r#"{"error":"boom"}"#));
        // Array element strings must not be misparsed as object keys.
        assert_eq!(extract_string_field(r#"["text","not-a-value"]"#, "text"), None);
        // Reject signed `\u+041` escapes.
        assert_eq!(extract_string_field(r#"{"text":"\u+041"}"#, "text"), None);
    }
}
