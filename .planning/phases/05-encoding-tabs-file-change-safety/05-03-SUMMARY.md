---
phase: 05-encoding-tabs-file-change-safety
plan: 03
subsystem: ui
tags: [save-06, save-07, external-change, metadata-poll, rfd, piece-table, mmap, banner, save-conflict, truncation]

requires:
  - phase: 05-encoding-tabs-file-change-safety (plan 02)
    provides: Vec<Tab> model, per-tab Doc lifecycle, per-tab worker drain, native close dialog
  - phase: 04-safe-save-recovery
    provides: SavePlan (in-place identity backstop WR-4), SaveOutcome, recovery journal, cancellable save worker
provides:
  - FileSource::reidentified() + probe_identity() cheap metadata poll primitive
  - PieceTable::swap_original() rebase that preserves add-buffer pieces
  - Doc accepted_identity / external_change / acknowledged_change / path_gone state, 2 s CHANGE_POLL, poll_change / touch_poll / adopt_external / ignore_external
  - Non-modal "File changed on disk." banner (Reload / Keep editing / Ignore) with window-focus edge polling
  - Native save-conflict interception (Save anyway / Reload first / Save As / Cancel) before the save worker starts
  - Persistent "File unavailable: <path>" degradation with in-place Save disabled and Save As evacuation preserved
  - Generic native confirm worker + SaveConflictChoice mapping
affects: [05-04-uat, 06-search, 07-markdown, 08-session]

tech-stack:
  added: []
  patterns:
    - "Cheap change detection: (len, modified) metadata identity poll only — never a whole-file read."
    - "Rebase-by-swap: re-open a fresh handle, swap the piece table's original source, keep add-buffer edits at their offsets, rebuild index from a 64 KiB head."
    - "Pure app predicates (save_needs_conflict_prompt, save_menu_enabled) unit-tested without egui."

key-files:
  created: []
  modified: [src/filesource.rs, src/piecetable.rs, src/doc.rs, src/app.rs, src/dialogs.rs]

key-decisions:
  - "External-change detection is a single std::fs::metadata probe per doc per 2 s (Doc::CHANGE_POLL) plus a forced probe on the window-focus edge; transient Io errors are never user-visible."
  - "Keep editing = rebase via FileSource::reidentified + PieceTable::swap_original: add-buffer pieces keep their offsets, so unsaved edits survive; ranges beyond the new source length surface SourceError::Changed through the existing frozen path instead of panicking."
  - "Ignore records the seen identity in a separate acknowledged_change slot (not accepted_identity), so the same change stops re-bannering while a FURTHER change still triggers."
  - "Save-conflict interception runs a fresh metadata probe in trigger_save BEFORE the save worker starts; Save anyway adopts the external change then saves (WR-4 identity refusal remains inside the worker)."
  - "UI-SPEC contradiction: the spec says both 'disable Save and Save As' and 'keep the buffer so the user can Save As'; in-place Save is disabled while path_gone, Save As stays enabled (open handle survives unlink on Windows/Unix) — the stronger non-destructive rule wins."
  - "Save gating is path_gone only (not frozen): a frozen/truncated doc must still be able to reach the Save-anyway conflict path, which adopts the change and clears frozen; Save As is always available for evacuation."
  - "rfd 0.17.2 has no four-button dialog; the conflict prompt degrades to YesNoCancelCustom('Save anyway','Reload first','Save As') with Cancel/dismissal -> Cancel (Windows drops the Save As button; Ctrl+Shift+S still reaches it)."

patterns-established:
  - "Change state lives on Doc (accepted_identity / external_change / acknowledged_change / path_gone), so the banner follows tab switches for free."
  - "Per-frame poll loop: poll every tab (throttled inside Doc), surface status only for the active tab."
  - "Native prompts run on worker threads with an mpsc Receiver; choices are pure-mapped enum values with Cancel as the safe fallback."

requirements-completed: [SAVE-06, SAVE-07]

