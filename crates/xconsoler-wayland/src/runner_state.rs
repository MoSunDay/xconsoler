//! Event-loop runtime state and pure state transitions for the Wayland CUI
//! launcher (`WaylandState`), separated from SCTK protocol boilerplate in
//! [`crate::runner_handlers`].

use std::path::PathBuf;
use std::time::Duration;

use calloop::channel::Sender;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{LoopHandle, RegistrationToken};
use smithay_client_toolkit::compositor::CompositorState;
use smithay_client_toolkit::output::OutputState;
use smithay_client_toolkit::registry::RegistryState;
use smithay_client_toolkit::seat::keyboard::{Modifiers, RepeatInfo};
use smithay_client_toolkit::seat::SeatState;
use smithay_client_toolkit::shm::Shm;
use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_seat, wl_surface, wl_touch};
use wayland_client::{Connection, QueueHandle};
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;

use xconsoler_core::app as core_app;
use xconsoler_core::clipboard;
use xconsoler_core::hooks::{AppCandidateMeta, PlatformHooks};
use xconsoler_core::ime::{self as core_ime, DismissOutcome};
use xconsoler_core::input::{ImeEvent, KeyPress};
use xconsoler_core::platform::Platform;
use xconsoler_core::state::App;
use xconsoler_cui::{
    apply_focus_change, apply_ipc_intent, apply_key_press, apply_paste as cui_apply_paste,
    build_scene, CuiFontStack, CuiScene, CuiTheme, CuiViewState,
};

use crate::activation::ActivationDriver;
use crate::async_exec::{ExecFinished, ExecSnapshot};
use crate::backdrop::BackdropSurface;
use crate::ime::{self as wl_ime, ImeDriver};
use crate::keyboard::KeyboardAction;
use crate::pointer;
pub use crate::runner_exec::{complete_pending_activation, dispatch_execute};
use crate::singleton::{IpcRequest, Owner};
use crate::surface::{self, PopupSurface, PresentOutcome, SurfaceHooks};

/// External live-reload messages pushed into the `calloop` loop by a host
/// (e.g. `linuxrui` `config.toml` `inotify` watcher in `04-2`).
pub enum HostSignal {
    ReloadTheme { theme: CuiTheme, blur: bool },
    ReloadFonts(CuiFontStack),
    UpdateApps(Vec<AppCandidateMeta>),
    Dismiss,
}

/// Optional host callback producing an `xdg-activation-v1` token right before
/// launching an application (hooked by `linuxrui` in `04-3`).
pub type ActivationTokenFn =
    Box<dyn FnMut(&wl_surface::WlSurface, Option<&wl_seat::WlSeat>, Option<u32>) -> Option<String>>;

/// Complete Wayland + CUI state owned by the `calloop` runner.
pub struct WaylandState {
    pub conn: Connection,
    pub registry: RegistryState,
    pub output_state: OutputState,
    pub seat_state: SeatState,
    pub shm: Shm,
    pub compositor: CompositorState,
    pub qh: QueueHandle<WaylandState>,
    pub popup: PopupSurface,
    pub viewporter: Option<WpViewporter>,
    pub backdrop: Option<BackdropSurface>,
    pub activation: ActivationDriver,
    pub ime_driver: ImeDriver,
    pub seat: Option<wl_seat::WlSeat>,
    pub keyboard: Option<wl_keyboard::WlKeyboard>,
    pub pointer: Option<wl_pointer::WlPointer>,
    pub touch: Option<wl_touch::WlTouch>,
    pub modifiers: Modifiers,
    pub last_input_serial: Option<u32>,
    pub pointer_on_popup: bool,
    pub pointer_on_backdrop: bool,
    pub pointer_pos: (f32, f32),
    pub active_touch: Option<(i32, bool, f32, f32)>,
    pub keyboard_focus: bool,
    pub had_keyboard_focus: bool,
    pub ime_committed_on_leave: bool,
    pub repeat_info: RepeatInfo,
    pub pending_exec_snapshot: Option<ExecSnapshot>,
    pub app: App,
    pub view: CuiViewState,
    pub scene: CuiScene,
    pub fonts: CuiFontStack,
    pub theme: CuiTheme,
    pub hooks: PlatformHooks,
    pub surface_hooks: SurfaceHooks,
    pub on_activation: Option<ActivationTokenFn>,
    pub platform: Platform,
    pub store_path: PathBuf,
    pub close_on_focus_loss: bool,
    pub forwarded_token: Option<String>,
    pub singleton_owner: Option<Owner>,
    pub loop_handle: LoopHandle<'static, WaylandState>,
    pub repeat_timer: Option<(u32, RegistrationToken)>,
    pub exec_tx: Sender<ExecFinished>,
    pub paste_tx: Sender<String>,
    pub exec_in_flight: bool,
    pub paste_in_flight: bool,
    pub dirty: bool,
    pub first_frame: bool,
    pub frame_pending: bool,
    pub frame_watchdog: Option<RegistrationToken>,
    pub quit_code: Option<i32>,
}

