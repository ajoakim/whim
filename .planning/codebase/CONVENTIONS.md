# Coding Conventions

**Analysis Date:** 2026-12-06

## Naming Patterns

**Files:**
- `snake_case`, one concept per module: `piecetable.rs`, `lineindex.rs`, `filesource.rs`, `textview.rs`, `hexview.rs`.
- View modules under `src/view/`; integration suites under `tests/integration/` behind a thin `tests/integration.rs` wrapper.
- Phase artifacts follow GSD numbering: `.planning/phases/05-encoding-tabs-file-change-safety/05-03-PLAN.md`.
- Markdown docs use uppercase names in `.planning/codebase/` (`STACK.md`, `ARCHITECTURE.md`) and lowercase elsewhere (`docs/measurements.md`, `README.md`).

**Functions:**
- `snake_case`, verb-first for actions (`open_blocking`, `spawn_save`, `apply_edit`, `reset_for_reload`, `poll_change`, `adopt_external`, `replay_journal`).
- Boolean/decision helpers read as questions (`save_needs_conflict_prompt`, `save_menu_enabled`, `looks_binary`, `is_dirty`).
- Worker API pattern: `spawn_<op>` → `<Op>Job`; messages `<Op>Msg`; cancellation `cancel()`; completion `is_finished()`.
- Constructors use `new`, `new_empty`, `from_source`, `open`, `default`.

**Variables:**
- `snake_case`; short names in tight loops (`pt`, `src`, `ctx`, `rx`, `tx`, `tmp`), descriptive names at module boundaries (`external_change`, `accepted_identity`, `pending_replay`, `journal_capped_pending`).
- Units and meanings are embedded in names: `HEAD_BYTES`, `SAVE_CHUNK`, `CACHE_BLOCK`, `JOURNAL_CAP`, `COPY_HARD_CAP`, `LARGE_WRAP_LIMIT`.
- Test fixtures use `TempDir`, `XorShift`, `rng`, `reference`.

**Types:**
- `CamelCase` structs/enums/traits; enum variants `PascalCase` (`SaveOutcome::SavedWithWarning`, `PollResult::Unchanged`).
- Error types are enums with explicit variants (`SourceError`, `OpenError`, `ProbeError`, `SaveFail`), user-facing detail is carried as a `String` only at the boundary (`OpenError::Io { reason }`), not as the sole error representation.
- Worker state types end in `Job`/`Msg`/`Plan`/`Outcome` (`IndexJob`, `SaveMsg`, `SavePlan`, `SaveOutcome`).
- Newtypes are used sparingly (`Selection`, `TempDir`, `StartupClock`, `RecoveryJournal`).

## Code Style

**Formatting:**
- `rustfmt` with default settings; no `rustfmt.toml` or `.rustfmt.toml` exists.
- CI enforces `cargo fmt --all --check` on the Linux test job (`.github/workflows/ci.yml`).
- Edition 2024 idioms are used freely: let-chains (`if let Some(x) = … && …`), `is_some_and`, `is_none_or`, `let … else`, `std::io::ErrorKind::StorageFull`.
- Lines are typically wrapped by rustfmt; module docs are sentence-case and end with a period.

**Linting:**
- CI runs `cargo clippy --workspace --all-targets --locked -- -D warnings` on all three OSes. No `clippy.toml` or per-lint allow list exists, so warnings are build failures.
- `unsafe` is rare (10 mentions in `src/`) and confined to platform FFI: Windows console attach (`src/main.rs`), `MoveFileExW` (`src/save.rs`), `OpenProcess`/`GetExitCodeProcess`/`CloseHandle` (`src/journal.rs`), `libc::kill` (`src/journal.rs`). Each block has a `// SAFETY:` comment (or an adjacent `SAFETY` note) explaining pointer/handle validity.
- Compile-time guards replace runtime checks where possible: 64-bit-only in `src/lib.rs`, renderer feature in `src/backend.rs`.

## Import Organization

**Order:**
1. `use crate::…` — internal modules.
2. `use <external crate>::…` — e.g. `eframe::egui`, `encoding_rs`, `memchr`, `rfd`, `lexopt`.
3. `use std::…` — standard library (often in a separate group after a blank line).

Rustfmt sorts within each blank-line-separated group; the project controls grouping manually. Examples: `src/app.rs` (crate imports, then `eframe`, then `std`), `src/doc.rs` (crate imports, then `std`), `xtask/src/measure.rs` (`std` first there because the module has no crate-internal imports).

**Path Aliases:**
- No path aliases or `use` re-exports beyond `pub use` in `src/dialogs.rs` (`pub use crate::copy::CopyTier;`).
- `crate::` absolute paths are preferred inside the library; `super::` is used inside test modules and submodules.

## Error Handling

