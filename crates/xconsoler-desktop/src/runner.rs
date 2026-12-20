//! Cross-platform `winit` + `softbuffer` event-loop runner (`run_desktop`)
//! presenting `xconsoler-cui`'s self-drawn pure-CUI scenes with zero system
//! UI widgets on macOS (Cocoa `NSWindow` + `NSTextInputClient` IME + Retina)
//! and Linux desktop fallback.

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;

use softbuffer::Surface;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition};
use winit::event_loop::{ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::ModifiersState;
use winit::window::Window;

use xconsoler_core::alias::AliasDef;
use xconsoler_core::app as core_app;
use xconsoler_core::hooks::{self, AppCandidateMeta, PlatformHooks};
use xconsoler_core::ipc::{self, IpcRequest, Owner};
use xconsoler_core::platform::{self, Platform};
use xconsoler_core::run;
use xconsoler_core::settings;
use xconsoler_core::state::{self, App, Mode};
use xconsoler_core::storage::{self, Store};
use xconsoler_cui::{
    build_scene, default_view_state, empty_scene, kanagawa_wave, load_system_fonts,
    measure_window_size, rasterize_scene, CuiFontStack, CuiScene, CuiTheme, CuiViewState, Rect,
};

use crate::blit::blit_argb8888_to_rgb32;

/// Startup configuration for [`run_desktop`], mirroring `xconsoler_wayland::RuntimeConfig`.
pub struct DesktopConfig {
    pub title: String,
    pub overlay_mode: bool,
    pub top_margin_px: i32,
    pub max_size: (u32, u32),
    pub theme: CuiTheme,
    pub fonts: Option<CuiFontStack>,
    pub platform: Platform,
    pub store_path: PathBuf,
    pub hooks: PlatformHooks,
    pub singleton_owner: Option<Owner>,
    pub close_on_focus_loss: bool,
    pub initial_settings: bool,
}

/// Construct a default [`DesktopConfig`] using `kanagawa_wave` and current OS platform.
pub fn default_desktop_config(store_path: PathBuf) -> DesktopConfig {
    let plat = platform::current();
    DesktopConfig {
        title: "xconsoler".to_string(),
        overlay_mode: true,
        top_margin_px: 88,
        max_size: (760, 520),
        theme: kanagawa_wave(),
        fonts: None,
        platform: plat,
        store_path,
        hooks: hooks::standalone_hooks(plat),
        singleton_owner: None,
        close_on_focus_loss: false,
        initial_settings: false,
    }
}

pub(crate) struct ExecDone {
    pub store: Store,
    pub aliases: Vec<AliasDef>,
    pub status: Option<(bool, String)>,
    pub clear_input: bool,
    pub quit: bool,
}

pub(crate) enum DesktopEvent {
    Ipc(IpcRequest),
    Exec(ExecDone),
    AppsLoaded(Vec<AppCandidateMeta>),
    PasteReady(String),
}

pub(crate) struct HostState {
    pub cfg: DesktopConfig,
    pub proxy: EventLoopProxy<DesktopEvent>,
    pub app: App,
    pub view: CuiViewState,
    pub scene: CuiScene,
    pub fonts: CuiFontStack,
    // Keep `surface` declared before `window` so it drops first.
    pub surface: Option<Surface<Arc<Window>, Arc<Window>>>,
    pub window: Option<Arc<Window>>,
    pub scratch_argb: Vec<u8>,
    pub last_surface_size: (u32, u32),
    pub last_window_physical: (u32, u32),
    pub last_requested_logical: (u32, u32),
    pub prewarmed_fonts: bool,
    pub last_ime_rect: Option<Rect>,
    pub modifiers: ModifiersState,
    pub cursor_logical: (f32, f32),
    pub scale: f64,
    pub had_focus: bool,
    pub exec_in_flight: bool,
    pub paste_in_flight: bool,
    pub dirty: bool,
    pub quit_code: Option<i32>,
    pub _ipc_owner: Option<Owner>,
}

/// Spawn a zero-polling background listener thread that forwards peer `xc-ipc-1`
/// socket requests directly into the `winit` event loop via `EventLoopProxy`.
fn spawn_ipc_listener(owner: &Owner, proxy: EventLoopProxy<DesktopEvent>) {
    let Ok(listener) = owner.listener.try_clone() else {
        return;
    };
    let _ = listener.set_nonblocking(false);
    std::thread::spawn(move || {
        for incoming in listener.incoming() {
            match incoming {
                Ok(mut stream) => {
                    if let Ok(req) = ipc::read_request(&mut stream) {
                        if proxy.send_event(DesktopEvent::Ipc(req)).is_err() {
                            break;
                        }
                    }
                }
                Err(_) => break,
            }
        }
    });
}

pub(crate) fn spawn_async_execute(st: &mut HostState) {
    if st.app.input.trim().starts_with('/') {
        core_app::apply_with_hooks(
            &mut st.app,
            xconsoler_core::action::Action::Execute,
            st.cfg.platform,
            &st.cfg.store_path,
            &st.cfg.hooks,
            None,
        );
        st.view.scroll_offset = 0;
        st.dirty = true;
        return;
    }
    if st.exec_in_flight {
        return;
    }
    st.exec_in_flight = true;
    st.app.status = Some((true, "running…".to_string()));
    st.dirty = true;

    let mut snap = state::new(st.app.store.clone(), st.app.summon);
    snap.aliases = st.app.aliases.clone();
    snap.input = st.app.input.clone();
    snap.caret = st.app.caret;
    snap.cursor = st.app.cursor;
    snap.apps = st.app.apps.clone();
    let platform = st.cfg.platform;
    let store_path = st.cfg.store_path.clone();
    let hooks = st.cfg.hooks.clone();
    let proxy = st.proxy.clone();

    std::thread::spawn(move || {
        run::execute_with_hooks(&mut snap, platform, &store_path, &hooks, None);
        let _ = proxy.send_event(DesktopEvent::Exec(ExecDone {
            store: snap.store,
            aliases: snap.aliases,
            status: snap.status,
            clear_input: snap.input.is_empty(),
            quit: snap.quit,
        }));
    });
}

pub(crate) fn sync_window_geometry_and_paint(st: &mut HostState) {
    if st.quit_code.is_some() {
        return;
    }
    let scale_int = (st.scale.round() as u32).clamp(1, 4);
    let mut pw = st.scene.logical_w.saturating_mul(scale_int);
    let mut ph = st.scene.logical_h.saturating_mul(scale_int);

    if st.dirty || st.scratch_argb.is_empty() {
        st.scene = build_scene(&st.app, &st.view, &st.fonts, &st.cfg.theme);
        let (lw, lh) = (st.scene.logical_w, st.scene.logical_h);
        if let Some(win) = st.window.as_ref() {
            if st.last_requested_logical != (lw, lh) {
                st.last_requested_logical = (lw, lh);
                let _ = win.request_inner_size(LogicalSize::new(lw, lh));
            }
            if st.last_ime_rect != st.scene.caret_rect {
                st.last_ime_rect = st.scene.caret_rect;
                if let Some(cr) = st.scene.caret_rect {
                    win.set_ime_cursor_area(
                        LogicalPosition::new(cr.x, cr.y),
                        LogicalSize::new(cr.w.max(2), cr.h.max(16)),
                    );
                }
            }
        }
        pw = lw.saturating_mul(scale_int);
        ph = lh.saturating_mul(scale_int);
        let needed = (pw as usize) * (ph as usize) * 4;
        if st.scratch_argb.len() != needed {
            st.scratch_argb.resize(needed, 0);
        }
        rasterize_scene(&st.scene, &st.fonts, scale_int, &mut st.scratch_argb);
        st.dirty = false;
    }

    let Some(surface) = st.surface.as_mut() else {
        return;
    };
    let (Some(nw), Some(nh)) = (NonZeroU32::new(pw), NonZeroU32::new(ph)) else {
        return;
    };
    if st.last_surface_size != (pw, ph) {
        if surface.resize(nw, nh).is_err() {
            return;
        }
        st.last_surface_size = (pw, ph);
    }
    if let Ok(mut buf) = surface.buffer_mut() {
        blit_argb8888_to_rgb32(&st.scratch_argb, &mut buf, st.cfg.theme.palette.surface);
        let _ = buf.present();
        if let Some(win) = st.window.as_ref() {
            let sz = win.inner_size();
            st.last_window_physical = (sz.width, sz.height);
        }
        if !st.prewarmed_fonts {
            st.prewarmed_fonts = true;
            st.fonts.prewarm_fallbacks();
        }
    }
}

pub(crate) fn request_redraw_if_dirty(st: &HostState) {
    if st.dirty {
        if let Some(win) = st.window.as_ref() {
            win.request_redraw();
        }
    }
}

pub(crate) fn position_top_centered(win: &Window, logical_w: u32, top_margin_px: i32, scale: f64) {
    if let Some(mon) = win.current_monitor().or_else(|| win.primary_monitor()) {
        let pos = mon.position();
        let size = mon.size();
        let phys_w = (f64::from(logical_w) * scale).round() as i32;
        let phys_margin = (f64::from(top_margin_px) * scale).round() as i32;
        let x = pos.x + ((size.width as i32) - phys_w).max(0) / 2;
        let y = pos.y + phys_margin;
        win.set_outer_position(PhysicalPosition::new(x, y));
    }
}

fn build_event_loop(overlay_mode: bool) -> Result<EventLoop<DesktopEvent>, String> {
    let mut builder = EventLoop::<DesktopEvent>::with_user_event();
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        if overlay_mode {
            builder.with_activation_policy(ActivationPolicy::Accessory);
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = overlay_mode;
    builder
        .build()
        .map_err(|e| format!("desktop event loop init: {e}"))
}

/// Open the cross-platform self-drawn pure-CUI window and run until dismissal.
pub fn run_desktop(mut cfg: DesktopConfig) -> Result<i32, String> {
    let store = storage::load(&cfg.store_path);
    let mut app = state::new(store, true);
    if cfg.initial_settings {
        app.mode = Mode::Settings(Box::new(settings::new_for(cfg.platform)));
    }
    let fonts = cfg.fonts.take().unwrap_or_else(load_system_fonts);
    let view = default_view_state(cfg.max_size.0, cfg.max_size.1);
    let initial = measure_window_size(
        &app,
        &view.ime,
        view.logical_max_w,
        view.logical_max_h,
        &cfg.theme,
    );

    let event_loop = build_event_loop(cfg.overlay_mode)?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();

    // Offload application directory scanning so frame 1 paints immediately.
    let list_apps = cfg.hooks.list_apps.clone();
    let apps_proxy = proxy.clone();
    std::thread::spawn(move || {
        let apps = list_apps();
        let _ = apps_proxy.send_event(DesktopEvent::AppsLoaded(apps));
    });

    let ipc_owner = cfg.singleton_owner.take();
    if let Some(owner) = ipc_owner.as_ref() {
        spawn_ipc_listener(owner, proxy.clone());
    }

    let mut host = HostState {
        cfg,
        proxy,
        app,
        view,
        scene: empty_scene(initial.0, initial.1),
        fonts,
        surface: None,
        window: None,
        scratch_argb: Vec::new(),
        last_surface_size: (0, 0),
        last_window_physical: (0, 0),
        last_requested_logical: initial,
        prewarmed_fonts: false,
        last_ime_rect: None,
        modifiers: ModifiersState::empty(),
        cursor_logical: (0.0, 0.0),
        scale: 1.0,
        had_focus: false,
        exec_in_flight: false,
        paste_in_flight: false,
        dirty: true,
        quit_code: None,
        _ipc_owner: ipc_owner,
    };

    event_loop
        .run_app(&mut host)
        .map_err(|e| format!("desktop event loop error: {e}"))?;
    Ok(host.quit_code.unwrap_or(0))
}
