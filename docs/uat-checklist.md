# Manual GUI sign-off checklist

This checklist covers the Phase 5 and Phase 6 flows that automated tests cannot see.
Run it on a real window, once per OS, with a release build.
Record the build date and the OS in the sign-off line at the end.

## Encoding and first line

Make a test file first: a CSV that starts with a UTF-8 BOM (`EF BB BF`), contains
accented text (for example `café`), and uses CRLF line endings.

- [ ] Open the CSV. The status bar shows the detected encoding and EOL.
  Expected: `UTF-8` and `CRLF`.
- [ ] Switch the view to the table preview.
  Expected: the header row and the accented row show with no broken characters.
- [ ] Choose the encoding menu, then "Re-interpret as UTF-16 LE".
  Expected: line 1 and the table preview change at once. The old text does not stay.
- [ ] Do not reopen the file. Scroll away and back, and switch between text and table.
  Expected: the new text stays. No old row comes back.
- [ ] Undo (Ctrl+Z) and redo.
  Expected: the file bytes do not change. Re-interpret is a view change only.
- [ ] Save the file.
  Expected: the file is still UTF-8 with the BOM on disk. No bytes were rewritten.
- [ ] Close the tab and open the file again.
  Expected: the chosen encoding comes back without a prompt, because Whim remembers it for this path.
- [ ] Choose "Use automatic detection for this file" in the encoding menu.
  Expected: the saved choice is forgotten and the file reloads with detected UTF-8.
- [ ] Open a UTF-16 LE file without a BOM and repeat the table check.
  Expected: the rows decode as UTF-16 LE, and the status bar names the codec.

Tip: turn on View > Show codec marker. The codec of the visible rows is painted in the
bottom-right corner in any build. If the marker shows `old rows` or a `want:` label in the
warning color, capture a screenshot and attach it. Help > Copy diagnostics copies the codec,
size, EOL and first bytes to the clipboard; paste it into the report.

## Tabs

- [ ] Open three files. Switch tabs with the strip and with the keyboard.
  Expected: each tab keeps its own scroll position and encoding label.
- [ ] Edit a tab, then close it.
  Expected: a save prompt appears. Cancel keeps the tab open and the edit intact.
- [ ] Close the last tab.
  Expected: the window shows the empty state, and no stale status text stays.

## External change

- [ ] With a file open, append a line from another program and wait about two seconds.
  Expected: a warning offers Reload or Keep editing.
- [ ] Choose Reload.
  Expected: the new line shows, and the caret stays near its old place where possible.
- [ ] Repeat, then choose Keep editing.
  Expected: the editor keeps your edits. Confirm that the appended bytes are visible;
  today they can stay hidden until Reload. Mark this as known gap if they do.

## Search and replace

- [ ] Search a literal string in a large file. Watch the results stream in.
  Expected: the count grows, Cancel stops the job, and clicking a result jumps to it.
- [ ] Search a regex with a capture group, then use Replace All with `$1`.
  Expected: all matches change, and one Ctrl+Z restores them all.
- [ ] Press F3 past the last match.
  Expected: the search wraps and shows a notice.

## Tail mode

- [ ] Turn on View > Tail for a growing log.
  Expected: new lines appear and the view follows them.
- [ ] Scroll up while tailing.
  Expected: following pauses, and a Follow chip appears.
- [ ] Try to type in the tailing tab.
  Expected: editing is blocked, and the status bar says why.

## Save and recovery

- [ ] Save an edited copy of a large file and cancel the save halfway.
  Expected: the original file is unchanged.
- [ ] Kill the app from the task manager with unsaved edits, then start it again.
  Expected: a Recover banner appears, and Recover restores the edits.
- [ ] Discard the recovery.
  Expected: the banner goes away and the journal entry is removed.

## Sign-off

- Build:
- OS and version:
- Date:
- Tester:
- Failures or notes:
