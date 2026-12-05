---
phase: 04
status: fixes_applied
depth: standard
files_reviewed: 11
findings:
  critical: 1
  warning: 6
  info: 6
  total: 13
---

# Phase 4 Review: Safe Save & Recovery

Reviewed `57da4a4..HEAD` for `src/save.rs`, `src/journal.rs`, `src/doc.rs`, `src/app.rs`,
`src/dialogs.rs`, `src/status.rs`, `src/piecetable.rs`, `src/undo.rs`, `src/lib.rs`,
`Cargo.toml`, `docs/measurements.md`, against `04-CONTEXT.md` decisions D-01..D-12.

Design choices explicitly respected (not flagged): no per-record fsync in the journal
(kernel buffers survive process crash; tail truncation handles power loss), edits dropped
during an in-flight save, streaming rewrite instead of mmap, in-place patching for
same-length overwrites, lossy path storage in journal headers is flagged only where it
causes edit loss (WR-1).

The save engine itself (`save.rs`) is solid: atomic temp-file + replace, free-space
pre-check with saturation-safe arithmetic, cancel cleans the temp file, stale generations
are ignored, error mapping is clear, and hostile/corrupt journal tails are bounded
(`new_len > JOURNAL_CAP` refuses allocation). The findings below concentrate on the
*interactions* between save, undo history, and the recovery journal — the seams where
the phase's "never lose user edits" promise is weakest.

## Critical

### CR-1: Undo after a save resurrects already-saved edits in the journal — crash recovery then corrupts the document

**Files:** `src/doc.rs` — `undo()` lines 306–313, `rebuild_journal()` lines 497–514,
`handle_save_msg()` line 424 (`mark_clean`); interacts with `src/undo.rs` `entries()`
lines 137–142.

**What happens:** After a successful save, `handle_save_msg` rebases the piece table,
bumps the version, marks the stack clean at the *new* version (D-03), and — per D-03 —
the pre-save undo entries **survive** in the stack with their old `version_before`
values. Now the user presses Ctrl+Z (a very common "I just saved, oh wait" action):

1. `undo()` pops a *pre-save* entry `E`. The buffer revert itself is content-correct
   (positions match the rebased buffer), but `self.undo.is_dirty(E.version_before)`
   compares against the post-save `clean_version`, so it is always `true` for a
   pre-save entry → the `rebuild_journal()` branch is taken.
2. `rebuild_journal()` re-records **every remaining undo entry** — which are all
   *pre-save* edits that are already baked into the on-disk baseline — as journal
   records on top of that baseline.
3. If the app crashes before the next save, `scan_journals` offers this journal and
   `replay_journal` re-applies the saved edits a **second time** (e.g. a saved insert
   of `"X"` at offset 5 inserts `"X"` again), producing silently corrupted recovered
   content. If the user then saves, the corruption is persisted to disk.

The same seam exists on `redo()` (`doc.rs:335–340`): redoing a pre-save entry calls
`journal_edit(entry.offset, old_len, &entry.new_bytes)`, journaling an edit that is
already in the baseline. Also note the version bookkeeping means a doc can never return
to "clean" by undoing pre-save edits (`version_before` can never equal the post-save
`clean_version`), so the `journal = None` branch is unreachable for exactly the entries
that need it.

This directly violates the invariant `rebuild_journal`'s own doc comment claims
("the rebuilt journal never resurrects edits the user undid") and the phase goal of
never producing a wrong recovery.

**Suggested fix:** Make the journal baseline explicit instead of deriving it from undo
versions. Simplest robust option: when a save succeeds, clear (or mark-truncate) the
undo stack's *journal relevance* — e.g. record a `journal_base_version` on `Doc`; in
`rebuild_journal`, only record entries whose `version_after > journal_base_version`
(entries created after the last save), and in `undo()`, when popping an entry with
`version_before <= journal_base_version`, skip the rebuild entirely (the inverse of a
saved edit is not representable in the append-on-baseline journal model — either
disallow undoing past the save point, or on crossing it treat the doc as clean-at-
baseline for journaling purposes and drop the journal). At minimum, add a test for
"edit → save → undo → crash → recover" asserting the recovered bytes equal the
pre-undo buffer, which fails today.

## Warning

