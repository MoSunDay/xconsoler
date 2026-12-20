//! Cross-platform `winit` + `softbuffer` floating Siri Liquid Glass voice
//! overlay runner for macOS (and non-Wayland desktop fallback).

use std::num::NonZeroU32;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use softbuffer::Surface;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{Window, WindowAttributes, WindowId, WindowLevel};

use xconsoler_cui::voice::{
    build_opencoder_card_model, hit_test_voice_chip, new_voice_anim_state,
    new_voice_render_cache, render_voice_card_cached, step_voice_anim, unpack_audio_energy,
    OpencoderViewData, VoiceAnimState, VoiceChipAction, VoiceFrameInput, VoiceRenderCache,
    VoiceThemeMode,
};
use xconsoler_cui::{load_system_fonts, CuiFontStack, Rgba};
use xconsoler_voice::config::load as voice_cfg;
use xconsoler_voice::ipc::{self, VoiceIpcCommand, VoiceIpcServer};
use xconsoler_voice::opencoder::{self, settings as oc_settings, OpencoderRuntime};

use crate::blit::blit_argb8888_to_rgb32;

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
    fonts: CuiFontStack,
    surface: Option<Surface<Arc<Window>, Arc<Window>>>,
    window: Option<Arc<Window>>,
    scratch_argb: Vec<u8>,
    last_surface_size: (u32, u32),
    last_logical: (u32, u32),
    scale: f64,
    modifiers: ModifiersState,
    cursor_logical: (f32, f32),
    hovered_action: VoiceChipAction,
    anim: VoiceAnimState,
    render_cache: VoiceRenderCache,
    runtime: OpencoderRuntime,
    start_instant: Instant,
    fatal_deadline: Option<Instant>,
    prewarmed_fonts: bool,
    quit: bool,
    _ipc_server: VoiceIpcServer,
}

