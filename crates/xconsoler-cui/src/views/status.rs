//! Bottom CUI status / adaptive key-hint rail.
//!
//! Prioritizes transient execution feedback (`✓` / `✗`); when idle, fits the
//! longest prefix of whole key-hint segments for the available pixel width
//! (never clips mid-word).

use xconsoler_core::ime;
use xconsoler_core::keyspec;
use xconsoler_core::state::App;

use crate::font::{self, CuiFontStack};
use crate::scene::{CuiScene, DrawOp, FontRole, Rect};
use crate::theme::CuiTheme;
use crate::views::chrome::{center_text_y, push_text};
use crate::views::CuiViewState;

/// Paint the bottom status / key-hint rail inside `rect`.
pub fn paint_status_rail(
    scene: &mut CuiScene,
    app: &App,
    view: &CuiViewState,
    rect: Rect,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) {
    if rect.w < 24 || rect.h < 12 {
        return;
    }
    let p = theme.palette;
    let sz = theme.typo.small_size_px.saturating_sub(1).max(10);
    scene.ops.push(DrawOp::HLine {
        x: rect.x,
        y: rect.y + 1,
        len: rect.w,
        thickness: 1,
        color: p.divider,
    });

    let inner = Rect {
        x: rect.x + 6,
        y: rect.y + 2,
        w: rect.w.saturating_sub(12),
        h: rect.h.saturating_sub(2),
    };
    let (ty, _) = center_text_y(fonts, inner, sz, FontRole::Mono);

    if let Some((ok, msg)) = &app.status {
        let (mark, col) = if *ok { ("✓ ", p.ok) } else { ("✗ ", p.err) };
        let mark_w = font::measure_text(fonts, mark, sz, FontRole::Mono);
        push_text(&mut scene.ops, inner.x, ty, mark, sz, col, FontRole::Mono);
        let text = font::elide_to_px(fonts, msg, sz, FontRole::Mono, inner.w.saturating_sub(mark_w));
        let msg_col = if *ok { p.ok } else { p.text };
        push_text(
            &mut scene.ops,
            inner.x + mark_w as i32,
            ty,
            text,
            sz,
            msg_col,
            FontRole::Mono,
        );
        return;
    }

    let segs = status_hint_segments(app, view);
    let fitted = fit_whole_segments(&segs, inner.w, sz, fonts);
    let mut pen_x = inner.x;
    for (i, (key, action)) in fitted.iter().enumerate() {
        if i > 0 {
            let sep = " · ";
            push_text(&mut scene.ops, pen_x, ty, sep, sz, p.text_muted, FontRole::Mono);
            pen_x += font::measure_text(fonts, sep, sz, FontRole::Mono) as i32;
        }
        push_text(&mut scene.ops, pen_x, ty, key.as_str(), sz, p.text_secondary, FontRole::Mono);
        pen_x += font::measure_text(fonts, key, sz, FontRole::Mono) as i32;
        let act = format!(" {action}");
        let aw = font::measure_text(fonts, &act, sz, FontRole::Mono);
        push_text(&mut scene.ops, pen_x, ty, act, sz, p.text_muted, FontRole::Mono);
        pen_x += aw as i32;
    }
}

fn status_hint_segments(app: &App, view: &CuiViewState) -> Vec<(String, &'static str)> {
    if ime::is_composing(&view.ime) {
        return vec![
            ("Enter".into(), "commit IME"),
            ("Esc".into(), "cancel IME"),
        ];
    }
    if app.palette.is_some() {
        return vec![
            ("Enter".into(), "accept"),
            ("↑↓/Tab".into(), "select"),
            ("Esc".into(), "close"),
        ];
    }
    let wake = keyspec::describe(&app.wake);
    vec![
        ("Enter".into(), "run"),
        ("↑↓/Tab".into(), "select"),
        ("1..9".into(), "quick"),
        ("Ctrl+P".into(), "cmds"),
        (wake, "hide"),
        ("Esc".into(), "close"),
    ]
}

/// Keep the longest prefix of whole `(key, action)` segments whose combined
/// pixel width fits inside `max_w` (single forward pass, zero allocations).
fn fit_whole_segments<'a>(
    segs: &'a [(String, &'static str)],
    max_w: u32,
    sz: u32,
    fonts: &CuiFontStack,
) -> &'a [(String, &'static str)] {
    if segs.is_empty() {
        return segs;
    }
    let sep_w = font::measure_text(fonts, " · ", sz, FontRole::Mono);
    let sp_w = font::measure_text(fonts, " ", sz, FontRole::Mono);
    let mut used = 0u32;
    let mut keep = 0usize;
    for (i, (k, a)) in segs.iter().enumerate() {
        let w = (if i > 0 { sep_w } else { 0 })
            + font::measure_text(fonts, k, sz, FontRole::Mono)
            + sp_w
            + font::measure_text(fonts, a, sz, FontRole::Mono);
        if i > 0 && used.saturating_add(w) > max_w {
            break;
        }
        used = used.saturating_add(w);
        keep = i + 1;
    }
    &segs[..keep.max(1)]
}
