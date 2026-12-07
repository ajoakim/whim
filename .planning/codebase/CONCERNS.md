# Codebase Concerns

**Analysis Date:** 2026-12-06

**Current blocker (2026-12-06):** The working tree does not compile — `src/lib.rs` declares `pub mod search;` but `src/search.rs` is missing (half-applied, uncommitted Phase 6 work). Finish plan 06-01 Task 2 or ask before reverting; details under Known Bugs.

## Tech Debt

**Planning artifacts contradict each other and the code:**
- Issue: `README.md` still says "Current state (Phase 1: toolkit and footprint gate)" and that Whim "cannot edit, save, search or open files from a dialog yet", while Phases 2–5 are marked complete and editing/saving/dialogs/tabs exist. `.planning/REQUIREMENTS.md` leaves SAVE-01…05, 08, 09 unchecked and `Pending` in traceability even though Phase 4 is complete. `.planning/ROADMAP.md` marks Phase 6 plans `[x]` and says "Phase 6 Status: ✅ Complete (plans created, ready to execute)" while the progress table says `0/6 Planned`; `.planning/PHASE-6-SUMMARY.md` is the literal text "Placeholder for summary once executed." `.planning/STATE.md` says Phase 5 is `EXECUTING` with manual UAT pending while ROADMAP marks Phase 5 complete.
- Files: `README.md`, `.planning/REQUIREMENTS.md`, `.planning/ROADMAP.md`, `.planning/STATE.md`, `.planning/PHASE-6-SUMMARY.md`, `.planning/phases/06-search-replace-tail/`
- Impact: every downstream GSD command (`plan-phase`, `execute-phase`, progress reporting) reads these as truth; requirement coverage looks worse than reality, and Phase 6 looks executed when its code is absent. Phase 5's ENC-02 is only partially delivered (see Known Bugs), so the ROADMAP's Phase 5 "complete" claim also needs qualification.
- Fix approach: reconcile status after the build is restored — check off the Phase 4 SAVE requirements with evidence, mark Phase 6 plans as planned (not executed) until summaries exist, update STATE to Phase 5 complete-with-known-gaps/pending UAT or Phase 6 planning, and refresh README to the current feature set.

**Architecture documentation drift (mmap vs positional reads):**
- Issue: `CLAUDE.md`, `.planning/PROJECT.md` and `.planning/research/STACK.md` describe an mmap-backed buffer (`memmap2`), but the implementation deliberately removed mmap in Phase 2 (`docs/measurements.md` notes "down from 100.5 MB in Phase 1 after removing mmap"). `src/filesource.rs` uses positional `read_at`/`seek_read` with a bounded LRU cache, and `Cargo.toml` has no `memmap2`.
- Files: `CLAUDE.md`, `.planning/PROJECT.md`, `.planning/research/STACK.md`, `README.md:16,33,97`, `.planning/REQUIREMENTS.md:36`, `src/filesource.rs`, `Cargo.toml`, `docs/measurements.md`
- Impact: new contributors and planning agents may design against the wrong memory model (e.g. expecting SIGBUS handling) and re-add a dependency the project intentionally dropped.
- Fix approach: state the actual model — "positional reads + LRU, no mmap, identity-checked reads" — in `CLAUDE.md`, `PROJECT.md` and a refreshed codebase architecture doc; keep the old research doc as historical.

**Very large controller/model modules:**
- Issue: `src/app.rs` is 2,785 lines, `src/doc.rs` 1,872, `src/view/textview.rs` 1,852, `src/lineindex.rs` 1,197, `src/save.rs` 1,186, `src/piecetable.rs` 1,017. Much of the app's state machine (tabs, dialogs, recovery, polling, workers) lives in one file.
- Files: `src/app.rs`, `src/doc.rs`, `src/view/textview.rs`, `src/lineindex.rs`, `src/save.rs`, `src/piecetable.rs`
- Impact: high merge-conflict surface, harder review, and tests for app-level flows are limited to what can be constructed without an egui frame.
- Fix approach: extract cohesive submodules (e.g. `app/tabs.rs`, `app/dialogs_state.rs`, `doc/save.rs`) without changing behavior; add app-level tests at the extracted seams.

