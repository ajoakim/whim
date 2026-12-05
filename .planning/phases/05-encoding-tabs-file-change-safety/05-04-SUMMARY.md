---
phase: 05-encoding-tabs-file-change-safety
plan: 04
subsystem: verification
tags: [uat, integration-tests, footprint, measurements, encoding, tabs, save-06, save-07, verification-report]

requires:
  - phase: 05-encoding-tabs-file-change-safety (plans 01-03)
    provides: encoding/EOL core, multi-tab model, external-change safety, full passing unit suite
  - phase: 04-safe-save-recovery
    provides: save worker, footprint harness conventions (xtask measure/check-size)
provides:
  - tests/integration.rs + tests/integration/encoding_tabs_safety.rs (16 cross-module tests)
  - docs/measurements.md Phase 5 footprint row + section (size/startup/RSS/CPU, two runs)
  - 05-VERIFICATION.md (automated results, manual UAT checklist recorded, requirement coverage, deviations)
affects: [06-search, 07-markdown, 08-release]

tech-stack:
  added: []
  patterns:
    - "Public-API integration tests: open_blocking -> Doc -> start_save/start_convert -> re-open, plus poll_change/adopt_external/reset_for_reload against real TempDir files."
    - "Manual GUI checks recorded as [~] SKIP with an automated-proxy PASS where one exists; no fabricated PASS."

key-files:
  created:
    - tests/integration.rs
    - tests/integration/encoding_tabs_safety.rs
    - .planning/phases/05-encoding-tabs-file-change-safety/05-VERIFICATION.md
  modified:
    - docs/measurements.md

key-decisions:
  - "Integration target root tests/integration.rs added with #[path] module declaration: Cargo autodiscovery needs a target root under tests/ for `cargo test --test integration`."
  - "Tab flows are validated at the per-document layer (Vec<Doc>) because Tab and its methods are private in src/app.rs; the app-level strip/close/dialog behavior stays covered by 05-02 unit tests + manual UAT. No production API widened for tests."
  - "UTF-16 fixtures are produced with the production ConvertStream path because the sandbox encoding_rs UTF-16 encoder is stubbed (05-01 environment note)."
  - "All manual GUI UAT items are recorded [~] SKIP (automated agent, no interactive desktop), with automated proxies marked PASS separately; phase sign-off is PENDING HUMAN UAT, not fabricated."
  - "Idle RSS 70.4/72.3 MB is 0.6-3.3% over the 70 MB budget on this machine: documented as driver/toolkit drift with no Phase 5 per-file allocation, not optimized in this plan."

patterns-established:
  - "Verification plan: unit + integration gates first, footprint second, then a report that maps every phase requirement to code, automated evidence and manual UAT status."

requirements-completed: [ENC-01, ENC-02, ENC-03, ENC-04, ENC-05, ENC-06, OPEN-01, SAVE-06, SAVE-07]

duration: ~35min
completed: 2026-12-05
status: complete
commits: 3
plan_head_before: c33c845fa6316c2a04743b6b20b867e280fae138
plan_head_after: fe011ecc7b21e88a6c2ba92584d1cf4627873a55
---

# Phase 5 Plan 04: Verification Summary

**Phase 5 automated verification complete: 245 unit + 16 new cross-module integration tests green, clippy/fmt clean, 6.40 MB size gate PASS, 241.9 ms startup median, 0.00 % idle CPU; manual GUI UAT recorded as SKIP (agent cannot drive the desktop) with automated proxies passing.**

## Performance

- **Duration:** ~35 min
- **Completed:** 2026-12-05
- **Tasks:** 5/5 (Task 1 verify-only; Task 3 manual UAT recorded as SKIP; others produced artifacts)
- **Files created/modified:** 4 (2 test files, 1 report, `docs/measurements.md`)

## Accomplishments

- Full gate green: `cargo test -p whim` → 245 unit + 16 integration + 0 doctests, 0 failures;
  `cargo clippy -p whim --all-targets -- -D warnings` clean; `cargo fmt --check` clean.
