//! Wayland `Layer::Overlay` runner for the continuous full-duplex OpenCoder
//! voice-control floating Siri Liquid Glass overlay (`Ctrl+K`).

use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use calloop::channel::Event as ChannelEvent;
use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, Interest, Mode, PostAction};
use calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::compositor::CompositorState;
use smithay_client_toolkit::output::OutputState;
use smithay_client_toolkit::registry::RegistryState;
use smithay_client_toolkit::seat::keyboard::Modifiers;
use smithay_client_toolkit::seat::SeatState;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell,
};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::Shm;
use wayland_client::globals::registry_queue_init;
use wayland_client::Connection;
use wayland_protocols::ext::background_effect::v1::client::ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1;

use xconsoler_cui::load_system_fonts;
use xconsoler_cui::voice::VoiceChipAction;
use xconsoler_voice::config::load as voice_cfg;
use xconsoler_voice::ipc;
use xconsoler_voice::opencoder::{self, settings as oc_settings};

use crate::shm_swapchain::sync_surface_blur;
pub use crate::voice_overlay_state::{
    default_voice_overlay_config, VoiceHostSignal, VoiceOverlayConfig, DEFAULT_VOICE_APP_ID,
    DEFAULT_VOICE_MARGIN_BOTTOM,
};
use crate::voice_overlay_state::{
    destroy_voice_surface, drain_voice_ipc, handle_voice_host_signal, new_anim_and_cache,
    present_voice_frame, tick_voice_runtime, VoiceWaylandState,
};

const FRAME_TICK_MS: u64 = 16;

/// Connects to Wayland, binds the `xconsoler-voice-<display>.sock` IPC server,
/// starts the full-duplex OpenCoder runtime, displays the bottom-center Siri
/// Liquid Glass overlay (`KeyboardInteractivity::OnDemand` so it never steals
/// focus from the active application), and runs until `Ctrl+K` / `--opencoder-stop`.
pub fn run_voice_overlay(mut config: VoiceOverlayConfig) -> Result<i32, String> {
    let sock_path = ipc::voice_socket_path();
    let ipc_server = ipc::bind_server(sock_path)
        .map_err(|e| format!("bind voice IPC socket: {e}"))?;

    let merged_cfg = voice_cfg::load_config(config.opencoder_config_path.as_deref());
    let (oc_set, voice_set) = oc_settings::freeze_settings(&merged_cfg);
    let mut runtime = opencoder::new_runtime(oc_set, voice_set);
    let _ = opencoder::start(&mut runtime);

    let conn = Connection::connect_to_env()
        .map_err(|e| format!("failed to connect Wayland display: {e}"))?;
    let (globals, event_queue) = registry_queue_init::<VoiceWaylandState>(&conn)
        .map_err(|e| format!("wayland registry: {e}"))?;
    let qh = event_queue.handle();

    let registry = RegistryState::new(&globals);
    let output_state = OutputState::new(&globals, &qh);
    let seat_state = SeatState::new(&globals, &qh);
    let compositor =
        CompositorState::bind(&globals, &qh).map_err(|e| format!("no wl_compositor: {e}"))?;
    let shm = Shm::bind(&globals, &qh).map_err(|e| format!("no wl_shm: {e}"))?;
    let layer_shell =
        LayerShell::bind(&globals, &qh).map_err(|e| format!("no zwlr_layer_shell_v1: {e}"))?;

    let initial_size = (360u32, 118u32);
    let wl_surf = compositor.create_surface(&qh);
    let layer = layer_shell.create_layer_surface(
        &qh,
        wl_surf.clone(),
        Layer::Overlay,
        Some(config.app_id.as_str()),
        None,
    );
    layer.set_anchor(Anchor::BOTTOM);
    layer.set_margin(0, 0, config.margin_bottom, 0);
    layer.set_exclusive_zone(-1);
    layer.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    layer.set_size(initial_size.0, initial_size.1);
    wl_surf.commit();

    let surface = layer.wl_surface().clone();
    let blur_mgr = globals
        .bind::<ExtBackgroundEffectManagerV1, VoiceWaylandState, ()>(&qh, 1..=1, ())
        .ok();
    let mut blur_surface = None;
    sync_surface_blur(
        config.blur,
        blur_mgr.as_ref(),
        &mut blur_surface,
        &compositor,
        &surface,
        initial_size,
        &qh,
    );
    if let Some(cb) = config.surface_hooks.on_created.as_mut() {
        cb(&surface, initial_size, 1);
    }

    let fonts = config.fonts.unwrap_or_else(load_system_fonts);
    let (anim, render_cache) = new_anim_and_cache();

    let mut event_loop: EventLoop<'static, VoiceWaylandState> =
        EventLoop::try_new().map_err(|e| format!("calloop init: {e}"))?;
    let loop_handle = event_loop.handle();

    let dup_fd = ipc_server
        .listener()
        .as_fd()
        .try_clone_to_owned()
        .map_err(|e| format!("dup voice ipc fd: {e}"))?;
    loop_handle
        .insert_source(
            Generic::new(dup_fd, Interest::READ, Mode::Level),
            |_, _, st| {
                drain_voice_ipc(st);
                Ok(PostAction::Continue)
            },
        )
        .map_err(|e| format!("insert voice ipc source: {e}"))?;

    loop_handle
        .insert_source(
            Timer::from_duration(Duration::from_millis(FRAME_TICK_MS)),
            |_, _, st| {
                tick_voice_runtime(st);
                if !st.quit && !st.frame_cb_armed {
                    present_voice_frame(st);
                }
                TimeoutAction::ToDuration(Duration::from_millis(FRAME_TICK_MS))
            },
        )
        .map_err(|e| format!("insert voice tick timer: {e}"))?;

    if let Some(host_rx) = config.host_rx {
        loop_handle
            .insert_source(host_rx, |ev, _, st| {
                if let ChannelEvent::Msg(sig) = ev {
                    handle_voice_host_signal(st, sig);
                }
            })
            .map_err(|e| format!("insert voice host channel: {e}"))?;
    }

    WaylandSource::new(conn.clone(), event_queue)
        .insert(loop_handle)
        .map_err(|e| format!("insert wayland source: {e}"))?;

    let mut state = VoiceWaylandState {
        conn: conn.clone(),
        registry,
        output_state,
        seat_state,
        shm,
        compositor,
        qh,
        surface,
        layer,
        pool: None,
        slot_capacity: 0,
        halves: [None, None],
        retired: Vec::new(),
        attached: usize::MAX,
        logical_size: initial_size,
        scale: 1,
        configured: false,
        frame_cb_armed: false,
        blur_enabled: config.blur,
        blur_mgr,
        blur_surface,
        surface_hooks: config.surface_hooks,
        keyboard: None,
        pointer: None,
        touch: None,
        modifiers: Modifiers::default(),
        pointer_pos: (0.0, 0.0),
        hovered_action: VoiceChipAction::None,
        active_touch: None,
        fonts,
        theme: config.theme,
        opacity: config.opacity,
        anim,
        render_cache,
        runtime,
        ipc_server: Some(ipc_server),
        start_instant: Instant::now(),
        fatal_deadline: None,
        prewarmed_fonts: false,
        quit: false,
    };

    let _ = state.conn.flush();
    while !state.quit {
        event_loop
            .dispatch(None, &mut state)
            .map_err(|e| format!("calloop dispatch: {e}"))?;
    }

    opencoder::stop(&mut state.runtime);
    destroy_voice_surface(&mut state);
    state.ipc_server = None;
    let _ = state.conn.flush();
    Ok(0)
}
