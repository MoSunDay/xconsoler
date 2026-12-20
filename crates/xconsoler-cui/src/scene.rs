//! Immutable declarative CUI scene IR (`DrawOp`, `HitZone`, `CuiScene`).
//!
//! Views construct a [`CuiScene`] purely from state + theme + typography metrics;
//! rasterizers paint [`CuiScene::ops`] into an `Argb8888` buffer at any HiDPI
//! scale while pointer/touch handlers query [`CuiScene::hits`].

use crate::theme::Rgba;

/// Logical-pixel axis-aligned rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

/// True when logical point `(lx, ly)` lies within `r` (`[x, x+w) × [y, y+h)`).
pub fn rect_contains(r: Rect, lx: f32, ly: f32) -> bool {
    if !lx.is_finite() || !ly.is_finite() || r.w == 0 || r.h == 0 {
        return false;
    }
    let x0 = r.x as f32;
    let y0 = r.y as f32;
    let x1 = (r.x as i64 + i64::from(r.w)) as f32;
    let y1 = (r.y as i64 + i64::from(r.h)) as f32;
    lx >= x0 && lx < x1 && ly >= y0 && ly < y1
}

/// Font face role selector for a text run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontRole {
    /// Monospace primary CUI ink (prompt, tokens, aligned table columns, badges).
    Mono,
    /// Proportional UI fallback (secondary descriptions / localized hints).
    Ui,
}

/// Pure software-rasterizable drawing primitive in logical coordinates.
#[derive(Debug, Clone, PartialEq)]
pub enum DrawOp {
    FillRect {
        rect: Rect,
        color: Rgba,
    },
    FillRoundedRect {
        rect: Rect,
        radius: f32,
        color: Rgba,
    },
    StrokeRoundedRect {
        rect: Rect,
        radius: f32,
        thickness: f32,
        color: Rgba,
    },
    HLine {
        x: i32,
        y: i32,
        len: u32,
        thickness: u32,
        color: Rgba,
    },
    VLine {
        x: i32,
        y: i32,
        len: u32,
        thickness: u32,
        color: Rgba,
    },
    TextRun {
        x: i32,
        y: i32,
        text: String,
        size_px: u32,
        color: Rgba,
        role: FontRole,
    },
    CaretBlock {
        rect: Rect,
        color: Rgba,
    },
    Underline {
        x: i32,
        y: i32,
        len: u32,
        thickness: u32,
        color: Rgba,
    },
    ClipPush {
        rect: Rect,
    },
    ClipPop,
}

/// Inline row action button inside the `/settings` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsRowAction {
    ToggleExpand,
    Edit,
    AddShortcut,
    Delete,
}

/// Interactive region identifier returned by hit testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HitTarget {
    /// Text input area; `text_x` is the logical x coordinate of the first visible char.
    InputField { text_x: i32 },
    CandidateRow(usize),
    PaletteRow(usize),
    SettingsRow(usize),
    SettingsAction {
        row: usize,
        kind: SettingsRowAction,
    },
    SettingsNewAlias,
    SettingsBack,
    SettingsFormSubmit,
    SettingsFormCancel,
    ModeBadge,
    ClearButton,
    SettingsButton,
    ScrollTrack,
}

/// One interactive hit-testable rectangle in logical coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HitZone {
    pub rect: Rect,
    pub target: HitTarget,
}

/// Complete declarative scene output for one frame.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CuiScene {
    pub logical_w: u32,
    pub logical_h: u32,
    /// Active text caret rectangle in logical coordinates (used by Wayland
    /// `zwp_text_input_v3::set_cursor_rectangle` to anchor IME popups).
    pub caret_rect: Option<Rect>,
    pub ops: Vec<DrawOp>,
    pub hits: Vec<HitZone>,
}

/// Construct an empty scene of size `(logical_w, logical_h)`.
pub fn empty_scene(logical_w: u32, logical_h: u32) -> CuiScene {
    CuiScene {
        logical_w,
        logical_h,
        caret_rect: None,
        ops: Vec::new(),
        hits: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_contains_uses_half_open_bounds_and_rejects_nan() {
        let r = Rect {
            x: 10,
            y: 20,
            w: 100,
            h: 30,
        };
        assert!(rect_contains(r, 10.0, 20.0));
        assert!(rect_contains(r, 109.9, 49.9));
        assert!(!rect_contains(r, 110.0, 20.0));
        assert!(!rect_contains(r, 10.0, 50.0));
        assert!(!rect_contains(r, 9.9, 25.0));
        assert!(!rect_contains(r, f32::NAN, 25.0));
        assert!(!rect_contains(Rect::default(), 0.0, 0.0));
    }
}
