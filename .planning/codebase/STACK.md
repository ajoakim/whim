# Technology Stack

**Analysis Date:** 2026-12-06

## Languages

**Primary:**
- Rust, edition 2024 - Entire application, library, test harness and build tooling. The workspace pins toolchain `1.99.0` in `rust-toolchain.toml` with `clippy` and `rustfmt`; `Cargo.toml` declares `rust-version = "1.95"`. 64-bit targets are enforced by `compile_error!` in `src/lib.rs` because `u64` file offsets are cast to `usize`.

**Secondary:**
- Bash / PowerShell - CI steps only (`.github/workflows/ci.yml`); no scripts are committed outside CI.
- JSON - Persisted user config (`<config>/whim/config.json`, parsed by hand in `src/config.rs`) and GitHub Actions metadata.
- YAML - `.github/workflows/ci.yml`.

## Runtime

**Environment:**
- Native desktop GUI process. No JavaScript runtime, no webview, no bundled runtime. `src/main.rs` is a thin binary over the `whim` library crate; release builds use `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]` and attach to the parent console only for `--help`/`--version`/usage errors.
- Rendering: eframe/egui 0.37.0 with the **glow** (OpenGL) backend by default (`Cargo.toml` feature `glow`); `wgpu` exists as a feature/CI comparison path only. `src/backend.rs` selects the renderer at compile time and emits `compile_error!` when neither feature is enabled.
- Threads: std worker threads for opening/indexing/copying/saving; messaging via `std::sync::mpsc`; UI wake-up via `egui::Context::request_repaint()`.

**Package Manager:**
- Cargo (workspace, `resolver = "3"`), members `.` and `xtask`.
- Lockfile: `Cargo.lock` present and used in CI (`--locked`); roughly 400 locked package entries.
- Local cargo alias: `.cargo/config.toml` maps `cargo xtask ...` to `run --package xtask --quiet --`.

## Frameworks

**Core:**
- `eframe` 0.37.0 / `egui` 0.37.0 - Window, input, immediate-mode painting, clipboard, drag & drop, IME events. Declared with `default-features = false, features = ["default_fonts", "x11", "wayland", "clipboard"]` in `Cargo.toml`.
- `egui_system_font_provider` 0.37.0 - Lazy system-font fallback for CJK when the bundled font lacks a glyph (`src/fonts.rs`).
- `rfd` 0.17.2 - Native open/save/confirm dialogs on background workers (`src/dialogs.rs`); Linux uses the `xdg-portal` backend.
- `lexopt` 0.3.2 - Tiny CLI parsing (`src/args.rs`, `xtask/src/main.rs`).

**Testing:**
- Rust built-in test harness (`#[test]`, `#[cfg(test)] mod tests`); no external assertion, mocking or snapshot framework.
- `src/testutil.rs` - test-only temp directories, deterministic xorshift PRNG and byte fixtures.
- Integration target `tests/integration.rs` with the suite in `tests/integration/encoding_tabs_safety.rs`.

**Build/Dev:**
- `xtask` workspace member (`xtask/src/*.rs`) - `sparse` (20 GiB sparse test file), `check-size`, `measure` (startup/RSS/CPU via `sysinfo` 0.40.1 and `serde_json` 1), `bundle-macos` (unsigned `.app`).
- `examples/bare.rs` - bare eframe baseline used as a report-only footprint comparison.
- GitHub Actions `.github/workflows/ci.yml` - 3-OS test matrix plus a glow/wgpu build-and-measure matrix; actions pinned by commit SHA.
- rustfmt (default settings, no `rustfmt.toml`) and clippy (`-D warnings` on `--workspace --all-targets`).

## Key Dependencies

