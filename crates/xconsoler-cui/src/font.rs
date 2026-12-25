//! Pure-Rust monospace + CJK font stack over `ab_glyph` + `ab_glyph_rasterizer`
//! + zero-alloc OpenType `.ttc` parser (zero `fontdb` / fontconfig / Cairo / Pango / FFI).
//!
//! Shares deduplicated font buffers across `Mono` and `Ui` roles, selects a
//! single best Regular/SC face per `.ttc` collection, uses direct-indexed
//! per-size ASCII [`SizePage`] tables (O(1) array lookup, zero hashing) plus
//! bounded non-ASCII caches, and provides single-pass ellipsis eliding and
//! click-to-caret index mapping.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use ab_glyph::{
    point, Font as _, FontRef, GlyphId, Outline, OutlineCurve, PxScaleFactor, ScaleFont as _,
};
use ab_glyph_rasterizer::Rasterizer;

pub use crate::font_discover::{discover_font_paths, system_font_dirs};
use crate::scene::FontRole;

/// Bounded per-stack glyph bitmap cache capacity (retains ASCII on overflow).
const MAX_CACHED_GLYPHS: usize = 4096;
const MAX_CACHED_ADVANCES: usize = 8192;

struct LoadedFace {
    // Drop order: `font` borrows `_data`, so `font` must be declared first.
    font: FontRef<'static>,
    _data: Arc<crate::font_cache::FontBytes>,
}

/// Lazily loaded font face shared across `Mono` and `Ui` roles via `OnceLock`.
/// Heavy multi-face CJK `.ttc` collections (19–50 MB) stay unloaded until a
/// character misses the lightweight primary face.
struct LazyFace {
    path: PathBuf,
    slot: Arc<OnceLock<Option<LoadedFace>>>,
}

fn get_face(face: &LazyFace) -> Option<&LoadedFace> {
    face.slot
        .get_or_init(|| load_best_face_from_path(&face.path))
        .as_ref()
}

fn load_face(data: Arc<crate::font_cache::FontBytes>, index: u32) -> Option<LoadedFace> {
    let bytes = data.as_slice();
    // SAFETY: `_data` keeps the bytes (heap or read-only mmap) alive for the
    // lifetime of `LoadedFace` and is dropped strictly after `font`.
    let static_bytes: &'static [u8] =
        unsafe { std::slice::from_raw_parts(bytes.as_ptr(), bytes.len()) };
    let font = FontRef::try_from_slice_and_index(static_bytes, index).ok()?;
    Some(LoadedFace { font, _data: data })
}

fn em_to_ab_scale(font: &FontRef<'static>, em_px: f32) -> f32 {
    match font.units_per_em() {
        Some(upm) if upm > 0.0 => em_px * (font.height_unscaled() / upm),
        _ => em_px,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphCacheKey {
    role_ui: bool,
    ch: char,
    px: u32,
}

#[derive(Debug, Clone)]
pub(crate) struct CachedGlyph {
    pub dx: i32,
    pub dy: i32,
    pub w: u32,
    pub h: u32,
    pub advance: f32,
    pub coverage: Arc<[u8]>,
}

/// One rasterized glyph positioned relative to the line box top-left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionedGlyph {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub coverage: Arc<[u8]>,
}

/// Shaped single-line text metrics + positioned glyph bitmaps.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ShapedLine {
    pub width_px: u32,
    pub height_px: u32,
    pub ascent_px: i32,
    pub glyphs: Vec<PositionedGlyph>,
}

struct SizePage {
    role_ui: bool,
    px: u32,
    ascent_px: i32,
    descent_px: i32,
    ellipsis_adv: f32,
    ascii_adv: [f32; 128],
    ascii_glyphs: Box<[Option<CachedGlyph>; 128]>,
}

/// Pure-Rust font fallback stack with direct-indexed ASCII size pages and
/// bounded non-ASCII advance + bitmap caches.
pub struct CuiFontStack {
    mono_faces: Vec<LazyFace>,
    ui_faces: Vec<LazyFace>,
    pages: RefCell<Vec<SizePage>>,
    advances: RefCell<HashMap<GlyphCacheKey, f32>>,
    cache: RefCell<HashMap<GlyphCacheKey, CachedGlyph>>,
}

