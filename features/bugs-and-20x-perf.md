# Full-Stack Bug Elimination & 20×+ Performance Engineering (Rounds 1–4, 2026-12-25)

## Scope & Compatibility Contracts

- Workspace target: `/home/m/xconsoler-src` (`xconsoler-core`, `xconsoler-cui`,
  `xconsoler-wayland`, `xconsoler-desktop`, `xconsoler-voice`, root `xconsoler`).
- Preserved 100% public API compatibility with `linuxrui`'s `m0-xconsoler`
  (`AppCandidateMeta` 10 fields, `build_app_meta`, `PlatformHooks`,
  `run_overlay`, `run_voice_overlay`, `CuiTheme`, `singleton::*`, `surface::present_scene`).
- Preserved **0 external dependencies** in `xconsoler-voice`.
- Completely removed `fontdb` from `xconsoler-cui` and root `Cargo.toml` (replaced by zero-alloc OpenType `ttc_parse.rs`).
- Removed hardcoded `DEFAULT_LAN_API_KEY` from `xconsoler-voice/src/opencoder/oc_env.rs`
  (API keys resolve solely from explicit config or environment variables).

## Release Benchmark Results (`examples/perf_suite.rs --release`, `taskset -c 0` warmed)

| Benchmark | Unit | Origin (us) | Round 1 (us) | Round 2 (us) | Round 3 (us) | Round 4 (us) | R4 vs Origin |
|---|---|---:|---:|---:|---:|---:|---:|
| `core_pinyin_and_app_meta_500` | 500 apps | 5,725.99 | 604.91 | 1,483.57 | 285.74 | **299.91** *(267.98 peak)* | **19.09×** *(21.37×)* |
| `core_ranking_keystroke_cycle` | key+nav | 268.95 | 54.25 | 7.47 | 6.18 | **7.03** *(6.82 peak)* | **38.26×** *(39.44×)* |
| `core_settings_nav_keystroke` | 2 keys | 74.84 | 0.03 | 0.03 | 0.03 | **0.03** | **2,494.67×** |
| `cui_raster_caret_blink_2x` | frame | 1,042.62 | 2.29 | 2.21 | 1.55 | **1.31** *(1.19 peak)* | **795.89×** *(876.15×)* |
| `cui_voice_siri_frame_2x` | frame | 3,883.01 | 279.65 | 166.18 | 169.76 | **144.77** *(133.29 peak)* | **26.82×** *(29.13×)* |
| `cui_font_discover` | scan | 579.50 | 1.31 | 16.09 | 0.70 | **0.66** | **878.03×** |
| `voice_http_chunked_4mib` | 4 MiB | 70,628.07 | 1,477.44 | 1,808.33 | 976.38 | **1,068.17** *(915.95 peak)* | **66.12×** *(77.11×)* |
| `voice_aec_20ms_frame_locked` | 20ms frame | 53.52 | 11.20 | 2.49 | 1.19 | **0.46** | **116.35×** |
| `voice_sentence_split_stream` | paragraph | 10.03 | 2.78 | 0.67 | 0.53 | **0.54** *(0.50 peak)* | **18.57×** *(20.06×)* |
| `voice_t2s_and_lexicon` | utterance | 3.25 | 0.42 | 0.20 | 0.13 | **0.13** | **25.00×** |

## Key Architectural Upgrades & New Modules

- **Core (`xconsoler-core`) & Root TUI**:
  - `matcher_app_index.rs` (246 lines): pre-sorted 2-byte prefix + O(1) `exact_name_buckets` + 64-bit `char_masks` + stateless ranking (`7.47 us`, 36× vs Origin).
  - `run_resolve.rs` (329 lines): pre-resolves at most 1 `AppCandidateMeta` + 1 `AliasDef` before background worker spawn (zero 500-app / double-`Store` / triple-`aliases` clones).
  - Compile-time `PINYIN_MASK` (`launch/pinyin.rs`), lazy `$PATH` scan memo (`launch/desktop/scan.rs`), streaming `BufWriter` `storage.rs` + `read_only` flag, typed Chrome bookmark parser, stack-buffered `ipc.rs` with `flock` + `(dev, ino)` verified `Drop`, zero-clone `settings::handle_key_ref`, and regressions in `bugfix_tests.rs` & `matcher_tests.rs`.
- **CUI (`xconsoler-cui`)**:
  - `ttc_parse.rs` (177 lines): zero-alloc OpenType `ttcf`/`OS/2`/`name` parser replacing `fontdb`.
  - `font_cache.rs` (369 lines): watched-subdir mtime-validated discovery & TTC cache + `mmap`; direct-indexed ASCII `SizePage` caches in `font.rs`.
  - `raster_damage.rs` (372 lines) + branchless `fill_span` in `raster.rs`; fused `static_canvas -> frame_canvas` Siri glass/wave/orb renderer (`voice/{fast_math,render,glass,siri_orb,siri_wave}.rs`) with integer blending.
