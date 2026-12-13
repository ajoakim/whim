# Whim

A small, fast, cross-platform file editor for **files of any size**, in the spirit of Notepad++, with a
built-in Markdown view and a hex view.

The core promise: any file, from a 2 KB config to a 20 GB log, opens instantly and can be viewed and
edited **without the whole file ever being loaded into memory**.

> **Status: v0.1.0-rc.3 release candidate, published 2026-12-13.** Phases 1–6 are complete on
> automated evidence, Phase 7 (syntax highlighting) and Phase 8 are partial (see
> [Known gaps](#known-gaps)). The manual GUI sign-off for the encoding/tabs (Phase 5) and
> search/replace (Phase 6) flows is still pending. The tag workflow builds the Windows, Linux and
> macOS v0.1.0-rc.3 assets, and they are published on GitHub. A plain local `cargo build --release`
> matches the release:
> every feature, highlighting included, is on by default.
> See [What works today](#what-works-today) and [Known gaps](#known-gaps).

## Goals

- **Huge files are first-class.** Files are read through positional reads with a bounded chunk cache,
  and edits live in a piece table. RAM grows with edits, not file size.
- **Instant.** The window appears in a few hundred milliseconds, and the first page of a 20 GB file
  should appear in under a second. The end-to-end first-page/jump/scroll/search budgets are gated on
  macOS CI; the software-GL Linux and Windows runs are report-only.
- **Light.** It uses tens of MB of RAM when idle and close to zero CPU. The release target is a single
  portable binary under about 15 MB, with no installer or runtime.
- **Cross-platform.** Windows, Linux and macOS are all first-class.
- **Minimal UI.** Tabs, the editor and a status bar. Everything else lives in menus.

## What works today

| Area | State |
|------|-------|
| Open and view | CLI path, File > Open (Ctrl/Cmd+O), drag and drop, multi-file tabs; virtualized text and hex views; jump to line/offset; background line indexing; binary-file banner |
| Folder browser | File > Folder Browser shows a resizable panel on the left; Open Folder picks the tree root, a click on a file opens it in a tab beside the panel, and Refresh reads the open folders again. Each folder is read on a worker thread when you first open it, so a slow or wide folder never stops the window; Refresh reads the open folders again, and a read that hangs reports a message you can clear with Refresh. A click in the tree gives it the keyboard: the arrow keys move the highlight and open or close a folder, and Enter opens the selected file |
| Editing | Insert/delete/replace anywhere; selection, cut/copy/paste with size caps; bounded undo/redo; IME composition; hex byte overwrite plus hex cut/copy/paste (paste inserts at the caret or replaces the selection) sharing the same undo history |
| Save and recovery | Atomic rewrite saves, in-place same-length patching, Save As, free-space check, progress/cancel, clean permission errors; an append-only recovery journal with a startup Recover/Discard banner |
| Encodings | BOM, BOM-less UTF-16 (NUL pattern) and chardetng detection, status-bar labels, UTF-16 LE/BE and legacy codecs, EOL detection and conversion, invalid-byte display and byte-preserving saves; **Re-interpret as** changes the view and leaves the file bytes alone, and Convert & Save rewrites them. A per-file choice is remembered across a reopen |
| Diagnostics | View > Show codec marker names the codec of the rows on screen; Help > Copy diagnostics copies the codec, size, EOL and first bytes of the active file. Both work in release builds |
| Tables | Read-only CSV/TSV previews that page through the file 300 rows at a time ("Load more rows"), plus Parquet previews in the default build. Parquet is optional (`parquet-all` default; `parquet-snap` for constrained builds) |
| Markdown | Source/rendered toggle for `.md` files; inert HTML, no remote images or file access, safe links; GFM tables and task lists; Mermaid diagrams; the status bar counts the words; Find tints its matches in the page |
| Search and replace | Streaming literal/regex search with progress and cancel, results list (50,000-row cap with true total), F3/Shift+F3 with wrap notice, Replace and one-undo Replace All; search matches are marked in the editor |
| Tail mode | View > Tail follows a growing file with 250 ms polling, pauses when you scroll away and resumes from a Follow chip; editing is blocked while tailing |
| Appearance | Dark, Light or Auto theme (Auto matches the OS light or dark setting), under View > Theme and Settings > General; a new install starts in Auto and the choice is saved in `config.json` |
| Syntax highlighting | Visible-area highlighting for code files and Markdown fences, disabled on very large files or long lines with a status notice. It is on by default; `--no-default-features` drops it for a smaller build |
| Distribution | The `v0.1.0-rc.3` release has Windows, Linux and macOS assets (published). Windows and Linux can register as the default app from the menu; `whim <file>` forwards to a running window (`src/instance.rs`); session tabs, scroll and caret are restored |

## Measured footprint

Sizes are stripped release binaries; MB/MiB = 1,048,576 bytes. Full method and per-OS rows are in
[docs/measurements.md](docs/measurements.md).

| Metric | Latest result | Budget / note |
|--------|---------------|---------------|
| Linux release binary | **12.5 MiB projected** (14.92 MiB at `opt-level = 3`) | built with `syntax`; 15 MiB hard gate; the CI `syntax-size` job records the new figure |
| Windows release binary | **10.29 MiB** (10,787,328 B) | built with `syntax` at `opt-level = "s"`; 15 MiB hard gate, 4.71 MiB headroom |
| Warm startup median | **277.8 ms** | 2026-12-10 local measurement, 5 runs; 300 ms gate, ~200 ms project target |
| Idle footprint | **70.1 MB** settled working set | 70 MB budget; 0.1 MB over in the Phase 6 run |
| Idle CPU | **0.00 %** | < 1 % |

A 20 GiB sparse file adds no measurable working set because file access is positional and bounded.
The optional no-Parquet core build measured 9.92 MiB in the Plan 1 probe and is reported separately.
The release binaries include Parquet, the Phase 6–8 features and syntax highlighting; the older
12.59 MiB Linux row in [docs/measurements.md](docs/measurements.md) predates them. The release
profile moved to `opt-level = "s"` on 2026-12-09 to keep headroom under the 15 MiB gate; that pass
re-measured Windows only, so the Linux figure is projected until the CI `syntax-size` job runs.

## Known gaps

- Custom `.sublime-syntax` definitions are not supported yet, and highlighting is off for very
  large files or very long lines by design.
- A per-file encoding choice is remembered for the path and, through the file's size and first
  bytes, for a renamed or copied file. A file whose content changed is detected again. Convert &
  Save still rewrites the bytes.
- Editor font size applies to the text and hex views. The rendered Markdown has its own text
  size under Settings → Markdown. Recent files are in File > Recent Files and under Settings →
  Files.
- macOS "Open with": Finder passes files as Apple Events, which the app does not handle yet. Windows
  and Linux associations work.
- Manual GUI sign-off for the Phase 5 (encoding/tabs) and Phase 6 (search/replace/tail) flows, and a
  real-process crash-recovery kill/relaunch drill. The checks are listed in
  [docs/uat-checklist.md](docs/uat-checklist.md). Fuzzing covers the Mermaid, Parquet, journal and
  config parsers, and the save tests inject faults mid-stream, in an in-place patch and into a
  missing folder.
- No code signing or notarization, so SmartScreen and Gatekeeper warn on first launch.

## Building

Requires [rustup](https://rustup.rs). The toolchain version is pinned in `rust-toolchain.toml` and is
installed automatically.

```sh
cargo build --release
```

Every feature is on by default, so this build matches the release: syntax highlighting, Parquet,
CSV/TSV, Markdown and hex. Highlighting costs about 0.8 MiB on Linux.

For a smaller build without highlighting, drop the `syntax` feature:

```sh
cargo build --release --no-default-features --features glow,bundled-mono,parquet-all
```

On Linux you need the usual X11/Wayland and OpenGL development packages for winit and glow.

## Running

```sh
target/release/whim path/to/file
```

You can also use File > Open (Ctrl/Cmd+O) or drag a file onto the window. Multiple files open in tabs.

## Releases

The `v0.1.0-rc.3` release has six assets (published 2026-12-13):

| Platform | CPU | Asset |
|----------|-----|-------|
| Windows | Intel/AMD x64 | `whim-v0.1.0-rc.3-windows-x64.zip` |
| Windows | ARM64 | `whim-v0.1.0-rc.3-windows-arm64.zip` |
| Linux | Intel/AMD x64 | `whim-v0.1.0-rc.3-linux-x64.tar.gz` |
| Linux | ARM64 | `whim-v0.1.0-rc.3-linux-arm64.tar.gz` |
| macOS | Intel x64 | `whim-v0.1.0-rc.3-macos-x64.zip` |
| macOS | Apple Silicon | `whim-v0.1.0-rc.3-macos-arm64.zip` |

There is no 32-bit package. Whim needs a 64-bit address space for its file offsets, and
`src/lib.rs` refuses a 32-bit target. `SHA256SUMS` covers all six, and the notes live in
[docs/release-notes/v0.1.0-rc.3.md](docs/release-notes/v0.1.0-rc.3.md). The macOS asset unzips to
`Whim.app` (double-click in Finder or run `ditto -x -k whim-v0.1.0-rc.3-macos-arm64.zip .`).

## macOS

`Whim.app` is ad-hoc signed and not notarized, so macOS blocks the first launch:

- macOS 15 (Sequoia) and later: open Whim.app once, then System Settings › Privacy & Security › "Open Anyway" next to the Whim message, and confirm.
- macOS 14 and earlier: right-click Whim.app › Open, then Open.
- Any version (Terminal): `xattr -dr com.apple.quarantine /path/to/Whim.app`

macOS "Open with" (Apple Events) is not implemented yet; open files from the terminal or drag them
onto the window. The v0.1.0-rc.3 assets are published on GitHub.

## Development tools

The `xtask` crate holds the measurement harness:

```sh
cargo xtask sparse --size 20GiB target/big.sparse.bin   # create a sparse test file (takes no real disk space)
cargo xtask check-size --max-mb 15                      # stripped binary size gate
cargo xtask check-default                              # build + lint the default features; warnings fail
cargo xtask measure --runs 10                           # startup, idle RAM and CPU
cargo run --release --example preview_bench              # Markdown preview timing budgets
cargo test --workspace                                  # unit and integration tests
```

CI runs fmt, clippy and tests on Windows, Linux and macOS for every push, plus a headless render
smoke, fuzz targets on pull requests and a nightly schedule, hard size gates for the default build
and the `syntax` variant, and a macOS end-to-end workload gate (first page, go-to, search, scroll).
Footprint measurements on the software-GL Linux and Windows runners are report-only. The
`size-probe` job (`workflow_dispatch`) builds the default, no-Parquet, Snappy-only and `syntax`
variants; results are tracked in [docs/measurements.md](docs/measurements.md).

## Roadmap

1. **Toolkit & footprint gate** — complete (2026-11-01).
2. **Core storage & read-only viewers** — complete (2026-11-20); positional reads, no mmap.
3. **Editing, undo & hex overwrite** — complete (2026-11-20).
4. **Safe save & recovery** — complete (2026-12-05).
5. **Encodings, tabs & file-change safety** — automated work complete (2026-12-05); manual GUI UAT
   pending.
6. **Search, replace & tail mode** — complete (2026-12-07); manual GUI UAT pending.
7. **Syntax highlighting & Markdown view** — complete and included in the release builds: viewport
   highlighting, Markdown fences and search marking; custom syntax definitions pending.
8. **OS integration, preferences & release** — CLI, single instance, Windows/Linux associations,
   session restore, editor font size, the recent-files menu and the tag release workflow shipped;
   macOS associations and publishing pending.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

The bundled JetBrains Mono font is licensed under the SIL Open Font License 1.1
([assets/fonts/OFL.txt](assets/fonts/OFL.txt)).

Unless you explicitly state otherwise, any contribution you intentionally submit for inclusion in this work,
as defined in the Apache-2.0 license, is dual licensed as above, with no additional terms or conditions.
