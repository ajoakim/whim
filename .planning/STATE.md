---
gsd_state_version: 1.0
milestone: v1.0
milestone_name: milestone
status: executing
stopped_at: Phase 6 closed out (automated PASS, 06-VERIFICATION.md written); manual GUI UAT pending
last_updated: "2026-12-07T00:00:00.000Z"
last_activity: 2026-12-07
progress:
  total_phases: 8
  completed_phases: 6
  total_plans: 34
  completed_plans: 34
  percent: 100
---

# Project State

## Project Reference

See: .planning/PROJECT.md (updated 2026-12-07).

**Core value:** Any file, of any size, opens instantly and can be viewed and edited without the app ever loading the whole file into memory.
**Current focus:** Phase 7 remainder (VIEW-06) and the Phase 8 slices that are not yet built.

## Current Position

Phase: 6 (Search, Replace & Tail) — COMPLETE (automated scope)
Plan: 6 of 6
Status: 06-01…06-06 delivered. Search, replace and tail are implemented and green (442 unit + 31 integration + 26 xtask tests, clippy/fmt clean). `06-VERIFICATION.md` records automated PASS with every GUI check `[~] SKIP`; Phase 5 and Phase 6 both still need a human UAT pass.
Last activity: 2026-12-07 — Phase 6 close-out: verification run, `06-VERIFICATION.md`, retroactive 06-03/04/05 summaries, Phase 6 footprint, and ROADMAP/REQUIREMENTS/STATE reconciliation with the shipped code.

Progress: 34/34 planned plans (100%).

Phase 7 is partial: Markdown, tables, Mermaid, syntax highlighting and search marking ship; VIEW-06 (custom `.sublime-syntax` definitions) does not. Phase 8 has shipped slices (CLI, single instance, Windows/Linux default-app registration, session restore, tag release workflow) that are not yet broken into plans or verified.

## Performance Metrics

**Velocity:**

- Total plans completed: 34
- Average duration: -
- Total execution time: 0 hours

**By Phase:**

| Phase | Plans | Total | Avg/Plan |
|-------|-------|-------|----------|
| 5 | 4 | 4 | - |
| 6 | 6 | 6 | - |

**Recent Trend:**

- Last 5 plans: -
- Trend: -

| Phase 5 P04 | 35 min | 5 tasks | 4 files |
| Phase 6 P06 | verification pass | 4 tasks | 5 files |

## Accumulated Context

### Decisions

Decisions are logged in PROJECT.md Key Decisions table. Recent decisions affecting current work:

- Roadmap: Phase 1 is a go/no-go gate on egui/eframe (glow); Slint is the named fallback.
- Roadmap: Footprint budgets (PERF-01/02/03) are a standing gate re-checked every phase.
- Roadmap: Hex read-only view ships with the viewer (Phase 2); byte overwrite ships with editing (Phase 3).
- Roadmap: SAVE-09 (recovery journal), OPEN-08 (tail), SRCH-03 (results list), ENC-04/05 are explicitly in v1.
- [Phase 1]: Phase 1 gate: GO on egui/eframe 0.37 + glow; idle RAM gated on comparable per-OS footprint (WS/phys_footprint/PSS), 70 MB.
- [Phase 2]: Storage is positional `FileSource` reads plus a bounded LRU chunk cache; mmap was removed.
- [Phase 5]: External change detection is metadata-only `(len, modified)` polling every 2 s plus a window-focus edge; never a whole-file read.
- [Phase 5]: "Keep editing" rebases via FileSource::reidentified + PieceTable::swap_original, keeping add-buffer edits at their offsets.
- [Phase 5]: UI-SPEC Save/Save-As contradiction resolved toward the non-destructive rule: in-place Save disabled while path_gone, Save As stays enabled.
- [Phase 6]: 06-01 search decodes each raw window at a decoder-safe boundary instead of carrying encoder state; a 1 KiB checkpoint map plus re-encoding maps matches to exact file bytes for UTF-8, UTF-16 and legacy codecs.
- [Phase 6]: 06-02 Replace All reads every old span once before mutating, applies spans high-to-low, normalizes the undo group to document order, and commits the whole transaction as one group.
- [Phase 6]: 06-03 `Ctrl+H` opens Replace, so hex view moved to `Ctrl+Shift+H`; results are capped at 50,000 rows while the true total keeps counting.
- [Phase 6]: 06-04 navigation works from the streamed rows and only wraps after the search finishes; Enter/Shift+Enter navigate only while no widget has focus so the editor keeps its newline.
- [Phase 6]: 06-05 tail appends at most 8 MiB per 250 ms poll through a reidentified handle, never journals tail bytes, and leaves truncation/deletion to the Phase 5 paths.
- [Plan 1]: Parquet is optional/default-on (`parquet-all`), with `parquet-snap` for constrained builds; the Linux default is 12.59 MiB and the hard gate is 15 MiB.
- [Plan 1]: The optional `syntax` feature measures 14.60 MiB with a load probe; the shipped syntax integration is 14.92 MiB on Linux, leaving 85,680 B under the 15 MiB gate.

### Pending Todos

- Human GUI UAT for Phase 5 (encoding/tabs/file-change) and Phase 6 (search/replace/tail) per the recorded checklists.
- Phase 8 remaining: theme/font/zoom (UI-02/03), recents menu (OPEN-06), macOS associations + Apple Events (OPEN-04), release-artifact verification and final footprint audit (PERF-03).
- Phase 7 remaining: VIEW-06 custom syntax definitions from a config directory.
- ENC-02: in-place Re-interpret (Convert & Save already ships).
- Journal replay should reject out-of-range `offset`/`old_len` before replay (hardening deferred from Plan 7).
- Vendored `egui-mermaid` still has no upstream pin/isolated CI.

### Blockers/Concerns

- Phase 6 is automated-complete but not release-signed: all interactive UAT items are SKIP, and there is no 20 GiB Replace All smoke test.
- Idle RSS is 70.1 MB against the 70 MB budget (0.14 % over) and startup median is 292.5 ms against the 300 ms gate — only 7.5 ms of headroom. Both must be re-checked before Phase 8 packaging.
- Syntax builds have 85,680 B (0.082 MiB) of headroom under the 15 MiB Linux gate; any added dependency needs a size measurement first.
- ENC-02 is partial: Convert & Save works, but in-place Re-interpret does not, and the saved default encoding is still not read by the open pipeline.
- Phase 4/5 manual GUI UAT remains pending; there is no real-process crash-recovery kill/relaunch test.
- Phase 8 code exists without plans or verification: `src/instance.rs`, `src/assoc.rs`, `restore_session` and `.github/workflows/release.yml` need a Phase 8 plan set and UAT.

## Session Continuity

Last session: 2026-12-07
Stopped at: Phase 6 closed out (automated PASS); next work is Phase 8 preferences or the Phase 7 VIEW-06 leftover.
Resume file: .planning/ROADMAP.md (Phase 8 phase details)
