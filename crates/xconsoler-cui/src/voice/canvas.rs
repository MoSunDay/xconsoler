//! Premultiplied ARGB8888 software canvas and pure-Rust `CuiFontStack` text
//! rasterizer for the Siri Liquid Glass voice overlay (zero Cairo/Pango/FFI).

use crate::font::{self, CuiFontStack};
use crate::scene::FontRole;

use super::color::{blend_luminous, blend_src_over, VoiceColor};

/// Floating-point rectangle in logical (DIP) coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[inline]
pub const fn rect(x: f32, y: f32, w: f32, h: f32) -> RectF {
    RectF { x, y, w, h }
}

#[inline]
pub fn rect_contains(r: RectF, px: f32, py: f32) -> bool {
    px >= r.x && py >= r.y && px <= r.x + r.w && py <= r.y + r.h
}

#[inline]
pub fn rect_inset(r: RectF, dx: f32, dy: f32) -> RectF {
    RectF {
        x: r.x + dx,
        y: r.y + dy,
        w: (r.w - dx * 2.0).max(0.0),
        h: (r.h - dy * 2.0).max(0.0),
    }
}

/// Physical pixel framebuffer in premultiplied `0xAARRGGBB` word order.
#[derive(Debug, Clone)]
pub struct VoiceCanvas {
    pub width: u32,
    pub height: u32,
    pub logical_w: u32,
    pub logical_h: u32,
    pub scale: f32,
    pub pixels: Vec<u32>,
}

pub fn new_canvas(logical_w: u32, logical_h: u32, scale: f32) -> VoiceCanvas {
    let s = if scale.is_finite() {
        scale.clamp(1.0, 4.0)
    } else {
        1.0
    };
    let lw = logical_w.max(1);
    let lh = logical_h.max(1);
    let pw = ((lw as f32 * s).round() as u32).max(1);
    let ph = ((lh as f32 * s).round() as u32).max(1);
    VoiceCanvas {
        width: pw,
        height: ph,
        logical_w: lw,
        logical_h: lh,
        scale: s,
        pixels: vec![0u32; (pw as usize).saturating_mul(ph as usize)],
    }
}

pub fn reset_canvas(canvas: &mut VoiceCanvas, logical_w: u32, logical_h: u32, scale: f32) {
    let s = if scale.is_finite() {
        scale.clamp(1.0, 4.0)
    } else {
        1.0
    };
    let lw = logical_w.max(1);
    let lh = logical_h.max(1);
    let pw = ((lw as f32 * s).round() as u32).max(1);
    let ph = ((lh as f32 * s).round() as u32).max(1);
    let needed = (pw as usize).saturating_mul(ph as usize);
    canvas.width = pw;
    canvas.height = ph;
    canvas.logical_w = lw;
    canvas.logical_h = lh;
    canvas.scale = s;
    canvas.pixels.clear();
    canvas.pixels.resize(needed, 0);
}

pub fn scale_canvas_alpha(canvas: &mut VoiceCanvas, factor: f32) {
    let f = if factor.is_finite() {
        factor.clamp(0.0, 1.0)
    } else {
        1.0
    };
    if f >= 0.999 {
        return;
    }
    if f <= 0.001 {
        canvas.pixels.fill(0);
        return;
    }
    let scale = (f * 256.0 + 0.5) as u32;
    for px in &mut canvas.pixels {
        let p = *px;
        if p == 0 {
            continue;
        }
        let a = (((p >> 24) & 0xFF) * scale + 128) >> 8;
        if a == 0 {
            *px = 0;
            continue;
        }
        let r = ((((p >> 16) & 0xFF) * scale + 128) >> 8).min(a);
        let g = ((((p >> 8) & 0xFF) * scale + 128) >> 8).min(a);
        let b = (((p & 0xFF) * scale + 128) >> 8).min(a);
        *px = (a << 24) | (r << 16) | (g << 8) | b;
    }
}

#[inline]
pub fn blend_px(canvas: &mut VoiceCanvas, x: u32, y: u32, color: VoiceColor, cov: f32) {
    if x >= canvas.width || y >= canvas.height || cov <= 0.0002 {
        return;
    }
    let idx = (y as usize) * (canvas.width as usize) + (x as usize);
    canvas.pixels[idx] = blend_src_over(canvas.pixels[idx], color, cov, x, y);
}

#[inline]
pub fn add_luminous_px(
    canvas: &mut VoiceCanvas,
    x: u32,
    y: u32,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
) {
    if x >= canvas.width || y >= canvas.height {
        return;
    }
    let idx = (y as usize) * (canvas.width as usize) + (x as usize);
    canvas.pixels[idx] = blend_luminous(canvas.pixels[idx], r, g, b, a);
}

/// Renders one line of text onto `canvas` at logical `pos = (x, y)` using `CuiFontStack`
/// at native HiDPI physical pixel size (`size_px * canvas.scale`).
pub fn draw_text_line(
    canvas: &mut VoiceCanvas,
    fonts: &CuiFontStack,
    pos: (f32, f32),
    text: &str,
    size_px: f32,
    role: FontRole,
    color: VoiceColor,
) {
    if text.is_empty() || color.a <= 0.0002 {
        return;
    }
    let s = canvas.scale;
    let px = (size_px * s).round().max(1.0) as u32;
    let ox = (pos.0 * s).round() as i32;
    let oy = (pos.1 * s).round() as i32;
    let cw = canvas.width as i32;
    let ch = canvas.height as i32;

    font::for_each_raster_glyph(fonts, text, px, role, |gx, gy, g| {
        let base_x = ox + gx;
        let base_y = oy + gy;
        for row in 0..g.h as i32 {
            let py = base_y + row;
            if py < 0 || py >= ch {
                continue;
            }
            let src_row = (row as usize) * (g.w as usize);
            for col in 0..g.w as i32 {
                let px_i = base_x + col;
                if px_i < 0 || px_i >= cw {
                    continue;
                }
                let cov_u8 = g.coverage[src_row + col as usize];
                if cov_u8 == 0 {
                    continue;
                }
                let cov = (cov_u8 as f32) * (1.0 / 255.0);
                blend_px(canvas, px_i as u32, py as u32, color, cov);
            }
        }
    });
}
