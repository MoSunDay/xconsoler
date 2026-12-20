//! State, SHM presentation, IPC dispatch, and chip/key handling for the
//! Wayland `Layer::Overlay` Siri Liquid Glass OpenCoder voice overlay.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use calloop::channel::Channel;
use smithay_client_toolkit::compositor::CompositorState;
use smithay_client_toolkit::output::OutputState;
use smithay_client_toolkit::registry::RegistryState;
use smithay_client_toolkit::seat::keyboard::Modifiers;
use smithay_client_toolkit::seat::SeatState;
use smithay_client_toolkit::shell::wlr_layer::LayerSurface;
use smithay_client_toolkit::shm::raw::RawPool;
use smithay_client_toolkit::shm::Shm;
use wayland_client::protocol::{wl_buffer, wl_keyboard, wl_pointer, wl_surface, wl_touch};
use wayland_client::{Connection, QueueHandle};
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1,
    ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
};

use xconsoler_cui::voice::{
    build_opencoder_card_model, hit_test_voice_chip, new_voice_anim_state,
    new_voice_render_cache, render_voice_card_cached, step_voice_anim, unpack_audio_energy,
    OpencoderViewData, VoiceAnimState, VoiceChipAction, VoiceFrameInput, VoiceRenderCache,
    VoiceThemeMode,
};
use xconsoler_cui::CuiFontStack;
use xconsoler_voice::ipc::{self, VoiceIpcCommand, VoiceIpcServer};
use xconsoler_voice::opencoder::{self, OpencoderRuntime};

use crate::shm_swapchain::{
    acquire_half_slot, clear_surface_blur, compute_shm_layout, destroy_all_slots,
    sync_surface_blur, BufferSlot,
};
use crate::surface::SurfaceHooks;

/// Default bottom margin above the screen edge for the floating voice card.
pub const DEFAULT_VOICE_MARGIN_BOTTOM: i32 = 28;
/// Default Wayland Layer-Shell namespace / `app_id` for standalone voice mode.
pub const DEFAULT_VOICE_APP_ID: &str = "xconsoler-voice";

/// Optional hot-reload signal sent by an embedding host (e.g. `m0-xconsoler`).
pub enum VoiceHostSignal {
    ReloadAppearance {
        theme: VoiceThemeMode,
        opacity: f32,
        blur: bool,
    },
    ReloadFonts(CuiFontStack),
    Stop,
}

/// Startup configuration for [`crate::voice_overlay::run_voice_overlay`].
pub struct VoiceOverlayConfig {
    pub app_id: String,
    pub margin_bottom: i32,
    pub theme: VoiceThemeMode,
    pub opacity: f32,
    pub blur: bool,
    pub fonts: Option<CuiFontStack>,
    pub opencoder_config_path: Option<PathBuf>,
    pub surface_hooks: SurfaceHooks,
    pub host_rx: Option<Channel<VoiceHostSignal>>,
}

pub fn default_voice_overlay_config() -> VoiceOverlayConfig {
    VoiceOverlayConfig {
        app_id: DEFAULT_VOICE_APP_ID.to_string(),
        margin_bottom: DEFAULT_VOICE_MARGIN_BOTTOM,
        theme: VoiceThemeMode::Dark,
        opacity: 0.94,
        blur: false,
        fonts: None,
        opencoder_config_path: None,
        surface_hooks: SurfaceHooks::default(),
        host_rx: None,
    }
}

/// Complete Wayland + OpenCoder runtime state for the voice overlay event loop.
pub struct VoiceWaylandState {
    pub conn: Connection,
    pub registry: RegistryState,
    pub output_state: OutputState,
    pub seat_state: SeatState,
    pub shm: Shm,
    pub compositor: CompositorState,
    pub qh: QueueHandle<VoiceWaylandState>,
    pub surface: wl_surface::WlSurface,
    pub layer: LayerSurface,
    pub pool: Option<RawPool>,
    pub slot_capacity: usize,
    pub halves: [Option<BufferSlot>; 2],
    pub retired: Vec<(wl_buffer::WlBuffer, Arc<AtomicBool>)>,
    pub attached: usize,
    pub logical_size: (u32, u32),
    pub scale: u32,
    pub configured: bool,
    pub frame_cb_armed: bool,
    pub blur_enabled: bool,
    pub blur_mgr: Option<ExtBackgroundEffectManagerV1>,
    pub blur_surface: Option<ExtBackgroundEffectSurfaceV1>,
    pub surface_hooks: SurfaceHooks,
    pub keyboard: Option<wl_keyboard::WlKeyboard>,
    pub pointer: Option<wl_pointer::WlPointer>,
    pub touch: Option<wl_touch::WlTouch>,
    pub modifiers: Modifiers,
    pub pointer_pos: (f32, f32),
    pub hovered_action: VoiceChipAction,
    pub active_touch: Option<(i32, f32, f32)>,
    pub fonts: CuiFontStack,
    pub theme: VoiceThemeMode,
    pub opacity: f32,
    pub anim: VoiceAnimState,
    pub render_cache: VoiceRenderCache,
    pub runtime: OpencoderRuntime,
    pub ipc_server: Option<VoiceIpcServer>,
    pub start_instant: Instant,
    pub fatal_deadline: Option<Instant>,
    pub prewarmed_fonts: bool,
    pub quit: bool,
}

