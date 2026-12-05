# Phase 5 Verification Report: Encoding, Tabs & File-Change Safety

**Phase:** 05 — Encoding, Tabs & File-Change Safety
**Date:** 2026-12-05
**Verifier:** GSD executor (automated agent; `05-04`)
**Platform:** Windows 11, Ryzen 9 5950X, Intel Arc B580, glow backend
**Status:** **AUTOMATED PASS — MANUAL UAT PENDING.** All automated gates pass. The interactive GUI UAT checklist could not be executed by an automated agent; every manual item is recorded as `[~] SKIP` with the reason below. A human must run the GUI checklist before this phase is signed off for release.

---

## Automated tests

Command: `cargo test -p whim` (exit 0)

| Target | Result |
|--------|--------|
| Library unit tests (`src/**`, incl. `testutil`) | **245 passed, 0 failed, 0 ignored** |
| `tests/integration.rs` (`encoding_tabs_safety` module) | **16 passed, 0 failed** |
| `main.rs` / doctests | 0 tests (binary is a thin wrapper) |
| **Total** | **261 passed, 0 failed** |

Linters:

- `cargo clippy -p whim --all-targets -- -D warnings` → exit 0, **zero warnings**.
- `cargo fmt --check` → exit 0 (the new test file was `cargo fmt`-ed once, then re-checked).

No test failures, clippy warnings or formatting issues remained at commit time.

## Integration tests

File: `tests/integration/encoding_tabs_safety.rs` (target root: `tests/integration.rs`, so the
command is `cargo test --test integration -- encoding_tabs_safety`; 16 `#[test]` functions).

| # | Test | Flow covered | Result |
|---|------|--------------|--------|
| 1 | `detect_utf8_and_utf16_boms` | BOM-first detection (UTF-8/UTF-16 LE/BE) | PASS |
| 2 | `detect_ascii_and_multibyte_utf8` | UTF-8 validation fallback | PASS |
| 3 | `detect_legacy_encodings` | chardetng: Shift-JIS, GBK, Latin-1 | PASS |
| 4 | `detect_eol_styles` | LF / CRLF / CR / Mixed | PASS |
| 5 | `codec_round_trip_utf8_and_utf16` | ConvertStream encode → open → decode | PASS |
| 6 | `codec_round_trip_legacy` | Shift-JIS/GBK/Latin-1 encode → open → decode | PASS |
| 7 | `round_trip_edit_save_reopen_with_encode_input` | `encode_input` + save + re-open (UTF-8, Shift-JIS) | PASS |
| 8 | `convert_and_save_utf16_le_round_trips` | `start_convert` → UTF-16LE BOM on disk → re-detect | PASS |
| 9 | `convert_and_save_eol_to_crlf` | `start_convert` EOL LF → CRLF on disk | PASS |
| 10 | `tab_flow_three_files_independent_state` | 3 docs, independent dirty/save state | PASS |
| 11 | `tab_close_prompt_save_dontsave_cancel_semantics` | Save / Don't Save / Cancel close outcomes | PASS |
| 12 | `external_change_poll_append_adopt_keeps_edits` | poll Unchanged→Changed, adopt keeps edits + new bytes | PASS |
| 13 | `external_delete_path_gone_and_save_as_evacuates` | poll Gone, buffer kept, Save As evacuates | PASS |
| 14 | `truncate_to_zero_no_crash_and_save_fails_cleanly` | truncation: no panic, clean Save failure | PASS |
| 15 | `save_conflict_save_anyway_merges` | external same-length change + Save anyway merge | PASS |
| 16 | `save_conflict_reload_first_discards_local_edits` | Reload-first re-baselines and discards edits | PASS |