impl CuiFontStack {
    /// Pre-warm unloaded fallback faces (e.g. 19–50 MB CJK `.ttc`) on a
    /// detached background thread after Frame 1 maps, eliminating any UI
    /// thread hitch on the first Chinese keystroke.
    pub fn prewarm_fallbacks(&self) {
        let mut pending: Vec<(PathBuf, Arc<OnceLock<Option<LoadedFace>>>)> = Vec::new();
        for lf in self.mono_faces.iter().chain(self.ui_faces.iter()) {
            if lf.slot.get().is_none() && !pending.iter().any(|(_, s)| Arc::ptr_eq(s, &lf.slot)) {
                pending.push((lf.path.clone(), Arc::clone(&lf.slot)));
            }
        }
        if pending.is_empty() {
            return;
        }
        std::thread::spawn(move || {
            for (path, slot) in pending {
                let _ = slot.get_or_init(|| load_best_face_from_path(&path));
            }
        });
    }
}

/// Load system monospace-first + CJK/symbol fallback fonts.
pub fn load_system_fonts() -> CuiFontStack {
    let dirs = system_font_dirs();
    let (mono, ui) = discover_font_paths(&dirs);
    let mono_refs: Vec<&Path> = mono.iter().map(PathBuf::as_path).collect();
    let ui_refs: Vec<&Path> = ui.iter().map(PathBuf::as_path).collect();
    from_font_paths(&mono_refs, &ui_refs)
}

/// Build a [`CuiFontStack`] from explicit font paths, sharing one lazy
/// [`OnceLock`] face slot per unique path across both `Mono` and `Ui` roles.
pub fn from_font_paths(mono_paths: &[&Path], ui_paths: &[&Path]) -> CuiFontStack {
    let mut slots: HashMap<PathBuf, Arc<OnceLock<Option<LoadedFace>>>> = HashMap::new();
    let mono_faces = build_lazy_faces(mono_paths, &mut slots);
    let ui_faces = if ui_paths.is_empty() {
        build_lazy_faces(mono_paths, &mut slots)
    } else {
        build_lazy_faces(ui_paths, &mut slots)
    };
    CuiFontStack {
        mono_faces,
        ui_faces,
        pages: RefCell::new(Vec::with_capacity(8)),
        advances: RefCell::new(HashMap::new()),
        cache: RefCell::new(HashMap::new()),
    }
}

fn ensure_page_idx(stack: &CuiFontStack, role: FontRole, px: u32) -> usize {
    let role_ui = matches!(role, FontRole::Ui);
    let mut pages = stack.pages.borrow_mut();
    if let Some(pos) = pages
        .iter()
        .position(|p| p.role_ui == role_ui && p.px == px)
    {
        return pos;
    }
    let (ascent_px, descent_px) = line_metrics(faces_for(stack, role), px);
    let idx = pages.len();
    pages.push(SizePage {
        role_ui,
        px,
        ascent_px,
        descent_px,
        ellipsis_adv: f32::NAN,
        ascii_adv: [f32::NAN; 128],
        ascii_glyphs: Box::new(std::array::from_fn(|_| None)),
    });
    idx
}

/// Fast vertical line height in pixels for `(px, role)` without glyph shaping.
pub fn line_height(stack: &CuiFontStack, px: u32, role: FontRole) -> u32 {
    let idx = ensure_page_idx(stack, role, px.max(1));
    let pages = stack.pages.borrow();
    let p = &pages[idx];
    (p.ascent_px + p.descent_px).max(1) as u32
}

/// Measure total horizontal pixel advance of `text` at `px` pixels without
/// rasterizing any glyph bitmaps.
pub fn measure_text(stack: &CuiFontStack, text: &str, px: u32, role: FontRole) -> u32 {
    if text.is_empty() {
        return 0;
    }
    let px = px.max(1);
    let page_idx = ensure_page_idx(stack, role, px);
    let mut pen = 0.0_f32;
    if text.is_ascii() {
        let mut pages = stack.pages.borrow_mut();
        let page = &mut pages[page_idx];
        let faces = faces_for(stack, role);
        for &b in text.as_bytes() {
            let mut adv = page.ascii_adv[b as usize];
            if adv.is_nan() {
                adv = compute_advance(faces, b as char, px);
                page.ascii_adv[b as usize] = adv;
            }
            pen += adv;
        }
        return pen.round().max(0.0) as u32;
    }
    for ch in text.chars() {
        pen += lookup_advance_with_page(stack, role, ch, px, page_idx);
    }
    pen.round().max(0.0) as u32
}

