# Phase 7 Summary (partial)

## Markdown (VIEW-01, VIEW-02) — complete

- `.md`, `.markdown`, `.mdown`, `.mkd`, `.mkdn` tabs toggle between source and rendered Markdown from **View > Rendered Markdown** or `Ctrl/Cmd+Shift+M`.
- Rendered content is read-only, with a visible `Rendered Markdown · read-only` label. Cut, paste, undo/redo and select-all are disabled; pending clipboard edits complete safely without mutating a rendered doc.
- Rendering reads at most the first 1 MiB and caches the parsed model until the buffer version, encoding or length changes. External changes invalidate the cache.
- The display model is bounded (4k blocks, 20k spans, 8k table cells, 32 KiB spans, 128 KiB code blocks); a truncated preview says so and points to Source.
- Safety: raw HTML is inert text, images render as alt-text placeholders with no network/file access, only `http(s)`/`mailto` links up to 8 KiB are clickable, and link destinations are shared with `Arc<str>`.
- CommonMark/GFM tables, task lists, strikethrough, headings, block quotes, nested lists and list-continuation indentation are rendered natively with egui.
- Tests cover parsing/model shape, cache invalidation, bounded source reads, budget limits, inert HTML/images, link allowlisting/sharing, list indentation, renderer smoke coverage and rendered-mode edit rejection.

## Remaining in Phase 7

- VIEW-03/04/05: viewport syntax highlighting for standalone code files and fenced code blocks, with large-file/long-line disablement and a status notice.
- VIEW-06: custom Sublime syntax definitions.
- SRCH-06: search-match marking in the editor.