coverage:
  - id: D1
    description: "FileSource::reidentified / probe_identity and PieceTable::swap_original add-buffer-preserving rebase"
    requirement: SAVE-06
    verification:
      - kind: unit
        ref: "cargo test -p whim --lib filesource:: && cargo test -p whim --lib piecetable::"
        status: pass
    human_judgment: false
  - id: D2
    description: "Doc 2 s metadata polling detects modification/deletion/recreation; adopt_external keeps edits; ignore suppresses only the same change"
    requirement: SAVE-06
    verification:
      - kind: unit
        ref: "cargo test -p whim --lib doc:: (poll_change_tracks_change_adopt_and_unchanged, poll_change_gone_then_recreated, ignore_external_suppresses_same_change_but_not_new_ones, ...)"
        status: pass
    human_judgment: false
  - id: D3
    description: "Banner 'File changed on disk.' with Reload / Keep editing / Ignore; Reload confirms only when dirty; focus-edge polling"
    requirement: SAVE-06
    verification:
      - kind: manual_procedural
        ref: "05-03 <verification> UAT: append externally -> banner appears within ~2 s or on alt-tab; clean vs dirty Reload; Keep editing shows new content"
        status: unknown
    human_judgment: true
    rationale: "egui banner rendering, focus-edge behavior and native dialogs need a human at the window; not driven by unit tests."
  - id: D4
    description: "Save over an externally changed file is intercepted with Save anyway / Reload first / Save As / Cancel"
    requirement: SAVE-06
    verification:
      - kind: unit
        ref: "cargo test -p whim --lib app:: (save_needs_conflict_prompt_cases, trigger_save_proceeds_without_external_change)"
        status: pass
      - kind: manual_procedural
        ref: "05-03 UAT: dirty doc + Ctrl+S after external change -> dialog; Save anyway merges, Reload first discards after prompt, Save As writes a copy"
        status: unknown
    human_judgment: true
    rationale: "Predicate is unit-proven; the end-to-end merge/overwrite outcome and native dialog need human verification."
  - id: D5
    description: "Delete/truncate degrades without crashing: persistent 'File unavailable: <path>', in-place Save disabled, Save As evacuation, buffer/undo/journal kept"
    requirement: SAVE-07
    verification:
      - kind: unit
        ref: "cargo test -p whim --lib app:: (save_menu_enabled_gating, trigger_save_noops_while_path_gone) + doc::poll_change_gone_then_recreated"
        status: pass
      - kind: manual_procedural
        ref: "05-03 UAT: delete open file -> status, Save disabled, Save As evacuates; truncate to 0 -> no crash"
        status: unknown
    human_judgment: true
    rationale: "No-crash and gating are unit-proven; the visible status, menu disabled state and Save As evacuation are UI/UAT judgment."
  - id: D6
    description: "Generic native confirm worker and SaveConflictChoice mapping (all buttons + dismissal)"
    requirement: SAVE-06
    verification:
      - kind: unit
        ref: "cargo test -p whim --lib dialogs:: (map_save_conflict_choice_covers_all_variants, map_confirm_result_indexes_and_dismissal)"
        status: pass
    human_judgment: false

duration: ~7h wall clock (previous executor + restart; ~45 min active in this run)
completed: 2026-12-05
status: complete
---

# Phase 5 Plan 03: File-Change Safety Summary

**External-change polling plus a "File changed on disk." Reload/Keep editing/Ignore banner, save-conflict interception, and crash-free path-gone degradation — all over metadata-only probes, never whole-file reads.**

## Performance

- **Duration:** ~7 h wall clock across executor runs (Tasks 1-3 committed 04:03-04:22 local; Tasks 4-5 verified and committed 11:06 local after the first executor terminated)
- **Completed:** 2026-12-05
- **Tasks:** 5/5
- **Files modified:** 5 (`src/filesource.rs`, `src/piecetable.rs`, `src/doc.rs`, `src/app.rs`, `src/dialogs.rs`)

