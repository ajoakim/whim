---
phase: 05-encoding-tabs-file-change-safety
plan: 02
subsystem: ui
tags: [tabs, multi-file, open-01, close-prompt, rfd, egui, scroll-area, recovery]

requires:
  - phase: 05-encoding-tabs-file-change-safety (plan 01)
    provides: Doc::encoding/eol, codec-aware input/copy, save worker with outcomes
  - phase: 04-safe-save-recovery
    provides: cancellable save worker, SaveOutcome, recovery journal lifecycle
provides:
  - Vec<Tab> document model with per-tab open workers and generation-checked results
  - Scrollable multi-tab strip with dirty dot, hover/active close buttons, accent underline
  - Native Save / Don't Save / Cancel close prompts gating dirty-tab closes
  - Ctrl+T / Ctrl+W shortcuts; File > Open, drag & drop (all files), whim <path> open in new tabs
  - Per-tab worker draining with active-tab status routing
  - Crash recovery opens into its own tab (WR-6 guard removed)
affects: [05-04-uat, 06-search, 07-markdown]

tech-stack:
  added: []
  patterns: [tab model with index fixups, per-tab PendingOpen generation check, close-prompt state machine (Asking/SavingThenClose), per-doc progress labels]

key-files:
  created: []
  modified: [src/app.rs, src/dialogs.rs, src/doc.rs]

key-decisions:
  - "Tabs insert after the active tab (UI-SPEC); tab ids are monotonic u64 so close prompts and replay ownership survive index shifts."
  - "Saving/copy progress labels, the convert offer/target, and the pending cut range moved from WhimApp into Doc so a background tab's workers and offers can never mutate the wrong document."
  - "Close flow is a two-state machine: Asking (native dialog) then SavingThenClose; the tab closes only on a terminal Saved/SavedWithWarning outcome, Cancelled/Failed keep it."
  - "rfd 0.17.2 has no SAVE_DONT_SAVE_CANCEL button set; YesNoCancelCustom(\"Save\", \"Don't Save\", \"Cancel\") is requested and both the custom and degraded Yes/No/Cancel shapes map through one pure function with Cancel as the safe fallback."
  - "Open failures drop only the failing tab: status error when other tabs exist, central open_error when it was the only tab."

patterns-established:
  - "Per-tab worker draining: every frame loops all tabs for open/indexer/copy/save messages; status shows the active tab, background save failures surface as \"{tab name}: {error}\"."
  - "Pure model methods (add_tab/close_tab/activate/drain_tab_open) are egui-free and unit-tested via a bare() constructor and egui::Context::default()."

requirements-completed: [OPEN-01]

duration: ~75min
completed: 2026-12-05
---

# Phase 5 Plan 02: Tabs & Multi-File Summary

**Multi-tab editor: Vec<Tab> model with per-tab open workers, scrollable tab strip with dirty dots and close buttons, native Save/Don't Save/Cancel close prompts, Ctrl+T/Ctrl+W, and recovery that opens into new tabs.**

## Performance

- **Duration:** ~75 min
- **Completed:** 2026-12-05
- **Tasks:** 5 (all complete)
- **Files modified:** 3

## Accomplishments
- The app is a real multi-tab editor: File > Open, drag & drop (every dropped file), `whim <path>`, Ctrl+T and File > New each append tabs after the active one; each tab keeps its own buffer, undo, selection, scroll, encoding and save job.
- Tab strip: `•` dirty prefix (Phase 3 convention), `×` close button on hover/active, accent underline on the active tab, `name…` while an open worker is in flight, horizontal ScrollArea on overflow (one label-button + one close button per tab, no per-tab caches — the virtualization budget for 500+ tabs).
- Closing a dirty tab (×, middle-click, Ctrl+W) spawns a native rfd prompt; Save gates the close on a terminal Saved outcome, Don't Save closes without writing, Cancel keeps everything; clean and still-opening tabs close immediately.
- Background workers of ALL tabs drain every frame; progress labels follow the active tab; background save failures surface as "{tab}: {error}".
- Crash recovery opens into its own new tab (base file or Untitled); the WR-6 "save or close the current document before recovering" guard is gone, and a stranded replay re-surfaces in the banner (WR-1 preserved).

## Task Commits

1. **Task 2: Native close-confirmation dialog worker (src/dialogs.rs)** - `f9f8f83` (feat)
2. **Tasks 1+3+4+5: Multi-tab document model, tab strip UI, close-with-prompt flow, per-tab recovery (src/app.rs, src/doc.rs)** - `5825f7a` (feat)
3. **Task 1 tests: tab model unit tests (7 tests)** - `795bd54` (test)

**Plan metadata:** pending (this docs commit)

_Tasks 1/3/4/5 share src/app.rs and only compile as one unit (the `doc: Option<Doc>` → `tabs: Vec<Tab>` migration has no compilable intermediate state), so they landed as one feat commit with the tests split out; Task 2 is self-contained and committed first as a dependency of the close flow._

## Files Created/Modified
- `src/app.rs` - Tab/PendingOpen/ClosePrompt model, add_tab/add_opening_tab/activate/close_tab/request_close, per-tab drain_workers + drain_tab_open, multi-tab strip UI, Ctrl+T/Ctrl+W, recovery-into-tab, bare() test constructor + 7 unit tests
- `src/dialogs.rs` - CloseChoice, close_dialog_worker (rfd MessageDialog on a worker thread), map_close_result + mapping test
- `src/doc.rs` - Doc gains pub saving_label/copying_label/convert_offer/convert_target/active_cut_range (per-tab state)

## Decisions Made
- See frontmatter `key-decisions`. Notably: insert-after-active placement, per-Doc progress/offer/cut state for cross-tab correctness, and the two-state close-prompt machine.

