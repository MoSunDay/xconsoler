# Self-Drawn Pure-CUI Renderer & Dual Standalone/Embedded Architecture

## Context

`xconsoler` originally ran exclusively as a terminal TUI (`ratatui + crossterm`),
requiring X11/XWayland terminal wrappers (`xterm`, `xdotool`, `spcrelay`) when
summoned globally on Wayland desktops, while wide CJK text, IME composition,
and clipboard ownership were fragile across Wayland compositors.

To deliver a crisp, instant, zero-toolkit-bloat launcher that works **both as
an independent standalone binary and as an embedded Rust library inside
Wayland desktop shells such as `linuxrui`**, the codebase was split into three
pure-Rust library crates plus a unified root binary.

## Workspace Boundaries

```
crates/xconsoler-core     (zero UI/toolkit deps; pure state, input, IME, matching, hooks, cross-platform IPC)
crates/xconsoler-cui      (zero GTK/Qt/Slint/AppKit widgets; pure-Rust fontdb + ab_glyph + SDF rasterizer + shared interaction)
crates/xconsoler-wayland  (Linux-only pure-Rust SCTK/calloop Layer-Shell + XDG + backdrop + IME + xdg-activation-v1)
crates/xconsoler-desktop  (macOS/cross-platform winit + softbuffer pure-CUI window host, zero system UI widgets)
src/                      (root `xconsoler` binary: Linux Wayland & macOS pure-CUI default + `--tui`/`--summon` fallback)
```

- **Hard isolation rule**: `xconsoler` NEVER depends on `linuxrui` or any
  `m0-*` crate. Host desktops depend on `xconsoler-{core,cui,wayland}` via
  Cargo without forking source code.
- **Zero system UI toolkits**: Release binary `xconsoler` (1.89 MiB) links
  only `libxkbcommon.so.0`, `libgcc_s.so.1`, and `libc.so.6`. `arboard` is
  gated behind `xconsoler-core`'s default feature `arboard-fallback` so
  pure-Wayland hosts (`default-features = false`) pull zero `x11rb` crates.

## Key Contracts

### 1. Toolkit-Agnostic Input & IME Protection (`xconsoler-core`)
- `input::{KeyPress, KeyCode, KeyMods, ImeEvent, PointerEvent}` decouples all
  business logic from `crossterm` and `wayland-client`.
- `ime::{ImeState, apply_preedit, on_submit, on_focus_loss}` guards active
  Chinese/CJK compositions so `Esc`, `Enter`, backdrop click, or transient
  compositor focus loss commits preedit instead of silently dropping text or
  closing the bar.
- `matcher_app` indexes `AppCandidateMeta` (names, generic names, exec
  basename, keywords, pinyin initials) in O(N) string scans with live
  `Candidate::App` rows and inline ghost completion.

### 2. Self-Drawn Pure-CUI Scene & Rasterizer (`xconsoler-cui`)
- Declarative pipeline: `(App, CuiViewState, CuiFontStack, CuiTheme)` →
  `build_scene()` → `CuiScene { logical_w, logical_h, ops, hits, caret_rect }`
  → `rasterize_scene_alloc()` → premultiplied `Argb8888` HiDPI (`1..=4x`)
  buffer.
- Three built-in themes (`kanagawa_wave`, `glass_dark`, `glass_light`) plus
  custom host-injected `CuiTheme` and `CuiFontStack`.
- Full interactive CUI views without system widgets: main prompt with semantic
  mode pill (`CMD`/`APP`/`COLON`/`SLASH`/`IME`), pixel-scrolled input + IME
  preedit underline + caret + ghost completion + `[×]`/`[/settings]`, aligned
  multi-column candidate/palette list with match underlines & slim scrollbar,
  adaptive whole-segment status/hint rail, and interactive `/settings` table +
  3-step inline form wizard.

### 3. Native Wayland Runtime (`xconsoler-wayland`)
- **Surfaces**: `SurfaceMode::Overlay` (`zwlr_layer_shell_v1` `Layer::Overlay`,
  top-anchored, `KeyboardInteractivity::Exclusive`, optional
  `ext_background_effect_v1` blur) and `SurfaceMode::Window` (`xdg_toplevel`).
- **Click-outside dismiss**: 1×1 transparent `wl_shm` surface anchored across
  all edges on `Layer::Top` (`app_id = "xconsoler-dismiss"`), scaled via
  `wp_viewporter` so it costs 4 bytes and must be excluded from compositor blur.
- **Single-instance IPC (`singleton.rs`)**: Unix domain socket
  `$XDG_RUNTIME_DIR/xconsoler-<WAYLAND_DISPLAY>.sock` framed as
  `xc-ipc-1\t<toggle|show|dismiss|settings>\t<token|->\n`, with stale-socket
  self-healing and zero-polling `calloop` source registration.
- **Activation & IME**: `zwp_text_input_v3` double-buffered `Done` commit +
  live `set_cursor_rectangle(scene.caret_rect)` tracking; `xdg-activation-v1`
  fresh token requests bound to `(popup.surface, seat, last_input_serial)` with
  120ms bounded fallback.
- **Zero idle polling**: `calloop` blocks exclusively on Wayland socket,
  singleton socket, off-thread execution channel, optional `HostSignal` channel
  (`ReloadTheme`/`ReloadFonts`/`UpdateApps`/`Dismiss`), and on-demand key
  repeat timers (`0` voluntary context switches/s when idle).

### 4. Host Embedding Contract (`PlatformHooks` & `RuntimeConfig`)
Embedded hosts customize behavior purely through data & closures passed to
`xconsoler_wayland::run_overlay(RuntimeConfig)`:
- `hooks: PlatformHooks` (`list_apps`, `launch_app`, `open_url`, `copy_clipboard`)
- `theme: CuiTheme` & `fonts: Option<CuiFontStack>`
- `surface_hooks: SurfaceHooks` (compositor blur / surface lifecycle hooks)
- `on_activation: Option<ActivationTokenFn>` (fallback one-shot token vault)
- `host_rx: Option<Channel<HostSignal>>` (live `inotify` theme/font reload)

## Verification

- `cargo test --workspace` (544 tests including `macos_and_linux_produce_identical_cui_geometry_and_interactions`,
  `visual_snapshots` 6-scenario 2x HiDPI PNG assertions, `live_inject` Wayland
  input/IME, `xconsoler-desktop` key/blitter tests, and `standalone_cli`)
- `cargo clippy --workspace --all-targets -- -D warnings` (0 warnings on Linux)
- `cargo clippy --workspace --target aarch64-apple-darwin -- -D warnings` (0 warnings on macOS Apple Silicon)
- `cargo clippy --workspace --target x86_64-apple-darwin -- -D warnings` (0 warnings on macOS Intel)
- `cargo check --no-default-features --features tui|wayland|gui`
