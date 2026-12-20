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
use xconsoler_core::input::{ImeEvent, PointerButton, PointerEvent};
use xconsoler_cui::{
    apply_focus_change, apply_ipc_intent, apply_key_press, apply_paste, apply_pointer,
    measure_window_size,
};

use crate::keys::{is_repeatable_action, translate_winit_key, DesktopKeyAction};
use crate::runner::{
    position_top_centered, request_redraw_if_dirty, spawn_async_execute,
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
        self.scale = win.scale_factor();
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
        self.dirty = true;
        request_redraw_if_dirty(self);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: DesktopEvent) {
        match event {
            DesktopEvent::Ipc(req) => {
                let out = apply_ipc_intent(
                    &mut self.app,
                    &mut self.view,
                    req.intent,
                    self.cfg.platform,
                    self.quit_code.is_some(),
                );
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
                self.app.store = done.store;
                self.app.aliases = done.aliases;
                self.app.status = done.status;
                if done.clear_input {
                    self.app.input.clear();
                    self.app.caret = 0;
                    self.app.cursor = 0;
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
                self.scale = scale_factor;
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
                let dismiss_on_blur = self.cfg.close_on_focus_loss || self.cfg.overlay_mode;
                let out = apply_focus_change(
                    &mut self.app,
                    &mut self.view,
                    had,
                    has_focus,
                    dismiss_on_blur,
                );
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
                        self.dirty = true;
                        request_redraw_if_dirty(self);
                    }
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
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
                                self.paste_in_flight = true;
                                let proxy = self.proxy.clone();
                                std::thread::spawn(move || {
                                    let text = clipboard::read_text().unwrap_or_default();
                                    let _ = proxy.send_event(DesktopEvent::PasteReady(text));
                                });
                            }
                        }
                        DesktopKeyAction::Key(kp) => {
                            let out = apply_key_press(
                                &mut self.app,
                                &mut self.view,
                                kp,
                                self.cfg.platform,
                                &self.cfg.store_path,
                                &self.cfg.hooks,
                            );
                            if out.dirty {
                                self.dirty = true;
                            }
                            if out.trigger_execute {
                                spawn_async_execute(self);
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
                let lp = position.to_logical::<f32>(self.scale);
                self.cursor_logical = (lp.x, lp.y);
                let out = apply_pointer(
                    &mut self.app,
                    &mut self.view,
                    &self.scene,
                    &self.fonts,
                    &self.cfg.theme,
                    PointerEvent::Move { x: lp.x, y: lp.y },
                    self.cfg.platform,
                    &self.cfg.store_path,
                );
                if out.dirty {
                    self.dirty = true;
                    request_redraw_if_dirty(self);
                }
            }
            WindowEvent::CursorLeft { .. } => {
                let out = apply_pointer(
                    &mut self.app,
                    &mut self.view,
                    &self.scene,
                    &self.fonts,
                    &self.cfg.theme,
                    PointerEvent::Leave,
                    self.cfg.platform,
                    &self.cfg.store_path,
                );
                if out.dirty {
                    self.dirty = true;
                    request_redraw_if_dirty(self);
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                let (x, y) = self.cursor_logical;
                let out = apply_pointer(
                    &mut self.app,
                    &mut self.view,
                    &self.scene,
                    &self.fonts,
                    &self.cfg.theme,
                    PointerEvent::Down {
                        button: PointerButton::Left,
                        x,
                        y,
                    },
                    self.cfg.platform,
                    &self.cfg.store_path,
                );
                if out.dirty {
                    self.dirty = true;
                }
                if out.trigger_execute {
                    spawn_async_execute(self);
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
                let out = apply_pointer(
                    &mut self.app,
                    &mut self.view,
                    &self.scene,
                    &self.fonts,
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
