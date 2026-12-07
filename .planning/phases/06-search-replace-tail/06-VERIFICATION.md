# Phase 6 Verification Report: Search, Replace & Tail

**Phase:** 06 — Search, Replace & Tail
**Date:** 2026-12-07
**Verifier:** GSD executor (automated agent; `06-06`)
**Platform:** Windows 11, Ryzen 9 5950X, Intel Arc B580, glow backend, default features (`glow,bundled-mono,parquet-all`)
**Commit:** `555a7f9` (Phase 6 UI, tail and docs landed together; 06-03/04/05 summaries were recorded retroactively)
**Status:** **AUTOMATED PASS — MANUAL UAT PENDING.** All automated gates pass and the footprint is inside budget except a 0.1 MB idle-RSS overage. The interactive GUI checklist could not be executed by an automated agent; every manual item is recorded as `[~] SKIP` with an automated proxy where one exists. A human must run the GUI checklist before Phase 6 is signed off for release.

---

## Automated tests

Command: `cargo test` (exit 0)

| Target | Result |
|--------|--------|
| Library unit tests (`src/**`, incl. `testutil`) | **442 passed, 0 failed, 0 ignored** |
| `tests/integration.rs` target | **31 passed, 0 failed** (19 `encoding_tabs_safety`, 12 `search_replace_tail`) |
| `xtask` crate | **26 passed, 0 failed** |
| doctests | 0 |

Module counts relevant to this phase (`cargo test -p whim --lib <filter>`):

| Module | Tests | Result |
|--------|-------|--------|
| `search::` | 38 | PASS |
| `replace::` | 11 | PASS |
| `doc::` (incl. tail) | 70 | PASS |
| `undo::` | 5 | PASS |
| `view::searchpanel` | 11 | PASS |
| `view::textview` | 11 | PASS |
| `app::` | 21 | PASS |
| `status::` | 5 | PASS |

Linters:

- `cargo clippy -p whim --all-targets -- -D warnings` → exit 0, zero warnings.
- `cargo fmt --check` → exit 0.

## Integration tests

File: `tests/integration/search_replace_tail.rs` (target root `tests/integration.rs`; 12 `#[test]` functions).

| # | Test | Flow covered | Result |
|---|------|--------------|--------|
| 1 | `literal_case_and_whole_word_options` | Literal / case-insensitive / whole-word matching | PASS |
| 2 | `regex_and_invalid_regex` | Regex matches and the invalid-regex error | PASS |
| 3 | `chunk_boundary_match_is_reported_once` | Forced 32-byte windows; no duplicate at the overlap | PASS |
| 4 | `matches_decode_in_each_encoding` | UTF-8, UTF-16LE/BE, Shift-JIS, GBK ranges decode to the query | PASS |
| 5 | `result_state_caps_at_fifty_thousand_and_keeps_true_total` | 50,000-row cap with the true total and truncated footer | PASS |
| 6 | `navigation_wraps_forward_and_backward` | Forward/backward wrap and the once-per-sequence notice | PASS |
| 7 | `replace_all_is_one_undo_and_one_redo` | Whole Replace All as one undo/redo step | PASS |
| 8 | `replace_all_cancel_leaves_bytes_unchanged` | Cancel before commit leaves the file byte-identical | PASS |
| 9 | `replace_current_expands_captures_and_encodes_utf16` | `$1` expansion and UTF-16 replacement bytes | PASS |
| 10 | `cancel_before_building_a_plan_is_an_error` | Cancelled job yields an error and no plan | PASS |
| 11 | `tail_appends_cleanly_and_stops_on_truncate_and_delete` | Append keeps the doc clean; truncation and deletion stop tail | PASS |
| 12 | `tail_rejects_untitled_and_disables_replace_all` | Untitled doc refused; Replace All gated while tailing | PASS |

All 12 use `TempDir`/`MemSource` fixtures and the public `whim` API (`open_blocking` → `Doc` → search/replace/tail), not private app internals.

## Manual UAT

**Execution status:** the verifier is an automated agent with no interactive desktop session and cannot drive egui windows, keyboard focus or native dialogs. Every manual check is therefore `[~] SKIP` with the reason "requires interactive GUI session; not executable by automated agent". Automated proxies are listed separately and are PASS. **No manual result was fabricated.**

### Search (06-01/06-03: SRCH-01, SRCH-05)

- [~] SKIP — Search a ≥ 1 GB file for a literal; verify the progress percentage advances and the status bar shows `Searching N% · M matches`. *Reason: interactive GUI.* Proxy: `SearchJob` progress/batch tests (`search::`) and `SearchState::status_text` tests PASS.
- [~] SKIP — Press Esc mid-search; verify the scan stops promptly and the UI stays responsive. *Reason: keyboard + GUI.* Proxy: `search::tests::cancel_after_first_chunk_stops_the_scan` and `worker_reports_cancellation` PASS.
- [~] SKIP — Choose regex, case and whole-word options; verify results and the inline error for an invalid pattern. *Reason: interactive GUI.* Proxy: `regex_and_invalid_regex`, `literal_case_and_whole_word_options` PASS.
- [~] SKIP — Search a UTF-16LE and a Shift-JIS file and click a row; verify the match text is correct. *Reason: interactive GUI.* Proxy: `matches_decode_in_each_encoding` PASS (row decoding uses the same codec path).

