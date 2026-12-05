---
phase: 05
type: ui-spec
status: draft
---

# Phase 5 UI Design Contract: Encoding, Tabs & File-Change Safety

## Design Principles

- **Minimal UI**: tabs + editor + status bar; no sidebars, toolbars, or floating panels.
- **Huge-file first**: every UI affordance must work when the file is tens of GB and the line index is incomplete.
- **Non-destructive**: never discard user data without explicit confirmation; show state clearly before acting.
- **Status bar as control surface**: encoding and EOL are primary file-state signals and must be actionable.

## Tab Strip

### Layout
- Horizontal tab bar directly below the menu bar, above the editor.
- Each tab shows: file name, optional `•` dirty indicator, optional close `×` on hover/active.
- Active tab is visually distinct (accent underline or filled background); inactive tabs are muted.
- Tabs are appended after the currently active tab. No hard limit; the strip scrolls horizontally when it overflows.

### Dirty State
- Dirty indicator: small filled dot `•` after the file name (same language as Phase 3's dirty dot).
- Close on a dirty tab: native confirmation dialog with **Save**, **Don't Save**, **Cancel**.
- Close on a clean tab: closes immediately.

### New Tab
- `Ctrl+T` creates a new `Untitled` tab and focuses it.
- `File > Open` and drag-and-drop open files in new tabs.

## Status Bar Additions

### Encoding & EOL
- Existing labels: `UTF-8`, `CRLF`, etc.
- **Encoding label is clickable**: opens a small dropdown menu listing common encodings (UTF-8, UTF-16 LE, UTF-16 BE, Latin-1, Shift-JIS, GBK, Big5, EUC-JP, EUC-KR, EUC-TW) plus "Set as default…".
- Selecting an encoding re-interprets the visible view immediately; if the byte representation changes, the document becomes dirty and a status message offers **Convert & Save** or **Re-interpret only**.
- EOL label shows `LF`, `CRLF`, `CR`, or `Mixed`; clicking it opens a similar dropdown for conversion.

### File-Change Banner
- When an open file changes on disk, show a non-modal banner above the editor:
  - Text: `File changed on disk.`
  - Actions: **Reload**, **Keep editing**, **Ignore**.
- Banner disappears after any action. If the user chooses **Reload** and the document is dirty, confirm first.

### Truncation / Deletion Error
- If the file is truncated or deleted, show a persistent status-bar error: `File unavailable: <path>`.
- Disable **Save** and **Save As** for that tab until the path is valid again.
- Keep the buffer in memory so the user can copy or Save As to a new location.

### Save Conflict
- If the file changed after the document was opened, **Save** offers:
  - **Save anyway** (overwrite)
  - **Reload first**
  - **Save As**

## Invalid Byte Display

- Invalid UTF-8 / legacy-encoding bytes render as a visible replacement glyph (`□` or U+FFFD) in the text view.
- The underlying bytes are preserved unchanged; save round-trips them bit-for-bit.

## Accessibility & Feedback

- All status messages are plain text, concise, and actionable.
- Focus remains in the editor after dropdown/banner interactions.
- Tab close buttons are keyboard reachable (`Delete` or `Ctrl+W` closes active tab with prompt).

## Out of Scope for This Phase

- Split view, minimap, file tree, command palette.
- Full hex editor enhancements (insert/delete bytes, hex search).
- Auto-detecting binary files and switching to hex view.