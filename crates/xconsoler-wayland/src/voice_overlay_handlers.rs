//! SCTK Wayland protocol handlers for [`VoiceWaylandState`].

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use smithay_client_toolkit::compositor::CompositorHandler;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers};
use smithay_client_toolkit::seat::pointer::{
    PointerEvent as SctkPointerEvent, PointerEventKind, PointerHandler, BTN_LEFT,
};
use smithay_client_toolkit::seat::touch::TouchHandler;
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::wlr_layer::{
    LayerShellHandler, LayerSurface, LayerSurfaceConfigure,
};
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_output, delegate_pointer,
    delegate_registry, delegate_seat, delegate_shm, delegate_touch, registry_handlers,
};
use wayland_client::protocol::{wl_buffer, wl_keyboard, wl_output, wl_pointer, wl_seat, wl_surface, wl_touch};
use wayland_client::{Connection, Dispatch, QueueHandle};
use xkeysym::key;

use xconsoler_cui::voice::{hit_test_voice_chip, VoiceChipAction};

use crate::voice_overlay_state::{
    handle_voice_chip_action, min_voice_frame_interval, present_voice_frame, request_voice_quit,
    tick_voice_runtime, update_pointer_hover, VoiceWaylandState,
};

impl CompositorHandler for VoiceWaylandState {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if *surface == self.surface {
            let s = (new_factor.max(1) as u32).min(4);
            if s != self.scale {
                self.scale = s;
                self.frame_pending = false;
                if let Some(cb) = self.surface_hooks.on_resized.as_mut() {
                    cb(&self.surface, self.logical_size, self.scale);
                }
            }
        }
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _: u32,
    ) {
        if *surface == self.surface {
            self.frame_cb_armed = false;
            self.frame_pending = false;
            tick_voice_runtime(self);
            if !self.quit && self.last_frame_at.elapsed() >= min_voice_frame_interval(self) {
                present_voice_frame(self);
            }
        }
    }

    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for VoiceWaylandState {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl ShmHandler for VoiceWaylandState {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl LayerShellHandler for VoiceWaylandState {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        request_voice_quit(self);
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &LayerSurface,
        _configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        let first = !self.configured;
        self.configured = true;
        if first {
            present_voice_frame(self);
        }
    }
}

impl SeatHandler for VoiceWaylandState {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        cap: Capability,
    ) {
        let should_adopt = match self.seat.as_ref() {
            None => matches!(
                cap,
                Capability::Keyboard | Capability::Pointer | Capability::Touch
            ),
            Some(cur) if *cur != seat => {
                cap == Capability::Keyboard && self.keyboard.is_none()
            }
            _ => false,
        };
        if should_adopt {
            if self.seat.is_some() {
                release_voice_seat(self);
            }
            self.seat = Some(seat.clone());
        }
        if self.seat.as_ref() != Some(&seat) {
            return;
        }
        match cap {
            Capability::Keyboard if self.keyboard.is_none() => {
                self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
            }
            Capability::Pointer if self.pointer.is_none() => {
                self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
            }
            Capability::Touch if self.touch.is_none() => {
                self.touch = self.seat_state.get_touch(qh, &seat).ok();
            }
            _ => {}
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        cap: Capability,
    ) {
        if self.seat.as_ref() != Some(&seat) {
            return;
        }
        match cap {
            Capability::Keyboard => {
                if let Some(kb) = self.keyboard.take() {
                    kb.release();
                }
                self.modifiers = Modifiers::default();
            }
            Capability::Pointer => {
                if let Some(p) = self.pointer.take() {
                    p.release();
                }
                self.hovered_action = VoiceChipAction::None;
            }
            Capability::Touch => {
                if let Some(t) = self.touch.take() {
                    t.release();
                }
                self.active_touch = None;
                self.hovered_action = VoiceChipAction::None;
            }
            _ => {}
        }
    }
    fn remove_seat(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        if self.seat.as_ref() == Some(&seat) {
            release_voice_seat(self);
            if let Some(next_seat) = self.seat_state.seats().find(|s| *s != seat) {
                self.seat = Some(next_seat.clone());
                self.keyboard = self.seat_state.get_keyboard(qh, &next_seat, None).ok();
                self.pointer = self.seat_state.get_pointer(qh, &next_seat).ok();
                self.touch = self.seat_state.get_touch(qh, &next_seat).ok();
            }
        }
    }
}

impl KeyboardHandler for VoiceWaylandState {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
    }
    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
    }
    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        let sym = event.keysym.raw();
        let ctrl_k = self.modifiers.ctrl
            && (sym == key::k || sym == key::K || event.utf8.as_deref() == Some("\x0b"));
        if ctrl_k {
            handle_voice_chip_action(self, VoiceChipAction::Exit);
        } else if sym == key::Escape {
            handle_voice_chip_action(self, VoiceChipAction::Cancel);
        } else if sym == key::Return || sym == key::KP_Enter {
            handle_voice_chip_action(self, VoiceChipAction::Flush);
        }
    }
    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: KeyEvent,
    ) {
    }
    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        _: u32,
    ) {
        self.modifiers = modifiers;
    }
}

