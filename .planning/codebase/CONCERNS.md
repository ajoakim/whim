# Codebase Concerns

**Analysis date:** 2026-12-10 (truth pass after the re-interpret guard work).

**Current status:** the workspace builds and the test suite passes. Search, replace, tail mode, syntax highlighting, the Markdown renderer, table previews, the vendored Mermaid crate, single instance, file associations and session restore are committed and wired. The remaining gaps are manual GUI verification, macOS "Open with", a few preferences, and the hardening items listed below.

There is no `memmap2` dependency. Storage is positional `FileSource` reads plus a bounded LRU chunk cache, with a B-tree piece table for edits.

## Missing or partial features

**Encoding preference (low):**
- In-place **Re-interpret as** ships next to **Convert & Save**. Re-interpret changes the view only and keeps the file bytes. Convert & Save rewrites the bytes.
- The configured default encoding is read by the open pipeline (`encoding::detect_with_default`, covered by `opening_tab_uses_configured_default_encoding`).
- A per-file choice is stored for the exact path (`Config::encoding_override`, bounded at 64 entries) and applied after the open completes. Renaming or moving the file loses the choice.
- Files: `src/app.rs` (encoding menu), `src/config.rs`, `src/open.rs`, `src/doc.rs`.
- Diagnostics: View > Show codec marker names the codec of the painted rows in every build, and Help > Copy diagnostics copies codec, size, EOL and the first 32 bytes. `examples/replay.rs` prints the same evidence from a file path.

**Preferences (low):**
- Theme, interface scale and an editor font size (text view only) ship under Settings. There is no recent-files menu (recent paths appear under Settings → Files).
- Files: `src/app.rs` (Settings), `src/config.rs`, `src/fonts.rs`.
- Impact: the hex and Markdown views do not follow the font size, and recents need two more clicks.

**macOS integration (high):**
- Windows and Linux association registration ships (`src/assoc.rs`), and a second launch forwards paths to the running window (`src/instance.rs`).
- macOS "Open with" does not work: Finder sends files as Apple Events, not argv.
- Impact: macOS users must drag files onto the window or open them from a terminal.
- Fix: add an Apple Event or `objc2` delegate hook, test it on a real Mac, and keep it out of the build until the test exists.

## Known bugs / fragile behavior

**Journal replay validation (closed):**
- `journal::validate_journal` rejects overflow and out-of-range `offset`/`old_len`, and `Doc::replay_journal_checked` validates the whole journal before the first edit. A hostile record leaves the buffer, undo and dirty state untouched and the journal is kept for inspection. Interactive `apply_edit` keeps its clamp on purpose.

**"Keep editing" does not ingest appended bytes until Reload:**
- When a file grows externally and the user chooses Keep editing, the buffer re-bases onto the new identity but bytes appended beyond the old length are not visible until Reload.
- Files: `src/doc.rs` (`adopt_external`), `src/app.rs`.
- Impact: an editor can show stale trailing content after a save conflict; documented in the Phase 5 verification.
- Fix: confirm the intended UX or append the new range during rebase.

**Real crash-recovery UAT is missing:**
- Journal tests simulate records/replay and the startup banner is wired, but no test kills the process (`kill -9`/`taskkill /F`) and relaunches to prove the real path.
- Files: `src/journal.rs`, `src/doc.rs`, `src/app.rs`.
- Impact: SAVE-09's automated replay is strong, but the end-to-end promise is not fully verified.

**Save failure injection is missing:**
- No tests force disk-full during temp write, permission loss before rename, a crash between `sync_all` and replace, or a Windows sharing violation in the real app.
- Files: `src/save.rs`.
- Impact: SAVE-01/08 edge cases can regress without a failing test.
- Fix: add a test-only fault hook and targeted tests; do not add a production env backdoor.

## Security considerations

**Untrusted Markdown rendering:**
- Markdown is now implemented. Raw HTML is inert text, images are alt-text placeholders with no network/file fetch, and only bounded `http(s)`/`mailto` links are clickable; tests cover malicious fixtures. Preserve this posture when adding syntax highlighting or local images.

**Recovery journal parsing/replay:**
- `journal.rs` bounds path/payload lengths by `JOURNAL_CAP`, tolerates truncated tails, and skips corrupt headers without panicking. Replay is validated before the first edit (see above); the `journal` fuzz target exercises the parser, so add replay-order cases when the format changes.

