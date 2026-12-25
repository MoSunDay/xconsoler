//! Cross-platform `winit` + `softbuffer` event-loop runner (`run_desktop`)
//! presenting `xconsoler-cui`'s self-drawn pure-CUI scenes with zero system
//! UI widgets on macOS (Cocoa `NSWindow` + `NSTextInputClient` IME + Retina)
//! and Linux desktop fallback.

use std::num::NonZeroU32;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;

use softbuffer::Surface;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event_loop::{ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::ModifiersState;
use winit::window::Window;

use xconsoler_core::alias::AliasDef;
use xconsoler_core::app as core_app;
use xconsoler_core::hooks::{self, AppCandidateMeta, PlatformHooks};
use xconsoler_core::ipc::{self, IpcRequest, Owner};
use xconsoler_core::platform::{self, Platform};
use xconsoler_core::run_resolve;
use xconsoler_core::settings;
use xconsoler_core::state::{self, App, Mode};
use xconsoler_core::storage::{self, HistoryEntry, Store};
use xconsoler_cui::{
    build_scene, default_view_state, diff_scene_damage, empty_scene, kanagawa_wave,
    load_system_fonts, measure_window_size, rasterize_scene, rasterize_scene_regions, CuiFontStack,
    CuiScene, CuiTheme, CuiViewState, Rect,
};

use crate::blit::{blit_argb8888_2d_to_rgb32, blit_argb8888_rect_to_rgb32};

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
    pub executed_input: String,
    pub recorded_history: Option<HistoryEntry>,
    pub full_store: Option<Store>,
    pub full_aliases: Option<Vec<AliasDef>>,
    pub status: Option<(bool, String)>,
    pub clear_input: bool,
    pub quit: bool,
}

pub(crate) enum DesktopEvent {
    Ipc(IpcRequest),
    Exec(Box<ExecDone>),
    AppsLoaded(Vec<AppCandidateMeta>),
    PasteReady(String),
}

pub(crate) struct HostState {
    pub cfg: DesktopConfig,
    pub proxy: EventLoopProxy<DesktopEvent>,
    pub app: App,
    pub view: CuiViewState,
    pub scene: CuiScene,
    pub fonts: Option<CuiFontStack>,
    pub font_loader: Option<std::thread::JoinHandle<CuiFontStack>>,
    // Keep `surface` declared before `window` so it drops first.
    pub surface: Option<Surface<Arc<Window>, Arc<Window>>>,
    pub window: Option<Arc<Window>>,
    pub scratch_argb: Vec<u8>,
    pub cur_damage: Vec<Rect>,
    pub prev_damage: Vec<Rect>,
    pub prev2_damage: Vec<Rect>,
    pub sb_damage_scratch: Vec<softbuffer::Rect>,
    pub pending_full_blit: bool,
    pub frames_since_full: u32,
    pub has_rendered: bool,
    pub prev_scale_int: u32,
    pub last_surface_size: (u32, u32),
    pub last_window_physical: (u32, u32),
    pub last_requested_logical: (u32, u32),
    pub prewarmed_fonts: bool,
    pub last_ime_rect: Option<Rect>,
    pub modifiers: ModifiersState,
    pub cursor_logical: (f32, f32),
    pub scale: f64,
    pub had_focus: bool,
    pub ime_committed_on_disable: bool,
    pub exec_in_flight: bool,
    pub paste_in_flight: bool,
    pub dirty: bool,
    pub quit_code: Option<i32>,
    pub _ipc_owner: Option<Owner>,
}

#[repr(C)]
struct PollFd {
    fd: std::os::raw::c_int,
    events: i16,
    revents: i16,
}

const POLLIN: i16 = 0x0001;
const POLLERR: i16 = 0x0008;
const POLLHUP: i16 = 0x0010;
const POLLNVAL: i16 = 0x0020;

#[cfg(target_os = "macos")]
type NfdsT = std::os::raw::c_uint;
#[cfg(not(target_os = "macos"))]
type NfdsT = std::os::raw::c_ulong;

extern "C" {
    fn poll(fds: *mut PollFd, nfds: NfdsT, timeout: std::os::raw::c_int) -> std::os::raw::c_int;
}

