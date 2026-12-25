//! Self-drawn CUI `/settings` inline wizard form panel: step badge, field
//! prompt, recessed pixel-scrolled input box with IME preedit underline and
//! caret, validation error red bar `✗`, and clickable `[Enter 下一步]` /
//! `[Esc 取消]` tags.

use xconsoler_core::ime;
use xconsoler_core::platform;
use xconsoler_core::settings_form::{self, Form, Purpose};
use xconsoler_core::textedit;

use crate::font::{self, CuiFontStack};
use crate::scene::{CuiScene, DrawOp, FontRole, HitTarget, HitZone, Rect};
use crate::theme::{with_alpha, CuiTheme, Rgba};
use crate::views::chrome::{center_text_y, push_fill_rr, push_stroke_rr, push_text};
use crate::views::prompt::compute_horizontal_scroll;
use crate::views::CuiViewState;

/// Paint the active inline wizard form inside the `/settings` footer rectangle.
pub(crate) fn paint_form_panel(
    scene: &mut CuiScene,
    form: &Form,
    view: &CuiViewState,
    rect: Rect,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) {
    let (p, t) = (theme.palette, theme.typo);
    let sz_small = t.small_size_px;
    let sz_hint = t.small_size_px.saturating_sub(1).max(10);
    let pad = 6i32;
    let inner_w = rect.w.saturating_sub(12);
    scene.ops.push(DrawOp::ClipPush { rect });

    // Band 1: step badge + prompt
    let title_band = Rect {
        x: rect.x + pad,
        y: rect.y + 6,
        w: inner_w,
        h: 24,
    };
    let (ty, _) = center_text_y(fonts, title_band, sz_small, FontRole::Mono);
    let title = form_title(form);
    let title_w = font::measure_text(fonts, &title, sz_small, FontRole::Mono);
    let pill = Rect {
        x: title_band.x,
        y: title_band.y + 2,
        w: title_w + 12,
        h: title_band.h.saturating_sub(4),
    };
    push_fill_rr(&mut scene.ops, pill, 3.0, p.accent_soft);
    push_text(&mut scene.ops, pill.x + 6, ty, &title, sz_small, p.accent, FontRole::Mono);

    let prompt_x = pill.x + pill.w as i32 + 10;
    let prompt_avail = (title_band.x + title_band.w as i32 - prompt_x).max(0) as u32;
    if prompt_avail >= 24 {
        let prompt_str = font::elide_to_px(fonts, &form_prompt(form), sz_small, FontRole::Ui, prompt_avail);
        let (py, _) = center_text_y(fonts, title_band, sz_small, FontRole::Ui);
        push_text(&mut scene.ops, prompt_x, py, prompt_str, sz_small, p.text, FontRole::Ui);
    }

    // Band 2: self-drawn recessed CUI input field with caret + IME underline
    let input_rect = Rect {
        x: rect.x + pad,
        y: title_band.y + title_band.h as i32 + 5,
        w: inner_w,
        h: t.prompt_h.saturating_sub(6).max(34),
    };
    paint_form_input(scene, form, view, input_rect, rect, fonts, theme);

    // Band 3: validation error red bar (or edit hints) + Submit/Cancel tags
    let bar_y = input_rect.y + input_rect.h as i32 + 6;
    let bar = Rect {
        x: rect.x + pad,
        y: bar_y,
        w: inner_w,
        h: rect.h.saturating_sub((bar_y - rect.y).max(0) as u32 + 2).max(22),
    };

    let is_last = form.step + 1 >= settings_form::step_count(form);
    let submit_lbl = if is_last { "[Enter 保存]" } else { "[Enter 下一步]" };
    let cancel_r = paint_form_btn(
        scene, bar.x + bar.w as i32, bar, "[Esc 取消]",
        view.hover == Some(HitTarget::SettingsFormCancel), p.text_secondary, fonts, theme,
    );
    let submit_r = paint_form_btn(
        scene, cancel_r.x - 8, bar, submit_lbl,
        view.hover == Some(HitTarget::SettingsFormSubmit), p.accent, fonts, theme,
    );
    let clip_hit = |btn: Rect| -> Option<Rect> {
        let x0 = btn.x.max(rect.x);
        let y0 = btn.y.max(rect.y);
        let x1 = btn.x.saturating_add(btn.w as i32).min(rect.x.saturating_add(rect.w as i32));
        let y1 = btn.y.saturating_add(btn.h as i32).min(rect.y.saturating_add(rect.h as i32));
        (x1 > x0 && y1 > y0).then_some(Rect {
            x: x0,
            y: y0,
            w: (x1 - x0) as u32,
            h: (y1 - y0) as u32,
        })
    };
    if let Some(r) = clip_hit(submit_r) {
        scene.hits.push(HitZone { rect: r, target: HitTarget::SettingsFormSubmit });
    }
    if let Some(r) = clip_hit(cancel_r) {
        scene.hits.push(HitZone { rect: r, target: HitTarget::SettingsFormCancel });
    }

    let left_avail = (submit_r.x - bar.x - 10).max(0) as u32;
    let (ey, _) = center_text_y(fonts, bar, sz_hint, FontRole::Mono);
    if let Some(err) = form.error.as_deref() {
        let err_pill = Rect { x: bar.x, y: bar.y + 1, w: left_avail, h: bar.h.saturating_sub(2) };
        push_fill_rr(&mut scene.ops, err_pill, 3.0, with_alpha(p.err, if p.is_light { 30 } else { 42 }));
        scene.ops.push(DrawOp::VLine {
            x: err_pill.x,
            y: err_pill.y + 2,
            len: err_pill.h.saturating_sub(4),
            thickness: 2,
            color: p.err,
        });
        let mw = font::measure_text(fonts, "✗ ", sz_hint, FontRole::Mono);
        push_text(&mut scene.ops, err_pill.x + 8, ey, "✗ ", sz_hint, p.err, FontRole::Mono);
        let msg = font::elide_to_px(fonts, err, sz_hint, FontRole::Mono, left_avail.saturating_sub(mw + 14));
        push_text(&mut scene.ops, err_pill.x + 8 + mw as i32, ey, msg, sz_hint, p.text, FontRole::Mono);
    } else if left_avail >= 40 {
        let hint = font::elide_to_px(fonts, "Ctrl+A/E/W/U/K edit", sz_hint, FontRole::Mono, left_avail);
        push_text(&mut scene.ops, bar.x, ey, hint, sz_hint, p.text_muted, FontRole::Mono);
    }
    scene.ops.push(DrawOp::ClipPop);
}

