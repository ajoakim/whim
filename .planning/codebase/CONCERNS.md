# Codebase Concerns

**Analysis date:** 2026-12-07 (Plan 9 truth pass).

**Current status:** the workspace builds and the test suite passes. `src/search.rs`, `src/replace.rs`, the Markdown renderer, table previews and the vendored Mermaid crate are committed. The remaining gaps are user-facing Phase 6 UI/tail work, syntax highlighting, Phase 8 distribution/integration, and several hardening and verification gaps listed below.

There is no `memmap2` dependency. Storage is positional `FileSource` reads plus a bounded LRU chunk cache, with a B-tree piece table for edits.

## Missing or partial features

**Phase 6 — search/replace UI and tail (high):**
- The streaming search engine (`src/search.rs`) and one-undo replace transaction (`src/replace.rs`, `Doc::apply_replace_plan`) are implemented and tested, but no panel, F3/Shift+F3 navigation, Replace UI or tail mode is wired into `src/app.rs`.
- Search-match marking (SRCH-06) and find-in-preview behavior are also absent.
- Files: `src/app.rs`, `src/status.rs`, planned `src/view/searchpanel.rs`, `src/doc.rs` tail state.
- Impact: 2,639 lines of search/replace engine are unreachable from the window; users cannot find/replace or follow growing logs.

**ENC-02 / encoding preference (high):**
- Selecting an encoding arms **Convert & Save** only; there is no in-place **Re-interpret as** action. A misdetected file must be rewritten to be read, contrary to the file-safety posture.
- `Config.default_encoding` is written by the status menu but `open::open_blocking` never reads it, so the saved default has no effect on new opens.
- Files: `src/app.rs` (encoding menu), `src/config.rs`, `src/open.rs`, `src/doc.rs`.
- Impact: downloaded-file misdetection either rewrites the original or requires manual conversion; the preference UI is misleading.
- Fix: add `Doc::reinterpret(Encoding)` (swap codec/EOL/index alignment/caches without writing bytes), split Re-interpret from Convert & Save, and pass `Config` into the open pipeline as a low-confidence fallback.

**Syntax highlighting (medium):**
- No viewport highlighter, large-file disablement or fenced-code highlighting exists. `src/syntax.rs` is a size probe only, behind a non-default `syntax` feature.
- The measured probe is 14.60 MiB against the 15 MiB gate, leaving 0.40 MiB for the real Plan 4 integration.
- Files: `src/syntax.rs`, `src/view/textview.rs`, `src/markdown.rs`.
- Impact: the editor remains visually flat; Plan 4 must fit a tight budget or curate the syntax set.

**Phase 8 — distribution/default-app behavior (high):**
- No Windows/Linux release artifacts, tags or releases; CI publishes only the macOS arm64 zip.
- No single-instance forwarding, file associations, recent-files list, session restore, theme/font preferences or macOS Apple Events.
- Files: `.github/workflows/ci.yml`, `src/main.rs`, planned `src/instance.rs`, `src/config.rs`.
- Impact: Windows/Linux users must build from source; double-click/open-with and second-launch tab forwarding do not work.

## Known bugs / fragile behavior

**Journal replay applies out-of-range records at EOF:**
- `Doc::replay_journal` calls the interactive `apply_edit` path, which defensively clamps offsets to the document length. A corrupt journal with `offset + old_len > base_len` can therefore apply at EOF instead of being rejected.
- Files: `src/doc.rs` (`replay_journal`, `apply_edit`), `src/journal.rs`.
- Impact: hostile/corrupt recovery data can produce surprising bytes instead of a quarantined session.
- Fix: validate `offset.checked_add(old_len) <= base_len`, ordering and overflow before replay; reject the whole journal on mismatch and resurface it. Keep the clamp for interactive edits.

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
- `journal.rs` bounds path/payload lengths by `JOURNAL_CAP`, tolerates truncated tails, and skips corrupt headers without panicking. The replay offset validation gap above remains the main risk; add a fuzz target and validate before applying.

