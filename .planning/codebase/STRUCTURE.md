# Codebase Structure

**Analysis Date:** 2026-12-06

## Directory Layout

```
fastnotes/                       # Project root (Cargo workspace; package `whim`)
├── .cargo/                      # Cargo alias + Windows static-CRT rustflags
├── .github/workflows/           # GitHub Actions CI (test + footprint gate)
├── .planning/                   # GSD project state, roadmap, requirements, phase artifacts
│   ├── codebase/                # This analysis output (created 2026-12-06)
│   ├── phases/                  # Per-phase CONTEXT/PLAN/SUMMARY/VERIFICATION docs
│   └── research/                # Pre-implementation research (ARCHITECTURE.md, STACK.md…)
├── assets/                      # Bundled fonts (JetBrains Mono) and asset licenses
├── docs/                        # Standing measurement table (`docs/measurements.md`)
├── examples/                    # `bare.rs`: eframe-only footprint baseline
├── src/                         # Application library + thin binary
│   └── view/                    # Custom-painted text/hex views + shared widgets
├── tests/                       # Integration test target and suites
│   └── integration/
├── xtask/                       # Build/measurement/bundle tooling workspace member
│   └── src/
├── Cargo.toml                   # Workspace + package manifest, features, release profile
├── Cargo.lock                   # Locked dependency graph (CI uses --locked)
├── rust-toolchain.toml          # Pinned Rust 1.99.0
├── README.md                    # User-facing status, build/run, roadmap
├── CLAUDE.md                    # GSD project/stack/conventions/architecture context
├── LICENSE-APACHE / LICENSE-MIT # Dual license
└── package.json / node_modules/ # UNTRACKED, unrelated JS tooling noise (see CONCERNS)
```

## Directory Purposes

**`src/`:**
- Purpose: the `whim` library crate (all application logic) plus `main.rs`.
- Contains: one module per concern; module-level `//!` docs carry requirement IDs.
- Key files: `src/lib.rs` (module registry + 64-bit guard), `src/main.rs` (binary entry), `src/app.rs` (shell/controller), `src/doc.rs` (per-tab model), `src/source.rs` (`TextSource` contract), `src/filesource.rs` (positional I/O + LRU), `src/piecetable.rs` (B-tree edit buffer), `src/lineindex.rs`, `src/save.rs`, `src/journal.rs`, `src/encoding.rs`.

**`src/view/`:**
- Purpose: custom virtualized painting for content and shared scrollbar helpers.
- Contains: `textview.rs` (real-line layout, wrap, gutter, selection, caret, IME, edit intents), `hexview.rs` (adaptive row width, nibble entry, hex clipboard parse), `scrollbar.rs` (vertical/horizontal), `snap.rs` (HiDPI pixel snapping), `mod.rs`.
- Key files: `src/view/textview.rs`, `src/view/hexview.rs`.

**`tests/`:**
- Purpose: cross-module integration tests against the public library API.
- Contains: `tests/integration.rs` (7-line target wrapper using `#[path]`) and `tests/integration/encoding_tabs_safety.rs` (533 lines, 16 tests).
- Key files: `tests/integration/encoding_tabs_safety.rs`.

**`xtask/`:**
- Purpose: developer/CI automation with no impact on the shipped binary.
- Contains: `xtask/src/main.rs` (subcommand dispatch), `lib.rs` (workspace root), `sparse.rs` (sparse file creation/validation), `size.rs` (stripped-size gate), `measure.rs` (startup/RSS/CPU harness), `bundle.rs` (unsigned `Whim.app`).
- Key files: `xtask/src/measure.rs`, `xtask/src/size.rs`, `xtask/src/bundle.rs`.

**`examples/`:**
- Purpose: report-only footprint baseline, not a shipped feature.
- Contains: `examples/bare.rs` (eframe window with one label, same `--bench` contract).
- Key files: `examples/bare.rs`.