/// Spawn a zero-polling background listener thread that forwards peer `xc-ipc-1`
/// socket requests into the `winit` event loop and terminates cleanly when the
/// returned shutdown wake pipe is dropped.
fn spawn_ipc_listener(owner: &Owner, proxy: EventLoopProxy<DesktopEvent>) -> Option<UnixStream> {
    let listener = owner.listener.try_clone().ok()?;
    let (wake_rx, wake_tx) = UnixStream::pair().ok()?;
    let _ = listener.set_nonblocking(true);
    let _ = wake_rx.set_nonblocking(true);
    std::thread::spawn(move || {
        let mut fds = [
            PollFd {
                fd: listener.as_raw_fd(),
                events: POLLIN,
                revents: 0,
            },
            PollFd {
                fd: wake_rx.as_raw_fd(),
                events: POLLIN,
                revents: 0,
            },
        ];
        loop {
            fds[0].revents = 0;
            fds[1].revents = 0;
            // SAFETY: valid open file descriptors inside `fds` array of length 2.
            let rc = unsafe { poll(fds.as_mut_ptr(), 2, -1) };
            if rc < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if fds[1].revents != 0 || (fds[0].revents & (POLLERR | POLLHUP | POLLNVAL)) != 0 {
                break;
            }
            if (fds[0].revents & POLLIN) != 0 {
                loop {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            if let Ok(req) = ipc::read_request(&mut stream) {
                                if proxy.send_event(DesktopEvent::Ipc(req)).is_err() {
                                    return;
                                }
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(_) => return,
                    }
                }
            }
        }
    });
    Some(wake_tx)
}

pub(crate) fn spawn_async_execute(st: &mut HostState, execute_selected: bool) {
    if !execute_selected && st.app.input.trim().starts_with('/') {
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
    let resolved = if execute_selected {
        run_resolve::resolve_selected_candidate(&st.app, st.cfg.platform)
    } else {
        run_resolve::resolve_execution(&st.app, st.cfg.platform)
    };
    let store = st.app.store.clone();
    let platform = st.cfg.platform;
    let store_path = st.cfg.store_path.clone();
    let hooks = st.cfg.hooks.clone();
    let proxy = st.proxy.clone();
    let fallback_input = resolved.executed_input.clone();

    let spawn_res = std::thread::Builder::new()
        .name("xc-exec".to_string())
        .spawn(move || {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_resolve::execute_resolved(
                    resolved,
                    store,
                    platform,
                    &store_path,
                    &hooks,
                    None,
                )
            }));
            let done = match res {
                Ok(out) => ExecDone {
                    executed_input: out.executed_input,
                    recorded_history: out.recorded_history,
                    full_store: None,
                    full_aliases: None,
                    status: out.status,
                    clear_input: out.clear_input,
                    quit: out.quit,
                },
                Err(_) => ExecDone {
                    executed_input: fallback_input,
                    recorded_history: None,
                    full_store: None,
                    full_aliases: None,
                    status: Some((false, "execution worker panicked".to_string())),
                    clear_input: false,
                    quit: false,
                },
            };
            let _ = proxy.send_event(DesktopEvent::Exec(Box::new(done)));
        });
    match spawn_res {
        Ok(_) => {
            st.exec_in_flight = true;
            st.app.status = Some((true, "running…".to_string()));
            st.dirty = true;
        }
        Err(e) => {
            st.app.status = Some((false, format!("failed to spawn worker: {e}")));
            st.dirty = true;
        }
    }
}

fn scale_rect(r: Rect, scale: u32) -> Rect {
    let s = scale as i32;
    Rect {
        x: r.x.saturating_mul(s),
        y: r.y.saturating_mul(s),
        w: r.w.saturating_mul(scale),
        h: r.h.saturating_mul(scale),
    }
}

fn fill_softbuffer_damage(
    out: &mut Vec<softbuffer::Rect>,
    rects: &[Rect],
    max_w: u32,
    max_h: u32,
) {
    out.clear();
    let mw = max_w as i32;
    let mh = max_h as i32;
    for &r in rects {
        let x0 = r.x.clamp(0, mw);
        let y0 = r.y.clamp(0, mh);
        let x1 = r.x.saturating_add(r.w as i32).clamp(0, mw);
        let y1 = r.y.saturating_add(r.h as i32).clamp(0, mh);
        if let (Some(w), Some(h)) = (
            NonZeroU32::new((x1 - x0) as u32),
            NonZeroU32::new((y1 - y0) as u32),
        ) {
            out.push(softbuffer::Rect {
                x: x0 as u32,
                y: y0 as u32,
                width: w,
                height: h,
            });
        }
    }
}

