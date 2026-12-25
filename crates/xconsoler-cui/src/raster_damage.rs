//! Dirty-rectangle diffing and bounding-box culling for incremental `CuiScene`
//! software rasterization (`buffer_age = 2` host pipelines).

use crate::scene::{CuiScene, DrawOp, Rect};

/// Conservative logical bounding rectangle of one [`DrawOp`].
/// Text runs use a generous height/width envelope so callers never miss a glyph
/// descender or wide CJK advance during dirty-rect diffing.
pub(crate) fn op_bounds(op: &DrawOp, surface_w: u32, surface_h: u32) -> Option<Rect> {
    match op {
        DrawOp::FillRect { rect, .. }
        | DrawOp::CaretBlock { rect, .. }
        | DrawOp::FillRoundedRect { rect, .. } => Some(*rect),
        DrawOp::StrokeRoundedRect {
            rect, thickness, ..
        } => {
            let pad = (thickness.ceil() as i32).max(1) + 1;
            Some(inflate_rect(*rect, pad))
        }
        DrawOp::HLine {
            x,
            y,
            len,
            thickness,
            ..
        }
        | DrawOp::Underline {
            x,
            y,
            len,
            thickness,
            ..
        } => Some(Rect {
            x: *x,
            y: *y,
            w: *len,
            h: (*thickness).max(1),
        }),
        DrawOp::VLine {
            x,
            y,
            len,
            thickness,
            ..
        } => Some(Rect {
            x: *x,
            y: *y,
            w: (*thickness).max(1),
            h: *len,
        }),
        DrawOp::TextRun {
            x, y, size_px, ..
        } => {
            // Cover the full horizontal remainder of the line and generous
            // ascent/descent padding so we never under-estimate glyph bounds
            // (including scrolled runs with negative `x`).
            let pad_y = (*size_px / 2).max(6) as i32;
            let h = size_px.saturating_mul(2).saturating_add(pad_y as u32);
            let x0 = (*x).saturating_sub(4).max(0);
            let w = surface_w
                .saturating_sub(x0 as u32)
                .saturating_add(4)
                .max(1);
            Some(Rect {
                x: x0,
                y: (*y).saturating_sub(pad_y),
                w,
                h: h.min(surface_h.saturating_add(16)),
            })
        }
        DrawOp::ClipPush { .. } | DrawOp::ClipPop => None,
    }
}

fn inflate_rect(r: Rect, pad: i32) -> Rect {
    Rect {
        x: r.x.saturating_sub(pad),
        y: r.y.saturating_sub(pad),
        w: r.w.saturating_add((pad * 2) as u32),
        h: r.h.saturating_add((pad * 2) as u32),
    }
}

pub(crate) fn clamp_rect(r: Rect, max_w: u32, max_h: u32) -> Option<Rect> {
    let x0 = r.x.clamp(0, max_w as i32);
    let y0 = r.y.clamp(0, max_h as i32);
    let x1 = r.x.saturating_add(r.w as i32).clamp(0, max_w as i32);
    let y1 = r.y.saturating_add(r.h as i32).clamp(0, max_h as i32);
    if x1 <= x0 || y1 <= y0 {
        None
    } else {
        Some(Rect {
            x: x0,
            y: y0,
            w: (x1 - x0) as u32,
            h: (y1 - y0) as u32,
        })
    }
}

pub(crate) fn union_rect(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = a.x.saturating_add(a.w as i32).max(b.x.saturating_add(b.w as i32));
    let y1 = a.y.saturating_add(a.h as i32).max(b.y.saturating_add(b.h as i32));
    Rect {
        x: x0,
        y: y0,
        w: (x1 - x0).max(0) as u32,
        h: (y1 - y0).max(0) as u32,
    }
}

fn rects_touch_or_overlap(a: Rect, b: Rect) -> bool {
    let ax1 = a.x.saturating_add(a.w as i32).saturating_add(2);
    let ay1 = a.y.saturating_add(a.h as i32).saturating_add(2);
    let bx1 = b.x.saturating_add(b.w as i32).saturating_add(2);
    let by1 = b.y.saturating_add(b.h as i32).saturating_add(2);
    a.x <= bx1 && b.x <= ax1 && a.y <= by1 && b.y <= ay1
}

