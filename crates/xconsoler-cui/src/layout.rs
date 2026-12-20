//! Pure dynamic layout metrics, viewport scrolling, and hit testing for
//! `xconsoler-cui`.
//!
//! Computes exact logical surface dimensions from live `xconsoler-core` state
//! (compact empty prompt bar, candidate list, command palette, or expanded
//! `/settings` page) clamped cleanly to the output bounds.

use xconsoler_core::alias::AliasDef;
use xconsoler_core::commands;
use xconsoler_core::ime::ImeState;
use xconsoler_core::settings::{self, Settings};
use xconsoler_core::state::{self, App, Mode};

use crate::scene::{rect_contains, CuiScene, HitTarget, Rect};
use crate::theme::CuiTheme;

/// Minimum sensible logical surface width to keep CUI text legible.
const MIN_LOGICAL_W: u32 = 320;
/// Maximum visible list rows on the main bar before scrolling kicks in.
pub const MAX_VISIBLE_BAR_ROWS: usize = 10;
/// Maximum visible rows inside `/settings` table before scrolling kicks in.
pub const MAX_VISIBLE_SETTINGS_ROWS: usize = 12;
/// Minimum visible rows reserved for `/settings` table when space permits.
const MIN_SETTINGS_ROWS: usize = 4;

/// Computed logical rectangles for the main launcher bar view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BarMetrics {
    pub logical_w: u32,
    pub logical_h: u32,
    pub prompt_rect: Rect,
    pub list_header_rect: Option<Rect>,
    pub list_body_rect: Option<Rect>,
    pub visible_rows: usize,
    pub total_rows: usize,
    pub status_rect: Rect,
}

/// Computed logical rectangles for the `/settings` view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsMetrics {
    pub logical_w: u32,
    pub logical_h: u32,
    pub header_rect: Rect,
    pub table_header_rect: Rect,
    pub table_body_rect: Rect,
    pub visible_rows: usize,
    pub total_rows: usize,
    pub footer_rect: Rect,
}

/// Compute dynamic `(logical_w, logical_h)` for the current `app` mode and
/// contents, strictly clamped inside `(max_w, max_h)`.
pub fn measure_window_size(
    app: &App,
    ime: &ImeState,
    max_w: u32,
    max_h: u32,
    theme: &CuiTheme,
) -> (u32, u32) {
    match &app.mode {
        Mode::Normal => {
            let m = compute_bar_metrics(app, ime, max_w, max_h, theme);
            (m.logical_w, m.logical_h)
        }
        Mode::Settings(st) => {
            let m = compute_settings_metrics(st, &app.aliases, max_w, max_h, theme);
            (m.logical_w, m.logical_h)
        }
    }
}

/// Compute layout geometry for the main command bar, candidate list or command
/// palette, and bottom status/key-hint rail.
pub fn compute_bar_metrics(
    app: &App,
    _ime: &ImeState,
    max_w: u32,
    max_h: u32,
    theme: &CuiTheme,
) -> BarMetrics {
    let total_rows = if app.palette.is_some() {
        commands::palette_items(&app.input).len()
    } else {
        state::candidates(app).len()
    };
    compute_bar_metrics_for_rows(total_rows, max_w, max_h, theme)
}