**Hand-rolled persistence formats:**
- Issue: `src/config.rs` parses/writes a tiny JSON object by hand (no serde), and `src/journal.rs` defines a custom binary journal format (magic/version/path/file length/mtime + length-prefixed records).
- Files: `src/config.rs`, `src/journal.rs`
- Impact: small binary (intentional), but format changes require manual compatibility handling; only hand-written corruption tests protect the parsers.
- Fix approach: keep the formats, but add versioned round-trip tests and fuzz targets for both parsers before changing either format.

**Workspace hygiene:**
- Issue: a 0-byte `nul` file (Windows `> nul` artifact) sits at the repo root; an unrelated JS toolchain (`package.json`, `package-lock.json`, `node_modules/`, dependency `@omniroute/opencode-provider`) is untracked and **not** covered by `.gitignore`.
- Files: `nul`, `package.json`, `package-lock.json`, `node_modules/`, `.gitignore`
- Impact: `git status` is noisy; `node_modules` could be committed accidentally; `nul` can confuse Windows shell redirection.
- Fix approach: delete `nul`; remove the unused JS files or add them to `.gitignore` if intentionally kept.

## Known Bugs

**"Set as default" encoding preference has no effect:**
- Symptoms: choosing an encoding and clicking **Set as default** writes `<config>/whim/config.json`, but the preference is never read, so opening a file still uses detection after restart. `config::load()` / `Config::default_encoding()` have no callers outside `src/config.rs` tests, and `open::open_blocking` never consults config.
- Files: `src/app.rs:2201-2204`, `src/config.rs:123-153`, `src/open.rs:83`
- Trigger: set a default encoding, restart, open a file.
- Workaround: pick the encoding per file (currently only via Convert & Save). Fix: load `Config` in `WhimApp::new` and use it as a low-confidence fallback in the open pipeline, or remove the action until it is wired.

**Encoding switch cannot re-interpret without rewriting (ENC-02 gap):**
- Symptoms: selecting an encoding in the status-bar menu only arms a "Convert & Save as …" offer and a streaming rewrite (`src/app.rs:2179-2196`); the view is never reinterpreted in place, although ENC-02 asks for switching the interpretation and the Phase 5 plan promised a "Re-interpret only" choice.
- Files: `src/app.rs`, `.planning/phases/05-encoding-tabs-file-change-safety/05-01-PLAN.md:302`
- Trigger: open a misdetected file and choose the correct encoding.
- Workaround: Convert & Save rewrites the file. Fix: add a re-interpret action that swaps `Doc::encoding` and re-detects EOL/index alignment without touching bytes, plus an integration test.

**Build failure: missing `src/search.rs`:**
- Symptoms: `cargo check`, `cargo build`, `cargo test` and `cargo clippy` all fail with `E0583` at `src/lib.rs:26`.
- Files: `src/lib.rs`, `Cargo.toml`, `Cargo.lock`
- Trigger: any build of the current working tree (verified 2026-12-06).
- Workaround: none in-tree; implement `src/search.rs` or ask before reverting the user's uncommitted module/dependency edits.
- Notes: the uncommitted `Cargo.toml` also pulls `regex 1.13.2`, `regex-automata 0.4.19`, `regex-syntax 0.8.12` and `aho-corasick 1.1.5` into `Cargo.lock` on the next build. Plan 06-01 Task 1's acceptance requires `cargo build` to pass before Task 2 creates the file, so treat Tasks 1 and 2 as one atomic change.

**Manifest typo `default-parameters`:**
- Symptoms: Cargo warning `unused manifest key: dependencies.egui_system_font_provider.default-parameters`; dependency defaults are enabled instead of disabled.
- Files: `Cargo.toml`
- Trigger: every build/check.
- Workaround: fix the key to `default-features`; the uncommitted `Cargo.toml` changed `default-features = false` to `default-parameters = false`, and Cargo ignores the unknown key, so default features are enabled.

