# Architecture

**Analysis Date:** 2026-12-06; **refreshed:** 2026-12-07 by the Plan 9 truth pass.

**Current truth:** storage is positional `FileSource` reads plus a bounded LRU (no mmap); the search/replace engines (`src/search.rs`, `src/replace.rs`) and Markdown/table/Mermaid rendering are implemented; the Phase 6 UI/tail and syntax highlighting are not. The line counts below are approximate and were refreshed for the two largest controllers.

## Pattern Overview

**Overall:** Layered immediate-mode desktop application: a thin binary over a library crate, a single `WhimApp` controller, one `Doc` model per tab, custom-painted virtualized views, and `TextSource`-abstracted storage with background workers.

**Key Characteristics:**
- **Whole files are never held in memory.** `src/source.rs` defines the `TextSource` contract; `src/filesource.rs` implements it with positional reads plus a bounded LRU cache; `src/piecetable.rs` implements it over original bytes plus an in-memory add buffer. Every view, indexer, copier and saver consumes `&dyn TextSource`.
- **Virtualized painting.** `src/view/textview.rs` and `src/view/hexview.rs` lay out and paint only the visible segments/rows; layout width per line is capped through the segment rule in `src/scroll.rs` (`CAP = 10_000`).
- **Immediate-mode state ownership.** Application/UI state lives in `WhimApp` (`src/app.rs`), document state in each `Doc` (`src/doc.rs`), and view-local scroll/layout state in `TextView`/`HexView`; there is no retained widget tree and no global app state.
- **Non-blocking workers with generation stamps.** Open, index, copy and save each run on `std::thread`; results arrive over `mpsc` and are drained once per frame in `WhimApp::drain_workers` (`src/app.rs`). Stale results are discarded by `u64` generation checks.
- **Fail-safe file handling.** Reads verify `(len, modified)` identity; save rewrites stream to a sibling temp file and atomically replace; same-length overwrites patch in place only after an identity check; unsaved edits are journaled best-effort (64 MiB cap) and recovered into their own tab.
- **Requirement-tagged code.** Module docs and comments carry requirement/decision IDs (CORE-xx, SAVE-xx, D-xx) that map to `.planning/REQUIREMENTS.md` and phase context documents.

## Layers

**Binary / process layer:**
- Purpose: parse CLI, configure the renderer and viewport, start eframe, emit the bench contract.
- Location: `src/main.rs`, `src/args.rs`, `src/bench.rs`, `src/backend.rs`
- Contains: `parse_args`, `StartupClock`, `BACKEND`, `renderer()`, Windows console attach.
- Depends on: `whim` library modules and eframe.
- Used by: the OS entry point (`main`), `examples/bare.rs`, and `cargo xtask measure`.

**App shell / controller layer:**
- Purpose: menus, tab strip, shortcuts, dialogs, status bar, worker draining, external-change banners and recovery prompts.
- Location: `src/app.rs` (~3,437 lines), `src/dialogs.rs`, `src/status.rs`, `src/theme.rs`, `src/fonts.rs`, `src/ime.rs`, `src/config.rs`
- Contains: `WhimApp`, `Tab`, `PendingOpen`, `ClosePrompt`, `ReloadPrompt`, `PendingReload`, `SaveConflictPending`, `Status`, `CopyDialog`, native-dialog workers.
- Depends on: every model module and egui.
- Used by: `src/main.rs` via `eframe::run_native`; unit tests inside `src/app.rs`.

**Document model layer:**
- Purpose: per-tab document state and all content transformations.
- Location: `src/doc.rs` (~3,812 lines) plus `src/piecetable.rs`, `src/undo.rs`, `src/encoding.rs`, `src/open.rs`, `src/save.rs`, `src/journal.rs`, `src/copy.rs`, `src/lineindex.rs`, `src/selection.rs`, `src/scroll.rs`, `src/goto.rs`, `src/text.rs`, `src/search.rs`, `src/replace.rs`
- Contains: `Doc`, `SavePlan`, `SaveOutcome`, `UndoStack`, `Encoding`/`ConvertStream`, `Opened`/`OpenError`, `RecoveryJournal`, `LineIndex`, `Selection`, segment decoding.
- Depends on: `TextSource`/`FileSource`, std only (plus `encoding_rs`, `chardetng`, `memchr`).
- Used by: `WhimApp`, views, integration tests.

