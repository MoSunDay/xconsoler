//! Top CUI command prompt bar: `❯` prompt glyph, semantic mode pill
//! (`CMD`/`APP`/`COLON`/`SLASH`/`IME`), pixel-scrolled text input with IME
//! preedit underline, crisp caret, ghost completion, and clickable `[×]` /
//! `[/settings]` action tags.

use xconsoler_core::alias;
use xconsoler_core::ime::{self, ImeState};
use xconsoler_core::launch;
use xconsoler_core::matcher::Candidate;
use xconsoler_core::matcher_app;
use xconsoler_core::state::{self, App};
use xconsoler_core::textedit;

use crate::font::{self, CuiFontStack};
use crate::layout::BarMetrics;
use crate::scene::{CuiScene, DrawOp, FontRole, HitTarget, HitZone, Rect};
use crate::theme::{with_alpha, CuiTheme, Rgba};
use crate::views::chrome::{center_text_y, push_fill_rr, push_stroke_rr, push_text};
use crate::views::CuiViewState;

/// Semantic mode tag shown beside the `❯` prompt glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptMode {
    Cmd,
    App,
    Colon,
    Slash,
    Ime,
}

/// Detect the live semantic mode for the current input and IME state.
pub fn detect_prompt_mode(app: &App, ime_state: &ImeState) -> PromptMode {
    let selected = state::selected(app);
    detect_prompt_mode_with_selected(app, ime_state, selected.as_ref())
}

fn detect_prompt_mode_with_selected(
    app: &App,
    ime_state: &ImeState,
    selected: Option<&Candidate>,
) -> PromptMode {
    if ime::is_composing(ime_state) {
        return PromptMode::Ime;
    }
    let trimmed = app.input.trim_start();
    if trimmed.starts_with('/') {
        return PromptMode::Slash;
    }
    if trimmed.starts_with(':') || app.palette.is_some() {
        return PromptMode::Colon;
    }
    if matcher_app::split_app_alias_query(&app.aliases, &app.input).is_some() {
        return PromptMode::App;
    }
    if !trimmed.is_empty() {
        if let Some(def) = alias::resolve(&app.aliases, trimmed.trim_end()) {
            let native = def.linux.as_deref().is_some_and(launch::is_native)
                || def.macos.as_deref().is_some_and(launch::is_native);
            if native {
                return PromptMode::App;
            }
        }
        if matches!(selected, Some(Candidate::App { .. })) {
            return PromptMode::App;
        }
    }
    PromptMode::Cmd
}

fn mode_spec(mode: PromptMode, theme: &CuiTheme) -> (&'static str, Rgba) {
    let p = theme.palette;
    match mode {
        PromptMode::Cmd => ("CMD", p.accent),
        PromptMode::App => ("APP", p.ok),
        PromptMode::Colon => ("COLON", p.warn),
        PromptMode::Slash => ("SLASH", p.warn),
        PromptMode::Ime => ("IME", p.ime_underline),
    }
}

/// Paint the top CUI prompt bar into `scene`, updating `scene.caret_rect` and
/// registering hit zones for the input field, mode badge, and action tags.
pub fn paint_prompt(
    scene: &mut CuiScene,
    app: &App,
    view: &CuiViewState,
    metrics: &BarMetrics,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) {
    let cands = if app.palette.is_none() {
        state::candidates(app)
    } else {
        Vec::new()
    };
    paint_prompt_with_candidates(scene, app, &cands, view, metrics, fonts, theme);
}

