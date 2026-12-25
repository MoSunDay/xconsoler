//! `winit` keyboard translation into `xconsoler_core::input::KeyPress` + paste.
//!
//! Mirrors Linux `xconsoler-wayland/src/keyboard.rs` 1:1, uses
//! `key_without_modifiers` for `Alt`/`Ctrl`/`Super` chords so macOS `Option+D`
//! (`∂`) and `Option+K` (`˚`) map cleanly to `Alt+d` / `Alt+k`, and adds
//! natural macOS `Cmd+V` paste, `Cmd+Left`/`Right` (`Home`/`End`), and
//! `Cmd+C`/`Q`/`W` quit parity without ever leaking chords as UTF-8 text.

use winit::keyboard::{Key, ModifiersState, NamedKey};
use xconsoler_core::input::{key_press, KeyCode, KeyMods, KeyPress};

/// High-level keyboard action produced from one `winit` key press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopKeyAction {
    /// Forward a normalized [`KeyPress`] into `xconsoler_cui::interaction`.
    Key(KeyPress),
    /// Paste clipboard text (`Ctrl+V` on Linux/macOS or `Cmd+V` on macOS).
    Paste,
}

/// True when `act` may repeat while a key is held (matches Linux Wayland
/// `xconsoler-wayland/src/keyboard.rs`: blocks repeat on Paste, Enter, Esc,
/// Tab, and modifier chords).
pub fn is_repeatable_action(act: DesktopKeyAction) -> bool {
    match act {
        DesktopKeyAction::Paste => false,
        DesktopKeyAction::Key(kp) => {
            if kp.mods.ctrl || kp.mods.alt || kp.mods.super_key {
                return false;
            }
            !matches!(
                kp.code,
                KeyCode::Enter | KeyCode::Esc | KeyCode::Tab | KeyCode::BackTab
            )
        }
    }
}

/// Convert `winit` [`ModifiersState`] into toolkit-agnostic [`KeyMods`].
pub fn mods_from_winit(m: ModifiersState) -> KeyMods {
    KeyMods {
        ctrl: m.control_key(),
        alt: m.alt_key(),
        shift: m.shift_key(),
        super_key: m.super_key(),
    }
}