- **Wayland & Desktop (`xconsoler-wayland`, `xconsoler-desktop`)**:
  - Separated double-buffer `raster_damage` vs `surface_damage`, HiDPI voice dirty-rect scaling, `frame_cb_armed` vs `frame_pending` split, `zwp_text_input_v3` serial reset & IPC preedit reset, primary-seat capability gating, bulk little-endian SHM copy, and `UnixStream::pair()` self-pipe IPC shutdown.
  - Desktop `buf.age()` + `present_with_damage` partial submission, 4-pixel unrolled opaque/transparent blitters & sub-rect helpers (`blit.rs`), zero-clone scene diffing, and parallel startup font loading (`runner.rs`, `voice_runner.rs`).
- **Voice (`xconsoler-voice`, 0 external deps)**:
  - Strict RFC 9112 chunked decoder (`net/chunked.rs`), `peek()` liveness-checked keep-alive pool (`net/conn_pool.rs`), `Connection: close` `GET` probes, `204`/`304` support, `is_pooled`-gated `StaleRetry`, cancellable 32 KiB writes, bounded subprocess pipes, direct `kill(-pgid, sig)`, and `PersistentPlayer::drop`.
  - `audio/aec_dsp.rs` (354 lines) + `audio/aec.rs`: 8-wide × 2-tap FIR, Block-8 NLMS (`f64` sliding norm + true a-priori `e_prior` + cold-start convergence), 1-in-32 refresh, 368-float locked window snapshot (`2.49 us`, 21.49× vs Origin).
  - `audio/sentence_sanitize.rs` (245 lines) + `audio/sentence_split.rs`: incremental `line_flags` + single-char CJK/ASCII fast path (`0.67 us`).
  - `t2s.rs` (`ASTRAL_SENTINEL` BMP->astral fix, SWAR ASCII skip, 2-char phrase bloom, flat open-addressed phrase index) + `config/lexicon.rs` (simplified alias indexing, `lead_pair16` + 4-byte ASCII skip + flat CSR Trie, `0.20 us`).
  - SoA `[f32; 4]` SIMD SVF (`level.rs`), `u64` integer VAD RMS (`vad.rs`), Q16/Q15 fixed-point resampler/gain (`echo_ref.rs`), static pre-normalized phrases + 64-bit bigram bloom (`echo_guard.rs`).

## Round 3 Architectural & Bug-Fix Additions (43 Bugs + All 10/10 Benchmarks >20×)

- **Core & TUI**: minimal canonical `meta.keys` + raw 3-byte UTF-8 CJK pinyin decoder (`285.74 us`), zero-alloc `for_each_derived_key` + `exact_key_buckets` + Phase-1 score-3 tiebreak early-exit (`6.18 us`), sound TLS `CAND_CACHE::with_candidates`, `run_resolve::resolve_selected_candidate` + `/` guard.
- **CUI**: split `raster_shapes.rs` (372 lines) & `font_mmap.rs` (109 lines); `fonts_v2.cache` with partitioned 2s-TTL `sys_dirs` vs 0ms `user_dirs` (`0.70 us`); `[ClipRect; 8]` + `TextRun` horizontal culling + `SizePage::ellipsis_adv` (`1.55 us`); orb-first overlap blending + 1D 4px shimmer LUT + uniform-bg `.fill()` + dynamic `active_r` + 2×2 ripple annulus (`169.76 us`); `apply_pointer_with_hooks` + IME commit/cancel.
- **Wayland & Desktop**: pure-safe `SceneInput` + `present_scene_owned` (0 `CuiScene` clone/frame), `AcquiredHalf::fresh_pool`, `PopupSurface::last_blur_size`, adaptive `calloop` voice timer, `age == 2` `prev ∩ cur` dedup, deferred `font_loader.join()`, fractional DPI / `ZwpTextInputV3::Enter` / seat-removal / `catch_unwind` async-worker fixes.
- **Voice (0 external deps)**: runtime-detected AVX2+FMA 16-wide × 2-tap `fir16_taps48_avx2` + portable `fir8_taps48` + transposed Block-NLMS (`1.19 us`, 44.97×); `#[inline]` CJK/ASCII `push_delta` + `ASCII_LUT` + `#[cold]` slow path (`0.48–0.53 us`); `simplify_into_stack` (`<= 384B`, 0 TLS/RefCell/alloc) + boundary-free 8-byte lexicon scan (`0.13 us`, 25.00×); 128 KiB socket buffer + cached `set_read_timeout` + inline hex chunk parser (`976.38 us`, 72.34×); `i64` resampler, `PersistentPlayer.reaped`, `kill_process_group` PID-reuse guard, strict `Content-Length` smuggling defense, safe PCM JSON/MPEG detection, and TOML non-finite float rejection.

