//! Pure event-driven `calloop` runner (`run_overlay`) shared by standalone
//! `xconsoler` and embedded `linuxrui` (`m0-xconsoler`).
//!
//! Zero idle polling timers: wakes exclusively on Wayland socket events,
//! singleton IPC socket connections, background execution channel completions,
//! optional host hot-reload signals, and optional scripted `--inject-*` test
//! timers.

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::time::Duration;

use calloop::channel::{self, Channel, Event as ChannelEvent};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, LoopHandle};
use calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::compositor::CompositorState;
use smithay_client_toolkit::output::OutputState;
use smithay_client_toolkit::registry::RegistryState;
use smithay_client_toolkit::seat::keyboard::{Modifiers, RepeatInfo};
use smithay_client_toolkit::seat::SeatState;
use smithay_client_toolkit::shell::wlr_layer::LayerShell;
use smithay_client_toolkit::shm::Shm;
use wayland_client::globals::registry_queue_init;
use wayland_client::Connection;

use xconsoler_core::hooks::{self, AppCandidateMeta, PlatformHooks};
use xconsoler_core::platform::{self, Platform};
use xconsoler_core::settings;
use xconsoler_core::state::{self, Mode};
use xconsoler_core::storage;
use xconsoler_cui::{
    default_view_state, empty_scene, kanagawa_wave, load_system_fonts, measure_window_size,
    CuiFontStack, CuiTheme,
};

use crate::activation;
use crate::async_exec;
use crate::backdrop;
use crate::ime::{self as wl_ime, ImeDriver, InjectTextStep};
use crate::keyboard::{self, InjectKeyStep};
use crate::runner_state::{
    handle_focus_change, handle_host_signal, handle_ime_event, handle_ipc_request,
    handle_keyboard_action, render_if_dirty, request_quit, ActivationTokenFn, HostSignal,
    WaylandState,
};
use crate::singleton::{self, Owner};
use crate::surface::{self, SurfaceConfig, SurfaceHooks, SurfaceMode};

/// Complete startup configuration passed to [`run_overlay`].
pub struct RuntimeConfig {
    pub surface: SurfaceConfig,
    pub theme: CuiTheme,
    pub fonts: Option<CuiFontStack>,
    pub platform: Platform,
    pub store_path: PathBuf,
    pub hooks: PlatformHooks,
    pub surface_hooks: SurfaceHooks,
    pub on_activation: Option<ActivationTokenFn>,
    pub singleton_owner: Option<Owner>,
    pub close_on_focus_loss: bool,
    pub initial_settings: bool,
    pub initial_token: Option<String>,
    pub host_rx: Option<Channel<HostSignal>>,
    pub inject_keys: Option<String>,
    pub inject_text: Option<String>,
    pub inject_delay_ms: u64,
}

/// Construct a standalone [`RuntimeConfig`] using `kanagawa_wave` and default store path.
pub fn default_runtime_config(store_path: PathBuf) -> RuntimeConfig {
    let plat = platform::current();
    RuntimeConfig {
        surface: surface::default_surface_config(),
        theme: kanagawa_wave(),
        fonts: None,
        platform: plat,
        store_path,
        hooks: hooks::standalone_hooks(plat),
        surface_hooks: surface::noop_surface_hooks(),
        on_activation: None,
        singleton_owner: None,
        close_on_focus_loss: false,
        initial_settings: false,
        initial_token: std::env::var("XDG_ACTIVATION_TOKEN").ok(),
        host_rx: None,
        inject_keys: None,
        inject_text: None,
        inject_delay_ms: 80,
    }
}

