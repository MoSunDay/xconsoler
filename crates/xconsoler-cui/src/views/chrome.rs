//! Shared low-level scene-building helpers reused by all CUI views (`prompt`,
//! `list`, `status`, and `settings`).

use crate::font::{self, CuiFontStack};
use crate::scene::{CuiScene, DrawOp, FontRole, HitTarget, HitZone, Rect};
use crate::theme::{CuiTheme, Rgba};

/// Outer CUI card background, subtle top glass sheen, and crisp 1px border.
pub(crate) fn paint_card_chrome(scene: &mut CuiScene, w: u32, h: u32, theme: &CuiTheme) {
    let (p, t) = (theme.palette, theme.typo);
    let bounds = Rect { x: 0, y: 0, w, h };
    push_fill_rr(&mut scene.ops, bounds, t.radius_px, p.surface);
    if p.highlight.a > 0 && w > 8 {
        let inset = (t.radius_px.ceil() as u32).max(2);
        if w > inset * 2 {
            scene.ops.push(DrawOp::HLine {
                x: inset as i32,
                y: 1,
                len: w - inset * 2,
                thickness: 1,
                color: p.highlight,
            });
        }
    }
    push_stroke_rr(&mut scene.ops, bounds, t.radius_px, t.border_px, p.border);
}

/// Vertical top-offset and line height centering `size_px` text inside `rect`.
pub(crate) fn center_text_y(
    fonts: &CuiFontStack,
    rect: Rect,
    size_px: u32,
    role: FontRole,
) -> (i32, u32) {
    let line_h = font::shape_line(fonts, "Ag", size_px, role)
        .height_px
        .max(size_px);
    let y = rect.y + ((rect.h as i32 - line_h as i32) / 2).max(0);
    (y, line_h)
}

pub(crate) fn push_fill_rr(ops: &mut Vec<DrawOp>, rect: Rect, radius: f32, color: Rgba) {
    ops.push(DrawOp::FillRoundedRect {
        rect,
        radius,
        color,
    });
}

pub(crate) fn push_stroke_rr(
    ops: &mut Vec<DrawOp>,
    rect: Rect,
    radius: f32,
    thickness: f32,
    color: Rgba,
) {
    ops.push(DrawOp::StrokeRoundedRect {
        rect,
        radius,
        thickness,
        color,
    });
}

pub(crate) fn push_text(
    ops: &mut Vec<DrawOp>,
    x: i32,
    y: i32,
    text: impl Into<String>,
    size_px: u32,
    color: Rgba,
    role: FontRole,
) {
    ops.push(DrawOp::TextRun {
        x,
        y,
        text: text.into(),
        size_px,
        color,
        role,
    });
}

/// Minimal `/settings` shell until `02-4` plugs in the full table & form view.
pub(crate) fn paint_settings_shell(
    scene: &mut CuiScene,
    header: Rect,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) {
    let sz = theme.typo.title_size_px;
    let (ty, _) = center_text_y(fonts, header, sz, FontRole::Mono);
    push_text(
        &mut scene.ops,
        header.x + 8,
        ty,
        "/settings",
        sz,
        theme.palette.accent,
        FontRole::Mono,
    );
    scene.hits.push(HitZone {
        rect: header,
        target: HitTarget::SettingsBack,
    });
}
