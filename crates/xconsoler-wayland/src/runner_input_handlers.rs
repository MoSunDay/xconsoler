//! Wayland seat, keyboard, pointer, and touch SCTK handlers for [`WaylandState`].

use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers};
use smithay_client_toolkit::seat::pointer::{
    PointerEvent as SctkPointerEvent, PointerEventKind, PointerHandler, BTN_LEFT, BTN_MIDDLE,
    BTN_RIGHT,
};
use smithay_client_toolkit::seat::touch::TouchHandler;
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_seat, wl_surface, wl_touch};
use wayland_client::{Connection, QueueHandle};

use xconsoler_core::input::{KeyKind, PointerButton, PointerEvent};

use crate::backdrop::{self, PointerRouting};
use crate::ime as wl_ime;
use crate::keyboard;
use crate::pointer;
use crate::runner_state::{
    dispatch_execute, handle_backdrop_click, handle_focus_change, handle_keyboard_action,
    render_if_dirty, request_quit, WaylandState,
};

impl SeatHandler for WaylandState {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        if self.seat.is_none() {
            self.seat = Some(seat.clone());
        }
        wl_ime::attach_seat(&mut self.ime_driver, &seat, qh);
    }
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        cap: Capability,
    ) {
        if self.seat.is_none() {
            self.seat = Some(seat.clone());
        }
        wl_ime::attach_seat(&mut self.ime_driver, &seat, qh);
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
        _: wl_seat::WlSeat,
        cap: Capability,
    ) {
        match cap {
            Capability::Keyboard => {
                if let Some(kb) = self.keyboard.take() {
                    kb.release();
                }
            }
            Capability::Pointer => {
                if let Some(p) = self.pointer.take() {
                    p.release();
                }
            }
            Capability::Touch => {
                if let Some(t) = self.touch.take() {
                    t.release();
                }
            }
            _ => {}
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for WaylandState {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        serial: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
        if *surface == self.popup.surface {
            self.last_input_serial = Some(serial);
            handle_focus_change(self, true);
            render_if_dirty(self);
        }
    }

    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _: u32,
    ) {
        if *surface == self.popup.surface {
            cancel_repeat(self);
            handle_focus_change(self, false);
            render_if_dirty(self);
        }
    }

    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        serial: u32,
        event: KeyEvent,
    ) {
        self.last_input_serial = Some(serial);
        cancel_repeat(self);
        let mods = keyboard::mods_from_sctk(self.modifiers);
        let raw = event.keysym.raw();
        let utf8 = event.utf8.as_deref();
        if let Some(act) = keyboard::translate_key(raw, utf8, mods, KeyKind::Press) {
            handle_keyboard_action(self, act);
            render_if_dirty(self);
            if let Some(rep_act) = keyboard::translate_key(raw, utf8, mods, KeyKind::Repeat) {
                start_repeat(self, event.raw_code, rep_act);
            }
        }
    }

    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        if self.repeat_timer.as_ref().is_some_and(|(code, _)| *code == event.raw_code) {
            cancel_repeat(self);
        }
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

impl PointerHandler for WaylandState {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[SctkPointerEvent],
    ) {
        for ev in events {
            let is_popup = ev.surface == self.popup.surface;
            let is_backdrop = backdrop::is_backdrop_surface(self.backdrop.as_ref(), &ev.surface);
            let is_press = matches!(ev.kind, PointerEventKind::Press { .. });
            match backdrop::route_pointer_event(is_popup, is_backdrop, is_press) {
                PointerRouting::DismissOutside => {
                    handle_backdrop_click(self);
                    continue;
                }
                PointerRouting::Ignore => {
                    if matches!(ev.kind, PointerEventKind::Leave { .. }) && is_popup {
                        self.pointer_on_popup = false;
                        apply_popup_pointer(self, PointerEvent::Leave);
                    }
                    continue;
                }
                PointerRouting::Popup => {}
            }
            let (x, y) = (ev.position.0 as f32, ev.position.1 as f32);
            self.pointer_pos = (x, y);
            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    self.pointer_on_popup = true;
                    apply_popup_pointer(self, PointerEvent::Move { x, y });
                }
                PointerEventKind::Leave { .. } => {
                    self.pointer_on_popup = false;
                    apply_popup_pointer(self, PointerEvent::Leave);
                }
                PointerEventKind::Press { button, serial, .. } => {
                    self.last_input_serial = Some(serial);
                    if let Some(btn) = map_button(button) {
                        apply_popup_pointer(self, PointerEvent::Down { button: btn, x, y });
                    }
                }
                PointerEventKind::Release { button, .. } => {
                    if let Some(btn) = map_button(button) {
                        apply_popup_pointer(self, PointerEvent::Up { button: btn, x, y });
                    }
                }
                PointerEventKind::Axis {
                    horizontal,
                    vertical,
                    ..
                } => {
                    let dy = if vertical.discrete != 0 {
                        vertical.discrete as f32
                    } else {
                        vertical.absolute as f32
                    };
                    let dx = if horizontal.discrete != 0 {
                        horizontal.discrete as f32
                    } else {
                        horizontal.absolute as f32
                    };
                    apply_popup_pointer(
                        self,
                        PointerEvent::Scroll {
                            delta_x: dx,
                            delta_y: dy,
                            x,
                            y,
                        },
                    );
                }
            }
        }
        render_if_dirty(self);
    }
}