/// Compute bar layout geometry when `total_rows` has already been computed by
/// the caller (avoids re-running candidate ranking inside `build_scene`).
pub(crate) fn compute_bar_metrics_for_rows(
    total_rows: usize,
    max_w: u32,
    max_h: u32,
    theme: &CuiTheme,
) -> BarMetrics {
    let t = theme.typo;
    let logical_w = clamp_width(t.default_width, max_w);
    let inner_w = logical_w.saturating_sub(t.pad_x * 2);

    let fixed_h = t.pad_y * 2 + t.prompt_h + t.status_h;
    let avail_list_h = max_h.saturating_sub(fixed_h);
    let (visible_rows, list_header_h) = if total_rows == 0 || avail_list_h < t.row_h {
        (0usize, 0u32)
    } else if avail_list_h >= t.section_h + t.row_h {
        let cap = ((avail_list_h - t.section_h) / t.row_h) as usize;
        (total_rows.min(MAX_VISIBLE_BAR_ROWS).min(cap), t.section_h)
    } else {
        // Ultra-short viewport: keep at least one bare row without section header.
        let cap = (avail_list_h / t.row_h) as usize;
        (total_rows.min(MAX_VISIBLE_BAR_ROWS).min(cap), 0)
    };

    let list_body_h = (visible_rows as u32) * t.row_h;
    let logical_h = (fixed_h + list_header_h + list_body_h).min(max_h.max(t.prompt_h));

    let mut y = t.pad_y as i32;
    let prompt_rect = Rect {
        x: t.pad_x as i32,
        y,
        w: inner_w,
        h: t.prompt_h.min(logical_h),
    };
    y += prompt_rect.h as i32;

    let list_header_rect = if list_header_h > 0 {
        let r = Rect {
            x: t.pad_x as i32,
            y,
            w: inner_w,
            h: list_header_h,
        };
        y += list_header_h as i32;
        Some(r)
    } else {
        None
    };

    let list_body_rect = if list_body_h > 0 {
        let r = Rect {
            x: t.pad_x as i32,
            y,
            w: inner_w,
            h: list_body_h,
        };
        y += list_body_h as i32;
        Some(r)
    } else {
        None
    };

    let status_h = t.status_h.min(logical_h.saturating_sub(y.max(0) as u32));
    let status_rect = Rect {
        x: t.pad_x as i32,
        y,
        w: inner_w,
        h: status_h,
    };

    BarMetrics {
        logical_w,
        logical_h,
        prompt_rect,
        list_header_rect,
        list_body_rect,
        visible_rows,
        total_rows,
        status_rect,
    }
}

/// Compute layout geometry for the full `/settings` table & inline form wizard.
pub fn compute_settings_metrics(
    st: &Settings,
    aliases: &[AliasDef],
    max_w: u32,
    max_h: u32,
    theme: &CuiTheme,
) -> SettingsMetrics {
    let total_rows = settings::rows(aliases, st.expanded).len();
    compute_settings_metrics_for_rows(st, total_rows, max_w, max_h, theme)
}

/// Compute `/settings` layout geometry using a precomputed `total_rows` count
/// so callers avoid rebuilding `settings::rows` multiple times per frame.
pub fn compute_settings_metrics_for_rows(
    st: &Settings,
    total_rows: usize,
    max_w: u32,
    max_h: u32,
    theme: &CuiTheme,
) -> SettingsMetrics {
    let t = theme.typo;
    let logical_w = clamp_width(t.settings_width, max_w);
    let inner_w = logical_w.saturating_sub(t.pad_x * 2);

    let header_h = (t.prompt_h * 4 / 5).max(36);
    let table_header_h = t.section_h;
    let footer_h = if st.form.is_some() {
        t.prompt_h + t.status_h * 2 + 12
    } else {
        t.status_h * 2 + 4
    };

    let chrome_h = t.pad_y * 2 + header_h + table_header_h + footer_h;
    let avail_table_h = max_h.saturating_sub(chrome_h);
    let max_fit = (avail_table_h / t.row_h) as usize;
    let desired_rows = total_rows.clamp(MIN_SETTINGS_ROWS, MAX_VISIBLE_SETTINGS_ROWS);
    let visible_rows = desired_rows.min(max_fit.max(1));
    let table_body_h = (visible_rows as u32) * t.row_h;
    let logical_h = (chrome_h + table_body_h).min(max_h.max(header_h + footer_h));

    let mut y = t.pad_y as i32;
    let header_rect = Rect {
        x: t.pad_x as i32,
        y,
        w: inner_w,
        h: header_h,
    };
    y += header_h as i32;

    let table_header_rect = Rect {
        x: t.pad_x as i32,
        y,
        w: inner_w,
        h: table_header_h,
    };
    y += table_header_h as i32;

    let table_body_rect = Rect {
        x: t.pad_x as i32,
        y,
        w: inner_w,
        h: table_body_h,
    };
    y += table_body_h as i32;

    let footer_rect = Rect {
        x: t.pad_x as i32,
        y,
        w: inner_w,
        h: footer_h.min(logical_h.saturating_sub(y.max(0) as u32)),
    };

    SettingsMetrics {
        logical_w,
        logical_h,
        header_rect,
        table_header_rect,
        table_body_rect,
        visible_rows,
        total_rows,
        footer_rect,
    }
}

