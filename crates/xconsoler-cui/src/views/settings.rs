//! Self-drawn CUI `/settings` page shell: header bar (`settings` + platform
//! badge + `[+n 新建别名]` / `[← Esc 返回]`), table header, list footer status
//! + adaptive key-hint rail, and dispatch to row/form builders.

use xconsoler_core::alias::AliasDef;
use xconsoler_core::platform;
use xconsoler_core::settings::{self, Row, Settings};

use crate::font::{self, CuiFontStack};
use crate::layout::{scroll_window, SettingsMetrics};
use crate::scene::{CuiScene, DrawOp, FontRole, HitTarget, HitZone, Rect};
use crate::theme::{with_alpha, CuiTheme, Rgba};
use crate::views::chrome::{
    center_text_y, paint_scrollbar, push_fill_rr, push_stroke_rr, push_text,
};
use crate::views::settings_form::paint_form_panel;
use crate::views::settings_rows::{compute_columns, paint_table_rows, TableCols};
use crate::views::CuiViewState;

const SCROLLBAR_W: u32 = 8;

const LIST_HINTS: [(&str, &str); 9] = [
    ("↑↓/jk", "move"),
    ("Enter/→", "expand"),
    ("←", "collapse"),
    ("n", "new"),
    ("e", "edit"),
    ("s", "shortcut"),
    ("t", "trigger"),
    ("d", "del"),
    ("Esc", "back"),
];

/// Paint the full self-drawn CUI `/settings` screen into `scene`.
#[allow(dead_code)]
pub fn paint_settings(
    scene: &mut CuiScene,
    st: &Settings,
    aliases: &[AliasDef],
    view: &CuiViewState,
    metrics: &SettingsMetrics,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) {
    let all_rows = settings::rows(aliases, st.expanded);
    paint_settings_with_rows(scene, st, aliases, &all_rows, view, metrics, fonts, theme);
}

/// Paint `/settings` using a precomputed `all_rows` slice so callers avoid
/// rebuilding `settings::rows` multiple times per frame.
#[allow(clippy::too_many_arguments)]
pub fn paint_settings_with_rows(
    scene: &mut CuiScene,
    st: &Settings,
    aliases: &[AliasDef],
    all_rows: &[Row],
    view: &CuiViewState,
    metrics: &SettingsMetrics,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) {
    paint_header(scene, st, aliases.len(), view, metrics.header_rect, fonts, theme);
    let has_scroll = all_rows.len() > metrics.visible_rows;
    let row_w = if has_scroll {
        metrics.table_body_rect.w.saturating_sub(SCROLLBAR_W + 2)
    } else {
        metrics.table_body_rect.w
    };
    let cols = compute_columns(metrics.table_body_rect.x, row_w);
    paint_table_header(scene, st, metrics.table_header_rect, &cols, fonts, theme);

    let start = scroll_window(all_rows.len(), metrics.visible_rows, st.cursor, view.scroll_offset);
    paint_table_rows(
        scene, st, aliases, all_rows, start, metrics, row_w, &cols, view, fonts, theme,
    );
    if has_scroll {
        paint_scrollbar(
            scene,
            metrics.table_body_rect,
            all_rows.len(),
            metrics.visible_rows,
            start,
            SCROLLBAR_W,
            theme,
        );
    }

    let footer = metrics.footer_rect;
    if footer.w >= 40 && footer.h >= 24 {
        scene.ops.push(DrawOp::HLine {
            x: footer.x,
            y: footer.y + 1,
            len: footer.w,
            thickness: 1,
            color: theme.palette.divider,
        });
        match st.form.as_ref() {
            Some(form) => paint_form_panel(scene, form, view, footer, fonts, theme),
            None => paint_list_footer(scene, st, aliases, all_rows, footer, fonts, theme),
        }
    }
}

