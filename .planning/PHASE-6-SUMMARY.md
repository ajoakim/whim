# Phase 6 Summary: Search, Replace & Tail

**Status:** executing — 2 of 6 plans complete.

## Delivered

- **06-01 — streaming search engine.** Literal (memchr fast path) and Rust-regex queries with case/whole-word options; positional chunk scanning with cancellation, progress and a 50,000 stored-result cap; decoded-offset checkpoints map matches back to exact UTF-8, UTF-16 LE/BE and legacy-codec file bytes.
- **06-02 — replace transaction.** Streaming replacement planning with `$1`/`${name}` expansion, document-encoding-aware replacement text, one grouped undo transaction, atomic refusal on stale input, and cancellation before commit leaving the document byte-identical.

The engine and replacement transaction are unit/integration-tested and the full workspace suite passes. They are **not reachable from the window yet**.

## Still pending

- **06-03 — search panel:** per-tab state, bottom Find/Replace panel, streaming virtualized results, app wiring, Ctrl+F/Ctrl+H remap.
- **06-04 — navigation and replace UI:** F3/Shift+F3 and Enter navigation with wrap, replace-current, Replace All progress/cancel, result-offset maintenance.
- **06-05 — tail mode:** per-tab 250 ms follow, bounded append, read-only gating, Follow chip, truncation/deletion handoff.
- **06-06 — verification:** cross-module `search_replace_tail` integration suite, manual UAT, footprint, and `06-VERIFICATION.md`.

## Requirements

SRCH-01 and SRCH-05 are evidenced by 06-01. SRCH-04's engine is complete but its checkbox stays open until the UI is wired. SRCH-02, SRCH-03, OPEN-08 and SRCH-06 (Phase 7 marking) remain pending.
