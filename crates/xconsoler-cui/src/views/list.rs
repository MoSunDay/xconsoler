//! Unified CUI candidate list & command-palette scene painting: section header
//! rule, aligned multi-column rows, matched-char highlights, quick badges, and
//! slim CUI scrollbar.

use xconsoler_core::state::App;

use crate::font::{self, CuiFontStack};
use crate::layout::{scroll_window, BarMetrics};
use crate::scene::{CuiScene, DrawOp, FontRole, HitTarget, HitZone, Rect};
use crate::theme::{with_alpha, CuiTheme, Rgba};
use crate::views::chrome::{center_text_y, push_fill_rr, push_text};
use crate::views::list_model::{collect_rows, matched_char_mask, RowView};
use crate::views::CuiViewState;

const GLYPH_COL_W: u32 = 22;
const BADGE_MIN_W: u32 = 22;
const SCROLLBAR_W: u32 = 8;

/// Paint section header, aligned candidate/palette rows, and optional scrollbar.
pub fn paint_list(
    scene: &mut CuiScene,
    app: &App,
    view: &CuiViewState,
    metrics: &BarMetrics,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) {
    if metrics.visible_rows == 0 {
        return;
    }
    let (title, rows, selected_idx, query) = collect_rows(app, theme);
    let total = rows.len();
    let start = scroll_window(total, metrics.visible_rows, selected_idx, view.scroll_offset);
    if let Some(hdr) = metrics.list_header_rect {
        let range = (total > metrics.visible_rows).then(|| {
            format!(
                "{}-{}/{}",
                start + 1,
                (start + metrics.visible_rows).min(total),
                total
            )
        });
        paint_section_header(scene, hdr, &title, range.as_deref(), fonts, theme);
    }
    if let Some(body) = metrics.list_body_rect {
        paint_rows(
            scene,
            body,
            &rows,
            start,
            metrics.visible_rows,
            selected_idx,
            &query,
            view,
            fonts,
            theme,
        );
    }
}