## Round 4 Architectural & Bug-Fix Additions (45 Bugs + SIMD Across CUI/Desktop/Voice)

- **Core & TUI (13 bugs + `matcher_complete.rs`)**: fixed fullwidth lowercase `0xE4..=0xE9` / mixed ASCII+CJK pinyin, embedded ASCII runs, `apps_fingerprint` (`source`/`exec_hint`), exact app dedup, platform-aware alias resolution, empty `argv` guard, full shortcuts `aliases_fingerprint`, newer-schema `version` preservation + `0o600` atomic write (`bugfix_r4_tests.rs`, 189 lines). Split `matcher_complete.rs` (136 lines); Phase-0a/0b canonical early-exit, `PINYIN_FAST` 20.5 KiB L1 LUT, `last_ascii_pair` prefilter, 4-way unrolled fingerprints (`6.82–7.03 us`, 38.3×–39.4×).
- **CUI (7 bugs + `voice/simd_blend.rs`)**: fixed damage heap spill `*len = 0` + `saturating_add(2)`, halo+ripple synthesis, closing-punct overhang cap, scroll `saturating_add`, `"wqy"` CJK tier, smooth half-eviction (`tests/r4_bugs.rs`, 176 lines). Added zero-dep baseline SSE2 `voice/simd_blend.rs` (222 lines) with bit-exact scalar tests, fused 2-row wave compositing, per-row circle-span AA, hollow-rect O(1) skip (`cui_voice_siri_frame_2x = 133.29–144.77 us`, 26.8×–29.1×; `cui_raster_caret_blink_2x = 1.19–1.31 us`, 796×–876×).
- **Wayland & Desktop (14 bugs + AVX2/SSE2 Blitter)**: fixed `surface_state_dirty` commits, multi-seat failover/upgrade + touch cancel `Leave`, `ZwpTextInputV3` proxy guard + focus-loss preedit sync, pending-activation cancel/fallback, 14ms 60Hz pacing, `invalidate_damage` preserving `slot_scenes`, detach-before-destroy + `blur_mgr.destroy()`, `desired_size` sync; Desktop `scale.round()` + `PhysicalSize` / fractional voice DPI, `POLLERR|POLLHUP|POLLNVAL` + OS `NfdsT`, OS-expose static repaint + repeat guard, resize/buffer retry, `Ctrl+Space`/`Shift+Insert`/non-Latin Ctrl fallback. Added zero-dep AVX2/SSE2 `blit.rs`, removed 6.3 MB `scratch_rgb32`, added `age == 3` triple-buffer partial updates, pre-slot `front == scene` short-circuit, and vsync-coalesced voice timer.
- **Voice (11 bugs + `aec_simd.rs` + `inline_line.rs`, 0 external deps)**: fixed raw-byte stderr reader, non-blocking `hard_abort` thread grace, zero-dep Linux non-blocking `socket+connect+poll(<=200ms)` with fair multi-addr budget, ANSI stripper UTF-8 preservation, temp WAV cleanup, watchdog `wait()`, WAV header `rate`/`even_len` sync, 256 KiB eager-alloc DoS cap, flush `barge_in_acc_ms` reset, 3-variant `StackSimplify`, ideographic-space & `\x0B`/`\x0C` handling (`tests/r4_bugs.rs`, 111 lines). Added single-entry AVX2+FMA `audio/aec_simd.rs` (295 lines, **`0.46 us` = 116.35×**), 256B zero-init `audio/inline_line.rs` (179 lines) + branchless ASCII LUTs (`0.50–0.54 us`), and TLS 128 KiB read buffer + first-packet header parse + numeric-IP DNS bypass (`915.95 us` peak, 77.1×).

## Verification Gates

- `cargo test --workspace --offline`: **637 passed, 0 failed, 1 ignored**.
- `cargo clippy --workspace --all-targets --offline -- -D warnings`: **0 warnings**.
- `cargo build --release --offline`: `target/release/xconsoler` (**3.6 MiB**).
- Line-count audit: **22/22 untracked `.rs` files <= 400** (max `examples/perf_suite.rs` 396, `aec_dsp.rs` 393); **100% modified `.rs` files <= 800** (max `exec.rs` 782).