### WR-1: Recovery deletes the journal *before* the edits are safely replayed; open failure or path mismatch loses them silently

**Files:** `src/app.rs` — `start_recovery()` line 215 (`remove_file`), replay match
lines 511–512, open-failure branch lines 523–529; `src/journal.rs` line 157
(`to_string_lossy`).

**Why it's a problem:** `start_recovery` deletes the journal file first, then queues a
replay that only fires if (a) the open worker succeeds **and** (b) `doc.path` compares
`==` to the journal's stored base path. Three loss paths:

- The open worker's `Err` branch (app.rs:523–529) never consumes or re-queues
  `pending_replay`; the records now exist only in memory. A crash before a successful
  open, or a quit, loses every edit — with the journal already gone, even the manual
  fallback is gone. (A stale `pending_replay` also lingers and can fire much later
  against an unrelated re-open of the same path.)
- The journal stores the base path via `to_string_lossy()`; on Unix, non-UTF-8 paths
  round-trip to a *different* `PathBuf` (U+FFFD), so `base.is_file()` fails (recovering
  into Untitled instead of the file) or the equality match at line 512 fails — the
  replay is silently skipped and the journal is already deleted. Same class: case or
  normalization differences between the journaled path and the re-opened path.
- `replay_journal` skips records that fail to apply and only reports a count; a
  partially-applied recovery is presented as success.

**Suggested fix:** Delete the journal only after replay has succeeded (or after the
user dismisses the recovered doc / saves it). On the open-`Err` branch, clear or
re-surface `pending_replay` (e.g. re-show the banner). For matching, compare on a
canonicalized path, or store the path as raw bytes (OS string bytes) in the journal
header instead of lossy UTF-8. Surface skipped records in the "Recovered N of M"
message (the Untitled branch already does; the file branch at line 514–518 does not).

### WR-2: Startup scan treats a *running* instance's live journal as a crash leftover; Discard deletes it

**Files:** `src/app.rs` — `WhimApp::new()` lines 112–117; banner Discard lines
1123–1126.

**Why it's a problem:** There is no single-instance enforcement in the codebase (no
`interprocess`/named-pipe usage), and `journal.rs` itself acknowledges concurrent
instances ("created exclusively so concurrent instances never share one" — the pid in
the file name exists precisely for that). If Whim instance A is running with unsaved
edits (journal actively appended), launching instance B makes B's startup scan offer
A's journal: **Discard** deletes A's live journal — A silently loses all crash
protection for its remaining session — and **Recover** injects another document's
edits into B and deletes the journal A is still writing to.

**Suggested fix:** The journal name already embeds the pid. At scan time, skip (or
de-prioritize) journals whose pid is not the current process when that pid is still
alive (`tasklist`/`/proc` check, or simply skip journals created within this session's
lifetime is not enough — cheapest correct fix: on Windows use `OpenProcess`/`OpenProcessW`
liveness or `CreateToolhelp32Snapshot`; on Unix `kill(pid, 0)`). Alternatively, when a
journal is discovered, try to take an exclusive lock on it (the owning instance holds
one) and skip files it cannot lock.

### WR-3: `rebuild_journal` silently drops edits evicted from the undo stack, so recovery replays an incomplete edit history

**Files:** `src/doc.rs` — `rebuild_journal()` lines 497–514; `src/undo.rs` —
`evict_if_needed()` lines 158–173, `MAX_ENTRIES = 1000` / `MAX_BYTES = 64 MiB` lines
7–8.

**Why it's a problem:** The journal is append-only and faithfully holds *every* edit,
but the undo stack is bounded. After >1000 edits (or 64 MiB of retained undo bytes),
the oldest entries are evicted. Any subsequent dirty-undo triggers `rebuild_journal`,
which rewrites the journal from `undo.entries()` only — the evicted earliest edits are
gone from the journal. A crash then replays a history missing its first edits: the
recovered document is silently wrong (later records still reference original-file
offsets, so they apply, but the early content changes never happen).

**Suggested fix:** Track a journal watermark: records appended to the journal are only
safe to truncate down to the point the undo stack can still describe. When an eviction
would remove an entry older than the journal's derivable prefix, either keep the
journal append-only and stop rebuilding below the watermark (append only new records;
rebuild is then impossible — combine with CR-1's fix by keeping journal records keyed
to versions), or refuse to rebuild and fall back to "journal kept as-is minus a
truncation at the watermark". Simplest safe behavior: if any entry was ever evicted
while the journal was live, mark the journal non-rebuildable and leave it append-only.

