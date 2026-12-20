//! Self-drawn CUI `/settings` table data rows (`Row::Alias`, indented
//! `Row::Trigger`, indented `Row::Shortcut`) and inline row action tags.

use xconsoler_core::alias::{self, AliasDef};
use xconsoler_core::settings::{Row, Settings};

use crate::font::{self, CuiFontStack};
use crate::layout::SettingsMetrics;
use crate::scene::{CuiScene, DrawOp, FontRole, HitTarget, HitZone, Rect, SettingsRowAction};
use crate::theme::{with_alpha, CuiTheme, Rgba};
use crate::views::chrome::{center_text_y, push_fill_rr, push_text};
use crate::views::CuiViewState;

pub(crate) const TRI_COL_W: u32 = 20;
pub(crate) const ACTIONS_COL_W: u32 = 104;
pub(crate) const SHORTCUTS_COL_W: u32 = 66;
pub(crate) const COL_GAP: u32 = 12;

#[derive(Clone, Copy)]
pub(crate) struct TableCols {
    pub tri_x: i32,
    pub name_x: i32,
    pub name_w: u32,
    pub trig_x: i32,
    pub trig_w: u32,
    pub cmd_x: i32,
    pub cmd_w: u32,
    pub sc_x: i32,
    pub sc_w: u32,
    pub actions_right: i32,
}