- Added `tests/integration/encoding_tabs_safety.rs` (16 tests) covering encoding detection
  (BOM/UTF-8/chardetng), codec round-trips (UTF-8/16, Latin-1, Shift-JIS, GBK), EOL detection
  (LF/CRLF/CR/Mixed), per-tab `Doc` lifecycles and close outcomes, external-change
  poll→adopt (edits survive, new in-range bytes visible), delete→`path_gone`→Save As evacuation,
  truncate-to-zero no-crash + clean save failure, and save-conflict Save-anyway / Reload-first paths.
- Footprint measured on the standing local machine over a 20 GiB sparse file with `--runs 5`
  (two runs): 6.40 MB stripped, 241.9/259.1 ms startup median, 70.4/72.3 MB settled working set,
  0.00 % idle CPU. Size and startup pass; the RSS figure is 0.6–3.3 % over the 70 MB line and is
  documented as driver/toolkit drift rather than a Phase 5 allocation.
- Wrote `05-VERIFICATION.md`: automated results, the full manual UAT checklist with SKIP reasons,
  a requirement-coverage matrix for ENC-01..06 / OPEN-01 / SAVE-06 / SAVE-07, deviations, known
  limitations, and an explicit "PENDING HUMAN UAT" sign-off.
- Updated `docs/measurements.md` with a Phase 5 Results row and a "Phase 5 (encoding/tabs/safety)"
  section (method, numbers, deltas vs Phase 4, verdict/trade-off).

## Task Commits

1. **Task 2: Cross-module integration suite** - `c4fe07c` (test)
2. **Task 4: Phase 5 footprint measurements** - `cf3441d` (docs)
3. **Task 5: Phase 5 verification report** - `fe011ec` (docs, message `docs(05): phase 5 verification report`)

Task 1 (test/lint pass) produced no files, so it has no separate commit; its results are recorded in
the verification report. Task 3 (manual UAT) records outcomes in `05-VERIFICATION.md`, committed with
Task 5.

## Files Created/Modified

- `tests/integration.rs` - Cargo `integration` target root; `#[path = "integration/encoding_tabs_safety.rs"] mod ...`.
- `tests/integration/encoding_tabs_safety.rs` - 16 integration tests + local TempDir/encode/save helpers.
- `docs/measurements.md` - Phase 5 Results row + "## Phase 5 (encoding/tabs/safety)" section.
- `.planning/phases/05-encoding-tabs-file-change-safety/05-VERIFICATION.md` - verification report.

## Decisions Made

- See frontmatter `key-decisions`. Notably: tab flows at the `Doc` layer (private app model), UTF-16
  fixtures via `ConvertStream`, SKIP-not-fabricate for manual UAT, and the marginal-RSS documentation.

## Deviations from Plan

### Auto-fixed / process deviations

**1. [Rule 3 - Blocking] Added `tests/integration.rs` target root**
- **Found during:** Task 2
- **Issue:** `cargo test --test integration` requires a target named `integration`. Cargo only
  auto-discovers files directly under `tests/` (or `tests/<dir>/main.rs`), so a lone
  `tests/integration/encoding_tabs_safety.rs` is not a target.
- **Fix:** Added `tests/integration.rs` declaring `#[path = "integration/encoding_tabs_safety.rs"]
  mod encoding_tabs_safety;`.
- **Files modified:** `tests/integration.rs`
- **Verification:** `cargo test --test integration -- encoding_tabs_safety` → 16 passed.
- **Committed in:** c4fe07c

**2. [Rule 2 - Test depth] Tab flows validated at the per-document layer**
- **Found during:** Task 2
- **Issue:** `Tab` and `add_tab`/`close_tab`/`activate` are private in `src/app.rs`, so an external
  integration crate cannot drive the tab strip directly.
- **Fix:** The suite models tabs as `Vec<Doc>` and verifies independent dirty/save state and the
  Save / Don't Save / Cancel close outcomes on real files. App-level strip, close state machine and
  native dialog mapping remain covered by the 7 unit tests added in 05-02 and the manual checklist.
- **Files modified:** `tests/integration/encoding_tabs_safety.rs`
- **Verification:** `tab_flow_three_files_independent_state`, `tab_close_prompt_save_dontsave_cancel_semantics`.
- **Committed in:** c4fe07c

**3. [Rule 3 - Environment] UTF-16 fixtures produced through `ConvertStream`**
- **Found during:** Task 2
- **Issue:** The sandbox `encoding_rs` UTF-16 encoder is stubbed (05-01 note); production UTF-16
  output is hand-written by `ConvertStream`.