**Predictable sibling temp names during save:**
- `src/save.rs` uses `.whim-tmp-<pid>-<n>` with `create_new(true)`, refusing existing files/symlinks. Keep `create_new`; consider random suffixes for shared directories.

**File identity checks are advisory:**
- `(len, modified)` can miss a same-length, same-mtime external change. Fresh probes and an open-handle re-check narrow the TOCTOU window; a content fingerprint for in-place saves remains a queued hardening idea.

**No network, credentials or telemetry:**
- CI uses `contents: read` and `persist-credentials: false`; the app has no update/analytics endpoints. Preserve this posture.

## Performance / scaling

- Phase 5 measured settled idle footprint at **70.4/72.3 MB**, marginally over the 70 MB budget; peak including startup is ~102 MB. The bare eframe/GL floor dominates. Re-measure at the next phase boundary.
- Warm startup is **241.9 ms** (second run 259.1 ms), under the 300 ms Phase 1 gate but above the ~200 ms project target.
- Line-index memory is ~128 KiB per GiB (one `u64` per 64 KiB block); exact offsets are available only for the indexed prefix, with estimates before that.
- The piece table's add buffer grows with inserted bytes; undo is capped at 64 MiB/1,000 entries. Copy is capped at 16 MiB immediate/256 MiB hard; journal at 64 MiB.
- Baseline sizes: Linux default **12.59 MiB**, Windows **9.63 MiB**, Linux no-Parquet **9.92 MiB**, syntax probe **14.60 MiB**. The hard gate is 15 MiB.

## Test coverage gaps

- **GUI flows (high):** menus, tab strip, dialogs, drag/drop, shortcuts, encoding dropdowns, recovery banners and the upcoming search panel are not exercised by a headless UI harness; Phase 5 manual UAT was SKIP.
- **Search/replace/tail UI (high):** engine tests exist, but navigation/replace/tail UI and cross-module integration wait on 06-03…06-06.
- **Fuzzing (medium):** no `cargo-fuzz` targets for Mermaid, Parquet, config JSON or journal parsing; hostile fixtures are limited to unit cases.
- **Save faults/real crash (medium):** see Known bugs; fault injection and a kill/relaunch test are missing.
- **OS integration (medium):** no tests for single-instance forwarding, associations, Apple Events or Windows handle replacement in a real GUI.
- **Performance (low):** only a few absolute thresholds, no per-commit first-page/jump/search/scroll baseline.

## Architecture / maintenance

**Large controller modules:** `src/app.rs` 3,437 lines, `src/doc.rs` 3,812, `src/markdown.rs` 3,573, `src/view/textview.rs` 1,852, `src/search.rs` 1,990, `src/lineindex.rs` 1,197, `src/save.rs` 1,186, `src/piecetable.rs` 1,017, `src/table.rs` 1,052. Extract cohesive submodules only with behavior-preserving tests; the upcoming Phase 6 UI should not make `app.rs` less reviewable.

**Vendored Mermaid fork:** `vendor/egui-mermaid` is ~4,153 lines with four production `unwrap`/`expect` sites and no upstream pin, patch file or isolated CI job. Plan 10 owns `UPSTREAM.md`, an isolated job and per-diagram conformance tests. Do not rebase egui without a green app build and conformance suite.

**Hand-written persistence:** `config.rs` (JSON) and `journal.rs` (binary frames) are intentionally dependency-light; keep versioned round-trip/corruption tests and add fuzz seeds before changing formats.

**Planning artifacts now reconciled:** README, REQUIREMENTS, ROADMAP, STATE and the Phase 5/6/7/8 summaries were refreshed on 2026-12-07. The current implementation uses positional reads, not mmap; older phase plans and research documents retain historical wording and are not current design guidance.

## Workspace hygiene

- The earlier root `nul` artifact is gone.
- `package.json`/`package-lock.json` remain as ignored local scratch files; `node_modules` is not part of the build. Do not commit them.
- The seven icon assets are modified in the working tree from the earlier icon task and are not part of Plan 1/Plan 9.
