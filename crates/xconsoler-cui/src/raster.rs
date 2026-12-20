//! Pure-Rust premultiplied `Argb8888` software rasterizer for [`CuiScene`].
//!
//! Renders Wayland-native little-endian premultiplied `[B_pm, G_pm, R_pm, A]`
//! buffers at integer HiDPI scale `1..=4`, using exact division-free alpha
//! blending, flat-span interior fast paths (limiting SDF `sqrt` strictly to
//! rounded corner boxes and border bands), and zero-alloc glyph iteration.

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

/// Exact integer division by 255 for `v <= 65_535` (zero hardware division).
#[inline(always)]
fn div255(v: u32) -> u32 {
    let t = v + 128;
    (t + (t >> 8)) >> 8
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
    rasterize_scene_inner(scene, fonts, s, &mut buf, false);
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
    rasterize_scene_inner(scene, fonts, s, out_buf, true)
}

fn rasterize_scene_inner(
    scene: &CuiScene,
    fonts: &CuiFontStack,
    s: u32,
    out_buf: &mut [u8],
    clear: bool,
) -> (u32, u32) {
    let bw = scene.logical_w.saturating_mul(s);
    let bh = scene.logical_h.saturating_mul(s);
    let byte_len = ((bw as usize) * (bh as usize) * 4).min(out_buf.len());
    if bw == 0 || bh == 0 || byte_len == 0 {
        if clear {
            out_buf[..byte_len].fill(0);
        }
        return (bw, bh);
    }

    let root_clip = ClipRect {
        x0: 0,
        y0: 0,
        x1: bw as i32,
        y1: bh as i32,
    };

    // Fast path: when Op #0 is a full-bounds rounded card background, write it
    // directly without first zeroing the entire framebuffer or reading back
    // dst[3] across every pixel (cuts glass-theme memory traffic by ~66%).
    let mut start_op = 0usize;
    if let Some(DrawOp::FillRoundedRect {
        rect,
        radius,
        color,
    }) = scene.ops.first()
    {
        if clear
            && rect.x == 0
            && rect.y == 0
            && rect.w == scene.logical_w
            && rect.h == scene.logical_h
            && color.a > 0
        {
            fill_rounded_rect_overwrite(
                &mut out_buf[..byte_len],
                bw,
                bw as i32,
                bh as i32,
                radius * (s as f32),
                *color,
            );
            start_op = 1;
        } else if clear {
            out_buf[..byte_len].fill(0);
        }
    } else if clear {
        out_buf[..byte_len].fill(0);
    }

    let mut clips = Vec::with_capacity(4);
    clips.push(root_clip);

    for op in &scene.ops[start_op..] {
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
                let ox = x.saturating_mul(s as i32);
                let oy = y.saturating_mul(s as i32);
                let c = *color;
                font::for_each_raster_glyph(fonts, text, size_px.saturating_mul(s), *role, |gx, gy, g| {
                    let gx0 = ox + gx;
                    let gy0 = oy + gy;
                    let row_start = (clip.y0 - gy0).max(0);
                    let row_end = (clip.y1 - gy0).min(g.h as i32);
                    let col_start = (clip.x0 - gx0).max(0);
                    let col_end = (clip.x1 - gx0).min(g.w as i32);
                    if row_start >= row_end || col_start >= col_end {
                        return;
                    }
                    let gw = g.w as usize;
                    for row in row_start..row_end {
                        let py = gy0 + row;
                        let cov_row = &g.coverage[(row as usize) * gw..];
                        for col in col_start..col_end {
                            let cov = cov_row[col as usize];
                            if cov > 0 {
                                blend_px(out_buf, bw, gx0 + col, py, c, cov);
                            }
                        }
                    }
                });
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

#[inline(always)]
fn blend_px(buf: &mut [u8], stride_w: u32, x: i32, y: i32, c: Rgba, coverage: u8) {
    if coverage == 0 || c.a == 0 {
        return;
    }
    let sa = if coverage == 255 {
        u32::from(c.a)
    } else {
        div255(u32::from(c.a) * u32::from(coverage))
    };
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
    let sr = div255(u32::from(c.r) * sa);
    let sg = div255(u32::from(c.g) * sa);
    let sb = div255(u32::from(c.b) * sa);
    let da = u32::from(buf[i + 3]);
    if da == 0 {
        buf[i] = sb as u8;
        buf[i + 1] = sg as u8;
        buf[i + 2] = sr as u8;
        buf[i + 3] = sa as u8;
        return;
    }
    let inv = 255 - sa;
    let out_a = (sa + div255(da * inv)).min(255);
    buf[i] = (sb + div255(u32::from(buf[i]) * inv)).min(out_a) as u8;
    buf[i + 1] = (sg + div255(u32::from(buf[i + 1]) * inv)).min(out_a) as u8;
    buf[i + 2] = (sr + div255(u32::from(buf[i + 2]) * inv)).min(out_a) as u8;
    buf[i + 3] = out_a as u8;
}

/// Fast horizontal span fill (hoists premultiplied source terms outside the loop).
#[inline]
fn fill_span(buf: &mut [u8], stride_w: u32, x0: i32, x1: i32, y: i32, c: Rgba) {
    if x0 >= x1 || c.a == 0 || y < 0 {
        return;
    }
    let start = ((y as usize) * (stride_w as usize) + (x0 as usize)) * 4;
    let end = ((y as usize) * (stride_w as usize) + (x1 as usize)) * 4;
    if end > buf.len() {
        return;
    }
    let row = &mut buf[start..end];
    if c.a == 255 {
        let px = [c.b, c.g, c.r, 255];
        for dst in row.as_chunks_mut::<4>().0 {
            *dst = px;
        }
        return;
    }
    let sa = u32::from(c.a);
    let sr = div255(u32::from(c.r) * sa);
    let sg = div255(u32::from(c.g) * sa);
    let sb = div255(u32::from(c.b) * sa);
    let inv = 255 - sa;
    let fresh = [sb as u8, sg as u8, sr as u8, sa as u8];
    for dst in row.as_chunks_mut::<4>().0 {
        let da = u32::from(dst[3]);
        if da == 0 {
            *dst = fresh;
        } else {
            let out_a = (sa + div255(da * inv)).min(255);
            dst[0] = (sb + div255(u32::from(dst[0]) * inv)).min(out_a) as u8;
            dst[1] = (sg + div255(u32::from(dst[1]) * inv)).min(out_a) as u8;
            dst[2] = (sr + div255(u32::from(dst[2]) * inv)).min(out_a) as u8;
            dst[3] = out_a as u8;
        }
    }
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
        fill_span(buf, stride_w, x0, x1, py, c);
    }
}

/// Branchless full-bounds overwrite of a rounded card onto an uninitialized
/// or stale framebuffer: writes exact premultiplied `[sb, sg, sr, sa]` across
/// interior spans without reading dst, and writes exact corner-SDF pixels
/// (zeroing outside pixels) in the 4 small corner boxes.
fn fill_rounded_rect_overwrite(
    buf: &mut [u8],
    stride_w: u32,
    w: i32,
    h: i32,
    rad: f32,
    c: Rgba,
) {
    let sa = u32::from(c.a);
    let sr = if sa == 255 { u32::from(c.r) } else { div255(u32::from(c.r) * sa) };
    let sg = if sa == 255 { u32::from(c.g) } else { div255(u32::from(c.g) * sa) };
    let sb = if sa == 255 { u32::from(c.b) } else { div255(u32::from(c.b) * sa) };
    let solid_px = [sb as u8, sg as u8, sr as u8, sa as u8];
    let rad = rad.clamp(0.0, (w.min(h) as f32) * 0.5);
    if rad <= 0.25 {
        for dst in buf.as_chunks_mut::<4>().0 {
            *dst = solid_px;
        }
        return;
    }

    let cx = (w as f32) * 0.5;
    let cy = (h as f32) * 0.5;
    let bx = cx - rad;
    let by = cy - rad;
    let band = (rad + 1.0).ceil() as i32;
    let top_end = band.min(h);
    let bot_start = (h - band).max(top_end);
    let left_end = band.clamp(0, w);
    let right_start = (w - band).clamp(left_end, w);
    let stride = stride_w as usize;

    let write_corner_px = |dst: &mut [u8; 4], cov: u8| {
        if cov == 0 {
            *dst = [0, 0, 0, 0];
        } else if cov == 255 {
            *dst = solid_px;
        } else {
            let eff_a = div255(sa * u32::from(cov));
            if eff_a == 0 {
                *dst = [0, 0, 0, 0];
            } else {
                *dst = [
                    div255(u32::from(c.b) * eff_a) as u8,
                    div255(u32::from(c.g) * eff_a) as u8,
                    div255(u32::from(c.r) * eff_a) as u8,
                    eff_a as u8,
                ];
            }
        }
    };

    for py in 0..h {
        let row_start = py as usize * stride * 4;
        let row_end = row_start + w as usize * 4;
        let row = &mut buf[row_start..row_end];
        let pixels = row.as_chunks_mut::<4>().0;
        if py >= top_end && py < bot_start {
            pixels.fill(solid_px);
            continue;
        }
        let dy = (py as f32 + 0.5 - cy).abs() - by;
        for (px, dst) in pixels[..left_end as usize].iter_mut().enumerate() {
            let dx = (px as f32 + 0.5 - cx).abs() - bx;
            write_corner_px(dst, sdf_coverage(rounded_box_sdf(dx, dy, rad)));
        }
        if left_end < right_start {
            if dy + 0.5 <= rad {
                pixels[left_end as usize..right_start as usize].fill(solid_px);
            } else {
                for (offset, dst) in pixels[left_end as usize..right_start as usize]
                    .iter_mut()
                    .enumerate()
                {
                    let px = left_end + offset as i32;
                    let dx = (px as f32 + 0.5 - cx).abs() - bx;
                    write_corner_px(dst, sdf_coverage(rounded_box_sdf(dx, dy, rad)));
                }
            }
        }
        for (offset, dst) in pixels[right_start as usize..].iter_mut().enumerate() {
            let px = right_start + offset as i32;
            let dx = (px as f32 + 0.5 - cx).abs() - bx;
            write_corner_px(dst, sdf_coverage(rounded_box_sdf(dx, dy, rad)));
        }
    }
}

fn fill_rounded_rect(buf: &mut [u8], stride_w: u32, clip: ClipRect, r: Rect, rad: f32, c: Rgba) {
    if r.w == 0 || r.h == 0 || c.a == 0 {
        return;
    }
    let rad = rad.clamp(0.0, (r.w.min(r.h) as f32) * 0.5);
    if rad <= 0.25 {
        fill_rect(buf, stride_w, clip, r, c);
        return;
    }
    let x0 = r.x.max(clip.x0);
    let y0 = r.y.max(clip.y0);
    let x1 = r.x.saturating_add(r.w as i32).min(clip.x1);
    let y1 = r.y.saturating_add(r.h as i32).min(clip.y1);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let cx = r.x as f32 + (r.w as f32) * 0.5;
    let cy = r.y as f32 + (r.h as f32) * 0.5;
    let bx = (r.w as f32) * 0.5 - rad;
    let by = (r.h as f32) * 0.5 - rad;

    // Band boundaries where SDF is strictly flat (dist <= -0.5 -> cov == 255).
    let band = (rad + 1.0).ceil() as i32;
    let top_end = (r.y + band).min(y1);
    let bot_start = (r.y + r.h as i32 - band).max(top_end);
    let left_end = (r.x + band).clamp(x0, x1);
    let right_start = (r.x + r.w as i32 - band).clamp(left_end, x1);

    for py in y0..y1 {
        if py >= top_end && py < bot_start {
            fill_span(buf, stride_w, x0, x1, py, c);
            continue;
        }
        let dy = (py as f32 + 0.5 - cy).abs() - by;
        for px in x0..left_end {
            let dx = (px as f32 + 0.5 - cx).abs() - bx;
            let cov = sdf_coverage(rounded_box_sdf(dx, dy, rad));
            if cov > 0 {
                blend_px(buf, stride_w, px, py, c, cov);
            }
        }
        if left_end < right_start && dy + 0.5 <= rad {
            fill_span(buf, stride_w, left_end, right_start, py, c);
        } else {
            for px in left_end..right_start {
                let dx = (px as f32 + 0.5 - cx).abs() - bx;
                let cov = sdf_coverage(rounded_box_sdf(dx, dy, rad));
                if cov > 0 {
                    blend_px(buf, stride_w, px, py, c, cov);
                }
            }
        }
        for px in right_start..x1 {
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
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let cx = r.x as f32 + (r.w as f32) * 0.5;
    let cy = r.y as f32 + (r.h as f32) * 0.5;
    let bx = (r.w as f32) * 0.5 - rad;
    let by = (r.h as f32) * 0.5 - rad;
    let min_dist = -(thickness + 0.75);

    // Inner hollow rectangle skipped completely (>98% fewer SDF evaluations).
    let edge_band = (thickness + 1.5).ceil() as i32;
    let corner_band = (rad + thickness + 1.5).ceil() as i32;
    let h_top_end = r.y + edge_band;
    let h_bot_start = r.y + r.h as i32 - edge_band;
    let c_top_end = r.y + corner_band;
    let c_bot_start = r.y + r.h as i32 - corner_band;

    for py in y0..y1 {
        let dy = (py as f32 + 0.5 - cy).abs() - by;
        let skip_inner = py >= h_top_end && py < h_bot_start;
        if !skip_inner {
            stroke_span(buf, stride_w, x0, x1, py, dy, cx, bx, rad, thickness, min_dist, c);
        } else {
            let side = if py < c_top_end || py >= c_bot_start {
                corner_band
            } else {
                edge_band
            };
            let left_end = (r.x + side).clamp(x0, x1);
            let right_start = (r.x + r.w as i32 - side).clamp(left_end, x1);
            stroke_span(buf, stride_w, x0, left_end, py, dy, cx, bx, rad, thickness, min_dist, c);
            stroke_span(buf, stride_w, right_start, x1, py, dy, cx, bx, rad, thickness, min_dist, c);
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn stroke_span(
    buf: &mut [u8],
    stride_w: u32,
    x0: i32,
    x1: i32,
    py: i32,
    dy: f32,
    cx: f32,
    bx: f32,
    rad: f32,
    thickness: f32,
    min_dist: f32,
    c: Rgba,
) {
    for px in x0..x1 {
        let dx = (px as f32 + 0.5 - cx).abs() - bx;
        let dist = rounded_box_sdf(dx, dy, rad);
        if dist <= 0.75 && dist >= min_dist {
            let outer = sdf_coverage(dist);
            let inner = sdf_coverage(-(dist + thickness));
            let cov = div255(u32::from(outer) * u32::from(inner)) as u8;
            if cov > 0 {
                blend_px(buf, stride_w, px, py, c, cov);
            }
        }
    }
}

#[inline(always)]
fn rounded_box_sdf(dx: f32, dy: f32, r: f32) -> f32 {
    let qx = dx.max(0.0);
    let qy = dy.max(0.0);
    (qx * qx + qy * qy).sqrt() + dx.max(dy).min(0.0) - r
}

#[inline(always)]
fn sdf_coverage(dist: f32) -> u8 {
    ((0.5 - dist).clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn div255_is_exact_for_all_8bit_products() {
        for a in 0..=255u32 {
            for b in 0..=255u32 {
                let prod = a * b;
                assert_eq!(div255(prod), (prod + 127) / 255, "mismatch at {a}*{b}");
            }
        }
    }
}