**Storage layer:**
- Purpose: bounded, checked random access to bytes.
- Location: `src/source.rs`, `src/filesource.rs`
- Contains: `TextSource` (`len`, `read_range`, `version`), `SourceError::{Changed, Io}`, `FileIdentity`, `FileSource` (positional `read_at`/`seek_read` with a 16-block LRU cache), `read_clamped`.
- Depends on: std filesystem and `memchr` (binary sniff is in `src/open.rs`).
- Used by: piece table original source, line index, text/hex views, copy/search/save workers, goto and scroll rules.

**View layer:**
- Purpose: custom virtualized painting and hit testing.
- Location: `src/view/textview.rs` (1,852 lines), `src/view/hexview.rs` (961 lines), `src/view/scrollbar.rs`, `src/view/snap.rs`, `src/view/mod.rs`
- Contains: `TextView` (real-line layout, wrap, gutter, selection, caret, IME preedit, edit intents), `HexView` (adaptive 16–256-byte rows that stretch to the window, offset/hex/ASCII columns, nibble entry), reusable scrollbar, pixel snapping.
- Depends on: `TextSource`, `LineIndex`, `Selection`, `scroll`, `text`, `theme`.
- Used by: `WhimApp::ui`; unit tests.

**Build / verification layer:**
- Purpose: size/startup/RAM gates, sparse test files, macOS bundle assembly, eframe baseline.
- Location: `xtask/src/{main,lib,size,measure,sparse,bundle}.rs`, `examples/bare.rs`, `tests/integration.rs`, `tests/integration/encoding_tabs_safety.rs`
- Depends on: `sysinfo`, `serde_json`, `lexopt`, std.
- Used by: developers and `.github/workflows/ci.yml`.

## Data Flow

**Application frame:**

1. eframe calls `WhimApp::ui` (`src/app.rs:1282`).
2. `StartupClock::on_frame` records the first-frame time and emits the bench line when enabled (`src/bench.rs`).
3. `Status::poll` expires transient messages (`src/status.rs`).
4. `drain_workers` collects dialog, open, index, copy and save messages for every tab (`src/app.rs`).
5. External-change polling runs for each tab: `Doc::poll_change` at most once per 2 s, with a window-focus edge forcing an immediate probe (`src/app.rs`, `src/doc.rs`).
6. Menus, tab strip, dialogs/banners, central view (text or hex) and status bar are painted.
7. No continuous repaint is requested; workers call `request_repaint` after sending a message.

**Open a file:**

1. `whim <path>` parses `Args` in `src/args.rs`; `WhimApp::new` creates the app and calls `add_opening_tab` (`src/app.rs`).
2. `add_opening_tab` inserts a `Tab` with `doc: None` and a `PendingOpen`, increments `open_gen`, and calls `open::spawn_open` on a worker thread.
3. The worker runs `open::open_blocking` (`src/open.rs`): `classify` rejects non-regular files, `FileSource::open` opens the file, `read_clamped` reads at most `HEAD_BYTES` (64 KiB), `looks_binary` sniffs NUL/control density, `encoding::detect` checks BOM → strict UTF-8 → `chardetng`, and `eol_of_sample`/`eol_of_utf16` classifies line endings.
4. `drain_tab_open` checks the generation, constructs `Doc::new`, optionally replays a recovery journal, installs the doc in the tab and requests a repaint.
5. `Doc::new` stores the `FileSource`, builds the `PieceTable`, seeds `LineIndex` from the head sample, and starts the background indexer; journal creation is left to the first edit (`ensure_journal`).
6. On failure the tab is dropped; with other tabs open the error is a status message, otherwise it becomes the central error state.

**Render and scroll:**

1. `TextView::show` receives a `TextViewCtx` with the `TextSource`, `LineIndex`, encoding, wrap/line-number settings and selection (`src/view/textview.rs`).
2. The view computes the first visible segment from `scroll::segment_at`, then decodes only segments overlapping the viewport +1 using `text::decode_segment_with`.
3. Line numbers come from `LineIndex::line_of`/`total_lines`, which are exact inside the indexed prefix and estimated beyond it; the gutter shows the exactness state (`src/lineindex.rs`, `src/view/textview.rs`).
4. Layout is capped at 10,000 bytes per segment; wrap and horizontal scroll operate on segments, so a multi-GB single line never triggers one giant galley (`src/scroll.rs`).
5. `HexView::show` picks the largest 16-byte-multiple row that fits the window, reads only visible rows, and paints offset/hex/ASCII columns (`src/view/hexview.rs`).

