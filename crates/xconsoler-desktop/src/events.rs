//! `winit::application::ApplicationHandler` event routing for [`HostState`].
//!
//! Delegates 100% of keyboard, IME, paste, pointer, scroll, focus-loss, and
//! single-instance IPC transitions to [`xconsoler_cui::interaction`] so macOS
//! and Linux Wayland share identical UI interaction semantics.

use std::sync::Arc;

use softbuffer::{Context, Surface};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalSize};
use winit::event::{ElementState, Ime, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
use winit::window::{Window, WindowId, WindowLevel};

use xconsoler_core::app as core_app;
use xconsoler_core::clipboard;
use xconsoler_core::ime as core_ime;
use xconsoler_core::input::{ImeEvent, PointerButton, PointerEvent};
use xconsoler_core::state::Mode;
use xconsoler_core::storage;
use xconsoler_cui::{
    apply_focus_change, apply_ipc_intent, apply_key_press, apply_paste, apply_pointer_with_hooks,
    measure_window_size,
};

use crate::keys::{is_repeatable_action, translate_winit_key, DesktopKeyAction};
use crate::runner::{
    ensure_fonts_loaded, position_top_centered, request_redraw_if_dirty, spawn_async_execute,
    sync_window_geometry_and_paint, DesktopEvent, HostState,
};

impl ApplicationHandler<DesktopEvent> for HostState {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let (iw, ih) = measure_window_size(
            &self.app,
            &self.view.ime,
            self.view.logical_max_w,
            self.view.logical_max_h,
            &self.cfg.theme,
        );
        let mut attrs = Window::default_attributes()
            .with_title(self.cfg.title.clone())
            .with_inner_size(LogicalSize::new(iw, ih))
            .with_resizable(false)
            .with_active(true);
        if self.cfg.overlay_mode {
            attrs = attrs
                .with_decorations(false)
                .with_window_level(WindowLevel::AlwaysOnTop);
        }
        let Ok(win) = event_loop.create_window(attrs) else {
            self.quit_code = Some(1);
            event_loop.exit();
            return;
        };
        let win = Arc::new(win);
        self.scale = win.scale_factor().max(1.0);
        win.set_ime_allowed(true);
        if self.cfg.overlay_mode {
            position_top_centered(&win, iw, self.cfg.top_margin_px, self.scale);
        }
        let Ok(ctx) = Context::new(win.clone()) else {
            self.quit_code = Some(1);
            event_loop.exit();
            return;
        };
        let Ok(surface) = Surface::new(&ctx, win.clone()) else {
            self.quit_code = Some(1);
            event_loop.exit();
            return;
        };
        self.surface = Some(surface);
        self.window = Some(win);
        self.last_requested_logical = (iw, ih);
        // Join background font discovery right after window + surface creation
        // so OS window init and font discovery overlap in parallel.
        let _ = ensure_fonts_loaded(self);
        self.dirty = true;
        request_redraw_if_dirty(self);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: DesktopEvent) {
        match event {
            DesktopEvent::Ipc(req) => {
                let was_composing = core_ime::is_composing(&self.view.ime);
                let out = apply_ipc_intent(
                    &mut self.app,
                    &mut self.view,
                    req.intent,
                    self.cfg.platform,
                    self.quit_code.is_some(),
                );
                if was_composing && !core_ime::is_composing(&self.view.ime) {
                    if let Some(win) = self.window.as_ref() {
                        win.set_ime_allowed(false);
                        win.set_ime_allowed(true);
                    }
                }
                if out.dirty {
                    self.dirty = true;
                }
                if out.quit {
                    self.quit_code = Some(0);
                    event_loop.exit();
                    return;
                }
                if let Some(win) = self.window.as_ref() {
                    win.focus_window();
                }
            }
            DesktopEvent::Exec(done) => {
                self.exec_in_flight = false;
                if let Some(store) = done.full_store {
                    self.app.store = store;
                } else if let Some(entry) = done.recorded_history {
                    self.app
                        .store
                        .history
                        .retain(|h| !(h.alias == entry.alias && h.input_b64 == entry.input_b64));
                    self.app.store.history.insert(0, entry);
                    storage::trim_history(&mut self.app.store.history);
                }
                if let Some(aliases) = done.full_aliases {
                    self.app.aliases = aliases;
                }
                self.app.status = done.status;
                if done.clear_input
                    && matches!(self.app.mode, Mode::Normal)
                    && self.app.input == done.executed_input
                {
                    self.app.input.clear();
                    self.app.caret = 0;
                    self.app.cursor = 0;
                    self.view.scroll_offset = 0;
                }
                self.dirty = true;
                if done.quit {
                    self.quit_code = Some(0);
                    event_loop.exit();
                    return;
                }
            }
            DesktopEvent::AppsLoaded(apps) => {
                if !apps.is_empty() {
                    xconsoler_core::state::set_apps(&mut self.app, apps);
                    if matches!(self.app.mode, xconsoler_core::state::Mode::Normal)
                        && self.app.palette.is_none()
                        && !self.app.input.trim().is_empty()
                    {
                        self.dirty = true;
                    }
                }
            }
            DesktopEvent::PasteReady(text) => {
                self.paste_in_flight = false;
                if !text.is_empty()
                    && apply_paste(
                        &mut self.app,
                        &text,
                        self.cfg.platform,
                        &self.cfg.store_path,
                        &self.cfg.hooks,
                    )
                {
                    xconsoler_cui::views::sync_scroll_offset(
                        &self.app,
                        &mut self.view,
                        &self.cfg.theme,
                    );
                    self.dirty = true;
                }
            }
        }
        request_redraw_if_dirty(self);
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => {
                self.quit_code = Some(0);
                event_loop.exit();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.scale = scale_factor.max(1.0);
                self.last_ime_rect = None;
                if self.cfg.overlay_mode {
                    if let Some(win) = self.window.as_ref() {
                        position_top_centered(
                            win,
                            self.last_requested_logical.0,
                            self.cfg.top_margin_px,
                            self.scale,
                        );
                    }
                }
                self.dirty = true;
                request_redraw_if_dirty(self);
            }
            WindowEvent::Resized(PhysicalSize { width, height }) => {
                if self.dirty || self.last_window_physical != (width, height) {
                    if let Some(win) = self.window.as_ref() {
                        win.request_redraw();
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                sync_window_geometry_and_paint(self);
            }
            WindowEvent::ModifiersChanged(mods) => {
                self.modifiers = mods.state();
            }
            WindowEvent::Focused(has_focus) => {
                let had = self.had_focus;
                self.had_focus = has_focus;
                if has_focus {
                    self.ime_committed_on_disable = false;
                } else if self.ime_committed_on_disable {
                    self.ime_committed_on_disable = false;
                    return;
                }
                let was_composing = core_ime::is_composing(&self.view.ime);
                let out = apply_focus_change(
                    &mut self.app,
                    &mut self.view,
                    had,
                    has_focus,
                    self.cfg.close_on_focus_loss,
                );
                if was_composing && !core_ime::is_composing(&self.view.ime) {
                    if let Some(win) = self.window.as_ref() {
                        win.set_ime_allowed(false);
                        win.set_ime_allowed(true);
                    }
                    xconsoler_cui::views::sync_scroll_offset(
                        &self.app,
                        &mut self.view,
                        &self.cfg.theme,
                    );
                }
                if out.dirty {
                    self.dirty = true;
                }
                if out.quit {
                    self.quit_code = Some(0);
                    event_loop.exit();
                    return;
                }
                request_redraw_if_dirty(self);
            }
            WindowEvent::Ime(ime_ev) => {
                if matches!(ime_ev, Ime::Disabled) && core_ime::is_composing(&self.view.ime) {
                    let (next_ime, committed) = core_ime::take_commit(&self.view.ime, None);
                    self.view.ime = next_ime;
                    if !committed.is_empty() {
                        self.ime_committed_on_disable = true;
                        let _ = core_app::apply_ime(
                            &mut self.app,
                            &core_ime::ImeState::default(),
                            &ImeEvent::Commit(committed),
                        );
                        xconsoler_cui::views::sync_scroll_offset(
                            &self.app,
                            &mut self.view,
                            &self.cfg.theme,
                        );
                    }
                    self.dirty = true;
                    request_redraw_if_dirty(self);
                    return;
                }
                if matches!(ime_ev, Ime::Enabled | Ime::Preedit(_, _) | Ime::Commit(_)) {
                    self.ime_committed_on_disable = false;
                }
                let mapped = match ime_ev {
                    Ime::Preedit(text, cursor) if !text.is_empty() => {
                        Some(ImeEvent::Preedit { text, cursor })
                    }
                    Ime::Preedit(_, _) | Ime::Disabled => Some(ImeEvent::Cancel),
                    Ime::Commit(text) => Some(ImeEvent::Commit(text)),
                    Ime::Enabled => None,
                };
                if let Some(ev) = mapped {
                    let next = core_app::apply_ime(&mut self.app, &self.view.ime, &ev);
                    let committed = matches!(&ev, ImeEvent::Commit(s) if !s.is_empty());
                    if next != self.view.ime || committed {
                        self.view.ime = next;
                        if committed {
                            xconsoler_cui::views::sync_scroll_offset(
                                &self.app,
                                &mut self.view,
                                &self.cfg.theme,
                            );
                        }
                        self.dirty = true;
                        request_redraw_if_dirty(self);
                    }
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                self.ime_committed_on_disable = false;
                let unmod = event.key_without_modifiers();
                if let Some(act) = translate_winit_key(
                    &event.logical_key,
                    &unmod,
                    event.text.as_deref(),
                    self.modifiers,
                ) {
                    if event.repeat && !is_repeatable_action(act) {
                        return;
                    }
                    match act {
                        DesktopKeyAction::Paste => {
                            if !self.paste_in_flight {
                                let proxy = self.proxy.clone();
                                let spawned = std::thread::Builder::new()
                                    .name("xc-paste".to_string())
                                    .spawn(move || {
                                        let text = std::panic::catch_unwind(|| {
                                            clipboard::read_text().unwrap_or_default()
                                        })
                                        .unwrap_or_default();
                                        let _ = proxy.send_event(DesktopEvent::PasteReady(text));
                                    });
                                if spawned.is_ok() {
                                    self.paste_in_flight = true;
                                }
                            }
                        }
                        DesktopKeyAction::Key(kp) => {
                            let was_composing = core_ime::is_composing(&self.view.ime);
                            let out = apply_key_press(
                                &mut self.app,
                                &mut self.view,
                                kp,
                                self.cfg.platform,
                                &self.cfg.store_path,
                                &self.cfg.hooks,
                            );
                            if was_composing && !core_ime::is_composing(&self.view.ime) {
                                if let Some(win) = self.window.as_ref() {
                                    win.set_ime_allowed(false);
                                    win.set_ime_allowed(true);
                                }
                            }
                            xconsoler_cui::views::sync_scroll_offset(
                                &self.app,
                                &mut self.view,
                                &self.cfg.theme,
                            );
                            if out.dirty {
                                self.dirty = true;
                            }
                            if out.trigger_execute {
                                spawn_async_execute(self, out.execute_selected);
                            }
                            if out.quit {
                                self.quit_code = Some(0);
                                event_loop.exit();
                                return;
                            }
                        }
                    }
                    request_redraw_if_dirty(self);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let scale_int = (self.scale.round() as u32).clamp(1, 4) as f32;
                let (lx, ly) = (position.x as f32 / scale_int, position.y as f32 / scale_int);
                self.cursor_logical = (lx, ly);
                let _ = ensure_fonts_loaded(self);
                let Some(fonts) = self.fonts.as_ref() else {
                    return;
                };
                let out = apply_pointer_with_hooks(
                    &mut self.app,
                    &mut self.view,
                    &self.scene,
                    fonts,
                    &self.cfg.theme,
                    PointerEvent::Move { x: lx, y: ly },
                    self.cfg.platform,
                    &self.cfg.store_path,
                    &self.cfg.hooks,
                );
                if out.dirty {
                    self.dirty = true;
                    request_redraw_if_dirty(self);
                }
            }
            WindowEvent::CursorLeft { .. } => {
                let _ = ensure_fonts_loaded(self);
                let Some(fonts) = self.fonts.as_ref() else {
                    return;
                };
                let out = apply_pointer_with_hooks(
                    &mut self.app,
                    &mut self.view,
                    &self.scene,
                    fonts,
                    &self.cfg.theme,
                    PointerEvent::Leave,
                    self.cfg.platform,
                    &self.cfg.store_path,
                    &self.cfg.hooks,
                );
                if out.dirty {
                    self.dirty = true;
                    request_redraw_if_dirty(self);
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let mapped_btn = match button {
                    MouseButton::Left => Some(PointerButton::Left),
                    MouseButton::Right => Some(PointerButton::Right),
                    MouseButton::Middle => Some(PointerButton::Middle),
                    _ => None,
                };
                let Some(btn) = mapped_btn else {
                    return;
                };
                let (x, y) = self.cursor_logical;
                let pev = match state {
                    ElementState::Pressed => PointerEvent::Down { button: btn, x, y },
                    ElementState::Released => PointerEvent::Up { button: btn, x, y },
                };
                let was_composing = core_ime::is_composing(&self.view.ime);
                let _ = ensure_fonts_loaded(self);
                let Some(fonts) = self.fonts.as_ref() else {
                    return;
                };
                let out = apply_pointer_with_hooks(
                    &mut self.app,
                    &mut self.view,
                    &self.scene,
                    fonts,
                    &self.cfg.theme,
                    pev,
                    self.cfg.platform,
                    &self.cfg.store_path,
                    &self.cfg.hooks,
                );
                if was_composing && !core_ime::is_composing(&self.view.ime) {
                    if let Some(win) = self.window.as_ref() {
                        win.set_ime_allowed(false);
                        win.set_ime_allowed(true);
                    }
                }
                if out.dirty {
                    self.dirty = true;
                }
                if out.trigger_execute {
                    spawn_async_execute(self, out.execute_selected);
                }
                if out.quit {
                    self.quit_code = Some(0);
                    event_loop.exit();
                    return;
                }
                request_redraw_if_dirty(self);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (dy, discrete) = match delta {
                    MouseScrollDelta::LineDelta(_, y) => (-y, true),
                    MouseScrollDelta::PixelDelta(p) => {
                        (-(p.y as f32 / self.scale.max(1.0) as f32), false)
                    }
                };
                let (x, y) = self.cursor_logical;
                let _ = ensure_fonts_loaded(self);
                let Some(fonts) = self.fonts.as_ref() else {
                    return;
                };
                let out = apply_pointer_with_hooks(
                    &mut self.app,
                    &mut self.view,
                    &self.scene,
                    fonts,
                    &self.cfg.theme,
                    PointerEvent::Scroll {
                        delta_x: 0.0,
                        delta_y: dy,
                        discrete,
                        x,
                        y,
                    },
                    self.cfg.platform,
                    &self.cfg.store_path,
                    &self.cfg.hooks,
                );
                if out.dirty {
                    self.dirty = true;
                    request_redraw_if_dirty(self);
                }
            }
            _ => {}
        }
    }
}
