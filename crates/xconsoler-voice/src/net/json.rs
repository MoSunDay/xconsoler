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

/// Extracts the string value of the first entry whose key matches `key` exactly.
pub fn extract_string_field(text: &str, key: &str) -> Option<String> {
    extract_string_fields(text, key).into_iter().next()
}

/// Every string value of entries named `key`, in document order.
pub fn extract_string_fields(text: &str, key: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let needle = format!("\"{key}\"");
    let needle = needle.as_bytes();
    let mut out = Vec::new();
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
                if let Some((value, end)) =
                    parse_string_spanning(bytes, skip_colon(bytes, idx + needle.len()))
                {
                    out.push(value);
                    idx = end;
                    continue;
                }
            }
            in_string = true;
        }
        idx += 1;
    }
    out
}

/// True when the document contains an object entry named `key` of any value type.
pub fn has_key(text: &str, key: &str) -> bool {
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
                let mut after = idx + needle.len();
                while after < bytes.len() && matches!(bytes[after], b' ' | b'\t' | b'\n' | b'\r') {
                    after += 1;
                }
                if after < bytes.len() && bytes[after] == b':' {
                    return true;
                }
            }
            in_string = true;
        }
        idx += 1;
    }
    false
}

fn opens_object_entry(bytes: &[u8], needle_start: usize) -> bool {
    let mut idx = needle_start;
    while idx > 0 {
        idx -= 1;
        match bytes[idx] {
            b' ' | b'\t' | b'\n' | b'\r' => continue,
            b'{' | b',' | b'[' => return true,
            _ => return false,
        }
    }
    false
}

fn skip_colon(bytes: &[u8], mut idx: usize) -> usize {
    while idx < bytes.len() && matches!(bytes[idx], b' ' | b'\t' | b'\n' | b'\r') {
        idx += 1;
    }
    if idx < bytes.len() && bytes[idx] == b':' {
        idx += 1;
    }
    while idx < bytes.len() && matches!(bytes[idx], b' ' | b'\t' | b'\n' | b'\r') {
        idx += 1;
    }
    idx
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
                        let code = u32::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?;
                        i += 4;
                        if (0xD800..0xDC00).contains(&code) {
                            if bytes.get(i + 1)? != &b'\\' || bytes.get(i + 2)? != &b'u' {
                                return None;
                            }
                            let hex2 = bytes.get(i + 3..i + 7)?;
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
}