/// Translate one `winit` key press (`logical_key`, `unmodified_key`, optional
/// committed `text`, and [`ModifiersState`]) into a [`DesktopKeyAction`].
pub fn translate_winit_key(
    logical_key: &Key,
    unmodified_key: &Key,
    text: Option<&str>,
    raw_mods: ModifiersState,
) -> Option<DesktopKeyAction> {
    let mods = mods_from_winit(raw_mods);
    let super_only = raw_mods.super_key() && !raw_mods.control_key() && !raw_mods.alt_key();
    let has_chord_mod = raw_mods.control_key() || raw_mods.alt_key() || raw_mods.super_key();

    // Named / navigation / control keys first (identical across macOS & Linux).
    if let Key::Named(named) = logical_key {
        let code = match named {
            NamedKey::Enter => KeyCode::Enter,
            NamedKey::Escape => KeyCode::Esc,
            NamedKey::Backspace => KeyCode::Backspace,
            NamedKey::Delete => KeyCode::Delete,
            NamedKey::Tab => {
                if mods.shift {
                    KeyCode::BackTab
                } else {
                    KeyCode::Tab
                }
            }
            NamedKey::ArrowUp => KeyCode::Up,
            NamedKey::ArrowDown => KeyCode::Down,
            NamedKey::ArrowLeft if super_only => KeyCode::Home,
            NamedKey::ArrowRight if super_only => KeyCode::End,
            NamedKey::ArrowLeft => KeyCode::Left,
            NamedKey::ArrowRight => KeyCode::Right,
            NamedKey::Home => KeyCode::Home,
            NamedKey::End => KeyCode::End,
            NamedKey::PageUp => KeyCode::PageUp,
            NamedKey::PageDown => KeyCode::PageDown,
            NamedKey::Insert if mods.shift && !mods.ctrl && !mods.alt && !mods.super_key => {
                return Some(DesktopKeyAction::Paste);
            }
            NamedKey::Space if !raw_mods.super_key() => KeyCode::Char(' '),
            _ => return None,
        };
        let eff_mods = if code == KeyCode::BackTab {
            KeyMods {
                shift: false,
                ..mods
            }
        } else if super_only && matches!(named, NamedKey::ArrowLeft | NamedKey::ArrowRight) {
            KeyMods {
                super_key: false,
                ..mods
            }
        } else {
            mods
        };
        return Some(DesktopKeyAction::Key(key_press(code, eff_mods)));
    }

    // For chord modifiers (Ctrl / Alt / Cmd), prefer `unmodified_key` so macOS
    // `Option+d` ('∂') resolves identically to Linux `Alt+d` ('d').
    let chord_key = if has_chord_mod {
        unmodified_key
    } else {
        logical_key
    };
    if let Key::Character(ch_str) = chord_key {
        let mut chars = ch_str.chars();
        let first = chars.next()?;
        let is_single = chars.next().is_none();

        // Cmd+V (macOS) or Ctrl+V (Linux/macOS) -> Paste.
        if is_single
            && first.eq_ignore_ascii_case(&'v')
            && ((mods.ctrl && !mods.alt) || super_only)
        {
            return Some(DesktopKeyAction::Paste);
        }
        // Cmd+C / Cmd+Q / Cmd+W on macOS -> clean Quit (matching Ctrl+C).
        if super_only && is_single && matches!(first.to_ascii_lowercase(), 'c' | 'q' | 'w') {
            return Some(DesktopKeyAction::Key(key_press(
                KeyCode::Char('c'),
                KeyMods::CONTROL,
            )));
        }
        // Ignore unrelated Cmd+<key> chords so macOS system shortcuts never leak text.
        if raw_mods.super_key() {
            return None;
        }
        // Ctrl/Alt chords use ASCII lowercase key letter without leaking text.
        if mods.ctrl || mods.alt {
            if is_single && !first.is_control() {
                if first.is_ascii() {
                    let lower = first.to_ascii_lowercase();
                    return Some(DesktopKeyAction::Key(key_press(KeyCode::Char(lower), mods)));
                }
                if mods.ctrl {
                    if let Some(ctrl_ch) = ascii_ctrl_from_text(text) {
                        if ctrl_ch == 'v' && !mods.alt {
                            return Some(DesktopKeyAction::Paste);
                        }
                        return Some(DesktopKeyAction::Key(key_press(
                            KeyCode::Char(ctrl_ch),
                            mods,
                        )));
                    }
                }
                let lower = first.to_ascii_lowercase();
                return Some(DesktopKeyAction::Key(key_press(KeyCode::Char(lower), mods)));
            }
            return None;
        }
    }

    // Non-Latin XKB Ctrl+<key> fallback when `unmodified_key` was not a Character
    // or carried a control char in `text` (e.g. `\x03` -> Ctrl+c, `\x16` -> Paste).
    if mods.ctrl && !raw_mods.super_key() {
        if let Some(ctrl_ch) = ascii_ctrl_from_text(text) {
            if ctrl_ch == 'v' && !mods.alt {
                return Some(DesktopKeyAction::Paste);
            }
            return Some(DesktopKeyAction::Key(key_press(
                KeyCode::Char(ctrl_ch),
                mods,
            )));
        }
    }

    // Plain printable UTF-8 text (respecting Shift and layout dead-keys).
    if !has_chord_mod {
        let candidate = text.filter(|t| !t.is_empty()).or_else(|| match logical_key {
            Key::Character(s) => Some(s.as_str()),
            _ => None,
        })?;
        let mut chars = candidate.chars();
        let c = chars.next()?;
        if chars.next().is_none() && !c.is_control() {
            return Some(DesktopKeyAction::Key(key_press(
                KeyCode::Char(c),
                KeyMods::NONE,
            )));
        }
    }

    None
}

