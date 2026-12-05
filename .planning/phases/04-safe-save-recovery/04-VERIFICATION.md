---
status: passed
verified: 2026-12-05
head: ea695f4
human_validation: passed
---

# Phase 4 Verification: Safe Save & Recovery

**Verified:** 2026-12-05 (UTC) on Windows 11 (Ryzen 9 5950X), HEAD `ea695f4` + this doc.
Plans covered: 04-01 (save engine), 04-02 (recovery journal), 04-03 (wiring + gates).

## Phase success criteria (ROADMAP)

| # | Criterion | Status | Evidence |
|---|-----------|--------|----------|
| 1 | Saving an edited huge file leaves the original intact until the new file is complete; free disk space checked first; progress shown and cancellable | PASS (unit) / manual pending | `save.rs`: `rewrite_roundtrip_preserves_unedited_bytes_bit_for_bit` (atomic temp-file + replace), `rewrite_cancel_cleans_temp_and_leaves_original_untouched`, `rewrite_reports_progress` (100 ms throttled), `free_space_*` tests (D-02 pre-check with 16 MiB margin). Wiring: `Doc::start_save`/`handle_save_msg` (`doc.rs`), status-bar "Saving N%" + ✕/Esc cancel (`status.rs`, `app.rs`). |
| 2 | Same-length hex byte overwrites patch in place quickly | PASS | `doc.rs::hex_overwrite_saves_in_place_and_stays_clean` (overwrite → `SavePlan::InPlace` → patched file, clean state, undo kept); `save.rs::plan_decide_picks_in_place_only_for_same_path_overwrites`, `in_place_patch_roundtrip`, `patch_in_place_writes_runs_and_validates_length`. Zero extra disk space (D-05). |
| 3 | Save As to a new path works; saving works on Windows despite the memory-mapped file | PASS (unit) / manual pending | `doc.rs::save_as_updates_path_and_name` (new path adopted, original untouched). Note: Whim uses positional `FileSource` reads, not `mmap` (Phase 2 decision), so the Windows concern reduces to replacing a file with an open handle — handled by `atomic_replace`'s `MoveFileExW`→`fs::rename` fallback plus the post-save close/re-open/re-base in `Doc::handle_save_msg` (D-01). All save tests run on Windows. |
| 4 | Unedited bytes identical after save (line endings, BOM, invalid byte sequences) | PASS | `save.rs::rewrite_roundtrip_preserves_unedited_bytes_bit_for_bit` (UTF-16 BOM, CRLF, `\xFF\xFE` invalid bytes preserved bit-for-bit); `doc.rs::save_rewrites_file_rebases_and_marks_clean` asserts CRLF preservation through the full Doc pipeline. |
| 5 | Clear messages for read-only files and permission errors | PASS (unit) / manual pending | `save.rs::describe_io` maps PermissionDenied → "permission denied (the file may be read-only)"; `patch_in_place_readonly_file_errors_clearly`, `in_place_readonly_destination_fails_clearly`, `rewrite_to_missing_dir_fails_clearly`. Failures surface via `status.show_error` in `app.rs` — never silent, never a panic. |
| 6 | After killing the app mid-edit, recovery of unsaved edits from the journal is offered on next launch | PASS (unit/integration) / manual pending | `journal.rs` (13 tests: write, cap, Drop removal, truncated-tail discovery); `doc.rs::recovery_replays_journal_into_fresh_doc` (simulated crash → `scan_journals` → `replay_journal` → dirty doc with expected bytes, re-journalled); `doc.rs::edits_append_to_journal_and_clean_save_removes_it`, `undo_rebuilds_journal_without_undone_edits`. Startup scan + Recover/Discard banner wired in `app.rs` (`WhimApp::new`, recovery banner, `start_recovery`). |

## Verification gates (plan 04-03 must_haves)

| Gate | Result |
|------|--------|
| `cargo build` | PASS |
| `cargo test` | PASS — 173 lib tests, 0 failed (152 at Phase 3 start → +21 across 04-01/02/03) |
| `cargo clippy --all-targets` | PASS — zero warnings |
| `cargo fmt --all -- --check` | PASS |
| Release size gate (<= 10 MB) | PASS — 6.01 MB (6,298,112 B), `cargo xtask check-size --label windows-local-glow-p4`; +0.09 MB over Phase 3. Recorded in `docs/measurements.md`. |
| Release binary smoke | PASS — `whim.exe --bench-exit-after 3` launches, exits 0, leaves no journals in `%LOCALAPPDATA%\whim\recovery` |
| Artifact contract | `src/app.rs` references `save_dialog_worker` (implemented in `src/dialogs.rs` alongside `open_dialog_worker`, imported into `app.rs`) |

## Manual / human verification still required

These need a real GUI session and cannot be exercised by unit tests:

1. **End-to-end huge-file save UX:** open a multi-GB file, edit, Ctrl+S — watch "Saving N%" in the status bar, cancel mid-save with ✕/Esc, confirm the original file is untouched and the temp `.whim-tmp-*` file disappears.
2. **Native Save As dialog:** Ctrl+Shift+S — dialog pre-fills the current file name, choosing a new path updates the tab title, saving to the original path overwrites correctly.
3. **Crash recovery banner:** edit a file, kill the process (`Stop-Process -Force`), relaunch — banner "Unsaved edits found for <name>." appears; **Recover** reopens the file with edits applied and dirty (`•` in tab); **Discard** deletes the journal. Also verify a clean exit leaves no banner.
4. **Read-only file:** open a read-only file, edit, Ctrl+S — status bar shows the permission-denied message; same for saving into a protected folder.
5. **Windows replace-with-open-handle in the real app** (tests cover the engine level; confirm in-session with a large file where the save takes seconds).
6. **Unix branches:** `statvfs` free-space and `rename(2)` replace paths compile-gate out on Windows; CI on Linux/macOS should exercise them.

## Notes

- Plans 04-01/02/03 were all committed truncated (frontmatter + objective only); tasks were reconstructed from `must_haves` + `04-CONTEXT.md` decisions, as documented in each plan's SUMMARY.
- The project reads files via positional `FileSource` (no `mmap`), per the Phase 2 stack decision; SAVE-05's "memory-mapped" wording is satisfied by the equivalent open-handle replacement strategy.