**Background line index:**

1. `lineindex::spawn_indexer` copies a `Box<dyn TextSource>` to a worker (`src/lineindex.rs`).
2. The worker reads 4 MiB at a time (`INDEX_READ`), counts newlines per 64 KiB block (`BLOCK`), and sends `IndexMsg::Batch`/`Progress`/`Done`/`Cancelled`/`Failed`.
3. `LineIndex::apply` merges batches; `apply_edit` shifts checkpoints after edits; `progress_pct`, `covered`, `total_lines` and `Exactness` feed the status bar and gutter.
4. Memory is one `u64` per 64 KiB block (about 128 KiB per GiB), not one offset per line.

**Edit text:**

1. `TextView` produces `TextEditIntent` values (insert, IME commit, Enter, Tab, Backspace, Delete, Cut, Paste) (`src/view/textview.rs`).
2. `WhimApp::apply_text_intents` resolves the selection range and calls `Doc::apply_edit` (`src/app.rs`).
3. `Doc::apply_edit` encodes the input in the document encoding (`encode_input`), applies `PieceTable::insert/delete/replace`, records `UndoEntry` (with coalescing for typing), applies the line-index delta, writes a journal record, bumps the version and updates the caret (`src/doc.rs`).
4. A failed read/write freezes the doc (`frozen = true`) and surfaces the error; the original bytes are never rewritten in place by the view.

**Hex overwrite:**

1. `HexView` turns typed nibbles/ASCII into `HexEditIntent` (`src/view/hexview.rs`).
2. `WhimApp` calls `Doc::overwrite_byte` → `PieceTable::overwrite_byte` (`src/doc.rs`, `src/piecetable.rs`).
3. The edit joins the same shared `UndoStack` as text; switching views preserves byte position (`top_to_text`, `top_to_text_segment`, `set_top_from_text`).

**Undo/redo:**

1. Each `UndoEntry` stores the affected range, removed bytes and inserted bytes; `UndoStack` bounds history to 1,000 entries / 64 MiB and coalesces typing within 500 ms (`src/undo.rs`).
2. `Doc::undo`/`redo` apply the inverse through the piece table, update the line index and versions, and re-show the caret.
3. `is_dirty` compares the current piece-table version with the clean version.

**Save:**

1. `WhimApp::trigger_save` refuses clean docs, in-flight saves and `path_gone` documents, probes the destination identity, and may intercept with the save-conflict dialog (`src/app.rs`, `save_needs_conflict_prompt`).
2. `Doc::start_save` snapshots the piece table (`PieceSnapshot`) and chooses `SavePlan::decide` (`src/save.rs`): `InPlace` only for pure same-length patches to the buffer's original path, otherwise `Rewrite`.
3. `Rewrite` pre-checks free space (`free_space_bytes` plus `FREE_SPACE_MARGIN`), streams the snapshot in 4 MiB chunks through an optional `ConvertStream`, writes a sibling `.whim-tmp-<pid>-<n>` file with `create_new`, `sync_all`s it, drops handles, and calls `atomic_replace` (`MoveFileExW` on Windows, `rename(2)` on Unix).
4. `InPlace` opens the destination, re-verifies identity through the handle, seeks and writes each patch, then `sync_all`s.
5. `SaveMsg::Progress` drives the status-bar percentage; `SaveMsg::Done`/`Failed`/`Cancelled` become `SaveOutcome` via `Doc::handle_save_msg`, which marks the doc clean, re-identifies the source and preserves undo.
6. Cancellation is cooperative (`AtomicBool`); the temp file is removed on cancel/failure.

**File-change safety:**

1. `Doc::poll_change` probes `(len, modified)` metadata (never reads file bytes) at most every 2 s and on window focus (`src/doc.rs`).
2. A change sets `external_change` and shows the banner; "Keep editing" calls `Doc::adopt_external`, which reidentifies the `FileSource` and swaps the piece table's original while keeping add-buffer edits at their offsets (`FileSource::reidentified`, `PieceTable::swap_original`).
3. "Reload" confirms when dirty, re-opens on a worker and replaces the doc in place via `Doc::reset_for_reload`.
4. Deletion/rename-away sets `path_gone`; in-place Save is disabled, Save As remains available, and read failures freeze rendering instead of crashing.

**Crash recovery:**

