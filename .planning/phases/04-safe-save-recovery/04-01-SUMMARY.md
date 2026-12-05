---
phase: 04-safe-save-recovery
plan: 01
subsystem: infra
tags: [save, piece-table, atomic-write, windows, mmap, disk-space, cancellation]

requires:
  - phase: 03-editing
    provides: PieceTable (B-tree piece table over mmap/positional FileSource), PieceSnapshot, UndoStack, FileSource identity checks
provides:
  - "PieceTable::same_length_patches() -> Option<Vec<(u64, Vec<u8>)>> for in-place same-length overwrite detection (SAVE-02)"
  - "PieceTable::rebase_to_source(Arc<dyn TextSource>) post-save re-base with monotonic version bump (D-03)"
  - "free_space_bytes(dir) cross-platform free-disk query: GetDiskFreeSpaceExW (Windows) / statvfs (Unix) (SAVE-01, D-02)"
  - "src/save.rs save engine: SavePlan, SaveMsg, SaveJob, spawn_save, atomic_replace, patch_in_place (SAVE-01/02/04/05/08)"
  - "Cancellable background save worker streaming PieceSnapshot in 4 MiB chunks to a sibling temp file with sync + atomic replace"
affects: [04-safe-save-recovery, app-save-wiring, recovery-journal]

tech-stack:
  added:
    - "libc 0.2 (unix-only target dep) for statvfs"
    - "windows-sys Win32_Storage_FileSystem feature (GetDiskFreeSpaceExW, MoveFileExW, SetFileAttributesW)"
  patterns:
    - "Job/Msg worker pattern mirroring copy.rs: Arc<AtomicBool> cancel + mpsc channel + notify wake + Drop-cancels"
    - "Platform-split pub fn via #[cfg(windows)] / #[cfg(unix)] with identical signatures"
    - "Atomic temp-file-then-replace save with free-space pre-check and clear io::Error mapping"

key-files:
  created:
    - src/save.rs
  modified:
    - src/piecetable.rs
    - src/lib.rs
    - Cargo.toml
    - Cargo.lock

key-decisions:
  - "SavePlan::decide picks InPlace only when patches are eligible AND destination == the buffer's own original path; Save As to any other path is always a Rewrite"
  - "rebase_to_source bumps version exactly once so stale pre-save UndoStack entries can never falsely match the post-save clean version (D-03)"
  - "atomic_replace on Windows uses MoveFileExW(REPLACE_EXISTING) and falls back to std::fs::rename when the destination still has an open handle (PieceSnapshot/Doc hold the FileSource open until the worker drops its snapshot)"
  - "Free-space pre-check is non-fatal when the volume cannot be queried; the OS surfaces a real ENOSPC/ERROR_DISK_FULL during the stream instead"
  - "Temp files are sibling `.whim-tmp-<pid>-<n>` files, deleted on cancel and on every failure path; the original is never touched"

patterns-established:
  - "Save worker mirrors the copy worker: spawn_save(generation, plan, snapshot, notify) -> SaveJob with .cancel()/.rx/is_finished() and Drop-cancels"
  - "describe_io/describe_source_error map io::Error/SourceError kinds to clear, actionable status-bar strings (permission/read-only, ENOSPC, missing file, changed-on-disk)"

requirements-completed: [SAVE-01, SAVE-02, SAVE-04, SAVE-05, SAVE-08]

duration: 32min
completed: 2026-12-05
---
# Phase 04 Plan 01: Safe Save Engine Summary

**Cancellable atomic save engine: 4 MiB-chunked `PieceSnapshot` streaming to a sibling temp file with free-space pre-check, `MoveFileExW`/`rename` atomic replace, plus same-length in-place patching and post-save piece-table re-base.**

## Performance

- **Duration:** ~32 min
- **Started:** 2026-12-05T01:59:00Z (estimated; first commit 02:05:13Z)
- **Completed:** 2026-12-05T02:31:52Z
- **Tasks:** 3 (piece-table additions, free-space query, save engine) + verification
- **Files modified:** 5 (src/save.rs, src/piecetable.rs, src/lib.rs, Cargo.toml, Cargo.lock)

