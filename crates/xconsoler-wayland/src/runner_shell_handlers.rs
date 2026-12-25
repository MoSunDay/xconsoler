//! Wayland shell, compositor, buffer-release, and `zwp_text_input_v3`
//! protocol handlers for [`WaylandState`].

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use smithay_client_toolkit::compositor::CompositorHandler;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::SeatState;
use smithay_client_toolkit::shell::wlr_layer::{
    LayerShellHandler, LayerSurface, LayerSurfaceConfigure,
};
use smithay_client_toolkit::shell::xdg::window::{
    Window as XdgWindow, WindowConfigure, WindowHandler,
};
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_output, delegate_pointer,
    delegate_registry, delegate_seat, delegate_shm, delegate_touch, delegate_xdg_shell,
    delegate_xdg_window, registry_handlers,
};
use wayland_client::protocol::{wl_buffer, wl_output, wl_surface};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    zwp_text_input_v3::{self, ZwpTextInputV3},
};
use wayland_protocols::xdg::activation::v1::client::{
    xdg_activation_token_v1::{self, XdgActivationTokenV1},
    xdg_activation_v1::{self, XdgActivationV1},
};

use xconsoler_core::app as core_app;
use xconsoler_core::ime::ImeState;
use xconsoler_core::input::ImeEvent;
use xconsoler_core::state::Mode;

use crate::backdrop;
use crate::ime as wl_ime;
use crate::runner_state::{
    clear_frame_pending, complete_pending_activation, handle_ime_event, request_quit, WaylandState,
};
use crate::surface;