## Accomplishments
- `FileSource::reidentified()` opens a fresh handle adopting the file's CURRENT `(len, modified)` identity; `probe_identity(path)` is the one-syscall poll primitive with an explicit `Gone`/`Io` split. `PieceTable::swap_original()` rebases onto the new source while keeping every add-buffer piece at its recorded offset.
- `Doc` tracks `accepted_identity`, `external_change`, `acknowledged_change` and `path_gone`, with a 2 s `CHANGE_POLL` throttle, a `touch_poll()` focus-edge nudge, `adopt_external()` (Keep editing: rebase, keep edits, reset/respawn the line index, keep undo + journal) and `ignore_external()` (suppress only the same identity).
- A non-modal 24 pt banner above the editor shows exactly `File changed on disk.` with **Reload** (confirm-if-dirty, silent when clean, re-open into the same tab via `Doc::reset_for_reload`), **Keep editing** and **Ignore**; every action clears the banner.
- A dirty save over an externally changed file is intercepted BEFORE the save worker: **Save anyway** (adopt then save; WR-4 identity refusal still inside the worker), **Reload first**, **Save As**, **Cancel**.
- SAVE-07: a vanished path shows a persistent `File unavailable: <path>`, disables in-place Save (File menu with hover reason, and the Ctrl+S guard), keeps Save As available to evacuate the open handle, and never clears the piece table — buffer, undo history and journal survive; path recovery clears the flag and shows "Path available again — save or reload".
- Full suite green: 245 lib tests, `cargo clippy --all-targets -D warnings` clean, `cargo fmt --check` clean.

## Task Commits

Each task was committed atomically (Tasks 4+5 share `src/app.rs` — see deviations):

1. **Task 1: FileSource re-identification + PieceTable original swap** - `f0319d2` (feat)
2. **Task 2: Doc change-tracking state — poll_change / adopt_external / path-gone** - `c59781c` (feat)
3. **Task 3: Generic native confirm worker + save-conflict dialog** - `2d038e6` (feat)
4. **Tasks 4+5: Polling loop, file-change banner, banner actions, save-conflict interception, truncation/deletion degradation** - `e4b0ea8` (feat)

**Plan metadata:** pending (this docs commit)

## Files Created/Modified
- `src/filesource.rs` - `reidentified()` (fresh-handle adoption), `probe_identity()` + `ProbeError { Gone, Io }`, tests for append adoption and missing paths.
- `src/piecetable.rs` - `swap_original()` preserving add pieces, version bump, beyond-length reads surface `SourceError::Changed`; tests.
- `src/doc.rs` - `PollResult`, `CHANGE_POLL`, `accepted_identity`, `external_change`, `acknowledged_change`, `path_gone`, `last_poll`, `poll_change`, `touch_poll`, `adopt_external`, `ignore_external`; accepted identity refreshed on save-success and reload; 7 change-tracking tests; `journal_broken` widened to `pub(crate)` for app tests.
- `src/app.rs` - focus-edge tracking (`was_focused`), per-frame all-tab polling with active-tab status, `File changed on disk.` banner + three actions, dirty-reload confirmation and `PendingReload` replace-in-place, `SaveConflictPending` + conflict-choice handling, `trigger_save` probe interception and path-gone guard, Save menu gating + hover reason, Save As stays enabled; `save_needs_conflict_prompt` / `save_menu_enabled` pure predicates with tests.
- `src/dialogs.rs` - `ConfirmRequest` + `confirm_dialog_worker` (worker thread, index result), `SaveConflictChoice` + `save_conflict_dialog_worker`, pure mapping tests covering all variants and dismissal.
- `src/status.rs` - unchanged: the persistent error and notices use the existing `Status::show_error` / `Status::show` API (listed in `files_modified` but no code change was needed).

## Decisions Made
- See frontmatter `key-decisions`. Notably: the UI-SPEC Save/Save-As contradiction is resolved in favor of non-destructive Save As; `frozen` is deliberately not added to Save gating so the Save-anyway path can recover a truncated doc; Ignore uses a separate acknowledged slot so further changes still banner.

## Deviations from Plan

### Auto-fixed Issues

**1. [Rule 3 - Commit granularity] Tasks 4 and 5 land in one feat commit**
- **Found during:** commit planning
- **Issue:** Task 4 (poll/banner/reload) and Task 5 (save-conflict/path-gone) are interleaved in `src/app.rs`; the save-conflict choices call the banner's `request_reload`, and the gate/menu code shares the same predicates. There is no clean compilable intermediate state, and constructing one would mean hand-reverting hunks.
- **Fix:** Both tasks committed together as `e4b0ea8` with a combined message; every acceptance criterion was verified individually (grep checks, unit tests, clippy).
- **Verification:** `cargo test -p whim` (245 pass), clippy `-D warnings`, `cargo fmt --check`.
- **Committed in:** e4b0ea8

