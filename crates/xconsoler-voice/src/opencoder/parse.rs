//! Pure parsing and argv-building helpers for the OpenCoder CLI runner.

use super::runner::TurnRequest;

/// Builds the exact argv for `opencoder run`.
pub fn build_argv(req: &TurnRequest<'_>) -> Vec<String> {
    let mut argv = req.settings.command_argv.clone();
    if argv.is_empty() {
        argv.push("opencoder".to_string());
    }
    argv.push("run".to_string());
    argv.push("--workdir".to_string());
    argv.push(req.settings.workdir.to_string_lossy().into_owned());
    if let Some(sid) = req.session_id.filter(|s| !s.trim().is_empty()) {
        argv.push("-s".to_string());
        argv.push(sid.to_string());
    }
    if !req.settings.model.is_empty() {
        argv.push("--model".to_string());
        argv.push(req.settings.model.clone());
    }
    if !req.settings.agent.is_empty() {
        argv.push("--agent".to_string());
        argv.push(req.settings.agent.clone());
    }
    if let Some(pf) = req.prompt_file {
        argv.push("--prompt-file".to_string());
        argv.push(pf.to_string_lossy().into_owned());
    }
    argv.push("--".to_string());
    argv.push(req.prompt.to_string());
    argv
}

/// Stateful streaming ANSI CSI (`\x1b[...`) / OSC (`\x1b]...`) stripper that
/// preserves partial escape sequences split across arbitrary chunk boundaries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AnsiStripper {
    mode: AnsiMode,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum AnsiMode {
    #[default]
    Normal,
    Esc,
    Csi,
    Osc,
    OscEsc,
}

pub fn new_ansi_stripper() -> AnsiStripper {
    AnsiStripper::default()
}

pub fn strip_ansi_chunk(state: &mut AnsiStripper, raw: &str) -> String {
    let bytes = raw.as_bytes();
    if state.mode == AnsiMode::Normal && !bytes.contains(&0x1B) {
        return raw.to_string();
    }
    let mut out = Vec::with_capacity(bytes.len());
    for &b in bytes {
        match state.mode {
            AnsiMode::Normal => {
                if b == 0x1B {
                    state.mode = AnsiMode::Esc;
                } else {
                    out.push(b);
                }
            }
            AnsiMode::Esc => match b {
                b'[' => state.mode = AnsiMode::Csi,
                b']' => state.mode = AnsiMode::Osc,
                0x80..=0xFF => {
                    state.mode = AnsiMode::Normal;
                    out.push(b);
                }
                _ => state.mode = AnsiMode::Normal,
            },
            AnsiMode::Csi => {
                if (0x40..=0x7E).contains(&b) {
                    state.mode = AnsiMode::Normal;
                } else if b >= 0x80 {
                    state.mode = AnsiMode::Normal;
                    out.push(b);
                }
            }
            AnsiMode::Osc => {
                if b == 0x07 {
                    state.mode = AnsiMode::Normal;
                } else if b == 0x1B {
                    state.mode = AnsiMode::OscEsc;
                }
            }
            AnsiMode::OscEsc => {
                if b == b'\\' {
                    state.mode = AnsiMode::Normal;
                } else if b != 0x1B {
                    state.mode = AnsiMode::Osc;
                }
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Strips ANSI CSI (`\x1b[...`) and OSC (`\x1b]...`) escape sequences.
pub fn strip_ansi(raw: &str) -> String {
    let mut st = new_ansi_stripper();
    strip_ansi_chunk(&mut st, raw)
}

/// Extracts a session ID from an ANSI-stripped `opencoder` stderr line.
pub fn extract_session_id(clean_line: &str) -> Option<String> {
    let trimmed = clean_line.trim();
    if let Some(rest) = trimmed
        .strip_prefix("[session ")
        .and_then(|s| s.strip_suffix(']'))
    {
        return valid_session_id(rest);
    }
    for prefix in [
        "resume with: opencoder -s ",
        "continue with: opencoder --session ",
        "continue with: opencoder -s ",
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            if let Some(tok) = rest.split_whitespace().next() {
                return valid_session_id(tok);
            }
        }
    }
    None
}

/// Extracts a concise tool-progress hint from an ANSI-stripped stderr line.
pub fn extract_progress_line(clean_line: &str) -> Option<String> {
    let trimmed = clean_line.trim();
    let rest = trimmed
        .strip_prefix('▸')
        .or_else(|| trimmed.strip_prefix("tool:"))?;
    let clean = rest.trim();
    (!clean.is_empty()).then(|| clean.to_string())
}

/// Picks the most informative diagnostic line when `opencoder` exits non-zero.
pub fn pick_error_detail(err_lines: &[String], output: &str, code: i32) -> String {
    for line in err_lines.iter().rev() {
        if !line.starts_with("[session ")
            && !line.starts_with("resume with:")
            && !line.starts_with("user:")
        {
            return line.clone();
        }
    }
    if !output.is_empty() {
        return output.to_string();
    }
    format!("opencoder exited with code {code}")
}

/// Extracts the longest valid UTF-8 prefix from a streaming byte buffer.
pub fn take_valid_utf8(buf: &mut Vec<u8>) -> String {
    match std::str::from_utf8(buf) {
        Ok(s) => {
            let out = s.to_string();
            buf.clear();
            out
        }
        Err(err) => {
            let valid = err.valid_up_to();
            if valid == 0 {
                if err.error_len().is_some() {
                    let out = String::from_utf8_lossy(buf).into_owned();
                    buf.clear();
                    return out;
                }
                return String::new();
            }
            let out = std::str::from_utf8(&buf[..valid]).unwrap_or("").to_string();
            buf.drain(..valid);
            out
        }
    }
}

fn valid_session_id(candidate: &str) -> Option<String> {
    let s = candidate.trim();
    if s.is_empty() || s.len() > 128 {
        return None;
    }
    let ok = s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    ok.then(|| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stateful_ansi_stripper_handles_split_escape_across_chunks() {
        let mut st = new_ansi_stripper();
        let a = strip_ansi_chunk(&mut st, "hello \x1b[3");
        let b = strip_ansi_chunk(&mut st, "1mworld\x1b]0;tit");
        let c = strip_ansi_chunk(&mut st, "le\x07!");
        assert_eq!(format!("{a}{b}{c}"), "hello world!");
        // Malformed ESC / CSI before UTF-8 CJK must not corrupt the multi-byte char.
        assert_eq!(strip_ansi("\x1b中文"), "中文");
        assert_eq!(strip_ansi("\x1b[31中文"), "中文");
    }
}
