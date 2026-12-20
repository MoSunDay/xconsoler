//! Invisible full-screen click-catcher surface (`xconsoler-dismiss`) built on
//! `wlr-layer-shell` (`Layer::Top`) + `wp_viewporter` + a 1×1 (4-byte)
//! transparent `wl_shm` buffer.
//!
//! Mapped on `Layer::Top` beneath the `Layer::Top` launcher card (strictly
//! below Wayfire's `UNMANAGED` IME popup layer so `ior-daemon` / `fcitx5` /
//! `ibus` candidate windows always render above the launcher) with a synced
//! `wl_region` cutout over the launcher card so pointer/touch events on the
//! card pass cleanly through even if map ordering varies.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, SurfaceData};
use smithay_client_toolkit::reexports::protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::ZwlrLayerSurfaceV1;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
    LayerSurfaceData,
};
use smithay_client_toolkit::shm::raw::RawPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use wayland_client::globals::GlobalList;
use wayland_client::protocol::{wl_buffer, wl_region, wl_shm, wl_surface};
use wayland_client::{Dispatch, QueueHandle};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;

/// Wayland layer namespace / `app_id` used to exclude the transparent click
/// catcher from compositor blur & taskbar rules.
pub const BACKDROP_APP_ID: &str = "xconsoler-dismiss";

/// Transparent click-catcher layer surface mapped behind the launcher card.
pub struct BackdropSurface {
    pub surface: wl_surface::WlSurface,
    pub layer: LayerSurface,
    viewport: Option<WpViewport>,
    _pool: RawPool,
    buffer: Option<wl_buffer::WlBuffer>,
    pub logical_size: (u32, u32),
    last_cutout: Option<(i32, i32, i32, i32)>,
}

impl Drop for BackdropSurface {
    fn drop(&mut self) {
        if let Some(vp) = self.viewport.take() {
            vp.destroy();
        }
        if let Some(buf) = self.buffer.take() {
            buf.destroy();
        }
    }
}

/// Pure routing decision for pointer/touch events across popup vs backdrop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerRouting {
    /// Event targets the launcher card surface: dispatch to CUI hit-testing.
    Popup,
    /// Press/tap landed on the backdrop outside the card: dismiss immediately.
    DismissOutside,
    /// Non-press backdrop event (motion/hover/release/scroll) or foreign surface.
    Ignore,
}

/// Pure decision function routing pointer/touch events by surface & press flag.
pub fn route_pointer_event(is_popup: bool, is_backdrop: bool, is_press: bool) -> PointerRouting {
    if is_backdrop {
        if is_press {
            PointerRouting::DismissOutside
        } else {
            PointerRouting::Ignore
        }
    } else if is_popup {
        PointerRouting::Popup
    } else {
        PointerRouting::Ignore
    }
}

/// Bind optional `wp_viewporter` global (Wayfire / Sway / wlroots / Hyprland).
pub fn bind_viewporter<D>(globals: &GlobalList, qh: &QueueHandle<D>) -> Option<WpViewporter>
where
    D: Dispatch<WpViewporter, ()> + 'static,
{
    globals.bind::<WpViewporter, D, ()>(qh, 1..=1, ()).ok()
}

