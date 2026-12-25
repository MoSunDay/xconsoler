//! Minimal zero-dependency TOML subset parser used to read `ior` and
//! `xconsoler/opencoder.toml` config files cleanly.

use super::toml_lex::{at_end, parse_basic_string, parse_value, skip_ws, Line};

/// Parsed TOML value.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Str(String),
    Int(i64),
    Bool(bool),
    Array(Vec<Value>),
    Table(Table),
}

/// Insertion-ordered TOML table.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Table {
    entries: Vec<(String, Value)>,
}

impl Table {
    pub fn new() -> Self {
        Table {
            entries: Vec::new(),
        }
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.entries
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        self.entries
            .iter_mut()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    pub fn get_table(&self, key: &str) -> Option<&Table> {
        match self.get(key) {
            Some(Value::Table(t)) => Some(t),
            _ => None,
        }
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        match self.get(key) {
            Some(Value::Str(s)) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        match self.get(key) {
            Some(Value::Bool(b)) => Some(*b),
            _ => None,
        }
    }

    pub fn get_u32(&self, key: &str) -> Option<u32> {
        match self.get(key) {
            Some(Value::Int(n)) if *n >= 0 => u32::try_from(*n).ok(),
            _ => None,
        }
    }

    pub fn insert(&mut self, key: String, value: Value) {
        match self.entries.iter_mut().find(|(name, _)| *name == key) {
            Some(slot) => slot.1 = value,
            None => self.entries.push((key, value)),
        }
    }
}

/// Parses a TOML document into a root [`Table`].
pub fn parse(input: &str) -> Result<Table, String> {
    let mut root = Table::new();
    let mut current: Vec<String> = Vec::new();
    let mut in_ignored_section = false;
    for (idx, raw) in input.lines().enumerate() {
        let owned: Vec<char> = raw.chars().collect();
        let line = Line {
            no: idx + 1,
            chars: &owned,
        };
        let i = skip_ws(&line, 0);
        if at_end(&line, i) || line.chars[i] == '#' {
            continue;
        }
        if line.chars[i] == '[' {
            if line.chars.get(i + 1) == Some(&'[') {
                // Enter an ignored section until the next `[table]` header so
                // keys inside `[[array_of_tables]]` cannot corrupt prior tables.
                in_ignored_section = true;
                continue;
            }
            let (path, next) = parse_header(&line, i)?;
            expect_line_end(&line, next)?;
            open_table(&mut root, &path)?;
            current = path;
            in_ignored_section = false;
        } else {
            if in_ignored_section {
                continue;
            }
            let (keys, next) = parse_key_path(&line, i)?;
            let mut j = skip_ws(&line, next);
            if at_end(&line, j) || line.chars[j] != '=' {
                return Err(format!("line {}:{}: expected '='", line.no, j + 1));
            }
            j = skip_ws(&line, j + 1);
            let (value, after) = parse_value(&line, j, 1)?;
            expect_line_end(&line, after)?;
            insert_entry(&mut root, &current, &keys, value)?;
        }
    }
    Ok(root)
}

fn is_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn expect_line_end(line: &Line, from: usize) -> Result<(), String> {
    let i = skip_ws(line, from);
    if at_end(line, i) || line.chars[i] == '#' {
        Ok(())
    } else {
        let tail: String = line.chars[i..].iter().collect();
        Err(format!(
            "line {}:{}: unexpected trailing '{tail}'",
            line.no,
            i + 1
        ))
    }
}

fn parse_header(line: &Line, start: usize) -> Result<(Vec<String>, usize), String> {
    let mut path = Vec::new();
    let mut i = skip_ws(line, start + 1);
    loop {
        let (segment, next) = parse_key_segment(line, i)?;
        path.push(segment);
        i = skip_ws(line, next);
        if at_end(line, i) {
            return Err(format!("line {}:{}: missing ']'", line.no, i + 1));
        }
        match line.chars[i] {
            '.' => i = skip_ws(line, i + 1),
            ']' => return Ok((path, i + 1)),
            c => {
                return Err(format!(
                    "line {}:{}: unexpected '{c}' in header",
                    line.no,
                    i + 1
                ))
            }
        }
    }
}

fn parse_key_path(line: &Line, start: usize) -> Result<(Vec<String>, usize), String> {
    let mut keys = Vec::new();
    let mut i = start;
    loop {
        let (segment, next) = parse_key_segment(line, i)?;
        keys.push(segment);
        i = skip_ws(line, next);
        if !at_end(line, i) && line.chars[i] == '.' {
            i = skip_ws(line, i + 1);
        } else {
            return Ok((keys, i));
        }
    }
}

fn parse_key_segment(line: &Line, start: usize) -> Result<(String, usize), String> {
    if at_end(line, start) {
        return Err(format!("line {}:{}: expected key", line.no, start + 1));
    }
    if line.chars[start] == '"' {
        return parse_basic_string(line, start);
    }
    let mut end = start;
    while end < line.chars.len() && is_key_char(line.chars[end]) {
        end += 1;
    }
    if end == start {
        return Err(format!(
            "line {}:{}: invalid key char '{}'",
            line.no,
            start + 1,
            line.chars[start]
        ));
    }
    Ok((line.chars[start..end].iter().collect(), end))
}

fn open_table(root: &mut Table, path: &[String]) -> Result<(), String> {
    let mut node = root;
    for seg in path {
        node = child_table_mut(node, seg)?;
    }
    Ok(())
}

fn insert_entry(
    root: &mut Table,
    section: &[String],
    keys: &[String],
    value: Value,
) -> Result<(), String> {
    let mut full = section.to_vec();
    full.extend(keys.iter().cloned());
    let Some(last) = full.pop() else {
        return Ok(());
    };
    let mut node = root;
    for seg in &full {
        node = child_table_mut(node, seg)?;
    }
    node.insert(last, value);
    Ok(())
}

fn child_table_mut<'t>(parent: &'t mut Table, key: &str) -> Result<&'t mut Table, String> {
    if parent.get(key).is_none() {
        parent.insert(key.to_string(), Value::Table(Table::new()));
    }
    match parent.get_mut(key) {
        Some(Value::Table(t)) => Ok(t),
        _ => Err(format!("cannot open table '{key}': holds scalar")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn array_of_tables_keys_do_not_corrupt_previous_section() {
        let doc = r#"
[asr]
model = "qwen"

[[ignored_items]]
model = "corrupted"
extra = "nope"

[tts]
voice = "zh"
"#;
        let tbl = parse(doc).expect("parse toml");
        assert_eq!(tbl.get_table("asr").and_then(|t| t.get_str("model")), Some("qwen"));
        assert_eq!(tbl.get_table("asr").and_then(|t| t.get_str("extra")), None);
        assert_eq!(tbl.get_table("tts").and_then(|t| t.get_str("voice")), Some("zh"));
        assert!(parse("timeout = 1e999\n").is_err());
        assert!(parse("timeout = +inf\n").is_err());
        assert!(parse("timeout = -nan\n").is_err());
    }
}