fn ascii_ctrl_from_text(text: Option<&str>) -> Option<char> {
    let bytes = text?.as_bytes();
    if bytes.len() == 1 && (0x01..=0x1a).contains(&bytes[0]) {
        Some((b'a' + (bytes[0] - 1)) as char)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_macos_cmd_option_and_linux_chords_identically() {
        let k_v = Key::Character("v".into());
        assert_eq!(
            translate_winit_key(&k_v, &k_v, None, ModifiersState::SUPER),
            Some(DesktopKeyAction::Paste)
        );
        assert_eq!(
            translate_winit_key(&k_v, &k_v, None, ModifiersState::CONTROL),
            Some(DesktopKeyAction::Paste)
        );
        let k_q = Key::Character("q".into());
        assert_eq!(
            translate_winit_key(&k_q, &k_q, None, ModifiersState::SUPER),
            Some(DesktopKeyAction::Key(key_press(
                KeyCode::Char('c'),
                KeyMods::CONTROL
            )))
        );
        // macOS Option+d produces logical '∂', unmodified 'd' -> Alt+d!
        assert_eq!(
            translate_winit_key(
                &Key::Character("∂".into()),
                &Key::Character("d".into()),
                Some("∂"),
                ModifiersState::ALT
            ),
            Some(DesktopKeyAction::Key(key_press(
                KeyCode::Char('d'),
                KeyMods::ALT
            )))
        );
        // macOS Cmd+Left / Cmd+Right -> Home / End
        assert_eq!(
            translate_winit_key(
                &Key::Named(NamedKey::ArrowLeft),
                &Key::Named(NamedKey::ArrowLeft),
                None,
                ModifiersState::SUPER
            ),
            Some(DesktopKeyAction::Key(key_press(
                KeyCode::Home,
                KeyMods::NONE
            )))
        );
        assert_eq!(
            translate_winit_key(
                &Key::Named(NamedKey::Tab),
                &Key::Named(NamedKey::Tab),
                None,
                ModifiersState::SHIFT
            ),
            Some(DesktopKeyAction::Key(key_press(
                KeyCode::BackTab,
                KeyMods::NONE
            )))
        );
        let k_cjk = Key::Character("微".into());
        assert_eq!(
            translate_winit_key(&k_cjk, &k_cjk, Some("微"), ModifiersState::empty()),
            Some(DesktopKeyAction::Key(key_press(
                KeyCode::Char('微'),
                KeyMods::NONE
            )))
        );
        // Unrelated Cmd+X must not leak 'x' into input.
        let k_x = Key::Character("x".into());
        assert_eq!(
            translate_winit_key(&k_x, &k_x, Some("x"), ModifiersState::SUPER),
            None
        );
        // R4 D6: Ctrl+Space, Shift+Insert paste, and non-Latin Ctrl control-char fallback.
        assert_eq!(
            translate_winit_key(
                &Key::Named(NamedKey::Space),
                &Key::Named(NamedKey::Space),
                None,
                ModifiersState::CONTROL
            ),
            Some(DesktopKeyAction::Key(key_press(
                KeyCode::Char(' '),
                KeyMods::CONTROL
            )))
        );
        assert_eq!(
            translate_winit_key(
                &Key::Named(NamedKey::Insert),
                &Key::Named(NamedKey::Insert),
                None,
                ModifiersState::SHIFT
            ),
            Some(DesktopKeyAction::Paste)
        );
        let k_cyr = Key::Character("с".into());
        assert_eq!(
            translate_winit_key(&k_cyr, &k_cyr, Some("\x03"), ModifiersState::CONTROL),
            Some(DesktopKeyAction::Key(key_press(
                KeyCode::Char('c'),
                KeyMods::CONTROL
            )))
        );
        let k_cyr_v = Key::Character("м".into());
        assert_eq!(
            translate_winit_key(&k_cyr_v, &k_cyr_v, Some("\x16"), ModifiersState::CONTROL),
            Some(DesktopKeyAction::Paste)
        );
    }
}