fn paint_section_header(
    scene: &mut CuiScene,
    rect: Rect,
    title: &str,
    range_tag: Option<&str>,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) {
    let p = theme.palette;
    let sz = theme.typo.small_size_px.saturating_sub(1).max(10);
    let (ty, _) = center_text_y(fonts, rect, sz, FontRole::Mono);
    let title_x = rect.x + 6;
    let title_w = font::measure_text(fonts, title, sz, FontRole::Mono);
    push_text(&mut scene.ops, title_x, ty, title, sz, p.text_muted, FontRole::Mono);

    let mut right_edge = rect.x + rect.w as i32 - 6;
    if let Some(tag) = range_tag {
        let tag_w = font::measure_text(fonts, tag, sz, FontRole::Mono);
        let tag_x = right_edge - tag_w as i32;
        if tag_x > title_x + title_w as i32 + 18 {
            push_text(&mut scene.ops, tag_x, ty, tag, sz, p.text_muted, FontRole::Mono);
            right_edge = tag_x - 8;
        }
    }
    let line_x = title_x + title_w as i32 + 10;
    if right_edge > line_x + 4 {
        scene.ops.push(DrawOp::HLine {
            x: line_x,
            y: rect.y + (rect.h / 2) as i32,
            len: (right_edge - line_x) as u32,
            thickness: 1,
            color: p.divider,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_rows(
    scene: &mut CuiScene,
    body: Rect,
    rows: &[RowView],
    start: usize,
    visible: usize,
    selected_idx: usize,
    query: &str,
    view: &CuiViewState,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) {
    let (p, t) = (theme.palette, theme.typo);
    let has_scroll = rows.len() > visible;
    let row_w = if has_scroll {
        body.w.saturating_sub(SCROLLBAR_W + 2)
    } else {
        body.w
    };

    for (rel, (abs_idx, rv)) in rows.iter().enumerate().skip(start).take(visible).enumerate() {
        let r = Rect {
            x: body.x,
            y: body.y + (rel as u32 * t.row_h) as i32,
            w: row_w,
            h: t.row_h,
        };
        let is_selected = abs_idx == selected_idx;
        if is_selected {
            push_fill_rr(&mut scene.ops, r, 4.0, p.row_selected);
            scene.ops.push(DrawOp::VLine {
                x: r.x,
                y: r.y + 3,
                len: r.h.saturating_sub(6),
                thickness: 2,
                color: p.accent,
            });
        } else if view.hover == Some(rv.target) {
            push_fill_rr(&mut scene.ops, r, 4.0, p.row_hover);
        }
        paint_row_columns(scene, r, rv, rel, is_selected, query, fonts, theme);
        scene.hits.push(HitZone {
            rect: r,
            target: rv.target,
        });
    }
    if has_scroll {
        paint_scrollbar(scene, body, rows.len(), visible, start, theme);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_row_columns(
    scene: &mut CuiScene,
    r: Rect,
    rv: &RowView,
    rel_idx: usize,
    selected: bool,
    query: &str,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) {
    let (p, t) = (theme.palette, theme.typo);
    let sz = t.font_size_px.saturating_sub(1).max(12);
    let (ty, line_h) = center_text_y(fonts, r, sz, FontRole::Mono);

    let glyph_x = r.x + 10;
    let g_col = if selected { p.accent } else { rv.glyph_color };
    push_text(&mut scene.ops, glyph_x, ty, rv.glyph, sz, g_col, FontRole::Mono);

    let content_x = glyph_x + GLYPH_COL_W as i32;
    let right_limit = r.x + r.w as i32 - 8;
    let content_right = if rel_idx < 9 && r.w > 180 {
        paint_quick_badge(scene, right_limit, r, rel_idx + 1, selected, fonts, theme) - 10
    } else {
        right_limit
    };
    let content_w = (content_right - content_x).max(0) as u32;
    if content_w < 20 {
        return;
    }

    let has_sec = !rv.secondary.is_empty() && content_w >= 210;
    let primary_max = if has_sec {
        ((content_w * 42) / 100).clamp(110, 260).min(content_w - 80)
    } else {
        content_w
    };
    let primary_shown = font::elide_to_px(fonts, &rv.primary, sz, FontRole::Mono, primary_max);
    let hit_fg = if selected && !p.is_light {
        p.warn
    } else {
        p.accent
    };
    paint_highlighted_text(
        scene,
        content_x,
        ty,
        line_h,
        &primary_shown,
        query,
        sz,
        p.text,
        hit_fg,
        fonts,
    );

    if has_sec {
        let sec_x = content_x + primary_max as i32 + 12;
        let sec_w = (content_right - sec_x).max(0) as u32;
        if sec_w >= 24 {
            let sec_sz = t.small_size_px;
            let (sec_y, _) = center_text_y(fonts, r, sec_sz, FontRole::Ui);
            let sec_shown = font::elide_to_px(fonts, &rv.secondary, sec_sz, FontRole::Ui, sec_w);
            let fg = if selected { p.text_secondary } else { p.text_muted };
            push_text(&mut scene.ops, sec_x, sec_y, sec_shown, sec_sz, fg, FontRole::Ui);
        }
    }
}

fn paint_quick_badge(
    scene: &mut CuiScene,
    right_edge: i32,
    row_rect: Rect,
    num: usize,
    selected: bool,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) -> i32 {
    let p = theme.palette;
    let sz = theme.typo.small_size_px.saturating_sub(2).max(10);
    let text = num.to_string();
    let tw = font::measure_text(fonts, &text, sz, FontRole::Mono);
    let w = (tw + 10).max(BADGE_MIN_W);
    let h = (sz + 6).min(row_rect.h.saturating_sub(8)).max(16);
    let br = Rect {
        x: right_edge - w as i32,
        y: row_rect.y + ((row_rect.h as i32 - h as i32) / 2).max(0),
        w,
        h,
    };
    let bg = if selected { p.accent_soft } else { p.divider };
    let fg = if selected { p.text } else { p.text_muted };
    push_fill_rr(&mut scene.ops, br, 3.0, bg);
    let (ty, _) = center_text_y(fonts, br, sz, FontRole::Mono);
    let tx = br.x + ((br.w as i32 - tw as i32) / 2).max(0);
    push_text(&mut scene.ops, tx, ty, text, sz, fg, FontRole::Mono);
    br.x
}

#[allow(clippy::too_many_arguments)]
fn paint_highlighted_text(
    scene: &mut CuiScene,
    x: i32,
    y: i32,
    line_h: u32,
    text: &str,
    query: &str,
    size_px: u32,
    base_color: Rgba,
    hit_color: Rgba,
    fonts: &CuiFontStack,
) {
    let mask = matched_char_mask(query, text);
    let chars: Vec<char> = text.chars().collect();
    let (mut i, mut pen_x) = (0, x);
    while i < chars.len() {
        let is_hit = mask[i];
        let mut j = i + 1;
        while j < chars.len() && mask[j] == is_hit {
            j += 1;
        }
        let chunk: String = chars[i..j].iter().collect();
        let cw = font::measure_text(fonts, &chunk, size_px, FontRole::Mono);
        let col = if is_hit { hit_color } else { base_color };
        push_text(&mut scene.ops, pen_x, y, chunk, size_px, col, FontRole::Mono);
        if is_hit && cw > 0 {
            scene.ops.push(DrawOp::Underline {
                x: pen_x,
                y: y + line_h as i32 + 1,
                len: cw,
                thickness: 1,
                color: with_alpha(hit_color, 175),
            });
        }
        pen_x += cw as i32;
        i = j;
    }
}

fn paint_scrollbar(
    scene: &mut CuiScene,
    body: Rect,
    total: usize,
    visible: usize,
    start: usize,
    theme: &CuiTheme,
) {
    let p = theme.palette;
    let track = Rect {
        x: body.x + body.w as i32 - SCROLLBAR_W as i32,
        y: body.y + 2,
        w: SCROLLBAR_W,
        h: body.h.saturating_sub(4),
    };
    if track.h < 8 {
        return;
    }
    let bar_x = track.x + (SCROLLBAR_W as i32 - 3) / 2;
    push_fill_rr(
        &mut scene.ops,
        Rect { x: bar_x, y: track.y, w: 3, h: track.h },
        1.5,
        p.divider,
    );
    let thumb_h = (((visible as f32 / total as f32) * track.h as f32).round() as u32)
        .max(16)
        .min(track.h);
    let max_off = total.saturating_sub(visible).max(1);
    let travel = track.h.saturating_sub(thumb_h);
    let thumb_y = track.y + ((start as f32 / max_off as f32) * travel as f32).round() as i32;
    push_fill_rr(
        &mut scene.ops,
        Rect { x: bar_x, y: thumb_y, w: 3, h: thumb_h },
        1.5,
        with_alpha(p.accent, 170),
    );
    scene.hits.push(HitZone {
        rect: track,
        target: HitTarget::ScrollTrack,
    });
}
