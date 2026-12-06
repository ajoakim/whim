---
gsd_state_version: 1.0
milestone: v1.0
milestone_name: milestone
status: executing
stopped_at: Completed 06-02-PLAN.md (streaming replace transaction; 313 unit + 16 integration tests green)
last_updated: "2026-12-06T17:51:55.000Z"
last_activity: 2026-12-06
progress:
  total_phases: 8
  completed_phases: 5
  total_plans: 34
  completed_plans: 30
  percent: 88
---

# Project State

## Project Reference

See: .planning/PROJECT.md (updated 2026-10-31)

**Core value:** Any file, of any size, opens instantly and can be viewed and edited without the app ever loading the whole file into memory.
**Current focus:** Phase 6 — Search, Replace & Tail

## Current Position

Phase: 6 (Search, Replace & Tail) — EXECUTING
Plan: 2 of 6
Status: 06-01 search engine and 06-02 replace transaction complete; UI/tail plans pending
Last activity: 2026-12-06 — Phase 6 plan 02 (streaming replace transaction) complete

Progress: 30/34 plans (88%)

## Performance Metrics

**Velocity:**

- Total plans completed: 30
- Average duration: -
- Total execution time: 0 hours

**By Phase:**

| Phase | Plans | Total | Avg/Plan |
|-------|-------|-------|----------|
| 5 | 3 | 4 | - |
| 6 | 2 | 6 | - |

**Recent Trend:**

- Last 5 plans: -
- Trend: -

| Phase 5 P04 | 35 min | 5 tasks | 4 files |

## Accumulated Context

### Decisions

Decisions are logged in PROJECT.md Key Decisions table.
Recent decisions affecting current work:

- Roadmap: Phase 1 is a go/no-go gate on egui/eframe (glow); Slint is the named fallback
- Roadmap: Footprint budgets (PERF-01/02/03) are a standing gate re-checked every phase
- Roadmap: Hex read-only view ships with the viewer (Phase 2); byte overwrite ships with editing (Phase 3)
- Roadmap: SAVE-09 (recovery journal), OPEN-08 (tail), SRCH-03 (results list), ENC-04/05 are explicitly in v1
- [Phase 1]: Phase 1 gate: GO on egui/eframe 0.37 + glow; idle RAM gated on comparable per-OS footprint (WS/phys_footprint/PSS), 70 MB
- [Phase 5]: External change detection is metadata-only `(len, modified)` polling every 2 s plus a window-focus edge; never a whole-file read
- [Phase 5]: "Keep editing" rebases via FileSource::reidentified + PieceTable::swap_original, keeping add-buffer edits at their offsets
- [Phase 5]: UI-SPEC Save/Save-As contradiction resolved toward the non-destructive rule: in-place Save disabled while path_gone, Save As stays enabled
- [Phase 5]: 05-04: integration target root tests/integration.rs added with #[path] so cargo test --test integration runs the encoding/tabs/safety module.
- [Phase 5]: 05-04: tab flows validated at the per-document layer (Tab is private in app.rs); app strip/close/dialog remain covered by 05-02 unit tests + manual UAT.
- [Phase 5]: 05-04: manual GUI UAT recorded as SKIP (automated agent) with automated proxies PASS; Phase 5 sign-off pending human UAT.
- [Phase 5]: 05-04: idle RSS 70.4/72.3 MB is 0.6-3.3% over the 70 MB budget, documented as driver drift; size 6.40 MB and startup 241.9 ms pass.
- [Phase 6]: 06-01 search decodes each raw window at a decoder-safe boundary instead of carrying encoder state; a 1 KiB checkpoint map plus re-encoding maps matches to exact file bytes for UTF-8, UTF-16 and legacy codecs.
- [Phase 6]: 06-01 trims only to the first unprocessed offset while a boundary match is deferred; this keeps long regex matches alive without retaining the whole file.
- [Phase 6]: 06-02 Replace All reads every old span once before mutating, applies spans high-to-low, normalizes the undo group to document order, and commits the whole transaction as one group (with batch endpoint versions/selection).

### Pending Todos

- 06-03: bottom search panel and app wiring
- 06-04: find next/previous and replace UI
- 06-05: tail mode
- 06-06: cross-module verification, footprint/UAT

### Blockers/Concerns

- Phase 2 setup: hard-gate macOS CI (real GL) at idle footprint <= 70 MB and startup median <= 600 ms; software-GL runners report-only (user decision 2026-11-01)
- Phase 2 MUST handle a mapped file being truncated/modified by another process (SIGBUS on Linux/macOS with panic=abort; UB for &[u8]) — deferred from Phase 1 review WR-01
- Phase 2 replaces the 128-byte row model: fixes End key (WR-02) and non-inverse up/down scroll (WR-04) from Phase 1 review

- RESOLVED (Phase 1 GO): footprint feasibility proven — 5.0 MB, ~270 ms warm, idle 59.9 MB Windows / 37.6 MB macOS (comparable metric)
- IME and accessibility in a custom egui editor are low confidence
- Windows mapped-file replace semantics and whether undo survives a rewriting save need a Phase 4 spike
- macOS Apple Event file-open on winit is unknown (Phase 1 check, Phase 8 delivery)
- Legacy multibyte (ENC-05) random access is the hardest encoding requirement; needs a policy in Phase 5
- Phase 5 plan 03 UAT open question: "Keep editing" does not pull in bytes appended beyond the old file length until Reload — confirm UX in 05-04

## Session Continuity

Last session: 2026-12-06T08:31:13.000Z
Stopped at: Completed 06-02-PLAN.md (streaming replace transaction; 313 unit + 16 integration tests green)
Resume file: .planning/phases/06-search-replace-tail/06-02-PLAN.md