### WR-4: `patch_in_place` validates only file *length*, so an external same-length modification is silently patched over

**Files:** `src/save.rs` — `patch_in_place()` lines 419–440 (length check lines
424–430); caller `SavePlan::InPlace` construction in `SavePlan::decide` lines 118–123.

**Why it's a problem:** The in-place path exists to protect the user's file, but its
only staleness guard is `meta.len() != expected_len`. If the file changed on disk since
open *without* changing length (another editor saved different content of the same
size — common with hex/binary tools, or a sync tool), the patches are written into the
modified file, mixing the external content with Whim's stale original bytes. The
rewrite path has the same blind spot in spirit (it overwrites everything from the
snapshot), but the in-place path is the one advertised as "patch the user's file", and
the journal already stores a stronger identity `(len, mtime)` that could be reused.
This is also a small TOCTOU window between the `metadata` check and the write open.

**Suggested fix:** Pass the doc's `FileSource` identity (`(len, modified)` — already
captured at open) into `SavePlan::InPlace` and re-check both fields in
`patch_in_place` right before opening for write; refuse with the existing "file changed
on disk" message on mismatch. (`FileSource::check_identity` semantics already exist in
`filesource.rs:161–167`.)

### WR-5: `saving_label` gets stuck when the doc is replaced mid-save — status bar shows a dead "Saving N%" with an inert ✕

**Files:** `src/app.rs` — label set at line 205, only cleared in the save-message drain
at lines 596/600, which runs only `if let Some(doc) = self.doc.as_mut()` **and** only
while `doc.save_job` exists; `new_empty_doc()` lines 142–148 and the open-worker success
branch (line 521) replace `self.doc` outright; `Doc::reset_for_reload`
(`src/doc.rs:546–548`) takes and cancels the job.

**Why it's a problem:** Dropping the old `Doc` drops its `SaveJob`, whose `Drop`
cancels the worker — but the `Cancelled` message is then never drained (the job is
gone), and nothing else clears `saving_label`. The status bar keeps showing
"Saving …"/"Saving N%" forever with a ✕ / Esc cancel that does nothing (the Esc branch
at app.rs also gates on `doc.save_job.is_some()`). Cosmetic, but it misinforms the
user about a state that no longer exists, and the same stale label can appear over an
unrelated new document.

**Suggested fix:** Clear `self.saving_label = None` wherever the doc is replaced or the
save job is dropped without message processing: `new_empty_doc`, the open-worker success
branch, `reset_for_reload` callers, and the `begin_save_to` early-return when the doc
vanished. Alternatively centralize: a helper `fn end_save_ui(&mut self)`.

### WR-6: Recovery replaces the currently open document without any dirty-document check

**Files:** `src/app.rs` — `start_recovery()` lines 233–242 (`request_open` at 237,
`new_empty_doc` at 242).

**Why it's a problem:** The recovery banner is visible for the whole session, not just
at startup. If the user has opened (or typed into) a document and then clicks
**Recover**: the base-file branch calls `request_open`, whose success branch assigns
`self.doc = Some(doc)` (app.rs:521), discarding the current doc — and the Untitled
branch calls `new_empty_doc()` unconditionally. Any unsaved edits in the *current* doc
are lost with no confirmation (the app has no dirty-close prompt anywhere today, but
recovery is new code that performs the discard automatically, and one of the discarded
docs is itself recovered content). Note also the discarded doc's `Doc::drop` deletes
its journal (D-10 Drop semantics) — so the current doc's edits vanish from both memory
and disk.

**Suggested fix:** Before consuming a recovery session, check `self.doc.as_ref().is_some_and(|d| d.is_dirty())` and either defer recovery (keep the banner / re-queue the
session) or prompt. At minimum, guard the Untitled branch the same way.

## Info

### IN-1: `.whim-tmp-*` temp files leak on process kill; no startup cleanup

**File:** `src/save.rs` — `temp_path_for()` lines 470–474; creation at line 285.

