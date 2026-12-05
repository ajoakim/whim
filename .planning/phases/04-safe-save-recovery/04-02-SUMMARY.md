---
phase: 04-safe-save-recovery
plan: 02
subsystem: infra
tags: [recovery, journal, crash-recovery, binary-format, app-data, save]

requires:
  - phase: 03-editing
    provides: PieceTable edit ops (offset/old_len/new_bytes) and FileSource (len, mtime) identity for journaling
  - phase: 04-safe-save-recovery (plan 01)
    provides: Clean-save completion point where the journal is deleted (D-10 wiring happens in 04-03)
provides:
  - "src/journal.rs RecoveryJournal: append-only binary journal (magic WHIMJRNL header + length-prefixed edit records) in the OS app-data recovery dir (SAVE-09, D-09)"
  - "JOURNAL_CAP = 64 MiB enforcement: record() stops appending and flags is_capped() for the one-time UI notice (D-12)"
  - "Drop-based clean-exit removal: journal files are deleted when the handle drops (clean exit), surviving process crashes (D-10)"
  - "recovery_dir(): %LOCALAPPDATA%/whim/recovery, ~/Library/Application Support/whim/recovery, $XDG_DATA_HOME/whim/recovery — std env vars only, zero new crates"
  - "scan_journals(dir) -> Vec<RecoveredSession>: startup discovery with truncated-tail-safe parsing (never panics); JournalRecord/RecoveredSession carry base path, (len, mtime) identity and edit records for the D-11 banner"
affects: [04-safe-save-recovery, app-save-wiring, recovery-banner]

tech-stack:
  added: []
  patterns:
    - "Append-only length-prefixed binary record format with a documented wire layout in the module header"
    - "Drop-cleans-up / keep()-to-preserve handle pattern (mirrors SaveJob's Drop-cancels)"
    - "Streaming parse-until-first-incomplete-record for crash-truncated files (BufReader + read_exact + take-bounded payloads)"

key-files:
  created:
    - src/journal.rs
  modified:
    - src/lib.rs

key-decisions:
  - "Journal lifetime is tied to handle Drop: clean exit deletes the file (no recovery prompt), process crash skips Drop (journal survives for scan_journals) — no separate shutdown hook needed (D-10)"
  - "Cap enforcement refuses the offending append entirely and latches capped=true, so the journal never exceeds 64 MiB and the UI gets one clean signal for its one-time notice (D-12)"
  - "Records are plain write() appends without per-record fsync: a process crash preserves kernel buffers, which is the failure mode the journal exists for (SAVE-09); power loss is tolerated via truncated-tail parsing"
  - "Corrupt-tail policy: keep every fully-written record, silently stop at the first partial/corrupt one; absurd payload lengths (> JOURNAL_CAP) are treated as corruption and never allocated"
  - "Untitled documents journal with a u64::MAX path flag and no mtime, so replay can reopen them as Untitled (D-11)"

patterns-established:
  - "scan_journals() is the single startup-discovery entry point; UI (04-03) filters RecoveredSession::has_edits() for the banner"
  - "Private open_with_cap() allows testing the 64 MiB cap with a tiny synthetic cap instead of writing 64 MiB"

requirements-completed: [SAVE-09]

duration: 25min
completed: 2026-12-04
---
# Phase 04 Plan 02: Crash Recovery Journal Summary

**Append-only `WHIMJRNL` binary recovery journal: compact identity header + length-prefixed `(offset, old_len, new_bytes)` edit records, 64 MiB cap with latched stop, Drop-based clean-exit removal, and truncated-tail-safe `scan_journals()` startup discovery.**

## Performance

- **Duration:** ~25 min
- **Started:** 2026-12-04 (session start)
- **Completed:** 2026-12-04 (final commit)
- **Tasks:** 2 (journal write side + cap/removal; parsing/discovery) + verification
- **Files modified:** 2 (src/journal.rs, src/lib.rs)

## Accomplishments
- `src/journal.rs` implements the full recovery journal per D-09..D-12: `RecoveryJournal::open` writes a compact binary header (magic, version, base path or Untitled flag, file len, mtime secs/nanos) into the OS app-data `whim/recovery` dir, and `record()` appends length-prefixed edit frames immediately on every edit.
- The 64 MiB cap (`JOURNAL_CAP`, D-12) is enforced pre-write: an append that would exceed the cap is refused, `capped` latches, and `is_capped()` gives the UI its one-time-notice signal. Tests prove the file never exceeds the cap using a synthetic tiny cap.
- `Drop` deletes the journal file (clean exit → no recovery prompt, D-10) while a crash skips `Drop` entirely; `keep()` opts out for tests/callers that must preserve the file.
- `scan_journals()` + `parse_journal_file()` discover leftover journals at startup and parse them safely: a truncated record tail, appended garbage, or an absurd payload length ends the scan while keeping every fully-written record; invalid headers skip the file; nothing panics. `RecoveredSession` carries base path (or Untitled), `(len, mtime)` identity and ordered `JournalRecord`s ready for the D-11 recovery banner (UI wiring is 04-03).
- 13 new unit tests (journal roundtrip, binary layout, Untitled flag, cap enforcement, Drop removal, truncated tail, corrupt files, discovery edge cases, mtime codec); full suite 165 passed.