## Deviations from Plan

### Auto-fixed Issues

**1. [Rule 1 - API mismatch] rfd 0.17.2 has no `MessageButtons::SAVE_DONT_SAVE_CANCEL`**
- **Found during:** Task 2
- **Issue:** The plan assumed a `SAVE_DONT_SAVE_CANCEL` button set and a `rfd::MessageButton` result type; rfd 0.17.2 only offers Ok/OkCancel/YesNo/YesNoCancel(+Custom variants) and `MessageDialogResult`. Enabling `common-controls-v6` for real custom labels would require embedding a comctl32 v6 manifest (Whim ships a manifest-free portable binary), so that was rejected.
- **Fix:** The worker requests `YesNoCancelCustom("Save", "Don't Save", "Cancel")`; GTK/macOS show the real labels, Windows (no common-controls-v6) degrades to a Yes/No/Cancel MessageBox whose meaning is carried by the "Save changes to {name}?" description. `map_close_result` maps both shapes (Yes→Save, No→DontSave, Custom("Save")/Custom("Don't Save")) with Cancel for anything unrecognised.
- **Files modified:** src/dialogs.rs
- **Verification:** mapping unit test covers Save / DontSave / Cancel / Custom shapes / fallbacks.
- **Committed in:** f9f8f83

**2. [Rule 1 - Correctness] Convert offer and pending cut range also moved into Doc**
- **Found during:** Task 1
- **Issue:** The plan moved only saving_label/copying_label, but `convert_offer`/`convert_target` and `active_cut_range` are equally per-document: leaving them on WhimApp would let a background tab's conversion or cut apply to whatever tab is active when the worker finishes.
- **Fix:** All five fields live on Doc; status bar reads them from the active doc.
- **Files modified:** src/doc.rs, src/app.rs
- **Verification:** cargo test/clippy green; cut/completion handlers use the owning doc's range.
- **Committed in:** 5825f7a

**3. [Rule 3 - Commit granularity] Tasks 1/3/4/5 committed as one feat + one test commit**
- **Found during:** commit planning
- **Issue:** The single-doc → multi-tab migration in src/app.rs (struct fields, every `self.doc` read/write site, drain rewrite, strip UI, close flow) has no compilable intermediate state, so per-task atomic commits inside app.rs are impossible.
- **Fix:** Task 2 (self-contained) committed first; Tasks 1/3/4/5 as one feat commit; the new unit tests split into a separate test commit. Each task's acceptance criteria were still verified individually.
- **Committed in:** f9f8f83, 5825f7a, 795bd54

**4. [Rule 1 - Environment] egui 0.37 API details differed from plan sketches**
- **Found during:** Tasks 1/3
- **Issue:** `ScrollArea` has no `.id()` builder (used `.id_salt("tab_strip")`), and `Response` is no longer Copy so `on_hover_text` needed rebinding; the Go-to box needed restructuring because `active_doc_mut()` borrows all of `self` (the old field borrow allowed the window closure to touch `goto_input`).
- **Fix:** id_salt for the strip; Response rebinding; Go-to reads doc metadata up front and re-borrows the doc for the jump.
- **Committed in:** 5825f7a

**5. [Rule 4 - Hygiene] Accidental UTF-8 BOM stripped from src/app.rs**
- **Found during:** test commit
- **Issue:** A PowerShell file rewrite during commit splitting introduced a BOM at the top of src/app.rs (present in 5825f7a).
- **Fix:** BOM removed; noted in the test commit message.
- **Committed in:** 795bd54

---

**Total deviations:** 5 (2 API/environment mismatches, 1 correctness extension, 1 commit-granularity, 1 hygiene)
**Impact on plan:** All necessary for correctness or compatibility with the actual rfd/egui versions. No scope creep.

## Issues Encountered
- None beyond the deviations above. Full suite: 229 lib tests pass (221 pre-existing + 1 dialogs + 7 app tab-model tests); clippy `--all-targets -D warnings` and `cargo fmt --check` clean.

## Manual UAT checklist (record for 05-04)
- [ ] Open 3 files (File > Open twice + drag & drop of 1+ files) → separate tabs, each with independent scroll/caret/undo/encoding.
- [ ] Edit one tab → `•` appears; save → dot clears; switch tabs → per-tab state preserved.
- [ ] Ctrl+T → new Untitled tab appended after the active tab and focused; File > New (Ctrl+N) behaves the same.
- [ ] Close dirty tab (×, middle-click, and Ctrl+W) → native prompt; Save persists then closes; Don't Save closes and the file is byte-identical on disk; Cancel keeps everything.
- [ ] Save failure during close-prompt keeps the tab open with the error visible.
- [ ] Clean tabs close instantly with no dialog.
- [ ] Open 50+ tabs → strip scrolls horizontally, clicks stay accurate, no perceptible lag.
- [ ] Note for Windows UAT: the close prompt shows Yes/No/Cancel button labels (rfd limitation, see deviation 1) with the "Save changes to {name}?" description — confirm this is acceptable or revisit with a manifest.
- [ ] Crash recovery: kill whim with unsaved edits, relaunch → Recover opens a NEW tab alongside the restored session tabs; the current dirty tab is untouched.

## User Setup Required
None - no external service configuration required.

## Next Phase Readiness
- Tab model is ready for Wave 3 (file-change safety): SAVE-06/07 poll per-doc metadata, and the per-tab drain loop is the natural home for change detection.
- Search (06) and Markdown (07) can assume `active_doc()` semantics; per-tab worker draining already isolates background work.

---
*Phase: 05-encoding-tabs-file-change-safety*
*Completed: 2026-12-05*