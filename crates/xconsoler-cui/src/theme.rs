//! Pure-data visual theme tokens for the self-drawn CUI renderer.
//!
//! Provides three cohesive presets:
//! - [`kanagawa_wave`]: standalone opaque CUI console theme (aligned with
//!   `xconsoler`'s classic Kanagawa Wave palette & `terminator-rust`).
//! - [`glass_dark`] / [`glass_light`]: translucent frosted-glass CUI themes
//!   aligned with `linuxrui`'s `glass-ui` appearance system.

/// Straight (non-premultiplied) RGBA color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

/// Construct a straight RGBA color.
pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Rgba {
    Rgba { r, g, b, a }
}

/// Construct an opaque straight RGB color (`a = 255`).
pub const fn rgb(r: u8, g: u8, b: u8) -> Rgba {
    Rgba { r, g, b, a: 255 }
}

/// Replace the alpha channel of `c`.
pub const fn with_alpha(c: Rgba, a: u8) -> Rgba {
    Rgba { a, ..c }
}

/// Semantic color tokens consumed by all CUI views.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CuiPalette {
    pub is_light: bool,
    pub blur: bool,
    pub opacity_pct: u8,
    pub surface: Rgba,
    pub surface_top: Rgba,
    pub surface_input: Rgba,
    pub row_hover: Rgba,
    pub row_selected: Rgba,
    pub border: Rgba,
    pub highlight: Rgba,
    pub divider: Rgba,
    pub accent: Rgba,
    pub accent_soft: Rgba,
    pub text: Rgba,
    pub text_secondary: Rgba,
    pub text_muted: Rgba,
    pub cursor: Rgba,
    pub ime_underline: Rgba,
    pub ok: Rgba,
    pub warn: Rgba,
    pub err: Rgba,
}

/// Logical-pixel CUI typography and geometry rhythm.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CuiTypography {
    pub font_size_px: u32,
    pub small_size_px: u32,
    pub title_size_px: u32,
    pub prompt_h: u32,
    pub section_h: u32,
    pub row_h: u32,
    pub status_h: u32,
    pub pad_x: u32,
    pub pad_y: u32,
    pub radius_px: f32,
    pub border_px: f32,
    pub default_width: u32,
    pub settings_width: u32,
}

/// Complete theme handed to layout and view builders.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CuiTheme {
    pub palette: CuiPalette,
    pub typo: CuiTypography,
}

/// Derive crisp CUI typography metrics from a 96-DPI point size (`8..=20` pt)
/// and outer card corner radius.
pub fn typography_from_pt(font_size_pt: u8, radius_px: f32) -> CuiTypography {
    let pt = font_size_pt.clamp(8, 20);
    let body = (u32::from(pt) * 4 + 1) / 3;
    let small = (body * 82 / 100).max(11);
    let title = (body * 92 / 100).max(12);
    CuiTypography {
        font_size_px: body,
        small_size_px: small,
        title_size_px: title,
        prompt_h: (body * 2 + 16).max(44),
        section_h: (small + 14).max(24),
        row_h: (body + 16).max(30),
        status_h: (small + 16).max(26),
        pad_x: 14,
        pad_y: 10,
        radius_px: radius_px.clamp(0.0, 20.0),
        border_px: 1.0,
        default_width: 720,
        settings_width: 820,
    }
}

/// Standalone opaque Kanagawa Wave CUI preset.
pub fn kanagawa_wave() -> CuiTheme {
    CuiTheme {
        palette: CuiPalette {
            is_light: false,
            blur: false,
            opacity_pct: 100,
            surface: rgb(0x1f, 0x1f, 0x28),
            surface_top: rgb(0x25, 0x25, 0x31),
            surface_input: rgb(0x16, 0x16, 0x1d),
            row_hover: rgba(0x7e, 0x9c, 0xd8, 0x24),
            row_selected: rgb(0x2d, 0x4f, 0x67),
            border: rgb(0x38, 0x38, 0x3f),
            highlight: rgba(0xdc, 0xdc, 0xdc, 0x20),
            divider: rgb(0x2f, 0x2f, 0x38),
            accent: rgb(0x7e, 0x9c, 0xd8),
            accent_soft: rgba(0x7e, 0x9c, 0xd8, 0x38),
            text: rgb(0xdc, 0xdc, 0xdc),
            text_secondary: rgb(0xc8, 0xc0, 0x93),
            text_muted: rgb(0x88, 0x87, 0x7e),
            cursor: rgb(0xc8, 0xc0, 0x93),
            ime_underline: rgb(0x95, 0x7f, 0xb8),
            ok: rgb(0x76, 0x94, 0x6a),
            warn: rgb(0xe6, 0xc3, 0x84),
            err: rgb(0xc3, 0x40, 0x43),
        },
        typo: typography_from_pt(12, 6.0),
    }
}