/// Create the full-screen transparent `xconsoler-dismiss` layer surface on
/// `Layer::Top` using a 1×1 transparent `wl_shm` buffer stretched via viewport.
pub fn create_backdrop<D>(
    compositor: &CompositorState,
    layer_shell: &LayerShell,
    shm: &Shm,
    viewporter: Option<&WpViewporter>,
    qh: &QueueHandle<D>,
) -> Result<BackdropSurface, String>
where
    D: CompositorHandler
        + LayerShellHandler
        + ShmHandler
        + Dispatch<wl_surface::WlSurface, SurfaceData>
        + Dispatch<ZwlrLayerSurfaceV1, LayerSurfaceData>
        + Dispatch<WpViewport, ()>
        + Dispatch<wl_buffer::WlBuffer, Arc<AtomicBool>>
        + 'static,
{
    let Some(vp) = viewporter else {
        return Err("wp_viewporter unavailable".into());
    };
    let surface = compositor.create_surface(qh);
    let layer = layer_shell.create_layer_surface(
        qh,
        surface.clone(),
        Layer::Top,
        Some(BACKDROP_APP_ID),
        None,
    );
    layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
    layer.set_exclusive_zone(-1);
    layer.set_keyboard_interactivity(KeyboardInteractivity::None);
    layer.set_margin(0, 0, 0, 0);
    layer.set_size(0, 0);
    let viewport = Some(vp.get_viewport(&surface, qh, ()));
    surface.commit();

    let mut pool = RawPool::new(4096, shm).map_err(|e| format!("backdrop pool: {e}"))?;
    pool.mmap()[..4].fill(0);
    let buffer = pool.create_buffer(
        0,
        1,
        1,
        4,
        wl_shm::Format::Argb8888,
        Arc::new(AtomicBool::new(true)),
        qh,
    );
    Ok(BackdropSurface {
        surface,
        layer,
        viewport,
        _pool: pool,
        buffer: Some(buffer),
        logical_size: (0, 0),
        last_cutout: None,
    })
}

/// Pure 4-strip complement of a top-centered popup cutout inside `(bw, bh)`.
/// Each entry is `(x, y, w, h)` in logical coordinates; empty strips have `w == 0 || h == 0`.
pub fn compute_cutout_strips(
    backdrop_w: u32,
    backdrop_h: u32,
    popup_w: u32,
    popup_h: u32,
    margin_top: i32,
) -> [(i32, i32, i32, i32); 4] {
    let bw = backdrop_w as i32;
    let bh = backdrop_h as i32;
    if bw <= 0 || bh <= 0 {
        return [(0, 0, 0, 0); 4];
    }
    let pw = (popup_w as i32).clamp(0, bw);
    let ph = (popup_h as i32).clamp(0, bh);
    let px = (bw - pw) / 2;
    let py = margin_top.clamp(0, bh);
    let pr = (px + pw).min(bw);
    let pb = (py + ph).min(bh);
    let mid_h = (pb - py).max(0);
    [
        (0, 0, bw, py),                       // top strip above card
        (0, pb, bw, (bh - pb).max(0)),        // bottom strip below card
        (0, py, px.max(0), mid_h),            // left strip beside card
        (pr, py, (bw - pr).max(0), mid_h),    // right strip beside card
    ]
}

fn apply_cutout_region<D>(
    backdrop: &mut BackdropSurface,
    compositor: &CompositorState,
    popup_size: (u32, u32),
    margin_top: i32,
    qh: &QueueHandle<D>,
) -> bool
where
    D: Dispatch<wl_region::WlRegion, ()> + 'static,
{
    let (bw, bh) = backdrop.logical_size;
    if bw == 0 || bh == 0 {
        return false;
    }
    let key = (
        bw as i32,
        bh as i32,
        popup_size.0 as i32,
        ((popup_size.1 as i32) << 16) ^ margin_top,
    );
    if backdrop.last_cutout == Some(key) {
        return false;
    }
    let region = compositor.wl_compositor().create_region(qh, ());
    for (x, y, w, h) in compute_cutout_strips(bw, bh, popup_size.0, popup_size.1, margin_top) {
        if w > 0 && h > 0 {
            region.add(x, y, w, h);
        }
    }
    backdrop.surface.set_input_region(Some(&region));
    region.destroy();
    backdrop.last_cutout = Some(key);
    true
}

/// Sync the backdrop's `wl_region` cutout after the launcher card resizes.
pub fn sync_backdrop_cutout<D>(
    backdrop: &mut BackdropSurface,
    compositor: &CompositorState,
    popup_size: (u32, u32),
    margin_top: i32,
    qh: &QueueHandle<D>,
) -> bool
where
    D: Dispatch<wl_region::WlRegion, ()> + 'static,
{
    if apply_cutout_region(backdrop, compositor, popup_size, margin_top, qh) {
        backdrop.surface.commit();
        true
    } else {
        false
    }
}

