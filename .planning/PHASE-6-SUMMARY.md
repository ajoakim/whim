# Phase 6 Summary: Search, Replace & Tail

**Status:** complete for its automated scope — 6 of 6 plans delivered, 442 unit + 31 integration + 26 xtask tests green. Manual GUI UAT is recorded as `[~] SKIP` in `06-VERIFICATION.md` and remains the human sign-off item.

## Delivered

- **06-01 — streaming search engine.** Literal (memchr fast path) and Rust-regex queries with case/whole-word options; positional chunk scanning with cancellation, progress and a 50,000 stored-result cap; decoded-offset checkpoints map matches back to exact UTF-8, UTF-16 LE/BE and legacy-codec file bytes.
- **06-02 — replace transaction.** Streaming replacement planning with `$1`/`${name}` expansion, document-encoding-aware replacement text, one grouped undo transaction, atomic refusal on stale input, and cancellation before commit leaving the document byte-identical.
- **06-03 — search panel.** Per-tab `SearchState`, bottom two-row Find/Replace panel with a virtualized clickable results list, Ctrl+F/Ctrl+H shortcuts (hex view moved to Ctrl+Shift+H), worker lifecycle, tab-switch cancellation and status-bar progress/cancel.
- **06-04 — navigation and replace UI.** F3/Shift+F3 plus focus-guarded Enter navigation with single-shot wrap notice, replace-current that advances to the next match and shifts later offsets, and Replace All wired to the one-undo streaming job with progress, cancel and stale guards.
- **06-05 — tail mode.** Per-tab View > Tail with 250 ms metadata polling, at most 8 MiB appended per poll, line-index/version updates without undo or journal entries, read-only gating, Follow chip on scroll-up, and truncation/deletion handoff to the Phase 5 paths.
- **06-06 — verification.** `tests/integration/search_replace_tail.rs` (12 tests), Phase 6 footprint rows, and `06-VERIFICATION.md` with automated results, UAT checklist, deviations and requirement coverage.

## Verification

| Gate | Result |
|------|--------|
| `cargo test` | 442 unit + 31 integration + 26 xtask, 0 failed |
| `cargo clippy -p whim --all-targets -- -D warnings` | clean |
| `cargo fmt --check` | clean |
| Size (Windows, default features) | 11.06 MiB, under the 15 MiB gate |
| Startup median (20 GiB sparse, 5 runs) | 292.5 ms, under the 300 ms gate |
| Idle CPU | 0.11 % |
| Idle RSS | 70.1 MB — 0.1 MB over the 70 MB budget, documented as marginal |

## Requirements

SRCH-01…SRCH-05 and OPEN-08 are complete on automated evidence. SRCH-06 (search marking) shipped with the Phase 7 syntax work. The interactive checks for all six requirements are `[~] SKIP` in `06-VERIFICATION.md`; no manual result was fabricated.

## Known limitations

- Search results are capped at 50,000 rows (true total keeps counting); regex follows Rust `regex` semantics (no backreferences or look-around).
- Replace All retains inverse bytes for its one undo step, so memory is proportional to the replaced text, not the file; there is no 20 GiB replace smoke test.
- Tail is read-only and assumes the file keeps its encoding.
- Idle RSS is marginally over budget and startup has only 7.5 ms of headroom; both need re-checking before Phase 8 packaging.
