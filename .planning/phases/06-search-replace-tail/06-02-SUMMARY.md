---
phase: 06-search-replace-tail
plan: 02
subsystem: replace
tags: [replace, regex, captures, undo-group, transaction, cancellation, utf-16, shift-jis, encoding, journal]
requires:
  - phase: 06-01
    provides: CompiledQuery, ScanConfig, scan_with_progress, exact SearchMatch file offsets, decoded match text
  - phase: 04-safe-save-recovery
    provides: recovery journal record/replay and clean-save journal lifecycle
  - phase: 03-editing-undo-hex-overwrite
    provides: UndoEntry, bounded UndoStack, PieceTable snapshots and version semantics
provides:
  - UndoItem::{Single, Group}, push_group, group-aware undo/redo bookkeeping
  - ReplaceSpan, ReplacePlan, build_replace_plan, ReplaceJob/ReplaceMsg/spawn_replace_plan
  - Doc::replace_current, apply_replace_plan, ReplaceSummary
  - Doc::start_replace_all/cancel_replace_all/handle_replace_msg/replace_running with progress, stale guard and cancel-before-commit
  - UTF-16/legacy replacement encoding via Encoding::encode_text_checked
affects: [06-03 search panel, 06-04 replace UI, 06-05 tail, 06-06 verification, 07 markdown marking]

tech-stack:
  added: []
  patterns:
    - "A Replace All plan stores only exact spans plus replacement bytes; the source is scanned once and never copied whole"
    - "Old span bytes are read exactly once before the first mutation, so a read failure cannot leave a partial transaction"
    - "Spans apply high-to-low, then the undo group is normalized into ascending document order with higher offsets shifted by lower length deltas"
    - "One UndoItem::Group occupies one stack slot; undo applies inverses in reverse document order and redo in forward order"
    - "Replace workers send progress over mpsc, check cancellation after final progress and immediately before commit, and discard stale snapshot plans"

key-files:
  created:
    - src/replace.rs
  modified:
    - src/undo.rs
    - src/doc.rs
    - src/piecetable.rs
    - src/search.rs
    - src/encoding.rs
    - src/lib.rs

key-decisions:
  - "UndoItem::Group stores entries in ascending document order. For Replace All, apply_replace_plan applies spans high-to-low, reverses the entries, shifts higher offsets by the cumulative delta of lower replacements, and copies the transaction's endpoint version/selection onto the first/last entry. This keeps both undo (reverse) and redo (forward) offset-correct."
  - "Replace All pre-reads every old span into memory before mutating. The same bytes are moved into UndoEntry, eliminating the previous double read and making read failure atomic at the cost of retaining the inverse bytes needed for one-undo."
  - "build_replace_plan uses search::scan_with_progress with usize::MAX results, expands regex captures on the decoded match text, and encodes with Encoding::encode_text_checked. Zero-width matches are retained once per offset; empty replacements are valid plans."
  - "encoding_rs has no UTF-16 encoder, so Encoding::encode_text_checked writes UTF-16LE/BE code units directly without a BOM. Doc::encode_input now uses the same helper."
  - "Replace All is refused in tail mode, while a save/convert runs, or while another replace runs. Done rechecks cancellation, tail mode and the buffer version before applying anything."
  - "The worker sends Progress then Done/Cancelled/Error; cancellation during the final progress callback is rechecked before returning a plan. No plan is applied on Cancelled or Error."
  - "ReplaceError::Scan was added beyond the plan's Cancelled/Source/Encoding variants for oversized matches and rejected overlapping spans; Doc rejects invalid/out-of-range plans with SourceError::Changed."

requirements-completed: [SRCH-05]
requirements-partial: [SRCH-04]
duration: ~2h (implementation, audits, verification)
completed: 2026-12-06
status: complete
commits: 2
plan_head_before: bb9aeb5
plan_head_after: 4cc4dc8
---

# Phase 6 Plan 02: Streaming Replace Transaction Summary

**Replace All now streams a plan over any TextSource, expands regex captures and document-encoded replacement text, applies every span as exactly one undo transaction, and can be cancelled before commit without changing a byte. Replace-current uses the same apply-edit path. 313 unit tests, 16 integration tests and 23 xtask tests pass; clippy and fmt are clean.**

## Performance

- **Duration:** ~2h across implementation, two audits and verification
- **Completed:** 2026-12-06
- **Tasks:** 4/4
- **Files created/modified:** `src/replace.rs` plus six production modules and tests

