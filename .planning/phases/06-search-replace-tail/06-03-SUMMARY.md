---
phase: 06-search-replace-tail
plan: 03
subsystem: search-ui
tags: [search, panel, per-tab-state, virtualization, results-list, progress, cancellation, keyboard]
requires:
  - phase: 06-01
    provides: SearchJob/SearchMsg/spawn_search worker API, exact SearchMatch file offsets, result cap
  - phase: 05-encoding-tabs-file-change-safety
    provides: per-document tabs, encoding state, line index, FileSource buffer
provides:
  - SearchState (per-tab: open, replace_open, query, replacement, options, results, total, truncated, running, error, active, generation, started_version, height, focus_query)
  - SearchAction and the two-row bottom Find/Replace panel with a virtualized results list
  - Ctrl+F / Ctrl+H shortcuts, View menu entries, worker spawn/drain and tab-switch cancellation
  - Status-bar search text, match count, progress and cancel control
affects: [06-04 navigation/replace UI, 06-06 verification, 07 search marking]

tech-stack:
  added: []
  patterns:
    - "Search results are stored once per tab and only the visible rows are decoded and laid out"
    - "Rows are dropped when the document version no longer matches the version captured at search start"
    - "The panel is a bottom panel created after the status bar so it stacks directly above it"

key-files:
  created:
    - src/view/searchpanel.rs
  modified:
    - src/view/mod.rs
    - src/app.rs
    - src/status.rs

key-decisions:
  - "Ctrl+H opens Replace, so hex view moved to Ctrl+Shift+H; the View menu label and status help were updated with it."
  - "The panel has exactly two compact rows (find: query/Aa/W/.*/prev/next/count, replace: replacement/Replace/Replace All) above a virtualized results list; it is resizable and remembers its height for the session."
  - "Results are capped at RESULT_CAP = 50,000 rows while the true count keeps updating; past the cap the footer reads `50,000+ matches — refine your search`."
  - "Changing the query or an option clears results and starts a new search; editing the document outside a replace cancels the search (buffer version differs from started_version); switching tabs cancels the running worker but keeps the matches found so far."
  - "A failed regex is reported inline under the query field and no worker is spawned."
  - "Search status text is `Searching N% · M matches` while running, `N matches` / `No matches` after, and the status bar exposes a cancel control while a job runs."

requirements-completed: [SRCH-01, SRCH-03, SRCH-05]
duration: not recorded (landed with the Phase 6 UI commit 555a7f9)
completed: 2026-12-07
status: complete
commits: 1
plan_head_before: 46c6861
plan_head_after: 555a7f9
---

# Phase 6 Plan 03: Bottom Search Panel Summary

**Each tab now owns a `SearchState`, Ctrl+F/Ctrl+H open a two-row bottom Find/Replace panel, matches stream into a virtualized 50,000-row results list with live count and progress, clicking a row selects and scrolls to the match, and a running search can be cancelled from the status bar. 11 `view::searchpanel` unit tests pass alongside the app-level wiring tests.**

## Performance

- **Duration:** not recorded; the work was uncommitted until the Phase 6 UI commit.
- **Completed:** 2026-12-07 (recorded retroactively)
- **Tasks:** 4/4
- **Files created/modified:** `src/view/searchpanel.rs` (new) plus `src/view/mod.rs`, `src/app.rs`, `src/status.rs`

## Accomplishments

- `SearchState` holds the whole per-tab search lifecycle: `open`/`replace_open`, query, replacement,
  `SearchOptions`, `results`, `total`, `truncated`, `running`, `error`, `active`, `generation`,
  `started_version`, `focus_query` and the panel `height`. Closing a tab drops it; switching tabs
  keeps the rows already found.
- `searchpanel::show` renders the find row, the replace row and a virtualized results list that
  decodes only visible rows through the document encoding, so a UTF-16 or legacy file shows correct
  row text without touching the rest of the file.
- Results stream in from `SearchJob` batches through `SearchState::on_msg`, which enforces
  `RESULT_CAP` while tracking the true total and exposes `status_text()` for the status bar.
- The app spawns searches from a `doc.buffer.snapshot()`, drains messages each frame, cancels on tab
  switch, and clears rows whose `started_version` no longer matches the buffer.
- Clicking a result sets `doc.sel` to the match range and jumps both the text and hex views to it.
- `Ctrl+F` opens/focuses find, `Ctrl+H` opens replace; hex view moved to `Ctrl+Shift+H` and the
  View menu label/help were updated.

## Verification

| Check | Result |
|-------|--------|
| `cargo test -p whim --lib view::searchpanel` | **11 passed**, 0 failed |
| `cargo test -p whim --lib status::` | **5 passed**, 0 failed (status segment rendering) |
| `cargo test -p whim --lib app::` | **21 passed**, 0 failed (shortcuts, tab state, panel gating) |
| `cargo clippy -p whim --all-targets -- -D warnings` | clean |
| `cargo fmt --check` | clean |

## Deviations from Plan

- **Palette shortcut remap (planned):** `Ctrl+H` previously opened hex view. The plan called for the
  remap to `Ctrl+Shift+H`; the menu label and help text were updated with it.
- **App tab flows are unit-tested, not integration-tested:** `Tab` stays private in `app.rs`, so the
  panel's per-tab lifecycle is covered by `app::tests` plus the UI checklist, not by an external
  crate. No production API was widened for tests.

## Known Limitations

- Interactive rendering (panel size, row hit-testing, focus behaviour) is only covered by the manual
  UAT checklist in `06-VERIFICATION.md`; the automated agent could not drive the GUI.
- Results are stored in memory (at most `50,000` `SearchMatch` rows plus the query/replacement
  strings); this is bounded and independent of file size, but it is not free.

---
*Phase: 06-search-replace-tail*
*Completed: 2026-12-07 (recorded retroactively with 06-06)*
