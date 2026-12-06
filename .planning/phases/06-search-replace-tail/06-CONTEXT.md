# Phase 6: Search, Replace & Tail - Context

**Gathered:** 2026-12-05
**Status:** Ready for planning
**Mode:** Autonomous defaults (user directed `gsd-autonomous` to run without pausing)

<domain>
## Phase Boundary

User can find and replace across files of any size with live results, and follow a growing file. Requirements: SRCH-01, SRCH-02, SRCH-03, SRCH-04, SRCH-05, OPEN-08.

Scope is the active document. Every tab owns its own query, options, results and tail state; switching tabs preserves them. No cross-file/project-wide search in this phase.

</domain>

<decisions>
## Implementation Decisions

### Search UI
- A bottom panel hosts both the find/replace controls and the results list. Toggle with `Ctrl+F` (find) and `Ctrl+H` (replace). `Esc` closes the panel or cancels a running search.
- The panel has two compact rows: find (query, case, whole-word, regex, find next/prev, count) and replace (replacement, Replace, Replace All). The results list fills the remaining panel height.
- Panel height is resizable by dragging its top edge; the last height is kept for the session. The editor keeps focus while the panel is open so F3 / Enter can advance matches.
- No modal find dialog. This preserves Whim's tabs + editor + status bar shape: the panel is collapsible and hidden by default.

### Search Engine
- Use `regex::bytes` over a chunked stream. Literal, case-sensitive queries take a `memchr::memmem` fast path; everything else uses the regex engine with the query escaped for "plain text" mode.
- Search the current file's decoded UTF-8 text, not raw encoded bytes. For UTF-8 this is a direct byte scan. For UTF-16 and legacy encodings, a streaming `encoding_rs` decoder feeds the matcher and records a byte-offset map so matches resolve back to file offsets.
- Chunk size 1–8 MiB with an overlap equal to the query's maximum possible match length, capped at 64 KiB. A match spanning a chunk boundary is reported once, not twice.
- Cancellation is cooperative: a shared atomic flag is checked at every chunk boundary. `Esc`, closing the panel, or switching tabs cancels the running search and keeps matches found so far.
- Progress is shown in the status bar as bytes scanned / total and match count; the UI stays responsive because the search runs on a worker thread.

### Options
- Case sensitive, whole word, and regex are independent toggles. Whole-word is enforced with Unicode word boundaries on decoded text; for raw literal search it is a boundary check before and after the match.
- Regex mode uses Rust `regex` syntax. Backreferences and look-around are not supported; the error message states this clearly instead of failing silently.
- Empty query clears results and disables Find Next/Replace.
- The last query and option state are per tab and survive tab switches (not persisted across app launches in this phase).

### Results List
- Matches stream into a virtualized results list showing line number, column, and a short context snippet. Clicking a result jumps the editor to that byte offset and selects the match.
- Results are capped at 50,000 stored entries. Beyond the cap, the engine keeps counting and updating the status-bar match count but stops appending rows; the list shows "50,000+ matches — refine your search".
- The results list is cleared when the query or any option changes, and when the document is edited outside a replace operation (matches would be stale). Replace operations update the affected rows in place.

### Navigation
- `Enter` / `F3` = next match from the caret; `Shift+Enter` / `Shift+F3` = previous. Wraps at the ends and shows "Wrapped" in the status bar once.
- Navigation from the caret searches forward/backward from the current byte offset without re-scanning the whole file when the result set already covers the region; otherwise the worker continues until it finds the next match.
- `Ctrl+G` jump-to-line is unchanged and independent.

### Replace
- Replace replaces the current match if the caret/selection is on one; otherwise it advances to the next match first and replaces that.
- Replace All is one undo transaction. It streams over the file, builds the replacement into the piece table's add buffer, and commits a single undo entry. A huge replace-all shows progress and can be cancelled; cancelling before commit leaves the document unchanged, cancelling after commit is a normal undo.
- Replacement text is inserted in the document's encoding on save; the in-memory model stays UTF-8. `$1` style capture references are supported in regex mode.
- Replace All is disabled in tail mode.

### Tail Mode (OPEN-08)
- Tail mode is a per-tab, read-only follow mode toggled from the View menu and the status bar. It is only available for files opened from disk, not untitled docs.
- While tailing, the app polls the file size every 250 ms and appends newly available bytes to the view; the view auto-scrolls only when the user is already at the bottom. Scrolling up pauses auto-follow and shows a "Follow" chip to resume.
- Tail mode disables editing, save, replace and undo for that tab (with a status-bar notice). Turning tail off restores normal editing on the current content.
- If the file is truncated or deleted while tailing, tail mode stops and the standard file-change safety path takes over; no panic.
- Tail mode reuses the existing background polling/worker patterns from Phase 5.

### Progress and Errors
- A failed regex shows an inline error under the query field and does not start a search.
- A file read error during search stops the worker, keeps results found so far, and reports the error in the status bar.
- No search state is written to the recovery journal; search is view state, not document state.

</decisions>

<code_context>
## Existing Code Insights

### Reusable Assets
- `src/doc.rs`: `Doc` owns the active `TextSource`/`PieceTable`, encoding, EOL, dirty state, save/undo, and Phase 5 polling — the search worker reads from the same snapshot/stream.
- `src/piecetable.rs`: add-buffer edits and `TextSource` reads; replace-all should batch edits here.
- `src/undo.rs`: bounded undo stack; replace-all needs one transaction entry.
- `src/filesource.rs`: positional chunk reads and chunk cache; the search stream can reuse the cache.
- `src/lineindex.rs`: line index for turning byte offsets into line/column and for tail-mode line starts.
- `src/encoding.rs`: `encoding_rs` decode/encode helpers; reuse for the streaming decoder.
- `src/app.rs`: tab strip, menus, status bar, worker polling, and Phase 5 banner patterns.
- `src/status.rs`: progress/notice/error messages already support long-running operations.
- `src/dialogs.rs`: worker + channel + `request_repaint` pattern to copy.

### Established Patterns
- Long-running work runs on a background worker with progress and cancel; results come back over a channel and wake the UI with `ctx.request_repaint()`.
- Per-tab state lives on `Doc`/tab, not global.
- UI stays minimal: tabs + editor + status bar; transient panels are collapsible.
- All file access is positional; never load the whole file.

### Integration Points
- `src/app.rs`: new bottom panel, menu entries (Edit > Find/Replace, View > Tail), shortcuts, worker drain, per-tab search state.
- `src/doc.rs`: snapshot access for the search worker; apply replace transaction; tail append.
- New `src/search.rs` (engine, matcher, streaming decoder, result model) and `src/searchpanel.rs` or `src/view/searchpanel.rs` (UI).
- `src/lineindex.rs`: offset → line/column for results and tail.
- `src/status.rs`: progress, match count, tail/follow notices.

</code_context>

<specifics>
## Specific Ideas

- Follow the visual language of the Phase 5 file-change banner and the existing status-bar notices rather than introducing a new design system.
- Results list should feel instant: virtualized rows, no per-row expensive layout, and click-to-jump.
- Tail mode should be obviously read-only so users do not think they are editing a live log.

</specifics>

<deferred>
## Deferred Ideas

- Multi-file / folder-wide search and replace (not in Phase 6 requirements; revisit later).
- Persisting search history across launches.
- Search in hex view (byte-pattern search) — not required by SRCH-01..05.
- Look-around/backreferences beyond Rust regex syntax.
- Tail mode editing / log rotation handling beyond truncation and deletion.

</deferred>