impl PointerHandler for VoiceWaylandState {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[SctkPointerEvent],
    ) {
        for ev in events {
            if ev.surface != self.surface {
                continue;
            }
            let (x, y) = (ev.position.0 as f32, ev.position.1 as f32);
            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    update_pointer_hover(self, x, y);
                }
                PointerEventKind::Leave { .. } => {
                    self.hovered_action = VoiceChipAction::None;
                }
                PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                    update_pointer_hover(self, x, y);
                    let action = self
                        .render_cache
                        .scene
                        .as_ref()
                        .map_or(VoiceChipAction::None, |s| hit_test_voice_chip(s, x, y));
                    handle_voice_chip_action(self, action);
                }
                _ => {}
            }
        }
    }
}

impl TouchHandler for VoiceWaylandState {
    fn down(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        _: u32,
        _: u32,
        surface: wl_surface::WlSurface,
        id: i32,
        pos: (f64, f64),
    ) {
        if surface == self.surface && self.active_touch.is_none() {
            let (x, y) = (pos.0 as f32, pos.1 as f32);
            self.active_touch = Some((id, x, y));
            update_pointer_hover(self, x, y);
        }
    }
    fn up(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        _: u32,
        _: u32,
        id: i32,
    ) {
        if self.active_touch.is_some_and(|(tid, ..)| tid == id) {
            if let Some((_, x, y)) = self.active_touch.take() {
                let action = self
                    .render_cache
                    .scene
                    .as_ref()
                    .map_or(VoiceChipAction::None, |s| hit_test_voice_chip(s, x, y));
                handle_voice_chip_action(self, action);
            }
            self.hovered_action = VoiceChipAction::None;
        }
    }
    fn motion(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        _: u32,
        id: i32,
        pos: (f64, f64),
    ) {
        if let Some((tid, ref mut x, ref mut y)) = self.active_touch {
            if tid == id {
                *x = pos.0 as f32;
                *y = pos.1 as f32;
                let (lx, ly) = (*x, *y);
                update_pointer_hover(self, lx, ly);
            }
        }
    }
    fn shape(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: i32, _: f64, _: f64) {}
    fn orientation(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: i32, _: f64) {}
    fn cancel(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch) {
        self.active_touch = None;
        self.hovered_action = VoiceChipAction::None;
    }
}

fn release_voice_seat(st: &mut VoiceWaylandState) {
    if let Some(kb) = st.keyboard.take() {
        kb.release();
    }
    if let Some(p) = st.pointer.take() {
        p.release();
    }
    if let Some(t) = st.touch.take() {
        t.release();
    }
    st.modifiers = Modifiers::default();
    st.active_touch = None;
    st.hovered_action = VoiceChipAction::None;
    st.seat = None;
}

impl Dispatch<wl_buffer::WlBuffer, Arc<AtomicBool>> for VoiceWaylandState {
    fn event(
        _: &mut Self,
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

impl ProvidesRegistryState for VoiceWaylandState {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(VoiceWaylandState);
delegate_compositor!(VoiceWaylandState);
delegate_output!(VoiceWaylandState);
delegate_shm!(VoiceWaylandState);
delegate_layer!(VoiceWaylandState);
delegate_seat!(VoiceWaylandState);
delegate_keyboard!(VoiceWaylandState);
delegate_pointer!(VoiceWaylandState);
delegate_touch!(VoiceWaylandState);
crate::delegate_background_effect!(VoiceWaylandState);
