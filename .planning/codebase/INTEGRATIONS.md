# External Integrations

**Analysis Date:** 2026-12-06

## APIs & External Services

**None.** Whim is an offline desktop editor. A search of `src/`, `xtask/src/`, `tests/` and `.github/workflows/ci.yml` finds no HTTP client, no API keys, no SDKs, no telemetry endpoint and no update service. The only outbound network traffic is CI downloading toolchains, Linux packages, Mesa (`pal1000/mesa-dist-win`) and GitHub actions.

**Planned but not implemented:** file associations, single-instance forwarding, recent files/session restore and macOS Apple Events in Phase 8 (see `.planning/ROADMAP.md`). No integration code exists yet.

## Data Storage

**Databases:**
- None.

**File Storage:**
- Local filesystem only.
- User-opened files are read positionally through `src/filesource.rs` (no mmap, 64 KiB LRU block cache) and edited through the in-memory B-tree piece table in `src/piecetable.rs`. Edits are appended to an in-memory add buffer and, best-effort, to a crash-recovery journal (64 MiB cap; disabled if the recovery directory is unavailable).
- Rewriting saves stream to a sibling temp file `.whim-tmp-<pid>-<n>` in the destination directory and atomically replace the destination; same-length overwrites patch in place (`src/save.rs`).
- Recovery journals live under the OS app-data directory as `journal-<pid>-<millis>.whimjrnl` (`src/journal.rs`).

**Caching:**
- In-process only: `FileSource` keeps a 16-block (1 MiB) LRU chunk cache (`CACHE_BLOCK = 65_536`, `CACHE_BLOCKS = 16` in `src/filesource.rs`). No external cache.

## Authentication & Identity

**Auth Provider:**
- Not applicable. No accounts, tokens, cookies, certificates or user identity.
- The only identity-like concept is the file identity `(len, modified)` in `src/filesource.rs` used for external-change detection, and the owning PID embedded in recovery-journal file names (`src/journal.rs`).

## Monitoring & Observability

**Error Tracking:**
- None. No Sentry, crash reporting or analytics.

**Logs:**
- No logging framework. User-visible errors and notices go to the status bar (`src/status.rs`) or modal dialogs (`src/dialogs.rs`).
- `src/bench.rs` writes a machine-readable startup line to stdout when `--bench` is passed; `cargo xtask measure` parses it (`xtask/src/measure.rs`). This is a harness contract, not application logging.

## CI/CD & Deployment

**Hosting:**
- GitHub Actions only; binaries are uploaded as workflow artifacts, not published to a release page by this workflow.
- macOS artifact: `Whim-macos-arm64` containing `Whim-macos-arm64.zip` (`.github/workflows/ci.yml`).
- Measurement artifacts: `measure-<os>-<backend>` under `target/measure/`.

**CI Pipeline:**
- `.github/workflows/ci.yml` runs on push to `main`, every pull request, and `workflow_dispatch`.
- `test` job matrix: `windows-latest`, `ubuntu-22.04`, `macos-latest`; steps: format check (Linux), clippy (`--workspace --all-targets --locked -- -D warnings`), `cargo test --workspace --locked`.
- `gate` job matrix: `{windows-latest, ubuntu-22.04, macos-latest} × {glow, wgpu}`; builds release binaries, runs the hard 10 MiB size gate for glow, installs Mesa on Windows, measures startup/RSS/CPU under Xvfb/software GL, bundles and ad-hoc-signs `Whim.app`, measures the `examples/bare.rs` baseline, runs `cargo bloat` on Linux.
- Runtime budgets are hard on macOS (real GL: 600 ms startup, 70 MB footprint) and report-only on software-GL Windows/Linux jobs; size is hard on every OS for glow. See `docs/measurements.md`.

## Environment Configuration

**Required env vars:**
- None at runtime.
- CI-only: `MAX_SIZE_MB=10`, `CI_MAX_STARTUP_MS=1300`, `CI_MAX_RSS_MB=180`, `CI_MAX_IDLE_CPU=2.0`, `MACOS_MAX_STARTUP_MS=600`, `MACOS_MAX_FOOTPRINT_MB=70`, `CARGO_TERM_COLOR=always`, `LINUX_GL_DEPS`, `LIBGL_ALWAYS_SOFTWARE`, `GALLIUM_DRIVER`.
- OS path inputs read from the environment: `APPDATA`, `LOCALAPPDATA`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `HOME`.

**Secrets location:**
- None. No repository secrets are referenced by the workflow; `permissions: contents: read` and `persist-credentials: false` minimize token exposure.

## Webhooks & Callbacks

**Incoming:**
- None.

**Outgoing:**
- None.

## OS-Level Integrations (not network services)

- Native file dialogs via `rfd` (`src/dialogs.rs`); Linux portal backend.
- Clipboard through egui/eframe (`ctx.copy_text` in `src/app.rs`).
- Drag & drop via eframe's dropped-files input (`src/app.rs`).
- Windows: `AttachConsole`/`SetStdHandle` for CLI output from a GUI-subsystem binary (`src/main.rs`); `MoveFileExW` atomic replace (`src/save.rs`); `OpenProcess`/`GetExitCodeProcess` liveness check (`src/journal.rs`); static CRT via `.cargo/config.toml`.
- Unix: `kill(pid, 0)` liveness check (`src/journal.rs`); `rename(2)` atomic replace (`src/save.rs`).
- macOS: unsigned `.app` assembly in `xtask/src/bundle.rs`; **no Apple Event / `application:openURLs:` handling exists yet** (searched `src/` and `xtask/src/` for objc/openURLs/RunEvent — no matches). Finder "Open with" remains a Phase 8 gap.

---

*Integration audit: 2026-12-06*
