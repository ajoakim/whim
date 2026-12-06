---
phase: 06-search-replace-tail
plan: 01
subsystem: search
tags: [search, regex, memchr, streaming, cancellation, utf-16, shift-jis, gbk, latin1, worker]
requires:
  - phase: 05-encoding-tabs-file-change-safety
    provides: Encoding::encoding_rs/is_utf16, BOM-aware open pipeline, per-doc encoding state
  - phase: 03-editing-undo-hex-overwrite
    provides: PieceTable snapshot/version contract consumed by search workers (integration in 06-03)
provides:
  - SearchOptions, SearchError, CompiledQuery (literal memmem fast path + Rust regex, case/whole-word)
  - Streaming scan over TextSource with 4 MiB windows, 64 KiB decoded overlap, bounded deferred matches, cooperative cancel, result cap
  - Encoding-aware exact file-offset mapping for UTF-8, UTF-16 LE/BE and legacy codecs
  - SearchMsg/SearchJob/spawn_search worker API with 512-match batches and 16-chunk/250 ms progress
affects: [06-02 replace, 06-03 panel, 06-04 navigation, 06-05 tail, 06-06 verification, 07-markdown marking]

tech-stack:
  added: [regex 1.13 (std/perf/unicode, no C/Oniguruma)]
  patterns:
    - "Chunked decode at decoder-safe boundaries plus a checkpoint map, rather than a long-lived Decoder"
    - "Checkpoint every 1 KiB of decoded text; encode one segment per checkpoint, not one character at a time"
    - "Deferred boundary matches are trimmed from the first unprocessed offset; a match that exceeds MAX_DEFERRED_BYTES stops the scan"
    - "Windows that do not decode exactly are dropped and mapping restarts at the next raw boundary, never through replacement characters"
    - "std::sync::mpsc worker: batches of 512, progress every 16 chunks or 250 ms, notify after every send"

key-files:
  created:
    - src/search.rs
  modified:
    - Cargo.toml
    - Cargo.lock
    - src/lib.rs

key-decisions:
  - "Literal case-sensitive non-whole-word queries use a boxed memchr::memmem::Finder; every other query uses regex::Regex over decoded UTF-8. Boxing keeps the matcher enum small."
  - "Each raw window is decoded independently after backing up to a character/code-unit boundary. All supported codecs are stateless (UTF-16 surrogate pairs are kept whole by the boundary check), so no decoder state is carried between windows; this makes window reads independent and testable."
  - "Mapping uses (decoded, raw) checkpoints recorded by re-encoding one 1 KiB decoded segment per checkpoint. Latin-1 uses one byte per char even for undefined C1 bytes; other codecs use encoding_rs::encode."
  - "If a boundary match cannot complete before safe_end, scanning defers it and trims only up to the first unprocessed offset. A deferred match is capped at MAX_DEFERRED_BYTES (8 MiB + 64 KiB); exceeding it stops the scan with SearchMsg::Error instead of retaining the file."
  - "A window that cannot decode exactly is never searched or mapped; it is counted in undecodable_windows and mapping restarts at the next raw boundary. Replacement characters cannot shift later offsets."
  - "Configured overlap is raised to at least one literal pattern or 64 KiB for regex, and chunk requests are raised to at least 4 bytes, so zero overlap and sub-character windows remain correct."
  - "Result cap counts every match but calls on_match and map_range only for the first max_results; truncated becomes true once the cap is reached. Replace All will pass usize::MAX."
  - "SearchJob does not join on Drop: dropping cancels cooperatively so the UI thread never blocks on a huge scan."

requirements-completed: [SRCH-01, SRCH-05]
duration: ~60min (across executor sessions)
completed: 2026-12-06
status: complete
commits: 3
plan_head_before: 4f301f5
plan_head_after: c57d09b
---

# Phase 6 Plan 01: Streaming Search Engine Summary

**A cancellable, chunked search engine now compiles literal and Rust-regex queries, streams matches from any `TextSource`, caps stored results at 50,000 while counting all matches, and maps results back to exact file bytes for UTF-8, UTF-16 LE/BE, Shift-JIS, GBK and Latin-1. Window seams keep regex/word context, undecodable bytes trigger a bounded retry rather than wrong offsets, and oversized regex matches stop safely. 37 search tests and the full 282-unit/16-integration suite pass; clippy and fmt are clean.**

## Performance

- **Duration:** ~60 min across executor sessions (implementation, debug, verification)
- **Completed:** 2026-12-06
- **Tasks:** 4/4 (Task 1 was already scaffolded; Tasks 2-4 implemented and verified)
- **Files created/modified:** 4 production files plus this summary

## Accomplishments

- `CompiledQuery` supports empty-pattern rejection, literal case-sensitive fast path, Unicode
  whole-word, case-insensitive matching, Rust regex syntax, and a clear
  `"backreferences and look-around are not supported"` error suffix.
- `scan` streams raw windows through `TextSource::read_range`, keeps a decoded overlap tail, and
  reports boundary-spanning matches exactly once. Cancellation is checked at every window.