/// Compute logical dirty rectangles separating `prev` and `next`.
///
/// - Returns `None` when dimensions changed or dirty coverage exceeds 65%
///   (signaling the caller to perform a full-frame overwrite).
/// - Returns `Some(vec![])` when scenes are identical (skip repaint completely).
/// - Returns `Some(rects)` (compact disjoint logical rects) for incremental
///   `rasterize_scene_regions` + Wayland `damage_buffer`.
pub fn diff_scene_damage(prev: &CuiScene, next: &CuiScene) -> Option<Vec<Rect>> {
    if prev.logical_w != next.logical_w || prev.logical_h != next.logical_h {
        return None;
    }
    let w = next.logical_w;
    let h = next.logical_h;
    if w == 0 || h == 0 {
        return Some(Vec::new());
    }
    let plen = prev.ops.len();
    let nlen = next.ops.len();
    let mut prefix = 0usize;
    let min_len = plen.min(nlen);
    while prefix < min_len && prev.ops[prefix] == next.ops[prefix] {
        prefix += 1;
    }
    if prefix == plen && plen == nlen {
        return Some(Vec::new());
    }
    let mut suffix = 0usize;
    while suffix < (min_len - prefix)
        && prev.ops[plen - 1 - suffix] == next.ops[nlen - 1 - suffix]
    {
        suffix += 1;
    }

    let mut dirty: Vec<Rect> = Vec::with_capacity(8);
    let prev_end = plen - suffix;
    let next_end = nlen - suffix;
    let same_len_mid = (prev_end - prefix) == (next_end - prefix);
    let mut collect_span = |ops: &[DrawOp], other_ops: Option<&[DrawOp]>, start: usize, end: usize| {
        if start >= end {
            return;
        }
        let mut c_stack = [None::<Rect>; 8];
        let mut c_len = 0usize;
        let mut c_heap: Vec<Option<Rect>> = Vec::new();
        let mut o_stack = [None::<Rect>; 8];
        let mut o_len = 0usize;
        let mut o_heap: Vec<Option<Rect>> = Vec::new();

        let top_of = |st: &[Option<Rect>; 8], len: usize, hp: &[Option<Rect>]| -> Option<Option<Rect>> {
            if !hp.is_empty() {
                hp.last().copied()
            } else if len > 0 {
                Some(st[len - 1])
            } else {
                None
            }
        };
        let push_to = |st: &mut [Option<Rect>; 8],
                       len: &mut usize,
                       hp: &mut Vec<Option<Rect>>,
                       rect: Rect|
         -> Option<Rect> {
            let eff = match top_of(st, *len, hp) {
                Some(Some(top)) => intersect_logical(top, rect),
                Some(None) => None,
                None => Some(rect),
            };
            if hp.is_empty() && *len < st.len() {
                st[*len] = eff;
                *len += 1;
            } else {
                if hp.is_empty() {
                    hp.extend_from_slice(&st[..*len]);
                    *len = 0;
                }
                hp.push(eff);
            }
            eff
        };
        let pop_from =
            |st: &mut [Option<Rect>; 8], len: &mut usize, hp: &mut Vec<Option<Rect>>| -> Option<Option<Rect>> {
                if !hp.is_empty() {
                    hp.pop()
                } else if *len > 0 {
                    *len -= 1;
                    Some(st[*len])
                } else {
                    None
                }
            };

        for op in &ops[..start] {
            match op {
                DrawOp::ClipPush { rect } => {
                    let _ = push_to(&mut c_stack, &mut c_len, &mut c_heap, *rect);
                    if other_ops.is_some() {
                        let _ = push_to(&mut o_stack, &mut o_len, &mut o_heap, *rect);
                    }
                }
                DrawOp::ClipPop => {
                    pop_from(&mut c_stack, &mut c_len, &mut c_heap);
                    if other_ops.is_some() {
                        pop_from(&mut o_stack, &mut o_len, &mut o_heap);
                    }
                }
                _ => {}
            }
        }
        for (idx, op) in ops[start..end].iter().enumerate() {
            let other_op = other_ops.map(|o| &o[start + idx]);
            let clips_match_before = other_ops.is_some()
                && top_of(&c_stack, c_len, &c_heap) == top_of(&o_stack, o_len, &o_heap);
            let same_op = other_op.is_some_and(|o| o == op);
            if let Some(o) = other_op {
                match o {
                    DrawOp::ClipPush { rect } => {
                        let _ = push_to(&mut o_stack, &mut o_len, &mut o_heap, *rect);
                    }
                    DrawOp::ClipPop => {
                        pop_from(&mut o_stack, &mut o_len, &mut o_heap);
                    }
                    _ => {}
                }
            }
            let unchanged = same_op && clips_match_before;
            match op {
                DrawOp::ClipPush { rect } => {
                    if let Some(eff) = push_to(&mut c_stack, &mut c_len, &mut c_heap, *rect) {
                        if !unchanged {
                            if let Some(c) = clamp_rect(eff, w, h) {
                                push_merged(&mut dirty, c);
                            }
                        }
                    }
                }
                DrawOp::ClipPop => {
                    if let Some(Some(r)) = pop_from(&mut c_stack, &mut c_len, &mut c_heap) {
                        if !unchanged {
                            if let Some(c) = clamp_rect(r, w, h) {
                                push_merged(&mut dirty, c);
                            }
                        }
                    }
                }
                _ => {
                    if unchanged {
                        continue;
                    }
                    if let Some(mut b) = op_bounds(op, w, h) {
                        if let Some(active) = top_of(&c_stack, c_len, &c_heap) {
                            if let Some(inter) = active.and_then(|a| intersect_logical(b, a)) {
                                b = inter;
                            } else {
                                continue;
                            }
                        }
                        if let Some(c) = clamp_rect(b, w, h) {
                            push_merged(&mut dirty, c);
                        }
                    }
                }
            }
        }
    };

    collect_span(
        &prev.ops,
        same_len_mid.then_some(next.ops.as_slice()),
        prefix,
        prev_end,
    );
    collect_span(
        &next.ops,
        same_len_mid.then_some(prev.ops.as_slice()),
        prefix,
        next_end,
    );

    let total_area = u64::from(w) * u64::from(h);
    let dirty_area: u64 = dirty.iter().map(|r| u64::from(r.w) * u64::from(r.h)).sum();
    if dirty_area * 100 > total_area * 65 {
        return None;
    }
    Some(dirty)
}