**Patterns:**
- Typed error enums at module boundaries: `SourceError::{Changed, Io}` (`src/source.rs`), `OpenError::{Io, NotRegular, …}` (`src/open.rs`), `ProbeError` (`src/filesource.rs`), `SaveFail` (`src/save.rs`).
- User-facing text is produced at the edge: `OpenError::message()`/`short_message()`, `describe_io`, `describe_source_error`, `SaveOutcome::Failed(String)`. Lower layers do not format UI strings.
- Worker failures are sent as messages and surfaced through `Status::show_error`; the UI thread is never unwound by a worker panic path.
- File-change and truncation are recoverable states: `SourceError::Changed` → frozen/dimmed view, `path_gone` disables in-place Save, `external_change` drives a banner.
- Recovery/config parsing is best-effort: corrupt journal headers are skipped, corrupt tails stop the scan without panicking, config failures return defaults (`src/journal.rs`, `src/config.rs`).
- `Result` is preferred for fallible operations; `Option` for optional environment/platform data (`config_dir`, `recovery_dir`).
- Production code avoids `expect`/`unwrap` on user data; test helpers may `expect` fixture creation (`src/testutil.rs`, `tests/integration/…`).

## Logging

**Framework:** None.

**Patterns:**
- No `log`, `tracing`, `env_logger` or other logging framework. The only stdout/stderr writes are `--help`/`--version`/usage output in `src/main.rs` and the `--bench` machine-readable startup line in `src/bench.rs` (written through a locked stdout handle).
- Runtime feedback goes to the status bar (transient notices/errors with TTL) or native dialogs (`src/status.rs`, `src/dialogs.rs`).
- Measurement output is emitted by `xtask`, not the app.

## Comments

**When to Comment:**
- Most modules start with `//!` docs describing their responsibility and often cite requirement/decision IDs (`CORE-xx`, `EDIT-xx`, `SAVE-xx`, `ENC-xx`, `HEX-xx`, `D-xx`). Examples: `src/save.rs`, `src/journal.rs`, `src/lineindex.rs`; `src/main.rs` uses function docs instead.
- Non-obvious invariants and race/UX decisions are documented inline: generation checks, “never a whole-file read”, Windows handle-closing before replace, journal deletion only after full replay.
- Review findings are referenced by ID (e.g. `WR-1`, `WR-4`, `WR-01`) so future changes preserve the fix.
- `SAFETY:` comments are mandatory on every `unsafe` block.

**JSDoc/TSDoc:** Not applicable; Rustdoc `///` is used on public items, fields and enums. `#[doc]`-style links (`[`PieceTable`]`, `[`SourceError::Changed`]`) are common.

## Function Design

**Size:** Most helpers are short and single-purpose. Large orchestration functions are concentrated in `src/app.rs` (`drain_workers`, `apply_text_intents`, `ui`) and `src/doc.rs` (`apply_edit`, `handle_save_msg`), where the domain is inherently procedural.

**Parameters:**
- Explicit context structs reduce argument sprawl: `TextViewCtx`, `StatusCtx`, `SavePlan`, `OpenDialog` inputs.
- Dependency injection via boxes/closures for testability and thread wake-ups: `Box<dyn Fn() + Send>` notify callbacks, `Box<dyn TextSource>` worker input.
- Platform/environment inputs are passed in (e.g. `now: Instant` to `poll_change`, `identity` to `SavePlan::decide`) so pure logic can be tested.

**Return Values:**
- Workers return a Job handle; results come as messages.
- Pure transformations return values/`Result`; UI mutations return `()` or the new state (`Doc::undo() -> bool`).
- Multi-state outcomes use enums, not booleans (`PollResult`, `SaveOutcome`, `CloseChoice`, `SaveConflictChoice`).

## Module Design

**Exports:**
- The library exposes nearly all modules as `pub` in `src/lib.rs` so integration tests and `xtask`/`examples` can use them. Internal-only helpers are `pub(crate)` (e.g. `Doc::journal_broken`, test-only `LineIndex::checkpoints`).
- `src/main.rs` is a thin binary; all logic lives in the library.
- `src/view/mod.rs` is the only barrel file besides `src/lib.rs`.

**Barrel Files:**
- `src/lib.rs` registers modules alphabetically and holds the 64-bit compile guard.
- `src/view/mod.rs` declares the view submodules (`pub mod …`); there are no `pub use` re-exports.
- No `prelude`, no glob re-exports in application code.

## Project-Specific Conventions

- **Requirement traceability:** comments and module docs cite requirement IDs; phase plans/summaries are the authoritative mapping. New behavior should name its requirement ID in comments/tests where practical.
- **Size discipline:** avoid new dependencies unless they replace more code than they add; the one-field config JSON is hand-parsed to avoid serde. `Cargo.toml` features are explicit (`glow` default, `wgpu` opt-in, `accesskit` measurement-only).
- **No whole-file reads:** any new feature must consume `TextSource`/`PieceSnapshot` and chunk its work; do not add `std::fs::read` on user files.
- **Worker discipline:** long work runs on a thread, sends messages, checks an `AtomicBool` at chunk boundaries, and calls `notify` after each send; never block the UI thread on I/O or `join`.
- **Platform code:** isolate per-OS behavior behind `#[cfg]` in the owning module and keep a portable fallback (e.g. `atomic_replace` has Windows and Unix implementations; `free_space_bytes` has platform variants).

---

*Convention analysis: 2026-12-06*