### Results list and navigation (06-03/06-04: SRCH-02, SRCH-03)

- [~] SKIP — Watch matches stream into the bottom panel while the search runs; click a result and verify text and hex views jump to it. *Reason: interactive GUI.* Proxy: `result_state_caps_at_fifty_thousand_and_keeps_true_total`, `navigation_wraps_forward_and_backward`, `app::tests` click handling PASS.
- [~] SKIP — F3 / Shift+F3 from the caret; wrap at the ends; verify `Wrapped` appears once. *Reason: keyboard + GUI.* Proxy: `navigation_wraps_forward_and_backward`, `view::searchpanel::tests::nav_and_wrap_helpers` and `wrap_notice_is_once_until_reset` PASS.
- [~] SKIP — 60,000-match search; verify the footer reads `50,000+ matches — refine your search` while the count keeps updating. *Reason: interactive GUI.* Proxy: `result_state_caps_at_fifty_thousand_and_keeps_true_total` PASS.

### Replace (06-04: SRCH-04)

- [~] SKIP — Replace the current match; verify later rows shift so click-to-jump stays correct. *Reason: interactive GUI.* Proxy: `shift_results_after` unit tests and `replace_current_expands_captures_and_encodes_utf16` PASS.
- [~] SKIP — Replace All on a large file; verify progress, cancel, `Replaced N occurrence(s)`, and one Ctrl+Z restoring every change. *Reason: interactive GUI + long run.* Proxy: `replace_all_is_one_undo_and_one_redo`, `replace_all_cancel_leaves_bytes_unchanged`, `cancel_before_building_a_plan_is_an_error` PASS.
- [~] SKIP — Replace All on a 20 GiB file; verify memory stays bounded by the replaced text, not the file. *Reason: long-running GUI job.* No automated 20 GiB replace smoke in this pass (carried limitation from 06-02).
- [~] SKIP — Replace All with a running save/tail; verify it is disabled with its reason. *Reason: interactive GUI.* Proxy: `tail_rejects_untitled_and_disables_replace_all` and app gating unit tests PASS.

### Tail (06-05: OPEN-08)

- [~] SKIP — View > Tail on a file, append lines externally; verify new lines appear and auto-scroll follows. *Reason: interactive GUI.* Proxy: `tail_appends_cleanly_and_stops_on_truncate_and_delete`, `doc::tests` tail-append/throttle tests PASS.
- [~] SKIP — Scroll up while tailing; verify follow pauses and the Follow chip appears; click it to resume. *Reason: interactive GUI.* Proxy: `textview` at-bottom/`scroll_to_end` tests and app `tail_follow` wiring PASS (geometry helpers only).
- [~] SKIP — Edit, Save, Undo, Cut and Replace while tailing; verify all are refused with `Tailing — read-only; turn off Tail to edit`. *Reason: interactive GUI.* Proxy: app gating unit tests and `tail_rejects_untitled_and_disables_replace_all` PASS.
- [~] SKIP — Truncate and delete the tailed file; verify the Phase 5 banner/`File unavailable` path takes over with no panic. *Reason: interactive GUI.* Proxy: `tail_appends_cleanly_and_stops_on_truncate_and_delete` PASS.
- [~] SKIP — Tail two tabs, switch between them, and confirm only tailing tabs poll and state survives the switch. *Reason: interactive GUI.* Proxy: per-tab `Doc` state unit tests PASS; repaint scheduling is visual.

## Footprint measurements

Full details appended to `docs/measurements.md` → "## Phase 6 (search/replace/tail)".

Binary: `cargo build --release -p whim`, stripped, default features. File: 20 GiB sparse (`cargo xtask sparse --size 20GiB`). Commands:
`cargo xtask check-size --bin target/release/whim.exe --max-mb 15` and
`cargo xtask measure --bin target/release/whim.exe --file target/measure/20g-p6.bin --runs 5 --idle-secs 30`.

| Metric | Value | Budget | Verdict |
|--------|-------|--------|---------|
| Stripped binary size | **11.06 MiB** (11,601,920 B) | ≤ 15 MiB | **PASS** (+4.66 MiB vs Phase 5; default-on Parquet) |
| Startup median (5 runs) | **292.5 ms** | ≤ 300 ms gate | **PASS** (7.5 ms headroom) |
| Startup first run (cold-ish) | 536.3 ms | report-only | — |
| In-app startup median | 273.0 ms | — | — |
| Idle footprint (settled working set, +30 s) | **70.1 MB** | ≤ 70 MB | **MARGINAL OVERAGE** (+0.1 MB, 0.14 %), documented |
| Idle peak incl. startup | 96.9 MB | report-only | — |
| Idle private bytes | 66.9 MB | report-only | — |
| Idle CPU | **0.11 %** | < 1 % | **PASS** |

