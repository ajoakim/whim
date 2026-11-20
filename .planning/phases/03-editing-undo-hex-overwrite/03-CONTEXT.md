# Phase 3: Editing, Undo & Hex Overwrite - Context

**Gathered:** 2026-11-19
**Status:** Ready for planning

<domain>
## Phase Boundary

User can edit a file of any size in text or hex (insert, delete, replace, cut/paste, inline IME composition, hex byte overwrite), with bounded shared undo/redo across both views and memory growing only with edits. Requirements: EDIT-01, EDIT-02, EDIT-03, EDIT-04, HEX-02, HEX-04. Saving to disk is Phase 4 (SAVE-*); multi-file tabs and encoding switching are Phase 5.

</domain>

<decisions>
## Implementation Decisions

### Piece Table & Buffer Model
- D-01: B-tree piece table (`src/piecetable.rs`) over original read-only `Option<FileSource>` plus append-only `add: Vec<u8>` buffer, implementing `TextSource` and bumping `version()` on every edit — O(log N) edits, RAM proportional only to edits, layout cache auto-invalidates via `version()`.
- D-02: Line numbers stay accurate after edits by incrementally tracking edited byte/newline deltas (per-piece newline counts / checkpoint adjustment) without re-scanning a 20 GB file.
- D-03: Support `File > New` (`Ctrl+N`) creating an empty "Untitled" `Doc` backed by an empty `PieceTable` (no `FileSource`) so the user can type immediately.
- D-04: Enter key inserts the document's detected EOL (`\r\n` for `EolKind::Crlf`, `\n` otherwise).

### Text Editing, Clipboard & IME
- D-05: Static caret (no blink timer, idle CPU stays 0%) positioned at `sel.head` in text view. Typing inserts UTF-8 at caret (replacing active selection), Backspace/Delete removes one UTF-8 char or active selection, Tab inserts `\t`, Enter inserts detected EOL, and edits auto-scroll to keep the caret visible.
- D-06: Cut and Paste reuse Phase 2 size tiers (`<= 16 MiB` immediate, `16..256 MiB` confirm modal, `> 256 MiB` refused). Cut copies first (respecting tiers) then deletes selection as one undoable edit.
- D-07: Inline IME composition at the caret (replaces Phase 1 top-left probe strip): underline preedit in `ACCENT`, publish `IMEOutput { cursor_rect }` at the caret, commit inserts into the piece table as one undoable edit, Esc cancels without modifying the buffer.
- D-08: Bounded undo/redo stack (`src/undo.rs`) with both entry cap (1,000 groups) and retained-byte budget (64 MiB), evicting oldest entries when exceeded. Consecutive single-char typing within 500 ms (until whitespace, navigation, or selection change) coalesces into one undo group; paste, cut, and hex overwrite are each one group.

### Hex Byte Overwrite & Shared Undo
- D-09: Hex view supports nibble-by-nibble overwrite in the hex column (`0-9`/`a-f`/`A-F` overwrites high then low nibble and advances; Esc cancels half-typed byte) and printable ASCII overwrite in the ASCII column (`Tab` toggles active sub-column). Strictly fixed-length overwrite (never inserts/deletes bytes; `HEX-06` is v2).
- D-10: Single shared `UndoStack` on `Doc` across text and hex views (`Ctrl+Z` undo, `Ctrl+Y` / `Ctrl+Shift+Z` redo), restoring selection/caret and keeping byte position across view switches.
- D-11: Dirty indicator `•` shown next to the tab filename whenever `buffer.version() != clean_version` (undoing back to `clean_version` clears it). `File > Save` stays disabled (`"Coming in Phase 4"`) until Phase 4.
- D-12: Modified bytes in hex view render in `ACCENT` color so overwritten bytes are visually distinct from unmodified file bytes.

### Carried from Phases 1–2 (locked)
- D-13: Toolkit egui/eframe 0.37 + glow; no idle `request_repaint` (idle CPU ~0%); stripped size `<= 10 MB`; settled idle footprint `<= 70 MB`.
- D-14: Never load a whole file into memory; all reads go through `TextSource`.

### Claude's Discretion
- Exact B-tree branching factor, piece coalescing heuristics, and exact per-piece metadata layout.
- Whether `PieceTable` stores byte slices via `Arc<dyn TextSource>` or `Option<Arc<FileSource>>` so background workers can still hold snapshots cleanly.

</decisions>

<code_context>
## Existing Code Insights

### Reusable Assets
- `src/source.rs` (`TextSource` trait with `len`, `version`, `read_range`, `MemSource`, `EolKind`).
- `src/filesource.rs` (`FileSource` positional-read source with 16 x 64 KiB LRU cache).
- `src/selection.rs` (`Selection`), `src/copy.rs` (`CopyKind`, `CopyTier`, `tier`, `spawn_copy`).
- `src/ime.rs` (`ImeProbe` state machine for preedit/commit/escape).
- `src/view/textview.rs` (virtualized layout cache keyed on `source.version()` and `source.len()`).
- `src/view/hexview.rs` (16-byte rows, `HexColumns`, cell-arithmetic hit-test).
- `src/doc.rs` (`Doc`), `src/dialogs.rs` (`CopyDialog`), `src/app.rs` (menus, shortcuts, tab strip, status bar).

### Established Patterns
- Pure, egui-free core modules with colocated `#[cfg(test)]` property/unit tests.
- `TextView` layout cache already invalidates on `(content_w, wrap, ppp, source.version(), source.len())`.

### Integration Points
- `Doc.source` transitions from `FileSource` to `PieceTable` (wrapping `Option<Arc<FileSource>>`) implementing `TextSource`.
- `LineIndex` consults `PieceTable` edits or applies edit deltas so line numbers stay accurate after edits.
- `TextView` and `HexView` emit edit intents (`EditOp` / `HexEditOp`) applied by `Doc` through `PieceTable` + `UndoStack`.

</code_context>

<specifics>
## Specific Ideas

No specific external references beyond Notepad++ / VS Code standard editing shortcuts (`Ctrl+Z`, `Ctrl+Y`/`Ctrl+Shift+Z`, `Ctrl+X`, `Ctrl+V`, `Ctrl+N`, `Backspace`, `Delete`, `Enter`, `Tab`).

</specifics>

<deferred>
## Deferred Ideas

- Saving to disk / in-place hex patch / crash recovery journal → Phase 4.
- Multiple open tabs / close-without-saving prompt → Phase 5.
- Insert/delete bytes in hex view → v2 (`HEX-06`).

</deferred>