**`docs/`:**
- Purpose: standing engineering records.
- Contains: `docs/measurements.md` — budgets, method, per-OS results, size deltas, idle-RAM diagnostic, Phase 5 verdict.

**`assets/`:**
- Purpose: bundled runtime resources.
- Contains: JetBrains Mono font files and `OFL.txt`; referenced from `src/theme.rs`/`src/fonts.rs`.

**`.planning/`:**
- Purpose: GSD workflow source of truth (PROJECT, REQUIREMENTS, ROADMAP, STATE, per-phase plans, research).
- Contains: completed phase directories 01–05; planned Phase 06 directory; top-level `PHASE-5`…`PHASE-8` plan/summary files (untracked); `config.json`; `research/`.
- Generated: yes by GSD commands; committed: yes (config sets `commit_docs: true`), except the currently untracked files.

**`node_modules/` and `package.json`:**
- Purpose: none for the Rust app; an unrelated `@omniroute/opencode-provider` dev dependency. Untracked. Should not be part of the product structure (see `CONCERNS.md`).

**`nul`:**
- Purpose: none; a 0-byte Windows shell-redirection artifact at the repo root (untracked).

## Key File Locations

**Entry Points:**
- `src/main.rs`: process entry; CLI parsing, Windows console attach, eframe startup.
- `src/app.rs`: `impl eframe::App for WhimApp` at line 1282 (`fn ui`); all UI event handling.
- `xtask/src/main.rs`: `cargo xtask` subcommand entry.
- `tests/integration.rs`: integration test target.
- `examples/bare.rs`: baseline binary.

**Configuration:**
- `Cargo.toml`: dependencies, features, release profile, workspace members.
- `Cargo.lock`: locked graph.
- `.cargo/config.toml`: `xtask` alias; static CRT on Windows.
- `rust-toolchain.toml`: Rust 1.99.0 with clippy/rustfmt.
- `.github/workflows/ci.yml`: test + size/startup/RAM gate matrix.
- `src/config.rs`: runtime config JSON schema/location.
- `src/theme.rs`: colors, spacing, text styles, bundled font family.

**Core Logic:**
- `src/doc.rs`: document lifecycle, edits, undo/redo, save orchestration, polling, journal replay.
- `src/piecetable.rs`: edit buffer and snapshots.
- `src/filesource.rs`: checked positional reads and LRU cache.
- `src/lineindex.rs`: sparse line indexing.
- `src/save.rs`: in-place vs rewrite save engine, atomic replace, free-space check.
- `src/journal.rs`: recovery journal format, scanning, PID liveness.
- `src/encoding.rs`: codec enum, detection, streaming conversion.
- `src/open.rs`: open pipeline and binary/EOL heuristics.
- `src/app.rs`: tab model, command routing, worker draining, dialogs/banners.
- `src/view/textview.rs` / `src/view/hexview.rs`: virtualized views.

**Testing:**
- `src/*.rs` bottom `#[cfg(test)] mod tests`: 247 unit tests; plus 16 integration tests (263 total).
- `src/testutil.rs`: `TempDir`, `XorShift`, `fixtures::{crlf_lines, tiny_lines, long_line, invalid_utf8, cjk_lines, random_text}`.
- `tests/integration/encoding_tabs_safety.rs`: cross-module suite with its own `TempDir`.
- `xtask/src/*.rs` tests: size/measure/sparse/bundle helpers.
- `.github/workflows/ci.yml`: format, clippy, tests, size/startup/RAM gates.

## Naming Conventions

**Files:**
- `snake_case`, one concept per module: `lineindex.rs`, `piecetable.rs`, `filesource.rs`, `textview.rs`.
- View modules live under `src/view/`; the integration suite lives under `tests/integration/` with a thin target wrapper.
- Phase artifacts use the GSD pattern `NN-PP-PLAN.md` / `NN-PP-SUMMARY.md` under `.planning/phases/<phase-slug>/`.

