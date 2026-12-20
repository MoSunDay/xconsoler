//! Activation-token handoff and off-thread command/app execution helpers for
//! [`WaylandState`], split out of `runner_state.rs` so each module stays
//! focused and well under the 400-line ceiling.

use calloop::timer::{TimeoutAction, Timer};
use xconsoler_core::action::Action;
use xconsoler_core::app as core_app;

use crate::activation::{self, TokenDecision};
use crate::async_exec;
use crate::runner_state::{render_if_dirty, WaylandState};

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

/// Complete a parked `xdg-activation-v1` token roundtrip (`Done` or deadline)
/// and launch off-thread with the resolved token.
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