/// Paint the top CUI prompt bar reusing precomputed `cands` for this frame.
pub(crate) fn paint_prompt_with_candidates(
    scene: &mut CuiScene,
    app: &App,
    cands: &[Candidate],
    view: &CuiViewState,
    metrics: &BarMetrics,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) {
    let rect = metrics.prompt_rect;
    if rect.w < 40 || rect.h < 16 {
        return;
    }
    let (p, t) = (theme.palette, theme.typo);
    let composing = ime::is_composing(&view.ime);

    let inner_radius = (t.radius_px - 2.0).max(3.0);
    push_fill_rr(&mut scene.ops, rect, inner_radius, p.surface_input);
    let border_col = if composing {
        p.ime_underline
    } else if matches!(view.hover, Some(HitTarget::InputField { .. })) {
        with_alpha(p.accent, 150)
    } else {
        p.border
    };
    push_stroke_rr(&mut scene.ops, rect, inner_radius, 1.0, border_col);

    // Left: `❯` prompt glyph + semantic mode pill
    let mut left_x = rect.x + 12;
    let (body_y, body_h) = center_text_y(fonts, rect, t.font_size_px, FontRole::Mono);
    push_text(
        &mut scene.ops,
        left_x,
        body_y,
        "❯",
        t.font_size_px,
        p.accent,
        FontRole::Mono,
    );
    left_x += font::measure_text(fonts, "❯", t.font_size_px, FontRole::Mono) as i32 + 8;

    let sel_idx = if app.cursor < cands.len() { app.cursor } else { 0 };
    let (badge_label, badge_color) = mode_spec(
        detect_prompt_mode_with_selected(app, &view.ime, cands.get(sel_idx)),
        theme,
    );
    let badge_rect = paint_mode_badge(
        scene,
        left_x,
        rect,
        badge_label,
        badge_color,
        view.hover == Some(HitTarget::ModeBadge),
        fonts,
        theme,
    );
    left_x = badge_rect.x + badge_rect.w as i32 + 10;

    // Right: clickable `[/settings]` and optional `[×]` clear action tags
    let mut right_x = rect.x + rect.w as i32 - 10;
    let mut right_hits = Vec::with_capacity(2);
    if rect.w >= 340 {
        let r = paint_action_tag(
            scene,
            right_x,
            rect,
            "[/settings]",
            view.hover == Some(HitTarget::SettingsButton),
            p.accent,
            fonts,
            theme,
        );
        right_hits.push(HitZone {
            rect: r,
            target: HitTarget::SettingsButton,
        });
        right_x = r.x - 6;
    }
    if (!app.input.is_empty() || composing) && right_x > left_x + 70 {
        let r = paint_action_tag(
            scene,
            right_x,
            rect,
            "[×]",
            view.hover == Some(HitTarget::ClearButton),
            p.err,
            fonts,
            theme,
        );
        right_hits.push(HitZone {
            rect: r,
            target: HitTarget::ClearButton,
        });
        right_x = r.x - 6;
    }

    let field = Rect {
        x: left_x,
        y: rect.y + 2,
        w: (right_x - left_x).max(0) as u32,
        h: rect.h.saturating_sub(4),
    };
    let text_x = paint_input_text(
        scene, app, cands, view, field, body_y, body_h, fonts, theme,
    );

    scene.hits.push(HitZone {
        rect: field,
        target: HitTarget::InputField { text_x },
    });
    scene.hits.push(HitZone {
        rect: badge_rect,
        target: HitTarget::ModeBadge,
    });
    scene.hits.extend(right_hits);
}

#[allow(clippy::too_many_arguments)]
fn paint_mode_badge(
    scene: &mut CuiScene,
    x: i32,
    prompt_rect: Rect,
    label: &str,
    color: Rgba,
    hovered: bool,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) -> Rect {
    let sz = theme.typo.small_size_px.saturating_sub(1).max(10);
    let tw = font::measure_text(fonts, label, sz, FontRole::Mono);
    let pad_x = 6u32;
    let h = (sz + 8).min(prompt_rect.h.saturating_sub(10)).max(16);
    let r = Rect {
        x,
        y: prompt_rect.y + ((prompt_rect.h as i32 - h as i32) / 2).max(0),
        w: tw + pad_x * 2,
        h,
    };
    let bg_a = match (hovered, theme.palette.is_light) {
        (true, true) => 58,
        (true, false) => 72,
        (false, true) => 28,
        (false, false) => 40,
    };
    push_fill_rr(&mut scene.ops, r, 3.0, with_alpha(color, bg_a));
    push_stroke_rr(
        &mut scene.ops,
        r,
        3.0,
        1.0,
        with_alpha(color, if hovered { 210 } else { 130 }),
    );
    let (ty, _) = center_text_y(fonts, r, sz, FontRole::Mono);
    push_text(
        &mut scene.ops,
        r.x + pad_x as i32,
        ty,
        label,
        sz,
        color,
        FontRole::Mono,
    );
    r
}

