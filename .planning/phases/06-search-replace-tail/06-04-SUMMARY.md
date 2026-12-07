---
phase: 06-search-replace-tail
plan: 04
subsystem: search-ui
tags: [search, navigation, f3, wrap, replace, replace-all, undo-group, progress, cancellation]
requires:
  - phase: 06-02
    provides: Doc::replace_current, Doc::start_replace_all, one-undo replace transaction, cancellable ReplaceJob
  - phase: 06-03
    provides: SearchState, SearchAction, results list, status text and worker drain
provides:
  - next_index/prev_index/nav_index/match_at/shift_results_after helpers and wrapped-once state
  - F3/Shift+F3 (and Enter/Shift+Enter when no widget is focused) navigation with wrap notice
  - Replace-current that advances to the next match when the caret is not on one
  - Replace All wired to the streaming, one-undo job with progress, cancel and stale guards
affects: [06-06 verification]

tech-stack:
  added: []
  patterns:
    - "Navigation works from the streamed rows; it waits for the worker instead of rescanning"
    - "A single replace removes its row and shifts every later offset by the byte delta"
    - "Replace All clears the stale result rows only after the transaction commits"

key-files:
  modified:
    - src/view/searchpanel.rs
    - src/app.rs

key-decisions:
  - "F3 / Shift+F3 always navigate; Enter / Shift+Enter only when the panel is open and no widget is focused, so the editor's newline is never swallowed."
  - "Wrapping is only allowed once the search has finished; while rows are still streaming, navigation waits for the next batch rather than scanning again."
  - "The `Wrapped` status notice fires once per wrap sequence (`note_wrap`) and resets when the caret moves without wrapping."
  - "Replace-current requires a finished search; it replaces the match under the caret, or advances to the next match first, and refuses while a save, replace or tail is active."
  - "After a single replace the row is removed and later results are shifted by the byte delta, keeping click-to-jump correct across length changes."
  - "Replace All recompiles the query, disables itself while the query is empty, while a save/replace runs or while tailing, reports `Replaced N occurrence(s)`, and relies on 06-02 for one-undo semantics and cancel-before-commit atomicity."

requirements-completed: [SRCH-02, SRCH-04]
duration: not recorded (landed with the Phase 6 UI commit 555a7f9)
completed: 2026-12-07
status: complete
commits: 1
plan_head_before: 46c6861
plan_head_after: 555a7f9
---

# Phase 6 Plan 04: Navigation & Replace UI Summary

**Find-next/previous now works from the caret with single-shot wrap feedback, Replace-current respects the caret or advances to the next match, and Replace All runs the streaming one-undo transaction with progress, cancel and stale-result guards. 11 `view::searchpanel` unit tests, the 21 app-wiring tests and the integration replace/tail suite pass.**

## Performance

- **Duration:** not recorded; the work was uncommitted until the Phase 6 UI commit.
- **Completed:** 2026-12-07 (recorded retroactively)
- **Tasks:** 4/4
- **Files modified:** `src/view/searchpanel.rs`, `src/app.rs`

## Accomplishments

- `searchpanel::{next_index, prev_index, nav_index, match_at, shift_results_after}` are pure helpers
  over the streamed rows, so navigation and result maintenance are unit-testable without the GUI.
- `search_nav` selects the match range, jumps the text and hex views, marks the active row, and
  reports `Wrapped` exactly once per wrap sequence.
- `replace_one` decodes the matched bytes with the document encoding, expands `$1`/`${name}`
  captures, encodes the replacement, removes the row and shifts later offsets by the delta.
- `replace_all` compiles the current query, calls `Doc::start_replace_all`, shows progress, can be
  cancelled (Esc cancels the job before the panel closes) and clears the stale rows on completion.
- Esc priority was extended so it cancels Replace All, then a running search, then closes the panel.

## Verification

| Check | Result |
|-------|--------|
| `cargo test -p whim --lib view::searchpanel` | **11 passed**, 0 failed |
| `cargo test -p whim --lib app::` | **21 passed**, 0 failed |
| `cargo test --test integration -- search_replace_tail` | **12 passed**, 0 failed (replace/one-undo/cancel/navigation-wrap flows) |
| `cargo clippy -p whim --all-targets -- -D warnings` | clean |
| `cargo fmt --check` | clean |

## Deviations from Plan

- **Enter navigation is focus-guarded:** the plan allowed Enter/Shift+Enter navigation, implemented
  only when the panel is open and no widget has focus, so ordinary typing keeps its newline.
- **Replace-current waits for a finished search:** rather than advancing off a partial row set, it
  refuses with `Search is still running; try again in a moment`.

## Known Limitations

- Interactive behaviour (F3 focus routing, wrap notice visibility, Replace All progress/cancel in the
  GUI) is only covered by the manual UAT checklist in `06-VERIFICATION.md`.
- Replace All retains inverse bytes for the whole transaction, so replacing most of a very large file
  costs memory proportional to the replaced text (carried from 06-02).

---
*Phase: 06-search-replace-tail*
*Completed: 2026-12-07 (recorded retroactively with 06-06)*
