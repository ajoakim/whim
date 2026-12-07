# Phase 7 Summary: Syntax Highlighting & Markdown

**Status:** partial — Markdown/table/Mermaid, syntax highlighting and search marking shipped; custom syntax definitions (VIEW-06) remain.

## Markdown (VIEW-01, VIEW-02) — complete

- `.md`, `.markdown`, `.mdown`, `.mkd`, `.mkdn` tabs toggle between source and rendered Markdown from **View > Rendered Markdown** or `Ctrl/Cmd+Shift+M`.
- Rendered content is read-only, with a visible `Rendered Markdown · read-only` label. Cut, paste, undo/redo and select-all are disabled; pending clipboard edits complete safely without mutating a rendered doc.
- Rendering reads at most the first 1 MiB and caches the parsed model until the buffer version, encoding or length changes. External changes invalidate the cache.
- The display model is bounded (4k blocks, 20k spans, 8k table cells, 32 KiB spans, 128 KiB code blocks); a truncated preview says so and points to Source.
- Safety: raw HTML is inert text, images render as alt-text placeholders with no network/file access, only `http(s)`/`mailto` links up to 8 KiB are clickable, and link destinations are shared with `Arc<str>`.
- CommonMark/GFM tables, task lists, strikethrough, headings, block quotes, nested lists and list-continuation indentation are rendered natively with egui.
- CSV/TSV/Parquet table previews and Mermaid diagrams are shipped alongside the Markdown view.
- Tests cover parsing/model shape, cache invalidation, bounded source reads, budget limits, inert HTML/images, link allowlisting/sharing, list indentation, renderer smoke coverage and rendered-mode edit rejection.

## Syntax highlighting (VIEW-03/04/05, SRCH-06) — complete

- `src/syntax.rs` loads syntect's bundled syntaxes and one theme lazily, maps common file extensions, and highlights one decoded line at a time. Consecutive lines share parse/highlight state; checkpoints are copied every 256 lines. A jump starts a fresh state rather than applying stale state to non-adjacent text.
- `textview` colors only the visible layout job; selection, caret and search overlays paint above it. Files over 16 MiB and lines over 20,000 characters stay plain with a status notice.
- Rendered Markdown fences use the same highlighter through a bounded 64-block cache; unknown/oversized/absent languages stay plain monospace. Mermaid remains on its native renderer.
- Search marking uses the per-tab Phase 6 result list, not a regex re-run in the painter. The snapshot is keyed by search generation, document version, active row and count so large result sets are not copied every frame.
- The optional `syntax` feature is still lazy. The Ubuntu 22.04 release build with the integration is **15,643,024 B (14.92 MiB)**, 85,616 B under the hard 15 MiB gate; Windows is 12,371,968 B (11.80 MiB). See `docs/measurements.md` Plan 4.
- VIEW-06 (user-supplied `.sublime-syntax`) remains unchecked; no custom syntax files are loaded.

## Requirements

VIEW-01…VIEW-05 and SRCH-06 are complete. VIEW-06 remains unchecked.
