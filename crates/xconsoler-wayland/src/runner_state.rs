//! Event-loop runtime state and pure state transitions for the Wayland CUI
//! launcher (`WaylandState`), separated from SCTK protocol boilerplate in
//! [`crate::runner_handlers`].

use std::path::PathBuf;

use calloop::channel::Sender;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{LoopHandle, RegistrationToken};
use smithay_client_toolkit::compositor::CompositorState;
use smithay_client_toolkit::output::OutputState;
use smithay_client_toolkit::registry::RegistryState;
use smithay_client_toolkit::seat::keyboard::Modifiers;
use smithay_client_toolkit::seat::SeatState;
use smithay_client_toolkit::shm::Shm;
use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_seat, wl_surface, wl_touch};
use wayland_client::{Connection, QueueHandle};
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;

use xconsoler_core::action::{self, Action};
use xconsoler_core::app as core_app;
use xconsoler_core::clipboard;
use xconsoler_core::hooks::{AppCandidateMeta, PlatformHooks};
use xconsoler_core::ime::{self, DismissOutcome, SubmitOutcome};
use xconsoler_core::input::{ImeEvent, KeyCode, KeyPress};
use xconsoler_core::platform::Platform;
use xconsoler_core::settings;
use xconsoler_core::settings_apply;
use xconsoler_core::state::{App, Mode};
use xconsoler_cui::{
    build_scene, measure_window_size, CuiFontStack, CuiScene, CuiTheme, CuiViewState,
};

use crate::activation::{self, ActivationDriver, TokenDecision};
use crate::async_exec::{self, ExecFinished};
use crate::backdrop::BackdropSurface;
use crate::ime::{self as wl_ime, ImeDriver};
use crate::keyboard::KeyboardAction;
use crate::pointer;
use crate::singleton::{self, IpcRequest, IpcResolution, Owner};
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
    pub exec_in_flight: bool,
    pub dirty: bool,
    pub first_frame: bool,
    pub quit_code: Option<i32>,
}

/// Request clean exit once (`quit_code` is sticky so shutdown cannot be cancelled).
pub fn request_quit(st: &mut WaylandState, code: i32) {
    if st.quit_code.is_none() {
        st.quit_code = Some(code);
    }
}

