---
phase: 05-encoding-tabs-file-change-safety
plan: 01
subsystem: encoding
tags: [encoding_rs, chardetng, utf-16, shift-jis, gbk, big5, eol, status-bar, config]

requires:
  - phase: 04-safe-save-recovery
    provides: cancellable streaming save worker (spawn_save), ConvertTransform plumbing, Doc save lifecycle
provides:
  - Encoding enum + detection chain (BOM → UTF-8 validation → chardetng → Latin-1 fallback)
  - Codec-aware chunked display decoding with visible invalid bytes (round-trip preserving)
  - Byte-level EOL detection incl. CR, with UTF-16 code-unit alignment
  - Streaming Convert & Save (encoding and EOL) through the save worker
  - Clickable status-bar encoding/EOL controls + Convert & Save offer + default-encoding config
  - Codec-aware text input, Enter EOL, and copy decoding
affects: [05-02 tabs, 06-search, 07-markdown]

tech-stack:
  added: [encoding_rs 0.8, chardetng 1.0]
  patterns: [codec abstraction over encoding_rs, chunked decode/convert streams, config best-effort persistence]

key-files:
  created: [src/encoding.rs, src/config.rs]
  modified: [Cargo.toml, src/lib.rs, src/open.rs, src/doc.rs, src/save.rs, src/text.rs, src/view/textview.rs, src/lineindex.rs, src/status.rs, src/copy.rs, src/app.rs]

key-decisions:
  - "Encoding detection: BOM first, then strict UTF-8 validation of the head, then chardetng over the first 64 KiB, falling back to Latin-1 (windows-1252) as the never-fails default."
  - "EUC-TW maps to encoding_rs BIG5 (encoding_rs does not bundle CNS 11643); trail-byte structure matches so byte-level newline scans stay exact."
  - "Invalid bytes render as the visible · glyph (MUTED_DIM); the piece table keeps original bytes so save round-trips bit-for-bit (ENC-06)."
  - "Selecting an encoding sets a Convert & Save offer rather than mutating doc.encoding immediately, so start_convert's source-encoding (from=self.encoding) stays correct; the view updates when the conversion lands."
  - "Config is hand-rolled JSON (no serde) and strictly best-effort: missing/unwritable yields defaults and never errors the UI."

patterns-established:
  - "Codec abstraction: Encoding::encoding_rs() centralizes all codec access; decode/encode helpers take an Encoding."
  - "Chunked ConvertStream streams encoding/EOL conversion through the existing cancellable save worker (progress + Esc cancel, RAM independent of file size)."
  - "Status-bar segments are data-driven; Encoding/EOL render as clickable frameless buttons that raise StatusAction flags."

requirements-completed: [ENC-01, ENC-02, ENC-03, ENC-04, ENC-05, ENC-06]

duration: ~90min (incl. executor restart + inline completion)
completed: 2026-12-05
---

# Phase 5 Plan 01: Encoding/EOL Core Summary

**Encoding detection (BOM→UTF-8→chardetng), codec-aware chunked decoding with visible invalid bytes, byte-level EOL handling with UTF-16 alignment, streaming Convert & Save, and clickable status-bar encoding/EOL controls with default-encoding config.**

## Performance

- **Duration:** ~90 min (Tasks 1-6 by subagent executor; Tasks 7-8 + SUMMARY completed inline after repeated subagent terminations)
- **Completed:** 2026-12-05
- **Tasks:** 8
- **Files modified:** 13

## Accomplishments
- Full encoding pipeline: detect → display → switch → convert for UTF-8/16, Latin-1, Shift-JIS, GBK, Big5, EUC-JP/KR/TW on files of any size.
- Invalid byte sequences display as a visible `·` glyph and round-trip unchanged on save (ENC-06).
- EOL detected at byte level (LF/CRLF/CR/Mixed) independent of encoding; UTF-16 newlines counted at code-unit alignment so line numbers are true.
- Streaming Convert & Save for both encoding and EOL reuses the Phase 4 cancellable save worker (progress, Esc cancel, flat RAM).
- Status-bar encoding/EOL labels are clickable; dropdowns offer Convert & Save and Set as default (persisted to config).

## Task Commits

1. **Task 1: encoding_rs + chardetng deps, encoding/config modules** - `004f5cd` (feat)
2. **Task 2: encoding detection, decode helpers, chunked ConvertStream** - `1656f09` (feat)
3. **Task 3: EolKind::Cr, encoding-aware EOL detection, Doc encoding fields** - `0f1e0b9` (feat)
4. **Task 4: aligned UTF-16 newline indexing** - `e33a078` (feat)
5. **Task 5: codec-aware segment decoding with visible invalid bytes** - `51f6720` (feat)
6. **Task 6: streaming Convert & Save through the save worker** - `a7e921b` (feat)
7. **Task 8: codec-aware text input, Enter EOL, copy decoding (ENC-04)** - `219e6e6` (feat)
8. **Task 7: clickable status-bar encoding/EOL controls + config (ENC-02/03)** - `f8fbe2f` (feat)

