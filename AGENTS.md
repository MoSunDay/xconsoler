# AGENTS.md — repository-local memory for xconsoler

Working memory for coding agents. Keep entries short and factual; per-task
records live in `features/` and are appended below when a task closes.

## Project snapshot

Cross-platform Rust keyboard launcher — **self-drawn pure-CUI overlay**
(default on Linux Wayland via `xconsoler-wayland` and local macOS via
`xconsoler-desktop`; zero GTK/Qt/Slint/AppKit widgets/Cairo/Pango/fontconfig-C)
plus **terminal TUI fallback** (`ratatui + crossterm`, enabled via `--tui`,
`--summon`, SSH, or headless sessions). Ships both as an independent 1.9 MiB
Linux / native macOS standalone binary (`xconsoler`) and as reusable Cargo
library crates embedded directly by hosts such as `linuxrui` (`m0-xconsoler`).
Store is `store.json` (schema v6, seeds `br` / `cd` / `app` / `pw`).

## Workspace & module map

- `crates/xconsoler-core/` — zero-UI pure core (zero `ratatui`/`crossterm` deps):
  toolkit-agnostic `input.rs`, pure `ime.rs` composition guard, wide-char
  `textedit.rs`, `app.rs` / `run.rs` / `exec.rs`, `matcher.rs` + live
  `matcher_app.rs` (`Candidate::App` + inline ghost completion), pluggable
  `hooks.rs` (`PlatformHooks`, `AppCandidateMeta`, `build_app_meta`),
  cross-platform `ipc.rs` (`xc-ipc-1` session Unix socket), Wayland/macOS-first
  `clipboard.rs` (`pbcopy`/`pbpaste` on macOS, `arboard` optional behind
  `arboard-fallback`), `settings/` + `settings/pointer.rs`, `storage/`, `plugins/` (`pw`).
- `crates/xconsoler-cui/` — zero-system-widget self-drawn pure-CUI scene engine:
  `theme.rs` (`kanagawa_wave`, `glass_dark`, `glass_light`), declarative
  `scene.rs` / `layout.rs` (`CuiScene`, `DrawOp`, `HitZone`), pure-Rust
  `ttc_parse + ab_glyph` font stack (zero `fontdb`, `font_discover.rs` covering Linux + macOS
  `SFMono`/`Menlo`/`PingFang`, `font.rs`), premultiplied `Argb8888` SDF
  software rasterizer (`raster.rs`, HiDPI 1x..4x), shared pure interaction
  controller (`interaction.rs`, `pointer_interaction.rs`), and views
  (`views/{chrome,prompt,list,list_model,status,settings,settings_rows,settings_form}.rs`).
- `crates/xconsoler-wayland/` — Linux-only (`#![cfg(target_os = "linux")]`)
  pure-Rust Wayland runtime host: Layer-Shell `Overlay` + XDG `Window` surfaces
  (`surface.rs`, `shm_swapchain.rs`, `ext_background_effect_v1`, `SurfaceHooks`),
  1×1 transparent click-outside `xconsoler-dismiss` backdrop (`backdrop.rs`),
  `calloop` wrapper over `xconsoler_core::ipc` (`singleton.rs`),
  `xdg-activation-v1` fresh token driver (`activation.rs`), `zwp_text_input_v3`
  IME (`ime.rs`), xkb/pointer/touch input (`keyboard.rs`, `pointer.rs`),
  off-thread execution (`async_exec.rs`, `runner_exec.rs`), and zero-polling
  `calloop` runner (`runner.rs`, `runner_state.rs`, `HostSignal`).
- `crates/xconsoler-desktop/` — macOS / cross-platform native self-drawn pure-CUI
  window host (`winit 0.30` + `softbuffer 0.4`, zero system widgets; macOS
  `ActivationPolicy::Accessory` overlay, Retina HiDPI, `NSTextInputClient` IME,
  `Cmd+V`/`Option-as-Alt` parity in `keys.rs`, `Argb8888`->RGB32 blitter in
  `blit.rs`, `runner.rs` + `events.rs`). Delegated 100% to `xconsoler-cui` and
  `xconsoler-core::ipc`; omitted from Linux release binary via target-gated dep.
- `src/` — root standalone multi-mode binary (`Cargo.toml` features
  `default = ["tui", "gui"]`): `cli.rs` (preserves all legacy flags and
  adds `--gui`/`--tui`/`--toggle`/`--dismiss`/`--settings`/`--mode`/`--theme`/
  `--app-id`/`--close-on-focus-loss`/`--inject-*`), `tui_runner.rs`, `main.rs`,
  plus TUI render/fit modules gated behind `#[cfg(feature = "tui")]`.
- `scripts/xc-{bar,key,icon,wechat,deploy}` — legacy terminal/deploy helpers.

## Conventions

- New files `<= 400` lines, files under iteration `<= 800`; pure functions, no classes
- Never hardcode secrets, tokens, or private host addresses; never log clipboard payloads or `$XDG_ACTIVATION_TOKEN`
- Commits: lowercase area prefix (`feat(cui):`, `feat(wayland):`, `fix(run):`, …)
- Tests are colocated (`src/**/tests.rs`, `tests/*.rs`) and always use isolated temp `--store` paths (never touch live `~/xconsoler/store.json`)

## Task memory index

- `features/app-chrome-wechat.md` — wiring the `app` alias to Chrome WeChat
- `features/store-eager-migration.md` — `load()` materializes old-store migrations eagerly
- `features/pw-plugin.md` — built-in `pw` password generator (`src/plugins/`, store v6 seed, `--print-pass`)
- `features/remote-deploy.md` — remote ssh deploy helpers (`Text file busy`, session D-Bus notes)
- `features/app-scan-perf.md` — single-pass desktop scan, `Entry.keys`, pinyin table, `app-scan.json` cache
- `features/auto-dismiss.md` — post-run dismissal in every mode: success records history, `Started` quits without record, failure stays open
- `features/cui-native-renderer.md` — workspace split (`xconsoler-{core,cui,wayland}`), zero-system-widget pure-CUI software rasterizer, native Wayland Overlay + `zwp_text_input_v3` + `xdg-activation-v1`, and `PlatformHooks` embedding contract (2026-12-20)
- `features/bugs-and-20x-perf.md` — Rounds 1–4 full-stack bug elimination across all 6 crates (45 R4 bugs fixed, `fontdb` removed, `xconsoler-voice` 0 external deps) and 20×–2,495× Release perf engineering (`perf_suite` Origin vs R1–R4, AVX2 AEC `0.46 us` = 116.35×, SSE2 CUI Siri `133–145 us` = 27–29×, AVX2/SSE2 Desktop blitter, 637 tests, 0 clippy warnings, 2026-12-25)