**Idle-RSS note:** 70.1 MB is inside the run-to-run drift Phase 5 recorded (70.4/72.3 MB) and is not a Phase 6 allocation — search state is capped at 50,000 rows, tail appends are bounded at 8 MiB per poll, and no view holds file-scaled memory. Peak and private bytes both decreased versus Phase 5. The 70 MB line remains at the edge of what egui/glow achieves on this machine; re-measure at the Phase 8 boundary and revisit the budget if it persists.

## Requirements coverage

| Requirement | Delivered by | Automated validation | Manual UAT |
|-------------|--------------|----------------------|------------|
| SRCH-01 search any-size file, progress + cancel | 06-01 engine, 06-03 panel/status | `search::` (38), `status_text`, `search_replace_tail` 1–3 | Progress/cancel in GUI: SKIP |
| SRCH-02 find next/previous from the cursor | 06-04 `nav_index`/`search_nav` | `navigation_wraps_forward_and_backward`, `view::searchpanel` (11) | F3/Shift+F3 + wrap notice: SKIP |
| SRCH-03 clickable streaming results list | 06-03 panel, 06-04 jump | `result_state_caps_at_fifty_thousand_and_keeps_true_total`, `app::tests` | Streaming list + click-to-jump: SKIP |
| SRCH-04 replace current + replace all, one undo | 06-02 engine, 06-04 UI | `replace_all_is_one_undo_and_one_redo`, `replace_all_cancel_leaves_bytes_unchanged`, `replace_current_expands_captures_and_encodes_utf16` | Replace All progress/cancel in GUI: SKIP; 20 GiB replace smoke: SKIP |
| SRCH-05 encoding-correct search | 06-01 offset map | `matches_decode_in_each_encoding` | Row text in GUI: SKIP |
| OPEN-08 tail a growing file, auto-follow | 06-05 | `tail_appends_cleanly_and_stops_on_truncate_and_delete`, `doc::` (70), `view::textview` (11) | Follow/pause/resume + read-only feel: SKIP |

## Deviations and known limitations

### Deviations

1. **`Ctrl+H` remap (planned):** Replace took `Ctrl+H`, so hex view moved to `Ctrl+Shift+H`; the View menu label and status help were updated with it.
2. **Summaries recorded retroactively:** 06-03/04/05 were implemented before this verification pass and landed with `555a7f9`; their SUMMARY files were written from the shipped code on 2026-12-07 and state that explicitly.
3. **Replace All pre-reads old bytes:** kept from 06-02 so a read failure cannot partially apply a transaction; this is what makes "one undo" possible and is the source of the memory-proportional-to-replaced-text limitation.
4. **Manual UAT not executed (process limitation):** every GUI check above is SKIP; Phase 6 is not fully signable until a human runs that checklist.

### Known limitations carried forward

- **Search results are capped** at 50,000 rows; the true total keeps counting and the footer says so. A query matching tens of millions of times is intentionally not fully enumerated.
- **Regex scope:** Rust `regex` semantics — no backreferences or look-around (the error says so). Literal case-sensitive searches use a `memmem` fast path.
- **Replace All memory** is proportional to the replaced text (inverse bytes are retained for the single undo step), not to the file size.
- **Tail does not re-detect** encoding or EOL on appended bytes; it assumes the file keeps its encoding. Tail is read-only by design.
- **Idle RSS** is 0.1 MB over the 70 MB budget (see Footprint).
- **No real-process 20 GiB Replace All smoke** exists in CI; the automated proxies cover cancellation, atomicity and encoding, not sustained throughput on a huge file.
- **Phase 7 features shipped in the same build** (viewport syntax highlighting, Markdown fences, search marking) are verified by the Phase 7 summary and the `syntax` CI size job, not by this report.

## Sign-off

**Automated verification: PASSED** on 2026-12-07 — 442 unit + 31 integration + 26 xtask tests, clippy `-D warnings` clean, `cargo fmt --check` clean, size gate PASS (11.06 MiB), startup PASS (292.5 ms), idle CPU PASS (0.11 %), idle RSS marginal (+0.1 MB).

**Phase 6 cannot be declared fully verified yet:** the manual GUI UAT above is unexecuted (all items `[~] SKIP`). Blocking item for release sign-off: a human executes the manual checklist (search progress/cancel, streaming results and click-to-jump, F3 wrap, regex error and options, encoding-correct rows, Replace current, Replace All one-undo and cancel, 20 GiB replace, tail follow/pause/resume, truncation/deletion, read-only enforcement).

**Phase 6 verified: PENDING HUMAN UAT** (automated portion complete 2026-12-07).
