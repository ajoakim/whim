---
phase: 06-search-replace-tail
plan: 05
subsystem: tail
tags: [tail, follow, grow, polling, read-only, truncation, path-gone, line-index]
requires:
  - phase: 05-encoding-tabs-file-change-safety
    provides: FileSource::probe_identity/reidentified, poll_change, external_change banner, path_gone
  - phase: 06-04
    provides: search/replace UI whose Replace All gate tail mode extends
provides:
  - Doc tail state (tail, tail_follow, tail_last_len), TAIL_POLL 250 ms, TAIL_READ_BUDGET 8 MiB
  - TailPoll {NA, Unchanged, Appended(u64), Truncated, Gone} and set_tail/poll_tail/tail_append
  - TextView at-bottom tracking and scroll_to_end for auto-follow
  - View > Tail toggle, per-tab 250 ms polling, Follow chip, read-only gating and truncation/deletion handoff
affects: [06-06 verification]

tech-stack:
  added: []
  patterns:
    - "Appends read at most 8 MiB per poll from the new length through a reidentified handle"
    - "Tail bytes are on-disk baseline, not edits: no undo entry, no journal record"
    - "Auto-follow only when the view was already at the bottom; scrolling up pauses it"

key-files:
  modified:
    - src/doc.rs
    - src/app.rs
    - src/status.rs
    - src/view/textview.rs

key-decisions:
  - "Tail is available only for docs opened from disk; an untitled doc returns `Tail mode needs a file opened from disk`."
  - "poll_tail probes metadata at most every 250 ms, grows the buffer through the piece table, updates the line index with the document's newline alignment and bumps the version; a burst larger than 8 MiB continues on the next poll instead of blocking the UI."
  - "A clean document is re-baselined as clean after an append (`undo.mark_clean`); a dirty document stays dirty. Tail bytes are never journaled."
  - "While tailing the app drops text/hex edit intents and disables Save, Undo/Redo, Cut/Paste, Replace and Replace All with the notice `Tailing — read-only; turn off Tail to edit`."
  - "Scrolling up while following clears tail_follow and shows a Follow chip in the status bar; clicking it resumes following and jumps to the end."
  - "Truncation stops tail, leaves the Phase 5 external-change banner to own the decision, and says `File truncated — tail stopped`; deletion follows the Phase 5 path_gone/`File unavailable` path."
  - "Tail state is per tab; only tailing tabs poll and the app requests a repaint every TAIL_POLL while any tab tails."

requirements-completed: [OPEN-08]
duration: not recorded (landed with the Phase 6 UI commit 555a7f9)
completed: 2026-12-07
status: complete
commits: 1
plan_head_before: 46c6861
plan_head_after: 555a7f9
---

# Phase 6 Plan 05: Tail Mode Summary

**A tab can now follow a growing file: metadata is probed every 250 ms, at most 8 MiB of new bytes are appended per poll, the line index and version stay correct, editing/save/replace are disabled while tailing, scrolling up pauses follow behind a Follow chip, and truncation or deletion hands off to the Phase 5 safety path. The tail integration test and the doc/textview unit tests pass.**

## Performance

- **Duration:** not recorded; the work was uncommitted until the Phase 6 UI commit.
- **Completed:** 2026-12-07 (recorded retroactively)
- **Tasks:** 4/4
- **Files modified:** `src/doc.rs`, `src/app.rs`, `src/status.rs`, `src/view/textview.rs`

## Accomplishments

- `Doc::set_tail`, `poll_tail` and `tail_append` implement throttled follow with a bounded read
  budget; `TailPoll::{Appended, Truncated, Gone}` drives the UI.
- Appends reuse `FileSource::reidentified` for a fresh handle, update the line index with the
  encoding-aware newline scan, and keep undo/journal untouched.
- The app polls every tailing tab, scrolls to the end when following, and requests a repaint after
  `TAIL_POLL` while any tab tails; only tailing tabs touch the filesystem.
- Read-only gating covers text and hex edit intents, Save, Undo/Redo, Cut/Paste, Replace and
  Replace All, with the tail explanation in the status bar.
- `TextView::at_bottom`/`is_at_bottom`/`scroll_to_end` implement follow-vs-pause; the status bar's
  Follow chip resumes following.
- Truncation and deletion stop tail and defer to the Phase 5 banner / `path_gone` handling instead of
  duplicating it.

## Verification

| Check | Result |
|-------|--------|
| `cargo test -p whim --lib doc::` | **70 passed**, 0 failed (incl. tail append/throttle/truncate/gone/UTF-16) |
| `cargo test -p whim --lib view::textview` | **11 passed**, 0 failed (at-bottom and scroll_to_end) |
| `cargo test --test integration -- search_replace_tail::tail` | **2 passed**, 0 failed (`tail_appends_cleanly_and_stops_on_truncate_and_delete`, `tail_rejects_untitled_and_disables_replace_all`) |
| `cargo clippy -p whim --all-targets -- -D warnings` | clean |
| `cargo fmt --check` | clean |

## Deviations from Plan

- **Follow pause is geometry-driven:** `at_bottom` is computed from the view's scroll geometry each
  frame rather than from a dedicated scroll event, so a resize or jump can pause follow the same way
  a wheel scroll does.
- **Tail read budget continues across polls:** a growing file faster than 8 MiB per poll is drained
  over successive 250 ms ticks by design (never a blocking read of the whole backlog).

## Known Limitations

- Follow/pause/resume and the read-only experience are recorded as SKIP in the manual UAT; only the
  document layer and geometry helpers are automated.
- Tail does not re-detect encoding or EOL on appended bytes; it assumes the file keeps its encoding.

---
*Phase: 06-search-replace-tail*
*Completed: 2026-12-07 (recorded retroactively with 06-06)*