pub fn request_voice_quit(st: &mut VoiceWaylandState) {
    if !st.quit {
        opencoder::stop(&mut st.runtime);
        st.quit = true;
    }
}

/// Polls OpenCoder worker events and checks fatal-error auto-dismiss deadline.
pub fn tick_voice_runtime(st: &mut VoiceWaylandState) {
    if st.quit {
        return;
    }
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
            request_voice_quit(st);
        }
    } else {
        st.fatal_deadline = None;
    }
}

/// Renders and commits one 60fps Siri Liquid Glass frame if the surface is ready.
pub fn present_voice_frame(st: &mut VoiceWaylandState) {
    if st.quit || !st.configured {
        return;
    }
    let view_data = OpencoderViewData {
        phase_code: opencoder::phase(&st.runtime),
        session_open: opencoder::is_session_open(&st.runtime),
        speaking: opencoder::is_speaking(&st.runtime),
        duplex: opencoder::is_duplex_enabled(&st.runtime),
        tts_playing: opencoder::is_tts_playing(&st.runtime),
        turn_count: opencoder::turn_count(&st.runtime),
        queued_count: opencoder::queued_count(&st.runtime),
        live_transcript: opencoder::live_transcript(&st.runtime),
        command: opencoder::command_text(&st.runtime),
        tts_text: opencoder::tts_text(&st.runtime),
        output: opencoder::output_text(&st.runtime),
        last_error: opencoder::last_error(&st.runtime),
    };
    let model = build_opencoder_card_model(&view_data);
    let now_ms = st.start_instant.elapsed().as_millis() as u64;
    let raw_energy = unpack_audio_energy(opencoder::audio_level_packed(&st.runtime));
    let dark = matches!(st.theme, VoiceThemeMode::Dark);
    let step = step_voice_anim(&mut st.anim, model.phase, raw_energy, now_ms, dark);

    let frame_input = VoiceFrameInput {
        theme: st.theme,
        opacity: st.opacity,
        scale: st.scale as f32,
        time_sec: step.time_sec,
        energy: step.energy,
        fade_alpha: step.fade_alpha,
        palette_override: step.palette_override,
        hovered_action: st.hovered_action,
        blur_flush: st.blur_enabled,
    };

    let (target_size, card_rect, phys_w, phys_h) = {
        let (scene, canvas) =
            render_voice_card_cached(&mut st.render_cache, &model, &st.fonts, &frame_input);
        (
            (scene.logical_w.max(1), scene.logical_h.max(1)),
            scene.card,
            canvas.width,
            canvas.height,
        )
    };

    if target_size != st.logical_size {
        st.logical_size = target_size;
        st.layer.set_size(target_size.0, target_size.1);
        sync_surface_blur(
            st.blur_enabled,
            st.blur_mgr.as_ref(),
            &mut st.blur_surface,
            &st.compositor,
            &st.surface,
            st.logical_size,
            &st.qh,
        );
        update_input_region(st, card_rect);
        if let Some(cb) = st.surface_hooks.on_resized.as_mut() {
            cb(&st.surface, st.logical_size, st.scale);
        }
    }

    let layout = compute_shm_layout(st.logical_size.0, st.logical_size.1, st.scale);
    let Ok(Some(idx)) = acquire_half_slot(
        &mut st.pool,
        &mut st.slot_capacity,
        &mut st.halves,
        &mut st.retired,
        &mut st.attached,
        layout,
        st.scale,
        &st.shm,
        &st.qh,
    ) else {
        let _ = st.conn.flush();
        return;
    };

    let slot = st.halves[idx].as_ref().expect("acquired half populated");
    let (offset, byte_len) = (slot.offset, slot.byte_len);
    let mmap = st.pool.as_mut().expect("pool initialized").mmap();
    let dst = &mut mmap[offset..offset + byte_len];
    let src_pixels = &st.render_cache.frame_canvas.pixels;
    copy_pixels_to_shm(src_pixels, phys_w, phys_h, layout.physical_w, layout.physical_h, dst);

    slot.free.store(false, Ordering::SeqCst);
    st.surface.set_buffer_scale(st.scale as i32);
    st.surface.attach(Some(&slot.buffer), 0, 0);
    st.surface.damage_buffer(0, 0, layout.physical_w as i32, layout.physical_h as i32);
    if !st.frame_cb_armed {
        st.surface.frame(&st.qh, st.surface.clone());
        st.frame_cb_armed = true;
    }
    st.surface.commit();
    st.attached = idx;
    if !st.prewarmed_fonts {
        st.prewarmed_fonts = true;
        st.fonts.prewarm_fallbacks();
    }
    let _ = st.conn.flush();
}

