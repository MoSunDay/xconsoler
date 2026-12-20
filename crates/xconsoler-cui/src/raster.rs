//! Pure-Rust premultiplied `Argb8888` software rasterizer for [`CuiScene`].
//!
//! Renders Wayland-native little-endian premultiplied `[B_pm, G_pm, R_pm, A]`
//! buffers at integer HiDPI scale `1..=4`, supporting anti-aliased SDF rounded
//! surfaces, crisp 1px borders, clip stacks, and alpha-blended text glyphs with
//! zero C graphics FFI or system UI widgets.

use crate::font::{self, CuiFontStack};
use crate::scene::{CuiScene, DrawOp, Rect};
use crate::theme::Rgba;

#[derive(Debug, Clone, Copy)]
struct ClipRect {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
}

fn intersect_clip(a: ClipRect, b: ClipRect) -> ClipRect {
    ClipRect {
        x0: a.x0.max(b.x0),
        y0: a.y0.max(b.y0),
        x1: a.x1.min(b.x1),
        y1: a.y1.min(b.y1),
    }
}

/// Allocate a fresh premultiplied `Argb8888` buffer and rasterize `scene` at
/// integer HiDPI `scale` (`1..=4`). Returns `(buffer, physical_w, physical_h)`.
pub fn rasterize_scene_alloc(
    scene: &CuiScene,
    fonts: &CuiFontStack,
    scale: u32,
) -> (Vec<u8>, u32, u32) {
    let s = scale.clamp(1, 4);
    let bw = scene.logical_w.saturating_mul(s);
    let bh = scene.logical_h.saturating_mul(s);
    let mut buf = vec![0u8; (bw as usize) * (bh as usize) * 4];
    rasterize_scene(scene, fonts, s, &mut buf);
    (buf, bw, bh)
}

/// Rasterize `scene` into caller-owned premultiplied `Argb8888` slice `out_buf`
/// at integer HiDPI `scale` (`1..=4`). Returns `(physical_w, physical_h)`.
pub fn rasterize_scene(
    scene: &CuiScene,
    fonts: &CuiFontStack,
    scale: u32,
    out_buf: &mut [u8],
) -> (u32, u32) {
    let s = scale.clamp(1, 4);
    let bw = scene.logical_w.saturating_mul(s);
    let bh = scene.logical_h.saturating_mul(s);
    let byte_len = ((bw as usize) * (bh as usize) * 4).min(out_buf.len());
    out_buf[..byte_len].fill(0);
    if bw == 0 || bh == 0 || byte_len == 0 {
        return (bw, bh);
    }

    let root_clip = ClipRect {
        x0: 0,
        y0: 0,
        x1: bw as i32,
        y1: bh as i32,
    };
    let mut clips = vec![root_clip];

    for op in &scene.ops {
        let clip = *clips.last().unwrap_or(&root_clip);
        match op {
            DrawOp::FillRect { rect, color } | DrawOp::CaretBlock { rect, color } => {
                let r = scale_rect(*rect, s);
                fill_rect(out_buf, bw, clip, r, *color);
            }
            DrawOp::FillRoundedRect {
                rect,
                radius,
                color,
            } => {
                let r = scale_rect(*rect, s);
                fill_rounded_rect(out_buf, bw, clip, r, radius * (s as f32), *color);
            }
            DrawOp::StrokeRoundedRect {
                rect,
                radius,
                thickness,
                color,
            } => {
                let r = scale_rect(*rect, s);
                stroke_rounded_rect(
                    out_buf,
                    bw,
                    clip,
                    r,
                    radius * (s as f32),
                    thickness * (s as f32),
                    *color,
                );
            }
            DrawOp::HLine {
                x,
                y,
                len,
                thickness,
                color,
            }
            | DrawOp::Underline {
                x,
                y,
                len,
                thickness,
                color,
            } => {
                let r = Rect {
                    x: x.saturating_mul(s as i32),
                    y: y.saturating_mul(s as i32),
                    w: len.saturating_mul(s),
                    h: (*thickness).max(1).saturating_mul(s),
                };
                fill_rect(out_buf, bw, clip, r, *color);
            }
            DrawOp::VLine {
                x,
                y,
                len,
                thickness,
                color,
            } => {
                let r = Rect {
                    x: x.saturating_mul(s as i32),
                    y: y.saturating_mul(s as i32),
                    w: (*thickness).max(1).saturating_mul(s),
                    h: len.saturating_mul(s),
                };
                fill_rect(out_buf, bw, clip, r, *color);
            }
            DrawOp::TextRun {
                x,
                y,
                text,
                size_px,
                color,
                role,
            } => {
                let shaped = font::shape_line(fonts, text, size_px.saturating_mul(s), *role);
                let ox = x.saturating_mul(s as i32);
                let oy = y.saturating_mul(s as i32);
                for g in &shaped.glyphs {
                    let gx0 = ox + g.x;
                    let gy0 = oy + g.y;
                    for row in 0..g.h as i32 {
                        let py = gy0 + row;
                        if py < clip.y0 || py >= clip.y1 {
                            continue;
                        }
                        let row_off = (row as usize) * (g.w as usize);
                        for col in 0..g.w as i32 {
                            let px = gx0 + col;
                            if px < clip.x0 || px >= clip.x1 {
                                continue;
                            }
                            let cov = g.coverage[row_off + (col as usize)];
                            if cov > 0 {
                                blend_px(out_buf, bw, px, py, *color, cov);
                            }
                        }
                    }
                }
            }
            DrawOp::ClipPush { rect } => {
                let r = scale_rect(*rect, s);
                let next = ClipRect {
                    x0: r.x,
                    y0: r.y,
                    x1: r.x.saturating_add(r.w as i32),
                    y1: r.y.saturating_add(r.h as i32),
                };
                clips.push(intersect_clip(clip, next));
            }
            DrawOp::ClipPop => {
                if clips.len() > 1 {
                    clips.pop();
                }
            }
        }
    }
    (bw, bh)
}