**Phase 5 "Keep editing" does not ingest appended bytes until reload:**
- Symptoms: when a file grows externally and the user chooses "Keep editing", the buffer rebases onto the new identity but bytes appended beyond the old file length are not visible until a Reload (recorded as an open UAT question in `.planning/STATE.md` and Phase 5 plan 03).
- Files: `src/doc.rs` (`adopt_external`), `src/app.rs` (save-conflict/banner handling)
- Trigger: append to an open file from another process, then "Keep editing".
- Workaround: use Reload. Fix/confirm the intended UX in the Phase 5 UAT sign-off.

## Security Considerations

**Untrusted file content and future Markdown rendering:**
- Risk: the editor is explicitly for downloaded/untrusted files. Markdown rendering (Phase 7) must not execute raw HTML, load remote images, or allow unsafe link schemes; otherwise a crafted `.md` becomes a local content-execution/network surface.
- Files: planned `VIEW-02` work; currently no Markdown code exists.
- Current mitigation: none needed yet — no HTML/webview/network code.
- Recommendations: when implementing Phase 7, default remote images off, sanitize/deny raw HTML and non-`http(s)` links, and add tests with malicious fixtures.

**Recovery journal parsing from a user-writable directory:**
- Risk: a malformed or hostile journal could cause huge allocations or panics at startup.
- Files: `src/journal.rs` (`parse_journal_file`, `read_record`)
- Current mitigation: path length and record `new_len` are bounded by `JOURNAL_CAP` (64 MiB); truncated/corrupt tails stop parsing; invalid headers are skipped; the parser returns `None` instead of panicking on malformed input, and corruption cases are unit-tested.
- Recommendations: add a fuzz target; consider validating `old_len`/`offset` against the base file length before replaying (currently replay applies records and the base-file identity note is advisory).

**Predictable sibling temp file names during save:**
- Risk: another local process could pre-create `.whim-tmp-<pid>-<n>` or a symlink in the destination directory.
- Files: `src/save.rs` (`temp_path_for`, `create_new(true)`)
- Current mitigation: `create_new` refuses an existing file/symlink; temp lives in the destination directory so the final replace stays on one filesystem.
- Recommendations: keep `create_new`; consider random suffixes if the target directory is shared.

**File identity checks are advisory:**
- Risk: `(len, modified)` can miss a same-length, same-mtime external change; in-place patching and "Keep editing" could overwrite unseen content.
- Files: `src/filesource.rs` (`FileIdentity`, `probe_identity`), `src/save.rs` (`patch_in_place`), `src/doc.rs` (`adopt_external`)
- Current mitigation: fresh probes before save, identity re-check through the open handle before in-place writes (narrows TOCTOU), external-change banner, and atomic rewrite for non-patch saves.
- Recommendations: document the residual window; consider a content hash for in-place saves if the risk is unacceptable.

**No network, no credentials, no telemetry:**
- Risk: none currently; CI uses only `contents: read` and `persist-credentials: false`.
- Files: `.github/workflows/ci.yml`, `src/`
- Recommendations: preserve this posture; do not add update/analytics endpoints without an explicit project decision.

## Performance Bottlenecks

**Idle footprint sits at/over the 70 MB budget:**
- Problem: Phase 5 measured 70.4 MB (run 1) and 72.3 MB (run 2) settled working set against the 70 MB budget; peak including startup is ~102 MB.
- Files: `src/app.rs`, `src/doc.rs`, `src/filesource.rs`, `src/view/textview.rs`; evidence in `docs/measurements.md`
- Cause: eframe/egui + GPU driver floor dominates (bare eframe baseline ~57–64 MB); Phase 5 added static codec/model tables (`encoding_rs`, `chardetng`), not per-file allocations. The 20 GiB file adds no measurable working set.
- Improvement path: re-measure at the next phase boundary; if it stays over, either justify a budget adjustment (the project already moved 60 → 70 MB) or reduce the toolkit/driver floor (not feasible with egui/glow on this machine).