fn paint_header(
    scene: &mut CuiScene,
    st: &Settings,
    alias_count: usize,
    view: &CuiViewState,
    rect: Rect,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) {
    let (p, t) = (theme.palette, theme.typo);
    let (ty, _) = center_text_y(fonts, rect, t.title_size_px, FontRole::Mono);
    let mut lx = rect.x + 6;
    push_text(&mut scene.ops, lx, ty, "settings", t.title_size_px, p.accent, FontRole::Mono);
    lx += font::measure_text(fonts, "settings", t.title_size_px, FontRole::Mono) as i32 + 10;

    let plat = platform::name(st.platform);
    let psz = t.small_size_px.saturating_sub(1).max(10);
    let pw = font::measure_text(fonts, plat, psz, FontRole::Mono) + 12;
    let ph = (psz + 6).min(rect.h.saturating_sub(10)).max(16);
    let pr = Rect {
        x: lx,
        y: rect.y + ((rect.h as i32 - ph as i32) / 2).max(0),
        w: pw,
        h: ph,
    };
    push_fill_rr(&mut scene.ops, pr, 3.0, with_alpha(p.ok, if p.is_light { 30 } else { 42 }));
    push_stroke_rr(&mut scene.ops, pr, 3.0, 1.0, with_alpha(p.ok, 130));
    let (pty, _) = center_text_y(fonts, pr, psz, FontRole::Mono);
    push_text(&mut scene.ops, pr.x + 6, pty, plat, psz, p.ok, FontRole::Mono);
    lx = pr.x + pr.w as i32 + 10;

    let right_edge = rect.x + rect.w as i32 - 4;
    let back_r = paint_header_btn(
        scene, right_edge, rect, "[← Esc 返回]", view.hover == Some(HitTarget::SettingsBack),
        p.text_secondary, fonts, theme,
    );
    let new_r_opt = if back_r.x > lx + 96 {
        let r = paint_header_btn(
            scene, back_r.x - 8, rect, "[+n 新建别名]", view.hover == Some(HitTarget::SettingsNewAlias),
            p.accent, fonts, theme,
        );
        scene.hits.push(HitZone { rect: r, target: HitTarget::SettingsNewAlias });
        Some(r)
    } else {
        None
    };
    let count_limit = new_r_opt.map(|r| r.x).unwrap_or(back_r.x);
    let count_text = format!("{alias_count} aliases");
    let count_w = font::measure_text(fonts, &count_text, psz, FontRole::Mono) as i32;
    if lx + count_w + 8 <= count_limit {
        let (cy, _) = center_text_y(fonts, rect, psz, FontRole::Mono);
        push_text(&mut scene.ops, lx, cy, count_text, psz, p.text_muted, FontRole::Mono);
    }
    scene.hits.push(HitZone { rect: back_r, target: HitTarget::SettingsBack });
    scene.ops.push(DrawOp::HLine {
        x: rect.x,
        y: rect.y + rect.h as i32 - 1,
        len: rect.w,
        thickness: 1,
        color: p.divider,
    });
}

#[allow(clippy::too_many_arguments)]
fn paint_header_btn(
    scene: &mut CuiScene,
    right_edge: i32,
    header: Rect,
    label: &str,
    hovered: bool,
    fg: Rgba,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) -> Rect {
    let sz = theme.typo.small_size_px;
    let tw = font::measure_text(fonts, label, sz, FontRole::Mono);
    let w = tw + 12;
    let h = (sz + 10).min(header.h.saturating_sub(8)).max(20);
    let r = Rect {
        x: right_edge - w as i32,
        y: header.y + ((header.h as i32 - h as i32) / 2).max(0),
        w,
        h,
    };
    push_fill_rr(&mut scene.ops, r, 3.0, with_alpha(fg, if hovered { 64 } else { 22 }));
    push_stroke_rr(&mut scene.ops, r, 3.0, 1.0, with_alpha(fg, if hovered { 200 } else { 90 }));
    let (ty, _) = center_text_y(fonts, r, sz, FontRole::Mono);
    push_text(&mut scene.ops, r.x + 6, ty, label, sz, fg, FontRole::Mono);
    r
}

fn paint_table_header(
    scene: &mut CuiScene,
    st: &Settings,
    rect: Rect,
    cols: &TableCols,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) {
    let p = theme.palette;
    let sz = theme.typo.small_size_px.saturating_sub(1).max(10);
    let (ty, _) = center_text_y(fonts, rect, sz, FontRole::Mono);
    let plat_cmd = format!("{} cmd", platform::name(st.platform));
    for (x, w, lbl) in [
        (cols.name_x, cols.name_w, "name"),
        (cols.trig_x, cols.trig_w, "triggers"),
        (cols.cmd_x, cols.cmd_w, plat_cmd.as_str()),
        (cols.sc_x, cols.sc_w, "shortcuts"),
    ] {
        if w >= 20 {
            let txt = font::elide_to_px(fonts, lbl, sz, FontRole::Mono, w);
            push_text(&mut scene.ops, x, ty, txt, sz, p.text_muted, FontRole::Mono);
        }
    }
    scene.ops.push(DrawOp::HLine {
        x: rect.x,
        y: rect.y + rect.h as i32 - 1,
        len: rect.w,
        thickness: 1,
        color: p.divider,
    });
}