/// Shape `text` into positioned glyph bitmaps for rasterization.
pub fn shape_line(stack: &CuiFontStack, text: &str, px: u32, role: FontRole) -> ShapedLine {
    if text.is_empty() {
        return ShapedLine::default();
    }
    let px = px.max(1);
    let page_idx = ensure_page_idx(stack, role, px);
    let (ascent_px, descent_px) = {
        let pages = stack.pages.borrow();
        (pages[page_idx].ascent_px, pages[page_idx].descent_px)
    };
    let mut glyphs = Vec::with_capacity(text.len());
    let mut pen_x = 0.0_f32;
    for ch in text.chars() {
        let g = lookup_glyph_with_page(stack, role, ch, px, page_idx);
        if g.w > 0 && g.h > 0 {
            glyphs.push(PositionedGlyph {
                x: pen_x.round() as i32 + g.dx,
                y: ascent_px + g.dy,
                w: g.w,
                h: g.h,
                coverage: Arc::clone(&g.coverage),
            });
        }
        pen_x += g.advance;
    }
    ShapedLine {
        width_px: pen_x.round().max(0.0) as u32,
        height_px: (ascent_px + descent_px).max(1) as u32,
        ascent_px,
        glyphs,
    }
}

/// Zero-allocation glyph callback used by `voice/canvas.rs` without X clipping.
pub(crate) fn for_each_raster_glyph(
    stack: &CuiFontStack,
    text: &str,
    px: u32,
    role: FontRole,
    f: impl FnMut(i32, i32, &CachedGlyph),
) {
    for_each_raster_glyph_until_x(stack, text, px, role, 0, i32::MAX, f);
}

/// Zero-allocation glyph callback used by `raster.rs` to draw text runs directly,
/// stopping early once the pen passes `clip_x1` in physical pixels.
pub(crate) fn for_each_raster_glyph_until_x(
    stack: &CuiFontStack,
    text: &str,
    px: u32,
    role: FontRole,
    origin_x: i32,
    clip_x1: i32,
    mut f: impl FnMut(i32, i32, &CachedGlyph),
) {
    if text.is_empty() {
        return;
    }
    let px = px.max(1);
    let role_ui = matches!(role, FontRole::Ui);
    let page_idx = ensure_page_idx(stack, role, px);
    let ascent_px = stack.pages.borrow()[page_idx].ascent_px;
    let stop_pen = (clip_x1 - origin_x) as f32 + (px as f32);
    let mut pen_x = 0.0_f32;

    if text.is_ascii() {
        let faces = faces_for(stack, role);
        let mut pages = stack.pages.borrow_mut();
        let page = &mut pages[page_idx];
        for &b in text.as_bytes() {
            if pen_x >= stop_pen {
                break;
            }
            let slot = &mut page.ascii_glyphs[b as usize];
            let g = slot.get_or_insert_with(|| {
                let built = rasterize_char(faces, b as char, px);
                page.ascii_adv[b as usize] = built.advance;
                built
            });
            if g.w > 0 && g.h > 0 {
                f(pen_x.round() as i32 + g.dx, ascent_px + g.dy, g);
            }
            pen_x += g.advance;
        }
        return;
    }

    for ch in text.chars() {
        if pen_x >= stop_pen {
            break;
        }
        if ch.is_ascii() {
            let b = ch as usize;
            let mut pages = stack.pages.borrow_mut();
            let page = &mut pages[page_idx];
            let g = page.ascii_glyphs[b].get_or_insert_with(|| {
                let built = rasterize_char(faces_for(stack, role), ch, px);
                page.ascii_adv[b] = built.advance;
                built
            });
            if g.w > 0 && g.h > 0 {
                f(pen_x.round() as i32 + g.dx, ascent_px + g.dy, g);
            }
            pen_x += g.advance;
            continue;
        }
        let key = GlyphCacheKey { role_ui, ch, px };
        let mut hit_adv = None;
        {
            let cache = stack.cache.borrow();
            if let Some(g) = cache.get(&key) {
                if g.w > 0 && g.h > 0 {
                    f(pen_x.round() as i32 + g.dx, ascent_px + g.dy, g);
                }
                hit_adv = Some(g.advance);
            }
        }
        if let Some(adv) = hit_adv {
            pen_x += adv;
            continue;
        }
        let g = rasterize_and_cache(stack, role, key);
        if g.w > 0 && g.h > 0 {
            f(pen_x.round() as i32 + g.dx, ascent_px + g.dy, &g);
        }
        pen_x += g.advance;
    }
}