**Warm startup is above the ~200 ms project target:**
- Problem: Phase 5 median 241.9 ms (second run 259.1 ms) on the local machine; the Phase 1 gate is 300 ms and project target is ~200 ms cold.
- Files: `src/main.rs`, `src/app.rs`, `src/fonts.rs`, `src/theme.rs`
- Cause: eframe/glow initialization and font/atlas setup; the bundled mono font is 0.26 MB and lazy system-font fallback avoids enumeration for ASCII files.
- Improvement path: measure cold start separately, keep font loading lazy, and avoid adding startup-time work (the Phase 6 search engine should stay lazy).

**Line-index memory scales with file size:**
- Problem: one `u64` per 64 KiB block ≈ 128 KiB per GiB (≈2.5 MiB for 20 GiB); indexing 4 MiB reads per batch continues in the background.
- Files: `src/lineindex.rs`
- Cause: deliberate design (never one offset per line); exactness is limited to the indexed prefix.
- Improvement path: accept for v1; if index memory matters, increase block size at the cost of estimate granularity.

**Unbounded add buffer and undo growth by edit volume:**
- Problem: the piece table's add buffer grows with inserted bytes; undo is capped at 64 MiB/1,000 entries but the add buffer is not capped.
- Files: `src/piecetable.rs`, `src/undo.rs`, `src/doc.rs`
- Cause: by-design "RAM grows with edits, not file size".
- Improvement path: document the practical edit-size ceiling; consider compaction/checkpointing only if real workloads hit it.

**Copy/journal caps are intentional stops, not bugs:**
- Copy is limited to 16 MiB immediate / 256 MiB hard cap; the journal is capped at 64 MiB. Large operations above the caps fail or stop with a user-visible message.
- Files: `src/copy.rs`, `src/journal.rs`

## Fragile Areas

**B-tree piece table:**
- Files: `src/piecetable.rs`
- Why fragile: weight-balanced tree rotations/splits/merges plus add-buffer indexing; an invariant bug corrupts every view and save.
- Safe modification: change one operation at a time, keep the `random_edits_match_vec_reference` differential test and the 20 GiB zero-read test passing; add snapshot comparisons.
- Test coverage: 10 unit tests including random differential and huge virtual source; no fuzzing.

**Worker generations and per-tab state cleanup:**
- Files: `src/app.rs` (`PendingOpen`, `PendingReload`, `ClosePrompt`, `SaveConflictPending`, `drain_workers`, `close_tab`), `src/doc.rs`, `src/open.rs`, `src/save.rs`
- Why fragile: results can arrive after a tab closes, a reload supersedes an open, or a save gates a close; each path must clear or re-surface state (recovery sessions, replay tabs, dialogs).
- Safe modification: preserve generation checks and the close-tab cleanup invariants; add a test for every new pending state.
- Test coverage: 12 app tests cover tabs/close/open generation; recovery/reload/save-conflict paths are mostly integration-tested at the document layer, not the UI.

**Windows atomic replace with open handles:**
- Files: `src/save.rs` (`atomic_replace`, `patch_in_place`)
- Why fragile: the `FileSource`/snapshot may still hold the destination open; `MoveFileExW` can fail with sharing violations and fall back to `std::fs::rename`, which retries via `SetFileInformationByHandle`; read-only attributes and permissions change the error path.
- Safe modification: keep the drop-handles-before-replace ordering; test on Windows with an open `Doc` and with read-only files.
- Test coverage: unit tests for plan/identity/error mapping; CI runs on Windows, but no explicit open-handle replace test was found.

**Encoding conversion across chunk boundaries:**
- Files: `src/encoding.rs` (`ConvertStream`), `src/save.rs`, `tests/integration/encoding_tabs_safety.rs`
- Why fragile: decoder/encoder state, BOM handling, EOL normalization and UTF-16 surrogate pairs must survive 4 MiB chunk boundaries; a split sequence can corrupt output.
- Safe modification: always push chunks through `ConvertStream` (never per-chunk `decode_bytes`) and add a boundary-splitting test for every codec.
- Test coverage: 13 encoding unit tests + integration conversion tests; UTF-16 and legacy codecs covered.