**Critical:**
- `encoding_rs` 0.8.44 - Codec tables and streaming decode/encode for UTF-8, UTF-16 LE/BE and legacy single/multibyte encodings (`src/encoding.rs`).
- `chardetng` 1.0.0 - Statistical encoding detection after BOM and strict UTF-8 checks (`src/encoding.rs`).
- `memchr` 2.8.3 - Fast newline scanning (`src/lineindex.rs`), binary sniffing (`src/open.rs`) and the literal search fast path (`src/search.rs`).
- `regex` 1.13.2 - Phase 6 search dependency, committed with `src/search.rs`. Pure Rust, `default-features = false, features = ["std", "perf", "unicode"]`, no Oniguruma; the stream scanner uses `regex::bytes`/decoded UTF-8 and maps matches back to file offsets.
- `parquet` 60.2 (optional, default-on `parquet-all`) - Read-only CSV/TSV/Parquet table previews; `parquet-snap` is the constrained codec build.
- `syntect` 5.3 (optional `syntax` feature) - Plan 1 size seam only; it loads bundled syntaxes/themes for the probe and is not yet a highlighter.
- `windows-sys` 0.61.2 (declared `0.61` in `Cargo.toml`) - Console attach (`src/main.rs`), atomic replace (`src/save.rs`), process-liveness probe for recovery journals (`src/journal.rs`). Lockfile also carries transitive `windows-sys` 0.52/0.59 from other crates.
- `libc` 0.2.191 - `kill(pid, 0)` liveness check and PSS/footprint measurement support.

**Infrastructure:**
- `sysinfo` 0.40.1 (xtask only) - Process working-set/CPU sampling for `cargo xtask measure`.
- `serde_json` 1 (xtask only) - Machine-readable measurement output.
- No `serde` in the application crate: the one-field config JSON is parsed/written by hand to keep the binary small (`src/config.rs`).
- No `memmap2`: the Phase 2 implementation deliberately replaced mmap with positional reads plus an LRU chunk cache (`src/filesource.rs`), despite the older `research/STACK.md` recommendation.

## Configuration

**Environment:**
- No required runtime environment variables. OS integration reads:
  - `%APPDATA%\whim\config.json` (Windows), `~/Library/Application Support/whim/config.json` (macOS), `$XDG_CONFIG_HOME/whim/config.json` or `~/.config/whim/config.json` (Linux) - `src/config.rs`.
  - `%LOCALAPPDATA%\whim\recovery` (Windows), `~/Library/Application Support/whim/recovery` (macOS), `$XDG_DATA_HOME/whim/recovery` or `~/.local/share/whim/recovery` (Linux) - `src/journal.rs`.
- Optional build-time/CI variables: `MAX_SIZE_MB`, `CI_MAX_STARTUP_MS`, `CI_MAX_RSS_MB`, `CI_MAX_IDLE_CPU`, `MACOS_MAX_STARTUP_MS`, `MACOS_MAX_FOOTPRINT_MB` (`.github/workflows/ci.yml`).
- Unix builds honor `DISPLAY`/Wayland environment through winit; Linux CI uses `xvfb-run`, `LIBGL_ALWAYS_SOFTWARE=1` and Mesa llvmpipe.

**Build:**
- `Cargo.toml` - workspace members, features (`glow` default, `wgpu`, `bundled-mono` default, `accesskit` opt-in), release profile (`opt-level = 3`, `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = "symbols"`, `debug = 0`).
- `.cargo/config.toml` - `xtask` alias; static MSVC CRT (`-C target-feature=+crt-static`) for Windows x86_64/aarch64.
- `rust-toolchain.toml` - channel `1.99.0`, minimal profile.
- MacOS bundle metadata is generated in `xtask/src/bundle.rs` (`io.github.ajoakim.whim`, `Whim`, minimum macOS 11.0, ad-hoc signature applied in CI).

## Platform Requirements

**Development:**
- rustup + toolchain 1.99.0 (auto-installed from `rust-toolchain.toml`); `cargo build --release`.
- Linux: X11/Wayland and OpenGL development packages; CI installs `xvfb libgl1-mesa-dri libglx-mesa0 libegl1 libxkbcommon-x11-0 libx11-dev libxcursor-dev libxrandr-dev libxi-dev libxkbcommon-dev libwayland-dev mesa-vulkan-drivers`.
- Windows: MSVC target with static CRT; optional Mesa llvmpipe DLLs for software-GL CI.
- macOS: Apple Silicon runner builds an unsigned `.app`; `codesign --sign -` ad-hoc signing happens in CI.

**Production:**
- Windows and Linux: single portable binary; CI hard-gates stripped size at 10 MiB (`cargo xtask check-size --max-mb 10`), while the project budget is <~15 MB.
- macOS: unsigned/ad-hoc-signed `Whim.app` bundle zipped as `Whim-macos-arm64.zip`; "Open Anyway" instructions are in `README.md`.
- No installer, no auto-update, no telemetry, no network access.

---

*Stack analysis: 2026-12-06; refreshed 2026-12-07 by the Plan 9 truth pass.*
