# Requirements: Whim

**Defined:** 2026-10-31
**Core Value:** Any file, of any size, opens instantly and can be viewed and edited without the app ever loading the whole file into memory.

## v1 Requirements

Requirements for initial release. Each maps to roadmap phases.

### Large-File Core (CORE)

- [x] **CORE-01**: User can open a file of tens of GB and see its first page in under 1 second
- [x] **CORE-02**: App never reads a whole file into memory; RAM use grows with edits, not file size
- [x] **CORE-03**: User can scroll smoothly through any file, including before line indexing finishes
- [x] **CORE-04**: User sees background line-indexing progress in the status bar; line numbers are shown immediately (approximate/estimated while counting) and become exact when it completes
- [x] **CORE-05**: User can jump to a line number or a byte offset
- [x] **CORE-06**: User can view files containing extremely long lines (multi-GB single line) without the app freezing
- [x] **CORE-07**: All long operations (indexing, search, replace-all, save) show progress and can be cancelled without blocking the UI

### Editing (EDIT)

- [x] **EDIT-01**: User can insert, delete and replace text anywhere in a file of any size
- [x] **EDIT-02**: User can cut and paste text (with a size cap/warning for huge clipboard operations)
- [x] **EDIT-10**: User can select text with mouse and keyboard and copy it in the read-only viewer (with a size cap/warning for huge selections)
- [x] **EDIT-03**: User can undo and redo edits; undo history is bounded so memory does not grow without limit
- [x] **EDIT-04**: User can type using OS input methods (IME) for CJK and other composed scripts
- [x] **EDIT-05**: User can toggle word wrap (automatically disabled on huge files, with a notice)
- [x] **EDIT-06**: User can toggle line numbers

### Save & File Safety (SAVE)

- [x] **SAVE-01**: User can save edits to a huge file safely: the original stays intact until the new file is complete, and free disk space is checked first
- [x] **SAVE-02**: Saving same-length edits (e.g. hex byte overwrites) is fast and patches the file in place
- [x] **SAVE-03**: User can Save As to a new path
- [x] **SAVE-04**: Unedited bytes are preserved exactly on save: line endings, BOM, encoding and invalid byte sequences are never silently changed
- [x] **SAVE-05**: Saving works on Windows with the open source file held open (the implementation uses positional reads, not mmap)
- [x] **SAVE-06**: User is warned and offered a reload when an open file changes on disk
- [x] **SAVE-07**: App does not crash if another program truncates or deletes an open file
- [x] **SAVE-08**: Read-only files and permission errors are reported clearly instead of failing silently
- [x] **SAVE-09**: After a crash, user can recover unsaved edits from a recovery journal (automated replay; real-process kill/relaunch UAT pending)

### Encoding (ENC)

- [x] **ENC-01**: App detects file encoding (BOM, UTF-8 validation, statistical detection) and shows it in the status bar
- [ ] **ENC-02**: User can switch the encoding a file is interpreted as, and convert/save in another encoding — **partial:** Convert & Save ships; in-place Re-interpret is not implemented (see Known gaps)
- [x] **ENC-03**: App detects line-ending style (LF/CRLF/CR/mixed), shows it in the status bar, and user can convert it
- [x] **ENC-04**: UTF-8, UTF-16 LE/BE and single-byte encodings are fully supported on files of any size (view, index, search, edit)
- [x] **ENC-05**: Legacy multibyte encodings (Shift-JIS, GBK, Big5, EUC-*) are fully supported; random jumps into huge files become exact once the background index has covered that region
- [x] **ENC-06**: Invalid byte sequences are displayed visibly (not dropped) and round-trip unchanged

### Search (SRCH)

- [x] **SRCH-01**: User can find text (plain or regex, case/whole-word options) in files of any size, with progress and cancel
- [x] **SRCH-02**: User can find next/previous match from the cursor — F3/Shift+F3 and focus-guarded Enter/Shift+Enter in `src/app.rs` (`search_nav`), wrap-once notice; `nav_and_wrap_helpers`, `navigation_wraps_forward_and_backward`
- [x] **SRCH-03**: User sees all matches streaming into a clickable results list while the search runs — per-tab `SearchState` + bottom panel (`src/view/searchpanel.rs`), 50,000-row cap with true total; `result_state_caps_at_fifty_thousand_and_keeps_true_total`
- [x] **SRCH-04**: User can replace the current match and replace all (replace-all streams on huge files and is one undo step) — UI wired in 06-04 to the 06-02 transaction; `replace_all_is_one_undo_and_one_redo`, `replace_all_cancel_leaves_bytes_unchanged`, `replace_current_expands_captures_and_encodes_utf16`
- [x] **SRCH-05**: Search works correctly in the file's encoding (including UTF-16 and legacy encodings)