pub(crate) fn compute_columns(base_x: i32, row_w: u32) -> TableCols {
    let left_pad = 8u32;
    let right_pad = 8u32;
    let tri_x = base_x + left_pad as i32;
    let name_x = tri_x + TRI_COL_W as i32;
    let actions_right = base_x + row_w as i32 - right_pad as i32;

    let act_w = if row_w >= 480 { ACTIONS_COL_W } else { 0 };
    let sc_w = if row_w >= 380 { SHORTCUTS_COL_W } else { 36 };
    let mid_w = row_w.saturating_sub(left_pad + TRI_COL_W + sc_w + act_w + right_pad + COL_GAP * 3);

    let name_w = (mid_w * 20 / 100).clamp(64, 118).min(mid_w);
    let trig_w = (mid_w * 22 / 100).clamp(64, 128).min(mid_w.saturating_sub(name_w));
    let cmd_w = mid_w.saturating_sub(name_w + trig_w);

    let trig_x = name_x + (name_w + COL_GAP) as i32;
    let cmd_x = trig_x + (trig_w + COL_GAP) as i32;
    let sc_x = cmd_x + (cmd_w + COL_GAP) as i32;
    TableCols {
        tri_x,
        name_x,
        name_w,
        trig_x,
        trig_w,
        cmd_x,
        cmd_w,
        sc_x,
        sc_w,
        actions_right,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_table_rows(
    scene: &mut CuiScene,
    st: &Settings,
    aliases: &[AliasDef],
    all_rows: &[Row],
    start: usize,
    metrics: &SettingsMetrics,
    row_w: u32,
    cols: &TableCols,
    view: &CuiViewState,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) {
    let (p, t) = (theme.palette, theme.typo);
    let body = metrics.table_body_rect;
    for (rel, (abs_idx, row)) in all_rows
        .iter()
        .enumerate()
        .skip(start)
        .take(metrics.visible_rows)
        .enumerate()
    {
        let r = Rect {
            x: body.x,
            y: body.y + (rel as u32 * t.row_h) as i32,
            w: row_w,
            h: t.row_h,
        };
        let is_selected = abs_idx == st.cursor;
        let is_row_hover = matches!(
            view.hover,
            Some(HitTarget::SettingsRow(i)) | Some(HitTarget::SettingsAction { row: i, .. }) if i == abs_idx
        );
        if is_selected {
            push_fill_rr(&mut scene.ops, r, 4.0, p.row_selected);
            scene.ops.push(DrawOp::VLine {
                x: r.x,
                y: r.y + 3,
                len: r.h.saturating_sub(6),
                thickness: 2,
                color: p.accent,
            });
        } else if is_row_hover {
            push_fill_rr(&mut scene.ops, r, 4.0, p.row_hover);
        }

        scene.hits.push(HitZone {
            rect: r,
            target: HitTarget::SettingsRow(abs_idx),
        });

        let show_inline = is_selected || is_row_hover;
        match row {
            Row::Alias { idx } => paint_alias_row(
                scene, st, aliases, *idx, abs_idx, r, cols, is_selected, show_inline, view, fonts, theme,
            ),
            Row::Trigger { alias: aidx, idx } => paint_child_row(
                scene,
                abs_idx,
                r,
                cols,
                is_selected,
                show_inline,
                "↳ trigger: ",
                p.text_muted,
                aliases
                    .get(*aidx)
                    .and_then(|d| d.triggers.get(*idx))
                    .map(String::as_str)
                    .unwrap_or("…"),
                p.accent,
                "",
                view,
                fonts,
                theme,
            ),
            Row::Shortcut { alias: aidx, key } => {
                let val = aliases
                    .get(*aidx)
                    .and_then(|d| d.shortcuts.get(key))
                    .map(String::as_str)
                    .unwrap_or("…");
                paint_child_row(
                    scene, abs_idx, r, cols, is_selected, show_inline, "↳ ", p.warn, key, p.text,
                    val, view, fonts, theme,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_alias_row(
    scene: &mut CuiScene,
    st: &Settings,
    aliases: &[AliasDef],
    alias_idx: usize,
    abs_row: usize,
    r: Rect,
    cols: &TableCols,
    selected: bool,
    show_actions: bool,
    view: &CuiViewState,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) {
    let (p, t) = (theme.palette, theme.typo);
    let sz = t.font_size_px.saturating_sub(1).max(12);
    let (ty, _) = center_text_y(fonts, r, sz, FontRole::Mono);
    let expanded = st.expanded == Some(alias_idx);

    let tri_r = Rect {
        x: cols.tri_x - 2,
        y: r.y + 2,
        w: TRI_COL_W,
        h: r.h.saturating_sub(4),
    };
    let tri_col = if expanded || selected { p.accent } else { p.text_muted };
    push_text(&mut scene.ops, cols.tri_x, ty, if expanded { "▾" } else { "▸" }, sz, tri_col, FontRole::Mono);
    scene.hits.push(HitZone {
        rect: tri_r,
        target: HitTarget::SettingsAction {
            row: abs_row,
            kind: SettingsRowAction::ToggleExpand,
        },
    });

    if let Some(d) = aliases.get(alias_idx) {
        let name = font::elide_to_px(fonts, &d.name, sz, FontRole::Mono, cols.name_w);
        push_text(&mut scene.ops, cols.name_x, ty, name, sz, p.accent, FontRole::Mono);

        let trigs = d.triggers.join(",");
        let trig_el = font::elide_to_px(fonts, if trigs.is_empty() { "—" } else { &trigs }, sz, FontRole::Mono, cols.trig_w);
        let col = if selected { p.text } else { p.text_secondary };
        push_text(&mut scene.ops, cols.trig_x, ty, trig_el, sz, col, FontRole::Mono);

        let cmd_raw = alias::platform_command(d, st.platform).unwrap_or("—");
        let cmd_el = font::elide_to_px(fonts, cmd_raw, sz, FontRole::Mono, cols.cmd_w);
        push_text(&mut scene.ops, cols.cmd_x, ty, cmd_el, sz, col, FontRole::Mono);

        let sc_col = if d.shortcuts.is_empty() { p.text_muted } else { p.text_secondary };
        push_text(&mut scene.ops, cols.sc_x, ty, d.shortcuts.len().to_string(), sz, sc_col, FontRole::Mono);
    }

    if r.w >= 480 {
        paint_row_actions(scene, abs_row, r, cols.actions_right, true, show_actions, view, fonts, theme);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_child_row(
    scene: &mut CuiScene,
    abs_row: usize,
    r: Rect,
    cols: &TableCols,
    selected: bool,
    show_actions: bool,
    prefix: &str,
    prefix_col: Rgba,
    key: &str,
    key_col: Rgba,
    value: &str,
    view: &CuiViewState,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) {
    let (p, t) = (theme.palette, theme.typo);
    let sz = t.small_size_px;
    let (ty, _) = center_text_y(fonts, r, sz, FontRole::Mono);
    scene.ops.push(DrawOp::VLine {
        x: cols.tri_x + 4,
        y: r.y,
        len: r.h,
        thickness: 1,
        color: p.divider,
    });

    let right_limit = if r.w >= 480 {
        cols.actions_right - ACTIONS_COL_W as i32 - 8
    } else {
        cols.actions_right
    };
    let mut pen_x = cols.name_x + 6;
    push_text(&mut scene.ops, pen_x, ty, prefix, sz, prefix_col, FontRole::Mono);
    pen_x += font::measure_text(fonts, prefix, sz, FontRole::Mono) as i32;

    let avail = (right_limit - pen_x).max(0) as u32;
    if value.is_empty() {
        let el = font::elide_to_px(fonts, key, sz, FontRole::Mono, avail);
        push_text(&mut scene.ops, pen_x, ty, el, sz, key_col, FontRole::Mono);
    } else {
        let key_cap = (avail * 35 / 100).clamp(60, 160).min(avail);
        let key_el = font::elide_to_px(fonts, key, sz, FontRole::Mono, key_cap);
        let kw = font::measure_text(fonts, &key_el, sz, FontRole::Mono);
        push_text(&mut scene.ops, pen_x, ty, key_el, sz, key_col, FontRole::Mono);
        pen_x += kw as i32;
        let aw = font::measure_text(fonts, " → ", sz, FontRole::Mono);
        if pen_x + aw as i32 + 16 < right_limit {
            push_text(&mut scene.ops, pen_x, ty, " → ", sz, p.text_muted, FontRole::Mono);
            pen_x += aw as i32;
            let val_w = (right_limit - pen_x).max(0) as u32;
            let val_el = font::elide_to_px(fonts, value, sz, FontRole::Ui, val_w);
            let (vy, _) = center_text_y(fonts, r, sz, FontRole::Ui);
            let vc = if selected { p.text } else { p.text_secondary };
            push_text(&mut scene.ops, pen_x, vy, val_el, sz, vc, FontRole::Ui);
        }
    }

    if r.w >= 480 {
        paint_row_actions(scene, abs_row, r, cols.actions_right, false, show_actions, view, fonts, theme);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_row_actions(
    scene: &mut CuiScene,
    abs_row: usize,
    row_rect: Rect,
    right_edge: i32,
    is_alias: bool,
    visible_ink: bool,
    view: &CuiViewState,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) {
    let p = theme.palette;
    let sz = theme.typo.small_size_px.saturating_sub(2).max(10);
    let mut specs = vec![("[×]", SettingsRowAction::Delete, p.err)];
    if is_alias {
        specs.push(("[+s]", SettingsRowAction::AddShortcut, p.ok));
    }
    specs.push(("[e]", SettingsRowAction::Edit, p.accent));

    let mut rx = right_edge;
    for (lbl, kind, hover_fg) in specs {
        let tw = font::measure_text(fonts, lbl, sz, FontRole::Mono);
        let w = tw + 6;
        let h = (sz + 6).min(row_rect.h.saturating_sub(6)).max(16);
        let br = Rect {
            x: rx - w as i32,
            y: row_rect.y + ((row_rect.h as i32 - h as i32) / 2).max(0),
            w,
            h,
        };
        let target = HitTarget::SettingsAction { row: abs_row, kind };
        let hovered = view.hover == Some(target);
        if visible_ink || hovered {
            if hovered {
                push_fill_rr(&mut scene.ops, br, 3.0, with_alpha(hover_fg, 48));
            }
            let fg = if hovered { hover_fg } else { p.text_muted };
            let (ty, _) = center_text_y(fonts, br, sz, FontRole::Mono);
            push_text(&mut scene.ops, br.x + 3, ty, lbl, sz, fg, FontRole::Mono);
        }
        scene.hits.push(HitZone { rect: br, target });
        rx = br.x - 4;
    }
}