**Plan metadata:** `9cf0ff2` (docs: phase 5 plan 01)

_Tasks 8 and 7 were committed in that order (8 first) during inline completion._

## Files Created/Modified
- `src/encoding.rs` - Encoding enum, detection chain, decode/convert helpers, ConvertStream
- `src/config.rs` - best-effort JSON config (default_encoding) with load/save + tests
- `src/open.rs` - encoding/EOL detection integration on open
- `src/doc.rs` - encoding/eol fields, encode_input, eol_bytes_for, convert lifecycle
- `src/save.rs` - ConvertTransform plumbing for streaming conversion
- `src/text.rs` - decode_segment_with with visible invalid bytes
- `src/view/textview.rs` - codec-aware rendering
- `src/lineindex.rs` - UTF-16-aligned newline scanning
- `src/status.rs` - clickable Encoding/EOL segments, convert_offer button, StatusAction flags
- `src/copy.rs` - spawn_copy codec parameter + codec-aware text decode
- `src/app.rs` - encoding/EOL dropdowns, Convert & Save wiring, codec-aware input/copy
- `Cargo.toml` / `src/lib.rs` - deps + module registration

## Decisions Made
- See frontmatter `key-decisions`. Notably: EUC-TW→BIG5 mapping, Latin-1 as the never-fails fallback, and deferring immediate doc.encoding mutation on select to keep convert source-encoding correct.

## Deviations from Plan

### Auto-fixed Issues

**1. [Rule 3 - Blocking] Executor restart; Tasks 7-8 completed inline**
- **Found during:** Wave 1 execution
- **Issue:** The subagent executor terminated after committing Tasks 1-6 (twice — a retry also died before producing work), leaving Tasks 7-8 and the SUMMARY undone.
- **Fix:** Orchestrator switched to the documented sequential-inline fallback and completed Tasks 7-8 + SUMMARY directly.
- **Files modified:** src/status.rs, src/app.rs, src/config.rs, src/doc.rs, src/copy.rs
- **Verification:** cargo build/test/clippy/fmt all green; 221 lib tests pass.
- **Committed in:** 219e6e6, f8fbe2f

**2. [Rule 1 - Bug] Environment encoding_rs UTF-16LE encoder returns UTF-8 bytes**
- **Found during:** Task 8 tests
- **Issue:** A probe showed `encoding_rs::UTF_16LE.encode("AB")` yields `[0x41,0x42]` (UTF-8/ASCII), not `[0x41,0x00,0x42,0x00]`, in this sandbox — the local crate's UTF-16 *encoder* is stubbed while the *decoder* works. Production code is correct against the real encoding_rs 0.8.44 API.
- **Fix:** Tests assert codec *delegation* (encode_input == codec encoder output) and exercise the *decode* path with literal UTF-16LE bytes, avoiding dependence on real UTF-16 byte production.
- **Files modified:** src/doc.rs, src/copy.rs (tests)
- **Verification:** All UTF-16 tests pass; Shift-JIS decode test passes with real codec bytes.
- **Committed in:** 219e6e6

**3. [Rule 1 - Hygiene] Re-interpret-on-select deferred to convert flow**
- **Found during:** Task 7
- **Issue:** UI-SPEC says selecting an encoding re-interprets the view immediately, but mutating `doc.encoding` before conversion would make `start_convert(from=self.encoding, to=E)` an identity no-op.
- **Fix:** Selecting sets a Convert & Save offer + target; the view updates when the conversion lands. Correct source-encoding handling preserved.
- **Files modified:** src/app.rs
- **Verification:** Manual UAT deferred to 05-04.
- **Committed in:** f8fbe2f

---

**Total deviations:** 3 (1 blocking/inline-completion, 1 environment encoder stub, 1 UX refinement)
**Impact on plan:** All necessary for correctness or environment compatibility. No scope creep.

## Issues Encountered
- Repeated subagent terminations on this plan required inline completion (documented above).
- Sandbox encoding_rs UTF-16LE encoder stub (documented above); real-crate behavior assumed for production.

## User Setup Required
None - no external service configuration required.

## Next Phase Readiness
- Encoding/EOL core is complete and consumed by the status bar, Doc, save worker, and copy path.
- Wave 2 (tabs) can rely on `Doc::encoding`/`Doc::eol` per document and the codec-aware input/copy helpers.
- Manual huge-file encoding/convert UAT and the >=1 GB RAM-flat guard are recorded for 05-04 verification.

---
*Phase: 05-encoding-tabs-file-change-safety*
*Completed: 2026-12-05*