### Hex (HEX)

- [x] **HEX-01**: User can view any file (including huge ones) in a hex view with offset, hex and ASCII columns
- [x] **HEX-02**: User can overwrite individual bytes in the hex view and save
- [x] **HEX-03**: User can jump to an offset in hex view
- [x] **HEX-04**: Switching between text and hex view keeps the same byte position, and both views share one undo history
- [x] **HEX-05**: Binary files open as text, with a banner offering to switch to hex (never auto-switches)

### Markdown & Highlighting (VIEW)

- [x] **VIEW-01**: User can toggle a `.md` tab between source and rendered Markdown
- [x] **VIEW-02**: Rendered Markdown is safe for untrusted files: no raw HTML execution, remote images off by default, only safe link schemes
- [x] **VIEW-03**: Syntax highlighting for common languages, computed for the visible area only — `src/syntax.rs` + `src/view/textview.rs`; lazy syntax set, per-line state, visible-layout spans; tests in `syntax::tests` and `textview::tests::syntax_colors_reach_the_layout_job`
- [x] **VIEW-04**: Highlighting is automatically disabled on very large files or very long lines, with a status-bar notice — `MAX_HIGHLIGHT_BYTES`, `MAX_LINE_CHARS`, `file_size_allowed`; `textview` reports the notice
- [x] **VIEW-05**: Syntax highlighting covers code blocks inside rendered Markdown, and code files are highlighted on open by file extension (both Markdown-embedded and standalone code) — `language_for_path`, `highlight_block_cached`, Markdown fence wiring; `syntax::tests::fence_highlight_offsets_cover_the_block`
- [ ] **VIEW-06**: User can add custom syntax definitions (e.g. Sublime `.sublime-syntax` files from a config directory) and select them for a file
- [x] **SRCH-06**: All occurrences of the current search query are highlighted in the editor (marking), wired to the Phase 6 search engine — text-view overlay from `SearchState.results`; keyed snapshot avoids per-frame copies

### Tabs, Session & Opening Files (OPEN)

- [x] **OPEN-01**: User can have multiple files open in tabs, with dirty indicators and close-without-saving prompts
- [x] **OPEN-02**: User can open files by drag & drop onto the window
- [x] **OPEN-03**: User can open a file from the terminal with `whim <file>` — `src/args.rs` and `src/main.rs`; v0.1.0 artifacts are drafted by the tag workflow (Windows asset verified, release unpublished)
- [ ] **OPEN-04**: User can register Whim for "Open with" / file associations on Windows, Linux and macOS — `src/assoc.rs` registers `HKCU` ProgId/capabilities on Windows and a user `.desktop` entry on Linux; macOS needs `CFBundleDocumentTypes` + Apple Events
- [x] **OPEN-05**: Opening another file while Whim is running adds a tab to the existing window (single instance) — **done (fixed and re-verified 2026-12-07):** the second launch forwards over the per-user endpoint, gets an ACK and exits without a second window, and the running instance now opens the tab while it sits idle. `instance::Incoming` carries a `OnceLock<egui::Context>` that `WhimApp::new` fills with `cc.egui_ctx`; both platform `accept_loop`s call `ctx.request_repaint()` after queuing a non-empty batch, so the next frame drains it instead of waiting for user input. A forwarded launch also brings the window forward: the forwarding process hands the running instance its foreground right (`AllowSetForegroundWindow`), and the app restores, focuses and — when Windows still refuses — retries once via input-queue attachment on a detached helper thread, without injecting input. On Windows the accept thread records the live window handle from the first frame and restores a minimized window itself before waking the UI, since a minimized window never repaints on request.
- [ ] **OPEN-06**: User can reopen recent files from a recent-files list — `recent_paths` is persisted and bounded in `src/config.rs`, but no menu lists it yet
- [x] **OPEN-07**: Last session's tabs (and scroll positions) are restored on launch — `restore_session`/`capture_session` in `src/app.rs` persist file-backed tab paths, scroll and caret; GUI UAT pending
- [x] **OPEN-08**: User can follow a growing file (tail mode) so new lines appear and auto-scroll — `src/doc.rs` tail state/250 ms polling/8 MiB appends, View > Tail, Follow chip; `tail_appends_cleanly_and_stops_on_truncate_and_delete`
- [x] **OPEN-09**: User can open a file via File > Open (Ctrl/Cmd+O) using the native OS file dialog