/// Clear `frame_pending` and cancel any armed vsync watchdog timer.
pub fn clear_frame_pending(st: &mut WaylandState) {
    st.frame_pending = false;
    if let Some(tok) = st.frame_watchdog.take() {
        st.loop_handle.remove(tok);
    }
}

fn arm_frame_watchdog(st: &mut WaylandState) {
    if st.frame_watchdog.is_some() {
        return;
    }
    if let Ok(tok) = st
        .loop_handle
        .insert_source(Timer::from_duration(Duration::from_millis(100)), |_, _, st| {
            st.frame_watchdog = None;
            st.frame_pending = false;
            render_if_dirty(st);
            TimeoutAction::Drop
        })
    {
        st.frame_watchdog = Some(tok);
    }
}

/// Request clean exit once (`quit_code` is sticky so shutdown cannot be cancelled).
pub fn request_quit(st: &mut WaylandState, code: i32) {
    crate::runner_exec::cancel_pending_activation(st);
    if st.quit_code.is_none() {
        st.quit_code = Some(code);
    }
}

/// Rebuild the CUI scene, sync IME cursor rectangle, and paint into a free
/// double-buffered `wl_shm` slot when dirty, configured, and paced to compositor
/// `wl_surface::frame` vsync callbacks.
pub fn render_if_dirty(st: &mut WaylandState) {
    if !st.dirty || !st.popup.configured || st.quit_code.is_some() {
        return;
    }
    if st.frame_pending && st.first_frame {
        // Guard against occluded/minimized/headless compositors that withhold
        // `wl_surface.frame`: recover cleanly after 100 ms without idle polling.
        arm_frame_watchdog(st);
        return;
    }
    if !surface::has_free_slot(&st.popup) {
        // Skip scene construction & rasterization when both SHM halves are
        // still held by the compositor; `wl_buffer.release` will repaint.
        let _ = st.conn.flush();
        return;
    }
    let next_scene = build_scene(&st.app, &st.view, &st.fonts, &st.theme);
    wl_ime::sync_cursor_rect(&mut st.ime_driver, next_scene.caret_rect);

    match surface::present_scene_owned(
        &mut st.popup,
        &st.compositor,
        &st.shm,
        next_scene,
        &st.fonts,
        st.first_frame,
        &st.qh,
        &mut st.surface_hooks,
    ) {
        Ok(PresentOutcome::Committed { .. }) => {
            st.dirty = false;
            if let Some(b) = st.backdrop.as_mut() {
                let _ = crate::backdrop::sync_backdrop_cutout(
                    b,
                    &st.compositor,
                    st.popup.logical_size,
                    st.popup.margin_top,
                    &st.qh,
                );
            }
            if st.first_frame {
                st.frame_pending = st.popup.frame_cb_armed;
            } else {
                // Pre-warm unloaded CJK fallback faces off-thread right after
                // Frame 1 maps so the first Chinese keystroke never stalls UI.
                st.fonts.prewarm_fallbacks();
            }
            st.first_frame = true;
            let _ = st.conn.flush();
        }
        Ok(PresentOutcome::Busy) => {
            // Keep dirty=true; wl_buffer.release callback will immediately repaint.
            let _ = st.conn.flush();
        }
        Err(e) => {
            eprintln!("xconsoler-wayland render error: {e}");
            request_quit(st, 1);
        }
    }
}

/// Apply one translated [`KeyboardAction`] without blocking the event loop
/// (clipboard reads run off-thread so slow clipboard owners never stall UI).
pub fn handle_keyboard_action(st: &mut WaylandState, act: KeyboardAction) {
    if st.quit_code.is_some() {
        return;
    }
    match act {
        KeyboardAction::Paste => {
            if st.paste_in_flight {
                return;
            }
            let tx = st.paste_tx.clone();
            let spawned = std::thread::Builder::new()
                .name("xc-wl-paste".to_string())
                .spawn(move || {
                    let text = std::panic::catch_unwind(|| {
                        clipboard::read_text().unwrap_or_default()
                    })
                    .unwrap_or_default();
                    let _ = tx.send(text);
                });
            if spawned.is_ok() {
                st.paste_in_flight = true;
            }
        }
        KeyboardAction::Key(kp) => handle_key_press(st, kp),
    }
}

/// Apply pasted clipboard text delivered asynchronously by the worker thread.
pub fn handle_paste_ready(st: &mut WaylandState, text: &str) {
    if st.quit_code.is_some() || text.is_empty() {
        return;
    }
    if cui_apply_paste(&mut st.app, text, st.platform, &st.store_path, &st.hooks) {
        xconsoler_cui::views::sync_scroll_offset(&st.app, &mut st.view, &st.theme);
        st.dirty = true;
    }
}

