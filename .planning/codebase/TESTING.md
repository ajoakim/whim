# Testing Patterns

**Analysis Date:** 2026-12-06

## Test Framework

**Runner:**
- Rust built-in test harness (`cargo test`); no external test runner or dev-dependencies in `Cargo.toml`.
- Workspace: library + `xtask` member; CI runs `cargo test --workspace --locked`.
- Config: none (no `nextest.toml`, no custom harness).

**Assertion Library:**
- Standard `assert!`, `assert_eq!`, `assert_ne!`, `matches!`, `Result::unwrap_err`/`expect`.
- No `proptest`, `quickcheck`, `insta`, `mockall` or `rstest`.

**Run Commands:**
```bash
cargo test --workspace --locked          # All unit + integration + xtask tests
cargo test --test integration            # Phase 5 cross-module suite only
cargo test <module>::tests               # One module, e.g. piecetable::tests
cargo fmt --all --check                  # Format gate (CI, Linux)
cargo clippy --workspace --all-targets --locked -- -D warnings  # Lint gate (CI, all OSes)
cargo xtask check-size --max-mb 15        # Stripped binary size gate
cargo xtask measure --runs 10             # Startup / idle footprint / CPU harness
```

**Current status (2026-12-07):** the workspace builds and the suite passes. The latest workspace run has 392 library tests, 16 integration tests, 24 xtask tests and 19 vendored `egui-mermaid` tests; clippy and fmt are clean. The Phase 6 search/replace UI and tail mode are still missing, and no GUI automation harness exists.

## Test File Organization

**Location:**
- **Co-located unit tests:** every source module except a few tiny ones has `#[cfg(test)] mod tests` at the bottom of the same file.
- **Separate integration tests:** `tests/integration.rs` is a 7-line target wrapper using `#[path = "integration/encoding_tabs_safety.rs"] mod encoding_tabs_safety;`; the suite lives in `tests/integration/encoding_tabs_safety.rs` (533 lines, 16 tests).
- **xtask tests:** `xtask/src/{size,measure,sparse,bundle}.rs` carry unit tests for the tooling (not counted in the 263 below, which cover `src/` + `tests/`).

**Naming:**
- Test functions are descriptive `snake_case` sentences: `empty_insert_delete_replace`, `huge_20gib_edits_read_zero_original_bytes`, `random_edits_match_vec_reference`, `stale_open_generation_is_dropped`, `save_conflict_prompt_rules`, `same_length_patches_detects_pure_overwrites`.
- Module-level test modules are always named `tests`.
- Platform-specific tests use `#[cfg(windows)]` / `#[cfg(unix)]` inside the owning test module where needed.

**Structure:**
```
src/
  <module>.rs            # production code + #[cfg(test)] mod tests at bottom
  testutil.rs            # test-only helpers (compiled only under cfg(test))
tests/
  integration.rs         # test target wrapper
  integration/
    encoding_tabs_safety.rs
xtask/src/
  size.rs / measure.rs / sparse.rs / bundle.rs  # tooling + tests
```

## Test Structure

**Suite Organization:**
```rust
#[cfg(test)]
mod tests {
    use super::*;

    fn sample_doc() -> Doc {
        // build a deterministic fixture
    }

    #[test]
    fn edit_then_undo_restores_bytes() {
        let mut doc = sample_doc();
        doc.apply_edit(0..2, b"XY", EditOrigin::Text, false).unwrap();
        assert!(doc.undo());
        assert_eq!(read_clamped(&doc.buffer, 0, 4).unwrap(), b"abcd");
    }
}
```

**Patterns:**
- **Setup:** constructors and small helpers (`test_app()`, `MemSource::new`, `CountingVirtualSource`, `open_doc(path)`), or `TempDir::new()` for filesystem tests.
- **Teardown:** RAII via `TempDir`'s `Drop` (`std::fs::remove_dir_all`); no global cleanup hooks.
- **Assertions:** exact byte equality after edits, version/len checks, enum equality for outcomes, error variant matching for failures.
- **Determinism:** fixed PRNG seeds (`XorShift::new(0xC0FFEE)`, `42`); worker/timing tests use short `std::thread::sleep` calls (e.g. `src/save.rs`, `src/copy.rs`, `src/lineindex.rs`, `src/app.rs`) inside bounded deadlines; integration uses `recv_timeout`.

## Mocking

**Framework:** None.

**Patterns:**
```rust
// In-memory TextSource used across piece-table and view tests.
struct MemSource { data: Vec<u8> }

// Virtual 20 GiB source that counts reads, proving no original bytes are touched.
struct CountingVirtualSource { len: u64, reads: AtomicU64 }

// Notify callback stub for workers.
let notify: Box<dyn Fn() + Send> = Box::new(|| {});
```

**What to Mock:**
- File content at the `TextSource` boundary when the test is about edit/read logic.
- The UI wake-up callback (`Box<dyn Fn() + Send>`) when a worker only needs to be drained by the test.
- App tab/open state by pushing a `Tab` with a hand-built `PendingOpen` channel (see `stale_open_generation_is_dropped` in `src/app.rs`).

**What NOT to Mock:**
- Filesystem behavior: save/reload/identity tests use real files in `TempDir` because atomic replace, mtime identity and permission behavior are the subject under test.
- Encoding behavior: tests use real `encoding_rs` codecs and real byte fixtures rather than stubbing the codec.
- Worker threads: tests spawn the real worker and drive its channel, rather than replacing it.

## Fixtures and Factories