/// Exact unrounded pixel advance for a single character at `px` logical pixels.
pub fn char_advance_f32(stack: &CuiFontStack, ch: char, px: u32, role: FontRole) -> f32 {
    lookup_advance(stack, role, ch, px.max(1))
}

/// Single-pass truncation to fit within `max_px` pixels, appending `…` when cut
/// (stops immediately upon exceeding `max_px`, never measuring discarded tails).
pub fn elide_to_px(
    stack: &CuiFontStack,
    text: &str,
    px: u32,
    role: FontRole,
    max_px: u32,
) -> String {
    if max_px == 0 || text.is_empty() {
        return String::new();
    }
    let px = px.max(1);
    let limit = max_px as f32;
    let page_idx = ensure_page_idx(stack, role, px);
    let ell_w = {
        let mut pages = stack.pages.borrow_mut();
        let p = &mut pages[page_idx];
        if p.ellipsis_adv.is_nan() {
            p.ellipsis_adv = compute_advance(faces_for(stack, role), '…', px);
        }
        p.ellipsis_adv
    };
    let budget = (limit - ell_w).max(0.0);

    let mut used = 0.0_f32;
    let mut cut_byte = 0usize;
    let mut overflowed = false;
    if text.is_ascii() {
        let faces = faces_for(stack, role);
        let mut pages = stack.pages.borrow_mut();
        let page = &mut pages[page_idx];
        for (byte_idx, &b) in text.as_bytes().iter().enumerate() {
            let mut adv = page.ascii_adv[b as usize];
            if adv.is_nan() {
                adv = compute_advance(faces, b as char, px);
                page.ascii_adv[b as usize] = adv;
            }
            if used + adv <= budget {
                cut_byte = byte_idx + 1;
            }
            used += adv;
            if used.round() > limit {
                overflowed = true;
                break;
            }
        }
    } else {
        for (byte_idx, ch) in text.char_indices() {
            let adv = lookup_advance_with_page(stack, role, ch, px, page_idx);
            if used + adv <= budget {
                cut_byte = byte_idx + ch.len_utf8();
            }
            used += adv;
            if used.round() > limit {
                overflowed = true;
                break;
            }
        }
    }
    if !overflowed {
        return text.to_string();
    }
    let mut out = String::with_capacity(cut_byte + 3);
    out.push_str(&text[..cut_byte]);
    if ell_w <= limit {
        out.push('…');
    }
    out
}

/// Map a pointer click `rel_x` (logical px relative to the text run start)
/// to a char index in `0..=text.chars().count()` using character midpoints.
pub fn x_to_char_index(
    stack: &CuiFontStack,
    text: &str,
    px: u32,
    role: FontRole,
    rel_x: f32,
) -> usize {
    if !rel_x.is_finite() || rel_x <= 0.0 || text.is_empty() {
        return 0;
    }
    let px = px.max(1);
    let page_idx = ensure_page_idx(stack, role, px);
    let mut pen = 0.0_f32;
    if text.is_ascii() {
        let faces = faces_for(stack, role);
        let mut pages = stack.pages.borrow_mut();
        let page = &mut pages[page_idx];
        for (idx, &b) in text.as_bytes().iter().enumerate() {
            let mut adv = page.ascii_adv[b as usize];
            if adv.is_nan() {
                adv = compute_advance(faces, b as char, px);
                page.ascii_adv[b as usize] = adv;
            }
            if rel_x < pen + adv * 0.5 {
                return idx;
            }
            pen += adv;
        }
        return text.len();
    }
    for (idx, ch) in text.chars().enumerate() {
        let adv = lookup_advance_with_page(stack, role, ch, px, page_idx);
        if rel_x < pen + adv * 0.5 {
            return idx;
        }
        pen += adv;
    }
    text.chars().count()
}

fn faces_for(stack: &CuiFontStack, role: FontRole) -> &[LazyFace] {
    match role {
        FontRole::Mono => &stack.mono_faces,
        FontRole::Ui => &stack.ui_faces,
    }
}

fn line_metrics(faces: &[LazyFace], px: u32) -> (i32, i32) {
    let px_f = px as f32;
    match faces.iter().find_map(get_face) {
        Some(face) => {
            let scaled = face.font.as_scaled(em_to_ab_scale(&face.font, px_f));
            (
                scaled.ascent().round() as i32,
                (-scaled.descent()).round() as i32,
            )
        }
        None => ((px_f * 0.8).round() as i32, (px_f * 0.2).round() as i32),
    }
}

