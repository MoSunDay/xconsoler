//! Wayland shell surface (`wlr-layer-shell` `Layer::Top` + `--mode window`
//! `xdg-shell` fallback), HiDPI scale handling, dynamic resize, and
//! [`SurfaceHooks`] lifecycle callbacks for standalone and `linuxrui` hosts.
//!
//! Uses `Layer::Top` (rather than `Layer::Overlay`) in `Overlay` mode so Wayland
//! IME candidate popups (`zwp_input_panel_v1` in Wayfire's `UNMANAGED` layer and
//! `zwp_input_popup_surface_v2` on wlroots) always render cleanly above the
//! launcher input box.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, SurfaceData};
use smithay_client_toolkit::globals::GlobalData;
use smithay_client_toolkit::reexports::protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
    zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
};
use smithay_client_toolkit::reexports::protocols::xdg::shell::client::{
    xdg_surface::XdgSurface, xdg_toplevel::XdgToplevel, xdg_wm_base::XdgWmBase,
};
use smithay_client_toolkit::reexports::protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::ZwlrLayerShellV1, zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
};
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
    LayerSurfaceData,
};
use smithay_client_toolkit::shell::xdg::window::{
    Window as XdgWindow, WindowData, WindowDecorations, WindowHandler,
};
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::raw::RawPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use wayland_client::globals::GlobalList;
use wayland_client::protocol::{wl_buffer, wl_callback, wl_region, wl_surface};
use wayland_client::{Dispatch, QueueHandle};
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1,
    ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
};

use xconsoler_cui::{rasterize_scene, CuiFontStack, CuiScene};

pub use crate::shm_swapchain::{compute_shm_layout, pick_free_slot, BufferSlot, ShmLayout};
use crate::shm_swapchain::{
    acquire_half_slot, clear_surface_blur, destroy_all_slots, sync_surface_blur,
};

/// Default logical top margin below a desktop top bar (e.g. `m0-panel` 36px + gap).
pub const DEFAULT_MARGIN_TOP: i32 = 56;
/// Default standalone Wayland layer namespace / XDG `app_id`.
pub const DEFAULT_APP_ID: &str = "xconsoler";

/// Surface presentation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SurfaceMode {
    /// `wlr-layer-shell` `Layer::Top`, top-centered, exclusive keyboard focus
    /// (sits below compositor IME candidate popups so IME never hides behind it).
    #[default]
    Overlay,
    /// Borderless `xdg-shell` toplevel fallback (`--mode window`).
    Window,
}

/// Static + runtime configuration for creating a [`PopupSurface`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceConfig {
    pub mode: SurfaceMode,
    pub app_id: String,
    pub title: String,
    pub margin_top: i32,
    pub initial_size: (u32, u32),
    pub max_size: (u32, u32),
    /// Request Wayland `ext_background_effect_v1` blur region when advertised.
    pub blur: bool,
}

/// Construct a default standalone [`SurfaceConfig`].
pub fn default_surface_config() -> SurfaceConfig {
    SurfaceConfig {
        mode: SurfaceMode::Overlay,
        app_id: DEFAULT_APP_ID.to_string(),
        title: "XConsoler".to_string(),
        margin_top: DEFAULT_MARGIN_TOP,
        initial_size: (720, 96),
        max_size: (1920, 1080),
        blur: false,
    }
}

/// Callback invoked when a surface is created or changes logical size / scale.
pub type SurfaceSizeCallback = Box<dyn FnMut(&wl_surface::WlSurface, (u32, u32), u32)>;
/// Callback invoked just before a popup surface is destroyed.
pub type SurfaceDestroyCallback = Box<dyn FnMut(&wl_surface::WlSurface)>;

/// Extension callbacks invoked on surface lifecycle transitions so hosts such
/// as `linuxrui`'s `m0-xconsoler` can attach custom blur/activation hooks.
#[derive(Default)]
pub struct SurfaceHooks {
    pub on_created: Option<SurfaceSizeCallback>,
    pub on_resized: Option<SurfaceSizeCallback>,
    pub on_destroy: Option<SurfaceDestroyCallback>,
}

/// Construct an empty no-op [`SurfaceHooks`].
pub fn noop_surface_hooks() -> SurfaceHooks {
    SurfaceHooks::default()
}

/// Role object backing the launcher surface.
pub enum ShellSurface {
    Layer(LayerSurface),
    Window(XdgWindow),
}