**Predictable sibling temp names during save:**
- `src/save.rs` uses `.whim-tmp-<pid>-<n>` with `create_new(true)`, refusing existing files/symlinks. Keep `create_new`; consider random suffixes for shared directories.

**File identity checks are advisory:**
- `(len, modified)` can miss a same-length, same-mtime external change. Fresh probes and an open-handle re-check narrow the TOCTOU window; a content fingerprint for in-place saves remains a queued hardening idea.

**No network, credentials or telemetry:**
- CI uses `contents: read` and `persist-credentials: false`; the app has no update/analytics endpoints. Preserve this posture.

## Performance / scaling

- Phase 6 measured settled idle footprint at **70.1 MB**, 0.1 MB over the 70 MB budget; peak including startup is 96.9 MB. The bare eframe/GL floor dominates. Re-measure before packaging.
- Warm startup is **292.5 ms**, under the 300 ms gate with 7.5 ms of headroom and above the ~200 ms project target.
- Line-index memory is ~128 KiB per GiB (one `u64` per 64 KiB block); exact offsets are available only for the indexed prefix, with estimates before that.
- The piece table's add buffer grows with inserted bytes; undo is capped at 64 MiB/1,000 entries. Copy is capped at 16 MiB immediate/256 MiB hard; journal at 64 MiB.
- Baseline sizes: Linux default with syntax **14.92 MiB** (85,680 B under the 15 MiB gate), Windows **10.27 MiB** at `opt-level = "s"`, Linux no-Parquet **9.92 MiB**. The hard gate is 15 MiB.

## Test coverage gaps

- **GUI flows (high):** menus, tab strip, dialogs, drag/drop, shortcuts, encoding dropdowns, recovery banners and the search panel are not exercised by a headless UI harness; Phase 5 and Phase 6 manual UAT was SKIP. `docs/uat-checklist.md` lists the manual checks, including the re-interpret case.
- **Search/replace/tail UI (medium):** engine and panel tests exist, but the interactive paths (F3 wrap, Replace All progress, tail follow chip) are only covered by unit tests around their state, not by a headless window.
- **Fuzzing (low):** `fuzz/fuzz_targets/{config,journal,mermaid,parquet}.rs` exist with checked-in corpora and run on pull requests and a nightly schedule. Add a target for any new parser.
- **Save faults/real crash (medium):** see Known bugs; fault injection and a kill/relaunch test are missing.
- **OS integration (medium):** no tests for single-instance forwarding, associations, Apple Events or Windows handle replacement in a real GUI.
- **Performance (low):** only a few absolute thresholds, no per-commit first-page/jump/search/scroll baseline.

## Architecture / maintenance

**Large controller modules:** `src/app.rs` and the other large modules keep growing. Extract cohesive submodules only with behavior-preserving tests.

**Background results use one codec rule:** every worker result (line index, copy, replace, Parquet) is wrapped in `Stamped<T>` (`src/encoding.rs`). The value is private, so `Doc::accept` is the only reader and a worker cannot hand over a bare result. The table and Markdown caches keep a `CodecStamp` beside the value and go through `Doc::accepts`. If the check is removed, the four guard tests in `src/doc.rs` and `src/lineindex.rs` fail. A new background job must wrap its result and read it through `Doc`. Re-interpret also cancels and clears search results for the tab.

**Vendored Mermaid fork:** `vendor/egui-mermaid` is ~4,153 lines with four production `unwrap`/`expect` sites and no upstream pin, patch file or isolated CI job. Plan 10 owns `UPSTREAM.md`, an isolated job and per-diagram conformance tests. Do not rebase egui without a green app build and conformance suite.

**Hand-written persistence:** `config.rs` (JSON) and `journal.rs` (binary frames) are intentionally dependency-light; keep versioned round-trip/corruption tests and add fuzz seeds before changing formats.

**Planning artifacts now reconciled:** README, ROADMAP, STATE and this file were refreshed on 2026-12-10 to match the shipped encoding interface, fuzz targets and Phase 8 slices. The current implementation uses positional reads, not mmap; older phase plans and research documents retain historical wording and are not current design guidance.

## Workspace hygiene

- The earlier root `nul` artifact is gone.
- `package.json`/`package-lock.json` remain as ignored local scratch files; `node_modules` is not part of the build. Do not commit them.
- The icon assets are committed; no asset is left modified in the working tree.
