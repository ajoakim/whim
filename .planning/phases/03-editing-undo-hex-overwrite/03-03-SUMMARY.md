---
phase: 03-editing-undo-hex-overwrite
plan: 03
subsystem: view-editing
tags: [textview, hexview, ime, caret, overwrite]
requires: [03-02]
provides: [textview-editing, hexview-overwrite]
key-files.created: []
key-files.modified:
  - src/view/textview.rs
  - src/view/hexview.rs
key-decisions:
  - `TextView` emits `TextEditIntent` (`InsertText`, `Backspace`, `Delete`, `Enter`, `Tab`, `Paste`, `Cut`, `ImeCommit`) and renders static caret + inline IME preedit directly at `sel.head`
  - `HexView` tracks `HexSubColumn` (`Hex` / `Ascii`) and `pending_nibble`, emitting `HexEditIntent::Overwrite` on complete byte edits and rendering modified bytes from `PieceTable::modified_mask` in `ACCENT`
requirements-completed:
  - EDIT-04
  - HEX-02
---

# Phase 03 Plan 03: TextView Inline IME & HexView Byte Overwrite Summary

Implemented editing intents, static caret, and inline IME composition in `TextView`, plus nibble-by-nibble hex overwrite, ASCII overwrite, and modified-byte `ACCENT` highlighting in `HexView`.

### What was built

* `src/view/textview.rs`: `TextEditIntent`, `collect_edit_events`, `caret_screen_pos`, `ensure_caret_visible`, inline IME preedit underlined in `ACCENT` with `IMEOutput { cursor_rect }` at the caret, and empty-file typing support. 8 tests pass.
* `src/view/hexview.rs`: `HexSubColumn`, `HexEditIntent`, `hex_nibble`, `apply_typed_char`, `cancel_pending_nibble`, `show_with_modified` highlighting overwritten bytes in `ACCENT` and underlining half-typed nibbles. 7 tests pass.

### Deviations from Plan

None.

## Self-Check: PASSED

Ready for plan 03-04 (App shell wiring, size gate & Phase 3 verification).