**Recovery journal/tab interplay:**
- Files: `src/journal.rs`, `src/doc.rs` (`replay_journal`), `src/app.rs` (`start_recovery`, `drain_tab_open`)
- Why fragile: journals must survive partial replay, base-file mismatch, a closing tab, and live-PID filtering; deleting a journal too early loses data.
- Safe modification: delete only after a full replay; on any mismatch/failure push the session back to the banner; never recover into the active dirty doc.
- Test coverage: 16 journal unit tests including corrupt/evil records; app-level recovery paths are lightly tested.

**Segment/scroll inverse rule:**
- Files: `src/scroll.rs`, `src/view/textview.rs`, `src/view/hexview.rs`
- Why fragile: paragraph boundaries are stateless and must be exact inverses; a mismatch causes scroll drift on multi-GB single lines.
- Safe modification: preserve the absolute-offset + bounded-window rule; test forward/backward stepping at block edges and UTF-8 boundaries.
- Test coverage: 7 scroll tests, 8 textview tests.

**macOS file-open path absent:**
- Files: no implementation; `xtask/src/bundle.rs` only assembles the bundle.
- Why fragile: Finder/Dock opens arrive as Apple Events, not argv; winit 0.30 does not surface them cleanly, so the current app cannot receive an "Open with" file on macOS.
- Safe modification: add an `objc2` delegate or a newer winit integration in Phase 8 and test with a real bundle.
- Test coverage: none.

## Scaling Limits

**Line index:** exact mapping only for the indexed prefix; jumps beyond it are estimated until the background scan reaches that offset. 64 KiB checkpoints make 20 GiB ~2.5 MiB of index state.
**Piece table:** one B-tree node/piece per edit run; heavy edit counts increase lookup cost (O(log N)) and add-buffer memory. No hard limit; RAM grows with edits.
**Undo:** 1,000 entries / 64 MiB (`src/undo.rs`); older history is dropped.
**Copy:** 16 MiB immediate / 256 MiB hard cap; hex copy expands 1 byte to ~3–4 display bytes (`src/copy.rs`).
**Journal:** 64 MiB cap; after the cap, journaling stops and a one-shot notice is queued (`src/journal.rs`).
**Encoding detection:** first 64 KiB only (`HEAD_BYTES` in `src/open.rs`); a file whose first 64 KiB is unrepresentative may be misdetected.
**Chardetng:** statistical model runs on the head sample; no mid-file sampling.
**CPU:** single-threaded per operation; multiple tabs each index/save concurrently, but each worker is sequential.

## Dependencies at Risk

**`eframe`/`egui` 0.37.0 pin:**
- Risk: fast-moving API; patch releases can change `App::ui`/painter APIs; the project already uses the new `fn ui` trait shape.
- Impact: build breaks on upgrade; measured footprint may change.
- Migration plan: upgrade deliberately, re-run `cargo xtask check-size` and `measure`, keep glow as the default and wgpu as the fallback.

**`egui_system_font_provider` 0.37.0:**
- Risk: tracks egui releases; the manifest typo currently enables its defaults unintentionally.
- Impact: CJK fallback and binary size.
- Migration plan: fix the feature key; verify CJK rendering on Windows/macOS with a real IME before upgrading.

**`rfd` 0.17.2 (xdg-portal):**
- Risk: Linux portal availability varies by desktop; no GTK fallback is compiled.
- Impact: File > Open/Save As dialogs may fail on minimal Linux environments.
- Migration plan: keep the portal backend; add a documented fallback if real users report failures.

**`sysinfo` 0.40.1 (xtask only):**
- Risk: API churn affects the measurement harness, not the shipped app.
- Impact: CI measurement breakage.
- Migration plan: pin and update in lockstep with the harness tests.