## Task Commits

Each task was committed atomically:

1. **Task 1: append-only journal with binary header, 64 MiB cap and clean-exit removal (write side + lib.rs wiring)** — `a9900e2` (feat)
2. **Task 2: safe truncated-tail parsing and startup discovery (scan_journals/RecoveredSession)** — `5d8e84f` (feat)

**Plan metadata:** this SUMMARY commit (docs)

## Files Created/Modified
- `src/journal.rs` — **created.** `RecoveryJournal`, `JournalRecord`, `RecoveredSession`, `recovery_dir`, `scan_journals`, `JOURNAL_CAP`/`JOURNAL_EXT` constants, wire-format documentation, and 13 tests.
- `src/lib.rs` — registered `pub mod journal;`.

## Decisions Made
- **Drop = clean exit.** Tying journal removal to `Drop` means the D-10 "delete on clean save or clean app exit" needs no shutdown hook: any normal exit path runs `Drop`, a crash never does. Explicit `keep()` covers tests and any caller that must retain the file.
- **No per-record fsync.** The journal exists for *process* crashes (SAVE-09); plain `write` appends survive those because kernel buffers outlive the process. Per-record `sync_all()` on every keystroke would hurt typing latency for a failure mode (power loss) that the truncated-tail parser already tolerates.
- **Corrupt tails truncate, never fail.** Parsing keeps all fully-written records and stops at the first incomplete one; payload lengths above `JOURNAL_CAP` are corruption (never allocated). This makes recovery best-effort but always safe.
- **Zero new crates.** `recovery_dir()` uses only `std::env` (`LOCALAPPDATA` / `HOME` + `XDG_DATA_HOME`), per D-09.

## Deviations from Plan

### Auto-fixed Issues

**1. [Rule 3 - Blocking] PLAN.md was committed truncated (frontmatter + objective only)**
- **Found during:** Init (reading `04-02-PLAN.md`)
- **Issue:** `04-02-PLAN.md` is 26 lines — frontmatter + `<objective>`, with no `<task>`, `<acceptance_criteria>` or `<verification>` blocks (same truncation as 04-01/04-03). There were no discrete task definitions to execute verbatim.
- **Fix:** Reconstructed the task list from the plan's `must_haves` (3 truths + the `src/journal.rs` artifact contract), SAVE-09, decisions D-09..D-12 in `04-CONTEXT.md`, and the orchestrator's scope statement. Defined and executed 2 tasks: (1) write side — journal format, append, cap, clean removal, `recovery_dir`, lib.rs wiring; (2) read side — truncated-tail-safe parsing and `scan_journals` discovery. All 3 `must_haves.truths` and the artifact contract are implemented and test-covered.
- **Files modified:** none beyond the plan's declared `files_modified` (`src/journal.rs`, `src/lib.rs`)
- **Verification:** all artifact symbols present (`RecoveryJournal`, `JournalRecord`, `RecoveredSession`, `recovery_dir`, `scan_journals`); `cargo build`, `cargo test` (165 passed), `cargo clippy --all-targets`, `cargo fmt --all -- --check` all green.
- **Committed in:** `a9900e2`, `5d8e84f`

---

**Total deviations:** 1 auto-fixed (blocking/plan-truncation).
**Impact on plan:** The reconstruction stayed strictly within the plan's declared `files_modified` and `must_haves`; no scope creep. The D-11 recovery banner UI and the edit-appends/journal-delete wiring into `Doc`/app are 04-03 concerns and were deliberately left out.

## Issues Encountered
- **Test-only fixes during development** (not deviations): the cap test initially assumed a fixed header size and the discovery test initially counted the probe journal; both corrected by probing `bytes_written` and dropping the probe. The `recovery_dir` test initially asserted `ends_with("whim")` on a path ending in `whim/recovery`; fixed to check both path components.
- **Unix branches not runtime-tested here:** this machine is Windows, so the macOS/Linux `recovery_dir()` branches compile-gate out; they use standard env vars and the same shape as the Windows path.

## User Setup Required
None - no external service configuration required.

## Next Phase Readiness
- **04-03 (Save/Save As wiring + recovery banner):** the journal module is ready to call. Wiring should: create one `RecoveryJournal` per dirty `Doc` (from `doc.path` + `FileSource` identity, or Untitled) in `recovery_dir()`; call `record(offset, old_len, new_bytes)` on each edit (show a one-time status notice when `record` returns `Ok(false)` / `is_capped()`); drop the journal on clean save and clean exit (D-10); and call `scan_journals(recovery_dir())` at startup, filtering `has_edits()`, to drive the D-11 banner. `Recover` replays `records` in order against a reopened base file (or Untitled), verifying `(file_len, mtime)` identity first.
- **Verification gates:** `cargo build`, `cargo test` (165 passed), `cargo clippy --all-targets`, and `cargo fmt --all -- --check` all pass on Windows.

---
*Phase: 04-safe-save-recovery*
*Completed: 2026-12-04*

## Self-Check: PASSED