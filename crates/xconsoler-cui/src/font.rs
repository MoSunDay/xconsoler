//! Pure-Rust monospace + CJK font stack over `fontdb` + `ab_glyph` +
//! `ab_glyph_rasterizer` (zero fontconfig / Cairo / Pango / FFI).
//!
//! Provides bounded glyph bitmap caching, pixel-accurate measurement,
//! pixel-accurate ellipsis eliding, and click-to-caret index mapping.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use ab_glyph::{
    point, Font as _, FontRef, GlyphId, Outline, OutlineCurve, PxScaleFactor, ScaleFont as _,
};
use ab_glyph_rasterizer::Rasterizer;
use fontdb::{Database, Source};

pub use crate::font_discover::{discover_font_paths, system_font_dirs};
use crate::scene::FontRole;

/// Bounded per-stack glyph bitmap cache capacity (clears on overflow so RSS stays bounded).
const MAX_CACHED_GLYPHS: usize = 2048;

struct LoadedFace {
    // Drop order: `font` borrows `_data`, so `font` must be declared first.
    font: FontRef<'static>,
    _data: Arc<Vec<u8>>,
}

fn load_face(data: Arc<Vec<u8>>, index: u32) -> Option<LoadedFace> {
    let bytes = data.as_slice();
    // SAFETY: `_data` keeps the bytes alive for the lifetime of `LoadedFace`
    // and is dropped strictly after `font` (field declaration order).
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
struct CachedGlyph {
    dx: i32,
    dy: i32,
    w: u32,
    h: u32,
    advance: f32,
    coverage: Arc<[u8]>,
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

/// Pure-Rust font fallback stack with bounded glyph raster cache.
pub struct CuiFontStack {
    mono_faces: Vec<LoadedFace>,
    ui_faces: Vec<LoadedFace>,
    cache: RefCell<HashMap<GlyphCacheKey, CachedGlyph>>,
}

/// Load system monospace-first + CJK/symbol fallback fonts.
pub fn load_system_fonts() -> CuiFontStack {
    let dirs = system_font_dirs();
    let (mono, ui) = discover_font_paths(&dirs);
    let mono_refs: Vec<&Path> = mono.iter().map(std::path::PathBuf::as_path).collect();
    let ui_refs: Vec<&Path> = ui.iter().map(std::path::PathBuf::as_path).collect();
    from_font_paths(&mono_refs, &ui_refs)
}

/// Build a [`CuiFontStack`] from explicit font paths (e.g. from `linuxrui` config).
pub fn from_font_paths(mono_paths: &[&Path], ui_paths: &[&Path]) -> CuiFontStack {
    let mono_faces = load_faces(mono_paths);
    let ui_faces = if ui_paths.is_empty() {
        load_faces(mono_paths)
    } else {
        load_faces(ui_paths)
    };
    CuiFontStack {
        mono_faces,
        ui_faces,
        cache: RefCell::new(HashMap::new()),
    }
}

/// Measure total horizontal pixel advance of `text` at `px` pixels.
pub fn measure_text(stack: &CuiFontStack, text: &str, px: u32, role: FontRole) -> u32 {
    if text.is_empty() {
        return 0;
    }
    let px = px.max(1);
    let mut pen = 0.0_f32;
    for ch in text.chars() {
        pen += lookup_glyph(stack, role, ch, px).advance;
    }
    pen.round().max(0.0) as u32
}

/// Shape `text` into positioned glyph bitmaps for rasterization.
pub fn shape_line(stack: &CuiFontStack, text: &str, px: u32, role: FontRole) -> ShapedLine {
    if text.is_empty() {
        return ShapedLine::default();
    }
    let px = px.max(1);
    let (ascent_px, descent_px) = line_metrics(faces_for(stack, role), px);
    let mut glyphs = Vec::new();
    let mut pen_x = 0.0_f32;
    for ch in text.chars() {
        let g = lookup_glyph(stack, role, ch, px);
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

/// Truncate `text` to fit within `max_px` pixels, appending `…` when cut.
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
    if measure_text(stack, text, px, role) <= max_px {
        return text.to_string();
    }
    let px = px.max(1);
    let ell_w = lookup_glyph(stack, role, '…', px).advance;
    let budget = (max_px as f32 - ell_w).max(0.0);
    let mut out = String::new();
    let mut used = 0.0_f32;
    for ch in text.chars() {
        let adv = lookup_glyph(stack, role, ch, px).advance;
        if used + adv > budget {
            break;
        }
        out.push(ch);
        used += adv;
    }
    if ell_w <= max_px as f32 {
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
    let mut pen = 0.0_f32;
    for (idx, ch) in text.chars().enumerate() {
        let adv = lookup_glyph(stack, role, ch, px).advance;
        if rel_x < pen + adv * 0.5 {
            return idx;
        }
        pen += adv;
    }
    text.chars().count()
}

fn faces_for(stack: &CuiFontStack, role: FontRole) -> &[LoadedFace] {
    match role {
        FontRole::Mono => &stack.mono_faces,
        FontRole::Ui => &stack.ui_faces,
    }
}

fn line_metrics(faces: &[LoadedFace], px: u32) -> (i32, i32) {
    let px_f = px as f32;
    match faces.first() {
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

fn lookup_glyph(stack: &CuiFontStack, role: FontRole, ch: char, px: u32) -> CachedGlyph {
    let key = GlyphCacheKey {
        role_ui: matches!(role, FontRole::Ui),
        ch,
        px,
    };
    if let Some(hit) = stack.cache.borrow().get(&key) {
        return hit.clone();
    }
    let built = rasterize_char(faces_for(stack, role), ch, px);
    let mut cache = stack.cache.borrow_mut();
    if cache.len() >= MAX_CACHED_GLYPHS {
        cache.clear();
    }
    cache.insert(key, built.clone());
    built
}

fn rasterize_char(faces: &[LoadedFace], ch: char, px: u32) -> CachedGlyph {
    let px_f = px as f32;
    let hit = faces.iter().find_map(|face| {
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
    let w = (bounds.max.x - bounds.min.x).ceil().max(0.0) as usize;
    let h = (bounds.max.y - bounds.min.y).ceil().max(0.0) as usize;
    if w == 0 || h == 0 {
        return None;
    }
    let ox = -bounds.min.x;
    let oy = -bounds.min.y;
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
    Some((
        bounds.min.x.floor() as i32,
        bounds.min.y.floor() as i32,
        w as u32,
        h as u32,
        cov,
    ))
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
        dy: -(h as i32),
        w,
        h,
        advance: (w + 2) as f32,
        coverage: cov.into(),
    }
}

fn load_faces(paths: &[&Path]) -> Vec<LoadedFace> {
    let mut faces = Vec::new();
    for path in paths {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let data = Arc::new(bytes);
        let mut db = Database::new();
        db.load_font_source(Source::Binary(data.clone()));
        let mut order: Vec<(u8, u32)> = db
            .faces()
            .map(|f| {
                let is_sc = f.families.iter().any(|(fam, _)| {
                    fam.ends_with(" SC") || fam.contains(" SC ") || fam.contains("CJK SC")
                });
                (u8::from(!is_sc), f.index)
            })
            .collect();
        order.sort_by_key(|&(prio, idx)| (prio, idx));
        for (_, idx) in order {
            if let Some(loaded) = load_face(data.clone(), idx) {
                faces.push(loaded);
            }
        }
    }
    faces
}