/// Rebuild the CUI scene, sync IME cursor rectangle, and paint into a free
/// double-buffered `wl_shm` slot when dirty and configured.
pub fn render_if_dirty(st: &mut WaylandState) {
    if !st.dirty || !st.popup.configured || st.quit_code.is_some() {
        return;
    }
    let (w, h) = measure_window_size(
        &st.app,
        &st.view.ime,
        st.view.logical_max_w,
        st.view.logical_max_h,
        &st.theme,
    );
    st.scene = build_scene(&st.app, &st.view, &st.fonts, &st.theme);
    debug_assert_eq!((st.scene.logical_w, st.scene.logical_h), (w, h));
    wl_ime::sync_cursor_rect(&mut st.ime_driver, st.scene.caret_rect);

    match surface::present_scene(
        &mut st.popup,
        &st.compositor,
        &st.scene,
        &st.fonts,
        &st.qh,
        &mut st.surface_hooks,
    ) {
        Ok(PresentOutcome::Committed { .. }) => {
            st.dirty = false;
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

/// Apply one translated [`KeyboardAction`] without blocking the event loop.
pub fn handle_keyboard_action(st: &mut WaylandState, act: KeyboardAction) {
    if st.quit_code.is_some() {
        return;
    }
    match act {
        KeyboardAction::Paste => {
            if let Ok(text) = clipboard::read_text() {
                if !text.is_empty() {
                    apply_paste(st, &text);
                    st.dirty = true;
                }
            }
        }
        KeyboardAction::Key(kp) => handle_key_press(st, kp),
    }
}

fn apply_paste(st: &mut WaylandState, text: &str) {
    match &mut st.app.mode {
        Mode::Normal => {
            core_app::apply_with_hooks(
                &mut st.app,
                Action::PasteText(text.to_string()),
                st.platform,
                &st.store_path,
                &st.hooks,
                None,
            );
        }
        Mode::Settings(s) => {
            **s = settings::insert_form_text(s, text);
        }
    }
}

fn handle_key_press(st: &mut WaylandState, kp: KeyPress) {
    // Protect active IME preedit on Esc / Enter before handing to xconsoler-core.
    if kp.code == KeyCode::Esc && ime::is_composing(&st.view.ime) {
        commit_active_preedit(st);
        st.dirty = true;
        return;
    }
    if kp.code == KeyCode::Enter {
        let preedit = st.view.ime.preedit.clone();
        let (next_ime, outcome) = ime::on_submit(&st.view.ime);
        st.view.ime = next_ime;
        if outcome == SubmitOutcome::CommitPreedit {
            if !preedit.is_empty() {
                let _ = core_app::apply_ime(
                    &mut st.app,
                    &ime::ImeState::default(),
                    &ImeEvent::Commit(preedit),
                );
            }
            st.dirty = true;
            return;
        }
    }

    if matches!(st.app.mode, Mode::Settings(_)) {
        settings_apply::apply(&mut st.app, kp, &st.store_path);
        st.dirty = true;
        if st.app.quit {
            request_quit(st, 0);
        }
        return;
    }

    let act = action::on_key(&st.app, kp);
    match act {
        Action::Execute => dispatch_execute(st),
        Action::QuickSelect(n) => {
            if st.app.palette.is_some() {
                core_app::apply_with_hooks(
                    &mut st.app,
                    Action::QuickSelect(n),
                    st.platform,
                    &st.store_path,
                    &st.hooks,
                    None,
                );
                st.dirty = true;
                if st.app.quit {
                    request_quit(st, 0);
                }
            } else if n > 0 {
                let idx = usize::from(n - 1);
                if idx < xconsoler_core::state::candidates(&st.app).len() {
                    st.app.cursor = idx;
                    dispatch_execute(st);
                }
            }
        }
        Action::Dismiss | Action::Quit | Action::ToggleBar => {
            request_quit(st, 0);
        }
        other => {
            core_app::apply_with_hooks(
                &mut st.app,
                other,
                st.platform,
                &st.store_path,
                &st.hooks,
                None,
            );
            st.dirty = true;
            if st.app.quit {
                request_quit(st, 0);
            }
        }
    }
}

/// Dispatch candidate/command execution off-thread (keeping `/settings` instant).
pub fn dispatch_execute(st: &mut WaylandState) {
    if st.app.input.trim().starts_with('/') {
        core_app::apply_with_hooks(
            &mut st.app,
            Action::Execute,
            st.platform,
            &st.store_path,
            &st.hooks,
            None,
        );
        st.view.scroll_offset = 0;
        st.dirty = true;
        return;
    }
    if st.exec_in_flight || activation::is_pending(&st.activation) {
        return;
    }
    if let TokenDecision::RequestFresh { serial } =
        activation::decide(st.activation.manager.is_some(), false, st.last_input_serial)
    {
        if let Some(seat) = st.seat.clone() {
            if activation::request_token(
                &mut st.activation,
                &st.popup.surface,
                &seat,
                serial,
                &st.qh,
            ) {
                let timer = Timer::from_duration(activation::TOKEN_DEADLINE);
                if let Ok(reg) = st.loop_handle.insert_source(timer, |_, _, state| {
                    complete_pending_activation(state, None);
                    TimeoutAction::Drop
                }) {
                    st.activation.deadline_timer = Some(reg);
                }
                st.app.status = Some((true, "running…".to_string()));
                st.dirty = true;
                let _ = st.conn.flush();
                return;
            }
        }
    }
    let token = fallback_activation_token(st);
    start_async_execute(st, token);
}

/// Complete a parked `xdg-activation-v1` token roundtrip (either `Done` or
/// deadline expiry) and launch off-thread with the resolved token.
pub fn complete_pending_activation(st: &mut WaylandState, fresh_token: Option<String>) {
    if !activation::is_pending(&st.activation) {
        return;
    }
    if let Some(reg) = activation::finish_pending(&mut st.activation) {
        st.loop_handle.remove(reg);
    }
    if st.quit_code.is_some() || st.exec_in_flight {
        return;
    }
    let token = fresh_token
        .filter(|t| !t.is_empty())
        .or_else(|| fallback_activation_token(st));
    start_async_execute(st, token);
    render_if_dirty(st);
}

fn start_async_execute(st: &mut WaylandState, token: Option<String>) {
    st.exec_in_flight = true;
    st.app.status = Some((true, "running…".to_string()));
    st.dirty = true;
    async_exec::spawn_execute(
        &st.app,
        st.platform,
        st.store_path.clone(),
        st.hooks.clone(),
        token,
        st.exec_tx.clone(),
    );
}

fn fallback_activation_token(st: &mut WaylandState) -> Option<String> {
    if let Some(cb) = st.on_activation.as_mut() {
        if let Some(tok) = cb(&st.popup.surface, st.seat.as_ref(), st.last_input_serial) {
            return Some(tok);
        }
    }
    st.forwarded_token.take()
}

fn commit_active_preedit(st: &mut WaylandState) {
    let pre = st.view.ime.preedit.clone();
    st.view.ime = ime::ImeState::default();
    if !pre.is_empty() {
        let _ = core_app::apply_ime(
            &mut st.app,
            &ime::ImeState::default(),
            &ImeEvent::Commit(pre),
        );
    }
}

/// Apply one [`ImeEvent`] to `(app, view.ime)`.
pub fn handle_ime_event(st: &mut WaylandState, event: &ImeEvent) {
    st.view.ime = core_app::apply_ime(&mut st.app, &st.view.ime, event);
    st.dirty = true;
}

/// Handle a keyboard focus transition while enforcing IME composition safety.
pub fn handle_focus_change(st: &mut WaylandState, has_focus: bool) {
    let had = st.had_keyboard_focus;
    st.keyboard_focus = has_focus;
    st.had_keyboard_focus = has_focus;
    let pre = st.view.ime.preedit.clone();
    let (next_ime, outcome) = ime::on_focus_loss(&st.view.ime, had, has_focus, st.close_on_focus_loss);
    st.view.ime = next_ime;
    match outcome {
        DismissOutcome::CommitPreedit => {
            if !pre.is_empty() {
                let _ = core_app::apply_ime(
                    &mut st.app,
                    &ime::ImeState::default(),
                    &ImeEvent::Commit(pre),
                );
            }
            st.dirty = true;
        }
        DismissOutcome::Close => request_quit(st, 0),
        DismissOutcome::KeepOpen => {}
    }
}

/// Apply one singleton socket [`IpcRequest`].
pub fn handle_ipc_request(st: &mut WaylandState, req: IpcRequest) {
    if let Some(tok) = req.token {
        st.forwarded_token = Some(tok);
    }
    match singleton::resolve_intent(req.intent, st.quit_code.is_some()) {
        IpcResolution::Dismiss { ime_safe } => {
            if ime_safe && ime::is_composing(&st.view.ime) {
                commit_active_preedit(st);
                st.dirty = true;
            } else {
                request_quit(st, 0);
            }
        }
        IpcResolution::OpenSettings => {
            st.app.palette = None;
            st.app.mode = Mode::Settings(Box::new(settings::new_for(st.platform)));
            st.view.scroll_offset = 0;
            st.dirty = true;
        }
        IpcResolution::ShowDedup | IpcResolution::Dropped => {}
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
            st.dirty = true;
        }
        HostSignal::UpdateApps(apps) => {
            xconsoler_core::state::set_apps(&mut st.app, apps);
            st.dirty = true;
        }
        HostSignal::Dismiss => request_quit(st, 0),
    }
}

/// Apply a backdrop outside click with IME protection.
pub fn handle_backdrop_click(st: &mut WaylandState) {
    match pointer::handle_backdrop_dismiss(&mut st.app, &mut st.view) {
        DismissOutcome::Close => request_quit(st, 0),
        DismissOutcome::CommitPreedit => st.dirty = true,
        DismissOutcome::KeepOpen => {}
    }
}