/// Connect to Wayland, map the self-drawn CUI overlay (plus backdrop in
/// `Overlay` mode), run the zero-polling `calloop` event loop, and return the
/// exit code.
pub fn run_overlay(mut config: RuntimeConfig) -> Result<i32, String> {
    // Fail fast on malformed scripted injection specs before mapping a surface.
    let key_steps = match config.inject_keys.as_deref() {
        Some(spec) if !spec.trim().is_empty() => keyboard::parse_inject_keys(spec)?,
        _ => Vec::new(),
    };
    let text_steps = match config.inject_text.as_deref() {
        Some(spec) if !spec.trim().is_empty() => wl_ime::parse_inject_text(spec)?,
        _ => Vec::new(),
    };

    // Overlap system font discovery/mmap on a worker thread with Wayland
    // socket connection, registry roundtrip, and initial surface commit.
    let font_loader = config
        .fonts
        .take()
        .map_or_else(|| Some(std::thread::spawn(load_system_fonts)), |_| None);

    let conn = Connection::connect_to_env()
        .map_err(|e| format!("failed to connect Wayland display: {e}"))?;
    let (globals, event_queue) =
        registry_queue_init::<WaylandState>(&conn).map_err(|e| format!("wayland registry: {e}"))?;
    let qh = event_queue.handle();

    let registry = RegistryState::new(&globals);
    let output_state = OutputState::new(&globals, &qh);
    let seat_state = SeatState::new(&globals, &qh);
    let compositor =
        CompositorState::bind(&globals, &qh).map_err(|e| format!("no wl_compositor: {e}"))?;
    let shm = Shm::bind(&globals, &qh).map_err(|e| format!("no wl_shm: {e}"))?;

    let store = storage::load(&config.store_path);
    let mut app = state::new(store, true);
    let has_scripted_inject = !key_steps.is_empty() || !text_steps.is_empty();
    if has_scripted_inject {
        state::refresh_apps(&mut app, &config.hooks);
    }
    if config.initial_settings {
        app.mode = Mode::Settings(Box::new(settings::new_for(config.platform)));
    }
    let view = default_view_state(config.surface.max_size.0, config.surface.max_size.1);
    let initial = measure_window_size(
        &app,
        &view.ime,
        view.logical_max_w,
        view.logical_max_h,
        &config.theme,
    );
    config.surface.initial_size = initial;

    let viewporter = backdrop::bind_viewporter(&globals, &qh);
    let (pre_layer_shell, backdrop) = if config.surface.mode == SurfaceMode::Overlay {
        let ls = LayerShell::bind(&globals, &qh)
            .map_err(|e| format!("no zwlr_layer_shell_v1: {e}"))?;
        let bd = backdrop::create_backdrop(&compositor, &ls, &shm, viewporter.as_ref(), &qh).ok();
        (Some(ls), bd)
    } else {
        (None, None)
    };
    let (popup, _layer_shell) = surface::create_popup_surface_with_layer(
        &globals,
        &compositor,
        &shm,
        &config.surface,
        pre_layer_shell,
        &qh,
        &mut config.surface_hooks,
    )?;
    let _ = conn.flush();
    let fonts = match font_loader {
        Some(handle) => handle.join().unwrap_or_else(|_| load_system_fonts()),
        None => config.fonts.unwrap_or_else(load_system_fonts),
    };

    let activation = activation::bind(&globals, &qh);
    let mut ime_driver = ImeDriver::default();
    ime_driver.manager = wl_ime::bind_manager(&globals, &qh);
    // Defer seat adoption to `SeatHandler::new_capability` so we bind to the
    // seat that actually advertises Keyboard/Pointer/Touch instead of an empty
    // virtual seat.

    let mut event_loop: EventLoop<'static, WaylandState> =
        EventLoop::try_new().map_err(|e| format!("calloop init: {e}"))?;
    let loop_handle = event_loop.handle();

    let (exec_tx, exec_rx) = channel::channel();
    let (paste_tx, paste_rx) = channel::channel::<String>();
    let (apps_tx, apps_rx) = channel::channel::<Vec<AppCandidateMeta>>();
    if !has_scripted_inject {
        let list_apps = config.hooks.list_apps.clone();
        std::thread::spawn(move || {
            let apps = list_apps();
            let _ = apps_tx.send(apps);
        });
    }
    let mut state = WaylandState {
        conn: conn.clone(),
        registry,
        output_state,
        seat_state,
        shm,
        compositor,
        qh,
        popup,
        viewporter,
        backdrop,
        activation,
        ime_driver,
        seat: None,
        keyboard: None,
        pointer: None,
        touch: None,
        modifiers: Modifiers::default(),
        last_input_serial: None,
        pointer_on_popup: false,
        pointer_on_backdrop: false,
        pointer_pos: (0.0, 0.0),
        active_touch: None,
        keyboard_focus: false,
        had_keyboard_focus: false,
        ime_committed_on_leave: false,
        repeat_info: RepeatInfo::Repeat {
            rate: NonZeroU32::new(25).expect("non-zero repeat rate"),
            delay: 350,
        },
        pending_exec_snapshot: None,
        app,
        view,
        scene: empty_scene(initial.0, initial.1),
        fonts,
        theme: config.theme,
        hooks: config.hooks,
        surface_hooks: config.surface_hooks,
        on_activation: config.on_activation,
        platform: config.platform,
        store_path: config.store_path,
        close_on_focus_loss: config.close_on_focus_loss,
        forwarded_token: config.initial_token,
        singleton_owner: config.singleton_owner,
        loop_handle: loop_handle.clone(),
        repeat_timer: None,
        exec_tx,
        paste_tx,
        exec_in_flight: false,
        paste_in_flight: false,
        dirty: true,
        first_frame: false,
        frame_pending: false,
        frame_watchdog: None,
        quit_code: None,
    };

    WaylandSource::new(conn, event_queue)
        .insert(loop_handle.clone())
        .map_err(|e| format!("insert wayland source: {e}"))?;

    if let Some(owner) = state.singleton_owner.as_ref() {
        singleton::register_owner_source(&loop_handle, owner, |st| {
            let reqs = st
                .singleton_owner
                .as_ref()
                .map(singleton::drain_requests)
                .unwrap_or_default();
            for req in reqs {
                handle_ipc_request(st, req);
            }
        })?;
    }

    loop_handle
        .insert_source(exec_rx, |ev, _, st| {
            if let ChannelEvent::Msg(done) = ev {
                st.exec_in_flight = false;
                if async_exec::apply_exec_finished(&mut st.app, done) {
                    st.view.scroll_offset = 0;
                }
                st.dirty = true;
                if st.app.quit {
                    request_quit(st, 0);
                }
            }
        })
        .map_err(|e| format!("insert exec channel: {e}"))?;

    loop_handle
        .insert_source(paste_rx, |ev, _, st| {
            if let ChannelEvent::Msg(text) = ev {
                st.paste_in_flight = false;
                if !text.is_empty() {
                    crate::runner_state::handle_paste_ready(st, &text);
                }
            }
        })
        .map_err(|e| format!("insert paste channel: {e}"))?;

    loop_handle
        .insert_source(apps_rx, |ev, _, st| {
            if let ChannelEvent::Msg(apps) = ev {
                if !apps.is_empty() {
                    handle_host_signal(st, HostSignal::UpdateApps(apps));
                }
            }
        })
        .map_err(|e| format!("insert apps channel: {e}"))?;

    if let Some(host_rx) = config.host_rx {
        loop_handle
            .insert_source(host_rx, |ev, _, st| {
                if let ChannelEvent::Msg(sig) = ev {
                    handle_host_signal(st, sig);
                }
            })
            .map_err(|e| format!("insert host channel: {e}"))?;
    }

    if !key_steps.is_empty() {
        schedule_key_steps(&loop_handle, key_steps, config.inject_delay_ms)?;
    }
    if !text_steps.is_empty() {
        schedule_text_steps(&loop_handle, text_steps, config.inject_delay_ms)?;
    }

    let _ = state.conn.flush();
    while state.quit_code.is_none() {
        event_loop
            .dispatch(None, &mut state)
            .map_err(|e| format!("calloop dispatch: {e}"))?;
        render_if_dirty(&mut state);
    }

    if let Some(reg) = state.frame_watchdog.take() {
        state.loop_handle.remove(reg);
    }
    if let Some(reg) = activation::finish_pending(&mut state.activation) {
        state.loop_handle.remove(reg);
    }
    backdrop::destroy_backdrop(&mut state.backdrop);
    surface::destroy_popup_surface(&mut state.popup, &mut state.surface_hooks);
    let _ = state.conn.flush();
    Ok(state.quit_code.unwrap_or(0))
}