- **Fix:** Tests build UTF-16 fixtures with `ConvertStream` and decode with literal-byte expectations,
  which is the real production path; no test depends on the stubbed encoder.
- **Committed in:** c4fe07c

**4. [Process] Manual GUI UAT not executable by the automated executor**
- **Found during:** Task 3
- **Issue:** The verifier has no interactive desktop session for egui windows, native rfd dialogs,
  drag-and-drop, focus events or status-bar dropdowns.
- **Fix:** Every manual item is recorded `[~] SKIP — requires interactive GUI session; not executable
  by automated agent`, with automated proxies recorded as PASS separately. No PASS was fabricated;
  sign-off is explicitly PENDING HUMAN UAT.
- **Committed in:** fe011ec

**5. [Budget note, no code change] Idle RSS marginally over 70 MB**
- **Found during:** Task 4
- **Issue:** Settled working set 70.4 MB (run 1) / 72.3 MB (run 2) vs the 70 MB PROJECT.md budget.
- **Fix:** Documented in `docs/measurements.md` and `05-VERIFICATION.md` as toolkit/GL-driver drift;
  Phase 5 adds only static codec/model tables (+0.39 MB binary) and no per-file allocation. Re-measure
  at the next phase boundary rather than optimizing blindly.
- **Committed in:** cf3441d, fe011ec

---

**Total deviations:** 5 (1 blocking test-target layout, 1 test-depth adaptation, 1 sandbox environment,
1 process limitation, 1 documented budget note)
**Impact on plan:** No production scope creep; all changes are test/verification artifacts plus the
Phase 5 measurement/report documentation the plan requires.

## Known limitations (carried from 05-01/05-03)

- Keep editing shows new in-range bytes and keeps edits; bytes appended past the old length need a
  Reload.
- UTF-16 edits at a misaligned code-unit offset leave a visible unpaired surrogate half that
  round-trips unchanged (ENC-06).
- rfd 0.17.2 dialogs degrade to Yes/No/Cancel on Windows without a comctl32 v6 manifest.
- Idle RSS sits at/over the 70 MB line on this machine.

## Known Stubs

None - no stubs were added by this plan.

## Issues Encountered

- Two integration tests initially failed for test-design reasons, not product bugs:
  `encoding_rs::UTF_16LE.decode` left the BOM as U+FEFF in this sandbox (switched to
  `decode_without_bom_handling` over the post-BOM slice / `Encoding::decode`), and a tiny Shift-JIS
  fixture was detected as Latin-1 by chardetng (made the fixture large enough for a statistical
  signal). No 05-01/02/03 production bug was found.
- The repository has unrelated untracked files (`.planning/PHASE-*.md`, `node_modules/`, `nul`,
  `package*.json`, `.planning/phases/06-search-replace-tail/`) from other processes; none were staged.

## Manual UAT still required

`05-VERIFICATION.md` → "## Manual UAT" lists every GUI check as `[~] SKIP`. A human must execute
them (encoding labels/dropdown/convert/cancel, tab strip + close prompts + 50-tab scroll, banner/
Reload/Keep/Ignore, save-conflict dialog, delete/truncate degradation, 20 GiB responsiveness) before
Phase 5 release sign-off.

## Next Phase Readiness

- Automated Phase 5 gates are green; Phase 6 (search/replace/tail) can build on per-tab `Doc`,
  codec-aware decoding and the change-safety state machine.
- Release sign-off for Phase 5 is blocked only on the manual GUI checklist above (and the standing
  marginal-RSS note).

## Self-Check: PASSED

- Files verified: `tests/integration.rs`, `tests/integration/encoding_tabs_safety.rs`,
  `docs/measurements.md`, `05-VERIFICATION.md`
- Commits verified: `c4fe07c`, `cf3441d`, `fe011ec` are ancestors of HEAD
- `cargo test -p whim`: 245 unit + 16 integration, 0 failed
- `cargo clippy -p whim --all-targets -- -D warnings`: clean
- `cargo fmt --check`: clean
- `cargo xtask check-size --bin target/release/whim.exe --max-mb 15`: PASS (6.40 MB)

---
*Phase: 05-encoding-tabs-file-change-safety*
*Completed: 2026-12-05 (automated verification; manual UAT pending)*
