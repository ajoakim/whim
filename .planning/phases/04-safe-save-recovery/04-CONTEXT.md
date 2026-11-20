# Phase 4: Safe Save & Recovery - Context

**Gathered:** 2026-11-19
**Status:** Ready for planning

<domain>
## Phase Boundary

User can save edits to files of any size safely (atomic temp-file rewrite with free-space pre-check, progress, and cancel), patch same-length hex overwrites in place, Save As to a new path, get clear permission/read-only errors, preserve unedited bytes bit-for-bit, and recover unsaved edits from a crash recovery journal on next launch. Requirements: SAVE-01, SAVE-02, SAVE-03, SAVE-04, SAVE-05, SAVE-08, SAVE-09.

</domain>

<decisions>
## Implementation Decisions

### Atomic Save & Windows Replacement
- D-01: Rewriting save streams `PieceSnapshot` in 4 MiB chunks into a sibling temp file (`.whim-tmp-<pid>-<n>`) in the destination directory, calls `sync_all()`, closes the open `FileSource` handle before atomic replacement on Windows (`MoveFileExW` / `fs::rename`), and reopens `FileSource` cleanly.
- D-02: Free disk space pre-check before rewriting save (`GetDiskFreeSpaceExW` on Windows, `statvfs` on Unix); refuses with a clear error if `free_bytes < needed_bytes + 16 MiB`.
- D-03: Undo history survives save: `clean_version` updates to the post-save buffer version, and `PieceTable` re-bases onto the newly saved `FileSource` while preserving the `UndoStack`.
- D-04: Save runs on a background worker thread with throttled 100 ms progress (`Saving N%` + `✕` cancel / `Esc`); cancelling deletes the temp file and leaves the original untouched.

### In-Place Patching, Save As & Permissions
- D-05: Same-length overwrites saving to the same path automatically patch in place via `PieceTable::same_length_patches()` (`seek_write` / `write_all_at` + `sync_all()`), requiring zero extra disk space (`SAVE-02`).
- D-06: `File > Save` (`Ctrl+S`) saves backed files or opens Save As for `"Untitled"`; `File > Save As...` (`Ctrl+Shift+S`) opens native `rfd::FileDialog::save_file()` on a background worker and updates `doc.path`/`doc.name` on completion.
- D-07: Read-only files and permission errors produce clear, actionable error messages in the status bar (`SAVE-08`), never silent failures or panics.
- D-08: Unedited bytes are streamed verbatim — line endings, BOM, encoding, and invalid UTF-8 sequences are preserved bit-for-bit (`SAVE-04`).

### Crash Recovery Journal
- D-09: Append-only length-prefixed binary journal (`src/journal.rs`) under OS app-data dir (`%LOCALAPPDATA%/whim/recovery/`, `$XDG_DATA_HOME/whim/recovery/`, `~/Library/Application Support/whim/recovery/` — std env vars, zero new crates) recording path, file identity `(len, mtime)`, and edit ops `(offset, old_len, new_bytes)`.
- D-10: Append each edit immediately; delete the journal file on clean save or clean app exit.
- D-11: On startup, detect leftover journal(s) and show a dismissible recovery banner (`"Unsaved edits found for {name}."` with `Recover` and `Discard` buttons). `Recover` reopens the base file (or Untitled) and replays edits, leaving the doc dirty.
- D-12: Journal size capped at 64 MiB; exceeding the cap stops appending and shows a one-time status notice.

</decisions>