pub fn update_input_region(st: &VoiceWaylandState, card: xconsoler_cui::voice::RectF) {
    let region = st.compositor.wl_compositor().create_region(&st.qh, ());
    region.add(
        card.x.floor() as i32,
        card.y.floor() as i32,
        card.w.ceil().max(1.0) as i32,
        card.h.ceil().max(1.0) as i32,
    );
    st.surface.set_input_region(Some(&region));
    region.destroy();
}

/// Drains pending IPC connections on `xconsoler-voice-<display>.sock`.
pub fn drain_voice_ipc(st: &mut VoiceWaylandState) {
    let mut pending = Vec::new();
    if let Some(ref srv) = st.ipc_server {
        while let Ok((stream, _)) = srv.listener().accept() {
            pending.push(stream);
        }
    }
    for stream in pending {
        let Some((reply_stream, cmd)) = ipc::read_request(stream) else {
            continue;
        };
        match cmd {
            VoiceIpcCommand::Toggle | VoiceIpcCommand::Stop => {
                ipc::write_reply(reply_stream, "stopped");
                request_voice_quit(st);
            }
            VoiceIpcCommand::Cancel => {
                let was_open = opencoder::is_session_open(&st.runtime);
                let _ = opencoder::cancel_turn(&mut st.runtime);
                ipc::write_reply(reply_stream, "cancelled");
                if !was_open {
                    request_voice_quit(st);
                }
            }
            VoiceIpcCommand::Flush => {
                let flushed = opencoder::flush_utterance(&mut st.runtime);
                ipc::write_reply(reply_stream, if flushed { "flushed" } else { "idle" });
            }
            VoiceIpcCommand::Status => {
                ipc::write_reply(reply_stream, &opencoder::status_json(&st.runtime));
            }
        }
    }
}

pub fn handle_voice_chip_action(st: &mut VoiceWaylandState, action: VoiceChipAction) {
    match action {
        VoiceChipAction::None => {}
        VoiceChipAction::Flush => {
            let _ = opencoder::flush_utterance(&mut st.runtime);
        }
        VoiceChipAction::Cancel => {
            let was_open = opencoder::is_session_open(&st.runtime);
            let _ = opencoder::cancel_turn(&mut st.runtime);
            if !was_open {
                request_voice_quit(st);
            }
        }
        VoiceChipAction::Exit => request_voice_quit(st),
    }
}

pub fn update_pointer_hover(st: &mut VoiceWaylandState, x: f32, y: f32) {
    st.pointer_pos = (x, y);
    st.hovered_action = st
        .render_cache
        .scene
        .as_ref()
        .map_or(VoiceChipAction::None, |s| hit_test_voice_chip(s, x, y));
}

pub fn handle_voice_host_signal(st: &mut VoiceWaylandState, sig: VoiceHostSignal) {
    match sig {
        VoiceHostSignal::ReloadAppearance {
            theme,
            opacity,
            blur,
        } => {
            st.theme = theme;
            st.opacity = opacity;
            st.blur_enabled = blur;
            sync_surface_blur(
                st.blur_enabled,
                st.blur_mgr.as_ref(),
                &mut st.blur_surface,
                &st.compositor,
                &st.surface,
                st.logical_size,
                &st.qh,
            );
        }
        VoiceHostSignal::ReloadFonts(fonts) => st.fonts = fonts,
        VoiceHostSignal::Stop => request_voice_quit(st),
    }
}

pub fn destroy_voice_surface(st: &mut VoiceWaylandState) {
    if let Some(cb) = st.surface_hooks.on_destroy.as_mut() {
        cb(&st.surface);
    }
    st.frame_cb_armed = false;
    clear_surface_blur(&mut st.blur_surface);
    destroy_all_slots(&mut st.halves, &mut st.retired, &mut st.attached);
    st.surface.attach(None, 0, 0);
    st.surface.commit();
}

pub fn new_anim_and_cache() -> (VoiceAnimState, VoiceRenderCache) {
    (new_voice_anim_state(), new_voice_render_cache())
}

fn copy_pixels_to_shm(src: &[u32], sw: u32, sh: u32, dw: u32, dh: u32, dst: &mut [u8]) {
    if sw == dw && sh == dh && src.len() * 4 <= dst.len() {
        for (px, chunk) in src.iter().zip(dst.as_chunks_mut::<4>().0.iter_mut()) {
            *chunk = px.to_le_bytes();
        }
        return;
    }
    dst.fill(0);
    for y in 0..(sh.min(dh) as usize) {
        for x in 0..(sw.min(dw) as usize) {
            if let Some(&px) = src.get(y * sw as usize + x) {
                let off = (y * dw as usize + x) * 4;
                if let Some(slot) = dst.get_mut(off..off + 4) {
                    slot.copy_from_slice(&px.to_le_bytes());
                }
            }
        }
    }
}