/// Outcome of attempting to rasterize and commit one [`CuiScene`] frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentOutcome {
    /// New frame rasterized and committed on `wl_surface`.
    Committed { slot: usize, physical_size: (u32, u32) },
    /// Both SHM slots are still held by the compositor; retry on next release.
    Busy,
}

/// Live Wayland popup surface + high-water-mark disjoint double-buffered
/// `wl_shm` pool + optional blur.
pub struct PopupSurface {
    pub surface: wl_surface::WlSurface,
    pub shell: ShellSurface,
    pub pool: Option<RawPool>,
    pub slot_capacity: usize,
    pub halves: [Option<BufferSlot>; 2],
    pub retired: Vec<(wl_buffer::WlBuffer, Arc<AtomicBool>)>,
    pub attached: usize,
    pub logical_size: (u32, u32),
    pub desired_size: (u32, u32),
    pub margin_top: i32,
    pub scale: u32,
    pub configured: bool,
    pub blur_enabled: bool,
    pub frame_cb_armed: bool,
    blur_mgr: Option<ExtBackgroundEffectManagerV1>,
    blur_surface: Option<ExtBackgroundEffectSurfaceV1>,
}

/// Create the launcher surface in `Overlay` or `Window` mode and invoke
/// `hooks.on_created`.
pub fn create_popup_surface<D>(
    globals: &GlobalList,
    compositor: &CompositorState,
    shm: &Shm,
    config: &SurfaceConfig,
    qh: &QueueHandle<D>,
    hooks: &mut SurfaceHooks,
) -> Result<(PopupSurface, Option<LayerShell>), String>
where
    D: CompositorHandler
        + LayerShellHandler
        + WindowHandler
        + ShmHandler
        + Dispatch<wl_surface::WlSurface, SurfaceData>
        + Dispatch<ZwlrLayerShellV1, GlobalData>
        + Dispatch<ZwlrLayerSurfaceV1, LayerSurfaceData>
        + Dispatch<XdgWmBase, GlobalData>
        + Dispatch<ZxdgDecorationManagerV1, GlobalData>
        + Dispatch<XdgSurface, WindowData>
        + Dispatch<XdgToplevel, WindowData>
        + Dispatch<ZxdgToplevelDecorationV1, WindowData>
        + Dispatch<wl_buffer::WlBuffer, Arc<AtomicBool>>
        + Dispatch<ExtBackgroundEffectManagerV1, ()>
        + Dispatch<ExtBackgroundEffectSurfaceV1, ()>
        + Dispatch<wl_region::WlRegion, ()>
        + 'static,
{
    create_popup_surface_with_layer(globals, compositor, shm, config, None, qh, hooks)
}

