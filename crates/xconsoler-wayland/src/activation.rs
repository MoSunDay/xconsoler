//! Wayland `xdg-activation-v1` token acquisition bound to the live input
//! serial and surface of the popup.
//!
//! Pure-functional protocol helper shared by standalone `xconsoler` and
//! embedded hosts (`linuxrui`'s `m0-xconsoler`). Requests a fresh one-shot
//! token on `Enter`/click using the exact `wl_seat` + `last_input_serial` +
//! `wl_surface` that triggered the launch, with a bounded [`TOKEN_DEADLINE`]
//! so compositors without `xdg-activation-v1` degrade cleanly without hanging.

use std::time::Duration;

use calloop::RegistrationToken;
use wayland_client::globals::GlobalList;
use wayland_client::protocol::{wl_seat, wl_surface};
use wayland_client::QueueHandle;
use wayland_protocols::xdg::activation::v1::client::{
    xdg_activation_token_v1::XdgActivationTokenV1, xdg_activation_v1::XdgActivationV1,
};

use crate::runner_state::WaylandState;

/// Maximum wait for `xdg_activation_token_v1.done` before falling back to a
/// forwarded/tokenless launch.
pub const TOKEN_DEADLINE: Duration = Duration::from_millis(120);

/// Pure policy decision for whether a launch should request a fresh token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenDecision {
    /// Ask the compositor for a fresh token bound to `serial`.
    RequestFresh { serial: u32 },
    /// Skip fresh request; `reason` diagnoses why (never a fatal error).
    Omit { reason: &'static str },
}

/// Pure decision function over protocol availability, in-flight state, and
/// input serial presence.
pub fn decide(manager_bound: bool, busy: bool, serial: Option<u32>) -> TokenDecision {
    match (manager_bound, busy, serial) {
        (false, _, _) => TokenDecision::Omit {
            reason: "no-xdg-activation",
        },
        (true, true, _) => TokenDecision::Omit {
            reason: "request-in-flight",
        },
        (true, false, None) => TokenDecision::Omit {
            reason: "no-input-serial",
        },
        (true, false, Some(serial)) => TokenDecision::RequestFresh { serial },
    }
}

/// Live `xdg-activation-v1` protocol state owned by [`WaylandState`].
#[derive(Default)]
pub struct ActivationDriver {
    pub manager: Option<XdgActivationV1>,
    pub pending: Option<XdgActivationTokenV1>,
    pub deadline_timer: Option<RegistrationToken>,
}

/// Bind `xdg_activation_v1` (v1) if advertised by the compositor.
pub fn bind(globals: &GlobalList, qh: &QueueHandle<WaylandState>) -> ActivationDriver {
    let manager = globals
        .bind::<XdgActivationV1, WaylandState, ()>(qh, 1..=1, ())
        .ok();
    ActivationDriver {
        manager,
        pending: None,
        deadline_timer: None,
    }
}

/// True while a compositor token request is in flight.
pub fn is_pending(driver: &ActivationDriver) -> bool {
    driver.pending.is_some()
}

/// Issue a fresh `xdg_activation_token_v1` request tied to `(surface, seat, serial)`.
/// Returns `true` when the request was committed and parked as pending.
pub fn request_token(
    driver: &mut ActivationDriver,
    surface: &wl_surface::WlSurface,
    seat: &wl_seat::WlSeat,
    serial: u32,
    qh: &QueueHandle<WaylandState>,
) -> bool {
    if driver.pending.is_some() {
        return false;
    }
    let Some(manager) = driver.manager.as_ref() else {
        return false;
    };
    let token = manager.get_activation_token(qh, ());
    token.set_serial(serial, seat);
    token.set_surface(surface);
    token.commit();
    driver.pending = Some(token);
    true
}

/// Destroy any in-flight `xdg_activation_token_v1` proxy and return its
/// deadline timer registration token (if armed) so the caller can cancel it.
pub fn finish_pending(driver: &mut ActivationDriver) -> Option<RegistrationToken> {
    if let Some(tok) = driver.pending.take() {
        tok.destroy();
    }
    driver.deadline_timer.take()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decide_covers_all_token_states() {
        assert_eq!(
            decide(false, false, Some(42)),
            TokenDecision::Omit {
                reason: "no-xdg-activation"
            }
        );
        assert_eq!(
            decide(true, true, Some(42)),
            TokenDecision::Omit {
                reason: "request-in-flight"
            }
        );
        assert_eq!(
            decide(true, false, None),
            TokenDecision::Omit {
                reason: "no-input-serial"
            }
        );
        assert_eq!(
            decide(true, false, Some(42)),
            TokenDecision::RequestFresh { serial: 42 }
        );
    }
}