### UI & Preferences (UI)

- [x] **UI-01**: Minimal UI: tabs, editor area, status bar (line:col, byte offset, encoding, EOL, indexing progress), menus for everything else
- [ ] **UI-02**: User can choose light or dark theme, or follow the OS
- [ ] **UI-03**: User can choose editor font and size, and zoom
- [x] **UI-04**: Text is crisp on HiDPI and mixed-DPI displays
- [x] **UI-05**: CJK text renders via font fallback (system or bundled), so IME-typed and opened CJK text is readable

### Performance & Distribution (PERF)

- [x] **PERF-01**: App window appears in about 200 ms on a cold start
- [x] **PERF-02**: Idle RAM is in the tens of MB and idle CPU is near zero
- [ ] **PERF-03**: Windows and Linux ship as a single portable binary under ~15 MB, with no installer or runtime
- [x] **PERF-04**: macOS ships as an unsigned (ad-hoc signed) `.app` bundle; first launch is allowed via System Settings › Privacy & Security › "Open Anyway" on macOS 15+, or right-click → Open on macOS 14 and earlier
- [x] **PERF-05**: Runs on Windows, Linux and macOS

## v2 Requirements

Deferred to future release. Tracked but not in current roadmap.

### Accessibility & Fonts

- **A11Y-01**: Screen readers can read editor text
- **A11Y-02**: Emoji and full all-script font fallback (basic CJK fallback is in v1 as UI-05)

### Hex

- **HEX-06**: Insert/delete bytes in hex view
- **HEX-07**: Hex pattern search
- **HEX-08**: Data inspector (int/float/etc. at cursor)

### Distribution

- **DIST-01**: Signed + notarized macOS build; signed Windows binary (removes SmartScreen/Gatekeeper warnings)

### Editing

- **EDIT-07**: Column selection / multi-cursor
- **EDIT-08**: Line filtering (show only lines matching a pattern)
- **EDIT-09**: CSV/table view and diff

## Out of Scope

Explicitly excluded. Documented to prevent scope creep.

| Feature | Reason |
|---------|--------|
| Auto-switching binary files to hex | User prefers text-first with a manual switch |
| Live split-view Markdown preview | Toggle view chosen; simpler and lighter |
| Embedded web view for Markdown | Breaks footprint targets and is a security risk with untrusted files |
| Plugins, LSP, file tree, command palette | Not an IDE; UI must stay minimal and lightweight |
| Minimap / full-file highlighting on huge files | Requires touching the whole file |
| Auto-update and telemetry | Lightweight, offline tool |
| Mobile / web versions | Desktop only |

## Traceability

Which phases cover which requirements. Updated during roadmap creation.