## Accomplishments
- `PieceTable::same_length_patches()` detects pure same-length in-place overwrites (returns merged `(offset, bytes)` runs; `None` when there is no original, the length changed, or content shifted), and `rebase_to_source()` re-bases onto the saved source with a single monotonic version bump.
- `free_space_bytes(dir)` queries available space natively — `GetDiskFreeSpaceExW` on Windows, `statvfs` (`f_bavail * f_frsize`) on Unix — powering the D-02 free-space pre-check with a 16 MiB reserve.
- `src/save.rs` delivers the full engine: `SavePlan` (InPlace/Rewrite + `decide`), `SaveMsg`/`SaveJob`, `spawn_save` cancellable worker streaming in 4 MiB chunks with 100 ms-throttled progress and temp cleanup on cancel, `atomic_replace`, and `patch_in_place` — with clear permission/read-only/ENOSPC/missing-file errors (SAVE-08).
- Unedited bytes pass through verbatim: a bit-for-bit round-trip test preserves a BOM, CRLF endings and invalid UTF-8 (SAVE-04).

## Task Commits

Each task was committed atomically:

1. **Task 1: PieceTable::same_length_patches + rebase_to_source** - `d6b2d18` (feat)
2. **Task 2: cross-platform free_space_bytes (GetDiskFreeSpaceExW / statvfs)** - `6903dc3` (feat)
3. **Task 3: cancellable atomic streaming save engine + in-place patching** - `0e032d0` (feat)

**Plan metadata:** this SUMMARY commit (docs)

## Files Created/Modified
- `src/save.rs` - **created.** Save engine: `SavePlan`/`SaveMsg`/`SaveJob`, `spawn_save` worker, `free_space_bytes`, `atomic_replace`, `patch_in_place`, error-mapping helpers, and 13 tests.
- `src/piecetable.rs` - added `PieceTable::same_length_patches()` and `rebase_to_source()` with 5 tests.
- `src/lib.rs` - registered `pub mod save;`.
- `Cargo.toml` - added `Win32_Storage_FileSystem` windows-sys feature and a unix-only `libc` dependency.
- `Cargo.lock` - dependency resolution for `libc` / windows-sys feature.