/// Convert premultiplied Wayland `Argb8888` (`[B_pm, G_pm, R_pm, A]`) into
/// straight `[R, G, B, A]` pixels (e.g. for PNG encoding in snapshot tests).
pub fn argb8888_to_straight_rgba(buf: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(buf.len());
    for &[b, g, r, a] in buf.as_chunks::<4>().0 {
        if a == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            out.extend_from_slice(&[r, g, b, 255]);
        } else {
            let unpremul = |c: u8| ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
            out.extend_from_slice(&[unpremul(r), unpremul(g), unpremul(b), a]);
        }
    }
    out
}

fn scale_rect(r: Rect, s: u32) -> Rect {
    Rect {
        x: r.x.saturating_mul(s as i32),
        y: r.y.saturating_mul(s as i32),
        w: r.w.saturating_mul(s),
        h: r.h.saturating_mul(s),
    }
}

#[inline]
fn blend_px(buf: &mut [u8], stride_w: u32, x: i32, y: i32, c: Rgba, coverage: u8) {
    if coverage == 0 || c.a == 0 {
        return;
    }
    let sa = (u32::from(c.a) * u32::from(coverage) + 127) / 255;
    if sa == 0 {
        return;
    }
    let i = ((y as usize) * (stride_w as usize) + (x as usize)) * 4;
    if i + 3 >= buf.len() {
        return;
    }
    if sa == 255 {
        buf[i] = c.b;
        buf[i + 1] = c.g;
        buf[i + 2] = c.r;
        buf[i + 3] = 255;
        return;
    }
    let sr = (u32::from(c.r) * sa + 127) / 255;
    let sg = (u32::from(c.g) * sa + 127) / 255;
    let sb = (u32::from(c.b) * sa + 127) / 255;
    let inv = 255 - sa;
    let db = u32::from(buf[i]);
    let dg = u32::from(buf[i + 1]);
    let dr = u32::from(buf[i + 2]);
    let da = u32::from(buf[i + 3]);

    let out_a = (sa + (da * inv + 127) / 255).min(255);
    buf[i] = (sb + (db * inv + 127) / 255).min(out_a) as u8;
    buf[i + 1] = (sg + (dg * inv + 127) / 255).min(out_a) as u8;
    buf[i + 2] = (sr + (dr * inv + 127) / 255).min(out_a) as u8;
    buf[i + 3] = out_a as u8;
}

