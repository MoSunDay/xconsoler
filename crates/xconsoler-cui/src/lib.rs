//! Declarative self-drawn pure-CUI scene engine & software rasterizer for `xconsoler`.
//!
//! Zero GTK / Qt / Slint / Cairo / Pango / xterm / fontconfig-C / window-system
//! dependencies: transforms pure `xconsoler-core` state into immutable
//! [`scene::CuiScene`] draw lists + hit zones and rasterizes premultiplied
//! `Argb8888` pixel buffers at integer HiDPI scale `1..=4`.

pub mod font;
pub mod font_cache;
pub mod font_discover;
mod font_mmap;
pub mod interaction;
pub mod layout;
pub mod pointer_interaction;
pub mod raster;
pub mod raster_damage;
mod raster_shapes;
pub mod scene;
pub mod theme;
mod ttc_parse;
pub mod views;
pub mod voice;

pub use font::{
    discover_font_paths, elide_to_px, from_font_paths, load_system_fonts, measure_text, shape_line,
    system_font_dirs, x_to_char_index, CuiFontStack, PositionedGlyph, ShapedLine,
};
pub use interaction::{
    apply_focus_change, apply_ipc_intent, apply_key_press, apply_paste, apply_pointer,
    apply_pointer_with_hooks, commit_active_preedit, handle_backdrop_dismiss, PointerOutcome,
};
pub use layout::{
    compute_bar_metrics, compute_settings_metrics, hit_test, measure_window_size, scroll_window,
    BarMetrics, SettingsMetrics,
};
pub use raster::{
    argb8888_to_straight_rgba, rasterize_scene, rasterize_scene_alloc, rasterize_scene_region,
    rasterize_scene_regions,
};
pub use raster_damage::diff_scene_damage;
pub use scene::{
    empty_scene, rect_contains, CuiScene, DrawOp, FontRole, HitTarget, HitZone, Rect,
    SettingsRowAction,
};
pub use theme::{
    contrast_ratio, glass_dark, glass_light, kanagawa_wave, rgb, rgba, typography_from_pt,
    with_alpha, CuiPalette, CuiTheme, CuiTypography, Rgba,
};
pub use views::{build_scene, default_view_state, CuiViewState};