fn paint_form_input(
    scene: &mut CuiScene,
    form: &Form,
    view: &CuiViewState,
    rect: Rect,
    panel_rect: Rect,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) {
    let (p, t) = (theme.palette, theme.typo);
    let sz = t.font_size_px;
    let composing = ime::is_composing(&view.ime);
    let radius = (t.radius_px - 3.0).max(3.0);
    let border_col = if composing {
        p.ime_underline
    } else if form.error.is_some() {
        p.err
    } else {
        p.accent
    };
    push_fill_rr(&mut scene.ops, rect, radius, p.surface_input);
    push_stroke_rr(&mut scene.ops, rect, radius, 1.0, border_col);

    let (body_y, body_h) = center_text_y(fonts, rect, sz, FontRole::Mono);
    let gx = rect.x + 10;
    push_text(&mut scene.ops, gx, body_y, "❯", sz, p.accent, FontRole::Mono);
    let field_x = gx + font::measure_text(fonts, "❯", sz, FontRole::Mono) as i32 + 8;
    let field = Rect {
        x: field_x,
        y: rect.y + 2,
        w: (rect.x + rect.w as i32 - field_x - 10).max(0) as u32,
        h: rect.h.saturating_sub(4),
    };

    let caret_idx = textedit::clamp(&form.input, form.caret);
    let split = form
        .input
        .char_indices()
        .nth(caret_idx)
        .map_or(form.input.len(), |(b, _)| b);
    let (before, after) = form.input.split_at(split);
    let preedit = view.ime.preedit.as_str();
    let before_px = font::measure_text(fonts, before, sz, FontRole::Mono);
    let preedit_px = font::measure_text(fonts, preedit, sz, FontRole::Mono);
    let after_px = font::measure_text(fonts, after, sz, FontRole::Mono);
    let caret_rel = before_px + preedit_px;
    let caret_w = if after.is_empty() {
        font::measure_text(fonts, " ", sz, FontRole::Mono).clamp(6, 9)
    } else {
        2
    };
    let scroll_x = compute_horizontal_scroll(caret_rel, caret_rel + caret_w + after_px + 4, field.w);
    let text_x = field.x - scroll_x as i32;

    if field.w > 0 && field.h > 0 {
        scene.ops.push(DrawOp::ClipPush { rect: field });
        let mut pen_x = text_x;
        if !before.is_empty() {
            push_text(&mut scene.ops, pen_x, body_y, before, sz, p.text, FontRole::Mono);
            pen_x += before_px as i32;
        }
        if composing {
            push_text(&mut scene.ops, pen_x, body_y, preedit, sz, p.text, FontRole::Mono);
            scene.ops.push(DrawOp::Underline {
                x: pen_x,
                y: body_y + body_h as i32 + 1,
                len: preedit_px.max(4),
                thickness: 2,
                color: p.ime_underline,
            });
            pen_x += preedit_px as i32;
        }
        let caret_rect = Rect {
            x: pen_x.clamp(field.x, field.x + field.w.saturating_sub(caret_w) as i32),
            y: body_y.saturating_sub(1),
            w: caret_w.min(field.w),
            h: body_h.saturating_add(2).min(field.h),
        };
        scene.caret_rect = Some(caret_rect);
        if view.caret_visible {
            scene.ops.push(DrawOp::CaretBlock { rect: caret_rect, color: p.cursor });
        }
        if !after.is_empty() {
            push_text(&mut scene.ops, pen_x + caret_w as i32, body_y, after, sz, p.text, FontRole::Mono);
        }
        scene.ops.push(DrawOp::ClipPop);
    }
    let hx0 = field.x.max(panel_rect.x);
    let hy0 = field.y.max(panel_rect.y);
    let hx1 = field
        .x
        .saturating_add(field.w as i32)
        .min(panel_rect.x.saturating_add(panel_rect.w as i32));
    let hy1 = field
        .y
        .saturating_add(field.h as i32)
        .min(panel_rect.y.saturating_add(panel_rect.h as i32));
    if hx1 > hx0 && hy1 > hy0 {
        scene.hits.push(HitZone {
            rect: Rect {
                x: hx0,
                y: hy0,
                w: (hx1 - hx0) as u32,
                h: (hy1 - hy0) as u32,
            },
            target: HitTarget::InputField { text_x },
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_form_btn(
    scene: &mut CuiScene,
    right_edge: i32,
    bar: Rect,
    label: &str,
    hovered: bool,
    fg: Rgba,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) -> Rect {
    let sz = theme.typo.small_size_px.saturating_sub(1).max(10);
    let tw = font::measure_text(fonts, label, sz, FontRole::Mono);
    let w = tw + 12;
    let h = (sz + 8).min(bar.h).max(18);
    let r = Rect {
        x: right_edge - w as i32,
        y: bar.y + ((bar.h as i32 - h as i32) / 2).max(0),
        w,
        h,
    };
    push_fill_rr(&mut scene.ops, r, 3.0, with_alpha(fg, if hovered { 64 } else { 24 }));
    push_stroke_rr(&mut scene.ops, r, 3.0, 1.0, with_alpha(fg, if hovered { 200 } else { 100 }));
    let (ty, _) = center_text_y(fonts, r, sz, FontRole::Mono);
    push_text(&mut scene.ops, r.x + 6, ty, label, sz, fg, FontRole::Mono);
    r
}

fn form_title(f: &Form) -> String {
    let n = settings_form::step_count(f);
    match &f.purpose {
        Purpose::NewAlias(_) => format!("new alias ({}/{})", f.step + 1, n),
        Purpose::NewShortcut { .. } => format!("new shortcut ({}/{})", f.step + 1, n),
        Purpose::NewTrigger { .. } => format!("new trigger ({}/{})", f.step + 1, n),
        Purpose::EditCommand { alias, .. } => format!("edit '{alias}' ({}/{})", f.step + 1, n),
        Purpose::EditShortcut { alias, old_key } => {
            format!("edit {alias}.{old_key} ({}/{})", f.step + 1, n)
        }
        Purpose::EditTrigger { alias, .. } => format!("edit trigger '{alias}' ({}/{})", f.step + 1, n),
    }
}

fn form_prompt(f: &Form) -> String {
    match (&f.purpose, f.step) {
        (Purpose::NewAlias(_), 0) => "name (one word, e.g. dev)".to_string(),
        (Purpose::NewAlias(_), 1) => "triggers (comma-separated, empty ok)".to_string(),
        (Purpose::NewAlias(plat), 2) | (Purpose::EditCommand { platform: plat, .. }, 0) => {
            format!("{} command — use {{input}} placeholder", platform::name(*plat))
        }
        (Purpose::NewShortcut { alias } | Purpose::EditShortcut { alias, .. }, 0) => {
            format!("shortcut key for '{alias}' (one word)")
        }
        (Purpose::NewShortcut { .. } | Purpose::EditShortcut { .. }, 1) => {
            "shortcut value (URL / path / args)".to_string()
        }
        (Purpose::NewTrigger { .. } | Purpose::EditTrigger { .. }, 0) => {
            "trigger (one word, a-z 0-9 - _)".to_string()
        }
        _ => "?".to_string(),
    }
}