fn fill_rect(buf: &mut [u8], stride_w: u32, clip: ClipRect, r: Rect, c: Rgba) {
    if r.w == 0 || r.h == 0 || c.a == 0 {
        return;
    }
    let x0 = r.x.max(clip.x0);
    let y0 = r.y.max(clip.y0);
    let x1 = r.x.saturating_add(r.w as i32).min(clip.x1);
    let y1 = r.y.saturating_add(r.h as i32).min(clip.y1);
    for py in y0..y1 {
        for px in x0..x1 {
            blend_px(buf, stride_w, px, py, c, 255);
        }
    }
}

fn fill_rounded_rect(buf: &mut [u8], stride_w: u32, clip: ClipRect, r: Rect, rad: f32, c: Rgba) {
    if r.w == 0 || r.h == 0 || c.a == 0 {
        return;
    }
    let rad = rad.clamp(0.0, (r.w.min(r.h) as f32) * 0.5);
    let x0 = r.x.max(clip.x0);
    let y0 = r.y.max(clip.y0);
    let x1 = r.x.saturating_add(r.w as i32).min(clip.x1);
    let y1 = r.y.saturating_add(r.h as i32).min(clip.y1);
    let cx = r.x as f32 + (r.w as f32) * 0.5;
    let cy = r.y as f32 + (r.h as f32) * 0.5;
    let bx = (r.w as f32) * 0.5 - rad;
    let by = (r.h as f32) * 0.5 - rad;
    for py in y0..y1 {
        let dy = (py as f32 + 0.5 - cy).abs() - by;
        for px in x0..x1 {
            let dx = (px as f32 + 0.5 - cx).abs() - bx;
            let cov = sdf_coverage(rounded_box_sdf(dx, dy, rad));
            if cov > 0 {
                blend_px(buf, stride_w, px, py, c, cov);
            }
        }
    }
}

fn stroke_rounded_rect(
    buf: &mut [u8],
    stride_w: u32,
    clip: ClipRect,
    r: Rect,
    rad: f32,
    thickness: f32,
    c: Rgba,
) {
    if r.w == 0 || r.h == 0 || c.a == 0 || thickness <= 0.0 {
        return;
    }
    let rad = rad.clamp(0.0, (r.w.min(r.h) as f32) * 0.5);
    let x0 = r.x.max(clip.x0);
    let y0 = r.y.max(clip.y0);
    let x1 = r.x.saturating_add(r.w as i32).min(clip.x1);
    let y1 = r.y.saturating_add(r.h as i32).min(clip.y1);
    let cx = r.x as f32 + (r.w as f32) * 0.5;
    let cy = r.y as f32 + (r.h as f32) * 0.5;
    let bx = (r.w as f32) * 0.5 - rad;
    let by = (r.h as f32) * 0.5 - rad;
    for py in y0..y1 {
        let dy = (py as f32 + 0.5 - cy).abs() - by;
        for px in x0..x1 {
            let dx = (px as f32 + 0.5 - cx).abs() - bx;
            let dist = rounded_box_sdf(dx, dy, rad);
            if dist <= 0.75 && dist >= -(thickness + 0.75) {
                let outer = sdf_coverage(dist);
                let inner = sdf_coverage(-(dist + thickness));
                let cov = ((u32::from(outer) * u32::from(inner) + 127) / 255) as u8;
                if cov > 0 {
                    blend_px(buf, stride_w, px, py, c, cov);
                }
            }
        }
    }
}

#[inline]
fn rounded_box_sdf(dx: f32, dy: f32, r: f32) -> f32 {
    let qx = dx.max(0.0);
    let qy = dy.max(0.0);
    (qx * qx + qy * qy).sqrt() + dx.max(dy).min(0.0) - r
}

#[inline]
fn sdf_coverage(dist: f32) -> u8 {
    ((0.5 - dist).clamp(0.0, 1.0) * 255.0).round() as u8
}
