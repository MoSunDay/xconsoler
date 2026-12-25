//! Cross-platform `winit` + `softbuffer` floating Siri Liquid Glass voice
//! overlay runner for macOS (and non-Wayland desktop fallback).

use std::num::NonZeroU32;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use softbuffer::Surface;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
use winit::window::{Window, WindowAttributes, WindowId, WindowLevel};

use xconsoler_cui::voice::{
    build_opencoder_card_model, hit_test_voice_chip, new_voice_anim_state,
    new_voice_render_cache, render_voice_card_cached, step_voice_anim, unpack_audio_energy,
    OpencoderViewData, VoiceAnimState, VoiceCardModel, VoiceChipAction, VoiceFrameInput,
    VoiceRenderCache, VoiceThemeMode,
};
use xconsoler_cui::{load_system_fonts, CuiFontStack, Rect, Rgba};
use xconsoler_voice::config::load as voice_cfg;
use xconsoler_voice::ipc::{self, VoiceIpcCommand, VoiceIpcServer};
use xconsoler_voice::opencoder::{self, settings as oc_settings, OpencoderRuntime};

use crate::blit::{blit_u32_rect_to_rgb32, blit_u32_to_rgb32};

const ACTIVE_FRAME_INTERVAL: Duration = Duration::from_millis(16);
const IDLE_FRAME_INTERVAL: Duration = Duration::from_millis(50);

/// Startup configuration for [`run_voice_desktop`].
pub struct VoiceDesktopConfig {
    pub title: String,
    pub margin_bottom_px: i32,
    pub theme: VoiceThemeMode,
    pub opacity: f32,
    pub fonts: Option<CuiFontStack>,
    pub opencoder_config_path: Option<PathBuf>,
}

pub fn default_voice_desktop_config() -> VoiceDesktopConfig {
    VoiceDesktopConfig {
        title: "xconsoler-voice".to_string(),
        margin_bottom_px: 36,
        theme: VoiceThemeMode::Dark,
        opacity: 0.94,
        fonts: None,
        opencoder_config_path: None,
    }
}

enum VoiceDesktopEvent {
    Ipc(UnixStream, VoiceIpcCommand),
}

