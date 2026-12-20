//! Pure layout computation and pointer hit-testing for the Siri Liquid Glass
//! OpenCoder voice overlay card (measured via pure-Rust `CuiFontStack`).

use crate::font::{self, CuiFontStack};
use crate::scene::FontRole;

use super::canvas::{rect, rect_contains, RectF};
use super::palette::SiriPhase;
use super::text_wrap::{text_display_cols, wrap_text_lines};

const CARD_PAD_X: f32 = 16.0;
const CARD_PAD_Y: f32 = 14.0;
const SHADOW_PAD_X: f32 = 22.0;
const SHADOW_PAD_TOP: f32 = 18.0;
const SHADOW_PAD_BOTTOM: f32 = 28.0;
const VOICE_WRAP_COLS: usize = 50;
const VOICE_MIN_CARD_W: f32 = 340.0;
const VOICE_MAX_CARD_W: f32 = 520.0;

/// Clickable action attached to an overlay keycap chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VoiceChipAction {
    #[default]
    None,
    Flush,
    Cancel,
    Exit,
}

/// One labeled content block (live transcript / command / TTS / output / error).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceBlock {
    pub label: String,
    pub body: String,
    pub max_lines: usize,
    pub keep_tail: bool,
    pub primary: bool,
}

/// Pure view model for one Siri Liquid Glass voice card.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VoiceCardModel {
    pub phase: SiriPhase,
    pub badge: String,
    pub hints: Vec<(String, VoiceChipAction)>,
    pub blocks: Vec<VoiceBlock>,
    pub siri_orb: bool,
    pub is_error: bool,
}

#[derive(Debug, Clone)]
pub struct VoiceChipBox {
    pub rect: RectF,
    pub keycap: Option<(RectF, String, (f32, f32))>,
    pub text: String,
    pub text_pos: (f32, f32),
    pub action: VoiceChipAction,
}

#[derive(Debug, Clone)]
pub struct VoiceBlockBox {
    pub card: RectF,
    pub label: String,
    pub label_pos: (f32, f32),
    pub lines: Vec<(String, f32, f32)>,
    pub primary: bool,
}

/// Complete laid-out voice card geometry in logical DIP coordinates.
#[derive(Debug, Clone)]
pub struct VoiceScene {
    pub logical_w: u32,
    pub logical_h: u32,
    pub card: RectF,
    pub phase: SiriPhase,
    pub is_error: bool,
    pub siri_orb: bool,
    pub orb_center: (f32, f32),
    pub orb_radius: f32,
    pub badge: String,
    pub badge_rect: RectF,
    pub badge_pos: (f32, f32),
    pub chips: Vec<VoiceChipBox>,
    pub wave_rect: Option<RectF>,
    pub blocks: Vec<VoiceBlockBox>,
}

