# Whim

A small, fast, cross-platform file editor for **files of any size**, in the spirit of Notepad++, with a
built-in Markdown view and a hex view.

The core promise: any file, from a 2 KB config to a 20 GB log, opens instantly and can be viewed and
edited **without the whole file ever being loaded into memory**.

> **Status: active development, not yet a release.** Phases 1–4 are complete. Phase 5's automated
> work is complete, but its manual GUI sign-off is pending. Phase 6 is in progress: the search and
> replace engines are implemented, while the search panel, replace UI and tail mode are not. Rendered
> Markdown, tables and Mermaid diagrams are shipped; syntax highlighting is not.
> See [What works today](#what-works-today) and [Known gaps](#known-gaps).

## Goals

- **Huge files are first-class.** Files are read through positional reads with a bounded chunk cache,
  and edits live in a piece table. RAM grows with edits, not file size.
- **Instant.** The window appears in a few hundred milliseconds, and the first page of a 20 GB file
  should appear in under a second. The end-to-end first-page/jump/scroll/search budgets are not yet
  gated in CI.
- **Light.** It uses tens of MB of RAM when idle and close to zero CPU. The release target is a single
  portable binary under about 15 MB, with no installer or runtime.
- **Cross-platform.** Windows, Linux and macOS are all first-class.
- **Minimal UI.** Tabs, the editor and a status bar. Everything else lives in menus.

## What works today

| Area | State |
|------|-------|
| Open and view | CLI path, File > Open (Ctrl/Cmd+O), drag and drop, multi-file tabs; virtualized text and hex views; jump to line/offset; background line indexing; binary-file banner |
| Editing | Insert/delete/replace anywhere; selection, cut/copy/paste with size caps; bounded undo/redo; IME composition; hex byte overwrite sharing the same undo history |
| Save and recovery | Atomic rewrite saves, in-place same-length patching, Save As, free-space check, progress/cancel, clean permission errors; an append-only recovery journal with a startup Recover/Discard banner |
| Encodings | BOM/UTF-8/chardetng detection, status-bar labels, UTF-16 LE/BE and legacy codecs, EOL detection and conversion, invalid-byte display and byte-preserving saves; Convert & Save is available |
| Tables | Read-only CSV/TSV previews, plus Parquet previews in the default build. Parquet is optional (`parquet-all` default; `parquet-snap` for constrained builds); table paging is not implemented |
| Markdown | Source/rendered toggle for `.md` files; inert HTML, no remote images or file access, safe links; GFM tables and task lists; Mermaid diagrams |
| Search and replace | Streaming literal/regex search engine and one-undo replace transaction are implemented and unit/integration-tested; there is **no search panel, F3/Shift+F3 UI, Replace UI or search-match marking yet** |
| Syntax highlighting | **Not implemented.** An optional `syntax` feature and size probe exist for the budget spike; no highlighter is wired into the text or Markdown views |
| Distribution | CI publishes a macOS arm64 `.app` zip. Windows/Linux are built from source; there are no release artifacts, file associations, recent-files list or session restore yet |

## Measured footprint

Sizes are stripped release binaries; MB/MiB = 1,048,576 bytes. Full method and per-OS rows are in
[docs/measurements.md](docs/measurements.md).

| Metric | Latest result | Budget / note |
|--------|---------------|---------------|
| Linux default size | **12.59 MiB** (13,196,848 B) | 15 MiB hard CI gate; measured in Ubuntu 22.04, 2026-12-07 |
| Windows default size | **9.63 MiB** (10,100,224 B) | 15 MiB hard CI gate; local release, 2026-12-07 |
| Default + `syntax` size | **14.60 MiB** (15,313,544 B) | 15 MiB gate; probe only, 0.40 MiB headroom for Plan 4 |
| Warm startup median | **241.9 ms** | Phase 5 local measurement; 300 ms Phase 1 gate, ~200 ms project target |
| Idle footprint | **70.4 MB** settled working set | 70 MB budget; 0.6–3.3 % over across two Phase 5 runs, documented as driver/toolkit drift |
| Idle CPU | **0.00 %** | < 1 % |

A 20 GiB sparse file adds no measurable working set because file access is positional and bounded.
The optional no-Parquet core build is 9.92 MiB and is reported separately.

## Known gaps

- Search/replace UI, F3 navigation, Replace All UI, tail mode and search-match marking (Phase 6).
- Syntax highlighting and custom `.sublime-syntax` definitions (Phase 7); the current `syntax`
  feature is only a measured seam.
- Byte-preserving **Re-interpret as** encoding switching. Convert & Save rewrites the file; the
  saved default encoding is written but is not yet read by the open pipeline.
- Windows/Linux release artifacts, single-instance forwarding, file associations, recent files,
  session restore, theme/font preferences and macOS Apple Events (Phase 8).
- Real-process crash-recovery UAT, fuzzing and save-fault injection; the journal has automated replay
  tests but no kill/relaunch test yet.
- Search UI/preview behavior, GUI-flow coverage and a first-page/jump/scroll/search metric gate.

## Building

Requires [rustup](https://rustup.rs). The toolchain version is pinned in `rust-toolchain.toml` and is
installed automatically.

```sh
cargo build --release
```

On Linux you need the usual X11/Wayland and OpenGL development packages for winit and glow.

## Running

```sh
target/release/whim path/to/file
```

You can also use File > Open (Ctrl/Cmd+O) or drag a file onto the window. Multiple files open in tabs.

## macOS

The macOS CI artifact `Whim-macos-arm64` contains `Whim-macos-arm64.zip`. Unzip it (double-click in Finder or run `ditto -x -k Whim-macos-arm64.zip .`) to extract `Whim.app`.

`Whim.app` is ad-hoc signed and not notarized, so macOS blocks the first launch:

- macOS 15 (Sequoia) and later: open Whim.app once, then System Settings › Privacy & Security › "Open Anyway" next to the Whim message, and confirm.
- macOS 14 and earlier: right-click Whim.app › Open, then Open.
- Any version (Terminal): `xattr -dr com.apple.quarantine /path/to/Whim.app`

File associations and "Open with" arrive in a later release. Windows and Linux release artifacts are
not published yet.

## Development tools

The `xtask` crate holds the measurement harness:

```sh
cargo xtask sparse --size 20GiB target/big.sparse.bin   # create a sparse test file (takes no real disk space)
cargo xtask check-size --max-mb 15                      # stripped binary size gate
cargo xtask measure --runs 10                           # startup, idle RAM and CPU
cargo test --workspace                                  # unit and integration tests
```

CI runs tests and the size/startup/RAM budgets on Windows, Linux and macOS for every push. The manual
`size-probe` workflow builds the default, no-Parquet, Snappy-only and `syntax` variants; the normal
`syntax-size` job hard-gates the `syntax` build at 15 MiB.

## Roadmap

1. **Toolkit & footprint gate** — complete (2026-11-01).
2. **Core storage & read-only viewers** — complete (2026-11-20); positional reads, no mmap.
3. **Editing, undo & hex overwrite** — complete (2026-11-20).
4. **Safe save & recovery** — complete (2026-12-05).
5. **Encodings, tabs & file-change safety** — automated work complete (2026-12-05); manual GUI UAT
   pending.
6. **Search, replace & tail mode** — in progress: 06-01 (engine) and 06-02 (replace transaction)
   complete; 06-03…06-06 (UI, navigation, tail, verification) pending.
7. **Syntax highlighting & Markdown view** — Markdown, tables and Mermaid are shipped; syntax
   highlighting and search marking are pending.
8. **OS integration, preferences & release** — not started: single instance, associations, session,
   themes, Windows/Linux release artifacts.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

The bundled JetBrains Mono font is licensed under the SIL Open Font License 1.1
([assets/fonts/OFL.txt](assets/fonts/OFL.txt)).

Unless you explicitly state otherwise, any contribution you intentionally submit for inclusion in this work,
as defined in the Apache-2.0 license, is dual licensed as above, with no additional terms or conditions.
