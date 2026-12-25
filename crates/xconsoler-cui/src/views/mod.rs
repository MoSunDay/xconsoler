//! Pure-functional CUI view builders transforming `xconsoler-core` state into
//! immutable [`CuiScene`] draw lists + hit zones.

mod chrome;
pub mod list;
mod list_model;
pub mod prompt;
pub mod settings;
mod settings_form;
mod settings_rows;
pub mod status;

use xconsoler_core::commands;
use xconsoler_core::ime::ImeState;
use xconsoler_core::settings as core_settings;
use xconsoler_core::state::{self, App, Mode};

use crate::font::CuiFontStack;
use crate::layout::{compute_bar_metrics_for_rows, compute_settings_metrics_for_rows};
use crate::scene::{empty_scene, CuiScene, HitTarget};
use crate::theme::CuiTheme;

/// Pure interactive viewport state owned by the renderer host (standalone
/// Wayland runner, `m0-xconsoler`, or offline snapshot tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CuiViewState {
    pub hover: Option<HitTarget>,
    pub scroll_offset: usize,
    /// Fixed-point tenth-pixel accumulator for smooth touchpad/trackpad scrolling.
    pub scroll_accum_tenths: i32,
    pub ime: ImeState,
    pub caret_visible: bool,
    pub logical_max_w: u32,
    pub logical_max_h: u32,
}

impl Default for CuiViewState {
    fn default() -> Self {
        default_view_state(1920, 1080)
    }
}

/// Construct a default [`CuiViewState`] clamped to `(logical_max_w, logical_max_h)`.
pub fn default_view_state(logical_max_w: u32, logical_max_h: u32) -> CuiViewState {
    CuiViewState {
        hover: None,
        scroll_offset: 0,
        scroll_accum_tenths: 0,
        ime: ImeState::default(),
        caret_visible: true,
        logical_max_w,
        logical_max_h,
    }
}

/// Persist the active viewport's clamped `scroll_offset` back into `view_state`
/// after keyboard or pointer navigation so scrolling down and back up tracks
/// the live window accurately.
pub fn sync_scroll_offset(app: &App, view_state: &mut CuiViewState, theme: &CuiTheme) {
    match &app.mode {
        Mode::Normal => {
            let (total, selected) = if let Some(sel) = app.palette {
                let n = commands::palette_items(&app.input).len();
                (n, sel.min(n.saturating_sub(1)))
            } else {
                let n = state::candidates(app).len();
                (n, if app.cursor < n { app.cursor } else { 0 })
            };
            let m = compute_bar_metrics_for_rows(
                total,
                view_state.logical_max_w,
                view_state.logical_max_h,
                theme,
            );
            view_state.scroll_offset =
                crate::layout::scroll_window(total, m.visible_rows, selected, view_state.scroll_offset);
        }
        Mode::Settings(st) => {
            let total = core_settings::rows(&app.aliases, st.expanded).len();
            let m = compute_settings_metrics_for_rows(
                st,
                total,
                view_state.logical_max_w,
                view_state.logical_max_h,
                theme,
            );
            view_state.scroll_offset = crate::layout::scroll_window(
                total,
                m.visible_rows,
                st.cursor,
                view_state.scroll_offset,
            );
        }
    }
}

/// Top-level pure scene builder dispatching between the main launcher bar and
/// the `/settings` view. Ranks candidates at most once per frame.
pub fn build_scene(
    app: &App,
    view_state: &CuiViewState,
    fonts: &CuiFontStack,
    theme: &CuiTheme,
) -> CuiScene {
    match &app.mode {
        Mode::Normal => {
            let (total_rows, cands) = if app.palette.is_some() {
                (commands::palette_items(&app.input).len(), Vec::new())
            } else {
                let c = state::candidates(app);
                (c.len(), c)
            };
            let m = compute_bar_metrics_for_rows(
                total_rows,
                view_state.logical_max_w,
                view_state.logical_max_h,
                theme,
            );
            let mut scene = empty_scene(m.logical_w, m.logical_h);
            chrome::paint_card_chrome(&mut scene, m.logical_w, m.logical_h, theme);
            prompt::paint_prompt_with_candidates(
                &mut scene, app, &cands, view_state, &m, fonts, theme,
            );
            list::paint_list_with_candidates(
                &mut scene, app, &cands, view_state, &m, fonts, theme,
            );
            status::paint_status_rail(&mut scene, app, view_state, m.status_rect, fonts, theme);
            scene
        }
        Mode::Settings(st) => {
            let all_rows = core_settings::rows(&app.aliases, st.expanded);
            let m = compute_settings_metrics_for_rows(
                st,
                all_rows.len(),
                view_state.logical_max_w,
                view_state.logical_max_h,
                theme,
            );
            let mut scene = empty_scene(m.logical_w, m.logical_h);
            chrome::paint_card_chrome(&mut scene, m.logical_w, m.logical_h, theme);
            settings::paint_settings_with_rows(
                &mut scene, st, &app.aliases, &all_rows, view_state, &m, fonts, theme,
            );
            scene
        }
    }
}