A kill between temp creation and `atomic_replace` (or app exit immediately after
`SaveJob::drop`, before the worker deletes the file) leaves `.whim-tmp-<pid>-<n>` in
the user's directory — for a multi-GB save that's a multi-GB orphan. Suggest a
best-effort startup sweep of `.whim-tmp-<current-pid>-*` (and optionally stale
`.whim-tmp-*` older than a day) in the app init, mirroring the journal scan.

### IN-2: Temp save files are world-readable and predictably named on multi-user Unix systems

**File:** `src/save.rs` — line 285 (`OpenOptions::new().write(true).create_new(true)`).

The streamed content (potentially sensitive) sits in the destination directory with
default `0666 & ~umask` permissions and a guessable name for the duration of the save.
`create_new` prevents symlink hijack of the *creation* itself, which is the main risk;
the residual issue is content disclosure. On Unix, consider
`OpenOptionsExt::mode(0o600)`; on Windows it's already ACL-inherited from the directory.

### IN-3: No directory fsync after `rename(2)` on POSIX — rename may not survive power loss

**File:** `src/save.rs` — `atomic_replace()` unix lines 408–411.

The temp file is `sync_all()`ed, but the *rename* itself is not durable without an
fsync of the containing directory; after a power loss the destination can be missing or
the temp file reappear. Per-record journal fsync is deliberately omitted (D-09), but
dir-sync after the atomic replace is the standard companion to the temp+rename pattern
and costs one syscall per save. Same applies to journal creation/deletion durability,
which matters less given the tail-tolerant parser.

### IN-4: Cancel arriving after the last chunk (or during `sync_all`) is ignored — the save completes anyway

**File:** `src/save.rs` — `rewrite_save()` loop lines 305–347, replace at 367–377.

The cancel flag is only sampled inside the chunk loop and not again before
`atomic_replace`. A user who hits Esc/✕ during the final chunk's flush still gets the
file replaced and a `Done` message. Not dangerous (the replacement is complete and
valid), but it contradicts the UI's cancel affordance and the D-04 promise; a final
`cancel.load()` check before `atomic_replace` (mapping to `Cancelled` + temp delete)
would close the window.

### IN-5: Pre-epoch mtime loses sub-second precision, causing a spurious "file changed" recovery note

**File:** `src/journal.rs` — `encode_mtime()` lines 371–376.

For times before the Unix epoch, nanoseconds are dropped (`(… , 0)`), so the decoded
`SystemTime` never equals the recorded identity's mtime, and `start_recovery`'s strict
`t == m` comparison (app.rs:220–224) always reports "file changed". Extremely rare
(files with pre-1970 mtimes do occur with some sync tools); consider comparing with a
1-second tolerance instead of exact equality, which would also harden against
filesystem timestamp granularity differences (FAT 2s, network shares).

### IN-6: `same_length_patches` duplicates Add-buffer content into the patch vector

**File:** `src/piecetable.rs` — lines 621–656 (`bytes.to_vec()` at 653).

For a large same-length replace (the eligible case is bounded by what the UI allows,
but nothing enforces it), the patch list copies every changed byte out of the add
buffer, transiently doubling that memory. Since `patch_in_place` only needs the bytes,
this is acceptable; if huge same-length replaces become reachable, consider patching
directly from the add buffer slices instead of materializing a `Vec` per run.

---

**Overall:** the save engine and journal formats are well-built and well-tested
(173 tests, good hostile-input coverage in `journal.rs` tests). The critical finding is
a real data-corruption path in recovery, and WR-1/WR-2/WR-3 are all instances of the
same theme: the journal's fidelity is only as good as the assumptions about *what* the
undo stack and the filesystem still look like when the journal is rewritten or
consumed. Fixing CR-1 and WR-1 before shipping would go a long way; WR-2..WR-6 and the
infos are addressable incrementally.

## Review Fixes

All critical and warning findings fixed on `master` (branch point `fc1c025`).
`cargo build`, `cargo test` (179 passed), `cargo clippy --all-targets -- -D warnings`
and `cargo fmt --check` all pass at HEAD.

### FIXED