**2. [Rule 1 - API limit] rfd 0.17.2 has no four-button dialog**
- **Found during:** Task 5 wiring
- **Issue:** The save-conflict dialog wants four labelled buttons; rfd exposes at most `YesNoCancelCustom` (three custom labels + built-in Cancel).
- **Fix:** `save_conflict_dialog_worker` requests `YesNoCancelCustom("Save anyway","Reload first","Save As")`; Yes/No/Custom map to indices 0/1/2 and Cancel/dismissal to `Cancel`. Windows' degraded Yes/No/Cancel shape can still reach Save As via Ctrl+Shift+S.
- **Files modified:** src/dialogs.rs
- **Verification:** `map_save_conflict_choice_covers_all_variants` covers all four choices + dismissal; clippy clean.
- **Committed in:** 2d038e6

**3. [Rule 1 - Correctness nuance] Save menu gates on `path_gone`, not `frozen`**
- **Found during:** Task 5 acceptance review
- **Issue:** The acceptance wording mentions a "path_gone/frozen guard"; disabling in-place Save whenever `frozen` would remove the Save-anyway conflict path that adopts a truncated file and clears `frozen`.
- **Fix:** The tested predicate is `has_doc && is_dirty && !save_in_progress && !path_gone`; `frozen` continues to gate editing, and Save As always remains available. Documented here and in the commit message.
- **Files modified:** src/app.rs
- **Verification:** `save_menu_enabled_gating` (5 cases), `trigger_save_noops_while_path_gone`.
- **Committed in:** e4b0ea8

### Process note
Tasks 1-3 were committed by an earlier executor run (04:03-04:22 local). That run then terminated after writing the Task 4/5 implementation without committing it; this run verified the working tree against every plan criterion, re-ran the full suite, and committed it. No plan work was re-done.

---

**Total deviations:** 3 (1 commit-granularity, 1 rfd API limit, 1 deliberate gating nuance)
**Impact on plan:** No scope creep; all deviations are forced by the actual rfd/dialog surface or are conservative correctness choices.

## Issues Encountered
- The working tree also carried an unrelated `.planning/STATE.md` rewrite (phase-status stub) and untracked `PHASE-*.md`/`node_modules` from another process; none of it was staged. STATE/ROADMAP updates for this plan were applied to the tracked GSD state.

## User Setup Required
None - no external service configuration required.

## Manual UAT checklist (record for 05-04)
- [ ] Open a file; append a line externally; alt-tab back -> banner "File changed on disk." within ~2 s or on focus.
- [ ] Clean doc + Reload -> silent update. Dirty doc + Reload -> "Discard unsaved changes?"; Cancel keeps edits.
- [ ] Dirty doc + Keep editing -> edits kept, unedited in-range regions show NEW content, line numbers re-index.
- [ ] Ignore -> banner gone; changing the file AGAIN re-banners.
- [ ] Dirty doc + Ctrl+S after external change -> conflict dialog; Save anyway / Reload first / Save As / Cancel behave; Save anyway result on disk contains the merge.
- [ ] Delete the open file -> persistent "File unavailable: <path>", Save disabled (hover explains), Save As evacuates, no crash.
- [ ] Truncate to 0 bytes -> no crash; clear error; Save As attempt fails with a clear message, not a panic.
- [ ] >= 1 GB sparse file: external touch -> UI responsive, RAM flat (metadata-only poll).
- [ ] Windows note: the conflict dialog shows Yes/No/Cancel labels (rfd limitation); confirm acceptable.

## Next Phase Readiness
- SAVE-06/SAVE-07 are implemented; wave 4 (05-04) owns the manual UAT above and the huge-file RAM-flat guard.
- Search (06) and Markdown (07) can assume per-tab `Doc` state and that external changes never tear the buffer.
- Open question for UAT: "Keep editing" rebases only original ranges already referenced by pieces; bytes appended beyond the old file length are not pulled in until Reload. Confirm this matches user expectation.

## Self-Check: PASSED

- Files verified: `src/filesource.rs`, `src/piecetable.rs`, `src/doc.rs`, `src/app.rs`, `src/dialogs.rs`
- Commits verified: `f0319d2`, `c59781c`, `2d038e6`, `e4b0ea8` all ancestors of HEAD
- `cargo test -p whim`: 245 passed, 0 failed
- `cargo clippy -p whim --all-targets -- -D warnings`: clean
- `cargo fmt --check`: clean

---
*Phase: 05-encoding-tabs-file-change-safety*
*Completed: 2026-12-05*
