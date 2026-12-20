//! Declarative self-drawn pure-CUI scene engine for `xconsoler`.
//!
//! Zero GTK / Qt / Slint / Cairo / Pango / xterm / window-system dependencies:
//! transforms pure `xconsoler-core` state into immutable [`scene::CuiScene`]
//! draw lists + hit zones with dynamic logical sizing.

pub mod layout;
pub mod scene;
pub mod theme;

pub use layout::{
    compute_bar_metrics, compute_settings_metrics, hit_test, measure_window_size, scroll_window,
    BarMetrics, SettingsMetrics,
};
pub use scene::{
    rect_contains, CuiScene, DrawOp, FontRole, HitTarget, HitZone, Rect, SettingsRowAction,
};
pub use theme::{
    contrast_ratio, glass_dark, glass_light, kanagawa_wave, rgb, rgba, typography_from_pt,
    with_alpha, CuiPalette, CuiTheme, CuiTypography, Rgba,
};