fn format_keycap_label(raw: &str) -> String {
    raw.split('+')
        .map(|part| {
            let mut chs = part.chars();
            match chs.next() {
                Some(first) if first.is_ascii_alphabetic() => {
                    format!("{}{}", first.to_ascii_uppercase(), chs.as_str())
                }
                _ => part.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

fn split_keycap_hint(hint: &str) -> (Option<String>, String) {
    let trimmed = hint.trim();
    if let Some((head, tail)) = trimmed.split_once(' ') {
        let rest = tail.trim();
        if !head.is_empty()
            && !rest.is_empty()
            && head.bytes().all(|b| b.is_ascii_graphic())
            && head.chars().any(|c| c.is_ascii_alphabetic())
        {
            return (Some(format_keycap_label(head)), rest.to_string());
        }
    }
    (None, trimmed.to_string())
}

fn measure_ui(fonts: &CuiFontStack, text: &str, px: u32, role: FontRole) -> (f32, f32) {
    let w = font::measure_text(fonts, text, px, role) as f32;
    let h = font::line_height(fonts, px, role) as f32;
    (w, h)
}

/// Computes the exact logical layout of `model` using `fonts`.
/// When `blur_flush` is true, outer drop-shadow padding is omitted so the rounded
/// glass card sits flush at `(0, 0)` for clean Wayfire Kawase background blur.
pub fn layout_voice_card(
    model: &VoiceCardModel,
    fonts: &CuiFontStack,
    blur_flush: bool,
) -> VoiceScene {
    let (pad_x, pad_top, pad_bot) = if blur_flush {
        (0.0, 0.0, 0.0)
    } else {
        (SHADOW_PAD_X, SHADOW_PAD_TOP, SHADOW_PAD_BOTTOM)
    };
    let card_x = pad_x;
    let card_y = pad_top;
    let orb_radius = if model.siri_orb { 22.0 } else { 0.0 };
    let header_left = card_x
        + CARD_PAD_X
        + if model.siri_orb {
            orb_radius * 2.0 + 14.0
        } else {
            0.0
        };

    let max_header_right = card_x + VOICE_MAX_CARD_W - CARD_PAD_X;
    let max_badge_w = (max_header_right - header_left).max(120.0);
    let badge_text = font::elide_to_px(
        fonts,
        &model.badge,
        13,
        FontRole::Ui,
        (max_badge_w - 18.0).max(24.0) as u32,
    );
    let (badge_tw, badge_th) = measure_ui(fonts, &badge_text, 13, FontRole::Ui);
    let badge_h = 24.0;
    let badge_w = badge_tw + 18.0;
    let badge_rect = rect(header_left, card_y + CARD_PAD_Y, badge_w, badge_h);
    let badge_pos = (
        badge_rect.x + 9.0,
        badge_rect.y + (badge_h - badge_th) * 0.5,
    );

    let mut chips = Vec::with_capacity(model.hints.len());
    let mut chip_x = header_left;
    let mut chip_y = badge_rect.y + badge_h + 7.0;
    let mut max_chip_right = header_left;
    let chip_h = 20.0;
    for (hint, action) in &model.hints {
        if hint.trim().is_empty() {
            continue;
        }
        let (key_opt, label_text) = split_keycap_hint(hint);
        if let Some(key_text) = key_opt {
            let (kw_txt, kh_txt) = measure_ui(fonts, &key_text, 11, FontRole::Mono);
            let (lw_txt, lh_txt) = measure_ui(fonts, &label_text, 11, FontRole::Ui);
            let kw = kw_txt + 10.0;
            let kh = 18.0;
            let total_w = kw + 5.0 + lw_txt;
            if chip_x > header_left && chip_x + total_w > max_header_right {
                chip_x = header_left;
                chip_y += chip_h + 6.0;
            }
            let krect = rect(chip_x, chip_y + (chip_h - kh) * 0.5, kw, kh);
            let kpos = (krect.x + 5.0, krect.y + (kh - kh_txt) * 0.5);
            let tpos = (chip_x + kw + 5.0, chip_y + (chip_h - lh_txt) * 0.5);
            chips.push(VoiceChipBox {
                rect: rect(chip_x, chip_y, total_w, chip_h),
                keycap: Some((krect, key_text, kpos)),
                text: label_text,
                text_pos: tpos,
                action: *action,
            });
            chip_x += total_w + 10.0;
            max_chip_right = max_chip_right.max(chip_x - 10.0);
        } else {
            let (hw_txt, hh_txt) = measure_ui(fonts, &label_text, 11, FontRole::Ui);
            let cw = hw_txt + 14.0;
            if chip_x > header_left && chip_x + cw > max_header_right {
                chip_x = header_left;
                chip_y += chip_h + 6.0;
            }
            chips.push(VoiceChipBox {
                rect: rect(chip_x, chip_y, cw, chip_h),
                keycap: None,
                text: label_text,
                text_pos: (chip_x + 7.0, chip_y + (chip_h - hh_txt) * 0.5),
                action: *action,
            });
            chip_x += cw + 7.0;
            max_chip_right = max_chip_right.max(chip_x - 7.0);
        }
    }

    let header_right = (badge_rect.x + badge_rect.w).max(max_chip_right);
    let mut needed_w = (header_right - card_x) + CARD_PAD_X;
    let header_bottom = (chip_y + if chips.is_empty() { 0.0 } else { chip_h })
        .max(card_y + CARD_PAD_Y + orb_radius * 2.0);
    let orb_center = (
        card_x + CARD_PAD_X + orb_radius,
        card_y + CARD_PAD_Y + (header_bottom - (card_y + CARD_PAD_Y)) * 0.5,
    );

    let mut cur_y = header_bottom + 10.0;
    let wave_rect = if model.siri_orb && !model.is_error {
        let wr = rect(card_x + CARD_PAD_X, cur_y, 260.0, 26.0);
        cur_y += wr.h + 10.0;
        Some(wr)
    } else {
        None
    };

    let mut blocks = Vec::with_capacity(model.blocks.len());
    let sub_pad_x = 11.0;
    let sub_pad_y = 8.0;
    let line_gap = 3.0;
    for blk in &model.blocks {
        let prefix_cols = text_display_cols(&blk.label);
        let wrapped = wrap_text_lines(
            &blk.body,
            VOICE_WRAP_COLS,
            prefix_cols,
            blk.max_lines,
            blk.keep_tail,
        );
        if wrapped.is_empty() {
            continue;
        }
        let (lw, lh) = if blk.label.is_empty() {
            (0.0, 0.0)
        } else {
            measure_ui(fonts, &blk.label, 13, FontRole::Ui)
        };
        let max_text_w = VOICE_MAX_CARD_W - CARD_PAD_X * 2.0 - sub_pad_x * 2.0;
        let mut label_pos = (card_x + CARD_PAD_X + sub_pad_x, cur_y + sub_pad_y);
        let mut line_y = cur_y + sub_pad_y;
        let mut block_max_w = 0.0_f32;
        let mut laid_lines = Vec::with_capacity(wrapped.len());
        for (idx, raw_line) in wrapped.into_iter().enumerate() {
            let prefix_w = if idx == 0 && !blk.label.is_empty() {
                lw + 3.0
            } else {
                0.0
            };
            let avail_w = (max_text_w - prefix_w).max(60.0);
            let line = font::elide_to_px(fonts, &raw_line, 14, FontRole::Ui, avail_w as u32);
            let (bw, bh) = measure_ui(fonts, &line, 14, FontRole::Ui);
            let lx = card_x + CARD_PAD_X + sub_pad_x + prefix_w;
            block_max_w = block_max_w.max(prefix_w + bw);
            let row_h = bh.max(if idx == 0 { lh } else { 0.0 });
            if idx == 0 {
                label_pos.1 = line_y + (row_h - lh) * 0.5;
            }
            laid_lines.push((line, lx, line_y + (row_h - bh) * 0.5));
            line_y += row_h + line_gap;
        }
        let box_h = (line_y - line_gap - cur_y) + sub_pad_y;
        let box_w = block_max_w + sub_pad_x * 2.0;
        needed_w = needed_w.max(box_w + CARD_PAD_X * 2.0);
        blocks.push(VoiceBlockBox {
            card: rect(card_x + CARD_PAD_X, cur_y, box_w, box_h),
            label: blk.label.clone(),
            label_pos,
            lines: laid_lines,
            primary: blk.primary,
        });
        cur_y += box_h + 8.0;
    }
    cur_y -= if !blocks.is_empty() { 8.0 } else { 10.0 };

    let card_w = needed_w.clamp(VOICE_MIN_CARD_W, VOICE_MAX_CARD_W);
    let card_h = (cur_y + CARD_PAD_Y - card_y).max(72.0);
    let card = rect(card_x, card_y, card_w, card_h);
    let inner_w = card_w - CARD_PAD_X * 2.0;
    let wave_rect = wave_rect.map(|mut wr| {
        wr.w = inner_w;
        wr
    });
    for blk in &mut blocks {
        blk.card.w = inner_w;
    }

    let logical_w = (card.w + pad_x * 2.0).ceil() as u32;
    let logical_h = (card.h + pad_top + pad_bot).ceil() as u32;
    VoiceScene {
        logical_w,
        logical_h,
        card,
        phase: model.phase,
        is_error: model.is_error,
        siri_orb: model.siri_orb,
        orb_center,
        orb_radius,
        badge: badge_text,
        badge_rect,
        badge_pos,
        chips,
        wave_rect,
        blocks,
    }
}

/// Hit-tests pointer logical coordinates `(lx, ly)` against clickable action chips.
pub fn hit_test_voice_chip(scene: &VoiceScene, lx: f32, ly: f32) -> VoiceChipAction {
    for chip in &scene.chips {
        if chip.action != VoiceChipAction::None && rect_contains(chip.rect, lx, ly) {
            return chip.action;
        }
    }
    VoiceChipAction::None
}