- `spawn_search` batches up to 512 matches, emits progress every 16 windows or 250 ms, and ends
  with `Done`, `Cancelled` or `Error`; tests cover batches, progress values, truncation,
  cancellation, read errors, and an oversized-match error.
- Encoding offsets are exact: UTF-16 LE/BE with BOM, a UTF-16BE surrogate-pair emoji, Shift-JIS
  across 12-byte windows, GBK, Latin-1 after 0x80, invalid Latin-1 bytes, and a skipped UTF-8 BOM
  are all asserted by decoding `raw[start..end]` back to the matched text.
- The MemSource byte counter and a per-read recording source prove positional reads stay at or
  below the requested window size, never a whole-file load. A 100 KiB regex match longer than the
  64 KiB overlap is retained across many 8 KiB windows and found once at EOF; a match larger than
  the deferred cap stops the scan instead of growing without bound.
- Window seams retain one decoded character of left context, so whole-word and `^`/`\A` anchors are
  not evaluated as if every trimmed window were a new file. Undecodable windows reset behind a
  non-word sentinel and retry with exponential byte skips, preserving valid matches later in the
  same read.
- `ScanOutcome` reports `scanned`, `total`, `matches`, `stored`, `truncated`, `cancelled`,
  `unmapped`, `oversized`, and `undecodable_windows` (failures are skipped, never panics).

## Task Commits

1. **Tasks 2-4: query model, chunked scanner, encoding map, worker API** — `087358d` (feat)
   - `src/search.rs` (new), `Cargo.toml` (regex), `Cargo.lock`, `src/lib.rs` (module registration)
2. **Audit fixes: bounded memory, exact-only windows, segment checkpoints, cap short-circuit** —
   `ad6fc48` (fix)
   - `src/search.rs` plus worker/config-edge regressions
3. **Audit fixes: seam left context, character-boundary safe_end, invalid-window retry** —
   `c57d09b` (fix)
   - `src/search.rs` plus seam/reset/same-window-invalid regressions

Task 1's regex dependency and `pub mod search;` were already present in the working tree and are
included in the first commit. The plan summary itself is committed separately as planning metadata.

## Verification

| Check | Result |
|-------|--------|
| `cargo test -p whim --lib search::` | **37 passed**, 0 failed |
| `cargo test --workspace` | **282 unit + 16 integration + 23 xtask**, 0 failed |
| `cargo clippy -p whim --all-targets -- -D warnings` | clean |
| `cargo fmt --check` | clean |
| MemSource read bound | passes (`bytes_read <= len + overlap * windows`) |
| Worker channel | 512+88 batches then `Done`; progress, truncation, cancellation, read error and oversized error covered |

The plan's manual 200 MB sparse-file smoke is **not run by this automated executor**; the byte
bound and worker tests are automated proxies. The 200 MB progress/cancel smoke remains recorded
for 06-06 UAT.

## Deviations from Plan

### 1. [API] `memchr::Finder` has no `find_at`

- **Found during:** first compile.
- **Issue:** memchr 2.8.3's `Finder` exposes `find(&[u8])`, not `find_at`.
- **Fix:** slice `hay.as_bytes()[from..]` and add `from` back to the returned index. No copy, same
  fast path.
- **Verification:** literal, case, boundary, overlap and read-bound tests pass.

### 2. [Design] No long-lived `DecodedScan`/`encoding_rs::Decoder`

- **Found during:** implementation.
- **Issue:** the plan sketched a persistent decoder and checkpoint ring. Carrying decoder state
  across windows makes each read depend on all previous windows and complicates cancellation,
  window re-reads and exact mapping.
- **Fix:** every window is decoded independently after backing up to a safe boundary. Every
  supported codec is stateless; UTF-16 surrogate pairs are never split because a trailing high
  surrogate fails the exact decode and the window shrinks. Checkpoints record exact
  `(decoded, raw)` pairs every 1 KiB, and mapping re-encodes at most one interval.
- **Why this is equivalent:** all required codecs (UTF-8, UTF-16 LE/BE, Shift-JIS, GBK, Big5,
  EUC-JP/KR/TW/windows-1252) decode independently at complete boundaries. Tests assert
  round-trip decoding of every mapped raw range.
- **Files:** `src/search.rs`.

### 3. [Bug found by test] Deferred boundary match was dropped by trimming

- **Found during:** UTF-16LE chunked test after the first trim adjustment.
- **Issue:** trimming to `safe_end` removed the start of a match that began before `safe_end` but
  ended after it; trimming to `safe_end - overlap` could also drop it when the match was longer
  than the overlap.
- **Fix:** the scanner tracks a `deferred` flag. A deferred match keeps the trim point at the first
  unprocessed offset; otherwise the scan position advances to `safe_end`. A long-regex test
  (`a+` over 100 KiB with 8 KiB windows and overlap 1) prevents regression.
- **Verification:** `regex_match_longer_than_overlap_survives_many_windows` plus all encoding tests.

### 4. [Test fixture] Shift-JIS plan sample contained two matches

- **Found during:** first test run.
- **Issue:** `"日本語テスト日本語テスト"` contains `"語テ"` twice, so asserting one match was wrong.
- **Fix:** use `"abcdef日本語テスト"` with 12-byte windows; the single match still crosses a
  multibyte window boundary and the raw slice decodes back to `"語テ"`.

