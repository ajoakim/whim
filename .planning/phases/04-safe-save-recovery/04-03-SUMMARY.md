---
phase: 04-safe-save-recovery
plan: 03
subsystem: ui
tags: [save, save-as, recovery, journal, status-bar, egui, rfd, cancellation, windows]

requires:
  - phase: 04-safe-save-recovery (plan 01)
    provides: SavePlan/SaveJob/spawn_save save engine, same_length_patches, rebase_to_source, free_space_bytes
  - phase: 04-safe-save-recovery (plan 02)
    provides: RecoveryJournal, scan_journals, RecoveredSession, recovery_dir
  - phase: 03-editing
    provides: Doc/PieceTable/UndoStack/LineIndex editing model, workers + notify pattern
provides:
  - "File > Save (Ctrl+S) and File > Save As... (Ctrl+Shift+S) end-to-end: non-blocking rfd save dialog worker, Doc::start_save/handle_save_msg, post-save clean state with undo preserved (D-03) and FileSource close/re-open/re-base (D-01)"
  - "Status-bar save progress ('Saving N%') with ✕ button and Esc cancellation (D-04); edits during an in-flight save are dropped, not applied"
  - "Every edit appends to the recovery journal; clean save, clean undo, reload and clean window close remove it; undo rebuilds the journal from the undo stack so undone edits are never resurrected"
  - "Startup scan_journals + dismissible recovery banner with Recover (replay into reopened base file or Untitled, doc stays dirty) and Discard (delete journal) (D-11)"
  - "One-time status notice when the 64 MiB journal cap stops appends (D-12)"
affects: [04-safe-save-recovery, phase-05-tabs, encoding-phase]

tech-stack:
  added: []
  patterns:
    - "Terminal-worker-message pattern extended to saves: drain SaveMsg in drain_workers, Doc::handle_save_msg filters stale generations and maps terminal msgs to SaveOutcome"
    - "Undo-aware journal rebuild: journal records are always re-derived from UndoStack::entries() after an undo, keeping the journal an exact picture of unsaved state"
    - "Test-injectable journal dir via Doc::journal_dir override so tests never touch the real app-data recovery dir"

key-files:
  created:
    - .planning/phases/04-safe-save-recovery/04-VERIFICATION.md
  modified:
    - src/doc.rs
    - src/app.rs
    - src/dialogs.rs
    - src/status.rs
    - src/undo.rs
    - src/journal.rs
    - docs/measurements.md

key-decisions:
  - "handle_save_msg owns the D-01 close/re-open: on Done the stale FileSource is replaced by a fresh open of the saved file and the piece table re-bases onto it, so cached blocks can never serve pre-save bytes after an in-place patch"
  - "Undo rebuilds the journal from the remaining undo entries instead of leaving stale append-only records: recovery can never resurrect edits the user undid; redo re-appends the re-done edit"
  - "Edits collected while a save is in flight are cleared, not queued: the post-save re-base would discard them anyway, and the save is cancellable"
  - "SaveOutcome has four variants (Saved / SavedWithWarning / Cancelled / Failed) so a successful save whose re-open fails is reported honestly instead of as a save failure"
  - "save_dialog_worker lives in dialogs.rs next to open_dialog_worker (consistent placement); app.rs imports it, satisfying the plan artifact's symbol contract"

patterns-established:
  - "Recovery replay = ordered Doc::replay_journal(records); each replayed edit is undoable and re-journalled, so recovered edits stay crash-protected until saved"
  - "Banner-style recovery UI mirrors the binary-file banner (Panel::top + accent action button), reusing the established banner pattern"

requirements-completed: [SAVE-01, SAVE-02, SAVE-03, SAVE-04, SAVE-05, SAVE-08, SAVE-09]

duration: 65min
completed: 2026-12-05
---
# Phase 04 Plan 03: Save/Save As Wiring & Recovery Banner Summary

**End-to-end Save (Ctrl+S) / Save As (Ctrl+Shift+S) on the cancellable save engine with status-bar progress, in-place hex patching, post-save re-base preserving undo, and a startup crash-recovery banner that replays journal edits into a reopened document.**

## Performance

- **Duration:** ~65 min
- **Started:** 2026-12-05T02:20Z (approx; first commit 42d3a28)
- **Completed:** 2026-12-05T03:30Z
- **Tasks:** 4 reconstructed (Doc save+journal wiring; status bar; dialogs+app wiring; measurements/verification) + verification
- **Files modified:** 8 (src/doc.rs, src/app.rs, src/dialogs.rs, src/status.rs, src/undo.rs, src/journal.rs, docs/measurements.md, 04-VERIFICATION.md)

