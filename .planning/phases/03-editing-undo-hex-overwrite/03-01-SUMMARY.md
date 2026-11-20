---
phase: 03-editing-undo-hex-overwrite
plan: 01
subsystem: editing-core
tags: [piecetable, btree, undo, redo]
requires: []
provides: [src/piecetable.rs, src/undo.rs]
key-files.created:
  - src/piecetable.rs
  - src/undo.rs
key-files.modified:
  - src/lib.rs
key-decisions:
  - Weight-balanced B-tree PieceTable (`MAX_LEAF=32`, `MAX_INTERNAL=32`) implements `TextSource` with zero original-file reads on insert/delete/replace/overwrite
  - `PieceSnapshot` clones `Arc<dyn TextSource>`, `Arc<[u8]>` add buffer, and piece tree so background copy workers read edited content safely
  - `UndoStack` enforces both `MAX_ENTRIES=1000` and `MAX_BYTES=64 MiB`, coalesces single-char non-whitespace typing within 500 ms, and tracks `clean_version` for dirty state
requirements-completed:
  - EDIT-01
  - EDIT-03
---

# Phase 03 Plan 01: PieceTable & Bounded UndoStack Summary

Implemented the B-tree-indexed `PieceTable` behind `TextSource` and the bounded, coalescing `UndoStack`.

### What was built

* `src/piecetable.rs`: `PieceTable`, `PieceSnapshot`, `Piece`, `BufferId`, `insert`, `delete`, `replace`, `overwrite_byte`, `modified_mask`, `snapshot`. 4 tests pass including 500-op random property test against `Vec<u8>` and a 20 GiB zero-read edit test.
* `src/undo.rs`: `UndoStack`, `UndoEntry`, `EditOrigin`, `MAX_ENTRIES`, `MAX_BYTES`, `COALESCE_WINDOW`, `push`, `pop_undo`, `pop_redo`, `is_dirty`, `mark_clean`. 3 tests pass.

### Deviations from Plan

None.

## Self-Check: PASSED

Ready for plan 03-02.