### 5. [Lint] Large matcher enum variant

- **Found during:** clippy.
- **Fix:** boxed `memmem::Finder<'static>`; regex stays inline. No behavior change.

### 6. [Hygiene] Manifest key already correct in HEAD

- **Found during:** pre-implementation inspection.
- **Issue:** the working tree briefly had `egui_system_font_provider = ... default-parameters = false`.
- **Fix:** restored `default-features = false`; the committed diff contains only the regex dependency.

### 7. [Audit fixes] Bounded memory, exact-only mapping, cap short-circuit

- **Found during:** first independent audit.
- **Issue:** a `.*`-style regex over a huge file could grow the decoded buffer without bound; legacy
  checkpointing called the encoder per character; undecodable windows could re-encode replacement
  characters to different lengths and shift later offsets; the cap still mapped matches it did not
  store; zero overlap and sub-character chunk requests could break boundary guarantees.
- **Fix:**
  - `MAX_DEFERRED_BYTES` (8 MiB + 64 KiB) stops a scan with `SearchMsg::Error` rather than retaining
    an unbounded match.
  - Windows that fail exact length round-trip decoding are dropped, counted in
    `undecodable_windows`, and mapping restarts at the next raw boundary.
  - Checkpoints encode one 1 KiB segment at a time, not one character at a time.
  - The stored cap is checked before `map_range`/`on_match`; past-cap matches only increment counts.
  - Effective overlap is at least one literal pattern (or 64 KiB for regex); effective windows are
    at least 4 bytes and even for UTF-16.
- **Verification:** 34 search tests after the first pass, including invalid Shift-JIS reset,
  oversized stop, zero-overlap, sub-character UTF-16 window, per-read bound, worker
  cancellation/error/truncation/progress; full suite green. Commit `ad6fc48`.

### 8. [Second audit] Window seams lost left context; invalid bytes dropped valid text

- **Found during:** second independent audit.
- **Issue:** trimming could start the buffer exactly at `next_start`, so `\b`/`^` evaluated against an
  artificial start and whole-word searches could false-match at a chunk seam. `safe_end` could also
  land mid-character. Separately, one undecodable byte discarded an entire 4 MiB window, losing
  valid matches later in it, and post-invalid resets looked like file starts.
- **Fix:** retain one decoded character before every resumed scan; floor `safe_end` to a character
  boundary; prepend a non-word, non-newline sentinel after an undecodable window and search after
  it; retry the same raw region with exponentially growing 1/2-byte steps so valid text after the
  bad run is still scanned. `scanned` remains monotonic across retries.
- **Verification:** `seam_keeps_context_for_whole_word_and_start_anchor`,
  `reset_after_invalid_window_keeps_anchor_context`,
  `invalid_prefix_retries_and_finds_a_later_same_window_match`; 37 search tests, full suite green.
  Commit `c57d09b`.

## Known Limitations

- A regex match larger than 8 MiB + 64 KiB stops the scan with a visible `SearchMsg::Error`; results
  streamed before it remain valid. This is deliberate: the alternative is retaining an unbounded
  match. Replace All's `usize::MAX` cap inherits the limit.
- Undecodable bytes are never mapped approximately. The scanner retries forward with exponentially
  growing byte skips, so matches after a bad run are still found; a few valid bytes before the
  recovery point may be skipped, and `undecodable_windows` records retries.
- Mapping windows are 1 KiB of decoded text; each stored match re-encodes at most that interval.
  No match is mapped through an inexact window.
- The 200 MB sparse progress/cancel smoke and all UI-facing behavior are deferred to 06-03/06-06.

## Next Phase Readiness

- 06-02 can call `search::scan(..., max_results, ...)` and `CompiledQuery::expand_replacement`
  directly. `SearchMatch` is already in file byte offsets.
- 06-03 can construct `ScanConfig { has_bom: doc.has_bom, ..Default::default() }`, spawn a
  `SearchJob`, and poll `try_recv()` for `Batch`/`Progress`/`Done`/`Cancelled`/`Error`.
- 06-04 can compile a fresh `CompiledQuery` for replace-current and map selected results through
  `read_clamped` + `decode_bytes`.
- 06-05 tail mode only needs the source append path; search does not need to change.
- `CompiledQuery` is `Clone + Send + Sync` (asserted by test); `SearchJob` owns its receiver and
  cancels cooperatively on drop.

## Self-Check: PASSED

- Files verified: `src/search.rs`, `Cargo.toml`, `Cargo.lock`, `src/lib.rs`
- Commits verified: `087358d` (engine), `ad6fc48` and `c57d09b` (audit fixes)
- `cargo test -p whim --lib search::`: 37 passed
- `cargo test --workspace`: 282 unit + 16 integration + 23 xtask passed
- `cargo clippy -p whim --all-targets -- -D warnings`: clean
- `cargo fmt --check`: clean

---
*Phase: 06-search-replace-tail*
*Completed: 2026-12-06 (search engine; UI/replace/tail plans pending)*
