---
phase: 03-editing-undo-hex-overwrite
plan: 02
subsystem: doc-indexing
tags: [lineindex, doc, piecetable, undo, dirty]
requires: [03-01]
provides: [incremental-lineindex, editable-doc]
key-files.created: []
key-files.modified:
  - src/lineindex.rs
  - src/doc.rs
  - src/app.rs
key-decisions:
  - `LineIndex` stores explicit checkpoint `offsets` alongside `cum` and shifts checkpoints past edited ranges on `apply_edit` so line numbers stay exact without re-scanning
  - `Doc` owns `PieceTable`, `UndoStack`, and `Option<Arc<FileSource>>`, supporting `Doc::new_empty` ("Untitled"), `apply_edit`, `overwrite_byte`, `undo`, `redo`, `is_dirty`, and `eol_bytes`
requirements-completed:
  - EDIT-01
  - EDIT-03
  - HEX-04
---

# Phase 03 Plan 02: Incremental LineIndex & Editable Doc Summary

Integrated `PieceTable` and `UndoStack` into `Doc` and added incremental edit checkpoint shifting to `LineIndex`.

### What was built

* `src/lineindex.rs`: added explicit `offsets: Vec<u64>` and `apply_edit(offset, old_len, old_nl, new_len, new_nl)` shifting downstream checkpoints and invalidating interior checkpoints on delete. 10 tests pass including `incremental_edit_keeps_line_numbers_exact`.
* `src/doc.rs`: replaced `source: FileSource` with `buffer: PieceTable` + `undo: UndoStack` + `file_source: Option<Arc<FileSource>>`; added `new_empty`, `is_dirty`, `eol_bytes`, `apply_edit`, `overwrite_byte`, `undo`, `redo`. 5 tests pass including `shared_undo_across_text_and_hex_and_dirty_flag`.
* `src/app.rs`: updated callers to use `doc.buffer` and `doc.buffer.snapshot()`.

### Deviations from Plan

None.

## Self-Check: PASSED

Ready for plan 03-03.