#[allow(clippy::too_many_arguments)]
fn paint_list_footer(
    scene: &mut CuiScene,
    st: &Settings,
    aliases: &[AliasDef],
    all_rows: &[Row],
    rect: Rect,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) {
    let p = theme.palette;
    let sz = theme.typo.small_size_px.saturating_sub(1).max(10);
    let half_h = rect.h.saturating_sub(4) / 2;
    let top_band = Rect {
        x: rect.x + 6,
        y: rect.y + 3,
        w: rect.w.saturating_sub(12),
        h: half_h.max(14),
    };
    let bot_band = Rect {
        x: rect.x + 6,
        y: top_band.y + top_band.h as i32,
        w: top_band.w,
        h: rect.h.saturating_sub(half_h + 4).max(14),
    };
    let (ty, _) = center_text_y(fonts, top_band, sz, FontRole::Mono);
    if let Some((ok, msg)) = &st.status {
        let (mark, col) = if *ok { ("✓ ", p.ok) } else { ("✗ ", p.err) };
        let mw = font::measure_text(fonts, mark, sz, FontRole::Mono);
        push_text(&mut scene.ops, top_band.x, ty, mark, sz, col, FontRole::Mono);
        let txt = font::elide_to_px(fonts, msg, sz, FontRole::Mono, top_band.w.saturating_sub(mw));
        push_text(&mut scene.ops, top_band.x + mw as i32, ty, txt, sz, if *ok { p.ok } else { p.text }, FontRole::Mono);
    } else {
        let summary = selection_summary(st, aliases, all_rows);
        let txt = font::elide_to_px(fonts, &summary, sz, FontRole::Mono, top_band.w);
        push_text(&mut scene.ops, top_band.x, ty, txt, sz, p.text_muted, FontRole::Mono);
    }

    let (hy, _) = center_text_y(fonts, bot_band, sz, FontRole::Mono);
    let fitted = fit_hint_pairs(&LIST_HINTS, bot_band.w, sz, fonts);
    let mut pen_x = bot_band.x;
    for (i, (k, act)) in fitted.iter().enumerate() {
        if i > 0 {
            push_text(&mut scene.ops, pen_x, hy, " · ", sz, p.text_muted, FontRole::Mono);
            pen_x += font::measure_text(fonts, " · ", sz, FontRole::Mono) as i32;
        }
        push_text(&mut scene.ops, pen_x, hy, *k, sz, p.text_secondary, FontRole::Mono);
        pen_x += font::measure_text(fonts, k, sz, FontRole::Mono) as i32;
        let tail = format!(" {act}");
        let tw = font::measure_text(fonts, &tail, sz, FontRole::Mono);
        push_text(&mut scene.ops, pen_x, hy, tail, sz, p.text_muted, FontRole::Mono);
        pen_x += tw as i32;
    }
}

fn selection_summary(st: &Settings, aliases: &[AliasDef], all: &[Row]) -> String {
    let alias_idx = match all.get(st.cursor) {
        Some(Row::Alias { idx }) => Some(*idx),
        Some(Row::Trigger { alias, .. }) | Some(Row::Shortcut { alias, .. }) => Some(*alias),
        None => None,
    };
    match alias_idx.and_then(|i| aliases.get(i)) {
        Some(d) => format!(
            "selected: {} · {} triggers · {} shortcuts",
            d.name, d.triggers.len(), d.shortcuts.len()
        ),
        None => format!("{} aliases configured", aliases.len()),
    }
}

fn fit_hint_pairs<'a>(
    segs: &'a [(&'static str, &'static str)],
    max_w: u32,
    sz: u32,
    fonts: &CuiFontStack,
) -> &'a [(&'static str, &'static str)] {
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