**Test Data:**
```rust
// src/testutil.rs
TempDir::file("sample.txt", b"line 0\r\nline 1");
fixtures::tiny_lines(3);       // b"0\n1\n2"
fixtures::crlf_lines(2);       // b"line 0\r\nline 1"
fixtures::long_line(12);       // b"abcdefghijab" (no newline)
fixtures::invalid_utf8();      // bytes with 0xFF/0xFE and a truncated 0xC3
fixtures::cjk_lines(2);        // Japanese/Chinese/Korean lines
fixtures::random_text(&mut rng, 500, 10); // deterministic mixed text
```

**Location:**
- `src/testutil.rs` is `#[cfg(test)]`-only, so integration tests duplicate a small `TempDir` helper in `tests/integration/encoding_tabs_safety.rs`.
- Fixture bytes are generated deterministically; no binary fixture files are committed (except font assets used at runtime, not tests).

## Coverage

**Requirements:** None enforced; no coverage tooling or threshold in CI.

**View Coverage:**
- Not configured (no `cargo-llvm-cov`, `tarpaulin` or codecov step in `.github/workflows/ci.yml`).

## Test Types

**Unit Tests:**
- Scope: pure logic and module-level behavior — piece table operations and random differential edits, line-index math, encoding detection/conversion, selection/word bounds, scroll boundaries, go-to grammar, undo bounds/coalescing, save-plan decisions, journal record/replay/corruption, config JSON, status formatting, text/hex layout helpers, tab/close state.
- Count: **392 library tests** in the current workspace run, plus 16 integration tests, 24 xtask tests and 19 vendored-crate tests. Search/replace coverage is in `src/search.rs` and `src/replace.rs`; Markdown/table/Mermaid render tests are included.

**Integration Tests:**
- Scope: public library surface only — `open_blocking` → `Doc` → edits → save → re-open; encoding/EOL round-trips; multi-file Lifecycle (tab-model operations at the document layer); SAVE-06/07 polling, adopt-external, path-gone and reload. See `tests/integration/encoding_tabs_safety.rs`.
- Uses real files in a `TempDir`; drains save workers with `recv_timeout(500 ms)` and a 30 s deadline.
- Phase 5 intentionally did not test the private `Tab` UI strip; that layer is covered by 05-02 unit tests plus manual UAT (see `.planning/phases/05-encoding-tabs-file-change-safety/05-VERIFICATION.md`).

**E2E Tests:**
- Not used. No GUI automation (no `egui_kittest`, Playwright, or OS-level driver). Manual UAT checklists live in `.planning/phases/*/*-HUMAN-UAT.md` / verification docs.

## Common Patterns

**Async Testing:**
```rust
// Worker tests drain the real channel with a bounded timeout.
let job = doc.save_job.as_ref().expect("save job running");
let msg = job.rx.recv_timeout(Duration::from_millis(500))?;
if let Some(outcome) = doc.handle_save_msg(msg, Box::new(|| {})) {
    assert_eq!(outcome, SaveOutcome::Saved);
}
```

**Error Testing:**
```rust
let err = pt.overwrite_byte(6, b'X').unwrap_err();
assert!(err.is_changed());

assert!(matches!(
    CompiledQuery::new("[", options),
    Err(SearchError::InvalidRegex { .. })
));
```

**Differential / stress testing:**
- `random_edits_match_vec_reference` applies 500 random insert/delete/replace/overwrite operations to a `PieceTable` and compares against a `Vec<u8>` reference, with periodic full reads.
- `huge_20gib_edits_read_zero_original_bytes` builds a 20 GiB virtual source and asserts edits/reads never touch original bytes.

## CI Test Matrix

- `.github/workflows/ci.yml` `test` job runs on `windows-latest`, `ubuntu-22.04`, `macos-latest`: format (Linux only), clippy all targets with `-D warnings`, `cargo test --workspace --locked`.
- `gate` job (glow/wgpu × 3 OSes) builds release binaries, runs `cargo xtask check-size` (hard 15 MiB for glow), measures startup/RSS/CPU (`cargo xtask measure`, hard runtime budgets on macOS real GL; report-only on software-GL Windows/Linux), and measures `examples/bare.rs`. A separate `syntax-size` job builds `--features syntax`, runs the probe and hard-gates 15 MiB.
- No test uses network access; CI installs Linux GL dependencies and Mesa separately.

## Test Coverage Gaps

- **GUI interaction:** no automated tests for menus, tab strip clicks, dialogs, drag & drop, keyboard shortcuts or IME composition; Phase 5 manual UAT was recorded as SKIP for the automated agent (`.planning/STATE.md`).
- **Search/replace/tail:** the engines exist and are tested; the panel/F3/Replace UI, tail mode and search marking are not implemented (Phase 6 plans 06-03…06-06).
- **Markdown and highlighting:** Markdown/table/Mermaid rendering is shipped and smoke-tested; syntax highlighting and search marking are not implemented (Phase 7).
- **macOS Apple Events / file associations / single instance:** not implemented or tested (Phase 8).
- **Fuzzing:** no cargo-fuzz targets for journal parsing, piece-table invariants, encoding conversion or config parsing; corruption tests are hand-written.
- **Failure injection:** save tests cover permissions/space/identity logically, but no fault-injection harness for mid-write crashes or disk-full during the final rename.
- **Performance regressions:** only the `xtask measure`/`check-size` CI gates, no per-commit benchmark trend or threshold for open-to-first-page on 20 GiB.
- **Build state:** no blocker; `cargo test --workspace --locked` and the three-OS CI matrix run the current suite successfully.

---

*Testing analysis: 2026-12-06; refreshed 2026-12-07 by the Plan 9 truth pass.*