fn spawn_voice_ipc_listener(server: &VoiceIpcServer, proxy: EventLoopProxy<VoiceDesktopEvent>) {
    let Ok(listener) = server.listener().try_clone() else {
        return;
    };
    let _ = listener.set_nonblocking(false);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if let Some((s, cmd)) = ipc::read_request(stream) {
                if proxy.send_event(VoiceDesktopEvent::Ipc(s, cmd)).is_err() {
                    break;
                }
            }
        }
    });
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
            let _ = opencoder::flush_utterance(&mut st.runtime);
        }
        VoiceChipAction::Cancel => {
            let was_open = opencoder::is_session_open(&st.runtime);
            let _ = opencoder::cancel_turn(&mut st.runtime);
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

fn tick_and_paint(st: &mut VoiceHostState) {
    let _ = opencoder::poll(&mut st.runtime);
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

    let model = build_opencoder_card_model(&view_data_from(&st.runtime, phase));
    let now_ms = st.start_instant.elapsed().as_millis() as u64;
    let raw_energy = unpack_audio_energy(opencoder::audio_level_packed(&st.runtime));
    let dark = matches!(st.cfg.theme, VoiceThemeMode::Dark);
    let step = step_voice_anim(&mut st.anim, model.phase, raw_energy, now_ms, dark);
    let scale_int = (st.scale.round() as u32).clamp(1, 4);
    let frame_input = VoiceFrameInput {
        theme: st.cfg.theme,
        opacity: st.cfg.opacity,
        scale: scale_int as f32,
        time_sec: step.time_sec,
        energy: step.energy,
        fade_alpha: step.fade_alpha,
        palette_override: step.palette_override,
        hovered_action: st.hovered_action,
        blur_flush: true,
    };

    let (lw, lh, pw, ph) = {
        let (scene, canvas) =
            render_voice_card_cached(&mut st.render_cache, &model, &st.fonts, &frame_input);
        st.scratch_argb.clear();
        st.scratch_argb.reserve(canvas.pixels.len() * 4);
        for &px in &canvas.pixels {
            st.scratch_argb.extend_from_slice(&px.to_le_bytes());
        }
        (scene.logical_w, scene.logical_h, canvas.width, canvas.height)
    };

    if let Some(win) = st.window.as_ref() {
        if st.last_logical != (lw, lh) {
            st.last_logical = (lw, lh);
            let _ = win.request_inner_size(LogicalSize::new(lw, lh));
            position_bottom_centered(win, lw, lh, st.cfg.margin_bottom_px, st.scale);
        }
    }
    let Some(surface) = st.surface.as_mut() else { return; };
    let (Some(nw), Some(nh)) = (NonZeroU32::new(pw), NonZeroU32::new(ph)) else { return; };
    if st.last_surface_size != (pw, ph) {
        if surface.resize(nw, nh).is_err() {
            return;
        }
        st.last_surface_size = (pw, ph);
    }
    let bg = if dark {
        Rgba { r: 16, g: 20, b: 34, a: 255 }
    } else {
        Rgba { r: 242, g: 246, b: 252, a: 255 }
    };
    if let Ok(mut buf) = surface.buffer_mut() {
        blit_argb8888_to_rgb32(&st.scratch_argb, &mut buf, bg);
        let _ = buf.present();
        if !st.prewarmed_fonts {
            st.prewarmed_fonts = true;
            st.fonts.prewarm_fallbacks();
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
        self.scale = win.scale_factor();
        position_bottom_centered(&win, 360, 118, self.cfg.margin_bottom_px, self.scale);
        if let Ok(ctx) = softbuffer::Context::new(Arc::clone(&win)) {
            if let Ok(surface) = Surface::new(&ctx, Arc::clone(&win)) {
                self.surface = Some(surface);
            }
        }
        self.window = Some(win);
        tick_and_paint(self);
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
                }
            }
            VoiceIpcCommand::Flush => {
                let ok = opencoder::flush_utterance(&mut self.runtime);
                ipc::write_reply(stream, if ok { "flushed" } else { "idle" });
            }
            VoiceIpcCommand::Status => ipc::write_reply(stream, &opencoder::status_json(&self.runtime)),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                handle_chip_action(self, VoiceChipAction::Exit);
                event_loop.exit();
            }
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => self.scale = scale_factor,
            WindowEvent::CursorMoved { position, .. } => {
                let (lx, ly) = ((position.x / self.scale) as f32, (position.y / self.scale) as f32);
                self.cursor_logical = (lx, ly);
                self.hovered_action = self
                    .render_cache
                    .scene
                    .as_ref()
                    .map_or(VoiceChipAction::None, |s| hit_test_voice_chip(s, lx, ly));
            }
            WindowEvent::CursorLeft { .. } => self.hovered_action = VoiceChipAction::None,
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
                let (lx, ly) = self.cursor_logical;
                let action = self
                    .render_cache
                    .scene
                    .as_ref()
                    .map_or(VoiceChipAction::None, |s| hit_test_voice_chip(s, lx, ly));
                handle_chip_action(self, action);
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                let ctrl = self.modifiers.control_key();
                match event.logical_key.as_ref() {
                    Key::Character("k") | Key::Character("K") if ctrl => {
                        handle_chip_action(self, VoiceChipAction::Exit);
                    }
                    Key::Named(NamedKey::Escape) => handle_chip_action(self, VoiceChipAction::Cancel),
                    Key::Named(NamedKey::Enter) => handle_chip_action(self, VoiceChipAction::Flush),
                    _ => {}
                }
            }
            WindowEvent::RedrawRequested => tick_and_paint(self),
            _ => {}
        }
        if self.quit {
            event_loop.exit();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.quit {
            event_loop.exit();
            return;
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + Duration::from_millis(16),
        ));
        if let Some(win) = self.window.as_ref() {
            win.request_redraw();
        }
    }
}

/// Runs the floating Siri Liquid Glass voice overlay on macOS / desktop fallback.
pub fn run_voice_desktop(mut cfg: VoiceDesktopConfig) -> Result<i32, String> {
    let sock = ipc::voice_socket_path();
    let ipc_server = ipc::bind_server(sock).map_err(|e| format!("bind voice IPC socket: {e}"))?;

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
    spawn_voice_ipc_listener(&ipc_server, proxy);

    let fonts = cfg.fonts.take().unwrap_or_else(load_system_fonts);
    let mut state = VoiceHostState {
        cfg,
        fonts,
        surface: None,
        window: None,
        scratch_argb: Vec::new(),
        last_surface_size: (0, 0),
        last_logical: (360, 118),
        scale: 1.0,
        modifiers: ModifiersState::empty(),
        cursor_logical: (0.0, 0.0),
        hovered_action: VoiceChipAction::None,
        anim: new_voice_anim_state(),
        render_cache: new_voice_render_cache(),
        runtime,
        start_instant: Instant::now(),
        fatal_deadline: None,
        prewarmed_fonts: false,
        quit: false,
        _ipc_server: ipc_server,
    };

    event_loop
        .run_app(&mut state)
        .map_err(|e| format!("voice desktop loop error: {e}"))?;
    opencoder::stop(&mut state.runtime);
    Ok(0)
}
