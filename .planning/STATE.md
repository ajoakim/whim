---
gsd_state_version: 1.0
milestone: v1.0
milestone_name: milestone
status: executing
stopped_at: Phase 6 plan 2/6; Plan 9 docs truth pass completed 2026-12-07
last_updated: "2026-12-07T00:00:00.000Z"
last_activity: 2026-12-07
progress:
  total_phases: 8
  completed_phases: 5
  total_plans: 34
  completed_plans: 30
  percent: 88
---

# Project State

## Project Reference

See: .planning/PROJECT.md (updated 2026-12-07).

**Core value:** Any file, of any size, opens instantly and can be viewed and edited without the app ever loading the whole file into memory.
**Current focus:** Phase 6 — Search, Replace & Tail.

## Current Position

Phase: 6 (Search, Replace & Tail) — EXECUTING
Plan: 2 of 6
Status: 06-01 (streaming search engine) and 06-02 (one-undo replace transaction) are complete. 06-03…06-06 (search panel, F3/replace UI, tail, verification) are pending.
Last activity: 2026-12-07 — Plan 9 docs truth pass: README, requirements, state, concerns and phase summaries reconciled with the code. No Phase 6 UI code was added by that pass.

Progress: 30/34 plans (88%).

Phase 5 is complete for its automated scope; its manual GUI UAT is still pending. Markdown, table and Mermaid rendering are shipped. Syntax highlighting is not implemented; only the optional `syntax` size seam exists.

## Performance Metrics

**Velocity:**

- Total plans completed: 30
- Average duration: -
- Total execution time: 0 hours

**By Phase:**

| Phase | Plans | Total | Avg/Plan |
|-------|-------|-------|----------|
| 5 | 4 | 4 | - |
| 6 | 2 | 6 | - |

**Recent Trend:**

- Last 5 plans: -
- Trend: -

| Phase 5 P04 | 35 min | 5 tasks | 4 files |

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
- [Phase 5]: 05-04: integration target root tests/integration.rs added with #[path] so cargo test --test integration runs the encoding/tabs/safety module.
- [Phase 5]: 05-04: tab flows validated at the per-document layer (Tab is private in app.rs); app strip/close/dialog remain covered by 05-02 unit tests + manual UAT.
- [Phase 5]: 05-04: manual GUI UAT recorded as SKIP (automated agent) with automated proxies PASS; Phase 5 sign-off pending human UAT.
- [Phase 5]: 05-04: idle RSS 70.4/72.3 MB is 0.6-3.3% over the 70 MB budget, documented as driver drift; size 6.40 MB (pre-Parquet) and startup 241.9 ms pass.
- [Phase 6]: 06-01 search decodes each raw window at a decoder-safe boundary instead of carrying encoder state; a 1 KiB checkpoint map plus re-encoding maps matches to exact file bytes for UTF-8, UTF-16 and legacy codecs.
- [Phase 6]: 06-01 trims only to the first unprocessed offset while a boundary match is deferred; this keeps long regex matches alive without retaining the whole file.
- [Phase 6]: 06-02 Replace All reads every old span once before mutating, applies spans high-to-low, normalizes the undo group to document order, and commits the whole transaction as one group (with batch endpoint versions/selection).
- [Plan 1]: Parquet is optional/default-on (`parquet-all`), with `parquet-snap` for constrained builds; the Linux default is 12.59 MiB and the hard gate is 15 MiB.
- [Plan 1]: The optional `syntax` feature measures 14.60 MiB with a load probe, leaving 0.40 MiB for Plan 4's real integration; normal builds stay lazy.

### Pending Todos

- 06-03: bottom search panel and app wiring
- 06-04: find next/previous and replace UI
- 06-05: tail mode
- 06-06: cross-module verification, footprint/UAT

### Blockers/Concerns

- Search/replace engines are stranded until 06-03/06-04 ship the panel and navigation; tail (OPEN-08) and search marking (SRCH-06) remain pending.
- ENC-02 is partial: Convert & Save works, but in-place Re-interpret does not. The saved default encoding is written but not read by the open pipeline.
- Phase 5 and Phase 4 manual GUI UAT remain pending; there is no real-process crash-recovery kill/relaunch test.
- Journal replay validates parsing but does not yet reject an out-of-range `offset`/`old_len` before replay; Plan 7 owns that hardening.
- Syntax highlighting is unimplemented. The Plan 1 syntax probe is 14.60 MiB against the 15 MiB gate, so Plan 4 has only 0.40 MiB of measured headroom.
- Windows/Linux release artifacts, single-instance forwarding, associations, recents/session, theme/font preferences and macOS Apple Events are Phase 8 work and are not implemented.
- Idle footprint is 70.4/72.3 MB in Phase 5, marginally over the 70 MB budget; re-measure at the next phase boundary.
- The vendored `egui-mermaid` fork has no upstream pin/isolated CI yet (Plan 10).

## Session Continuity

Last session: 2026-12-07
Stopped at: Plan 9 docs truth pass complete; Phase 6 remains at plan 2/6.
Resume file: .planning/phases/06-search-replace-tail/06-03-PLAN.md