/// Same as [`create_popup_surface`], reusing an already-bound `LayerShell`
/// global so `runner` can create the backdrop on `Layer::Top` first.
pub(crate) fn create_popup_surface_with_layer<D>(
    globals: &GlobalList,
    compositor: &CompositorState,
    shm: &Shm,
    config: &SurfaceConfig,
    existing_layer_shell: Option<LayerShell>,
    qh: &QueueHandle<D>,
    hooks: &mut SurfaceHooks,
) -> Result<(PopupSurface, Option<LayerShell>), String>
where
    D: CompositorHandler
        + LayerShellHandler
        + WindowHandler
        + ShmHandler
        + Dispatch<wl_surface::WlSurface, SurfaceData>
        + Dispatch<ZwlrLayerShellV1, GlobalData>
        + Dispatch<ZwlrLayerSurfaceV1, LayerSurfaceData>
        + Dispatch<XdgWmBase, GlobalData>
        + Dispatch<ZxdgDecorationManagerV1, GlobalData>
        + Dispatch<XdgSurface, WindowData>
        + Dispatch<XdgToplevel, WindowData>
        + Dispatch<ZxdgToplevelDecorationV1, WindowData>
        + Dispatch<wl_buffer::WlBuffer, Arc<AtomicBool>>
        + Dispatch<ExtBackgroundEffectManagerV1, ()>
        + Dispatch<ExtBackgroundEffectSurfaceV1, ()>
        + Dispatch<wl_region::WlRegion, ()>
        + 'static,
{
    let w = config.initial_size.0.max(1);
    let h = config.initial_size.1.max(1);
    let created = compositor.create_surface(qh);
    let (shell, layer_shell) = match config.mode {
        SurfaceMode::Overlay => {
            let ls = match existing_layer_shell {
                Some(ls) => ls,
                None => LayerShell::bind(globals, qh)
                    .map_err(|e| format!("no zwlr_layer_shell_v1: {e}"))?,
            };
            let layer = ls.create_layer_surface(
                qh,
                created.clone(),
                Layer::Top,
                Some(config.app_id.as_str()),
                None,
            );
            layer.set_anchor(Anchor::TOP);
            layer.set_margin(config.margin_top, 0, 0, 0);
            layer.set_exclusive_zone(-1);
            layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
            layer.set_size(w, h);
            created.commit();
            (ShellSurface::Layer(layer), Some(ls))
        }
        SurfaceMode::Window => {
            let xdg = XdgShell::bind(globals, qh).map_err(|e| format!("no xdg_wm_base: {e}"))?;
            let win = xdg.create_window(created.clone(), WindowDecorations::ClientOnly, qh);
            win.set_title(&config.title);
            win.set_app_id(&config.app_id);
            win.set_min_size(Some((w, h)));
            win.set_max_size(Some((w, h)));
            win.commit();
            (ShellSurface::Window(win), None)
        }
    };
    let surface = match &shell {
        ShellSurface::Layer(l) => l.wl_surface().clone(),
        ShellSurface::Window(win) => win.wl_surface().clone(),
    };
    let _ = shm;
    let blur_mgr = globals
        .bind::<ExtBackgroundEffectManagerV1, D, ()>(qh, 1..=1, ())
        .ok();

    let mut popup = PopupSurface {
        surface,
        shell,
        pool: None,
        slot_capacity: 0,
        halves: [None, None],
        retired: Vec::new(),
        attached: usize::MAX,
        logical_size: (w, h),
        desired_size: (w, h),
        margin_top: config.margin_top,
        scale: 1,
        configured: false,
        blur_enabled: config.blur,
        frame_cb_armed: false,
        blur_mgr,
        blur_surface: None,
    };
    sync_surface_blur(
        popup.blur_enabled,
        popup.blur_mgr.as_ref(),
        &mut popup.blur_surface,
        compositor,
        &popup.surface,
        popup.logical_size,
        qh,
    );
    if let Some(cb) = hooks.on_created.as_mut() {
        cb(&popup.surface, popup.logical_size, popup.scale);
    }
    Ok((popup, layer_shell))
}

/// Record a compositor configure event (`w == 0` / `h == 0` keeps current axis).
/// In `Overlay` mode after initial configure, ignores delayed stale configures
/// that do not match the latest requested `desired_size` so rapid typing never
/// ping-pongs geometry.
pub fn apply_configure(
    popup: &mut PopupSurface,
    new_w: u32,
    new_h: u32,
    hooks: &mut SurfaceHooks,
) -> bool {
    let was_configured = popup.configured;
    popup.configured = true;
    let w = if new_w == 0 { popup.logical_size.0 } else { new_w };
    let h = if new_h == 0 { popup.logical_size.1 } else { new_h };
    if was_configured
        && matches!(popup.shell, ShellSurface::Layer(_))
        && (w, h) != popup.desired_size
    {
        return false;
    }
    if (w, h) != popup.logical_size {
        popup.logical_size = (w, h);
        if let Some(cb) = hooks.on_resized.as_mut() {
            cb(&popup.surface, popup.logical_size, popup.scale);
        }
        return true;
    }
    false
}

/// Update integer HiDPI buffer scale (`1..=4`).
pub fn apply_scale(popup: &mut PopupSurface, new_factor: i32, hooks: &mut SurfaceHooks) -> bool {
    let s = (new_factor.max(1) as u32).min(4);
    if s != popup.scale {
        popup.scale = s;
        if let Some(cb) = hooks.on_resized.as_mut() {
            cb(&popup.surface, popup.logical_size, popup.scale);
        }
        return true;
    }
    false
}