## Decisions Made
- **In-place eligibility is path-aware.** `SavePlan::decide` only chooses `InPlace` when `same_length_patches()` returns `Some` AND the destination equals the buffer's own original source path. Save As to a different path is always a `Rewrite`, because patching a different file's bytes at these offsets would corrupt it.
- **`rebase_to_source` bumps version exactly once.** This keeps the post-save state monotonic with `UndoStack`: the app marks clean at the *new* version, and stale pre-save undo entries (whose `version_after` is lower) can never falsely match the clean marker.
- **`atomic_replace` tolerates an open destination handle on Windows.** A raw `MoveFileExW(REPLACE_EXISTING)` returns `ERROR_ACCESS_DENIED` while the destination file has any open handle. The `PieceSnapshot` (and later the app's `Doc`) unavoidably hold the `FileSource` open until the worker drops its snapshot, so the engine cannot guarantee a closed handle. The Windows path therefore tries `MoveFileExW` first and falls back to `std::fs::rename`, which retries via `SetFileInformationByHandle` (POSIX semantics) and honors the read-only attribute. This is the `fs::rename` option D-01 explicitly allows. Closing/reopening the caller's `FileSource` and re-basing remains plan 04-03's responsibility (it owns `Doc`).
- **Free-space check is advisory.** If `free_space_bytes` errors (volume unqueryable), the worker proceeds and lets the OS surface a real write failure during the stream, rather than blocking a save on a diagnostic it cannot confirm.

## Deviations from Plan

### Auto-fixed Issues

**1. [Rule 3 - Blocking] PLAN.md was committed truncated (no task/verification blocks)**
- **Found during:** Init (reading `04-01-PLAN.md`)
- **Issue:** `04-01-PLAN.md` is only 1470 bytes / 29 lines — frontmatter + `<objective>`, ending mid-document at `</objective>`. It contains no `<task>`, `<verification>`, or `<acceptance_criteria>` blocks (the same truncation affects `04-02`/`04-03`). There were no discrete task definitions to execute verbatim.
- **Fix:** Reconstructed the task set from the plan's `must_haves` (truths + artifacts), the `04-CONTEXT.md` implementation decisions D-01..D-08, and the orchestrator's explicit scope statement (same_length_patches + rebase_to_source, free_space_bytes, in-place patching, cancellable 4 MiB-chunk streaming worker). Implemented and verified all four `must_haves.truths` and the `src/save.rs` artifact contract.
- **Files modified:** none beyond the plan's declared `files_modified`
- **Verification:** All `must_haves` symbols exist (`SavePlan`, `SaveMsg`, `SaveJob`, `spawn_save`, `free_space_bytes`, `atomic_replace`, `patch_in_place`); `cargo build`/`test`/`clippy`/`fmt` all green.
- **Committed in:** `d6b2d18`, `6903dc3`, `0e032d0`

**2. [Rule 1 - Bug] Raw MoveFileExW replace failed against an open destination handle**
- **Found during:** Task 3 (save engine) — `rewrite_roundtrip_preserves_unedited_bytes_bit_for_bit` failed with `ERROR_ACCESS_DENIED`
- **Issue:** The destination `FileSource` handle is held open by the `PieceSnapshot` (and, in the app, by `Doc`) for the whole save, so `MoveFileExW(REPLACE_EXISTING)` returned error 5. Confirmed via a standalone probe that `std::fs::rename` succeeds in the same situation (its `SetFileInformationByHandle` fallback).
- **Fix:** Windows `atomic_replace` now tries `MoveFileExW` first and falls back to `std::fs::rename` on failure. The worker also `drop(snapshot)` before the replace to release its own handle reference.
- **Files modified:** `src/save.rs`
- **Verification:** All 13 `save::` tests pass, including the open-handle bit-for-bit round-trip.
- **Committed in:** `0e032d0` (part of task commit)

---

**Total deviations:** 2 auto-fixed (1 blocking/plan-truncation, 1 bug).
**Impact on plan:** Both were necessary for a correct, working engine. No scope creep — the implementation stays within the plan's declared `files_modified` and `must_haves` artifact contract.

## Issues Encountered
- **Truncated plan file:** the on-disk and committed `04-01-PLAN.md` lack task/verification blocks (see Deviation 1). Worked autonomously from `must_haves` + CONTEXT + the orchestrator scope; no user input was required. The orchestrator may want to regenerate the full plan text for the record.
- **Windows replace-with-open-handle:** resolved via the `atomic_replace` fallback (see Deviation 2). The deeper "close FileSource → replace → reopen → rebase" sequence from D-01 is a plan 04-03 concern because only `Doc` owns the `FileSource`; the 04-01 engine drops its own snapshot reference and makes the replace robust to any remaining caller handle.
- **Unix `statvfs` path not executed here:** this machine is Windows, so the `#[cfg(unix)]` `free_space_bytes`/`atomic_replace` branches compile-gate out and were not runtime-tested locally. They use the standard POSIX `statvfs`/`rename(2)` APIs and mirror the Windows signatures; CI on Linux/macOS should exercise them.

## User Setup Required
None - no external service configuration required.

## Next Phase Readiness
- **04-02 (recovery journal):** unblocked — `PieceTable` edit ops and `FileSource` identity are available for the journal to record.
- **04-03 (Save/Save As wiring):** the engine is ready to call. Wire-up should: take `buffer.snapshot()`, compute `same_length_patches()`, call `SavePlan::decide(path, doc.file_source.path(), buffer.len(), patches)`, `spawn_save(...)`, and on `Done` close/reopen the `FileSource`, `rebase_to_source`, and `undo.mark_clean(buffer.version())` (D-01/D-03). Progress/cancel map directly onto `SaveMsg::Progress`/`SaveJob::cancel()`.
- **Verification gates:** `cargo build`, `cargo test` (152 passed), `cargo clippy --all-targets`, and `cargo fmt --all -- --check` all pass on Windows. Release binary-size gate (<= 10 MB) is a 04-03 checklist item, not yet measured here.

---
*Phase: 04-safe-save-recovery*
*Completed: 2026-12-05*

## Self-Check: PASSED