/// Apply compositor-configured logical output dimensions via `wp_viewport`,
/// setting an atomic input cutout around the top-centered launcher card.
pub fn configure_backdrop_with_cutout<D>(
    backdrop: &mut BackdropSurface,
    compositor: &CompositorState,
    width: u32,
    height: u32,
    popup_size: (u32, u32),
    margin_top: i32,
    qh: &QueueHandle<D>,
) -> bool
where
    D: Dispatch<wl_region::WlRegion, ()> + 'static,
{
    if width == 0 || height == 0 {
        return false;
    }
    backdrop.logical_size = (width, height);
    if let Some(vp) = backdrop.viewport.as_ref() {
        vp.set_destination(width as i32, height as i32);
    }
    let _ = apply_cutout_region(backdrop, compositor, popup_size, margin_top, qh);
    if let Some(buf) = backdrop.buffer.as_ref() {
        backdrop.surface.attach(Some(buf), 0, 0);
        backdrop.surface.damage_buffer(0, 0, 1, 1);
        backdrop.surface.commit();
        return true;
    }
    false
}

/// Apply compositor-configured logical output dimensions via `wp_viewport`.
pub fn configure_backdrop(backdrop: &mut BackdropSurface, width: u32, height: u32) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    backdrop.logical_size = (width, height);
    if let Some(vp) = backdrop.viewport.as_ref() {
        vp.set_destination(width as i32, height as i32);
    }
    if let Some(buf) = backdrop.buffer.as_ref() {
        backdrop.surface.attach(Some(buf), 0, 0);
        backdrop.surface.damage_buffer(0, 0, 1, 1);
        backdrop.surface.commit();
        return true;
    }
    false
}

/// Unmap and destroy the backdrop surface cleanly on exit/hide.
pub fn destroy_backdrop(slot: &mut Option<BackdropSurface>) {
    if let Some(backdrop) = slot.take() {
        backdrop.surface.attach(None, 0, 0);
        backdrop.surface.commit();
        drop(backdrop);
    }
}

/// True when `surface` matches the active backdrop `wl_surface`.
pub fn is_backdrop_surface(
    backdrop: Option<&BackdropSurface>,
    surface: &wl_surface::WlSurface,
) -> bool {
    backdrop.is_some_and(|b| b.surface == *surface)
}

/// True when `layer` matches the active backdrop `LayerSurface`.
pub fn is_backdrop_layer(backdrop: Option<&BackdropSurface>, layer: &LayerSurface) -> bool {
    backdrop.is_some_and(|b| b.layer == *layer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backdrop_press_dismisses_and_non_press_is_ignored() {
        assert_eq!(route_pointer_event(false, true, true), PointerRouting::DismissOutside);
        assert_eq!(route_pointer_event(false, true, false), PointerRouting::Ignore);
    }

    #[test]
    fn popup_and_unknown_surfaces_route_cleanly() {
        assert_eq!(route_pointer_event(true, false, true), PointerRouting::Popup);
        assert_eq!(route_pointer_event(true, false, false), PointerRouting::Popup);
        assert_eq!(route_pointer_event(false, false, true), PointerRouting::Ignore);
        assert_eq!(route_pointer_event(false, false, false), PointerRouting::Ignore);
    }

    #[test]
    fn cutout_strips_leave_exact_hole_over_top_centered_popup() {
        let strips = compute_cutout_strips(1920, 1280, 720, 94, 54);
        assert_eq!(
            strips,
            [
                (0, 0, 1920, 54),
                (0, 148, 1920, 1132),
                (0, 54, 600, 94),
                (1320, 54, 600, 94),
            ]
        );
        // Any point inside [600..1320, 54..148) is excluded from every strip.
        let in_strips = |x: i32, y: i32| {
            strips
                .iter()
                .any(|&(sx, sy, sw, sh)| x >= sx && x < sx + sw && y >= sy && y < sy + sh)
        };
        assert!(!in_strips(600, 54));
        assert!(!in_strips(960, 100));
        assert!(!in_strips(1319, 147));
        // Points immediately outside the popup hit the backdrop strips.
        assert!(in_strips(599, 54));
        assert!(in_strips(600, 53));
        assert!(in_strips(1320, 54));
        assert!(in_strips(960, 148));
    }
}