pub(crate) fn ensure_fonts_loaded(st: &mut HostState) -> &CuiFontStack {
    if st.fonts.is_none() {
        let loaded = st
            .font_loader
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_else(load_system_fonts);
        st.fonts = Some(loaded);
    }
    st.fonts.as_ref().expect("fonts loaded")
}

pub(crate) fn sync_window_geometry_and_paint(st: &mut HostState) {
    if st.quit_code.is_some() {
        return;
    }
    let _ = ensure_fonts_loaded(st);
    let fonts = st.fonts.as_ref().expect("fonts loaded");
    let scale_int = (st.scale.round() as u32).clamp(1, 4);
    let mut pw = st.scene.logical_w.saturating_mul(scale_int);
    let mut ph = st.scene.logical_h.saturating_mul(scale_int);
    let was_dirty = st.dirty || st.scratch_argb.is_empty() || st.prev_scale_int != scale_int;

    if was_dirty {
        let next_scene = build_scene(&st.app, &st.view, fonts, &st.cfg.theme);
        let (lw, lh) = (next_scene.logical_w, next_scene.logical_h);
        pw = lw.saturating_mul(scale_int);
        ph = lh.saturating_mul(scale_int);
        if let Some(win) = st.window.as_ref() {
            if st.last_requested_logical != (lw, lh) || st.prev_scale_int != scale_int {
                st.last_requested_logical = (lw, lh);
                let _ = win.request_inner_size(PhysicalSize::new(pw, ph));
            }
            if st.last_ime_rect != next_scene.caret_rect {
                st.last_ime_rect = next_scene.caret_rect;
                if let Some(cr) = next_scene.caret_rect {
                    let s = scale_int as i32;
                    win.set_ime_cursor_area(
                        PhysicalPosition::new(cr.x.saturating_mul(s), cr.y.saturating_mul(s)),
                        PhysicalSize::new(
                            cr.w.max(2).saturating_mul(scale_int),
                            cr.h.max(16).saturating_mul(scale_int),
                        ),
                    );
                }
            }
        }
        let needed = (pw as usize) * (ph as usize) * 4;
        let same_buf = st.scratch_argb.len() == needed && st.prev_scale_int == scale_int;
        if !same_buf {
            st.scratch_argb.resize(needed, 0);
            st.has_rendered = false;
        }
        let incremental = (same_buf && st.has_rendered)
            .then(|| diff_scene_damage(&st.scene, &next_scene))
            .flatten();
        if let Some(regions) = incremental {
            if !regions.is_empty() {
                rasterize_scene_regions(
                    &next_scene,
                    fonts,
                    scale_int,
                    &mut st.scratch_argb,
                    &regions,
                );
                for &r in &regions {
                    st.cur_damage.push(scale_rect(r, scale_int));
                }
            }
        } else {
            rasterize_scene(&next_scene, fonts, scale_int, &mut st.scratch_argb);
            st.pending_full_blit = true;
            st.cur_damage.clear();
        }
        st.has_rendered = true;
        st.prev_scale_int = scale_int;
        st.scene = next_scene;
        st.dirty = false;
    }

    let Some(surface) = st.surface.as_mut() else {
        return;
    };
    let (surf_w, surf_h) = st
        .window
        .as_ref()
        .map(|w| {
            let sz = w.inner_size();
            if sz.width > 0 && sz.height > 0 {
                (sz.width, sz.height)
            } else {
                (pw, ph)
            }
        })
        .unwrap_or((pw, ph));
    let (Some(nw), Some(nh)) = (NonZeroU32::new(surf_w), NonZeroU32::new(surf_h)) else {
        return;
    };
    let mut resized = false;
    if st.last_surface_size != (surf_w, surf_h) {
        if surface.resize(nw, nh).is_err() {
            st.pending_full_blit = true;
            st.dirty = true;
            return;
        }
        st.last_surface_size = (surf_w, surf_h);
        resized = true;
    }

    let bg = st.cfg.theme.palette.surface;
    let need_full = resized || st.pending_full_blit;
    if was_dirty && !need_full && st.cur_damage.is_empty() {
        return;
    }

    let os_expose = !was_dirty && st.cur_damage.is_empty();
    let Ok(mut buf) = surface.buffer_mut() else {
        st.pending_full_blit = true;
        st.dirty = true;
        return;
    };
    {
        let age = buf.age();
        let can_age1 = !need_full && !os_expose && age == 1 && st.frames_since_full >= 1;
        let can_age2 = !need_full && !os_expose && age == 2 && st.frames_since_full >= 2;
        let can_age3 = !need_full && !os_expose && age == 3 && st.frames_since_full >= 3;
        if can_age1 || can_age2 || can_age3 {
            if can_age3 {
                for &r in &st.prev2_damage {
                    if !st.cur_damage.contains(&r) && !st.prev_damage.contains(&r) {
                        blit_argb8888_rect_to_rgb32(
                            &st.scratch_argb,
                            pw,
                            ph,
                            &mut buf,
                            surf_w,
                            surf_h,
                            r,
                            bg,
                        );
                    }
                }
            }
            if can_age2 || can_age3 {
                for &r in &st.prev_damage {
                    if !st.cur_damage.contains(&r) {
                        blit_argb8888_rect_to_rgb32(
                            &st.scratch_argb,
                            pw,
                            ph,
                            &mut buf,
                            surf_w,
                            surf_h,
                            r,
                            bg,
                        );
                    }
                }
            }
            for &r in &st.cur_damage {
                blit_argb8888_rect_to_rgb32(
                    &st.scratch_argb,
                    pw,
                    ph,
                    &mut buf,
                    surf_w,
                    surf_h,
                    r,
                    bg,
                );
            }
            fill_softbuffer_damage(&mut st.sb_damage_scratch, &st.cur_damage, surf_w, surf_h);
            let _ = buf.present_with_damage(&st.sb_damage_scratch);
            st.frames_since_full = st.frames_since_full.saturating_add(1);
            std::mem::swap(&mut st.prev2_damage, &mut st.prev_damage);
            std::mem::swap(&mut st.prev_damage, &mut st.cur_damage);
            st.cur_damage.clear();
        } else {
            blit_argb8888_2d_to_rgb32(&st.scratch_argb, pw, ph, &mut buf, surf_w, surf_h, bg);
            let _ = buf.present();
            st.pending_full_blit = false;
            if need_full {
                st.frames_since_full = 1;
                st.prev2_damage.clear();
                st.prev_damage.clear();
                st.cur_damage.clear();
            } else {
                // Full blit primed a swapchain back-buffer (or handled OS expose);
                // advance counter so `age == 2`/`age == 3` engages on subsequent frames.
                st.frames_since_full = st.frames_since_full.saturating_add(1);
                if !st.cur_damage.is_empty() {
                    std::mem::swap(&mut st.prev2_damage, &mut st.prev_damage);
                    std::mem::swap(&mut st.prev_damage, &mut st.cur_damage);
                    st.cur_damage.clear();
                }
            }
        }
        st.last_window_physical = (surf_w, surf_h);
        if !st.prewarmed_fonts {
            st.prewarmed_fonts = true;
            if let Some(f) = st.fonts.as_ref() {
                f.prewarm_fallbacks();
            }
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
    let provided_fonts = cfg.fonts.take();
    let font_loader = provided_fonts
        .is_none()
        .then(|| std::thread::spawn(load_system_fonts));

    let store = storage::load(&cfg.store_path);
    let mut app = state::new(store, true);
    if cfg.initial_settings {
        app.mode = Mode::Settings(Box::new(settings::new_for(cfg.platform)));
    }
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
    let _ipc_wake = ipc_owner
        .as_ref()
        .and_then(|owner| spawn_ipc_listener(owner, proxy.clone()));

    let mut host = HostState {
        cfg,
        proxy,
        app,
        view,
        scene: empty_scene(initial.0, initial.1),
        fonts: provided_fonts,
        font_loader,
        surface: None,
        window: None,
        scratch_argb: Vec::new(),
        cur_damage: Vec::new(),
        prev_damage: Vec::new(),
        prev2_damage: Vec::new(),
        sb_damage_scratch: Vec::with_capacity(8),
        pending_full_blit: true,
        frames_since_full: 0,
        has_rendered: false,
        prev_scale_int: 0,
        last_surface_size: (0, 0),
        last_window_physical: (0, 0),
        last_requested_logical: initial,
        prewarmed_fonts: false,
        last_ime_rect: None,
        modifiers: ModifiersState::empty(),
        cursor_logical: (0.0, 0.0),
        scale: 1.0,
        had_focus: false,
        ime_committed_on_disable: false,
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
