//! Toolkit-agnostic input events for `xconsoler-core`.
//!
//! Plain data structures + free functions: terminal (`crossterm`), Wayland
//! (`xkbcommon` / `wl_pointer` / `zwp_text_input_v3`), and embedded hosts
//! translate their native events into these types before invoking
//! `action::on_key`, `keyspec::matches`, or `settings::handle_key`.

use std::ops::BitOr;

/// Logical key identifier independent of any terminal or GUI backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyCode {
    Char(char),
    Enter,
    Esc,
    Tab,
    BackTab,
    Backspace,
    Delete,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
}

/// Modifier key flags carried alongside a [`KeyPress`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct KeyMods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_key: bool,
}

impl KeyMods {
    pub const NONE: Self = Self {
        ctrl: false,
        alt: false,
        shift: false,
        super_key: false,
    };

    pub const CONTROL: Self = Self {
        ctrl: true,
        alt: false,
        shift: false,
        super_key: false,
    };

    pub const ALT: Self = Self {
        ctrl: false,
        alt: true,
        shift: false,
        super_key: false,
    };

    pub const SHIFT: Self = Self {
        ctrl: false,
        alt: false,
        shift: true,
        super_key: false,
    };

    pub const SUPER: Self = Self {
        ctrl: false,
        alt: false,
        shift: false,
        super_key: true,
    };
}

impl BitOr for KeyMods {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        mods_union(self, rhs)
    }
}

/// True when no modifier flags are set.
pub const fn mods_is_empty(m: KeyMods) -> bool {
    !m.ctrl && !m.alt && !m.shift && !m.super_key
}

/// Bitwise union of two modifier masks.
pub const fn mods_union(a: KeyMods, b: KeyMods) -> KeyMods {
    KeyMods {
        ctrl: a.ctrl || b.ctrl,
        alt: a.alt || b.alt,
        shift: a.shift || b.shift,
        super_key: a.super_key || b.super_key,
    }
}

/// Key transition kind (used to ignore release/repeat duplicates).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyKind {
    Press,
    Repeat,
    Release,
}

/// One logical key event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyPress {
    pub code: KeyCode,
    pub mods: KeyMods,
    pub kind: KeyKind,
}

/// Construct a [`KeyKind::Press`] event.
pub const fn key_press(code: KeyCode, mods: KeyMods) -> KeyPress {
    KeyPress {
        code,
        mods,
        kind: KeyKind::Press,
    }
}

/// Construct a [`KeyPress`] with an explicit transition [`KeyKind`].
pub const fn key_with_kind(code: KeyCode, mods: KeyMods, kind: KeyKind) -> KeyPress {
    KeyPress { code, mods, kind }
}

/// True when `key` is a fresh key press (not repeat or release).
pub const fn is_press(key: &KeyPress) -> bool {
    matches!(key.kind, KeyKind::Press)
}

/// Mouse/touch button identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PointerButton {
    Left,
    Right,
    Middle,
}

/// Pointer/touch events in logical surface coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PointerEvent {
    Move {
        x: f32,
        y: f32,
    },
    Down {
        button: PointerButton,
        x: f32,
        y: f32,
    },
    Up {
        button: PointerButton,
        x: f32,
        y: f32,
    },
    Scroll {
        delta_x: f32,
        delta_y: f32,
        /// `true` for discrete mouse-wheel line detents, `false` for continuous
        /// touchpad/trackpad pixel deltas.
        discrete: bool,
        x: f32,
        y: f32,
    },
    Leave,
}

/// Input-method (fcitx5 / ibus / Wayland `zwp_text_input_v3`) composition events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImeEvent {
    Preedit {
        text: String,
        cursor: Option<(usize, usize)>,
    },
    Commit(String),
    Cancel,
}

/// Unified toolkit-agnostic input event consumed by CUI and embedded hosts.
#[derive(Debug, Clone, PartialEq)]
pub enum InputEvent {
    Key(KeyPress),
    Pointer(PointerEvent),
    Ime(ImeEvent),
    FocusChanged(bool),
    Paste(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_mods_combine_and_detect_empty() {
        assert!(mods_is_empty(KeyMods::NONE));
        assert!(!mods_is_empty(KeyMods::ALT));
        assert!(!mods_is_empty(KeyMods::SUPER));

        let both = KeyMods::ALT | KeyMods::CONTROL;
        assert!(both.alt && both.ctrl && !both.shift && !both.super_key);
        assert!(!mods_is_empty(both));
    }

    #[test]
    fn key_press_constructors_preserve_kind_and_fields() {
        let p = key_press(KeyCode::Char('d'), KeyMods::ALT);
        assert!(is_press(&p));
        assert_eq!(p.code, KeyCode::Char('d'));
        assert_eq!(p.mods, KeyMods::ALT);

        let r = key_with_kind(KeyCode::Enter, KeyMods::NONE, KeyKind::Release);
        assert!(!is_press(&r));
        assert_eq!(r.kind, KeyKind::Release);

        let rep = key_with_kind(KeyCode::Backspace, KeyMods::NONE, KeyKind::Repeat);
        assert!(!is_press(&rep));
        assert_eq!(rep.kind, KeyKind::Repeat);
    }

    #[test]
    fn input_event_covers_key_pointer_ime_focus_and_paste() {
        let events = [
            InputEvent::Key(key_press(KeyCode::Tab, KeyMods::NONE)),
            InputEvent::Pointer(PointerEvent::Down {
                button: PointerButton::Left,
                x: 12.0,
                y: 24.0,
            }),
            InputEvent::Pointer(PointerEvent::Scroll {
                delta_x: 0.0,
                delta_y: -1.0,
                discrete: true,
                x: 10.0,
                y: 40.0,
            }),
            InputEvent::Pointer(PointerEvent::Leave),
            InputEvent::Ime(ImeEvent::Preedit {
                text: "ni".to_string(),
                cursor: Some((0, 2)),
            }),
            InputEvent::Ime(ImeEvent::Commit("你".to_string())),
            InputEvent::Ime(ImeEvent::Cancel),
            InputEvent::FocusChanged(false),
            InputEvent::Paste("hello".to_string()),
        ];
        assert_eq!(events.len(), 9);
    }
}