/// Top-most hit test over [`CuiScene::hits`]: checks in reverse paint order so
/// nested buttons (e.g. Clear / Settings / inline row actions) win over their
/// enclosing row or input bar.
pub fn hit_test(scene: &CuiScene, lx: f32, ly: f32) -> Option<HitTarget> {
    scene
        .hits
        .iter()
        .rev()
        .find(|z| rect_contains(z.rect, lx, ly))
        .map(|z| z.target)
}

/// Pure viewport scroll offset keeping `cursor` visible inside `visible` rows.
pub fn scroll_window(total: usize, visible: usize, cursor: usize, current_offset: usize) -> usize {
    if visible == 0 || total <= visible {
        return 0;
    }
    let max_off = total - visible;
    let mut off = current_offset.min(max_off);
    let cur = cursor.min(total - 1);
    if cur < off {
        off = cur;
    } else if cur >= off + visible {
        off = cur + 1 - visible;
    }
    off.min(max_off)
}

fn clamp_width(preferred: u32, max_w: u32) -> u32 {
    if max_w <= MIN_LOGICAL_W {
        max_w.max(1)
    } else {
        preferred.min(max_w).max(MIN_LOGICAL_W)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{empty_scene, HitZone};
    use crate::theme::kanagawa_wave;
    use xconsoler_core::history;
    use xconsoler_core::storage::Store;

    #[test]
    fn measure_window_size_adapts_across_empty_list_palette_and_settings() {
        let theme = kanagawa_wave();
        let ime = ImeState::default();

        // 1. Empty bar (no history) -> compact prompt + status only.
        let empty = state::new(Store::default(), false);
        let (ew, eh) = measure_window_size(&empty, &ime, 1920, 1080, &theme);
        assert_eq!(ew, theme.typo.default_width);
        assert_eq!(
            eh,
            theme.typo.pad_y * 2 + theme.typo.prompt_h + theme.typo.status_h
        );

        // 2. Bar with 4 history entries grows to include header + 4 rows.
        let mut store = Store::default();
        for i in 0..4 {
            history::record(&mut store, "br", &format!("site-{i}"), i + 1);
        }
        let with_hist = state::new(store, false);
        let (_, hh) = measure_window_size(&with_hist, &ime, 1920, 1080, &theme);
        assert_eq!(hh, eh + theme.typo.section_h + 4 * theme.typo.row_h);

        // 3. Command palette shows catalog height.
        let mut with_pal = state::new(Store::default(), false);
        with_pal.palette = Some(0);
        let (_, ph) = measure_window_size(&with_pal, &ime, 1920, 1080, &theme);
        assert_eq!(
            ph,
            eh + theme.typo.section_h + (commands::len() as u32) * theme.typo.row_h
        );

        // 4. Settings mode widens to settings_width and respects max_h clamp.
        let mut in_settings = state::new(Store::default(), false);
        in_settings.mode = Mode::Settings(Box::new(settings::new()));
        let (sw, sh) = measure_window_size(&in_settings, &ime, 1920, 1080, &theme);
        assert_eq!(sw, theme.typo.settings_width);
        assert!(sh > hh);

        // Clamped on small output.
        let (cw, ch) = measure_window_size(&in_settings, &ime, 600, 300, &theme);
        assert!(cw <= 600 && ch <= 300);
    }

    #[test]
    fn hit_test_prefers_topmost_overlapping_zone() {
        let mut scene = empty_scene(720, 200);
        scene.hits.push(HitZone {
            rect: Rect {
                x: 14,
                y: 10,
                w: 692,
                h: 48,
            },
            target: HitTarget::InputField { text_x: 42 },
        });
        scene.hits.push(HitZone {
            rect: Rect {
                x: 660,
                y: 18,
                w: 36,
                h: 32,
            },
            target: HitTarget::ClearButton,
        });
        assert_eq!(hit_test(&scene, 670.0, 30.0), Some(HitTarget::ClearButton));
        assert_eq!(
            hit_test(&scene, 100.0, 30.0),
            Some(HitTarget::InputField { text_x: 42 })
        );
        assert_eq!(hit_test(&scene, 5.0, 5.0), None);
    }

    #[test]
    fn scroll_window_keeps_cursor_inside_visible_range() {
        assert_eq!(scroll_window(3, 5, 2, 0), 0);
        assert_eq!(scroll_window(12, 5, 0, 0), 0);
        assert_eq!(scroll_window(12, 5, 6, 0), 2);
        assert_eq!(scroll_window(12, 5, 1, 4), 1);
        assert_eq!(scroll_window(12, 5, 11, 2), 7);
    }
}