All 16 use isolated `TempDir` fixtures (local helper; the crate's `testutil` is `#[cfg(test)]`-only)
and the public `whim` API: `open_blocking` → `Doc` → `start_save`/`start_convert` → re-open,
plus `poll_change` / `adopt_external` / `reset_for_reload`.

## Manual UAT

**Execution status:** the verifier is an automated agent with no interactive desktop session and
cannot drive egui windows, native `rfd` dialogs, drag-and-drop, focus changes or the status-bar
dropdowns. Every manual check is therefore `[~] SKIP` with the reason "requires interactive GUI
session; not executable by automated agent". Where an automated proxy exists it is recorded
separately as PASS. **No manual result was fabricated.**

### Encoding (05-01: ENC-01…ENC-06)

- [~] SKIP — Open a UTF-16LE-with-BOM file and a Shift-JIS file; verify the status-bar labels read `UTF-16 LE` / `Shift-JIS`. *Reason: interactive GUI.* Proxy: `detect_legacy_encodings`, `detect_utf8_and_utf16_boms` PASS.
- [~] SKIP — Click the encoding label, switch to another encoding, verify the visible view re-interprets and the Convert & Save offer appears. *Reason: interactive GUI / native dropdown.* Proxy: `convert_and_save_utf16_le_round_trips`, `start_convert_rewrites_encoding_and_updates_state` (05-01 unit) PASS.
- [~] SKIP — Convert & Save to UTF-16LE: verify progress, Esc cancel, and that a reload shows the converted content. *Reason: interactive GUI; cancel needs a key press.* Proxy: `convert_and_save_utf16_le_round_trips` PASS; conversion-cancel is unit-tested in `save::tests` (`convert_cancel_leaves_destination_untouched`).
- [~] SKIP — Open a file with invalid byte sequences; verify the visible replacement glyph and that saving round-trips the bytes bit-for-bit. *Reason: interactive GUI.* Proxy: `encoding::tests::decode_bytes_invalid_does_not_panic` + `text`/`save` unit tests PASS; display glyph itself is visual.
- [~] SKIP — Open a huge legacy-encoded file and random-jump before the line index covers the region. *Reason: interactive GUI + long-running indexer.* No automated proxy (manual timing/UX judgement).

### Tabs (05-02: OPEN-01)

- [~] SKIP — Open 3 files (File > Open twice + drag & drop); verify 3 tabs with independent scroll/caret/undo/encoding. *Reason: interactive GUI.* Proxy: `tab_flow_three_files_independent_state` PASS (per-document independence); app tab model unit tests (7) cover insert/activate/close.
- [~] SKIP — Dirty a tab → `•` appears; save → dot clears; switching tabs preserves per-tab state. *Reason: interactive GUI.* Proxy: `tab_flow_three_files_independent_state` PASS (`is_dirty` true only on the edited doc).
- [~] SKIP — Ctrl+T new Untitled tab after the active tab; File > New same. *Reason: interactive GUI / keyboard.* Proxy: `app::tests::add_tab_appends_after_active_and_activates` PASS.
- [~] SKIP — Close a dirty tab (×, middle-click, Ctrl+W) → native Save / Don't Save / Cancel; verify all three behaviours; clean tabs close instantly. *Reason: interactive GUI / native dialog.* Proxy: `tab_close_prompt_save_dontsave_cancel_semantics` PASS at the save/close outcome layer; `dialogs::map_close_result` mapping unit-tested.
- [~] SKIP — Save failure during the close prompt keeps the tab open with the error visible. *Reason: interactive GUI.* Proxy: 05-02 close-state machine (`SavingThenClose`) unit-tested; error surfacing is visual.
- [~] SKIP — Open 50+ tabs; strip scrolls horizontally and clicks stay accurate. *Reason: interactive GUI stress.* No automated proxy (egui layout responsiveness).
- [~] SKIP — Windows note: the close prompt shows Yes/No/Cancel labels (rfd without common-controls-v6) with the "Save changes to {name}?" description. *Reason: interactive GUI; confirm acceptability.*

### File-change safety (05-03: SAVE-06, SAVE-07)

- [~] SKIP — Open a file, append externally, alt-tab back → banner "File changed on disk." within ~2 s or on focus. *Reason: interactive GUI + focus events.* Proxy: `external_change_poll_append_adopt_keeps_edits` PASS (poll Changed); banner rendering/focus-edge is UI.
- [~] SKIP — Clean doc + Reload → silent update; dirty doc + Reload → "Discard unsaved changes?"; Cancel keeps edits. *Reason: interactive GUI / native dialog.* Proxy: `save_conflict_reload_first_discards_local_edits` PASS (`reset_for_reload` re-baselines).
- [~] SKIP — Dirty doc + Keep editing → edits kept, unedited in-range regions show NEW content, line numbers re-index. *Reason: interactive GUI.* Proxy: `external_change_poll_append_adopt_keeps_edits` PASS (edit survives, new in-range bytes visible, index rebuilt in `adopt_external`).
- [~] SKIP — Ignore → banner gone; changing the file AGAIN re-banners. *Reason: interactive GUI.* Proxy: `doc::tests::ignore_external_suppresses_same_change_but_not_new_ones` PASS (05-03 unit).
- [~] SKIP — Dirty doc + Ctrl+S after an external change → conflict dialog; Save anyway / Reload first / Save As / Cancel; Save anyway result on disk contains the merge. *Reason: interactive GUI / native dialog.* Proxy: `save_conflict_save_anyway_merges` and `save_conflict_reload_first_discards_local_edits` PASS; button mapping unit-tested.
- [~] SKIP — Delete the open file → persistent "File unavailable: <path>", Save disabled with hover reason, Save As evacuates, no crash. *Reason: interactive GUI.* Proxy: `external_delete_path_gone_and_save_as_evacuates` PASS (path_gone, buffer kept, Save As writes); app-level menu gating unit-tested (`save_menu_enabled_gating`, `trigger_save_noops_while_path_gone`).
- [~] SKIP — Truncate to 0 bytes → no crash, clear error, Save As fails with a clear message, not a panic. *Reason: interactive GUI.* Proxy: `truncate_to_zero_no_crash_and_save_fails_cleanly` PASS.
- [~] SKIP — ≥ 1 GB sparse file: external touch → UI responsive, RAM flat (metadata-only poll). *Reason: interactive GUI + memory sampling.* Footprint run used a 20 GiB sparse file and the app started/held it at 70.4 MB settled working set; the poll itself is a single `metadata()` syscall (unit-tested).
- [~] SKIP — Windows note: the conflict dialog shows Yes/No/Cancel labels (rfd limit); confirm acceptable or revisit with a manifest. *Reason: interactive GUI.*

## Footprint measurements

Full details appended to `docs/measurements.md` → "## Phase 5 (encoding/tabs/safety)".

| Metric | Value | Budget | Verdict |
|--------|-------|--------|---------|
| Stripped binary size | **6.40 MB** (6,711,808 B) | ≤ 10 MB CI gate / 15 MB project | **PASS** (+0.39 MB over Phase 4 from `encoding_rs` + `chardetng`) |
| Startup median (5 runs, warm) | **241.9 ms** (run 2: 259.1 ms) | ≤ 300 ms gate | **PASS** |
| Startup max / cold-ish first run | 516.8 ms (run 2 max: 264.2 ms) | report-only | — |
| In-app startup median | 232.0 ms (run 2: 248.0 ms) | — | — |
| Idle footprint (settled working set, +20…+30 s) | **70.4 MB** (run 2: 72.3 MB) | ≤ 70 MB | **MARGINAL OVERAGE** (0.6–3.3 %), documented |
| Idle peak incl. startup | 102.1 MB (run 2: 102.7 MB) | report-only | — |
| Idle private bytes | 67.6 MB (run 2: 69.3 MB) | report-only | — |
| Idle CPU | **0.00 %** | < 1 % | **PASS** |

File: 20 GiB sparse (`cargo xtask sparse`), default glow + bundled-mono build, `--runs 5`.
Commands: `cargo build --release -p whim`, `cargo xtask check-size --bin target/release/whim.exe --max-mb 15`, `cargo xtask measure --bin target/release/whim.exe --file target/measure/20g-p5.bin --runs 5`.

**Idle-RSS trade-off (not optimized, documented per plan):** Phase 5 adds only static codec and
chardetng model tables (~0.4 MB of binary) and per-document state; there is no per-file allocation
in the encoding path, and the 20 GiB file is still read lazily. The 70.4/72.3 MB settled working set
is within measurement drift of the toolkit+GL-driver floor (the earlier comparable-table bare-eframe
baseline was 57.4 MB and whim was 59.9 MB; the driver state has changed since). No Phase 5-specific
leak was found; re-measure at the next phase boundary and revisit the 70 MB line if it persists (the
existing Idle RAM isolation note already flags 70 MB as the edge of what egui/glow achieves here).

## Requirements coverage

| Requirement | Delivered by | Automated validation | Manual UAT |
|-------------|--------------|----------------------|------------|
| ENC-01 detection (BOM → UTF-8 → chardetng → Latin-1), status-bar label | 05-01 Tasks 1–2 | `detect_*` integration tests; `encoding::tests::detect_*` | Status-bar label display: SKIP |
| ENC-02 switch encoding / Convert & Save (progress, cancel) | 05-01 Tasks 6–7 | `convert_and_save_utf16_le_round_trips`; `start_convert_*` unit tests; convert-cancel unit test | Dropdown interaction: SKIP |
| ENC-03 EOL detect LF/CRLF/CR/Mixed + convert | 05-01 Task 3 | `detect_eol_styles`, `convert_and_save_eol_to_crlf`; `eol_bytes_for_*` unit | EOL dropdown: SKIP |
| ENC-04 codec-aware input, Enter, copy for UTF-8/16 + legacy | 05-01 Task 8 | `codec_round_trip_*`, `round_trip_edit_save_reopen_with_encode_input` | Typing/copy in GUI: SKIP |
| ENC-05 legacy multibyte (Shift-JIS/GBK/Big5/EUC), approximate jumps | 05-01 Tasks 2–4 | `detect_legacy_encodings`, `codec_round_trip_legacy`; `lineindex::tests::legacy_jump_is_estimated_then_exact` | Huge legacy file jump: SKIP |
| ENC-06 invalid bytes visible; bytes round-trip unchanged | 05-01 Task 5 | `encoding::tests::decode_bytes_invalid_does_not_panic`; `text`/`save` round-trip tests | Visual glyph: SKIP |
| OPEN-01 tabs (open/drag-drop/Ctrl+T, dirty `•`, close prompt, 50+) | 05-02 Tasks 1–5 | `tab_flow_*`, `tab_close_prompt_*`; 7 app tab-model unit tests; close mapping unit test | Full GUI workflow: SKIP |
| SAVE-06 external-change poll + Reload/Keep editing/Ignore + save conflict | 05-03 Tasks 1–5 | `external_change_poll_append_adopt_keeps_edits`, `save_conflict_*`; 7 doc change-tracking tests; app predicates | Banner, focus edge, native dialogs: SKIP |
| SAVE-07 delete/truncate degradation, Save gating, Save As evacuation | 05-03 Task 5 | `external_delete_path_gone_and_save_as_evacuates`, `truncate_to_zero_no_crash_and_save_fails_cleanly`; gating unit tests | Menu disabled state + visible error: SKIP |

## Deviations and known limitations

### This plan's deviations

1. **[Rule 3 – Blocking] Integration target root `tests/integration.rs` added.**
   Cargo auto-discovers only files directly under `tests/` (or directories with `main.rs`) as targets.
   `cargo test --test integration` therefore needs a `tests/integration` target root; it declares
   `#[path = "integration/encoding_tabs_safety.rs"] mod encoding_tabs_safety;`. The plan's
   `files_modified` listed only the module file; this second tiny file is required for the
   plan-specified test command to run.

2. **[Rule 2 – Test depth] Tab flows are validated at the per-document layer, not through `WhimApp`.**
   `Tab` and every tab method (`add_tab`/`close_tab`/`activate`) are private in `src/app.rs`, so an
   external integration crate cannot drive them. The suite models the tab list as `Vec<Doc>` and
   verifies the real per-tab save/dirty/close outcomes; the app-level tab strip, close state machine
   and native dialog mapping remain covered by the 05-02 unit tests plus the manual UAT checklist.
   No production API was widened just for tests.

3. **[Rule 3 – Environment] UTF-16 encode path exercised through `ConvertStream`.**
   The sandbox `encoding_rs` UTF-16 *encoder* is stubbed (documented in 05-01), while production uses
   `ConvertStream`'s hand-written code units. Integration tests produce UTF-16 fixtures with
   `ConvertStream` and assert against literal bytes, so they exercise the real production path.

4. **Manual UAT not executed (process limitation, not a code deviation).** See the status header:
   every GUI check is SKIP. Phase 5 is not fully signable until a human runs that checklist.

### Known limitations carried forward

- **Keep editing** rebases only original ranges already referenced by pieces; bytes appended past the
  old file length appear after a Reload, not on Keep editing (documented in 05-03 SUMMARY; asserted by
  `external_change_poll_append_adopt_keeps_edits`, which sees new in-range bytes + the surviving edit).
- **UTF-16 misaligned edits**: inserting at an offset inside a code unit, or deleting half a unit,
  leaves an unpaired surrogate half that displays as the visible replacement glyph and round-trips
  unchanged (ENC-06 behavior, 05-01 `encode_input` doc comment).
- **rfd 0.17.2 dialog shapes**: the close prompt and save-conflict prompt degrade to Yes/No/Cancel on
  Windows without a comctl32 v6 manifest; Save As remains reachable via Ctrl+Shift+S.
- **Idle RSS** is 0.6–3.3 % over the 70 MB budget on this machine (see Footprint).
- **Save/Save As contradiction in the UI-SPEC** was resolved in favor of non-destructive Save As
  staying enabled while `path_gone` (05-03 key decision).

## Sign-off

**Automated verification: PASSED** on 2026-12-05 — 261 tests (245 unit + 16 integration), clippy
`-D warnings` clean, `cargo fmt --check` clean, size gate PASS, startup/CPU PASS.

**Phase 5 cannot be declared fully verified yet:** the manual GUI UAT above is unexecuted (all items
`[~] SKIP`). Blocking item for release sign-off: a human executes the manual checklist (encoding
labels/dropdown/convert, tab strip + close prompts + 50-tab scroll, file-change banner/reload/keep/
ignore, save-conflict dialog, delete/truncate degradation, 20 GiB responsiveness).

**Phase 5 verified: PENDING HUMAN UAT** (automated portion complete 2026-12-05).