fn intersect_logical(a: Rect, b: Rect) -> Option<Rect> {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = a.x.saturating_add(a.w as i32).min(b.x.saturating_add(b.w as i32));
    let y1 = a.y.saturating_add(a.h as i32).min(b.y.saturating_add(b.h as i32));
    if x1 <= x0 || y1 <= y0 {
        None
    } else {
        Some(Rect {
            x: x0,
            y: y0,
            w: (x1 - x0) as u32,
            h: (y1 - y0) as u32,
        })
    }
}

fn rect_area(r: Rect) -> u64 {
    u64::from(r.w) * u64::from(r.h)
}

fn push_merged(list: &mut Vec<Rect>, mut r: Rect) {
    let mut i = 0;
    while i < list.len() {
        if rects_touch_or_overlap(list[i], r) {
            r = union_rect(list[i], r);
            list.swap_remove(i);
            i = 0;
        } else {
            i += 1;
        }
    }
    if list.len() >= 4 {
        // Merge into the slot that minimizes area inflation, then collapse any
        // newly overlapping rectangles so `list` stays strictly disjoint.
        let mut best_idx = 0usize;
        let mut best_delta = u64::MAX;
        for (idx, &slot) in list.iter().enumerate() {
            let u = union_rect(slot, r);
            let delta = rect_area(u).saturating_sub(rect_area(slot));
            if delta < best_delta {
                best_delta = delta;
                best_idx = idx;
            }
        }
        let merged = union_rect(list[best_idx], r);
        list.swap_remove(best_idx);
        push_merged(list, merged);
        return;
    }
    list.push(r);
}
