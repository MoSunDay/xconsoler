//! Pure Wayland `xkbcommon` / `xkeysym` keyboard translation into
//! `xconsoler_core::input::KeyPress`, repeat gating, `Ctrl+V` clipboard paste
//! detection, and `--inject-keys` scripted test parsing.

use smithay_client_toolkit::seat::keyboard::Modifiers;
use xconsoler_core::input::{key_press, KeyCode, KeyKind, KeyMods, KeyPress};
use xkeysym::key as k;

/// Translated Wayland key outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyboardAction {
    /// Forward a logical key event into `xconsoler-core`.
    Key(KeyPress),
    /// Read system clipboard (`clipboard::read_text`) and paste into input.
    Paste,
}

/// Convert SCTK `Modifiers` to toolkit-agnostic [`KeyMods`].
pub fn mods_from_sctk(m: Modifiers) -> KeyMods {
    KeyMods {
        ctrl: m.ctrl,
        alt: m.alt,
        shift: m.shift,
        super_key: m.logo,
    }
}

/// Translate one Wayland key event (`keysym`, optional xkb `utf8`, `mods`,
/// `kind`) into a [`KeyboardAction`].
///
/// Safety guarantees:
/// - `Ctrl`/`Alt`/`Super` chords never leak printable UTF-8 into the input box.
/// - `Shift+Tab` / `ISO_Left_Tab` map cleanly to `KeyCode::BackTab`.
/// - `Ctrl+V`, `Ctrl+Shift+V`, and `Shift+Insert` emit `KeyboardAction::Paste`.
/// - Key repeats are allowed only for safe navigation/editing keys.
pub fn translate_key(
    keysym: u32,
    utf8: Option<&str>,
    mods: KeyMods,
    kind: KeyKind,
) -> Option<KeyboardAction> {
    if matches!(kind, KeyKind::Release) {
        return None;
    }

    // Resolve chorded Latin scalar (with control-char UTF-8 fallback for
    // non-Latin XKB layouts such as Cyrillic/Greek).
    let chord_ch = chord_char_from_keysym(keysym).or_else(|| chord_char_from_utf8(utf8, mods));

    // Clipboard paste chords (`Ctrl+V`, `Ctrl+Shift+V`, `Shift+Insert`).
    let is_paste = (mods.ctrl && !mods.alt && !mods.super_key && chord_ch == Some('v'))
        || (mods.shift && !mods.ctrl && !mods.alt && !mods.super_key && keysym == k::Insert);
    if is_paste {
        return if matches!(kind, KeyKind::Press) {
            Some(KeyboardAction::Paste)
        } else {
            None
        };
    }

    let special = special_code(keysym, mods);
    let code = if let Some(sc) = special {
        sc
    } else if mods.ctrl || mods.alt || mods.super_key {
        // Chorded shortcuts use base Latin/digit keysym (or ASCII control fallback
        // on non-Latin XKB groups) without leaking raw control bytes as text.
        KeyCode::Char(chord_ch?)
    } else if let Some(ch) = printable_utf8_char(utf8) {
        KeyCode::Char(ch)
    } else {
        KeyCode::Char(chord_char_from_keysym(keysym)?)
    };

    if matches!(kind, KeyKind::Repeat) && !is_repeatable(code, mods) {
        return None;
    }
    Some(KeyboardAction::Key(key_press(code, mods)))
}

fn special_code(keysym: u32, mods: KeyMods) -> Option<KeyCode> {
    match keysym {
        k::Return | k::KP_Enter => Some(KeyCode::Enter),
        k::Escape => Some(KeyCode::Esc),
        k::ISO_Left_Tab => Some(KeyCode::BackTab),
        k::Tab => Some(if mods.shift {
            KeyCode::BackTab
        } else {
            KeyCode::Tab
        }),
        k::BackSpace => Some(KeyCode::Backspace),
        k::Delete | k::KP_Delete => Some(KeyCode::Delete),
        k::Up | k::KP_Up => Some(KeyCode::Up),
        k::Down | k::KP_Down => Some(KeyCode::Down),
        k::Left | k::KP_Left => Some(KeyCode::Left),
        k::Right | k::KP_Right => Some(KeyCode::Right),
        k::Home | k::KP_Home => Some(KeyCode::Home),
        k::End | k::KP_End => Some(KeyCode::End),
        k::Page_Up | k::KP_Page_Up => Some(KeyCode::PageUp),
        k::Page_Down | k::KP_Page_Down => Some(KeyCode::PageDown),
        _ => None,
    }
}

fn printable_utf8_char(utf8: Option<&str>) -> Option<char> {
    let s = utf8?;
    let mut chars = s.chars();
    let ch = chars.next()?;
    if chars.next().is_some() || ch.is_control() {
        return None;
    }
    Some(ch)
}