**Directories:**
- Lowercase, no separators for source dirs (`src/view`, `tests/integration`, `xtask/src`).
- Planned phase dirs use `NN-kebab-slug` (e.g. `06-search-replace-tail`).

**Types/Functions:**
- Types `CamelCase` (`WhimApp`, `PieceTable`, `LineIndex`, `SaveOutcome`); enum variants `PascalCase`; functions/fields `snake_case`.
- Worker API pattern: `spawn_<operation>` returns `<Operation>Job`; messages are `<Operation>Msg`; cancellation is `cancel()`; completion is `is_finished()`.
- Pure decision helpers are free functions named as questions (`save_needs_conflict_prompt`, `save_menu_enabled`) for direct testing.

## Where to Add New Code

**New Feature:**
- Primary code: the owning model module (`src/doc.rs` for document behavior; a new `src/<feature>.rs` for a self-contained subsystem), with UI wiring in `src/app.rs` and painting under `src/view/` if it is a view feature.
- Tests: bottom of the owning module plus, for cross-module flows, a new module under `tests/integration/` referenced from `tests/integration.rs`.
- Update `.planning/REQUIREMENTS.md` traceability and add a `docs/measurements.md` row if footprint changes.

**New Component/Module:**
- Implementation: add `pub mod <name>;` in alphabetical order in `src/lib.rs`; keep `main.rs` thin.
- For storage-like sources, implement `TextSource` (`len`, `read_range`, `version`) from `src/source.rs` rather than adding ad-hoc reads.

**New Background Operation:**
- Implementation: a `spawn_<op>` worker in its own module returning a Job + Msg enum; drain it in `WhimApp::drain_workers` with a generation check; call the provided `notify` closure after every send so the UI repaints.
- Cancellation: `Arc<AtomicBool>` checked at chunk boundaries; never join on the UI thread (`IndexJob`/`CopyJob`/`SaveJob` drop implementations only signal cancel).

**New View:**
- Implementation: `src/view/<name>.rs`, register in `src/view/mod.rs`; keep layout/hit-testing pure where possible and bubble edit intents to `src/app.rs`.

**New OS Integration:**
- Implementation: a module with `#[cfg(target_os = …)]` blocks; reuse the existing patterns in `src/main.rs` (Win32 console), `src/save.rs` (atomic replace), `src/journal.rs` (process liveness), `src/config.rs` (PATH env vars).
- macOS Apple Events do not exist yet; Phase 8 must add them, likely via `objc2`/winit integration, and this is called out in `.planning/STATE.md`.

**Utilities:**
- Shared helpers: keep them in the owning module (e.g. `read_clamped` in `src/source.rs`, `thousands` in `src/goto.rs`); only test-only helpers go in `src/testutil.rs`.
- Build/measurement helpers: `xtask/src/`.

## Special Directories

**`target/`:**
- Purpose: Cargo build output, sparse fixtures, measurement output (`target/measure/`), bundle staging.
- Generated: yes.
- Committed: no (`/target` in `.gitignore`).

**`.planning/phases/`:**
- Purpose: GSD execution artifacts per phase (context, research, plans, summaries, verification, UAT).
- Generated: by GSD commands.
- Committed: yes per `.planning/config.json` (`commit_docs: true`), though Phase 6 plans and top-level PHASE-5..8 docs are currently untracked.

**`node_modules/`:**
- Purpose: unrelated JS tooling; not used by any Rust build or CI step.
- Generated: yes.
- Committed: no (untracked; absent from `.gitignore`, so it shows in `git status`).

**`.claude/worktrees/`:**
- Purpose: GSD/Claude worktree scratch space.
- Generated: yes.
- Committed: no (`.gitignore`).

**`measure-tmp/`:**
- Purpose: measurement scratch.
- Generated: yes.
- Committed: no (`.gitignore`).

---

*Structure analysis: 2026-12-06*
