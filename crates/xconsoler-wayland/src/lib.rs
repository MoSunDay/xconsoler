//! Pure-Rust Wayland host layer for `xconsoler` (standalone & `linuxrui`
//! shared crate): single-instance Unix socket IPC, transparent click-outside
//! `xconsoler-dismiss` backdrop, double-buffered `wl_shm` Layer-Shell / XDG
//! surface management, full xkb/IME/pointer input pipeline, and zero-polling
//! `calloop` runner.

#![cfg(target_os = "linux")]

pub mod activation;
pub mod async_exec;
pub mod backdrop;
pub mod delegates;
pub mod ime;
pub mod keyboard;
pub mod pointer;
pub mod runner;
mod runner_exec;
mod runner_input_handlers;
mod runner_shell_handlers;
pub mod runner_state;
pub mod shm_swapchain;
pub mod singleton;
pub mod surface;
pub mod voice_overlay;
mod voice_overlay_handlers;
mod voice_overlay_state;

pub use xconsoler_voice;

pub use activation::{
    bind as bind_activation, decide as decide_activation, ActivationDriver, TokenDecision,
    TOKEN_DEADLINE,
};
pub use backdrop::{
    bind_viewporter, configure_backdrop, create_backdrop, destroy_backdrop, is_backdrop_layer,
    is_backdrop_surface, route_pointer_event, BackdropSurface, PointerRouting, BACKDROP_APP_ID,
};
pub use ime::{
    apply_delete_surrounding, parse_inject_text, ImeDoneBatch, ImeDriver, InjectTextStep,
};
pub use keyboard::{
    mods_from_sctk, parse_inject_keys, translate_key, InjectKeyStep, KeyboardAction,
};
pub use pointer::{apply_pointer, handle_backdrop_dismiss, PointerOutcome};
pub use runner::{default_runtime_config, run_overlay, RuntimeConfig};
pub use runner_state::{ActivationTokenFn, HostSignal};
pub use singleton::{
    acquire, decode, drain_requests, encode, intent_name, read_request, register_owner_source,
    resolve_intent, send_if_running, socket_path, socket_path_with_prefix, Acquisition, Intent,
    IpcRequest, IpcResolution, Owner,
};
pub use surface::{
    apply_configure, apply_scale, compute_shm_layout, create_popup_surface, default_surface_config,
    destroy_popup_surface, noop_surface_hooks, pick_free_slot, present_scene, resize_logical,
    set_blur_enabled, BufferSlot, PopupSurface, PresentOutcome, ShellSurface, ShmLayout,
    SurfaceConfig, SurfaceDestroyCallback, SurfaceHooks, SurfaceMode, SurfaceSizeCallback,
    DEFAULT_APP_ID, DEFAULT_MARGIN_TOP,
};
pub use voice_overlay::{
    default_voice_overlay_config, run_voice_overlay, VoiceHostSignal, VoiceOverlayConfig,
    DEFAULT_VOICE_APP_ID, DEFAULT_VOICE_MARGIN_BOTTOM,
};