struct VoiceHostState {
    cfg: VoiceDesktopConfig,
    fonts: Option<CuiFontStack>,
    font_loader: Option<std::thread::JoinHandle<CuiFontStack>>,
    surface: Option<Surface<Arc<Window>, Arc<Window>>>,
    window: Option<Arc<Window>>,
    last_surface_size: (u32, u32),
    last_logical: (u32, u32),
    prev_dirty_rects: Vec<Rect>,
    prev2_dirty_rects: Vec<Rect>,
    cur_phys_scratch: Vec<Rect>,
    sb_damage_scratch: Vec<softbuffer::Rect>,
    cached_model: Option<VoiceCardModel>,
    model_dirty: bool,
    frames_since_full: u32,
    static_presented: bool,
    timer_redraw_pending: bool,
    scale: f64,
    modifiers: ModifiersState,
    cursor_logical: (f32, f32),
    hovered_action: VoiceChipAction,
    anim: VoiceAnimState,
    render_cache: VoiceRenderCache,
    runtime: OpencoderRuntime,
    start_instant: Instant,
    next_frame_at: Instant,
    frame_interval: Duration,
    fatal_deadline: Option<Instant>,
    prewarmed_fonts: bool,
    init_error: Option<String>,
    quit: bool,
    _ipc_server: VoiceIpcServer,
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

fn spawn_voice_ipc_listener(
    server: &VoiceIpcServer,
    proxy: EventLoopProxy<VoiceDesktopEvent>,
) -> Option<UnixStream> {
    let listener = server.listener().try_clone().ok()?;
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
                        Ok((stream, _)) => {
                            if let Some((s, cmd)) = ipc::read_request(stream) {
                                if proxy.send_event(VoiceDesktopEvent::Ipc(s, cmd)).is_err() {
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

fn position_bottom_centered(win: &Window, lw: u32, lh: u32, margin_b: i32, scale: f64) {
    if let Some(mon) = win.current_monitor().or_else(|| win.primary_monitor()) {
        let (pos, size) = (mon.position(), mon.size());
        let pw = (f64::from(lw) * scale).round() as i32;
        let ph = (f64::from(lh) * scale).round() as i32;
        let mb = (f64::from(margin_b) * scale).round() as i32;
        let x = pos.x + ((size.width as i32) - pw).max(0) / 2;
        let y = pos.y + ((size.height as i32) - ph - mb).max(0);
        win.set_outer_position(PhysicalPosition::new(x, y));
    }
}

fn handle_chip_action(st: &mut VoiceHostState, action: VoiceChipAction) {
    match action {
        VoiceChipAction::None => {}
        VoiceChipAction::Flush => {
            if opencoder::flush_utterance(&mut st.runtime) {
                st.model_dirty = true;
            }
        }
        VoiceChipAction::Cancel => {
            let was_open = opencoder::is_session_open(&st.runtime);
            if opencoder::cancel_turn(&mut st.runtime) {
                st.model_dirty = true;
            }
            if !was_open {
                opencoder::stop(&mut st.runtime);
                st.quit = true;
            }
        }
        VoiceChipAction::Exit => {
            opencoder::stop(&mut st.runtime);
            st.quit = true;
        }
    }
}

fn view_data_from(rt: &OpencoderRuntime, phase: u32) -> OpencoderViewData<'_> {
    OpencoderViewData {
        phase_code: phase,
        session_open: opencoder::is_session_open(rt),
        speaking: opencoder::is_speaking(rt),
        duplex: opencoder::is_duplex_enabled(rt),
        tts_playing: opencoder::is_tts_playing(rt),
        turn_count: opencoder::turn_count(rt),
        queued_count: opencoder::queued_count(rt),
        live_transcript: opencoder::live_transcript(rt),
        command: opencoder::command_text(rt),
        tts_text: opencoder::tts_text(rt),
        output: opencoder::output_text(rt),
        last_error: opencoder::last_error(rt),
    }
}

fn tick_and_paint(st: &mut VoiceHostState, force_present: bool) {
    if opencoder::poll(&mut st.runtime) {
        st.model_dirty = true;
    }
    let phase = opencoder::phase(&st.runtime);
    if phase == opencoder::STATE_IDLE {
        st.quit = true;
        return;
    }
    if phase == opencoder::STATE_ERROR && !opencoder::is_session_open(&st.runtime) {
        let deadline = *st
            .fatal_deadline
            .get_or_insert_with(|| Instant::now() + Duration::from_secs(8));
        if Instant::now() >= deadline {
            opencoder::stop(&mut st.runtime);
            st.quit = true;
            return;
        }
    } else {
        st.fatal_deadline = None;
    }

    if st.model_dirty || st.cached_model.is_none() {
        st.cached_model = Some(build_opencoder_card_model(&view_data_from(
            &st.runtime,
            phase,
        )));
        st.model_dirty = false;
    }
    let model = st.cached_model.as_ref().expect("cached voice model");
    let now = Instant::now();
    let now_ms = now.saturating_duration_since(st.start_instant).as_millis() as u64;
    let raw_energy = unpack_audio_energy(opencoder::audio_level_packed(&st.runtime));
    let dark = matches!(st.cfg.theme, VoiceThemeMode::Dark);
    let step = step_voice_anim(&mut st.anim, model.phase, raw_energy, now_ms, dark);
    let scale_f = st.scale.clamp(1.0, 4.0) as f32;
    let frame_input = VoiceFrameInput {
        theme: st.cfg.theme,
        opacity: st.cfg.opacity,
        scale: scale_f,
        time_sec: step.time_sec,
        energy: step.energy,
        fade_alpha: step.fade_alpha,
        palette_override: step.palette_override,
        hovered_action: st.hovered_action,
        blur_flush: true,
    };

    let is_quiet_idle = phase == opencoder::STATE_LISTENING
        && !opencoder::is_speaking(&st.runtime)
        && !opencoder::is_tts_playing(&st.runtime)
        && step.energy.rms < 0.015;
    st.frame_interval = if is_quiet_idle {
        IDLE_FRAME_INTERVAL
    } else {
        ACTIVE_FRAME_INTERVAL
    };
    st.next_frame_at = (st.next_frame_at + st.frame_interval).max(now);

    let fonts = st.fonts.get_or_insert_with(|| {
        st.font_loader
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_else(load_system_fonts)
    });
    let (lw, lh, pw, ph) = {
        let (scene, canvas) =
            render_voice_card_cached(&mut st.render_cache, model, fonts, &frame_input);
        (scene.logical_w, scene.logical_h, canvas.width, canvas.height)
    };

    let (surf_w, surf_h) = if let Some(win) = st.window.as_ref() {
        if st.last_logical != (lw, lh) {
            st.last_logical = (lw, lh);
            let _ = win.request_inner_size(LogicalSize::new(lw, lh));
            position_bottom_centered(win, lw, lh, st.cfg.margin_bottom_px, st.scale);
        }
        let sz = win.inner_size();
        if sz.width > 0 && sz.height > 0 {
            (sz.width, sz.height)
        } else {
            (pw, ph)
        }
    } else {
        (pw, ph)
    };
    let Some(surface) = st.surface.as_mut() else { return; };
    let (Some(nw), Some(nh)) = (NonZeroU32::new(surf_w), NonZeroU32::new(surf_h)) else { return; };
    let mut resized = false;
    if st.last_surface_size != (surf_w, surf_h) {
        if surface.resize(nw, nh).is_err() {
            st.static_presented = false;
            return;
        }
        st.last_surface_size = (surf_w, surf_h);
        resized = true;
    }
    if !force_present
        && !resized
        && !st.render_cache.last_full_dirty
        && st.render_cache.last_dirty_rects.is_empty()
        && st.static_presented
    {
        return;
    }
    let bg = if dark {
        Rgba { r: 16, g: 20, b: 34, a: 255 }
    } else {
        Rgba { r: 242, g: 246, b: 252, a: 255 }
    };
    let Ok(mut buf) = surface.buffer_mut() else {
        st.static_presented = false;
        return;
    };
    {
        let age = buf.age();
        let scale_d = f64::from(scale_f);
        st.cur_phys_scratch.clear();
        for &r in &st.render_cache.last_dirty_rects {
            let x0 = (f64::from(r.x) * scale_d).floor() as i32;
            let y0 = (f64::from(r.y) * scale_d).floor() as i32;
            let x1 = (f64::from(r.x.saturating_add(r.w as i32)) * scale_d).ceil() as i32;
            let y1 = (f64::from(r.y.saturating_add(r.h as i32)) * scale_d).ceil() as i32;
            st.cur_phys_scratch.push(Rect {
                x: x0,
                y: y0,
                w: (x1 - x0).max(0) as u32,
                h: (y1 - y0).max(0) as u32,
            });
        }
        let can_subrect = !force_present
            && !resized
            && surf_w == pw
            && surf_h == ph
            && !st.render_cache.last_full_dirty
            && !st.cur_phys_scratch.is_empty()
            && ((age == 1 && st.frames_since_full >= 1)
                || (age == 2 && st.frames_since_full >= 2)
                || (age == 3 && st.frames_since_full >= 3));
        if can_subrect {
            if age == 3 {
                for &r in &st.prev2_dirty_rects {
                    if !st.cur_phys_scratch.contains(&r) && !st.prev_dirty_rects.contains(&r) {
                        blit_u32_rect_to_rgb32(
                            &st.render_cache.frame_canvas.pixels,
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
            if age == 2 || age == 3 {
                for &r in &st.prev_dirty_rects {
                    if !st.cur_phys_scratch.contains(&r) {
                        blit_u32_rect_to_rgb32(
                            &st.render_cache.frame_canvas.pixels,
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
            st.sb_damage_scratch.clear();
            let (mw, mh) = (surf_w as i32, surf_h as i32);
            for &r in &st.cur_phys_scratch {
                blit_u32_rect_to_rgb32(
                    &st.render_cache.frame_canvas.pixels,
                    pw,
                    ph,
                    &mut buf,
                    surf_w,
                    surf_h,
                    r,
                    bg,
                );
                let x0 = r.x.clamp(0, mw);
                let y0 = r.y.clamp(0, mh);
                let x1 = r.x.saturating_add(r.w as i32).clamp(0, mw);
                let y1 = r.y.saturating_add(r.h as i32).clamp(0, mh);
                if let (Some(w), Some(h)) = (
                    NonZeroU32::new((x1 - x0) as u32),
                    NonZeroU32::new((y1 - y0) as u32),
                ) {
                    st.sb_damage_scratch.push(softbuffer::Rect {
                        x: x0 as u32,
                        y: y0 as u32,
                        width: w,
                        height: h,
                    });
                }
            }
            let _ = buf.present_with_damage(&st.sb_damage_scratch);
            std::mem::swap(&mut st.prev2_dirty_rects, &mut st.prev_dirty_rects);
            std::mem::swap(&mut st.prev_dirty_rects, &mut st.cur_phys_scratch);
            st.frames_since_full = st.frames_since_full.saturating_add(1);
            st.static_presented = false;
        } else {
            if surf_w == pw && surf_h == ph {
                blit_u32_to_rgb32(&st.render_cache.frame_canvas.pixels, &mut buf, bg);
            } else {
                let bg_rgb =
                    (u32::from(bg.r) << 16) | (u32::from(bg.g) << 8) | u32::from(bg.b);
                buf.fill(bg_rgb);
                blit_u32_rect_to_rgb32(
                    &st.render_cache.frame_canvas.pixels,
                    pw,
                    ph,
                    &mut buf,
                    surf_w,
                    surf_h,
                    Rect { x: 0, y: 0, w: pw, h: ph },
                    bg,
                );
            }
            let _ = buf.present();
            if resized || st.render_cache.last_full_dirty {
                st.prev2_dirty_rects.clear();
                st.prev_dirty_rects.clear();
                st.frames_since_full = 1;
            } else {
                std::mem::swap(&mut st.prev2_dirty_rects, &mut st.prev_dirty_rects);
                std::mem::swap(&mut st.prev_dirty_rects, &mut st.cur_phys_scratch);
                st.frames_since_full = st.frames_since_full.saturating_add(1);
            }
            st.static_presented = st.render_cache.last_dirty_rects.is_empty();
        }
        if !st.prewarmed_fonts {
            st.prewarmed_fonts = true;
            if let Some(f) = st.fonts.as_ref() {
                f.prewarm_fallbacks();
            }
        }
    }
}

impl ApplicationHandler<VoiceDesktopEvent> for VoiceHostState {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = WindowAttributes::default()
            .with_title(self.cfg.title.clone())
            .with_inner_size(LogicalSize::new(360u32, 118u32))
            .with_decorations(false)
            .with_resizable(false)
            .with_window_level(WindowLevel::AlwaysOnTop)
            .with_visible(true);
        let Ok(win) = event_loop.create_window(attrs) else {
            self.quit = true;
            event_loop.exit();
            return;
        };
        let win = Arc::new(win);
        self.scale = win.scale_factor().max(1.0);
        position_bottom_centered(&win, 360, 118, self.cfg.margin_bottom_px, self.scale);
        let ctx = match softbuffer::Context::new(Arc::clone(&win)) {
            Ok(c) => c,
            Err(e) => {
                self.init_error = Some(format!("softbuffer context init: {e}"));
                self.quit = true;
                event_loop.exit();
                return;
            }
        };
        let surface = match Surface::new(&ctx, Arc::clone(&win)) {
            Ok(s) => s,
            Err(e) => {
                self.init_error = Some(format!("softbuffer surface init: {e}"));
                self.quit = true;
                event_loop.exit();
                return;
            }
        };
        self.surface = Some(surface);
        self.window = Some(win);
        tick_and_paint(self, true);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: VoiceDesktopEvent) {
        let VoiceDesktopEvent::Ipc(stream, cmd) = event;
        match cmd {
            VoiceIpcCommand::Toggle | VoiceIpcCommand::Stop => {
                ipc::write_reply(stream, "stopped");
                handle_chip_action(self, VoiceChipAction::Exit);
                event_loop.exit();
            }
            VoiceIpcCommand::Cancel => {
                handle_chip_action(self, VoiceChipAction::Cancel);
                ipc::write_reply(stream, "cancelled");
                if self.quit {
                    event_loop.exit();
                } else if let Some(win) = self.window.as_ref() {
                    win.request_redraw();
                }
            }
            VoiceIpcCommand::Flush => {
                let ok = opencoder::flush_utterance(&mut self.runtime);
                if ok {
                    self.model_dirty = true;
                }
                ipc::write_reply(stream, if ok { "flushed" } else { "idle" });
                if let Some(win) = self.window.as_ref() {
                    win.request_redraw();
                }
            }
            VoiceIpcCommand::Status => ipc::write_reply(stream, &opencoder::status_json(&self.runtime)),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let mut redraw = false;
        match event {
            WindowEvent::CloseRequested => {
                handle_chip_action(self, VoiceChipAction::Exit);
                event_loop.exit();
            }
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::Resized(PhysicalSize { width, height }) => {
                if self.last_surface_size != (width, height) {
                    self.static_presented = false;
                    redraw = true;
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.scale = scale_factor.max(1.0);
                self.static_presented = false;
                if let Some(win) = self.window.as_ref() {
                    let (lw, lh) = self.last_logical;
                    position_bottom_centered(win, lw, lh, self.cfg.margin_bottom_px, self.scale);
                }
                redraw = true;
            }
            WindowEvent::CursorMoved { position, .. } => {
                let scale = self.scale.max(1.0);
                let (lx, ly) = ((position.x / scale) as f32, (position.y / scale) as f32);
                self.cursor_logical = (lx, ly);
                let next = self
                    .render_cache
                    .scene
                    .as_ref()
                    .map_or(VoiceChipAction::None, |s| hit_test_voice_chip(s, lx, ly));
                if next != self.hovered_action {
                    self.hovered_action = next;
                    redraw = true;
                }
            }
            WindowEvent::CursorLeft { .. } => {
                if self.hovered_action != VoiceChipAction::None {
                    self.hovered_action = VoiceChipAction::None;
                    redraw = true;
                }
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
                let (lx, ly) = self.cursor_logical;
                let action = self
                    .render_cache
                    .scene
                    .as_ref()
                    .map_or(VoiceChipAction::None, |s| hit_test_voice_chip(s, lx, ly));
                if action != VoiceChipAction::None {
                    handle_chip_action(self, action);
                    redraw = true;
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                if event.repeat {
                    return;
                }
                let ctrl = self.modifiers.control_key();
                let cmd = self.modifiers.super_key();
                let unmod = event.key_without_modifiers();
                match unmod.as_ref() {
                    Key::Character("k") | Key::Character("K") if ctrl || cmd => {
                        handle_chip_action(self, VoiceChipAction::Exit);
                    }
                    Key::Character("q") | Key::Character("Q") | Key::Character("w") | Key::Character("W")
                        if cmd =>
                    {
                        handle_chip_action(self, VoiceChipAction::Exit);
                    }
                    Key::Named(NamedKey::Escape) => {
                        handle_chip_action(self, VoiceChipAction::Cancel);
                        redraw = true;
                    }
                    Key::Named(NamedKey::Enter) => {
                        handle_chip_action(self, VoiceChipAction::Flush);
                        redraw = true;
                    }
                    _ => {}
                }
            }
            WindowEvent::RedrawRequested => {
                let force_present = !std::mem::take(&mut self.timer_redraw_pending);
                tick_and_paint(self, force_present);
            }
            _ => {}
        }
        if self.quit {
            event_loop.exit();
        } else if redraw {
            if let Some(win) = self.window.as_ref() {
                win.request_redraw();
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.quit {
            event_loop.exit();
            return;
        }
        let now = Instant::now();
        if now >= self.next_frame_at {
            self.next_frame_at = (self.next_frame_at + self.frame_interval).max(now);
            self.timer_redraw_pending = true;
            if let Some(win) = self.window.as_ref() {
                win.request_redraw();
            }
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(self.next_frame_at));
    }
}

/// Runs the floating Siri Liquid Glass voice overlay on macOS / desktop fallback.
pub fn run_voice_desktop(mut cfg: VoiceDesktopConfig) -> Result<i32, String> {
    let provided_fonts = cfg.fonts.take();
    let font_loader = provided_fonts
        .is_none()
        .then(|| std::thread::spawn(load_system_fonts));

    let sock = ipc::voice_socket_path();
    let ipc_server = ipc::bind_server(sock.clone())
        .map_err(|e| format!("bind voice IPC socket: {e}"))?;

    let merged_cfg = voice_cfg::load_config(cfg.opencoder_config_path.as_deref());
    let (oc_set, voice_set) = oc_settings::freeze_settings(&merged_cfg);
    let mut runtime = opencoder::new_runtime(oc_set, voice_set);
    let _ = opencoder::start(&mut runtime);

    let mut builder = EventLoop::<VoiceDesktopEvent>::with_user_event();
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        builder.with_activation_policy(ActivationPolicy::Accessory);
    }
    let event_loop = builder
        .build()
        .map_err(|e| format!("voice desktop event loop: {e}"))?;
    let proxy = event_loop.create_proxy();
    let ipc_wake = spawn_voice_ipc_listener(&ipc_server, proxy);

    let now = Instant::now();
    let mut state = VoiceHostState {
        cfg,
        fonts: provided_fonts,
        font_loader,
        surface: None,
        window: None,
        last_surface_size: (0, 0),
        last_logical: (360, 118),
        prev_dirty_rects: Vec::with_capacity(4),
        prev2_dirty_rects: Vec::with_capacity(4),
        cur_phys_scratch: Vec::with_capacity(4),
        sb_damage_scratch: Vec::with_capacity(4),
        cached_model: None,
        model_dirty: true,
        frames_since_full: 0,
        static_presented: false,
        timer_redraw_pending: false,
        scale: 1.0,
        modifiers: ModifiersState::empty(),
        cursor_logical: (0.0, 0.0),
        hovered_action: VoiceChipAction::None,
        anim: new_voice_anim_state(),
        render_cache: new_voice_render_cache(),
        runtime,
        start_instant: now,
        next_frame_at: now,
        frame_interval: ACTIVE_FRAME_INTERVAL,
        fatal_deadline: None,
        prewarmed_fonts: false,
        init_error: None,
        quit: false,
        _ipc_server: ipc_server,
    };

    let run_res = event_loop
        .run_app(&mut state)
        .map_err(|e| format!("voice desktop loop error: {e}"));
    // Dropping `ipc_wake` closes the self-pipe, cleanly waking `poll()` without
    // making a spurious client connect to the IPC socket.
    drop(ipc_wake);
    opencoder::stop(&mut state.runtime);
    run_res?;
    if let Some(err) = state.init_error {
        return Err(err);
    }
    Ok(0)
}
