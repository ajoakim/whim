# Phase 5: Encoding, Tabs & File-Change Safety - Context

**Gathered:** 2026-12-05
**Status:** Ready for planning

<domain>
## Phase Boundary

User can work with many files in tabs in any common encoding and line-ending style, and the app stays safe when files change on disk. Requirements: ENC-01, ENC-02, ENC-03, ENC-04, ENC-05, ENC-06, OPEN-01, SAVE-06, SAVE-07.

</domain>

<decisions>
## Implementation Decisions

### Encoding Detection & Conversion
- ENC-01: Detect encoding via BOM first; otherwise validate UTF-8, then run `chardetng` on the first ~64 KB for BOM-less files. Show the detected encoding in the status bar.
- ENC-02: Switching encoding re-decodes the visible view immediately; mark the document dirty if the byte representation changes; offer "Convert & Save" vs "Re-interpret only" in the status bar or menu.
- ENC-06: Invalid byte sequences are displayed visibly (replacement glyph / U+FFFD) but the original bytes are preserved bit-for-bit on save.
- ENC-04/ENC-05: Bundle `encoding_rs` for UTF-8/16/32, Latin-1, Shift-JIS, GBK, Big5, EUC-JP/KR/TW; use `chardetng` for detection.

### Tabs & Multi-File
- OPEN-01: Dirty tabs show a `•` indicator in the tab label (consistent with Phase 3 dirty dot).
- OPEN-01: Closing a dirty tab prompts with Save / Don't Save / Cancel.
- OPEN-01: File > Open and drag & drop add tabs; Ctrl+T creates a new untitled tab.
- OPEN-01: New tabs are appended after the current tab; no hard tab limit, tab strip is virtualized for many tabs.

### File-Change Safety
- SAVE-06: Poll `FileSource` metadata (size + mtime) periodically and on window focus; show a banner "File changed on disk" with **Reload** / **Keep editing** / **Ignore**.
- SAVE-07: If another program truncates or deletes an open file, keep the buffer in memory, show a clear status error, and disable saving until the path is valid again; never crash.
- SAVE-06: Reloading discards unsaved edits only after confirmation if the document is dirty; reload silently if clean.
- SAVE-06: If the file changed after the document was opened, offer **Save anyway** / **Reload first** / **Save As** in the status bar.

### Legacy Multibyte Encodings (ENC-05)
- ENC-05: Random jumps into huge legacy-encoded files are approximate until the background line index covers the region, then exact (consistent with Phase 2/3).
- ENC-05: Mixed/invalid sequences in legacy encodings are decoded per chunk with `encoding_rs` best-fit; invalid bytes are displayed visibly and round-trip unchanged.
- ENC-03: EOL detection is independent of encoding (byte-level LF/CRLF/CR); conversion applies the selected EOL.
- ENC-02: The encoding label in the status bar is clickable and opens a dropdown of common encodings plus "Set as default".

</decisions>

<code_context>
## Existing Code Insights

### Reusable Assets
- `src/open.rs`: binary/UTF-16/EOL heuristics, `has_utf16_bom()`, `OpenedFile` with `utf16_bom` flag.
- `src/doc.rs`: `Doc::utf16_bom`, save/recovery lifecycle, `FileSource` handle.
- `src/status.rs`: status bar already shows encoding and EOL labels; has room to make encoding clickable.
- `src/text.rs`: uses `slice::utf8_chunks` so invalid UTF-8 is preserved rather than dropped.
- `src/filesource.rs`: positional reads and chunk cache; needs metadata polling hooks.
- `src/lineindex.rs`: incremental line index that will provide exact jumps once it covers a region.

### Established Patterns
- Long-running work runs on background workers with progress/cancel.
- Status bar messages are clear and actionable (Phase 4 save errors).
- Dirty state is tracked per document (`Doc::dirty` / version).
- Recovery journal is append-only with inverse undo records.

### Integration Points
- `src/app.rs`: tab strip, menu commands, status bar, worker spawn points.
- `src/doc.rs`: encoding state, EOL state, file-change detection, save-conflict handling.
- `src/filesource.rs`: metadata polling, handle lifecycle during truncation/deletion.
- `src/status.rs`: encoding/EOL labels, file-change banner.

</code_context>

<specifics>
## Specific Ideas

No specific requirements — open to standard approaches consistent with Whim's minimal UI and huge-file constraints.

</specifics>

<deferred>
## Deferred Ideas

None — discussion stayed within phase scope.

</deferred>