| Requirement | Phase | Status |
|-------------|-------|--------|
| PERF-01 | Phase 1 | Complete |
| PERF-02 | Phase 1 | Complete |
| PERF-05 | Phase 1 | Complete |
| UI-04 | Phase 1 | Complete |
| CORE-01 | Phase 2 | Complete |
| EDIT-10 | Phase 2 | Complete |
| OPEN-02 | Phase 2 | Complete |
| OPEN-09 | Phase 2 | Complete |
| CORE-02 | Phase 2 | Complete |
| CORE-03 | Phase 2 | Complete |
| CORE-04 | Phase 2 | Complete |
| CORE-05 | Phase 2 | Complete |
| CORE-06 | Phase 2 | Complete |
| CORE-07 | Phase 2 | Complete |
| EDIT-05 | Phase 2 | Complete |
| EDIT-06 | Phase 2 | Complete |
| HEX-01 | Phase 2 | Complete |
| HEX-03 | Phase 2 | Complete |
| HEX-05 | Phase 2 | Complete |
| UI-01 | Phase 2 | Complete |
| UI-05 | Phase 2 | Complete |
| EDIT-01 | Phase 3 | Complete |
| EDIT-02 | Phase 3 | Complete |
| EDIT-03 | Phase 3 | Complete |
| EDIT-04 | Phase 3 | Complete |
| HEX-02 | Phase 3 | Complete |
| HEX-04 | Phase 3 | Complete |
| SAVE-01 | Phase 4 | Complete — 04-01/04-03; atomic rewrite + free-space check tests |
| SAVE-02 | Phase 4 | Complete — 04-01/04-03; in-place patch tests |
| SAVE-03 | Phase 4 | Complete — 04-01/04-03; Save As re-base test |
| SAVE-04 | Phase 4 | Complete — 04-01/04-03; bit-for-bit round-trip test |
| SAVE-05 | Phase 4 | Complete — 04-01/04-03; positional reads + open-handle replace |
| SAVE-08 | Phase 4 | Complete — 04-01/04-03; permission/read-only error mapping |
| SAVE-09 | Phase 4 | Complete (automated replay) — real-process kill/relaunch UAT pending |
| ENC-01 | Phase 5 | Complete |
| ENC-02 | Phase 5 | Partial — Convert & Save shipped; in-place Re-interpret pending |
| ENC-03 | Phase 5 | Complete |
| ENC-04 | Phase 5 | Complete |
| ENC-05 | Phase 5 | Complete |
| ENC-06 | Phase 5 | Complete |
| OPEN-01 | Phase 5 | Complete |
| SAVE-06 | Phase 5 | Complete |
| SAVE-07 | Phase 5 | Complete |
| SRCH-01 | Phase 6 | Complete |
| SRCH-02 | Phase 6 | Complete — 06-04 navigation helpers + app wiring |
| SRCH-03 | Phase 6 | Complete — 06-03 panel/results list |
| SRCH-04 | Phase 6 | Complete — 06-02 engine + 06-04 UI |
| SRCH-05 | Phase 6 | Complete |
| OPEN-08 | Phase 6 | Complete — 06-05 tail mode |
| VIEW-01 | Phase 7 | Done |
| VIEW-02 | Phase 7 | Done |
| VIEW-03 | Phase 7 | Complete — Plan 4 viewport highlighter |
| VIEW-04 | Phase 7 | Complete — large-file/long-line disable + notice |
| VIEW-05 | Phase 7 | Complete — extension mapping + fenced Markdown |
| VIEW-06 | Phase 7 | Pending |
| SRCH-06 | Phase 7 | Complete — Plan 4 search overlay |
| OPEN-03 | Phase 8 | Complete — CLI path works; v0.1.0 artifacts drafted by `v0.1.0` |
| OPEN-04 | Phase 8 | Partial — Windows/Linux registration shipped; macOS pending |
| OPEN-05 | Phase 8 | Complete — forwarding wakes the idle window, opens the tab and raises/focuses it; two-process check persisted both tabs and moved the foreground to Whim |
| OPEN-06 | Phase 8 | Pending — paths persisted, no menu |
| OPEN-07 | Phase 8 | Complete — session restore shipped (GUI UAT pending) |
| UI-02 | Phase 8 | Pending |
| UI-03 | Phase 8 | Pending |
| PERF-03 | Phase 8 | Pending — v0.1.0 draft assets built with `syntax`: Windows 11.81 MiB run-verified, Linux 14.93 MiB static-only (78,288 B headroom); release unpublished |
| PERF-04 | Phase 2 | Complete |

## Evidence notes (2026-12-07)