## Accomplishments
- `Doc` grew the full save lifecycle: `start_save` (plan decision via `SavePlan::decide` + `spawn_save`), `cancel_save`, and `handle_save_msg` which on `Done` deletes the journal, adopts the Save As path/name, re-opens the `FileSource` cleanly, re-bases the piece table, and marks the doc clean at the post-rebase version while the undo stack survives (D-01, D-03).
- Every text/hex edit is appended to the recovery journal immediately (D-10); clean save, undo-to-clean, reload and doc drop remove it; undo *rebuilds* the journal from `UndoStack::entries()` so undone edits are never resurrected by recovery; the 64 MiB cap produces a one-time status notice (D-12).
- App wiring: File > Save / Save As... menu items, Ctrl+S / Ctrl+Shift+S shortcuts, non-blocking `rfd` save-dialog worker, status-bar "Saving N%" with ✕/Esc cancel, four-way `SaveOutcome` handling, edit intents dropped while a save is in flight, and the D-11 recovery banner (Recover re-opens the base file and replays edits via `Doc::replay_journal`; Discard deletes the journal).
- Gates: `cargo build`, `cargo test` (173 passed, +8 new), `cargo clippy --all-targets` (zero warnings), `cargo fmt --all -- --check` all pass; release size gate PASS at 6.01 MB (+0.09 MB over Phase 3), recorded in `docs/measurements.md`; release binary smoke-tested (clean exit, no leftover journals).

## Task Commits

Each task was committed atomically:

1. **Task 1: Doc save wiring — start_save/handle_save_msg, journal recording, undo-aware rebuild, replay** (`src/doc.rs`, `src/undo.rs`, journal import hygiene) — `42d3a28` (feat)
2. **Task 2+3: Save/Save As UI — status-bar progress/cancel, rfd save-dialog worker, menu/shortcuts, recovery banner, cap notice** (`src/app.rs`, `src/dialogs.rs`, `src/status.rs`) — `f50a728` (feat)
3. **Task 4: release size gate measurement** (`docs/measurements.md`) — `ea695f4` (docs)
4. **Verification report** — `fb400a2` (docs)

**Plan metadata:** this SUMMARY commit (docs)

## Files Created/Modified
- `src/doc.rs` — save lifecycle (`start_save`, `cancel_save`, `handle_save_msg`, `SaveOutcome`), journal integration (`ensure_journal`, `journal_edit`, `rebuild_journal`, `replay_journal`, `take_journal_capped_notice`, test-injectable `journal_dir`), undo/redo journal hooks, reload cancels save + drops journal; 8 new tests.
- `src/app.rs` — Save/Save As menu + shortcuts, `save_dialog_worker` usage, save-message draining with progress label, `SaveOutcome` → status messages, Esc cancels save, recovery-banner UI + `start_recovery`, pending-replay hook on open completion, one-time journal-cap notice, edit intents cleared during in-flight saves.
- `src/dialogs.rs` — `save_dialog_worker` (background `rfd::FileDialog::save_file()` with pre-filled name).
- `src/status.rs` — `saving_text` context field, `cancel_saving` action + ✕ button, `saving_pct_text` helper + test.
- `src/undo.rs` — `UndoStack::entries()` accessor (oldest-first applied entries) for journal rebuild.
- `src/journal.rs` — removed pre-existing unused `Seek`/`SeekFrom` imports (clippy hygiene).
- `docs/measurements.md` — Phase 4 size-gate row (6.01 MB PASS).
- `.planning/phases/04-safe-save-recovery/04-VERIFICATION.md` — phase success-criteria evidence table + manual-test checklist.

## Decisions Made
- **Re-open on Done, not before replace.** The save engine already tolerates the caller's open handle (`MoveFileExW` → `fs::rename` fallback from 04-01); `Doc::handle_save_msg` completes D-01 by replacing the stale `FileSource` with a fresh open *after* the replace and re-basing — this also guarantees the chunk cache can't serve pre-save bytes after an in-place patch.
- **Undo-aware journal rebuild.** A pure append-only journal would resurrect edits the user undid (crash after undo → recovery re-applies them). Rebuilding from `UndoStack::entries()` after each undo keeps the journal an exact picture of unsaved state at O(remaining edits) cost, bounded by the existing 1000-entry/64 MiB undo caps.
- **Edits dropped during in-flight saves** rather than queued or the doc frozen: the post-save re-base would discard them anyway; `frozen` is reserved for the dimmed error state. Saves are cancellable, and huge saves are the common case where users wait.
- **`SavedWithWarning` variant** distinguishes "file saved but re-open failed" from a true save failure, so the status bar never claims a failed save when bytes are safely on disk.
- **`save_dialog_worker` in dialogs.rs** (not app.rs) for consistency with `open_dialog_worker`; app.rs imports the symbol, satisfying the plan's artifact contract.