fn handle_key_press(st: &mut WaylandState, kp: KeyPress) {
    st.ime_committed_on_leave = false;
    let was_composing = core_ime::is_composing(&st.view.ime);
    let out = apply_key_press(
        &mut st.app,
        &mut st.view,
        kp,
        st.platform,
        &st.store_path,
        &st.hooks,
    );
    xconsoler_cui::views::sync_scroll_offset(&st.app, &mut st.view, &st.theme);
    if was_composing && !core_ime::is_composing(&st.view.ime) {
        wl_ime::reset_preedit(&mut st.ime_driver);
    }
    if matches!(st.app.mode, xconsoler_core::state::Mode::Settings(_))
        || kp.code == xconsoler_core::input::KeyCode::Esc
    {
        crate::runner_exec::cancel_pending_activation(st);
    }
    if out.dirty {
        st.dirty = true;
    }
    if out.trigger_execute {
        crate::runner_exec::dispatch_execute_mode(st, out.execute_selected);
    }
    if out.quit {
        request_quit(st, 0);
    }
}

/// Apply one [`ImeEvent`] to `(app, view.ime)`.
pub fn handle_ime_event(st: &mut WaylandState, event: &ImeEvent) {
    st.ime_committed_on_leave = false;
    let next = core_app::apply_ime(&mut st.app, &st.view.ime, event);
    let committed = matches!(event, ImeEvent::Commit(s) if !s.is_empty());
    if next != st.view.ime || committed {
        st.view.ime = next;
        if committed {
            xconsoler_cui::views::sync_scroll_offset(&st.app, &mut st.view, &st.theme);
        }
        st.dirty = true;
    }
}

/// Handle a keyboard focus transition while enforcing IME composition safety.
pub fn handle_focus_change(st: &mut WaylandState, has_focus: bool) {
    let had = st.had_keyboard_focus;
    st.keyboard_focus = has_focus;
    st.had_keyboard_focus = has_focus;
    if has_focus {
        st.ime_committed_on_leave = false;
    } else if st.ime_committed_on_leave {
        // `zwp_text_input_v3::Leave` just committed active preedit for this
        // paired focus-loss transition; keep the launcher open instead of
        // closing it on the immediately following `wl_keyboard::Leave`.
        st.ime_committed_on_leave = false;
        return;
    }
    let was_composing = core_ime::is_composing(&st.view.ime);
    let out = apply_focus_change(
        &mut st.app,
        &mut st.view,
        had,
        has_focus,
        st.close_on_focus_loss,
    );
    if was_composing && !core_ime::is_composing(&st.view.ime) {
        wl_ime::reset_preedit(&mut st.ime_driver);
        xconsoler_cui::views::sync_scroll_offset(&st.app, &mut st.view, &st.theme);
    }
    if out.dirty {
        st.dirty = true;
    }
    if out.quit {
        request_quit(st, 0);
    }
}

/// Apply one singleton socket [`IpcRequest`].
pub fn handle_ipc_request(st: &mut WaylandState, req: IpcRequest) {
    if let Some(tok) = req.token {
        st.forwarded_token = Some(tok);
    }
    let was_composing = core_ime::is_composing(&st.view.ime);
    let out = apply_ipc_intent(
        &mut st.app,
        &mut st.view,
        req.intent,
        st.platform,
        st.quit_code.is_some(),
    );
    if was_composing && !core_ime::is_composing(&st.view.ime) {
        wl_ime::reset_preedit(&mut st.ime_driver);
    }
    if matches!(st.app.mode, xconsoler_core::state::Mode::Settings(_)) {
        crate::runner_exec::cancel_pending_activation(st);
    }
    if out.dirty {
        st.dirty = true;
    }
    if out.quit {
        request_quit(st, 0);
    }
}

/// Apply one host live-reload [`HostSignal`].
pub fn handle_host_signal(st: &mut WaylandState, sig: HostSignal) {
    match sig {
        HostSignal::ReloadTheme { theme, blur } => {
            st.theme = theme;
            surface::set_blur_enabled(&mut st.popup, &st.compositor, blur, &st.qh);
            st.dirty = true;
        }
        HostSignal::ReloadFonts(fonts) => {
            st.fonts = fonts;
            surface::invalidate_damage(&mut st.popup);
            st.dirty = true;
        }
        HostSignal::UpdateApps(apps) => {
            xconsoler_core::state::set_apps(&mut st.app, apps);
            if matches!(st.app.mode, xconsoler_core::state::Mode::Normal)
                && st.app.palette.is_none()
                && !st.app.input.trim().is_empty()
            {
                st.dirty = true;
            }
        }
        HostSignal::Dismiss => request_quit(st, 0),
    }
}

/// Apply a backdrop outside click with IME protection.
pub fn handle_backdrop_click(st: &mut WaylandState) {
    match pointer::handle_backdrop_dismiss(&mut st.app, &mut st.view) {
        DismissOutcome::Close => request_quit(st, 0),
        DismissOutcome::CommitPreedit => {
            wl_ime::reset_preedit(&mut st.ime_driver);
            st.dirty = true;
        }
        DismissOutcome::KeepOpen => {}
    }
}
