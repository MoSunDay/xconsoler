//! Per-session single-instance Unix socket IPC (`xc-ipc-1`) + `calloop`
//! wakeup registration for Linux Wayland.
//!
//! Core wire protocol & socket management live in [`xconsoler_core::ipc`] so
//! Linux Wayland and macOS/desktop share identical `--toggle`/`--dismiss`/`--settings`
//! semantics.

use std::os::fd::AsFd;

use calloop::generic::Generic;
use calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};

pub use xconsoler_core::ipc::{
    acquire, decode, default_socket_path, drain_requests, encode, intent_name, read_request,
    resolve_intent, send_if_running, socket_path, socket_path_with_prefix, Acquisition, Intent,
    IpcRequest, IpcResolution, Owner,
};

/// Register the session owner's listening socket into a `calloop` event loop
/// for zero-polling event-driven wakeup whenever a peer connects.
pub fn register_owner_source<D: 'static, F>(
    handle: &LoopHandle<'_, D>,
    owner: &Owner,
    mut on_readable: F,
) -> Result<RegistrationToken, String>
where
    F: FnMut(&mut D) + 'static,
{
    let dup = owner
        .listener
        .as_fd()
        .try_clone_to_owned()
        .map_err(|e| format!("dup singleton fd: {e}"))?;
    let source = Generic::new(dup, Interest::READ, Mode::Level);
    handle
        .insert_source(source, move |_, _, state| {
            on_readable(state);
            Ok(PostAction::Continue)
        })
        .map_err(|e| format!("insert singleton calloop source: {e}"))
}

#[cfg(test)]
mod tests;