/// Dark frosted-glass CUI preset matching `linuxrui`'s `GlassPalette`.
pub fn glass_dark(opacity_pct: u8, blur: bool) -> CuiTheme {
    let pct = opacity_pct.clamp(45, 100);
    let alpha = ((u32::from(pct) * 255 + 50) / 100).min(255) as u8;
    let top_a = alpha.saturating_add(12);
    let input_a = alpha.saturating_add(24);
    CuiTheme {
        palette: CuiPalette {
            is_light: false,
            blur,
            opacity_pct: pct,
            surface: rgba(18, 22, 32, alpha),
            surface_top: rgba(30, 38, 54, top_a),
            surface_input: rgba(12, 16, 24, input_a),
            row_hover: rgba(255, 255, 255, 24),
            row_selected: rgba(82, 152, 248, 68),
            border: rgba(255, 255, 255, if blur { 48 } else { 36 }),
            highlight: rgba(255, 255, 255, if blur { 72 } else { 42 }),
            divider: rgba(255, 255, 255, 22),
            accent: rgb(82, 152, 248),
            accent_soft: rgba(82, 152, 248, 48),
            text: rgb(242, 245, 250),
            text_secondary: rgb(198, 208, 224),
            text_muted: rgb(156, 169, 191),
            cursor: rgb(147, 197, 253),
            ime_underline: rgb(192, 132, 252),
            ok: rgb(74, 222, 128),
            warn: rgb(251, 191, 36),
            err: rgb(248, 113, 113),
        },
        typo: typography_from_pt(12, 10.0),
    }
}

/// Light frosted-glass CUI preset matching `linuxrui`'s light `GlassPalette`.
pub fn glass_light(opacity_pct: u8, blur: bool) -> CuiTheme {
    let pct = opacity_pct.clamp(55, 100);
    let alpha = ((u32::from(pct) * 255 + 50) / 100).min(255) as u8;
    let top_a = alpha.saturating_add(10);
    let input_a = alpha.saturating_add(18);
    CuiTheme {
        palette: CuiPalette {
            is_light: true,
            blur,
            opacity_pct: pct,
            surface: rgba(242, 246, 252, alpha),
            surface_top: rgba(252, 254, 255, top_a),
            surface_input: rgba(255, 255, 255, input_a),
            row_hover: rgba(15, 23, 42, 18),
            row_selected: rgba(37, 99, 235, 42),
            border: rgba(15, 23, 42, 46),
            highlight: rgba(255, 255, 255, if blur { 215 } else { 150 }),
            divider: rgba(15, 23, 42, 24),
            accent: rgb(37, 99, 235),
            accent_soft: rgba(37, 99, 235, 34),
            text: rgb(17, 24, 39),
            text_secondary: rgb(51, 65, 85),
            text_muted: rgb(71, 85, 105),
            cursor: rgb(37, 99, 235),
            ime_underline: rgb(124, 58, 237),
            ok: rgb(22, 163, 74),
            warn: rgb(217, 119, 6),
            err: rgb(220, 38, 38),
        },
        typo: typography_from_pt(12, 10.0),
    }
}

/// WCAG 2.1 relative luminance for straight RGB channels (`0.0..=1.0`).
pub fn relative_luminance(c: Rgba) -> f32 {
    let chan = |v: u8| {
        let s = f32::from(v) / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * chan(c.r) + 0.7152 * chan(c.g) + 0.0722 * chan(c.b)
}

/// WCAG contrast ratio between two opaque colors (`1.0..=21.0`).
pub fn contrast_ratio(a: Rgba, b: Rgba) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_presets_preserve_high_text_and_accent_contrast() {
        for (name, theme) in [
            ("kanagawa", kanagawa_wave()),
            ("glass_dark", glass_dark(82, true)),
            ("glass_light", glass_light(88, true)),
        ] {
            let p = theme.palette;
            let text_cr = contrast_ratio(p.text, p.surface);
            assert!(text_cr >= 7.0, "{name}: primary text contrast {text_cr:.2}");
            let muted_cr = contrast_ratio(p.text_muted, p.surface);
            assert!(muted_cr >= 4.0, "{name}: muted text contrast {muted_cr:.2}");
            let accent_cr = contrast_ratio(p.accent, p.surface);
            assert!(accent_cr >= 4.2, "{name}: accent contrast {accent_cr:.2}");
            let input_cr = contrast_ratio(p.text, p.surface_input);
            assert!(input_cr >= 7.0, "{name}: input text contrast {input_cr:.2}");
        }
    }

    #[test]
    fn glass_opacity_clamps_and_typography_scales_monotonically() {
        let d = glass_dark(10, true);
        assert_eq!(d.palette.opacity_pct, 45);
        let l = glass_light(10, false);
        assert_eq!(l.palette.opacity_pct, 55);
        assert!(l.palette.is_light);

        let small = typography_from_pt(10, 8.0);
        let big = typography_from_pt(16, 8.0);
        assert!(big.font_size_px > small.font_size_px);
        assert!(big.row_h > small.row_h);
        assert!(big.prompt_h > small.prompt_h);
    }
}