## Accomplishments

- `UndoStack` now holds `UndoItem::{Single, Group}`. A group is one stack slot, never splits during eviction, and undo/redo apply its entries in reverse/forward document order. Clean-state checks and endpoint selection survive groups.
- `replace::build_replace_plan` streams through the 06-01 scanner with no result cap, expands `$1`/`${name}` captures on decoded match text, and encodes replacement bytes in UTF-8, UTF-16LE/BE, or legacy codecs. It rejects unrepresentable legacy text and oversized/overlapping plans.
- `replace::spawn_replace_plan` provides a cancellable worker with progress, batch-free plan transfer, and `Done`/`Cancelled`/`Error` terminal messages. A final cancellation is rechecked after the last progress callback.
- `Doc::apply_replace_plan` pre-reads every old span once, applies spans high-to-low, journals each edit, normalizes the group for offset-correct redo, sets the batch selection, and pushes one undo group. A failed preflight leaves the buffer, index, journal and undo stack untouched.
- `Doc::replace_current` returns the byte delta through the existing apply-edit path with one undo entry.
- `Doc::start_replace_all` snapshots the buffer, exposes `replace_progress`/`replace_saving_label`, and refuses tail mode, a running save, or another replace. `Done` rechecks cancellation, tail mode and the snapshot version before applying; `Cancelled`/`Error`/stale plans apply nothing.
- UTF-16 replacement bytes are code units without a BOM, never mid-file BOM bytes. `Encoding::encode_text_checked` also fixes `Doc::encode_input` for UTF-16, which previously relied on an unavailable `encoding_rs` encoder.

## Task Commits

1. **Tasks 1-4: grouped undo, streaming planner, batch apply, replace lifecycle** — `cd71235` (feat)
   - `src/undo.rs`, `src/replace.rs` (new), `src/doc.rs`, `src/piecetable.rs`, `src/search.rs`, `src/encoding.rs`, `src/lib.rs`

2. **Multi-span normalization regression tests** — `4cc4dc8` (test)
   - `src/doc.rs`, `src/replace.rs`

Planning metadata (this summary, STATE, ROADMAP, REQUIREMENTS) is committed separately.

## Verification

| Check | Result |
|-------|--------|
| `cargo test -p whim --lib replace::` | **11 passed**, 0 failed |
| `cargo test -p whim --lib doc::` | **42 passed**, 0 failed |
| `cargo test -p whim --lib undo::` | **5 passed**, 0 failed |
| `cargo test -p whim --lib encoding::` | **14 passed**, 0 failed |
| `cargo test -p whim --lib search::` | **38 passed**, 0 failed |
| `cargo test --workspace` | **313 unit + 16 integration + 23 xtask**, 0 failed |
| `cargo clippy -p whim --all-targets -- -D warnings` | clean |
| `cargo fmt --check` | clean |

Coverage highlights:
- Literal and regex-capture plans, UTF-16LE and Shift-JIS replacement bytes, forced small chunks, zero-width `(?m)^` plans and empty replacements.
- Cancel mid-scan and cancel during final progress; both return `Cancelled` and no plan.
- One undo/redo for a two-span transaction; length-changing spans keep offsets and line indexing correct.
- Three length-changing spans and a zero-width insertion combined with length-changing spans undo/redo in offset order; zero-width matches at forced chunk boundaries plan once each.
- Three unordered spans apply safely; out-of-order input is sorted.
- Replace-current delta and undo; group undo that does not reach clean keeps append-only inverse journal records and replays exactly.
- Stale `Done` after a buffer edit is refused; `Cancelled`/cancelled `Done` leave bytes untouched; tail toggled during the job refuses commit.
- A failing source after its first read proves Replace All does not partially apply; buffer version and undo count stay unchanged.
- UTF-16 Replace All through `Doc` keeps document bytes and undoes back to the original seed.

The 20 GB Replace All smoke and interactive UI are **not run** by this automated executor; the streaming read bounds, cancellation and encoding tests are automated proxies. Phase 06-06 owns the manual UAT.

## Deviations from Plan

### 1. [Design] Batch entries normalized into ascending document order