fn schedule_key_steps(
    handle: &LoopHandle<'_, WaylandState>,
    steps: Vec<InjectKeyStep>,
    base_delay_ms: u64,
) -> Result<(), String> {
    let mut at_ms = base_delay_ms;
    for step in steps {
        match step {
            InjectKeyStep::SleepMs(ms) => at_ms = at_ms.saturating_add(ms),
            InjectKeyStep::Action(act) => {
                let timer = Timer::from_duration(Duration::from_millis(at_ms));
                handle
                    .insert_source(timer, move |_, _, st| {
                        handle_keyboard_action(st, act);
                        render_if_dirty(st);
                        TimeoutAction::Drop
                    })
                    .map_err(|e| format!("inject key timer: {e}"))?;
                at_ms = at_ms.saturating_add(15);
            }
        }
    }
    Ok(())
}

fn schedule_text_steps(
    handle: &LoopHandle<'_, WaylandState>,
    steps: Vec<InjectTextStep>,
    base_delay_ms: u64,
) -> Result<(), String> {
    let mut at_ms = base_delay_ms;
    for step in steps {
        match step {
            InjectTextStep::SleepMs(ms) => at_ms = at_ms.saturating_add(ms),
            InjectTextStep::Ime(ev) => {
                let timer = Timer::from_duration(Duration::from_millis(at_ms));
                handle
                    .insert_source(timer, move |_, _, st| {
                        handle_ime_event(st, &ev);
                        render_if_dirty(st);
                        TimeoutAction::Drop
                    })
                    .map_err(|e| format!("inject text timer: {e}"))?;
                at_ms = at_ms.saturating_add(15);
            }
            InjectTextStep::FocusLoss => {
                let timer = Timer::from_duration(Duration::from_millis(at_ms));
                handle
                    .insert_source(timer, |_, _, st| {
                        st.had_keyboard_focus = true;
                        handle_focus_change(st, false);
                        render_if_dirty(st);
                        TimeoutAction::Drop
                    })
                    .map_err(|e| format!("inject focus-loss timer: {e}"))?;
                at_ms = at_ms.saturating_add(15);
            }
        }
    }
    Ok(())
}
