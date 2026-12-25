//! Character-level scanning for the zero-dependency TOML subset.

use super::toml_parse::Value;

pub(super) struct Line<'a> {
    pub(super) no: usize,
    pub(super) chars: &'a [char],
}

pub(super) fn skip_ws(line: &Line, from: usize) -> usize {
    let mut i = from;
    while i < line.chars.len() && (line.chars[i] == ' ' || line.chars[i] == '\t') {
        i += 1;
    }
    i
}

pub(super) fn at_end(line: &Line, i: usize) -> bool {
    i >= line.chars.len()
}

pub(super) fn parse_value(
    line: &Line,
    start: usize,
    depth: usize,
) -> Result<(Value, usize), String> {
    let i = skip_ws(line, start);
    if at_end(line, i) {
        return Err(format!("line {}:{}: expected a value", line.no, i + 1));
    }
    let c = line.chars[i];
    if c == '"' {
        let (text, next) = parse_basic_string(line, i)?;
        Ok((Value::Str(text), next))
    } else if c == '\'' {
        let (text, next) = parse_literal_string(line, i)?;
        Ok((Value::Str(text), next))
    } else if c == '[' {
        if depth >= 3 {
            return Err(format!("line {}:{}: array nested too deep", line.no, i + 1));
        }
        parse_array(line, i, depth)
    } else if c == 't' || c == 'f' {
        let (word, next) = parse_word(line, i);
        match word.as_str() {
            "true" => Ok((Value::Bool(true), next)),
            "false" => Ok((Value::Bool(false), next)),
            _ => Err(format!(
                "line {}:{}: unsupported value '{word}'",
                line.no,
                i + 1
            )),
        }
    } else if c.is_ascii_digit() || c == '+' || c == '-' {
        parse_number(line, i)
    } else {
        Err(format!(
            "line {}:{}: unexpected character '{c}'",
            line.no,
            i + 1
        ))
    }
}

fn parse_word(line: &Line, start: usize) -> (String, usize) {
    let mut i = start;
    while i < line.chars.len() {
        let c = line.chars[i];
        if c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '.' | '-' | ':') {
            i += 1;
        } else {
            break;
        }
    }
    (line.chars[start..i].iter().collect(), i)
}

fn parse_number(line: &Line, start: usize) -> Result<(Value, usize), String> {
    let (word, next) = parse_word(line, start);
    let clean: String = word.chars().filter(|&c| c != '_').collect();
    if let Ok(n) = clean.parse::<i64>() {
        return Ok((Value::Int(n), next));
    }
    if let Ok(f) = clean.parse::<f64>() {
        if !f.is_finite() || f < (i64::MIN as f64) || f >= 9_223_372_036_854_775_808.0 {
            return Err(format!(
                "line {}:{}: non-finite or out-of-range number '{word}'",
                line.no,
                start + 1
            ));
        }
        return Ok((Value::Int(f.round() as i64), next));
    }
    Err(format!(
        "line {}:{}: invalid number '{word}'",
        line.no,
        start + 1
    ))
}

fn parse_array(line: &Line, start: usize, depth: usize) -> Result<(Value, usize), String> {
    let mut items = Vec::new();
    let mut i = skip_ws(line, start + 1);
    loop {
        if at_end(line, i) || line.chars[i] == '#' {
            return Err(format!("line {}:{}: unterminated array", line.no, i + 1));
        }
        if line.chars[i] == ']' {
            return Ok((Value::Array(items), i + 1));
        }
        let (item, next) = parse_value(line, i, depth + 1)?;
        items.push(item);
        i = skip_ws(line, next);
        if at_end(line, i) {
            return Err(format!("line {}:{}: unterminated array", line.no, i + 1));
        }
        match line.chars[i] {
            ',' => i = skip_ws(line, i + 1),
            ']' => return Ok((Value::Array(items), i + 1)),
            c => {
                return Err(format!(
                    "line {}:{}: unexpected '{c}' in array",
                    line.no,
                    i + 1
                ))
            }
        }
    }
}

pub(super) fn parse_basic_string(line: &Line, start: usize) -> Result<(String, usize), String> {
    let mut out = String::new();
    let mut i = start + 1;
    loop {
        if at_end(line, i) {
            return Err(format!("line {}:{}: unterminated string", line.no, i + 1));
        }
        match line.chars[i] {
            '"' => return Ok((out, i + 1)),
            '\\' => {
                let (c, next) = parse_escape(line, i)?;
                out.push(c);
                i = next;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
}

fn parse_literal_string(line: &Line, start: usize) -> Result<(String, usize), String> {
    let mut out = String::new();
    let mut i = start + 1;
    loop {
        if at_end(line, i) {
            return Err(format!(
                "line {}:{}: unterminated literal string",
                line.no,
                i + 1
            ));
        }
        if line.chars[i] == '\'' {
            return Ok((out, i + 1));
        }
        out.push(line.chars[i]);
        i += 1;
    }
}

fn parse_escape(line: &Line, backslash: usize) -> Result<(char, usize), String> {
    let esc = backslash + 1;
    if at_end(line, esc) {
        return Err(format!(
            "line {}:{}: unterminated escape",
            line.no,
            esc + 1
        ));
    }
    match line.chars[esc] {
        '"' => Ok(('"', esc + 1)),
        '\\' => Ok(('\\', esc + 1)),
        'n' => Ok(('\n', esc + 1)),
        'r' => Ok(('\r', esc + 1)),
        't' => Ok(('\t', esc + 1)),
        'u' => parse_unicode_escape(line, esc + 1),
        c => Err(format!(
            "line {}:{}: unsupported escape '\\{c}'",
            line.no,
            esc + 1
        )),
    }
}

fn parse_unicode_escape(line: &Line, start: usize) -> Result<(char, usize), String> {
    if at_end(line, start) {
        return Err(format!("line {}:{}: incomplete \\u escape", line.no, start + 1));
    }
    let (mut i, braced) = if line.chars[start] == '{' {
        (start + 1, true)
    } else {
        (start, false)
    };
    let mut code = 0u32;
    let mut digits = 0usize;
    let max_digits = if braced { 6 } else { 4 };
    while !at_end(line, i) && digits < max_digits {
        if braced && line.chars[i] == '}' {
            break;
        }
        let Some(d) = line.chars[i].to_digit(16) else {
            return Err(format!("line {}:{}: invalid hex in \\u", line.no, i + 1));
        };
        code = code * 16 + d;
        digits += 1;
        i += 1;
    }
    if braced {
        if at_end(line, i) || line.chars[i] != '}' || digits == 0 {
            return Err(format!("line {}:{}: unterminated \\u{{}}", line.no, i + 1));
        }
        i += 1;
    } else if digits != 4 {
        return Err(format!("line {}:{}: expected 4 hex digits", line.no, i + 1));
    }
    let ch = char::from_u32(code)
        .ok_or_else(|| format!("line {}:{}: invalid unicode {code:#x}", line.no, start + 1))?;
    Ok((ch, i))
}