#[allow(clippy::too_many_arguments)]
fn paint_action_tag(
    scene: &mut CuiScene,
    right_edge: i32,
    prompt_rect: Rect,
    label: &str,
    hovered: bool,
    hover_fg: Rgba,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) -> Rect {
    let p = theme.palette;
    let sz = theme.typo.small_size_px;
    let tw = font::measure_text(fonts, label, sz, FontRole::Mono);
    let pad_x = 6u32;
    let w = tw + pad_x * 2;
    let h = (sz + 10).min(prompt_rect.h.saturating_sub(8)).max(18);
    let r = Rect {
        x: right_edge - w as i32,
        y: prompt_rect.y + ((prompt_rect.h as i32 - h as i32) / 2).max(0),
        w,
        h,
    };
    if hovered {
        push_fill_rr(&mut scene.ops, r, 3.0, p.row_hover);
        push_stroke_rr(&mut scene.ops, r, 3.0, 1.0, with_alpha(hover_fg, 140));
    }
    let (ty, _) = center_text_y(fonts, r, sz, FontRole::Mono);
    let fg = if hovered { hover_fg } else { p.text_muted };
    push_text(&mut scene.ops, r.x + pad_x as i32, ty, label, sz, fg, FontRole::Mono);
    r
}

#[allow(clippy::too_many_arguments)]
fn paint_input_text(
    scene: &mut CuiScene,
    app: &App,
    cands: &[Candidate],
    view: &CuiViewState,
    field: Rect,
    body_y: i32,
    body_h: u32,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) -> i32 {
    let p = theme.palette;
    let sz = theme.typo.font_size_px;
    let caret_idx = textedit::clamp(&app.input, app.caret);
    let split = app
        .input
        .char_indices()
        .nth(caret_idx)
        .map_or(app.input.len(), |(b, _)| b);
    let (before, after) = app.input.split_at(split);
    let preedit = view.ime.preedit.as_str();
    let composing = !preedit.is_empty();
    let ghost = (!composing)
        .then(|| matcher_app::ghost_completion(app, cands))
        .flatten();

    let before_px = font::measure_text(fonts, before, sz, FontRole::Mono);
    let preedit_px = font::measure_text(fonts, preedit, sz, FontRole::Mono);
    let after_px = font::measure_text(fonts, after, sz, FontRole::Mono);
    let caret_rel = before_px + preedit_px;
    let caret_w = if after.is_empty() && ghost.is_none() {
        font::measure_text(fonts, " ", sz, FontRole::Mono).clamp(6, 9)
    } else {
        2
    };
    let total_px = caret_rel + caret_w + after_px + 4;
    let scroll_x = compute_horizontal_scroll(caret_rel, total_px, field.w);
    let text_x = field.x - scroll_x as i32;
    if field.w == 0 || field.h == 0 {
        return text_x;
    }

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
        scene.ops.push(DrawOp::CaretBlock {
            rect: caret_rect,
            color: p.cursor,
        });
    }

    let tail_x = pen_x + caret_w as i32;
    if !after.is_empty() {
        push_text(&mut scene.ops, tail_x, body_y, after, sz, p.text, FontRole::Mono);
    } else if let Some(suffix) = ghost {
        push_text(&mut scene.ops, tail_x, body_y, suffix, sz, p.text_muted, FontRole::Mono);
    } else if app.input.is_empty() && !composing {
        let ph_x = tail_x + 6;
        let avail = (field.x + field.w as i32 - ph_x).max(0) as u32;
        if avail >= 32 {
            let hint = font::elide_to_px(fonts, "type alias, app, :help or /settings", sz, FontRole::Mono, avail);
            push_text(&mut scene.ops, ph_x, body_y, hint, sz, p.text_muted, FontRole::Mono);
        }
    }

    for (cond, mx) in [
        (scroll_x > 0, field.x),
        (scroll_x + field.w < total_px, field.x + field.w as i32 - 2),
    ] {
        if cond {
            scene.ops.push(DrawOp::VLine {
                x: mx,
                y: field.y + 4,
                len: field.h.saturating_sub(8),
                thickness: 2,
                color: with_alpha(p.accent, 140),
            });
        }
    }
    scene.ops.push(DrawOp::ClipPop);
    text_x
}

/// Center-protect the caret inside `field_w` whenever the text exceeds it.
pub(crate) fn compute_horizontal_scroll(caret_px: u32, total_px: u32, field_w: u32) -> u32 {
    if field_w == 0 || total_px <= field_w {
        return 0;
    }
    let max_scroll = total_px.saturating_sub(field_w);
    let margin = (field_w / 4).min(64);
    if caret_px <= field_w.saturating_sub(margin) {
        0
    } else {
        caret_px.saturating_sub(field_w / 2).min(max_scroll)
    }
}
