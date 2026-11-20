---
phase: 03-editing-undo-hex-overwrite
plan: 04
subsystem: app-editing-shell
tags: [app, undo, cut-paste, file-new, dirty-dot]
requires: [03-03]
provides: [phase3-editing-shell, 03-VERIFICATION.md]
key-files.created:
  - .planning/phases/03-editing-undo-hex-overwrite/03-VERIFICATION.md
key-files.modified:
  - src/app.rs
  - docs/measurements.md
key-decisions:
  - `File > New` (`Ctrl+N`) creates an empty "Untitled" `Doc`; `File > Save` stays disabled ("Coming in Phase 4"); tab shows `•` dot when dirty
  - Cut and Paste reuse Phase 2's 16 MiB confirm / 256 MiB hard-cap modal (`PendingClipboardOp`)
  - Stripped glow binary grew only +0.06 MB (5.86 MB -> 5.92 MB, well under 10 MB gate)
requirements-completed:
  - EDIT-02
---

# Phase 03 Plan 04: Editing Shell Wiring & Verification Summary

Wired all Phase 3 editing intents, shared undo/redo, tiered cut/paste, `File > New`, dirty tab indicator, and hex overwrite into `src/app.rs`, and verified the full test suite and size budget.

### What was built

* `src/app.rs`: `File > New` (`Ctrl+N`), disabled `File > Save`, `Edit` menu (`Undo`, `Redo`, `Cut`, `Copy`, `Paste`, `Select All`), `PendingClipboardOp` modal confirmation for large Copy/Cut/Paste, UTF-8/CRLF-aware `Backspace`/`Delete`, `•` dirty tab indicator, and `HexView::show_with_modified` wiring.
* `docs/measurements.md`: appended Phase 3 size gate row (5.92 MB PASS).
* `.planning/phases/03-editing-undo-hex-overwrite/03-VERIFICATION.md`: 5/5 success criteria verified.

### Deviations from Plan

None.

## Self-Check: PASSED

Phase 3 complete. Ready for Phase 4.