- **CR-1** — *Undo after a save resurrects already-saved edits in the journal*
  (`8c6ab72`, together with WR-3). The journal is now strictly **append-only** and is
  never rebuilt from the undo stack: `rebuild_journal()` is deleted, and `undo()`
  appends the **inverse record** of the undone edit (replace the edit's `new_bytes`
  back with its `old_bytes`). This preserves the invariant "replaying the journal over
  the base file reproduces the buffer exactly" across saves, evictions and undo/redo
  ping-pong; `redo()` dropping back to the clean baseline now deletes the journal so a
  stale inverse can never corrupt recovery. Regression test
  `doc::tests::undo_after_save_crash_recovers_post_undo_content`
  (edit → save → undo → crash → replay asserts the recovered bytes equal the post-undo
  buffer), plus `undo_appends_inverse_records_never_resurrecting_undone_edits`.
- **WR-1** — *Recovery deletes the journal before the edits are replayed* (`6cca3b0`).
  `start_recovery` no longer deletes the journal up front. Base-file path: the journal
  is deleted only after the open worker delivers the matching doc **and every record
  applied** (a partial replay keeps the file as a manual fallback). Untitled path:
  deleted only after a full synchronous replay. An open failure or a path mismatch
  re-surfaces the session in the recovery banner instead of stranding or silently
  dropping `pending_replay`. The file branch now reports "Recovered n of m" like the
  Untitled branch. *Sub-item deferred:* storing the base path as raw OS-string bytes
  instead of lossy UTF-8 (non-UTF-8 Unix paths) — a journal header format change; the
  re-surface behavior now makes a skipped replay recoverable rather than lossy.
- **WR-2** — *A running instance's live journal offered for recovery/discard*
  (`49bba8e`). Journal file names embed the owning pid; the startup scan now skips
  journals whose pid belongs to another **live** process (`journal_from_live_process`:
  `OpenProcess` + `GetExitCodeProcess` on Windows, `kill(pid, 0)` on Unix; inconclusive
  checks conservatively treat the pid as alive, so a live journal is never offered).
  Tests cover name parsing (strict `journal-<pid>-<millis>` form), pid liveness across
  a process lifecycle, and that the current process's own journals are never filtered.
- **WR-3** — *`rebuild_journal` drops evicted undo edits* (`8c6ab72`, together with
  CR-1). Fixed by the same mechanism: with no rebuild path, the journal records every
  edit the moment it is applied, so undo-stack eviction (1000 entries / 64 MiB) can no
  longer remove records, and undo's inverse record does not depend on what the stack
  still remembers. Regression test `doc::tests::journal_survives_undo_stack_eviction`
  (bounded stack, 4 edits with 2 evicted, undo, then full replay reproduces the
  post-undo buffer).
- **WR-4** — *`patch_in_place` validates length only* (`66ff92d`). `SavePlan::InPlace`
  now carries the doc's `FileIdentity` `(len, modified)` captured at open;
  `patch_in_place` re-checks both fields **through the open write handle** immediately
  before patching (also narrowing the TOCTOU window) and refuses an external
  same-length modification with the existing "file changed on disk" error. Regression
  test `save::tests::patch_in_place_refuses_external_same_length_modification`.
- **WR-5** — *`saving_label` sticks when the doc is replaced mid-save* (`6cca3b0` for
  the open-worker path, `8021c64` for the rest). `saving_label` is cleared in
  `new_empty_doc`, in the open-worker success branch, and on `begin_save_to`'s
  vanished-doc early return — everywhere the old `Doc` (and its un-drainable
  `Cancelled` message) is dropped.
- **WR-6** — *Recovery replaces a dirty open doc without confirmation* (`8021c64`).
  The recovery banner's **Recover** now defers with a status hint ("Save or close the
  current document before recovering") while the open doc is dirty; the session stays
  queued for retry instead of being consumed and its content (plus the current doc's
  edits and journal) discarded.

### DEFERRED

- **WR-1 sub-item:** journal header stores the base path via `to_string_lossy()`; on
  Unix, non-UTF-8 paths still round-trip lossily. Fixing it means a header format
  change (raw OS-string bytes + version bump). The WR-1 fix above turns a failed path
  match from silent loss into a re-surfaced banner, so the residual risk is a
  repeated-prompt annoyance, not edit loss.
- **IN-1 … IN-6** (info findings): out of scope for this fix pass; addressable
  incrementally as noted in the review (temp-file startup sweep, `0600` temp modes on
  Unix, dir fsync after rename, final cancel check, mtime tolerance, patch-vector
  materialization).