1. `RecoveryJournal::open` creates `journal-<pid>-<millis>.whimjrnl` in the OS app-data recovery dir on the first edit (`src/journal.rs`).
2. Each record stores `(offset, old_len, new_bytes)`; the journal is capped at 64 MiB and reports a one-shot "journal full" notice.
3. At startup `scan_journals` parses headers/records, ignoring corrupt tails; journals owned by a live PID are filtered out (`journal_from_live_process`).
4. Recover opens the base file in its own tab and replays records through `Doc::replay_journal`, or recovers into a new Untitled tab when the base is gone/Untitled. The journal file is deleted only after every record applies; partial or failed recovery re-surfaces the session.

**Tabs and close prompts:**

1. `WhimApp` holds `Vec<Tab>` and an active index; each `Tab` has an id, an optional `Doc`, and an optional pending open (`src/app.rs`).
2. Every command acts on `active_doc`; worker drain loops cover all tabs, and non-active save failures are prefixed with the tab name.
3. Closing a dirty tab spawns the native Save/Don't Save/Cancel dialog; choosing Save gates the close on a terminal `Saved` outcome (`ClosePrompt::SavingThenClose`).
4. Closing a tab clears any dangling close/reload/save-conflict/replay state for that tab id.

**Copy/cut:**

1. Selection size picks a tier: immediate ≤ 16 MiB, confirm ≤ 256 MiB, over-cap otherwise (`src/copy.rs`).
2. `spawn_copy` streams the selected bytes, converting to display text or hex text with the document encoding, and reports progress/cancel.
3. On success `ctx.copy_text` receives the result; for a cut the range is deleted only after the copy succeeds.

**Go-to:**

1. Ctrl+G opens the go-to box; `goto::parse_goto` accepts line, offset (`0x` or decimal) and percent forms, in text or hex mode (`src/goto.rs`).
2. `goto::resolve` converts the target to a byte offset using `LineIndex` exactness; text and hex views jump to that offset.

## State Management

- **UI state:** `WhimApp` in `src/app.rs` owns tabs, active index, dialogs, recovery sessions, pending replay, status messages, go-to input and focus tracking. No global app state exists; the only process-wide mutable statics are the temp-file sequence `TMP_SEQ` in `src/save.rs` and test-only counters in `src/testutil.rs`.
- **Document state:** `Doc` in `src/doc.rs` owns the piece table, undo stack, line index, views, selection, encoding/EOL state, journal, worker jobs and save state.
- **Cross-thread state:** workers own snapshots/`Arc<dyn TextSource>` and communicate only through `mpsc`; `Arc<AtomicBool>` cancels; `u64` generations reject stale results; `request_repaint` wakes the UI.
- **Persistence:** config JSON is only *written* when the user chooses "Set as default" in the encoding menu (`src/app.rs`, `src/config.rs`); it is not loaded or applied on open yet (see `.planning/codebase/CONCERNS.md`). Session/tabs are not persisted (Phase 8).

## Key Abstractions

**`TextSource`:**
- Purpose: uniform random access to file bytes without whole-file slices.
- Examples: `src/source.rs`, `src/filesource.rs`, `src/piecetable.rs` (`PieceTable`, `PieceSnapshot`)
- Pattern: trait objects (`Arc<dyn TextSource>`, `Box<dyn TextSource>`), `read_range` returning `SourceError` on truncation/identity change.

**`PieceTable`:**
- Purpose: O(log N) insert/delete/replace/overwrite over an immutable original plus an in-memory add buffer.
- Examples: `src/piecetable.rs`
- Pattern: weight-balanced B-tree (`B = 16`, max 32 children) keyed by cumulative byte length; `PieceSnapshot` gives workers an immutable view; `same_length_patches` enables in-place saves; `modified_mask` drives hex modified-byte highlighting.

**`LineIndex`:**
- Purpose: line↔offset mapping without per-line storage.
- Examples: `src/lineindex.rs`
- Pattern: cumulative newline counts per 64 KiB block, background batches, exact inside `covered`, average-based estimate beyond it, incremental `apply_edit` deltas.

**`Encoding` / `ConvertStream`:**
- Purpose: one codec definition for display, indexing, editing, search (planned) and conversion.
- Examples: `src/encoding.rs`
- Pattern: enum wrapper over `encoding_rs` plus UTF-16 special cases; streaming decoder/encoder state survives chunk boundaries; BOM preservation flags.

**`SavePlan` / `SaveJob`:**
- Purpose: choose in-place patch vs atomic streaming rewrite and run it cancellably.
- Examples: `src/save.rs`
- Pattern: pure `decide` function, worker + `SaveMsg`, temp-file + atomic replace, free-space pre-check.