impl CompositorHandler for WaylandState {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if *surface == self.popup.surface
            && surface::apply_scale(&mut self.popup, new_factor, &mut self.surface_hooks)
        {
            clear_frame_pending(self);
            self.dirty = true;
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _: u32,
    ) {
        if *surface == self.popup.surface {
            self.popup.frame_cb_armed = false;
            clear_frame_pending(self);
        }
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for WaylandState {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl ShmHandler for WaylandState {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl LayerShellHandler for WaylandState {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        if backdrop::is_backdrop_layer(self.backdrop.as_ref(), layer) {
            backdrop::destroy_backdrop(&mut self.backdrop);
            return;
        }
        request_quit(self, 0);
    }

    fn configure(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        if backdrop::is_backdrop_layer(self.backdrop.as_ref(), layer) {
            if let Some(b) = self.backdrop.as_mut() {
                if backdrop::configure_backdrop_with_cutout(
                    b,
                    &self.compositor,
                    configure.new_size.0,
                    configure.new_size.1,
                    self.popup.logical_size,
                    self.popup.margin_top,
                    qh,
                ) {
                    let _ = conn.flush();
                }
            }
            return;
        }
        let first_cfg = !self.popup.configured;
        let resized = surface::apply_configure(
            &mut self.popup,
            configure.new_size.0,
            configure.new_size.1,
            &mut self.surface_hooks,
        );
        if resized {
            surface::sync_blur(&mut self.popup, &self.compositor, qh);
        }
        if first_cfg || resized {
            clear_frame_pending(self);
            self.dirty = true;
        }
    }
}

impl WindowHandler for WaylandState {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &XdgWindow) {
        request_quit(self, 0);
    }

    fn configure(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        _: &XdgWindow,
        configure: WindowConfigure,
        _: u32,
    ) {
        let w = configure.new_size.0.map(|v| v.get()).unwrap_or(0);
        let h = configure.new_size.1.map(|v| v.get()).unwrap_or(0);
        let first_cfg = !self.popup.configured;
        let resized = surface::apply_configure(&mut self.popup, w, h, &mut self.surface_hooks);
        if resized {
            surface::sync_blur(&mut self.popup, &self.compositor, qh);
        }
        if first_cfg || resized {
            clear_frame_pending(self);
            self.dirty = true;
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, Arc<AtomicBool>> for WaylandState {
    fn event(
        _state: &mut Self,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        free: &Arc<AtomicBool>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            free.store(true, Ordering::SeqCst);
        }
    }
}

impl Dispatch<XdgActivationV1, ()> for WaylandState {
    fn event(
        _: &mut Self,
        _: &XdgActivationV1,
        _: xdg_activation_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgActivationTokenV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = event {
            if state.activation.pending.as_ref() == Some(proxy) {
                complete_pending_activation(state, Some(token));
            }
        }
    }
}

impl Dispatch<ZwpTextInputManagerV3, ()> for WaylandState {
    fn event(
        _: &mut Self,
        _: &ZwpTextInputManagerV3,
        _: wayland_protocols::wp::text_input::zv3::client::zwp_text_input_manager_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpTextInputV3, ()> for WaylandState {
    fn event(
        state: &mut Self,
        proxy: &ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.ime_driver.text_input.as_ref() != Some(proxy) {
            return;
        }
        match event {
            zwp_text_input_v3::Event::Enter { surface } => {
                if surface == state.popup.surface {
                    state.ime_committed_on_leave = false;
                    let caret = state
                        .popup
                        .slot_scenes
                        .get(state.popup.attached)
                        .and_then(Option::as_ref)
                        .unwrap_or(&state.scene)
                        .caret_rect;
                    wl_ime::on_enter(&mut state.ime_driver, proxy, caret);
                }
            }
            zwp_text_input_v3::Event::Leave { surface } => {
                if surface != state.popup.surface {
                    return;
                }
                let (next_ime, committed) =
                    wl_ime::on_leave(&mut state.ime_driver, proxy, &state.view.ime);
                state.view.ime = next_ime;
                if let Some(text) = committed {
                    state.ime_committed_on_leave = true;
                    let _ = core_app::apply_ime(
                        &mut state.app,
                        &ImeState::default(),
                        &ImeEvent::Commit(text),
                    );
                    xconsoler_cui::views::sync_scroll_offset(
                        &state.app,
                        &mut state.view,
                        &state.theme,
                    );
                    state.dirty = true;
                }
            }
            zwp_text_input_v3::Event::PreeditString {
                text,
                cursor_begin,
                cursor_end,
            } => wl_ime::stage_preedit(&mut state.ime_driver, text, cursor_begin, cursor_end),
            zwp_text_input_v3::Event::CommitString { text } => {
                wl_ime::stage_commit(&mut state.ime_driver, text);
            }
            zwp_text_input_v3::Event::DeleteSurroundingText {
                before_length,
                after_length,
            } => wl_ime::stage_delete_surrounding(&mut state.ime_driver, before_length, after_length),
            zwp_text_input_v3::Event::Done { serial } => {
                let Some(batch) = wl_ime::finish_done_with_serial(&mut state.ime_driver, serial)
                else {
                    return;
                };
                if let Some((before, after)) = batch.delete_surrounding {
                    apply_delete_surrounding_to_app(state, before, after);
                }
                for ev in &batch.events {
                    handle_ime_event(state, ev);
                }
            }
            _ => {}
        }
    }
}

fn apply_delete_surrounding_to_app(st: &mut WaylandState, before: u32, after: u32) {
    match &mut st.app.mode {
        Mode::Normal => {
            let (s, c) = wl_ime::apply_delete_surrounding(&st.app.input, st.app.caret, before, after);
            st.app.input = s;
            st.app.caret = c;
            st.app.cursor = 0;
            st.app.status = None;
            st.view.scroll_offset = 0;
            st.dirty = true;
        }
        Mode::Settings(s) => {
            if let Some(form) = s.form.as_mut() {
                let (txt, c) = wl_ime::apply_delete_surrounding(&form.input, form.caret, before, after);
                form.input = txt;
                form.caret = c;
                st.dirty = true;
            }
        }
    }
}

impl ProvidesRegistryState for WaylandState {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(WaylandState);
delegate_compositor!(WaylandState);
delegate_output!(WaylandState);
delegate_shm!(WaylandState);
delegate_layer!(WaylandState);
delegate_seat!(WaylandState);
delegate_keyboard!(WaylandState);
delegate_pointer!(WaylandState);
delegate_touch!(WaylandState);
delegate_xdg_shell!(WaylandState);
delegate_xdg_window!(WaylandState);
crate::delegate_viewporter!(WaylandState);
crate::delegate_background_effect!(WaylandState);
