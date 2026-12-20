//! Pure translation from `crossterm::event::KeyEvent` into toolkit-agnostic
//! `xconsoler_core::input::KeyPress`. Keeps the TUI shell decoupled from core
//! state transitions.

use crossterm::event::{
    KeyCode as CtCode, KeyEvent as CtKeyEvent, KeyEventKind as CtKind, KeyModifiers as CtMods,
};

use xconsoler_core::input::{key_with_kind, KeyCode, KeyKind, KeyMods, KeyPress};

/// Translate crossterm modifier bitflags into [`KeyMods`].
pub fn from_crossterm_mods(mods: CtMods) -> KeyMods {
    KeyMods {
        ctrl: mods.contains(CtMods::CONTROL),
        alt: mods.contains(CtMods::ALT),
        shift: mods.contains(CtMods::SHIFT),
        super_key: mods.contains(CtMods::SUPER),
    }
}

/// Translate crossterm key transition kind into [`KeyKind`].
pub fn from_crossterm_kind(kind: CtKind) -> KeyKind {
    match kind {
        CtKind::Press => KeyKind::Press,
        CtKind::Repeat => KeyKind::Repeat,
        CtKind::Release => KeyKind::Release,
    }
}

/// Translate crossterm [`CtCode`] into core [`KeyCode`]; unmapped terminal-only
/// keys (e.g. function/media keys) return `None`.
pub fn from_crossterm_code(code: CtCode) -> Option<KeyCode> {
    Some(match code {
        CtCode::Char(c) => KeyCode::Char(c),
        CtCode::Enter => KeyCode::Enter,
        CtCode::Esc => KeyCode::Esc,
        CtCode::Tab => KeyCode::Tab,
        CtCode::BackTab => KeyCode::BackTab,
        CtCode::Backspace => KeyCode::Backspace,
        CtCode::Delete => KeyCode::Delete,
        CtCode::Up => KeyCode::Up,
        CtCode::Down => KeyCode::Down,
        CtCode::Left => KeyCode::Left,
        CtCode::Right => KeyCode::Right,
        CtCode::Home => KeyCode::Home,
        CtCode::End => KeyCode::End,
        CtCode::PageUp => KeyCode::PageUp,
        CtCode::PageDown => KeyCode::PageDown,
        _ => return None,
    })
}

/// Translate a full crossterm [`CtKeyEvent`] into [`KeyPress`].
pub fn from_crossterm_key(key: CtKeyEvent) -> Option<KeyPress> {
    let code = from_crossterm_code(key.code)?;
    Some(key_with_kind(
        code,
        from_crossterm_mods(key.modifiers),
        from_crossterm_kind(key.kind),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_modifiers_kind_and_common_keys() {
        let ev = CtKeyEvent::new_with_kind(
            CtCode::Char('d'),
            CtMods::ALT | CtMods::SHIFT,
            CtKind::Press,
        );
        let mapped = from_crossterm_key(ev).expect("char maps");
        assert_eq!(mapped.code, KeyCode::Char('d'));
        assert!(mapped.mods.alt && mapped.mods.shift && !mapped.mods.ctrl && !mapped.mods.super_key);
        assert_eq!(mapped.kind, KeyKind::Press);

        let release = CtKeyEvent::new_with_kind(CtCode::Enter, CtMods::CONTROL, CtKind::Release);
        let mapped = from_crossterm_key(release).expect("enter maps");
        assert_eq!(mapped.code, KeyCode::Enter);
        assert!(mapped.mods.ctrl && !mapped.mods.alt);
        assert_eq!(mapped.kind, KeyKind::Release);
    }

    #[test]
    fn converts_navigation_and_backtab_and_drops_unmapped_keys() {
        assert_eq!(from_crossterm_code(CtCode::BackTab), Some(KeyCode::BackTab));
        assert_eq!(from_crossterm_code(CtCode::PageUp), Some(KeyCode::PageUp));
        assert_eq!(
            from_crossterm_code(CtCode::PageDown),
            Some(KeyCode::PageDown)
        );
        assert_eq!(from_crossterm_code(CtCode::F(12)), None);
        assert_eq!(
            from_crossterm_key(CtKeyEvent::new(CtCode::F(1), CtMods::NONE)),
            None
        );
    }
}