fn insert_advance(stack: &CuiFontStack, key: GlyphCacheKey, adv: f32) {
    let mut cache = stack.advances.borrow_mut();
    if cache.len() >= MAX_CACHED_ADVANCES {
        let mut keep = true;
        cache.retain(|_, _| {
            keep = !keep;
            keep
        });
    }
    cache.insert(key, adv);
}

fn compute_advance(faces: &[LazyFace], ch: char, px: u32) -> f32 {
    let px_f = px as f32;
    faces
        .iter()
        .find_map(|lf| {
            let face = get_face(lf)?;
            let id = face.font.glyph_id(ch);
            (id.0 != 0)
                .then(|| face.font.as_scaled(em_to_ab_scale(&face.font, px_f)).h_advance(id))
        })
        .unwrap_or_else(|| {
            let w = (px_f * 0.65).round().max(4.0);
            w + 2.0
        })
}

fn lookup_advance_with_page(
    stack: &CuiFontStack,
    role: FontRole,
    ch: char,
    px: u32,
    page_idx: usize,
) -> f32 {
    if ch.is_ascii() {
        let b = ch as usize;
        let mut pages = stack.pages.borrow_mut();
        let page = &mut pages[page_idx];
        let adv = page.ascii_adv[b];
        if !adv.is_nan() {
            return adv;
        }
        let computed = compute_advance(faces_for(stack, role), ch, px);
        page.ascii_adv[b] = computed;
        return computed;
    }
    let key = GlyphCacheKey {
        role_ui: matches!(role, FontRole::Ui),
        ch,
        px,
    };
    if let Some(&adv) = stack.advances.borrow().get(&key) {
        return adv;
    }
    let adv = compute_advance(faces_for(stack, role), ch, px);
    insert_advance(stack, key, adv);
    adv
}

fn lookup_advance(stack: &CuiFontStack, role: FontRole, ch: char, px: u32) -> f32 {
    let page_idx = ensure_page_idx(stack, role, px);
    lookup_advance_with_page(stack, role, ch, px, page_idx)
}

fn lookup_glyph_with_page(
    stack: &CuiFontStack,
    role: FontRole,
    ch: char,
    px: u32,
    page_idx: usize,
) -> CachedGlyph {
    if ch.is_ascii() {
        let b = ch as usize;
        let mut pages = stack.pages.borrow_mut();
        let page = &mut pages[page_idx];
        return page.ascii_glyphs[b]
            .get_or_insert_with(|| {
                let built = rasterize_char(faces_for(stack, role), ch, px);
                page.ascii_adv[b] = built.advance;
                built
            })
            .clone();
    }
    let key = GlyphCacheKey {
        role_ui: matches!(role, FontRole::Ui),
        ch,
        px,
    };
    if let Some(hit) = stack.cache.borrow().get(&key) {
        return hit.clone();
    }
    rasterize_and_cache(stack, role, key)
}

fn rasterize_and_cache(stack: &CuiFontStack, role: FontRole, key: GlyphCacheKey) -> CachedGlyph {
    let built = rasterize_char(faces_for(stack, role), key.ch, key.px);
    {
        let mut cache = stack.cache.borrow_mut();
        if cache.len() >= MAX_CACHED_GLYPHS {
            let mut keep = true;
            cache.retain(|_, _| {
                keep = !keep;
                keep
            });
        }
        cache.insert(key, built.clone());
    }
    insert_advance(stack, key, built.advance);
    built
}

fn rasterize_char(faces: &[LazyFace], ch: char, px: u32) -> CachedGlyph {
    let px_f = px as f32;
    let hit = faces.iter().find_map(|lf| {
        let face = get_face(lf)?;
        let id = face.font.glyph_id(ch);
        (id.0 != 0).then_some((&face.font, id))
    });
    match hit {
        Some((font, id)) => {
            let ab_px = em_to_ab_scale(font, px_f);
            let advance = font.as_scaled(ab_px).h_advance(id);
            match rasterize_outline(font, id, ab_px) {
                Some((dx, dy, w, h, cov)) => CachedGlyph {
                    dx,
                    dy,
                    w,
                    h,
                    advance,
                    coverage: cov.into(),
                },
                None => CachedGlyph {
                    dx: 0,
                    dy: 0,
                    w: 0,
                    h: 0,
                    advance,
                    coverage: Arc::from([]),
                },
            }
        }
        None => tofu_cached(px),
    }
}