impl TouchHandler for WaylandState {
    fn down(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        serial: u32,
        _: u32,
        surface: wl_surface::WlSurface,
        id: i32,
        pos: (f64, f64),
    ) {
        let is_popup = surface == self.popup.surface;
        let is_backdrop = backdrop::is_backdrop_surface(self.backdrop.as_ref(), &surface);
        match backdrop::route_pointer_event(is_popup, is_backdrop, true) {
            PointerRouting::DismissOutside => handle_backdrop_click(self),
            PointerRouting::Popup => {
                self.last_input_serial = Some(serial);
                let (x, y) = (pos.0 as f32, pos.1 as f32);
                self.active_touch = Some((id, true, x, y));
                apply_popup_pointer(
                    self,
                    PointerEvent::Down {
                        button: PointerButton::Left,
                        x,
                        y,
                    },
                );
            }
            PointerRouting::Ignore => {}
        }
        render_if_dirty(self);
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
        if let Some((tid, true, x, y)) = self.active_touch.take() {
            if tid == id {
                apply_popup_pointer(
                    self,
                    PointerEvent::Up {
                        button: PointerButton::Left,
                        x,
                        y,
                    },
                );
                render_if_dirty(self);
            }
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
        if let Some((tid, true, ref mut x, ref mut y)) = self.active_touch {
            if tid == id {
                *x = pos.0 as f32;
                *y = pos.1 as f32;
                let (lx, ly) = (*x, *y);
                apply_popup_pointer(self, PointerEvent::Move { x: lx, y: ly });
                render_if_dirty(self);
            }
        }
    }

    fn shape(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: i32, _: f64, _: f64) {}
    fn orientation(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch, _: i32, _: f64) {}
    fn cancel(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch) {
        self.active_touch = None;
    }
}

fn cancel_repeat(st: &mut WaylandState) {
    if let Some((_, tok)) = st.repeat_timer.take() {
        st.loop_handle.remove(tok);
    }
}

fn start_repeat(st: &mut WaylandState, raw_code: u32, act: keyboard::KeyboardAction) {
    let timer = Timer::from_duration(Duration::from_millis(350));
    if let Ok(tok) = st.loop_handle.insert_source(timer, move |_, _, state| {
        handle_keyboard_action(state, act);
        render_if_dirty(state);
        TimeoutAction::ToDuration(Duration::from_millis(40))
    }) {
        st.repeat_timer = Some((raw_code, tok));
    }
}

fn map_button(btn: u32) -> Option<PointerButton> {
    match btn {
        BTN_LEFT => Some(PointerButton::Left),
        BTN_RIGHT => Some(PointerButton::Right),
        BTN_MIDDLE => Some(PointerButton::Middle),
        _ => None,
    }
}

fn apply_popup_pointer(st: &mut WaylandState, ev: PointerEvent) {
    let out = pointer::apply_pointer(
        &mut st.app,
        &mut st.view,
        &st.scene,
        &st.fonts,
        &st.theme,
        ev,
        st.platform,
        &st.store_path,
    );
    if out.dirty {
        st.dirty = true;
    }
    if out.trigger_execute {
        dispatch_execute(st);
    }
    if out.quit {
        request_quit(st, 0);
    }
}