**`regex` 1.13.2 (uncommitted Phase 6 addition):**
- Risk: adds regex/regex-automata/aho-corasick code to a 6.40 MB binary and locks in Rust-regex syntax (no backreferences/look-around). The size delta is unmeasured until the build is restored.
- Impact: size gate headroom; search semantics.
- Migration plan: measure after Phase 6; keep the literal `memchr` fast path.

**`windows-sys` 0.61.2:**
- Risk: low-level Win32 ABI changes across versions; transitive crates pull 0.52/0.59 simultaneously.
- Impact: duplicate code in the binary; FFI signatures.
- Migration plan: keep all Win32 calls in the existing cfg modules and bump only with compile/tests on Windows.

## Missing Critical Features

**Phase 6 — Search, Replace & Tail (planned, partially scaffolded):**
- Problem: no `src/search.rs`, no search panel, no replace transaction, no tail mode. The uncommitted dependency/module registration is the only trace.
- Blocks: SRCH-01…05, OPEN-08, SRCH-06 (Phase 7 marking).

**Phase 7 — Syntax highlighting & Markdown:**
- Problem: no `syntect`/`pulldown-cmark` dependency or renderer; `.md` tabs render as text only.
- Blocks: VIEW-01…06, SRCH-06.

**Phase 8 — OS integration, preferences & release:**
- Problem: no single-instance forwarding, file associations, recent files/session restore, theme switching/font preferences, release publishing; macOS Apple Events missing.
- Blocks: OPEN-03…07, UI-02/03, PERF-03 final audit. Note `whim <path>` already works via `Args::path` and `WhimApp::new`, even though OPEN-03 is unchecked.

**No crash-recovery UAT on real crash:**
- Problem: journal tests simulate records/replay but no test kills the app mid-edit and relaunches; Phase 4's SAVE-09 is unchecked in REQUIREMENTS.
- Blocks: confidence in the recovery banner UX.

## Test Coverage Gaps

**GUI interaction (High):**
- What's not tested: menus, tab strip clicks, dialogs, drag & drop, shortcuts, IME composition, status-bar actions, recovery banners.
- Files: `src/app.rs`, `src/dialogs.rs`, `src/view/textview.rs`
- Risk: UI regressions ship unnoticed; Phase 5 manual UAT was SKIP.
- Priority: High.

**Search/Phase 6 (High):**
- What's not tested: nothing exists yet; `src/search.rs` is missing.
- Risk: the next phase starts from a broken tree.
- Priority: High.

**Fuzzing parsers and the piece table (Medium):**
- What's not tested: random/corrupt journal headers and records, arbitrary config JSON, adversarial edit sequences beyond one seeded 500-step run.
- Files: `src/journal.rs`, `src/config.rs`, `src/piecetable.rs`, `src/encoding.rs`
- Risk: panics/allocation blowups on hostile files; invariant bugs not covered by the single seed.
- Priority: Medium.

**Save failure injection (Medium):**
- What's not tested: disk full during temp write, permission loss before rename, crash between `sync_all` and replace, read-only destination with an open handle, Windows sharing violation fallback.
- Files: `src/save.rs`
- Risk: SAVE-08/SAVE-01 edge cases regress; users lose trust in save safety.
- Priority: Medium.

**macOS/Windows OS integration (Medium):**
- What's not tested: Apple Events, file associations, single instance, Windows console attach in a real GUI binary, ad-hoc-signed app launch.
- Files: `src/main.rs`, `xtask/src/bundle.rs`, planned Phase 8 code.
- Risk: platform-specific failures only found by users.
- Priority: Medium.

**Performance regression trend (Low):**
- What's not tested: no per-commit benchmark baseline; only threshold gates on selected CI jobs, with Windows/Linux runtime report-only.
- Files: `.github/workflows/ci.yml`, `docs/measurements.md`, `xtask/src/measure.rs`
- Risk: slow drift under the thresholds goes unnoticed.
- Priority: Low.

**Build/test state (Immediate):**
- What's not tested: the current tree cannot run any test because of the missing search module; all counts and coverage claims above describe the intended suite, not a passing run.
- Priority: Immediate (restore the build before anything else).

---

*Concerns audit: 2026-12-06*
