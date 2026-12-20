//! Pure CUI pointer & touch interaction dispatcher, re-exported from the
//! cross-platform [`xconsoler_cui::interaction`] controller so Linux Wayland
//! and macOS/desktop share 100% identical interaction semantics.

pub use xconsoler_cui::interaction::{apply_pointer, handle_backdrop_dismiss, PointerOutcome};

#[cfg(test)]
mod tests;