**`RecoveryJournal`:**
- Purpose: durable, append-only record of unsaved edits.
- Examples: `src/journal.rs`
- Pattern: binary header (magic/version/path/file length/mtime) + length-prefixed records, 64 MiB cap, best-effort writes, corrupt-tail tolerant parser, PID liveness filtering.

**`TextView` / `HexView`:**
- Purpose: custom-painted virtualized content views.
- Examples: `src/view/textview.rs`, `src/view/hexview.rs`
- Pattern: pure layout/measurement + egui painter; view state (top offset, scroll epoch, wrap) lives in the view; edit intents bubble up to the app.

## Entry Points

**Desktop binary:**
- Location: `src/main.rs`
- Triggers: user launches `whim [path]` or the OS launches it.
- Responsibilities: parse args, handle `--help`/`--version` before GUI startup, attach the Windows console when needed, configure eframe (glow/wgpu, 1024×720, min 480×320, no eframe font fallback), construct `WhimApp`, run eframe.

**eframe app:**
- Location: `impl eframe::App for WhimApp` in `src/app.rs:1282`
- Triggers: eframe event loop.
- Responsibilities: `ui(&mut self, ui, frame)` — startup clock, status poll, worker drain, external-change poll, menus/central panel/status bar.

**xtask CLI:**
- Location: `xtask/src/main.rs`
- Triggers: `cargo xtask <sparse|check-size|measure|bundle-macos>`.
- Responsibilities: create sparse test files, enforce size budgets, measure startup/RAM/CPU, assemble the macOS bundle.

**Integration test target:**
- Location: `tests/integration.rs` (7-line wrapper) → `tests/integration/encoding_tabs_safety.rs`
- Triggers: `cargo test --test integration`.
- Responsibilities: exercise the public library surface for open → Doc → save → re-open, encodings/EOL, tab-model lifecycles and SAVE-06/07.

## Error Handling

**Strategy:** typed errors at module boundaries, converted to short user-facing messages at the UI edge; background failures never panic the UI; documents degrade to frozen/read-only rather than crashing.

**Patterns:**
- `SourceError::{Changed, Io}` in `src/source.rs` signals truncation/replacement and I/O failure; views paint frozen dimmed content and the app shows an error (`src/view/textview.rs`, `src/app.rs`).
- `OpenError::{Io, NotRegular, …}` exposes `message()` and `short_message()` (`src/open.rs`); open failures become a central error when no tab remains, otherwise a status message.
- `ProbeError` distinguishes gone vs transient I/O so a transient stat failure never blocks a save (`src/filesource.rs`, `save_needs_conflict_prompt`).
- `SaveOutcome::{Saved, SavedWithWarning, Cancelled, Failed}` maps worker results to status-bar text (`src/doc.rs`, `src/app.rs`); `describe_io` produces actionable permission/space/missing-file messages (`src/save.rs`).
- Journal and config parsing are best-effort: corrupt headers are skipped, corrupt journal tails are ignored, config failures yield defaults (`src/journal.rs`, `src/config.rs`).
- `compile_error!` guards enforce 64-bit targets and an explicit renderer (`src/lib.rs`, `src/backend.rs`).
- `unsafe` is limited to platform FFI (Windows console/atomic replace/process query, Unix `kill`) and each block carries a `SAFETY` comment.

## Cross-Cutting Concerns

**Logging:** No logging framework; bench stdout contract (`src/bench.rs`), status-bar messages (`src/status.rs`) and native dialogs (`src/dialogs.rs`).
**Validation:** 247 unit tests across 29 modules plus 16 integration tests (263 total); `cargo fmt --check` and `cargo clippy -D warnings` in CI; size/startup/RAM gates via `xtask`.
**Authentication:** Not applicable.
**Accessibility:** eframe/egui menus and standard widgets get AccessKit support only with the opt-in `accesskit` feature; the custom-painted text/hex canvases expose no AccessKit nodes (documented as best-effort in `CLAUDE.md`/stack research).
**Platform abstraction:** `#[cfg(windows)]` / `#[cfg(unix)]` / `#[cfg(target_os = "macos")]` blocks in `src/main.rs`, `src/save.rs`, `src/journal.rs`, `src/config.rs`, `xtask/src/measure.rs`, `xtask/src/sparse.rs`, `xtask/src/bundle.rs`.

---

*Architecture analysis: 2026-12-06*
