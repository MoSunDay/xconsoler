//! Cross-platform native desktop window host (`macOS` + Linux fallback) for
//! `xconsoler`'s zero-system-widget self-drawn pure-CUI renderer.
//!
//! Renders the exact same [`xconsoler_cui::build_scene`] +
//! [`xconsoler_cui::rasterize_scene_alloc`] frames and delegates 100% of
//! keyboard, IME, paste, pointer, scroll, `/settings`, focus-loss, and IPC
//! transitions to [`xconsoler_cui::interaction`] so macOS and Linux behave
//! identically.

pub mod blit;
mod events;
pub mod keys;
pub mod runner;
pub mod voice_runner;

pub use keys::{mods_from_winit, translate_winit_key, DesktopKeyAction};
pub use runner::{default_desktop_config, run_desktop, DesktopConfig};
pub use voice_runner::{default_voice_desktop_config, run_voice_desktop, VoiceDesktopConfig};
pub use xconsoler_voice;