- **Found during:** transaction ordering analysis and audit 2.
- **Issue:** Applying spans high-to-low gives correct undo offsets, but simply reversing entries for redo is wrong when a lower replacement changes length. The higher entry's recorded offset belongs to the pre-low-edit coordinate space.
- **Fix:** After high-to-low application, reverse entries into document order, shift each higher offset by the cumulative delta of lower spans, and copy the transaction's pre/post version and selection onto the first/last entry. Undo then walks reverse and redo forward with offsets valid in each direction. The group remains `UndoItem::Group(Vec<UndoEntry>)` per the plan.
- **Verification:** `replace_plan_changing_lengths_keeps_offsets_and_index_correct`, `replace_plan_is_one_undo_transaction_and_redo_reapplies`, `group_undo_after_length_changes_journals_inverses_and_replays`.

### 2. [API] Extra `ReplaceError::Scan` and invalid-plan `SourceError::Changed`

- **Found during:** implementing oversized matches and rejecting unsafe plan layouts.
- **Issue:** The plan listed only `Cancelled`, `Source`, and `Encoding`, but a scanner stop for an oversized match needs an error rather than a silent partial plan. `Doc::apply_replace_plan` also returns `SourceError`, so an out-of-range/overlapping manual plan maps to `Changed`.
- **Fix:** Added `ReplaceError::Scan(String)` and documented that malformed plans return `SourceError::Changed`. The planner never emits either for a valid streamed plan.

### 3. [Atomicity] Old bytes pre-read once

- **Found during:** audit 2.
- **Issue:** A preflight read followed by a second read in `apply_edit_entry` left a window where a source failure could partially apply a plan.
- **Fix:** `apply_replace_plan` reads all old spans once, then `apply_edit_entry_with_old` moves those bytes into the undo entries. The single public `apply_edit` path still reads once for ordinary edits.

### 4. [Encoding] Central UTF-16 encoder

- **Found during:** the UTF-16 replacement test.
- **Issue:** `encoding_rs` has no UTF-16 encoder; `encoding_rs().encode()` returned no usable UTF-16 bytes. The existing `Doc::encode_input` test compared against the same broken encoder.
- **Fix:** Added `Encoding::encode_text_checked`/`encode_text` (UTF-16 code units, no BOM) and routed both `replace` and `Doc::encode_input` through it. Tests now assert literal UTF-16LE bytes and a surrogate pair.

### 5. [Scope] Tail placeholder and no UI wiring

- `Doc.tail: bool` is initialized false and checked by Replace All; the actual tail worker/read-only UI remains 06-05. No egui/app.rs changes were made, so Replace All is engine/doc only until 06-03/06-04.

## Known Limitations

- **UI not wired:** there is no Replace All button, result-row refresh, or interactive cancel surface yet. 06-03/06-04 own those.
- **One-undo memory:** pre-reading and retaining inverse old bytes means a Replace All that matches most of a very large file can retain a large transaction. This is inherent to the current byte-based undo model; planning bytes alone are proportional to matches. The 20 GB replace smoke is deferred to 06-06.
- **Atomicity scope:** preflight makes read failure atomic before mutation. A panic or process crash during the high-to-low mutation loop is recovered through the journal, not by in-process rollback.
- **Group metadata:** the plan-mandated `Group(Vec<UndoEntry>)` shape reuses endpoint `UndoEntry` fields for transaction version/selection. This is documented and tested, but a dedicated transaction metadata type would be cleaner.
- **No cross-file or tail Replace All:** 06-03/06-04/06-05 respectively.

## Next Phase Readiness

- 06-03 can spawn a `SearchJob` and display `SearchMsg`; 06-04 can call `Doc::replace_current`/`start_replace_all`, poll `handle_replace_msg`, and use `replace_running()` to disable edits.
- `ReplacePlan` is `Clone`/`Debug`/`Default`; `ReplaceSpan` carries exact file byte ranges and encoded replacement bytes.
- `Doc::apply_replace_plan` works for UTF-8, UTF-16 and legacy bytes; 06-06 should add a 20 GB/manual Replace All UAT and verify the one-undo behavior in the UI.
- `Doc.tail` is ready for 06-05 to own the read-only follow state.

## Self-Check: PASSED

- Files verified: `src/undo.rs`, `src/replace.rs`, `src/doc.rs`, `src/piecetable.rs`, `src/search.rs`, `src/encoding.rs`, `src/lib.rs`
- Commits verified: `cd71235` (feature), `4cc4dc8` (multi-span tests)
- `cargo test --workspace`: 313 unit + 16 integration + 23 xtask passed
- `cargo clippy -p whim --all-targets -- -D warnings`: clean
- `cargo fmt --check`: clean

---
*Phase: 06-search-replace-tail*
*Completed: 2026-12-06 (replace transaction; UI/tail remain)*