/// Dynamically resize the surface to match a new logical `(w, h)` without
/// tearing down the surface or reallocating the SHM pool.
pub fn resize_logical<D>(
    popup: &mut PopupSurface,
    compositor: &CompositorState,
    new_w: u32,
    new_h: u32,
    qh: &QueueHandle<D>,
    hooks: &mut SurfaceHooks,
) -> bool
where
    D: Dispatch<ExtBackgroundEffectSurfaceV1, ()> + Dispatch<wl_region::WlRegion, ()> + 'static,
{
    let target = (new_w.max(1), new_h.max(1));
    popup.desired_size = target;
    if target == popup.logical_size {
        return false;
    }
    popup.logical_size = target;
    match &popup.shell {
        ShellSurface::Layer(l) => l.set_size(target.0, target.1),
        ShellSurface::Window(win) => {
            win.set_min_size(Some(target));
            win.set_max_size(Some(target));
        }
    }
    sync_surface_blur(
        popup.blur_enabled,
        popup.blur_mgr.as_ref(),
        &mut popup.blur_surface,
        compositor,
        &popup.surface,
        popup.logical_size,
        qh,
    );
    if let Some(cb) = hooks.on_resized.as_mut() {
        cb(&popup.surface, popup.logical_size, popup.scale);
    }
    true
}

/// Toggle `ext_background_effect_v1` blur on the live surface (e.g. hot-reload).
pub fn set_blur_enabled<D>(
    popup: &mut PopupSurface,
    compositor: &CompositorState,
    enabled: bool,
    qh: &QueueHandle<D>,
) where
    D: Dispatch<ExtBackgroundEffectSurfaceV1, ()> + Dispatch<wl_region::WlRegion, ()> + 'static,
{
    popup.blur_enabled = enabled;
    sync_surface_blur(
        popup.blur_enabled,
        popup.blur_mgr.as_ref(),
        &mut popup.blur_surface,
        compositor,
        &popup.surface,
        popup.logical_size,
        qh,
    );
}

/// Rasterize `scene` into a free double-buffered `wl_shm` slot and commit it.
///
/// When `request_frame` is true, requests a `wl_surface::frame` vsync callback
/// strictly after a free SHM slot is acquired (never on `PresentOutcome::Busy`).
#[allow(clippy::too_many_arguments)]
pub fn present_scene<D>(
    popup: &mut PopupSurface,
    compositor: &CompositorState,
    shm: &Shm,
    scene: &CuiScene,
    fonts: &CuiFontStack,
    request_frame: bool,
    qh: &QueueHandle<D>,
    hooks: &mut SurfaceHooks,
) -> Result<PresentOutcome, String>
where
    D: Dispatch<wl_buffer::WlBuffer, Arc<AtomicBool>>
        + Dispatch<wl_callback::WlCallback, wl_surface::WlSurface>
        + Dispatch<ExtBackgroundEffectSurfaceV1, ()>
        + Dispatch<wl_region::WlRegion, ()>
        + 'static,
{
    resize_logical(popup, compositor, scene.logical_w, scene.logical_h, qh, hooks);
    let layout = compute_shm_layout(popup.logical_size.0, popup.logical_size.1, popup.scale);
    let Some(idx) = acquire_half_slot(
        &mut popup.pool,
        &mut popup.slot_capacity,
        &mut popup.halves,
        &mut popup.retired,
        &mut popup.attached,
        layout,
        popup.scale,
        shm,
        qh,
    )?
    else {
        return Ok(PresentOutcome::Busy);
    };

    let slot = popup.halves[idx].as_ref().expect("acquired half populated");
    let (offset, byte_len) = (slot.offset, slot.byte_len);
    let mmap = popup.pool.as_mut().expect("pool initialized").mmap();
    rasterize_scene(scene, fonts, popup.scale, &mut mmap[offset..offset + byte_len]);

    slot.free.store(false, Ordering::SeqCst);
    popup.surface.set_buffer_scale(popup.scale as i32);
    popup.surface.attach(Some(&slot.buffer), 0, 0);
    popup
        .surface
        .damage_buffer(0, 0, layout.physical_w as i32, layout.physical_h as i32);
    if request_frame && !popup.frame_cb_armed {
        popup.surface.frame(qh, popup.surface.clone());
        popup.frame_cb_armed = true;
    }
    popup.surface.commit();
    popup.attached = idx;
    Ok(PresentOutcome::Committed {
        slot: idx,
        physical_size: (layout.physical_w, layout.physical_h),
    })
}

/// Cleanly detach buffers, release blur effect, and invoke `hooks.on_destroy`.
pub fn destroy_popup_surface(popup: &mut PopupSurface, hooks: &mut SurfaceHooks) {
    if let Some(cb) = hooks.on_destroy.as_mut() {
        cb(&popup.surface);
    }
    popup.frame_cb_armed = false;
    clear_surface_blur(&mut popup.blur_surface);
    destroy_all_slots(&mut popup.halves, &mut popup.retired, &mut popup.attached);
    popup.surface.attach(None, 0, 0);
    popup.surface.commit();
}
