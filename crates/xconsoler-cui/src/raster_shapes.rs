//! Premultiplied `Argb8888` primitive shape rasterizers (rectangles, rounded
//! rectangles, anti-aliased SDF strokes, and horizontal spans) split out of
//! `raster.rs` to keep every module compact and cache-friendly.

use crate::scene::Rect;
use crate::theme::Rgba;

#[derive(Debug, Clone, Copy)]
pub(crate) struct ClipRect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

#[inline]
pub(crate) fn intersect_clip(a: ClipRect, b: ClipRect) -> ClipRect {
    ClipRect {
        x0: a.x0.max(b.x0),
        y0: a.y0.max(b.y0),
        x1: a.x1.min(b.x1),
        y1: a.y1.min(b.y1),
    }
}

/// Exact integer division by 255 for `v <= 65_535` (zero hardware division).
#[inline(always)]
pub(crate) fn div255(v: u32) -> u32 {
    let t = v + 128;
    (t + (t >> 8)) >> 8
}

#[inline(always)]
pub(crate) fn blend_px(buf: &mut [u8], stride_w: u32, x: i32, y: i32, c: Rgba, coverage: u8) {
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
pub(crate) fn fill_span(buf: &mut [u8], stride_w: u32, x0: i32, x1: i32, y: i32, c: Rgba) {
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
    for dst in row.as_chunks_mut::<4>().0 {
        let out_a = (sa + div255(u32::from(dst[3]) * inv)).min(255);
        dst[0] = (sb + div255(u32::from(dst[0]) * inv)).min(out_a) as u8;
        dst[1] = (sg + div255(u32::from(dst[1]) * inv)).min(out_a) as u8;
        dst[2] = (sr + div255(u32::from(dst[2]) * inv)).min(out_a) as u8;
        dst[3] = out_a as u8;
    }
}

pub(crate) fn fill_rect(buf: &mut [u8], stride_w: u32, clip: ClipRect, r: Rect, c: Rgba) {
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
/// or stale framebuffer.
pub(crate) fn fill_rounded_rect_overwrite(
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

pub(crate) fn fill_rounded_rect(
    buf: &mut [u8],
    stride_w: u32,
    clip: ClipRect,
    r: Rect,
    rad: f32,
    c: Rgba,
) {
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

pub(crate) fn stroke_rounded_rect(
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

    let edge_band = (thickness + 1.5).ceil() as i32;
    let corner_band = (rad + thickness + 1.5).ceil() as i32;
    let h_top_end = r.y + edge_band;
    let h_bot_start = r.y + r.h as i32 - edge_band;
    let c_top_end = r.y + corner_band;
    let c_bot_start = r.y + r.h as i32 - corner_band;
    if y0 >= h_top_end && y1 <= h_bot_start {
        let s = if y0 < c_top_end || y1 > c_bot_start {
            corner_band
        } else {
            edge_band
        };
        if x0 >= r.x + s && x1 <= r.x + r.w as i32 - s {
            return;
        }
    }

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