fn rasterize_outline(
    font: &FontRef<'static>,
    id: GlyphId,
    ab_px: f32,
) -> Option<(i32, i32, u32, u32, Vec<u8>)> {
    let outline: Outline = font.outline(id)?;
    let factor: PxScaleFactor = font.as_scaled(ab_px).scale_factor();
    let bounds = outline.px_bounds(factor, point(0.0, 0.0));
    let min_x = bounds.min.x.floor();
    let min_y = bounds.min.y.floor();
    let w = (bounds.max.x.ceil() - min_x).max(0.0) as usize;
    let h = (bounds.max.y.ceil() - min_y).max(0.0) as usize;
    if w == 0 || h == 0 {
        return None;
    }
    let ox = -min_x;
    let oy = -min_y;
    let map = |x: f32, y: f32| point(x * factor.horizontal + ox, -y * factor.vertical + oy);
    let mut rast = Rasterizer::new(w, h);
    for curve in &outline.curves {
        match *curve {
            OutlineCurve::Line(p0, p1) => rast.draw_line(map(p0.x, p0.y), map(p1.x, p1.y)),
            OutlineCurve::Quad(p0, p1, p2) => {
                rast.draw_quad(map(p0.x, p0.y), map(p1.x, p1.y), map(p2.x, p2.y))
            }
            OutlineCurve::Cubic(p0, p1, p2, p3) => rast.draw_cubic(
                map(p0.x, p0.y),
                map(p1.x, p1.y),
                map(p2.x, p2.y),
                map(p3.x, p3.y),
            ),
        }
    }
    let mut cov = vec![0u8; w * h];
    rast.for_each_pixel_2d(|x, y, a| {
        let i = y as usize * w + x as usize;
        cov[i] = cov[i].saturating_add((a * 255.0).round().clamp(0.0, 255.0) as u8);
    });
    Some((min_x as i32, min_y as i32, w as u32, h as u32, cov))
}

fn tofu_cached(px: u32) -> CachedGlyph {
    let w = ((px as f32) * 0.65).round().max(4.0) as u32;
    let h = px.max(4);
    let mut cov = vec![0u8; (w * h) as usize];
    for x in 0..w as usize {
        cov[x] = 255;
        cov[(h as usize - 1) * w as usize + x] = 255;
    }
    for y in 0..h as usize {
        cov[y * w as usize] = 255;
        cov[y * w as usize + (w as usize - 1)] = 255;
    }
    CachedGlyph {
        dx: 0,
        dy: -((px as f32 * 0.8).round() as i32),
        w,
        h,
        advance: (w + 2) as f32,
        coverage: cov.into(),
    }
}

fn build_lazy_faces(
    paths: &[&Path],
    slots: &mut HashMap<PathBuf, Arc<OnceLock<Option<LoadedFace>>>>,
) -> Vec<LazyFace> {
    let mut faces = Vec::new();
    let mut seen_in_role: Vec<PathBuf> = Vec::new();
    for path in paths {
        let key = path.to_path_buf();
        if seen_in_role.contains(&key) {
            continue;
        }
        seen_in_role.push(key.clone());
        let slot = Arc::clone(slots.entry(key.clone()).or_insert_with(|| Arc::new(OnceLock::new())));
        faces.push(LazyFace { path: key, slot });
    }
    faces
}

fn is_collection(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("ttc") || e.eq_ignore_ascii_case("otc"))
}

fn load_best_face_from_path(path: &Path) -> Option<LoadedFace> {
    let bytes = crate::font_cache::load_font_bytes(path)?;
    let data = Arc::new(bytes);
    if is_collection(path) {
        if let Some(cached) = crate::font_cache::lookup_ttc_face_index(path) {
            if let Some(face) = load_face(Arc::clone(&data), cached) {
                return Some(face);
            }
        }
        let resolved = select_best_face_index(&data);
        crate::font_cache::store_ttc_face_index(path, resolved);
        if let Some(face) = load_face(Arc::clone(&data), resolved) {
            return Some(face);
        }
        if resolved != 0 {
            return load_face(data, 0);
        }
        return None;
    }
    load_face(data, 0)
}

/// Select the single best Regular/SC face index from a `.ttc`/`.otc`
/// collection using our zero-alloc OpenType table parser (no `fontdb`).
fn select_best_face_index(data: &Arc<crate::font_cache::FontBytes>) -> u32 {
    crate::ttc_parse::select_best_face_index(data.as_slice())
}