## Deviations from Plan

### Auto-fixed Issues

**1. [Rule 3 - Blocking] PLAN.md was committed truncated (frontmatter + objective only)**
- **Found during:** Init (reading `04-03-PLAN.md`)
- **Issue:** 30 lines — frontmatter + `<objective>`, no `<task>`/`<verification>`/`<acceptance_criteria>` blocks (same truncation as 04-01/04-02). No discrete task definitions to execute verbatim.
- **Fix:** Reconstructed 4 tasks from the plan's `must_haves` (3 truths + the `src/app.rs`/`save_dialog_worker` artifact), requirements SAVE-01..05/08/09, and decisions D-01..D-12 in `04-CONTEXT.md`, plus the orchestrator's scope statement. All 3 truths and the artifact contract are implemented; the artifact symbol lives in dialogs.rs and is imported by app.rs (see Decisions).
- **Files modified:** none beyond the plan's declared `files_modified` (plus `src/undo.rs` for the `entries()` accessor and a one-line journal.rs import cleanup)
- **Verification:** all `must_haves` behaviors test-covered or wired; `cargo build`/`test`/`clippy`/`fmt` green; size gate PASS.
- **Committed in:** `42d3a28`, `f50a728`, `ea695f4`

**2. [Rule 1 - Bug] Test-injectable journal directory was missing**
- **Found during:** Task 1 — `undo_rebuilds_journal_without_undone_edits` failed: journal rebuild re-created the journal in the real `%LOCALAPPDATA%` instead of the test dir
- **Issue:** `ensure_journal` hard-coded `recovery_dir()`, so a rebuilt journal escaped the test sandbox (and tests would write to the user's real app-data).
- **Fix:** Added a private `Doc::journal_dir: Option<PathBuf>` override consulted before `recovery_dir()`; tests set it via `attach_test_journal`.
- **Files modified:** `src/doc.rs`
- **Verification:** all doc tests pass; real recovery dir stays empty after test runs.
- **Committed in:** `42d3a28`

**3. [Rule 1 - Hygiene] Pre-existing unused imports in journal.rs**
- **Found during:** Task 1 clippy run — `Seek`/`SeekFrom` unused warnings from 04-02
- **Fix:** removed the unused imports (one line) to keep the clippy gate warning-free.
- **Committed in:** `42d3a28`

---

**Total deviations:** 3 auto-fixed (1 blocking/plan-truncation, 1 bug, 1 hygiene).
**Impact on plan:** All necessary for a correct, testable wiring. Scope stayed within the plan's intent; the only out-of-list file is the 6-line `undo.rs` accessor required by the undo-aware journal rebuild.

## Issues Encountered
- **Manual UI flows not exercisable here:** native rfd dialogs, the recovery banner, status-bar progress feel, and the real-app Windows replace-with-open-handle need a GUI session; the exact manual checklist is in `04-VERIFICATION.md`.
- **Unix branches:** `statvfs`/`rename(2)` paths compile-gate out on this Windows machine; CI on Linux/macOS should exercise them (same caveat as 04-01/04-02).
- **Bench exits skip Drop:** `--bench-exit-after` uses `process::exit`, so a bench run with dirty edits would leave a journal (and prompt on next launch). Bench-only path; normal exits (window close, Quit) run Drop and clean up.

## User Setup Required
None - no external service configuration required.

## Next Phase Readiness
- **Phase 4 complete:** all six ROADMAP success criteria have unit/integration evidence; manual GUI verification checklist is in `04-VERIFICATION.md`.
- SAVE-06 (changed-on-disk reload warning) and SAVE-07 (truncated/deleted open file) remain open Phase 4 requirements outside this plan's scope — `FileSource` identity checks already surface `Changed` errors clearly.
- Phase 5 (tabs/session) can reuse: per-doc journal lifecycle, `SaveOutcome` handling, and the worker-drain pattern established here.

---
*Phase: 04-safe-save-recovery*
*Completed: 2026-12-05*

## Self-Check: PASSED