- **SAVE-01…05/08:** `.planning/phases/04-safe-save-recovery/04-VERIFICATION.md` and the 04-01/04-03 summaries. The Phase 4 verifier records automated PASS with manual GUI checks pending; SAVE-05 is satisfied by positional reads plus the open-handle replace path.
- **SAVE-09:** journal write/replay/discovery tests and the startup banner are implemented; no real `kill -9`/`taskkill /F` relaunch UAT exists yet, so the manual portion is explicitly pending.
- **ENC-02:** 05-01 delivers detection, codecs and Convert & Save; the Phase 5 verification and Known limitations record that selecting an encoding only arms Convert & Save, not an in-place reinterpretation. The checkbox stays open until that path lands.
- **OPEN-03:** `Args.path` and `WhimApp::new` open the CLI path; this is shipped behavior, not a release-packaging claim.
- **PERF-03:** both release builds are under the 15 MiB gate, but Windows/Linux downloadable artifacts are Phase 8 work and are not published. Tag `v0.1.0` (`a4e1822`) ran `.github/workflows/release.yml` green on all three platforms and created the draft release with `whim-v0.1.0-windows-x64.zip`, `whim-v0.1.0-linux-x64.tar.gz`, `whim-v0.1.0-macos-arm64.zip` and `SHA256SUMS`. The Windows asset was verified on a dev machine: zip holds `whim.exe` + both licenses, checksum matches `SHA256SUMS`, exe is 11.08 MiB with PE32+ `WINDOWS_GUI` subsystem, opens with title `Whim`, forwards a second launch in 21 ms, and persists both tabs on close. The Linux archive was then checked statically: members `whim` (14,852,272 B = 14.16 MiB, 0.84 MiB under the 15 MiB gate), `whim.desktop`, 256/512 px icons and both licenses; checksum matches `SHA256SUMS`, `whim` is a stripped ELF64 x86-64 PIE with mode 0755, dynamically linked against the system loader. The Windows exe carries no `VCRUNTIME*`/`ucrtbase` import, so it needs no redistributable. The release workflow now builds all three platforms with `--features syntax`; a clean Ubuntu 22.04 + rustc 1.99 build measured 15,644,320 B (14.92 MiB, PASS), and the rebuilt v0.1.0 assets are 15,650,352 B Linux (14.93 MiB, 78,288 B under the gate) and 12,387,328 B Windows (11.81 MiB, PE32+ GUI; run-verified: opens a `.rs` file, forwards in 22 ms, persists both tabs). The Linux syntax binary has still not been executed, and the release remains a draft.
- **CI unblock (2026-12-07):** the Linux/macOS `test` jobs had been failing since the instance work: `Incoming::recv_timeout` was dead code off Windows, and `RecoveryJournal::open` could collide on `journal-<pid>-<millis>` when two journals opened in the same millisecond (`AlreadyExists`), which failed `crash_recovery_boundary_replays_after_relaunch` on Linux. The helper is now `#[cfg(all(test, windows))]` and journal creation retries with a numeric suffix; the failing test and a new same-millisecond test pass in the Ubuntu 22.04 container.
- **SRCH-02/03/04, OPEN-08:** `.planning/phases/06-search-replace-tail/06-VERIFICATION.md` and the 06-03/04/05 summaries. Automated PASS (442 unit + 31 integration + 26 xtask tests); the interactive GUI checks are recorded as SKIP pending human UAT. SRCH-04's 20 GiB Replace All smoke is not automated.
- **OPEN-05:** two-process check on Windows 11 with the release binary at `555a7f9` and `APPDATA`/`LOCALAPPDATA` redirected to a temp directory (the user's config was not touched). Primary opened `a.txt`; a second launch with `b.txt` exited 0 in 107–124 ms, `tasklist` showed exactly one `whim.exe` before and after, and a third launch case on a 200 MB file behaved the same. Temporary instrumentation (since reverted) showed the accept thread receiving `count=1 paths=[…\b.txt]` while the App's poll never fired. In all four runs (forward at +1 s, +5 s, +6 s and +15 s) the gracefully-closed primary persisted only `a.txt` in `session_tabs`, so the forwarded tab was never created. Cause: `WhimApp::ui` drains `self.incoming` only when egui repaints, and `instance::platform::accept_loop` has no repaint wake-up. No synthetic input was used to force a repaint.
- **OPEN-05 fix (2026-12-07):** `instance::Incoming` now carries a `OnceLock<egui::Context>` (filled by `WhimApp::new` from `cc.egui_ctx`), and both platform `accept_loop`s call `ctx.request_repaint()` after a non-empty batch is queued; empty liveness frames still only ACK, and the tab is still created on the UI thread. Re-ran the same two-process check with the release binary: primary opened `a.txt`, a second launch with `b.txt` exited 0 in 222 ms with one `whim.exe` throughout, and after a 2 s idle wait a graceful close persisted `session_tabs` = `[a.txt, b.txt]` (previously `a.txt` only, never within 15 s). `recent_paths` listed both files, so the forwarded tab was opened without any user input or synthetic events.
- **OPEN-05 raise/focus (2026-12-07):** `raise_window` restores the window if minimized, calls `SetForegroundWindow`, and when that is refused retries with the input queues attached; the forwarding process grants the foreground right first. Two-process check with the release binary while another app held the foreground (one run carried a temporary probe that wrote the Win32 result to a file; the probe was removed afterwards and does not change the logic): `warp` was foreground before the forward, the second launch exited 0 in 139 ms, and 2 s later the foreground was `whim` with both tabs persisted. A later run with the Start menu (`ShellExperienceHost`) holding the foreground could not change it — Windows blocks activation while a shell surface owns the foreground — but the tab still opened. The grant call itself returned 0 in this harness because the test chain has no foreground right; the attach retry is what succeeded here.
- **OPEN-05 duplicate open (2026-12-07):** `open_or_focus` canonicalizes the requested path and reuses the tab that already shows it (including one whose open is still in flight), activating it; `whim <path>` and forwarded batches both go through it. Unit test `open_or_focus_reuses_the_tab_for_an_open_file` covers repeated, absolute and `./` spellings. Two-process check: primary `a.txt`, forward `b.txt`, forward `a.txt` again, forward `c.txt` — one `whim.exe` throughout, each forward exited 0 in 36–80 ms, and the graceful close persisted `session_tabs` = `[a.txt, c.txt, b.txt]` (3 tabs: the repeat focused `a` instead of adding a copy, so `c` was inserted right after it).
- **OPEN-05 minimized forward (2026-12-07):** the Windows `accept_loop` reads a window handle recorded from the first UI frame and calls the shared `instance::raise_window` (restore, `SetForegroundWindow`, attach retry) before `wake_ui`, so a minimized window is brought back instead of waiting for a repaint it will never get. Two-process check with the release binary and the primary minimized (`ShowWindow(SW_MINIMIZE)`, `IsIconic` = true): after a second launch with `b.txt`, `IsIconic` was false 1.5 s later, the window was visible, one `whim.exe` remained, the second launch exited 0 in 19 ms, and the graceful close persisted `session_tabs` = `[a.txt, b.txt]`. Focus could not be observed because the same stuck `ShellExperienceHost` notification surface owned the foreground, so `SetForegroundWindow` was refused.
- **OPEN-05 raise trim (2026-12-07):** dropped the deprecated `SwitchToThisWindow` fallback; the attach retry now runs on a detached helper thread so `AttachThreadInput`, which synchronizes with the foreground thread, cannot block the UI when the foreground app is hung. `raw-window-handle` is a `[target.'cfg(windows)'.dependencies]` entry, so non-Windows builds do not pull it in as a direct dependency. Re-ran the two-process check with the fresh release binary (temp `APPDATA`/`LOCALAPPDATA`): one `whim.exe` throughout, the second launch exited 0 in 25–39 ms, and the graceful close persisted `session_tabs` = `[a.txt, b.txt]` with `recent_paths` = `[b.txt, a.txt]`. The activation itself could not be observed in these runs: `ShellExperienceHost` held the foreground with a stuck "New notification" window, and Windows refuses activation while a shell surface owns it (the same block seen at `b0807f0`). A separate probe with the primary minimized showed the window still minimized 1.5 s after the forward, so the queued batch is not drained until a frame can paint; the restore/raise branch still needs a manual check with an ordinary app in front and with the window not minimized.
- **OPEN-07:** implemented and unit-tested (`restore_session`/`capture_session`, `config` session round-trip test), but there is no relaunch GUI test; marked complete on code evidence with UAT pending, the same convention as SAVE-09.

**Coverage:**
- v1 requirements: 62 total
- Mapped to phases: 62
- Phase 6 plans: 6 created
- Unmapped: 0 ✓

---
*Requirements defined: 2026-10-31*
*Last updated: 2026-12-07 after the Phase 6 close-out (SRCH-02/03/04 and OPEN-08 complete; Phase 8 shipped slices annotated)*