/// Decode a Latin chord character from xkb UTF-8 when the active layout is
/// non-Latin (e.g. Cyrillic `Ctrl+W` emits keysym `Cyrillic_tse` + utf8 `\x17`).
fn chord_char_from_utf8(utf8: Option<&str>, mods: KeyMods) -> Option<char> {
    if !(mods.ctrl || mods.alt || mods.super_key) {
        return None;
    }
    let s = utf8?;
    let mut chars = s.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let b = ch as u32;
    if mods.ctrl && (0x01..=0x1a).contains(&b) {
        return char::from_u32((b - 1) + b'a' as u32);
    }
    if (0x20..=0x7e).contains(&b) {
        return Some(ch.to_ascii_lowercase());
    }
    None
}

/// Extract a lowercase ASCII/Latin scalar from an XKB keysym for chord combos
/// (`Ctrl+W`, `Alt+D`, `Ctrl+1..9`, etc.).
fn chord_char_from_keysym(keysym: u32) -> Option<char> {
    if (0x0020..=0x007e).contains(&keysym) {
        let ch = char::from_u32(keysym)?;
        return Some(ch.to_ascii_lowercase());
    }
    match keysym {
        k::KP_0 => Some('0'),
        k::KP_1 => Some('1'),
        k::KP_2 => Some('2'),
        k::KP_3 => Some('3'),
        k::KP_4 => Some('4'),
        k::KP_5 => Some('5'),
        k::KP_6 => Some('6'),
        k::KP_7 => Some('7'),
        k::KP_8 => Some('8'),
        k::KP_9 => Some('9'),
        _ => None,
    }
}

fn is_repeatable(code: KeyCode, mods: KeyMods) -> bool {
    if mods.ctrl || mods.alt || mods.super_key {
        return false;
    }
    matches!(
        code,
        KeyCode::Backspace
            | KeyCode::Delete
            | KeyCode::Left
            | KeyCode::Right
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Char(_)
    )
}

/// One scripted step parsed from `--inject-keys`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InjectKeyStep {
    Action(KeyboardAction),
    SleepMs(u64),
}

/// Parse a comma-separated `--inject-keys` script (e.g.
/// `"Down,Enter,sleep0.2,Ctrl+P,Shift+Tab,Esc"`).
pub fn parse_inject_keys(spec: &str) -> Result<Vec<InjectKeyStep>, String> {
    let mut out = Vec::new();
    for raw in spec.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        let low = raw.to_ascii_lowercase();
        if let Some(secs_s) = low.strip_prefix("sleep") {
            let secs: f64 = secs_s
                .parse()
                .map_err(|_| format!("invalid sleep duration in {raw:?}"))?;
            if !(0.0..=60.0).contains(&secs) {
                return Err(format!("sleep out of range in {raw:?}"));
            }
            out.push(InjectKeyStep::SleepMs((secs * 1000.0).round() as u64));
            continue;
        }
        if low == "paste" || low == "ctrl+v" {
            out.push(InjectKeyStep::Action(KeyboardAction::Paste));
            continue;
        }
        let kp = parse_key_token(raw)?;
        out.push(InjectKeyStep::Action(KeyboardAction::Key(kp)));
    }
    Ok(out)
}

fn parse_key_token(raw: &str) -> Result<KeyPress, String> {
    let mut mods = KeyMods::NONE;
    let parts: Vec<&str> = raw.split('+').collect();
    let (mod_parts, key_part) = parts.split_at(parts.len().saturating_sub(1));
    for m in mod_parts {
        match m.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods.ctrl = true,
            "alt" => mods.alt = true,
            "shift" => mods.shift = true,
            "super" | "meta" | "logo" => mods.super_key = true,
            other => return Err(format!("unknown modifier {other:?} in {raw:?}")),
        }
    }
    let token = key_part.first().copied().unwrap_or("").trim();
    let code = match token.to_ascii_lowercase().as_str() {
        "enter" | "return" => KeyCode::Enter,
        "esc" | "escape" => KeyCode::Esc,
        "tab" => {
            if mods.shift {
                KeyCode::BackTab
            } else {
                KeyCode::Tab
            }
        }
        "backtab" => KeyCode::BackTab,
        "backspace" | "bs" => KeyCode::Backspace,
        "delete" | "del" => KeyCode::Delete,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pageup" | "pgup" => KeyCode::PageUp,
        "pagedown" | "pgdn" => KeyCode::PageDown,
        "space" => KeyCode::Char(' '),
        _ => {
            let mut cs = token.chars();
            let ch = cs
                .next()
                .ok_or_else(|| format!("empty key token in {raw:?}"))?;
            if cs.next().is_some() {
                return Err(format!("unknown key token {raw:?}"));
            }
            KeyCode::Char(if mods.ctrl || mods.alt {
                ch.to_ascii_lowercase()
            } else {
                ch
            })
        }
    };
    Ok(key_press(code, mods))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords_map_without_leaking_utf8_and_paste_triggers_cleanly() {
        // Ctrl+W with control UTF-8 "\x17" must map to Char('w') + CONTROL.
        assert_eq!(
            translate_key(k::w, Some("\x17"), KeyMods::CONTROL, KeyKind::Press),
            Some(KeyboardAction::Key(key_press(
                KeyCode::Char('w'),
                KeyMods::CONTROL
            )))
        );
        // Alt+D maps to Char('d') + ALT even if utf8 is "d".
        assert_eq!(
            translate_key(k::d, Some("d"), KeyMods::ALT, KeyKind::Press),
            Some(KeyboardAction::Key(key_press(
                KeyCode::Char('d'),
                KeyMods::ALT
            )))
        );
        // Ctrl+V and Shift+Insert map to Paste (non-repeating).
        assert_eq!(
            translate_key(k::v, Some("\x16"), KeyMods::CONTROL, KeyKind::Press),
            Some(KeyboardAction::Paste)
        );
        assert_eq!(
            translate_key(k::v, Some("\x16"), KeyMods::CONTROL, KeyKind::Repeat),
            None
        );
        assert_eq!(
            translate_key(k::Insert, None, KeyMods::SHIFT, KeyKind::Press),
            Some(KeyboardAction::Paste)
        );
        // Non-Latin layout Ctrl+W (e.g. Cyrillic keysym 0x06c3 + control utf8 "\x17")
        // and Ctrl+V (utf8 "\x16") still resolve cleanly.
        assert_eq!(
            translate_key(0x06c3, Some("\x17"), KeyMods::CONTROL, KeyKind::Press),
            Some(KeyboardAction::Key(key_press(
                KeyCode::Char('w'),
                KeyMods::CONTROL
            )))
        );
        assert_eq!(
            translate_key(0x06cd, Some("\x16"), KeyMods::CONTROL, KeyKind::Press),
            Some(KeyboardAction::Paste)
        );
    }

    #[test]
    fn special_keys_shift_tab_unicode_and_repeats_work() {
        assert_eq!(
            translate_key(k::ISO_Left_Tab, None, KeyMods::SHIFT, KeyKind::Press),
            Some(KeyboardAction::Key(key_press(
                KeyCode::BackTab,
                KeyMods::SHIFT
            )))
        );
        assert_eq!(
            translate_key(k::Tab, None, KeyMods::SHIFT, KeyKind::Press),
            Some(KeyboardAction::Key(key_press(
                KeyCode::BackTab,
                KeyMods::SHIFT
            )))
        );
        assert_eq!(
            translate_key(k::Page_Down, None, KeyMods::NONE, KeyKind::Repeat),
            Some(KeyboardAction::Key(key_press(
                KeyCode::PageDown,
                KeyMods::NONE
            )))
        );
        // Enter and Esc never repeat; Release is always ignored.
        assert_eq!(
            translate_key(k::Return, None, KeyMods::NONE, KeyKind::Repeat),
            None
        );
        assert_eq!(
            translate_key(k::Escape, None, KeyMods::NONE, KeyKind::Repeat),
            None
        );
        assert_eq!(
            translate_key(k::a, Some("a"), KeyMods::NONE, KeyKind::Release),
            None
        );
        // Unicode utf8 text without modifiers passes through directly.
        assert_eq!(
            translate_key(0, Some("中"), KeyMods::NONE, KeyKind::Press),
            Some(KeyboardAction::Key(key_press(
                KeyCode::Char('中'),
                KeyMods::NONE
            )))
        );
    }

    #[test]
    fn parse_inject_keys_handles_chords_sleeps_and_errors() {
        let steps = parse_inject_keys("Down, Shift+Tab, Ctrl+1, Ctrl+V, sleep0.25, Esc").unwrap();
        assert_eq!(
            steps,
            vec![
                InjectKeyStep::Action(KeyboardAction::Key(key_press(KeyCode::Down, KeyMods::NONE))),
                InjectKeyStep::Action(KeyboardAction::Key(key_press(KeyCode::BackTab, KeyMods::SHIFT))),
                InjectKeyStep::Action(KeyboardAction::Key(key_press(KeyCode::Char('1'), KeyMods::CONTROL))),
                InjectKeyStep::Action(KeyboardAction::Paste),
                InjectKeyStep::SleepMs(250),
                InjectKeyStep::Action(KeyboardAction::Key(key_press(KeyCode::Esc, KeyMods::NONE))),
            ]
        );
        assert!(parse_inject_keys("bogus_key").is_err());
        assert!(parse_inject_keys("sleep999").is_err());
    }
}
