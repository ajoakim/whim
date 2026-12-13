//! Per-tab document state (single tab in Phase 2–3, structured for Phase 5).
//!
//! Owns the editable [`PieceTable`], shared [`UndoStack`], [`LineIndex`], background workers,
//! [`TextView`], and [`HexView`].

use crate::copy::{CopyJob, CopyMsg};
use crate::encoding::{
    CodecStamp, ConvertTransform, Encoding, EncodingSource, Stamped, decode_bytes,
};
use crate::filesource::{self, FileIdentity, FileSource, ProbeError};
use crate::goto::{self, GotoTarget};
use crate::journal::{
    JournalRecord, JournalReplayError, RecoveryJournal, recovery_dir, validate_journal,
};
use crate::lineindex::{
    Exactness, IndexData, IndexJob, IndexMsg, LineIndex, NewlineScan, count_newlines, spawn_indexer,
};
use crate::markdown::{self, MarkdownDoc};
use crate::open::{self, Opened};
use crate::piecetable::PieceTable;
use crate::replace::{ReplaceJob, ReplaceMsg, ReplacePlan, spawn_replace_plan};
use crate::save::{SaveJob, SaveMsg, SavePlan, spawn_save};
use crate::search::{CompiledQuery, ScanConfig};
use crate::selection::Selection;
use crate::source::{EolKind, SourceError, TextSource, read_clamped};
use crate::table::{self, TableDoc, TableKind};
use crate::undo::{EditOrigin, UndoEntry, UndoItem, UndoStack};
use crate::view::hexview::HexView;
use crate::view::textview::TextView;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

/// Files larger than 64 MiB open with word wrap disabled by default (D-05).
pub const LARGE_WRAP_LIMIT: u64 = 64 * 1024 * 1024;

/// Outcome of a [`Doc::poll_change`] probe (SAVE-06/07).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PollResult {
    /// Not polled: no path / no file source, a save is in flight, or the 2 s
    /// throttle has not elapsed yet.
    NA,
    /// The file's identity still matches the accepted one.
    Unchanged,
    /// The file changed on disk; [`Doc::external_change`] now carries the new identity.
    Changed,
    /// The path no longer exists (deleted / renamed away); [`Doc::path_gone`] is set.
    Gone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TailPoll {
    /// Not polled (tail off, no path, no file source, or the 250 ms throttle).
    NA,
    /// The file length is unchanged since the last poll.
    Unchanged,
    /// `n` new bytes were appended at the old end and are now in the buffer.
    Appended(u64),
    /// The file shrank; tail stopped and the Phase 5 external-change banner owns it.
    Truncated,
    /// The path vanished; tail stopped and the Phase 5 `path_gone` path owns it.
    Gone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    Text,
    Hex,
}

#[derive(Clone, Copy, Debug)]
pub struct PendingJump {
    pub target: GotoTarget,
    pub saved_scroll_epoch: u64,
}

struct MarkdownCache {
    version: u64,
    stamp: CodecStamp,
    len: u64,
    doc: MarkdownDoc,
}

struct TableCache {
    version: u64,
    stamp: CodecStamp,
    len: u64,
    identity: Option<FileIdentity>,
    kind: TableKind,
    doc: TableDoc,
}

struct TableJob {
    version: u64,
    stamp: CodecStamp,
    len: u64,
    identity: Option<FileIdentity>,
    kind: TableKind,
    rx: Receiver<Stamped<TableDoc>>,
}

fn spawn_table_job(
    version: u64,
    encoding: Encoding,
    len: u64,
    identity: Option<FileIdentity>,
    kind: TableKind,
    source: Arc<dyn TextSource>,
    notify: Box<dyn Fn() + Send>,
) -> std::io::Result<TableJob> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("whim-parquet-preview".to_owned())
        .spawn(move || {
            let _ = tx.send(Stamped::new(encoding, table::parse_parquet_source(source)));
            notify();
        })?;
    Ok(TableJob {
        version,
        stamp: CodecStamp::of(encoding),
        len,
        identity,
        kind,
        rx,
    })
}

/// Outcome of finishing a save, as reported to the UI by [`Doc::handle_save_msg`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveOutcome {
    /// Save finished: the doc is clean at the post-save version and the undo
    /// history survived (D-03).
    Saved,
    /// The file was saved, but the doc could not re-open against the new content.
    SavedWithWarning(String),
    /// The user cancelled; the destination was left untouched (D-04).
    Cancelled,
    /// Save failed with a clear, actionable message (SAVE-08).
    Failed(String),
}

/// Result of committing a Replace All plan as one undo transaction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReplaceSummary {
    pub count: u64,
    pub first_offset: Option<u64>,
    pub byte_delta: i128,
}

/// A conversion requested through [`Doc::start_convert`]; applied when the
/// streaming save finishes (ENC-02, ENC-03).
#[derive(Clone, Copy, Debug)]
struct PendingConvert {
    to: Encoding,
    eol: Option<EolKind>,
    to_has_bom: bool,
}

pub struct Doc {
    pub path: Option<PathBuf>,
    pub name: String,
    pub file_source: Option<Arc<FileSource>>,
    pub buffer: PieceTable,
    pub undo: UndoStack,
    pub index: LineIndex,
    pub index_job: Option<IndexJob>,
    pub copy_job: Option<CopyJob>,
    pub save_job: Option<SaveJob>,
    pub replace_job: Option<ReplaceJob>,
    pub text_view: TextView,
    pub hex_view: HexView,
    pub mode: ViewMode,
    /// Source/rendered Markdown toggle for `.md` tabs (VIEW-01).
    pub markdown_rendered: bool,
    markdown_cache: Option<MarkdownCache>,
    /// Table/source toggle for CSV and TSV tabs; Parquet always shows its table.
    pub table_rendered: bool,
    table_cache: Option<TableCache>,
    table_job: Option<TableJob>,
    pub sel: Selection,
    pub binary: bool,
    /// Detected codec of the file's bytes (ENC-01); drives view decoding,
    /// indexing alignment and conversion.
    pub encoding: Encoding,
    /// How confident the encoding detection is.
    pub encoding_source: EncodingSource,
    /// The file starts with a byte-order mark.
    pub has_bom: bool,
    pub binary_banner_dismissed: bool,
    pub pending_jump: Option<PendingJump>,
    pub eol: EolKind,
    pub notice: Option<&'static str>,
    pub frozen: bool,
    /// The user made this tab read-only from Edit > Read-only. Every edit path
    /// refuses while set; the file on disk is not touched.
    pub read_only: bool,
    /// Read-only follow mode (OPEN-08); Replace All is disabled while set.
    pub tail: bool,
    /// Whether new tail bytes auto-scroll the view. Scrolling up clears it; the
    /// Follow chip sets it again.
    pub tail_follow: bool,
    /// File length observed by the last tail poll/appended chunk.
    tail_last_len: u64,
    /// Throttle state for [`Doc::poll_tail`].
    tail_last_poll: Instant,
    pub wrap_auto_disabled: bool,
    pub generation: u64,
    /// Recovery journal for unsaved edits (D-09..D-12); created lazily on the first
    /// edit, dropped on clean save / clean undo / reload / doc drop (clean exit).
    journal: Option<RecoveryJournal>,
    /// Test-only override for the journal directory; `None` uses `recovery_dir()`.
    journal_dir: Option<PathBuf>,
    /// Set when the app-data recovery dir is unavailable or journal creation failed;
    /// journaling then stays off for this doc (best-effort, never user-visible).
    /// `pub(crate)` so app-level tests can keep file-backed docs out of the real
    /// recovery dir.
    pub(crate) journal_broken: bool,
    /// One-shot pending "journal is full" notice for the UI (D-12).
    journal_capped_pending: bool,
    /// Latch so the cap notice is only ever queued once per doc.
    journal_cap_latched: bool,
    /// Conversion applied when the in-flight save finishes (see [`Doc::start_convert`]).
    pending_convert: Option<PendingConvert>,
    save_gen: u64,
    /// Status-bar progress label for this doc's save/conversion ("Saving …").
    /// Per-tab since 05-02: every tab keeps its own progress state.
    pub saving_label: Option<String>,
    /// Replace All progress as `(scanned, total, matches)`.
    pub replace_progress: Option<(u64, u64, u64)>,
    /// Per-tab status label while a Replace All plan is being built.
    pub replace_saving_label: Option<String>,
    /// Buffer version snapshotted when Replace All started; a plan is discarded
    /// if the document changed before its terminal message.
    replace_start_version: Option<u64>,
    replace_gen: u64,
    /// Status-bar progress label for this doc's copy worker ("Copying …").
    pub copying_label: Option<String>,
    /// Pending "Convert & Save as …" offer shown as a status-bar accent button
    /// (ENC-02/03); per-doc so it follows the tab that raised it.
    pub convert_offer: Option<String>,
    /// The conversion the pending offer would run: `(target encoding, optional EOL)`.
    pub convert_target: Option<(Encoding, Option<EolKind>)>,
    /// Selection range of a pending cut, applied when the copy worker delivers
    /// the cut text; per-doc so a background tab's cut lands on the right buffer.
    pub active_cut_range: Option<Range<u64>>,
    /// The `(len, modified)` identity the buffer was opened against (or last
    /// saved / adopted to). External changes are detected by comparing change
    /// polls against this (SAVE-06). `None` for untitled docs.
    pub accepted_identity: Option<FileIdentity>,
    /// A detected but not-yet-handled external change; `Some` drives the
    /// "File changed on disk." banner on the active tab (SAVE-06).
    pub external_change: Option<FileIdentity>,
    /// The identity the user dismissed via **Ignore**; recorded so that change
    /// does not re-banner, while a FURTHER change still re-triggers detection
    /// (SAVE-06). No rebase happens — stale uncached reads surface through the
    /// existing frozen/error path.
    pub acknowledged_change: Option<FileIdentity>,
    /// The file at `path` was deleted / renamed away (SAVE-07). In-place Save is
    /// disabled; the open handle is kept (Windows/Unix keep reads valid on
    /// unlinked/open files) so Save As can still evacuate the buffer.
    pub path_gone: bool,
    /// Throttle state for [`Doc::poll_change`] (see [`Doc::CHANGE_POLL`]).
    last_poll: Instant,
}

impl Doc {
    /// Creates a new empty "Untitled" editable document with no backing file (D-03).
    pub fn new_empty(generation: u64) -> Self {
        Self {
            path: None,
            name: "Untitled".to_owned(),
            file_source: None,
            buffer: PieceTable::new_empty(),
            undo: UndoStack::new(0),
            index: LineIndex::new(0, &[], NewlineScan::Bytes),
            index_job: None,
            copy_job: None,
            save_job: None,
            replace_job: None,
            text_view: TextView::new(),
            hex_view: HexView::new(),
            mode: ViewMode::Text,
            markdown_rendered: false,
            markdown_cache: None,
            table_rendered: false,
            table_cache: None,
            table_job: None,
            sel: Selection::caret(0),
            binary: false,
            encoding: Encoding::Utf8,
            encoding_source: EncodingSource::Default,
            has_bom: false,
            binary_banner_dismissed: false,
            pending_jump: None,
            eol: EolKind::Lf,
            notice: None,
            frozen: false,
            read_only: false,
            tail: false,
            tail_follow: false,
            tail_last_len: 0,
            tail_last_poll: Instant::now(),
            wrap_auto_disabled: false,
            generation,
            journal: None,
            journal_dir: None,
            journal_broken: false,
            journal_capped_pending: false,
            journal_cap_latched: false,
            pending_convert: None,
            save_gen: 0,
            saving_label: None,
            replace_progress: None,
            replace_saving_label: None,
            replace_start_version: None,
            replace_gen: 0,
            copying_label: None,
            convert_offer: None,
            convert_target: None,
            active_cut_range: None,
            accepted_identity: None,
            external_change: None,
            acknowledged_change: None,
            path_gone: false,
            last_poll: Instant::now(),
        }
    }

    /// Creates a new document from an [`Opened`] result and starts its background line indexer
    /// using `notify` to wake the UI on batched progress.
    pub fn new(opened: Opened, generation: u64, notify: Box<dyn Fn() + Send>) -> Self {
        let len = opened.len;
        let index = LineIndex::new(
            len,
            &opened.head,
            NewlineScan::for_encoding(opened.encoding),
        );
        let index_job = if len > 0 {
            opened.source.reopen_for_scan().ok().map(|scan_src| {
                spawn_indexer(generation, Box::new(scan_src), notify, opened.encoding)
            })
        } else {
            None
        };

        let mut text_view = TextView::new();
        let wrap_auto_disabled = len > LARGE_WRAP_LIMIT;
        if wrap_auto_disabled {
            text_view.wrap = false;
        }

        let file_arc = Arc::new(opened.source);
        let buffer = PieceTable::from_source(Arc::clone(&file_arc) as Arc<dyn TextSource>);
        let undo = UndoStack::new(buffer.version());
        // The buffer is opened against the file's identity AT OPEN time; change
        // polls compare against this (SAVE-06).
        let accepted_identity = Some(file_arc.identity());

        let mut doc = Self {
            path: Some(opened.path),
            name: opened.name,
            file_source: Some(file_arc),
            buffer,
            undo,
            index,
            index_job,
            copy_job: None,
            save_job: None,
            replace_job: None,
            text_view,
            hex_view: HexView::new(),
            mode: ViewMode::Text,
            markdown_rendered: false,
            markdown_cache: None,
            table_rendered: false,
            table_cache: None,
            table_job: None,
            sel: Selection::caret(0),
            binary: opened.binary,
            encoding: opened.encoding,
            encoding_source: opened.encoding_source,
            has_bom: opened.has_bom,
            binary_banner_dismissed: false,
            pending_jump: None,
            eol: opened.eol,
            notice: None,
            frozen: false,
            read_only: false,
            tail: false,
            tail_follow: false,
            tail_last_len: len,
            tail_last_poll: Instant::now(),
            wrap_auto_disabled,
            generation,
            journal: None,
            journal_dir: None,
            journal_broken: false,
            journal_capped_pending: false,
            journal_cap_latched: false,
            pending_convert: None,
            save_gen: 0,
            saving_label: None,
            replace_progress: None,
            replace_saving_label: None,
            replace_start_version: None,
            replace_gen: 0,
            copying_label: None,
            convert_offer: None,
            convert_target: None,
            active_cut_range: None,
            accepted_identity,
            external_change: None,
            acknowledged_change: None,
            path_gone: false,
            last_poll: Instant::now(),
        };
        doc.table_rendered = doc.is_tabular();
        doc
    }

    pub fn is_dirty(&self) -> bool {
        self.undo.is_dirty(self.buffer.version())
    }

    /// True when this document has a Markdown extension (VIEW-01).
    pub fn is_markdown(&self) -> bool {
        let ext = self
            .path
            .as_deref()
            .and_then(|p| p.extension())
            .and_then(|e| e.to_str())
            .or_else(|| {
                std::path::Path::new(&self.name)
                    .extension()
                    .and_then(|e| e.to_str())
            });
        ext.is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "md" | "markdown" | "mdown" | "mkd" | "mkdn"
            )
        })
    }

    /// True when this tab is currently displaying the rendered Markdown view.
    pub fn showing_markdown(&self) -> bool {
        self.mode == ViewMode::Text && self.markdown_rendered && self.is_markdown()
    }

    /// Toggles source versus rendered Markdown for this tab. No-op for non-Markdown files.
    pub fn toggle_markdown(&mut self) {
        if self.is_markdown() && self.mode == ViewMode::Text {
            self.markdown_rendered = !self.markdown_rendered;
        }
    }

    /// Builds (or reuses) the bounded rendered model for the current buffer version.
    /// Only the first [`markdown::RENDER_CAP`] bytes are read; the rest stays on disk.
    pub fn ensure_markdown(&mut self) -> Result<(), SourceError> {
        let version = self.buffer.version();
        let len = self.buffer.len();
        if self.markdown_cache.as_ref().is_some_and(|cache| {
            cache.version == version && self.accepts(cache.stamp) && cache.len == len
        }) {
            return Ok(());
        }
        let bytes = read_clamped(&self.buffer, 0, markdown::RENDER_CAP)?;
        let decoded = decode_bytes(&bytes, self.encoding);
        // A BOM is metadata, not content: keep it out of the first heading/paragraph.
        let text = decoded.strip_prefix('\u{feff}').unwrap_or(&decoded);
        let doc = markdown::parse(text, len > markdown::RENDER_CAP as u64);
        self.markdown_cache = Some(MarkdownCache {
            version,
            stamp: CodecStamp::of(self.encoding),
            len,
            doc,
        });
        Ok(())
    }

    /// A short fingerprint of the file: its length and a hash of the first 4 KiB.
    /// The config keeps it next to a codec choice, so a renamed or copied file
    /// can find that choice again.
    pub fn content_stamp(&self) -> Option<String> {
        use std::hash::{Hash, Hasher};
        let bytes = read_clamped(&self.buffer, 0, 4096).ok()?;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut hasher);
        Some(format!("{}:{:016x}", self.buffer.len(), hasher.finish()))
    }

    pub fn markdown(&self) -> Option<&MarkdownDoc> {
        self.markdown_cache.as_ref().map(|cache| &cache.doc)
    }

    /// Table rewrites map parser byte offsets back to buffer offsets by encoding the
    /// decoded prefix. That is exact for UTF-8 and UTF-16; legacy codecs can replace
    /// unrepresentable characters during a round trip, so their tables stay read-only.
    pub fn can_edit_markdown_tables(&self) -> bool {
        matches!(
            self.encoding,
            Encoding::Utf8 | Encoding::Utf16Le | Encoding::Utf16Be
        )
    }

    /// Applies a table rewrite returned by [`markdown::show_with_table_editing`].
    /// `source` is a byte range in the decoded Markdown prefix; the replacement uses
    /// `\n` line endings and is converted to the document's EOL and encoding here.
    pub fn apply_markdown_table(
        &mut self,
        source: Range<usize>,
        markdown: &str,
    ) -> Result<(), SourceError> {
        if !self.can_edit_markdown_tables() {
            return Err(SourceError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "table editing needs UTF-8 or UTF-16",
            )));
        }
        if source.start > source.end {
            return Err(SourceError::Changed);
        }
        let bytes = read_clamped(&self.buffer, 0, markdown::RENDER_CAP)?;
        let decoded = decode_bytes(&bytes, self.encoding);
        let text = decoded.strip_prefix('\u{feff}').unwrap_or(&decoded);
        if source.end > text.len()
            || !text.is_char_boundary(source.start)
            || !text.is_char_boundary(source.end)
        {
            return Err(SourceError::Changed);
        }
        let bom_len = if self.has_bom {
            match self.encoding {
                Encoding::Utf8 => 3u64,
                Encoding::Utf16Le | Encoding::Utf16Be => 2u64,
                _ => 0,
            }
        } else {
            0
        };
        let start = bom_len + self.encoding.encode_text(&text[..source.start]).len() as u64;
        let end = bom_len + self.encoding.encode_text(&text[..source.end]).len() as u64;
        let eol = match self.eol {
            EolKind::Crlf => "\r\n",
            EolKind::Cr => "\r",
            EolKind::Lf | EolKind::Mixed | EolKind::Unknown => "\n",
        };
        // A table can be nested under a blockquote or list indent. The parser's
        // range starts after the first line's prefix but spans the prefixes on
        // later lines, so preserve that prefix on every replacement line after
        // the first. Refuse a prefix that would turn rows into list items.
        let line_start = text[..source.start]
            .rfind(['\n', '\r'])
            .map_or(0, |index| index + 1);
        let prefix = &text[line_start..source.start];
        if !prefix.chars().all(|ch| ch.is_whitespace() || ch == '>') {
            return Err(SourceError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "table nesting is not editable here",
            )));
        }
        let mut prefixed = String::with_capacity(markdown.len() + prefix.len());
        for (index, line) in markdown.split_inclusive('\n').enumerate() {
            if index > 0 {
                prefixed.push_str(prefix);
            }
            prefixed.push_str(line);
        }
        let replacement = prefixed.replace('\n', eol);
        let encoded = self.encoding.encode_text(&replacement);
        self.apply_edit(start..end, &encoded, EditOrigin::Text, false)?;
        self.markdown_cache = None;
        Ok(())
    }

    /// Commits a table cell editor that is still open, before the app saves or closes
    /// the document. Returns whether a source edit was applied.
    pub fn commit_pending_markdown_table_edit(
        &mut self,
        states: &mut markdown::TableUiStates,
    ) -> Result<bool, SourceError> {
        if !states.has_pending_edit() {
            return Ok(false);
        }
        self.ensure_markdown()?;
        let version = self.buffer.version();
        let mut edits = self
            .markdown()
            .map(|doc| markdown::pending_table_edits(states, doc, version))
            .unwrap_or_default();
        // Apply from the bottom up: earlier byte offsets stay valid as later
        // tables are replaced.
        edits.sort_by_key(|edit| std::cmp::Reverse(edit.action.source.start));
        let mut applied = false;
        for edit in edits {
            self.apply_markdown_table(edit.action.source, &edit.action.markdown)?;
            states.finish_edit(edit.index);
            applied = true;
        }
        if states.has_pending_edit() {
            return Err(SourceError::Changed);
        }
        Ok(applied)
    }

    /// The table format implied by the tab's name (CSV, TSV or Parquet).
    pub fn table_kind(&self) -> Option<TableKind> {
        TableKind::from_name(&self.name)
    }

    pub fn is_tabular(&self) -> bool {
        self.table_kind().is_some()
    }

    pub fn is_parquet(&self) -> bool {
        self.table_kind() == Some(TableKind::Parquet)
    }

    /// True when this tab is currently displaying a read-only table view.
    pub fn showing_table(&self) -> bool {
        self.mode == ViewMode::Text && self.table_rendered && self.is_tabular()
    }

    /// True when the text is replaced by any read-only rendered view.
    pub fn showing_rendered(&self) -> bool {
        self.showing_markdown() || self.showing_table()
    }

    /// Toggles source versus the table preview for CSV/TSV. Parquet is always a table.
    pub fn toggle_table(&mut self) {
        if self.mode != ViewMode::Text {
            return;
        }
        match self.table_kind() {
            Some(TableKind::Csv | TableKind::Tsv) => self.table_rendered = !self.table_rendered,
            Some(TableKind::Parquet) => self.table_rendered = true,
            None => {}
        }
    }

    /// Builds (or reuses) the bounded table model for the current buffer version.
    /// CSV/TSV reads a fixed prefix synchronously. Parquet is parsed on a worker from a
    /// snapshot of the current buffer, so a large footer or page never stalls a repaint and
    /// unsaved Hex edits are reflected in the table.
    pub fn ensure_table(&mut self, notify: Box<dyn Fn() + Send>) -> Result<(), SourceError> {
        let Some(kind) = self.table_kind() else {
            return Ok(());
        };
        let version = self.buffer.version();
        let len = self.buffer.len();
        let identity = self.accepted_identity;
        if self.table_cache.as_ref().is_some_and(|cache| {
            cache.version == version
                && self.accepts(cache.stamp)
                && cache.len == len
                && cache.identity == identity
                && cache.kind == kind
        }) {
            return Ok(());
        }
        if kind == TableKind::Parquet {
            if self.table_job.as_ref().is_some_and(|job| {
                job.version == version
                    && self.accepts(job.stamp)
                    && job.len == len
                    && job.identity == identity
                    && job.kind == kind
            }) {
                return Ok(());
            }
            self.table_job = None;
            // Never keep showing a model that no longer matches the buffer while the
            // replacement is decoded in the background.
            self.table_cache = None;
            let snapshot = Arc::new(self.buffer.snapshot()) as Arc<dyn TextSource>;
            match spawn_table_job(
                version,
                self.encoding,
                len,
                identity,
                kind,
                snapshot,
                notify,
            ) {
                Ok(job) => self.table_job = Some(job),
                Err(error) => {
                    self.table_cache = Some(TableCache {
                        version,
                        stamp: CodecStamp::of(self.encoding),
                        len,
                        identity,
                        kind,
                        doc: TableDoc {
                            error: Some(format!("could not start Parquet preview: {error}")),
                            ..TableDoc::default()
                        },
                    });
                }
            }
            return Ok(());
        }

        self.table_job = None;
        let bytes = read_clamped(&self.buffer, 0, table::CSV_PREFIX_BYTES)?;
        let decoded = decode_bytes(&bytes, self.encoding);
        let delimiter = table::delimiter_for(&self.name, &decoded);
        let mut doc = table::parse_csv(&decoded, delimiter, len > table::CSV_PREFIX_BYTES as u64);
        // A UTF-8 file with bytes past the first page can load them page by page.
        // For another codec a decoded offset is not a file offset, so the old
        // prefix-only preview stays.
        if len > table::CSV_PREFIX_BYTES as u64 && self.encoding == Encoding::Utf8 {
            // The page ends after the last row the grid kept, so the next page
            // starts with the first row it did not show.
            let cut = table::records_end_after(&decoded, table::MAX_ROWS + 1);
            let cut = if cut > 0 {
                cut
            } else {
                table::complete_records_len(&decoded)
            };
            doc.next_offset = (cut > 0).then_some(cut as u64);
        }
        self.table_cache = Some(TableCache {
            version,
            stamp: CodecStamp::of(self.encoding),
            len,
            identity,
            kind,
            doc,
        });
        Ok(())
    }

    pub fn table(&self) -> Option<&TableDoc> {
        self.table_cache.as_ref().map(|cache| &cache.doc)
    }

    /// Appends the next block of rows to a CSV/TSV preview. Returns true when a
    /// page was read, false when there is no next page. Rows stay bounded, so a
    /// 5 GB CSV pages without loading it.
    pub fn load_next_table_page(&mut self) -> Result<bool, SourceError> {
        let Some(kind) = self.table_kind() else {
            return Ok(false);
        };
        if !matches!(kind, TableKind::Csv | TableKind::Tsv) {
            return Ok(false);
        }
        let Some(start) = self
            .table_cache
            .as_ref()
            .and_then(|cache| cache.doc.next_offset)
        else {
            return Ok(false);
        };
        let len = self.buffer.len();
        let bytes = read_clamped(&self.buffer, start, table::CSV_PREFIX_BYTES)?;
        let decoded = decode_bytes(&bytes, self.encoding);
        let delimiter = table::delimiter_for(&self.name, &decoded);
        let room = self.table_cache.as_ref().map_or(0, |cache| {
            table::MAX_LOADED_ROWS.saturating_sub(cache.doc.rows.len())
        });
        if room == 0 {
            if let Some(cache) = self.table_cache.as_mut() {
                cache.doc.next_offset = None;
                cache.doc.truncated = true;
            }
            return Ok(false);
        }
        // One click adds one page of rows, never the rest of the file.
        let want = room.min(table::MAX_ROWS) + 1;
        let mut cut = table::records_end_after(&decoded, want);
        if cut == 0 {
            cut = if start.saturating_add(bytes.len() as u64) >= len {
                decoded.len()
            } else {
                table::complete_records_len(&decoded)
            };
        }
        let page = table::parse_csv_page(&decoded[..cut], delimiter);
        let at_end = start.saturating_add(cut as u64) >= len;
        if let Some(cache) = self.table_cache.as_mut() {
            let doc = &mut cache.doc;
            doc.rows.extend(page.rows);
            if doc.rows.len() >= table::MAX_LOADED_ROWS {
                doc.rows.truncate(table::MAX_LOADED_ROWS);
                doc.truncated = true;
                doc.next_offset = None;
            } else {
                doc.truncated = page.truncated;
                doc.next_offset = (!at_end && cut > 0).then_some(start + cut as u64);
            }
        }
        Ok(true)
    }

    /// Codec that built the cached table model, or `None` before the first build.
    pub fn table_codec(&self) -> Option<Encoding> {
        self.table_cache
            .as_ref()
            .map(|cache| cache.stamp.encoding())
    }

    pub fn table_loading(&self) -> bool {
        self.table_job.is_some()
    }

    /// Polls the Parquet preview worker. Returns true when a job finished (including a stale
    /// job whose result was discarded).
    pub fn poll_table_job(&mut self) -> bool {
        let Some(job) = self.table_job.take() else {
            return false;
        };
        match job.rx.try_recv() {
            Ok(stamped) => {
                let stamp = stamped.stamp();
                if job.version == self.buffer.version()
                    && job.len == self.buffer.len()
                    && job.identity == self.accepted_identity
                    && job.kind == self.table_kind().unwrap_or(job.kind)
                    && let Some(doc) = self.accept(stamped)
                {
                    self.table_cache = Some(TableCache {
                        version: job.version,
                        stamp,
                        len: job.len,
                        identity: job.identity,
                        kind: job.kind,
                        doc,
                    });
                }
                true
            }
            Err(mpsc::TryRecvError::Empty) => {
                self.table_job = Some(job);
                false
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.table_cache = Some(TableCache {
                    version: job.version,
                    stamp: job.stamp,
                    len: job.len,
                    identity: job.identity,
                    kind: job.kind,
                    doc: TableDoc {
                        error: Some(
                            "Parquet preview worker stopped unexpectedly; use Hex view.".to_owned(),
                        ),
                        ..TableDoc::default()
                    },
                });
                true
            }
        }
    }

    /// Line-ending bytes inserted by Enter key (D-04, ENC-03).
    pub fn eol_bytes(&self) -> &'static [u8] {
        match self.eol {
            EolKind::Crlf => b"\r\n",
            EolKind::Cr => b"\r",
            EolKind::Lf | EolKind::Mixed | EolKind::Unknown => b"\n",
        }
    }

    /// EOL bytes for Enter that are correct for the doc's encoding (ENC-03, ENC-04):
    /// a UTF-16 EOL occupies two bytes (one code unit per character), while UTF-8 and
    /// 8-bit codecs use the single-byte forms from [`eol_bytes`](Self::eol_bytes).
    pub fn eol_bytes_for(&self) -> std::borrow::Cow<'static, [u8]> {
        use std::borrow::Cow;
        match (self.encoding, self.eol) {
            (Encoding::Utf16Le, EolKind::Crlf) => Cow::Borrowed(b"\x0d\x00\x0a\x00"),
            (Encoding::Utf16Le, EolKind::Cr) => Cow::Borrowed(b"\x0d\x00"),
            (Encoding::Utf16Le, _) => Cow::Borrowed(b"\x0a\x00"),
            (Encoding::Utf16Be, EolKind::Crlf) => Cow::Borrowed(b"\x00\x0d\x00\x0a"),
            (Encoding::Utf16Be, EolKind::Cr) => Cow::Borrowed(b"\x00\x0d"),
            (Encoding::Utf16Be, _) => Cow::Borrowed(b"\x00\x0a"),
            _ => Cow::Borrowed(self.eol_bytes()),
        }
    }

    /// Encodes typed/pasted text with the doc's active codec (ENC-04). UTF-8 docs take a
    /// zero-cost fast path; every other codec goes through `encoding_rs`, whose default
    /// replacement behavior handles characters the target cannot represent.
    ///
    /// Known limitation: inserting at a misaligned offset inside a UTF-16 code unit, or
    /// deleting half a code unit, leaves an unpaired surrogate half that displays as a
    /// visible replacement glyph and round-trips unchanged (ENC-06). Alignment is only
    /// guaranteed for whole-code-unit edits.
    pub fn encode_input(&self, text: &str) -> Vec<u8> {
        self.encoding.encode_text(text)
    }

    /// Counts newlines in `bytes` (which sits at file offset `offset`) under
    /// the doc's encoding: UTF-16 needs code-unit alignment (ENC-04), every
    /// other codec counts `\n` bytes exactly.
    fn nl_count(&self, bytes: &[u8], offset: u64) -> u64 {
        count_newlines(bytes, offset, NewlineScan::for_encoding(self.encoding))
    }

    /// Applies an undoable edit replacing `range` with `insert` (D-01, D-02, D-08, D-10).
    pub fn apply_edit(
        &mut self,
        range: Range<u64>,
        insert: &[u8],
        origin: EditOrigin,
        coalescable: bool,
    ) -> Result<(), SourceError> {
        let len = self.buffer.len();
        let mut start = range.start.min(len);
        let mut end = range.end.min(len);
        if start > end {
            std::mem::swap(&mut start, &mut end);
        }
        if start == end && insert.is_empty() {
            return Ok(());
        }
        let entry = self.apply_edit_entry(start..end, insert, origin, coalescable)?;
        self.undo.push(entry);
        Ok(())
    }

    /// Performs the edit and returns its undo entry without pushing it. Batch
    /// replace collects entries and pushes them as one transaction.
    fn apply_edit_entry(
        &mut self,
        range: Range<u64>,
        insert: &[u8],
        origin: EditOrigin,
        coalescable: bool,
    ) -> Result<UndoEntry, SourceError> {
        let len = self.buffer.len();
        let start = range.start.min(len);
        let end = range.end.min(len);

        let del_len = end - start;
        let old_bytes = if del_len > 0 {
            // Bound retained undo bytes to MAX_BYTES; for huge deletes we still read up to
            // the edit size (callers cap cut/delete selections appropriately).
            let cap = usize::try_from(del_len).map_err(|_| SourceError::Changed)?;
            read_clamped(&self.buffer, start, cap)?
        } else {
            Vec::new()
        };
        self.apply_edit_entry_with_old(start..end, insert, origin, coalescable, old_bytes)
    }

    /// Edit entry with old bytes already read by the caller. Batch replace uses
    /// this so every span is read exactly once before the transaction mutates
    /// the buffer; a read failure therefore cannot leave a partial Replace All.
    fn apply_edit_entry_with_old(
        &mut self,
        range: Range<u64>,
        insert: &[u8],
        origin: EditOrigin,
        coalescable: bool,
        old_bytes: Vec<u8>,
    ) -> Result<UndoEntry, SourceError> {
        self.apply_edit_entry_owned(range, insert.to_vec(), origin, coalescable, old_bytes)
    }

    /// Edit entry that takes the replacement bytes by value, so the undo entry
    /// keeps them without a second allocation. Replace All uses this for every
    /// span; a plan can hold hundreds of thousands of replacements.
    fn apply_edit_entry_owned(
        &mut self,
        range: Range<u64>,
        insert: Vec<u8>,
        origin: EditOrigin,
        coalescable: bool,
        old_bytes: Vec<u8>,
    ) -> Result<UndoEntry, SourceError> {
        let len = self.buffer.len();
        let start = range.start.min(len);
        let end = range.end.min(len);
        let del_len = end - start;
        debug_assert_eq!(old_bytes.len() as u64, del_len);
        let old_nl = self.nl_count(&old_bytes, start);
        let new_nl = self.nl_count(&insert, start);

        let sel_before = self.sel;
        let version_before = self.buffer.version();
        self.buffer.replace(start..end, &insert);
        let version_after = self.buffer.version();
        self.index
            .apply_edit(start, del_len, old_nl, insert.len() as u64, new_nl);

        let new_caret = start.saturating_add(insert.len() as u64);
        let sel_after = Selection::caret(new_caret);
        self.sel = sel_after;

        let entry = UndoEntry {
            offset: start,
            old_bytes,
            new_bytes: insert,
            sel_before,
            sel_after,
            origin,
            version_before,
            version_after,
            coalescable,
            timestamp: Instant::now(),
        };
        self.journal_edit(start, del_len, &entry.new_bytes);
        Ok(entry)
    }

    /// Replaces exactly one span through the normal apply-edit path (journal,
    /// line index, selection and one undo entry). Returns the byte delta.
    pub fn replace_current(
        &mut self,
        range: Range<u64>,
        bytes: &[u8],
    ) -> Result<i128, SourceError> {
        let len = self.buffer.len();
        let mut start = range.start.min(len);
        let mut end = range.end.min(len);
        if start > end {
            std::mem::swap(&mut start, &mut end);
        }
        let old_len = end - start;
        self.apply_edit(start..end, bytes, EditOrigin::Text, false)?;
        Ok(bytes.len() as i128 - old_len as i128)
    }

    /// Applies every replacement in one transaction. Spans are applied from the
    /// highest offset down, so later edits never shift an earlier span. The
    /// resulting entries are normalized back into document order (with higher
    /// offsets shifted by lower replacements) and pushed as one undo group; one
    /// Ctrl+Z therefore restores the whole Replace All.
    pub fn apply_replace_plan(&mut self, plan: ReplacePlan) -> Result<ReplaceSummary, SourceError> {
        if plan.is_empty() {
            return Ok(ReplaceSummary::default());
        }

        let len = self.buffer.len();
        let mut spans = plan.spans;
        spans.sort_by_key(|span| (span.range.start, span.range.end));

        let mut previous_end = 0u64;
        let mut have_previous = false;
        for span in &spans {
            if span.range.start > span.range.end || span.range.start > len || span.range.end > len {
                return Err(SourceError::Changed);
            }
            if have_previous && span.range.start < previous_end {
                return Err(SourceError::Changed);
            }
            previous_end = previous_end.max(span.range.end);
            have_previous = true;
        }

        // Read every old span once before mutating anything. If one read fails
        // (for example, a stale source), Replace All is refused atomically
        // instead of leaving earlier spans replaced without an undo group. The
        // same bytes are then moved into the undo entries, so no span is read
        // or allocated twice.
        let old_bytes: Vec<Vec<u8>> = spans
            .iter()
            .map(|span| {
                let old_len = span.range.end - span.range.start;
                if old_len == 0 {
                    Ok(Vec::new())
                } else {
                    let cap = usize::try_from(old_len).map_err(|_| SourceError::Changed)?;
                    read_clamped(&self.buffer, span.range.start, cap)
                }
            })
            .collect::<Result<_, SourceError>>()?;

        let first_offset = spans.first().map(|span| span.range.start);
        let first_len = spans.first().map_or(0, |span| span.bytes.len() as u64);
        let mut entries: Vec<UndoEntry> = Vec::with_capacity(spans.len());
        let mut byte_delta = 0i128;

        // Consume the plan so each replacement moves into its undo entry rather
        // than being copied again. Spans apply highest-offset first.
        for (span, old) in spans.into_iter().rev().zip(old_bytes.into_iter().rev()) {
            if span.range.start == span.range.end && span.bytes.is_empty() {
                continue;
            }
            let entry =
                self.apply_edit_entry_owned(span.range, span.bytes, EditOrigin::Text, false, old)?;
            byte_delta += entry.new_bytes.len() as i128 - entry.old_bytes.len() as i128;
            entries.push(entry);
        }

        if entries.is_empty() {
            return Ok(ReplaceSummary::default());
        }

        if let Some(offset) = first_offset {
            self.sel = Selection {
                anchor: offset,
                head: offset.saturating_add(first_len),
            };
            self.sel.clamp(self.buffer.len());
        }

        // `entries` currently follows application order (highest span first).
        // A group is stored in ascending document order so undo can walk it in
        // reverse and redo in forward order. A higher entry's offset has to be
        // moved by the cumulative length delta of lower spans, because those
        // spans will be applied before it on redo.
        let pre_selection = entries[0].sel_before;
        let pre_version = entries[0].version_before;
        let post_version = entries[entries.len() - 1].version_after;
        let post_selection = self.sel;
        entries.reverse();
        let mut shift = 0i128;
        for entry in &mut entries {
            entry.offset = (entry.offset as i128 + shift).max(0) as u64;
            shift += entry.new_bytes.len() as i128 - entry.old_bytes.len() as i128;
        }
        if let Some(first) = entries.first_mut() {
            first.version_before = pre_version;
            first.sel_before = pre_selection;
        }
        if let Some(last) = entries.last_mut() {
            last.version_after = post_version;
            last.sel_after = post_selection;
        }

        let count = entries.len() as u64;
        self.undo.push_group(entries);
        Ok(ReplaceSummary {
            count,
            first_offset,
            byte_delta,
        })
    }

    /// Fixed-length 1-byte overwrite for hex view (HEX-02, D-09).
    pub fn overwrite_byte(&mut self, offset: u64, new_byte: u8) -> Result<(), SourceError> {
        if offset >= self.buffer.len() {
            return Err(SourceError::Changed);
        }
        let mut old = [0u8; 1];
        self.buffer.read_range(offset, &mut old)?;
        if old[0] == new_byte {
            // Advance caret even if unchanged, no dirty version bump.
            let next = offset.saturating_add(1).min(self.buffer.len());
            self.sel = Selection::caret(next);
            return Ok(());
        }
        let old_nl = u64::from(old[0] == b'\n');
        let new_nl = u64::from(new_byte == b'\n');
        let sel_before = self.sel;
        let version_before = self.buffer.version();
        self.buffer.overwrite_byte(offset, new_byte)?;
        let version_after = self.buffer.version();
        self.index.apply_edit(offset, 1, old_nl, 1, new_nl);

        let next = offset.saturating_add(1).min(self.buffer.len());
        let sel_after = Selection::caret(next);
        self.sel = sel_after;

        self.undo.push(UndoEntry {
            offset,
            old_bytes: vec![old[0]],
            new_bytes: vec![new_byte],
            sel_before,
            sel_after,
            origin: EditOrigin::Hex,
            version_before,
            version_after,
            coalescable: false,
            timestamp: Instant::now(),
        });
        self.journal_edit(offset, 1, &[new_byte]);
        Ok(())
    }

    /// Undoes the most recent edit across either text or hex view (HEX-04, D-10).
    pub fn undo(&mut self) -> bool {
        let Some(item) = self.undo.pop_undo() else {
            return false;
        };
        match item {
            UndoItem::Single(entry) => self.undo_single(&entry),
            UndoItem::Group(entries) => self.undo_group(&entries),
        }
        true
    }

    fn undo_single(&mut self, entry: &UndoEntry) {
        let new_len = entry.new_bytes.len() as u64;
        let old_len = entry.old_bytes.len() as u64;
        let new_nl = self.nl_count(&entry.new_bytes, entry.offset);
        let old_nl = self.nl_count(&entry.old_bytes, entry.offset);

        self.buffer.replace(
            entry.offset..entry.offset.saturating_add(new_len),
            &entry.old_bytes,
        );
        self.index
            .apply_edit(entry.offset, new_len, new_nl, old_len, old_nl);
        // Restore clean state if we undid back to the clean baseline; otherwise record the
        // inverse of the undone edit. The journal is strictly append-only and is never
        // rebuilt from the (bounded, post-save-surviving) undo stack: a rebuild would
        // resurrect edits already baked into a saved baseline (CR-1) and would drop edits
        // evicted from the stack (WR-3). The inverse record neutralizes the undone edit on
        // replay, so recovery reproduces the post-undo buffer exactly (D-10).
        if !self.undo.is_dirty(entry.version_before) {
            self.undo.mark_clean(self.buffer.version());
            self.journal = None;
        } else {
            self.journal_undo(entry);
        }
        self.sel = entry.sel_before;
        self.sel.clamp(self.buffer.len());
    }

    /// Redoes the most recently undone edit across either text or hex view (HEX-04, D-10).
    pub fn redo(&mut self) -> bool {
        let Some(item) = self.undo.pop_redo() else {
            return false;
        };
        match item {
            UndoItem::Single(entry) => self.redo_single(&entry),
            UndoItem::Group(entries) => self.redo_group(&entries),
        }
        true
    }

    fn redo_single(&mut self, entry: &UndoEntry) {
        let old_len = entry.old_bytes.len() as u64;
        let new_len = entry.new_bytes.len() as u64;
        let old_nl = self.nl_count(&entry.old_bytes, entry.offset);
        let new_nl = self.nl_count(&entry.new_bytes, entry.offset);

        self.buffer.replace(
            entry.offset..entry.offset.saturating_add(old_len),
            &entry.new_bytes,
        );
        self.index
            .apply_edit(entry.offset, old_len, old_nl, new_len, new_nl);
        if !self.undo.is_dirty(entry.version_after) {
            self.undo.mark_clean(self.buffer.version());
            // Back at the clean baseline the buffer matches the on-disk file
            // again, so any journal (e.g. inverse records written while undoing
            // past a save) must go — replaying it would corrupt recovery (CR-1).
            self.journal = None;
        } else {
            // The re-applied edit is unsaved again: journal it (D-10).
            self.journal_edit(entry.offset, old_len, &entry.new_bytes);
        }
        self.sel = entry.sel_after;
        self.sel.clamp(self.buffer.len());
    }

    /// Undoes a transaction by applying inverses in reverse document order.
    /// Entry zero carries the transaction's pre-version and pre-selection;
    /// batch replace normalizes those endpoints onto the first/last entry.
    fn undo_group(&mut self, entries: &[UndoEntry]) {
        if entries.is_empty() {
            return;
        }
        for entry in entries.iter().rev() {
            self.undo_entry_inverse(entry);
        }
        if !self.undo.is_dirty(entries[0].version_before) {
            self.undo.mark_clean(self.buffer.version());
            self.journal = None;
        } else {
            // Journal inverses in the order they were applied.
            for entry in entries.iter().rev() {
                self.journal_undo(entry);
            }
        }
        self.sel = entries[0].sel_before;
        self.sel.clamp(self.buffer.len());
    }

    /// Redoes a transaction by re-applying entries in forward document order.
    /// The last entry carries the transaction's post-version and post-selection.
    fn redo_group(&mut self, entries: &[UndoEntry]) {
        if entries.is_empty() {
            return;
        }
        for entry in entries {
            self.redo_entry_forward(entry);
        }
        if !self.undo.is_dirty(entries[entries.len() - 1].version_after) {
            self.undo.mark_clean(self.buffer.version());
            self.journal = None;
        } else {
            for entry in entries {
                self.journal_edit(entry.offset, entry.old_bytes.len() as u64, &entry.new_bytes);
            }
        }
        self.sel = entries[entries.len() - 1].sel_after;
        self.sel.clamp(self.buffer.len());
    }

    fn undo_entry_inverse(&mut self, entry: &UndoEntry) {
        let new_len = entry.new_bytes.len() as u64;
        let old_len = entry.old_bytes.len() as u64;
        let new_nl = self.nl_count(&entry.new_bytes, entry.offset);
        let old_nl = self.nl_count(&entry.old_bytes, entry.offset);
        self.buffer.replace(
            entry.offset..entry.offset.saturating_add(new_len),
            &entry.old_bytes,
        );
        self.index
            .apply_edit(entry.offset, new_len, new_nl, old_len, old_nl);
    }

    fn redo_entry_forward(&mut self, entry: &UndoEntry) {
        let old_len = entry.old_bytes.len() as u64;
        let new_len = entry.new_bytes.len() as u64;
        let old_nl = self.nl_count(&entry.old_bytes, entry.offset);
        let new_nl = self.nl_count(&entry.new_bytes, entry.offset);
        self.buffer.replace(
            entry.offset..entry.offset.saturating_add(old_len),
            &entry.new_bytes,
        );
        self.index
            .apply_edit(entry.offset, old_len, old_nl, new_len, new_nl);
    }

    pub fn cancel_index(&mut self) {
        if let Some(job) = self.index_job.take() {
            job.cancel();
        }
        self.index.mark_cancelled();
    }

    pub fn cancel_copy(&mut self) {
        if let Some(job) = self.copy_job.take() {
            job.cancel();
        }
    }

    // ---- External change safety (SAVE-06, SAVE-07) ----

    /// Minimum interval between two metadata probes (SAVE-06). The poll itself is
    /// a single `std::fs::metadata` syscall, so this throttles syscalls, not work.
    pub const CHANGE_POLL: Duration = Duration::from_secs(2);

    /// Probes the file's `(len, modified)` identity and compares it against the
    /// accepted one (SAVE-06/07). Throttled to one probe per [`CHANGE_POLL`](Self::CHANGE_POLL);
    /// a no-op for untitled docs and while a save is in flight. Transient I/O errors
    /// are never user-visible.
    ///
    /// - `Gone`: the path vanished — [`path_gone`](Self::path_gone) is set and the
    ///   open handle is kept so Save As can still evacuate the buffer (SAVE-07).
    /// - `Changed`: the identity differs from both the accepted and the
    ///   acknowledged one — [`external_change`](Self::external_change) carries the
    ///   new identity and drives the banner.
    /// - `Unchanged`: identity matches (a `path_gone` doc whose path is valid again
    ///   clears the flag here).
    pub fn poll_change(&mut self, now: Instant) -> PollResult {
        if self.path.is_none() || self.file_source.is_none() || self.save_job.is_some() || self.tail
        {
            return PollResult::NA;
        }
        if now.duration_since(self.last_poll) < Self::CHANGE_POLL {
            return PollResult::NA;
        }
        self.last_poll = now;
        let Some(path) = self.path.as_ref() else {
            return PollResult::NA;
        };
        match filesource::probe_identity(path) {
            Err(ProbeError::Gone) => {
                if !self.path_gone {
                    self.markdown_cache = None;
                    self.table_cache = None;
                }
                self.path_gone = true;
                self.external_change = None;
                PollResult::Gone
            }
            // Transient (permissions, network hiccup, ...): never user-visible.
            Err(ProbeError::Io(_)) => PollResult::NA,
            Ok(id) => {
                if self.accepted_identity != Some(id) && self.acknowledged_change != Some(id) {
                    if self.external_change != Some(id) {
                        // The cached rendered models still describe the old bytes.
                        self.markdown_cache = None;
                        self.table_cache = None;
                    }
                    self.external_change = Some(id);
                    self.path_gone = false;
                    PollResult::Changed
                } else {
                    self.path_gone = false;
                    PollResult::Unchanged
                }
            }
        }
    }

    // ---- Tail mode (OPEN-08) ----

    /// Minimum interval between tail metadata probes. The probe is one
    /// `metadata` syscall; appended bytes are read positionally at the old end.
    pub const TAIL_POLL: Duration = Duration::from_millis(250);
    /// Per-poll read budget so a burst cannot block the UI thread.
    const TAIL_READ_BUDGET: usize = 8 * 1024 * 1024;

    /// Enables or disables read-only follow mode. Only file-backed docs can tail.
    pub fn set_tail(&mut self, on: bool) -> Result<(), String> {
        if on {
            let Some(source) = self.file_source.as_ref() else {
                return Err("Tail mode needs a file opened from disk".to_owned());
            };
            self.tail = true;
            self.tail_follow = true;
            self.tail_last_len = source.identity().len;
            self.tail_last_poll = Instant::now()
                .checked_sub(Self::TAIL_POLL)
                .unwrap_or_else(Instant::now);
            self.touch_poll();
        } else {
            self.tail = false;
            self.tail_follow = false;
        }
        Ok(())
    }

    /// Probes the file for append-only growth and appends at most 8 MiB. Any
    /// shrink stops tail and hands the decision to the Phase 5 change banner.
    pub fn poll_tail(&mut self, now: Instant) -> TailPoll {
        if !self.tail {
            return TailPoll::NA;
        }
        let Some(path) = self.path.clone() else {
            return TailPoll::NA;
        };
        if self.file_source.is_none() || now.duration_since(self.tail_last_poll) < Self::TAIL_POLL {
            return TailPoll::NA;
        }
        self.tail_last_poll = now;
        match filesource::probe_identity(&path) {
            Err(ProbeError::Gone) => {
                self.tail = false;
                self.tail_follow = false;
                self.path_gone = true;
                self.external_change = None;
                self.markdown_cache = None;
                self.table_cache = None;
                TailPoll::Gone
            }
            Err(ProbeError::Io(_)) => TailPoll::NA,
            Ok(id) if id.len < self.tail_last_len => {
                self.tail = false;
                self.tail_follow = false;
                self.external_change = Some(id);
                self.markdown_cache = None;
                self.table_cache = None;
                TailPoll::Truncated
            }
            Ok(id) if id.len > self.tail_last_len => {
                let Some(old) = self.file_source.as_ref() else {
                    return TailPoll::NA;
                };
                let fresh = match old.reidentified() {
                    Ok(f) => Arc::new(f),
                    Err(_) => return TailPoll::NA,
                };
                let take = id
                    .len
                    .saturating_sub(self.tail_last_len)
                    .min(Self::TAIL_READ_BUDGET as u64);
                let Ok(take_usize) = usize::try_from(take) else {
                    return TailPoll::NA;
                };
                let mut bytes = vec![0u8; take_usize];
                if fresh.read_range(self.tail_last_len, &mut bytes).is_err() {
                    return TailPoll::NA;
                }
                let was_clean = !self.is_dirty();
                // Swap first: the original pieces must read through a source
                // whose identity matches the grown file before the append.
                self.buffer
                    .swap_original(Arc::clone(&fresh) as Arc<dyn TextSource>);
                self.file_source = Some(Arc::clone(&fresh));
                self.tail_append(&bytes);
                if was_clean {
                    self.undo.mark_clean(self.buffer.version());
                }
                self.tail_last_len = self.tail_last_len.saturating_add(take);
                self.accepted_identity = Some(fresh.identity());
                self.external_change = None;
                self.path_gone = false;
                TailPoll::Appended(take)
            }
            Ok(id) => {
                self.accepted_identity = Some(id);
                self.external_change = None;
                self.path_gone = false;
                TailPoll::Unchanged
            }
        }
    }

    /// Appends already-read tail bytes as a baseline shift: no undo entry, no
    /// journal record, and a clean document stays clean. The line index advances
    /// with the document's newline alignment.
    pub fn tail_append(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let old_len = self.buffer.len();
        let was_clean = !self.is_dirty();
        let new_nl = count_newlines(bytes, old_len, NewlineScan::for_encoding(self.encoding));
        self.buffer.append_bytes(bytes);
        self.index
            .apply_edit(old_len, 0, 0, bytes.len() as u64, new_nl);
        if was_clean {
            self.undo.mark_clean(self.buffer.version());
        }
        self.markdown_cache = None;
        self.table_cache = None;
    }

    /// Forces the next [`poll_change`](Self::poll_change) to probe immediately —
    /// called on the window-focus edge so alt-tabbing back surfaces changes at once.
    pub fn touch_poll(&mut self) {
        self.last_poll = Instant::now()
            .checked_sub(Self::CHANGE_POLL)
            .unwrap_or_else(Instant::now);
    }

    /// Adopts a detected external change while KEEPING the user's edits (SAVE-06
    /// "Keep editing"): re-identifies the file source, swaps the piece table's
    /// original source (add-buffer pieces stay at their recorded offsets), rebuilds
    /// the line index over the merged head and restarts the background indexer.
    /// The undo stack and the recovery journal are untouched; a doc that was clean
    /// stays clean at the new version.
    pub fn adopt_external(&mut self, notify: Box<dyn Fn() + Send>) -> Result<(), String> {
        if self.external_change.is_none() {
            return Err("no external change to adopt".to_owned());
        }
        let Some(fs) = self.file_source.as_ref() else {
            return Err("this document has no file".to_owned());
        };
        let new_fs = fs
            .reidentified()
            .map_err(|e| format!("could not re-open the file: {e}"))?;
        let arc = Arc::new(new_fs);
        let was_clean = !self.is_dirty();
        self.buffer
            .swap_original(Arc::clone(&arc) as Arc<dyn TextSource>);
        if was_clean {
            // The buffer now IS the file on disk: stay clean at the new version.
            self.undo.mark_clean(self.buffer.version());
        }
        self.file_source = Some(Arc::clone(&arc));
        // The byte offsets shifted: rebuild the index over the merged head and
        // restart the background indexer with the doc's scan mode.
        self.cancel_index();
        let len = self.buffer.len();
        let scan = NewlineScan::for_encoding(self.encoding);
        let head = read_clamped(&self.buffer, 0, open::HEAD_BYTES).unwrap_or_default();
        self.index = LineIndex::new(len, &head, scan);
        self.index_job = if len > 0 {
            arc.reopen_for_scan().ok().map(|scan_src| {
                spawn_indexer(self.generation, Box::new(scan_src), notify, self.encoding)
            })
        } else {
            None
        };
        self.accepted_identity = Some(arc.identity());
        self.external_change = None;
        self.acknowledged_change = None;
        self.path_gone = false;
        self.frozen = false;
        self.markdown_cache = None;
        self.table_cache = None;
        self.sel.clamp(len);
        Ok(())
    }

    /// Dismisses the banner WITHOUT rebasing (SAVE-06 "Ignore"): records the
    /// detected identity as acknowledged so this change does not re-banner; a
    /// further change still re-triggers detection. Stale uncached reads surface
    /// through the existing frozen/error path.
    pub fn ignore_external(&mut self) {
        if let Some(id) = self.external_change.take() {
            self.acknowledged_change = Some(id);
            self.markdown_cache = None;
            self.table_cache = None;
        }
    }

    // ---- Safe save (SAVE-01..SAVE-05, D-01..D-06) ----

    /// True while a background save is running for this doc.
    pub fn save_in_progress(&self) -> bool {
        self.save_job.is_some()
    }

    /// Starts a cancellable background save of the current buffer to `dest` (D-01,
    /// D-05, D-06). [`SavePlan::decide`] picks in-place patching for pure same-length
    /// overwrites of the doc's own file and an atomic streaming rewrite for everything
    /// else (including Save As). Errors only when a save is already in flight.
    pub fn start_save(
        &mut self,
        dest: PathBuf,
        notify: Box<dyn Fn() + Send>,
    ) -> Result<(), String> {
        if self.replace_running() {
            return Err("a Replace All is already in progress".to_owned());
        }
        if self.save_job.is_some() {
            return Err("a save is already in progress".to_owned());
        }
        let patches = self.buffer.same_length_patches();
        let orig_path = self.file_source.as_ref().map(|s| s.path());
        // WR-4: carry the doc's `(len, modified)` identity so in-place patching
        // refuses an external same-length modification of the destination.
        let identity = self.file_source.as_ref().map(|s| s.identity());
        let plan = SavePlan::decide(&dest, orig_path, self.buffer.len(), patches, identity);
        let snapshot = self.buffer.snapshot();
        self.save_gen = self.save_gen.wrapping_add(1);
        self.save_job = Some(spawn_save(self.save_gen, plan, snapshot, notify));
        Ok(())
    }

    /// Requests cancellation of the running save (D-04); the worker deletes its temp
    /// file and leaves the destination untouched.
    pub fn cancel_save(&mut self) {
        if let Some(job) = self.save_job.as_ref() {
            job.cancel();
        }
    }

    /// Starts a cancellable background **conversion** of the current buffer to
    /// `to`/`eol`, streaming it through the save worker (ENC-02, ENC-03): the
    /// snapshot is decoded, EOL-normalized and re-encoded chunk by chunk, so a
    /// multi-gigabyte file is never loaded. On success the existing save
    /// re-open/rebase/mark_clean path applies and the doc's codec state
    /// (encoding, BOM, EOL) plus the line index are updated to the new bytes.
    ///
    /// Errors when the doc has no file yet, a save is already in flight, or the
    /// transform would change nothing.
    pub fn start_convert(
        &mut self,
        to: Encoding,
        eol: Option<EolKind>,
        notify: Box<dyn Fn() + Send>,
    ) -> Result<(), String> {
        if self.replace_running() {
            return Err("a Replace All is already in progress".to_owned());
        }
        let Some(path) = self.path.clone() else {
            return Err("this document has no file to convert".to_owned());
        };
        if self.save_job.is_some() {
            return Err("a save is already in progress".to_owned());
        }
        let transform = ConvertTransform {
            from: self.encoding,
            to,
            eol,
            from_has_bom: self.has_bom,
            to_has_bom: matches!(to, Encoding::Utf16Le | Encoding::Utf16Be),
        };
        if transform.is_identity() {
            return Err("nothing to convert".to_owned());
        }
        // UTF-16 doubles the byte count; the extra margin covers CRLF expansion
        // and the target BOM. The caller's estimate only drives the free-space
        // pre-check, so over-estimating is safe.
        let needed_bytes = self
            .buffer
            .len()
            .saturating_mul(2)
            .saturating_add(1024 * 1024);
        let snapshot = self.buffer.snapshot();
        self.save_gen = self.save_gen.wrapping_add(1);
        self.pending_convert = Some(PendingConvert {
            to,
            eol,
            to_has_bom: transform.to_has_bom,
        });
        self.save_job = Some(spawn_save(
            self.save_gen,
            SavePlan::Rewrite {
                path,
                needed_bytes,
                transform: Some(transform),
            },
            snapshot,
            notify,
        ));
        Ok(())
    }

    /// Processes a [`SaveMsg`] from the save worker, ignoring stale generations.
    /// Returns `None` for progress/stale messages. Terminal messages finish the save:
    /// the recovery journal is deleted (D-10), the stale file source is replaced by a
    /// clean re-open of the saved file (D-01), the piece table re-bases onto it while
    /// the undo stack survives (D-03), and the doc is marked clean at the new version.
    /// When the save was a conversion ([`Doc::start_convert`]), the doc's codec state
    /// and line index are updated to the converted bytes. `notify` wakes the UI when
    /// the post-convert indexer is (re)started.
    pub fn handle_save_msg(
        &mut self,
        msg: SaveMsg,
        notify: Box<dyn Fn() + Send>,
    ) -> Option<SaveOutcome> {
        let active_gen = self.save_job.as_ref().map(|j| j.generation)?;
        if msg.generation() != active_gen {
            return None;
        }
        match msg {
            SaveMsg::Progress { .. } => None,
            SaveMsg::Done { path, .. } => {
                self.save_job = None;
                // A clean save deletes the recovery journal (D-10).
                self.journal = None;
                // Save As: adopt the new path/name (D-06).
                if self.path.as_deref() != Some(path.as_path()) {
                    self.path = Some(path.clone());
                    self.name = open::display_name(&path);
                    self.markdown_cache = None;
                    self.markdown_rendered = self.markdown_rendered && self.is_markdown();
                    self.table_cache = None;
                    self.table_rendered = self.is_tabular();
                }
                // D-01: the old handle is stale after the replace; re-open the saved
                // file cleanly and re-base onto it.
                match FileSource::open(&path) {
                    Ok(fs) => {
                        let arc = Arc::new(fs);
                        self.file_source = Some(Arc::clone(&arc));
                        self.buffer
                            .rebase_to_source(Arc::clone(&arc) as Arc<dyn TextSource>);
                        self.undo.mark_clean(self.buffer.version());
                        // The saved file is the new baseline: change polls compare
                        // against its identity and any pending external-change state
                        // is obsolete (SAVE-06).
                        self.accepted_identity = Some(arc.identity());
                        self.external_change = None;
                        self.acknowledged_change = None;
                        self.path_gone = false;
                        self.last_poll = Instant::now();
                        if let Some(pc) = self.pending_convert.take() {
                            self.apply_converted(pc, notify);
                        }
                        Some(SaveOutcome::Saved)
                    }
                    Err(e) => {
                        self.pending_convert = None;
                        Some(SaveOutcome::SavedWithWarning(format!(
                            "saved, but the file could not be re-opened: {e}"
                        )))
                    }
                }
            }
            SaveMsg::Failed { error, .. } => {
                self.save_job = None;
                self.pending_convert = None;
                Some(SaveOutcome::Failed(error))
            }
            SaveMsg::Cancelled { .. } => {
                self.save_job = None;
                self.pending_convert = None;
                Some(SaveOutcome::Cancelled)
            }
        }
    }

    /// Changes how the existing bytes are decoded without writing the file.
    /// The piece table, undo history and byte offsets are preserved; decoding,
    /// markdown/table caches and the line-index scan mode are rebuilt for the
    /// new codec. Refuses while a save is in flight (the worker owns a snapshot
    /// and may still write old-codec bytes) and cancels Replace All/table work.
    pub fn reinterpret(&mut self, to: Encoding) -> Result<(), String> {
        self.reinterpret_with_notify(to, Box::new(|| {}))
    }

    /// [`reinterpret`](Self::reinterpret) with a repaint callback for the
    /// restarted background line indexer.
    pub fn reinterpret_with_notify(
        &mut self,
        to: Encoding,
        notify: Box<dyn Fn() + Send>,
    ) -> Result<(), String> {
        if self.save_job.is_some() {
            return Err("a save is in progress; wait for it to finish".to_owned());
        }
        // Read before mutating so a changed/frozen buffer leaves the doc intact.
        let head = read_clamped(&self.buffer, 0, open::HEAD_BYTES)
            .map_err(|error| format!("could not read the document: {error}"))?;
        let len = self.buffer.len();

        if let Some(job) = self.replace_job.take() {
            job.cancel();
        }
        self.finish_replace_job();
        self.cancel_index();
        // Detach the table worker: its sender now has no receiver, so even when
        // the parse finishes it cannot install a stale model.
        self.table_job = None;
        self.markdown_cache = None;
        self.table_cache = None;
        self.pending_convert = None;
        self.convert_offer = None;
        self.convert_target = None;
        self.pending_jump = None;
        self.text_view.invalidate_layout();
        self.text_view.invalidate_codec();
        // A failed read freezes the view on its last good rows (the app sets
        // `frozen` when `show` reports an error). A re-interpret is a new decode
        // of the same bytes, not a new file, so let the view try again, exactly
        // like `reset_for_reload`. Without this the old text stays on screen
        // until the file is reopened.
        self.frozen = false;

        self.encoding = to;
        self.encoding_source = EncodingSource::Manual;
        self.has_bom = match to {
            Encoding::Utf8 => head.starts_with(&[0xEF, 0xBB, 0xBF]),
            Encoding::Utf16Le => head.starts_with(&[0xFF, 0xFE]),
            Encoding::Utf16Be => head.starts_with(&[0xFE, 0xFF]),
            _ => false,
        };
        self.eol = if to.is_utf16() {
            open::eol_of_utf16(&head, to == Encoding::Utf16Le)
        } else {
            open::eol_of_sample(&head)
        };
        // A UTF-16 stream contains NUL bytes but is text, not a binary file.
        self.binary = open::looks_binary(&head) && !to.is_utf16();

        let scan = NewlineScan::for_encoding(to);
        self.index = LineIndex::new(len, &head, scan);
        self.index_job = if len > 0 {
            // Scan a snapshot of the piece table, not the file: reinterpretation
            // preserves unsaved edits and may apply to an untitled document.
            Some(spawn_indexer(
                self.generation,
                Box::new(self.buffer.snapshot()),
                notify,
                to,
            ))
        } else {
            None
        };
        Ok(())
    }

    /// Updates codec state and rebuilds the line index after a successful
    /// conversion save (the bytes on disk are now in the new codec/EOL).
    fn apply_converted(&mut self, pc: PendingConvert, notify: Box<dyn Fn() + Send>) {
        self.encoding = pc.to;
        self.has_bom = pc.to_has_bom;
        self.encoding_source = if pc.to_has_bom {
            EncodingSource::Bom
        } else {
            EncodingSource::Default
        };
        if let Some(kind) = pc.eol {
            self.eol = kind;
        }
        // The byte offsets all shifted: rebuild the index over the converted
        // head and restart the background indexer with the matching scan.
        let len = self.buffer.len();
        let head = read_clamped(&self.buffer, 0, open::HEAD_BYTES).unwrap_or_default();
        let scan = NewlineScan::for_encoding(pc.to);
        self.index = LineIndex::new(len, &head, scan);
        self.index_job = if len > 0 {
            self.file_source
                .as_ref()
                .and_then(|fs| fs.reopen_for_scan().ok())
                .map(|scan_src| spawn_indexer(self.generation, Box::new(scan_src), notify, pc.to))
        } else {
            None
        };
        self.text_view.invalidate_layout();
        self.text_view.invalidate_codec();
    }

    // ---- Crash recovery journal (SAVE-09, D-09..D-12) ----

    /// Opens the recovery journal lazily on the first edit that dirties the doc.
    /// Journaling is best-effort: when the app-data dir is unavailable or the journal
    /// cannot be created, it stays off for this doc — never a user-visible error and
    /// never a blocked edit.
    fn ensure_journal(&mut self) {
        if self.journal.is_some() || self.journal_broken {
            return;
        }
        let Some(dir) = self.journal_dir.clone().or_else(recovery_dir) else {
            self.journal_broken = true;
            return;
        };
        let (file_len, mtime) = match &self.file_source {
            Some(fs) => {
                let id = fs.identity();
                (id.len, id.modified)
            }
            None => (0, None),
        };
        match RecoveryJournal::open(&dir, self.path.as_deref(), file_len, mtime) {
            Ok(j) => self.journal = Some(j),
            Err(_) => self.journal_broken = true,
        }
    }

    /// Appends one edit record to the journal immediately (D-10). A capped journal
    /// (D-12) is flagged once for the UI notice; journal I/O never fails an edit.
    fn journal_edit(&mut self, offset: u64, old_len: u64, new_bytes: &[u8]) {
        self.ensure_journal();
        if let Some(j) = self.journal.as_mut()
            && matches!(j.record(offset, old_len, new_bytes), Ok(false))
        {
            self.note_journal_cap();
        }
    }

    fn note_journal_cap(&mut self) {
        if !self.journal_cap_latched {
            self.journal_cap_latched = true;
            self.journal_capped_pending = true;
        }
    }

    /// Consumes the one-shot "journal is full" notice (D-12); true once per doc.
    pub fn take_journal_capped_notice(&mut self) -> bool {
        std::mem::take(&mut self.journal_capped_pending)
    }

    /// Appends the inverse of an undone edit to the journal: the edit's
    /// `new_bytes` at its offset are replaced back with its `old_bytes`
    /// (CR-1, WR-3, D-10). The journal is strictly append-only and is *never*
    /// rebuilt from the undo stack: a rebuild would resurrect edits already
    /// baked into a saved baseline (CR-1) and would drop edits evicted from
    /// the bounded stack (WR-3). Appending the inverse keeps the invariant
    /// that replaying the journal over the base file reproduces the buffer
    /// exactly, whatever the undo stack still remembers.
    fn journal_undo(&mut self, entry: &UndoEntry) {
        self.journal_edit(entry.offset, entry.new_bytes.len() as u64, &entry.old_bytes);
    }

    /// Replays recorded journal edits into this doc in order (D-11 recovery), returning
    /// how many applied. The whole journal is validated against the current buffer before
    /// the first edit, so a hostile or stale record cannot clamp at EOF or leave a partial
    /// replay. Each applied edit is undoable and re-journalled — recovered edits stay
    /// crash-protected until the user saves.
    pub fn replay_journal(&mut self, records: &[JournalRecord]) -> usize {
        self.replay_journal_checked(records).unwrap_or(0)
    }

    /// Checked form of [`replay_journal`](Self::replay_journal). On validation failure the
    /// buffer is untouched and the error lets the app quarantine and resurface the journal.
    pub fn replay_journal_checked(
        &mut self,
        records: &[JournalRecord],
    ) -> Result<usize, JournalReplayError> {
        validate_journal(records, self.buffer.len())?;
        let mut applied = 0;
        for (record, r) in records.iter().enumerate() {
            let end = r.offset + r.old_len;
            self.apply_edit(r.offset..end, &r.new_bytes, EditOrigin::Text, false)
                .map_err(|error| JournalReplayError::Apply {
                    record,
                    message: error.to_string(),
                })?;
            applied += 1;
        }
        Ok(applied)
    }

    /// Resets the document in place after a reload, cancelling any running workers and clamping
    /// the anchor/selection to the new length.
    pub fn reset_for_reload(
        &mut self,
        opened: Opened,
        generation: u64,
        notify: Box<dyn Fn() + Send>,
    ) {
        self.cancel_index();
        self.cancel_copy();
        if let Some(job) = self.replace_job.take() {
            job.cancel();
        }
        self.finish_replace_job();
        // A reload discards in-flight edits: cancel any save and drop the journal
        // (the reloaded content is the new baseline, so there is nothing to recover).
        if let Some(job) = self.save_job.take() {
            job.cancel();
        }
        self.journal = None;
        let prev_top = self.current_top();
        let table_pref = self.table_rendered;
        let file_arc = Arc::new(opened.source);
        // A reload re-baselines everything: the fresh open's identity becomes the
        // accepted one and all external-change state is obsolete (SAVE-06).
        self.accepted_identity = Some(file_arc.identity());
        self.external_change = None;
        self.acknowledged_change = None;
        self.path_gone = false;
        self.last_poll = Instant::now();
        self.path = Some(opened.path);
        self.name = opened.name;
        self.markdown_cache = None;
        self.markdown_rendered = self.markdown_rendered && self.is_markdown();
        self.table_cache = None;
        self.table_rendered = if self.is_parquet() {
            true
        } else {
            table_pref && self.is_tabular()
        };
        self.index = LineIndex::new(
            opened.len,
            &opened.head,
            NewlineScan::for_encoding(opened.encoding),
        );
        self.index_job = if opened.len > 0 {
            file_arc.reopen_for_scan().ok().map(|scan_src| {
                spawn_indexer(generation, Box::new(scan_src), notify, opened.encoding)
            })
        } else {
            None
        };
        self.buffer = PieceTable::from_source(Arc::clone(&file_arc) as Arc<dyn TextSource>);
        self.undo.clear(self.buffer.version());
        self.file_source = Some(file_arc);
        self.text_view.reset();
        self.hex_view.reset();
        self.wrap_auto_disabled = opened.len > LARGE_WRAP_LIMIT;
        if self.wrap_auto_disabled {
            self.text_view.wrap = false;
        }
        let clamped = if opened.len == 0 {
            0
        } else {
            prev_top.min(opened.len - 1)
        };
        let _ = self.text_view.jump_to(&self.buffer, clamped);
        self.hex_view.jump_to(clamped);
        self.sel.clamp(opened.len);
        self.binary = opened.binary;
        self.encoding = opened.encoding;
        self.encoding_source = opened.encoding_source;
        self.has_bom = opened.has_bom;
        self.binary_banner_dismissed = false;
        self.pending_jump = None;
        self.eol = opened.eol;
        self.frozen = false;
        self.tail = false;
        self.tail_follow = false;
        self.tail_last_len = opened.len;
        self.tail_last_poll = Instant::now();
        self.generation = generation;
    }

    /// The one stale-result rule for worker results: a worker wraps what it
    /// produced in [`Stamped`] under the codec it started with, and the value
    /// can only be read while the document still shows that codec. A re-interpret
    /// changes the codec without changing the bytes or the buffer version.
    fn accept<T>(&self, stamped: Stamped<T>) -> Option<T> {
        stamped.into_value_if(self.encoding)
    }

    /// The same rule for a value already stored in a cache, which keeps its
    /// stamp beside it instead of inside a payload.
    fn accepts(&self, stamp: CodecStamp) -> bool {
        stamp.is_current(self.encoding)
    }

    /// Processes an [`IndexMsg`], ignoring messages from stale generations and
    /// from a job started under another codec.
    /// Returns `Some(err_msg)` if indexing failed.
    pub fn handle_index_msg(&mut self, msg: IndexMsg) -> Option<String> {
        // A job that outlived a re-interpret keeps the same generation, so its
        // counts are only safe to drop. The payload sits behind its stamp, and
        // `accept` is the only reader, so the codec check cannot be skipped.
        let (generation, data) = msg.into_parts();
        if generation != self.generation {
            return None;
        }
        let data = self.accept(data)?;
        let mut failed = None;
        let finished = matches!(
            data,
            IndexData::Done { .. } | IndexData::Failed { .. } | IndexData::Cancelled
        );
        if let IndexData::Failed { error } = &data {
            failed = Some(error.clone());
        }
        self.index.apply(&data);
        if finished {
            self.index_job = None;
            // The indexer counts raw `\n`/`\r` bytes; for UTF-16 documents that
            // classification is meaningless (ENC-04), so keep the head-based
            // detection from `Opened::eol`.
            if !self.encoding.is_utf16()
                && let Some(eol) = self.index.eol()
            {
                self.eol = eol;
            }
            if self.index.is_complete()
                && let Some(pj) = self.pending_jump.take()
                && self.text_view.scroll_epoch == pj.saved_scroll_epoch
                && let Ok(res) = goto::resolve(pj.target, &self.buffer, &self.index)
            {
                let _ = self.text_view.jump_to(&self.buffer, res.offset);
                self.hex_view.jump_to(res.offset);
            }
        }
        failed
    }

    /// Processes a [`CopyMsg`], returning `Some(Ok(text))` on Done, `Some(Err(msg))` on Failed.
    pub fn handle_copy_msg(&mut self, msg: CopyMsg) -> Option<Result<String, String>> {
        let active_gen = self.copy_job.as_ref().map(|j| j.generation)?;
        if msg.generation() != active_gen {
            return None;
        }
        match msg {
            CopyMsg::Progress { .. } => None,
            CopyMsg::Done { text, .. } => {
                self.copy_job = None;
                // The text was decoded with the codec the copy started under. A
                // re-interpret since then makes it the wrong text, so it must not
                // reach the clipboard.
                Some(
                    self.accept(text).ok_or_else(|| {
                        "Encoding changed during Copy; nothing was copied".to_owned()
                    }),
                )
            }
            CopyMsg::Failed { error, .. } => {
                self.copy_job = None;
                Some(Err(error))
            }
            CopyMsg::Cancelled { .. } => {
                self.copy_job = None;
                None
            }
        }
    }

    /// True while a Replace All planner is running for this document.
    pub fn replace_running(&self) -> bool {
        self.replace_job.is_some()
    }

    /// Starts a cancellable Replace All planner over a snapshot. The plan is
    /// applied only when [`Doc::handle_replace_msg`] receives `Done`; until then
    /// the buffer is untouched. The snapshot's version is remembered so a plan
    /// built against a document that changed on the UI thread is discarded.
    pub fn start_replace_all(
        &mut self,
        query: CompiledQuery,
        replacement: String,
        notify: Box<dyn Fn() + Send + 'static>,
    ) -> Result<(), String> {
        if self.tail {
            return Err("Replace All is disabled while tailing".to_owned());
        }
        if self.read_only {
            return Err("Replace All is disabled in a read-only tab".to_owned());
        }
        if self.save_job.is_some() {
            return Err("a save is already in progress".to_owned());
        }
        if self.replace_job.is_some() {
            return Err("a Replace All is already in progress".to_owned());
        }

        let snapshot = self.buffer.snapshot();
        let version = self.buffer.version();
        self.replace_gen = self.replace_gen.wrapping_add(1);
        let generation = self.replace_gen;
        let config = ScanConfig::default().with_bom(self.has_bom);
        self.replace_start_version = Some(version);
        self.replace_progress = Some((0, self.buffer.len(), 0));
        self.replace_saving_label = Some("Replacing…".to_owned());
        self.replace_job = Some(spawn_replace_plan(
            generation,
            std::sync::Arc::new(snapshot),
            self.encoding,
            self.has_bom,
            query,
            replacement,
            config,
            notify,
        ));
        Ok(())
    }

    /// Requests cancellation. The label/progress stay until the worker's
    /// terminal message arrives; cancellation before commit changes no bytes.
    pub fn cancel_replace_all(&mut self) {
        if let Some(job) = self.replace_job.as_ref() {
            job.cancel();
        }
    }

    /// Handles one replace-worker message. Progress and cancellation return
    /// `None`; a completed plan returns its summary (or a clear error). Plans
    /// from a stale snapshot are refused without applying anything.
    pub fn handle_replace_msg(
        &mut self,
        msg: ReplaceMsg,
    ) -> Option<Result<ReplaceSummary, String>> {
        let active_gen = self.replace_job.as_ref().map(|job| job.generation)?;
        if msg.generation() != active_gen {
            return None;
        }

        match msg {
            ReplaceMsg::Progress {
                scanned,
                total,
                matches,
                ..
            } => {
                self.replace_progress = Some((scanned, total, matches));
                self.replace_saving_label =
                    Some(scanned.saturating_mul(100).checked_div(total).map_or_else(
                        || "Replacing…".to_owned(),
                        |pct| format!("Replacing {pct}%"),
                    ));
                None
            }
            ReplaceMsg::Done { plan, .. } => {
                if self
                    .replace_job
                    .as_ref()
                    .is_some_and(|job| job.is_cancelled())
                {
                    self.finish_replace_job();
                    return None;
                }
                if self.tail {
                    self.finish_replace_job();
                    return Some(Err("Replace All is disabled while tailing".to_owned()));
                }
                // The toggle can flip while the planner runs. Never apply a plan
                // to a tab the user has since made read-only.
                if self.read_only {
                    self.finish_replace_job();
                    return Some(Err("Read-only; Replace All was discarded".to_owned()));
                }
                // The matches were found with the codec the planner started under,
                // and a re-interpret keeps the buffer version, so only the codec
                // can tell that every offset now means different text.
                let Some(plan) = self.accept(plan) else {
                    self.finish_replace_job();
                    return Some(Err(
                        "Encoding changed during Replace All; results discarded".to_owned(),
                    ));
                };
                let start_version = self.replace_start_version.take();
                self.finish_replace_job();
                if start_version != Some(self.buffer.version()) {
                    return Some(Err(
                        "Document changed during Replace All; results discarded".to_owned(),
                    ));
                }
                Some(
                    self.apply_replace_plan(plan)
                        .map_err(|error| format!("Replace All failed: {error}")),
                )
            }
            ReplaceMsg::Cancelled { .. } => {
                self.finish_replace_job();
                None
            }
            ReplaceMsg::Error { message, .. } => {
                self.finish_replace_job();
                Some(Err(message))
            }
        }
    }

    fn finish_replace_job(&mut self) {
        self.replace_job = None;
        self.replace_progress = None;
        self.replace_saving_label = None;
        self.replace_start_version = None;
    }

    /// Toggles between Text and Hex modes while preserving the current byte position (D-09).
    pub fn toggle_mode(&mut self) {
        match self.mode {
            ViewMode::Text => {
                self.hex_view.set_top_from_text(self.text_view.top());
                self.mode = ViewMode::Hex;
            }
            ViewMode::Hex => {
                let off = self.hex_view.top_to_text();
                let _ = self.text_view.jump_to(&self.buffer, off);
                self.mode = ViewMode::Text;
            }
        }
    }

    pub fn current_top(&self) -> u64 {
        match self.mode {
            ViewMode::Text => self.text_view.top(),
            ViewMode::Hex => self.hex_view.top(),
        }
    }

    /// 1-based line, its exactness, and the 1-based byte column of `off`.
    /// The column counts bytes from the line start, the same measure the search
    /// results list shows. `offset_of` scans at most one index block, so this
    /// stays cheap on a line of any length.
    fn position_of(&self, off: u64) -> (u64, Exactness, u64) {
        let caret = off.min(self.len());
        let (line0, line_ex) = self
            .index
            .line_of(&self.buffer, caret)
            .unwrap_or((0, Exactness::Estimated));
        let (line_start, start_ex) = self
            .index
            .offset_of(&self.buffer, line0)
            .unwrap_or((0, Exactness::Estimated));
        let ex = if line_ex == Exactness::Exact && start_ex == Exactness::Exact {
            Exactness::Exact
        } else {
            Exactness::Estimated
        };
        (
            line0.saturating_add(1),
            ex,
            caret.saturating_sub(line_start).saturating_add(1),
        )
    }

    /// 1-based line, its exactness, and the 1-based byte column of the caret.
    pub fn caret_position(&self) -> (u64, Exactness, u64) {
        self.position_of(self.sel.head.min(self.len()))
    }

    /// Byte, 1-based line, exactness and 1-based byte column for the status
    /// bar. It describes the caret while the caret is inside the painted rows,
    /// and the top visible row otherwise, so a scroll moves the readout too.
    pub fn status_position(&self) -> (u64, u64, Exactness, u64) {
        let caret = self.sel.head.min(self.len());
        let bounds = match self.mode {
            ViewMode::Text => self.text_view.visible_row_bounds(),
            ViewMode::Hex => self.hex_view.visible_bounds(),
        };
        let off = readout_byte(caret, self.len(), bounds);
        let (line, ex, col) = self.position_of(off);
        (off, line, ex, col)
    }

    pub fn len(&self) -> u64 {
        self.buffer.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }
}

/// Byte the status bar describes: the caret while it sits inside the painted
/// rows (or at the end of the file on the last one), else the top row, so a
/// scroll alone still moves the readout.
fn readout_byte(caret: u64, len: u64, bounds: Option<(u64, u64)>) -> u64 {
    match bounds {
        Some((start, end)) if caret >= start && (caret < end || (caret == len && end >= len)) => {
            caret
        }
        Some((start, _)) => start,
        None => caret,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::open::open_blocking;
    use crate::replace::ReplaceSpan;
    use crate::testutil::TempDir;

    #[test]
    fn doc_new_and_cancel_index() {
        let dir = TempDir::new();
        let path = dir.file("sample.txt", b"hello\nworld\n");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        assert_eq!(doc.name, "sample.txt");
        assert_eq!(doc.mode, ViewMode::Text);
        assert!(!doc.binary);
        assert!(!doc.wrap_auto_disabled);
        assert!(!doc.is_dirty());
        assert!(doc.index_job.is_some());

        doc.cancel_index();
        assert!(doc.index_job.is_none());
        assert!(doc.index.is_cancelled());
    }

    #[test]
    fn handle_index_msg_ignores_stale_gen() {
        let dir = TempDir::new();
        let path = dir.file("a.txt", b"one\ntwo\n");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 5, Box::new(|| {}));
        doc.handle_index_msg(IndexMsg::new(
            4,
            Encoding::Utf8,
            IndexData::Done {
                total_newlines: 99,
                cr_total: 0,
            },
        ));
        assert!(!doc.index.is_complete());

        doc.handle_index_msg(IndexMsg::new(
            5,
            Encoding::Utf8,
            IndexData::Done {
                total_newlines: 2,
                cr_total: 0,
            },
        ));
        assert!(doc.index.is_complete());
        assert!(doc.index_job.is_none());
    }

    #[test]
    fn a_stale_codec_cannot_install_line_counts() {
        // A job that started before a re-interpret keeps the old codec stamp, and
        // its generation still matches. Its counts must not install anyway.
        let dir = TempDir::new();
        let path = dir.file("lines.txt", b"a,b\r\nc,d\r\n");
        let mut doc = Doc::new(open_blocking(&path).unwrap(), 4, Box::new(|| {}));
        assert_eq!(doc.encoding, Encoding::Utf8);
        doc.reinterpret(Encoding::Utf16Le).unwrap();

        // The bytes hold two LF bytes, so a UTF-8 stamp says 3 lines. Under UTF-16
        // LE neither pair is U+000A, so the codec on screen says 1 line.
        doc.handle_index_msg(IndexMsg::new(
            4,
            Encoding::Utf8,
            IndexData::Done {
                total_newlines: 2,
                cr_total: 2,
            },
        ));
        assert!(
            !doc.index.is_complete(),
            "a message from the old codec must not install"
        );
        assert_ne!(
            doc.index.total_lines().0,
            3,
            "the UTF-8 stamp counted two newlines"
        );

        doc.handle_index_msg(IndexMsg::new(
            4,
            Encoding::Utf16Le,
            IndexData::Done {
                total_newlines: 0,
                cr_total: 0,
            },
        ));
        assert!(doc.index.is_complete(), "the codec on screen installs");
        assert_eq!(doc.index.total_lines(), (1, Exactness::Exact));
    }

    #[test]
    fn a_copy_started_before_a_reinterpret_cannot_reach_the_clipboard() {
        use crate::copy::{CopyKind, CopyMsg, spawn_copy};

        let dir = TempDir::new();
        let path = dir.file("cafe.txt", "caf\u{e9} au lait\n".as_bytes());
        let mut doc = Doc::new(open_blocking(&path).unwrap(), 2, Box::new(|| {}));
        assert_eq!(doc.encoding, Encoding::Utf8);

        let len = doc.buffer.len();
        doc.copy_job = Some(spawn_copy(
            1,
            Box::new(doc.buffer.snapshot()),
            0..len,
            CopyKind::Text,
            Box::new(|| {}),
            Encoding::Utf8,
        ));
        doc.reinterpret(Encoding::Utf16Le).unwrap();

        // The worker sends text decoded by UTF-8, the codec the copy started with.
        let msg = loop {
            let received = doc
                .copy_job
                .as_ref()
                .map(|job| job.rx.recv_timeout(Duration::from_secs(5)));
            match received {
                Some(Ok(CopyMsg::Progress { .. })) => continue,
                Some(Ok(msg)) => break msg,
                Some(Err(error)) => panic!("copy worker stopped: {error}"),
                None => panic!("the copy job is gone"),
            }
        };
        assert!(
            matches!(doc.handle_copy_msg(msg), Some(Err(_))),
            "text from the old codec must not reach the clipboard"
        );
        assert!(doc.copy_job.is_none(), "the copy is dropped");
    }

    #[test]
    fn a_replace_plan_started_before_a_reinterpret_is_discarded() {
        use crate::replace::ReplaceMsg;

        let dir = TempDir::new();
        let path = dir.file("r.txt", "caf\u{e9}\n".as_bytes());
        let mut doc = Doc::new(open_blocking(&path).unwrap(), 3, Box::new(|| {}));
        let before = read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap();
        let version = doc.buffer.version();
        let query = CompiledQuery::new(
            "caf\u{e9}",
            crate::search::SearchOptions {
                case_sensitive: true,
                whole_word: false,
                regex: false,
            },
        )
        .unwrap();
        doc.start_replace_all(query, "tea".to_owned(), Box::new(|| {}))
            .unwrap();

        // A re-interpret normally drops the planner. Keep this one, as a stale job
        // that a future change could leave attached, and deliver its plan anyway.
        let job = doc.replace_job.take().expect("planner");
        doc.reinterpret(Encoding::Utf16Le).unwrap();
        doc.replace_job = Some(job);
        doc.replace_start_version = Some(version);

        let msg = loop {
            let received = doc
                .replace_job
                .as_ref()
                .map(|job| job.rx.recv_timeout(Duration::from_secs(5)));
            match received {
                Some(Ok(ReplaceMsg::Progress { .. })) => continue,
                Some(Ok(msg)) => break msg,
                Some(Err(error)) => panic!("planner stopped: {error}"),
                None => panic!("the planner is gone"),
            }
        };
        let outcome = doc.handle_replace_msg(msg);
        assert!(
            matches!(&outcome, Some(Err(message)) if message.contains("Encoding changed")),
            "the plan from the old codec must be refused"
        );
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            before,
            "no bytes change"
        );
        assert!(doc.replace_job.is_none());
    }

    #[test]
    fn reset_for_reload_resets_state() {
        let dir = TempDir::new();
        let path = dir.file("r.txt", b"alpha\nbeta\ngamma\n");
        let o1 = open_blocking(&path).unwrap();
        let mut doc = Doc::new(o1, 1, Box::new(|| {}));
        doc.frozen = true;
        doc.binary_banner_dismissed = true;

        let o2 = open_blocking(&path).unwrap();
        doc.reset_for_reload(o2, 2, Box::new(|| {}));
        assert!(!doc.frozen);
        assert!(!doc.binary_banner_dismissed);
        assert_eq!(doc.generation, 2);
    }

    #[test]
    fn mode_switch_preserves_position() {
        let dir = TempDir::new();
        let path = dir.file("m.txt", b"0123456789abcdef\nsecond line\n");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        doc.text_view.jump_to(&doc.buffer, 17).unwrap();
        doc.toggle_mode();
        assert_eq!(doc.mode, ViewMode::Hex);
        assert_eq!(doc.hex_view.top(), 16);
        doc.toggle_mode();
        assert_eq!(doc.mode, ViewMode::Text);
        assert_eq!(doc.text_view.top(), 0);
    }

    #[test]
    fn status_byte_prefers_the_caret_and_falls_back_to_the_top_row() {
        // Visible rows 0..10: the caret inside them wins.
        assert_eq!(readout_byte(5, 100, Some((0, 10))), 5);
        // Caret scrolled above the viewport: the top row answers.
        assert_eq!(readout_byte(2, 100, Some((40, 60))), 40);
        // Caret scrolled below it: the top row answers too.
        assert_eq!(readout_byte(90, 100, Some((40, 60))), 40);
        // Caret at the end of the file stays on the last painted row.
        assert_eq!(readout_byte(100, 100, Some((90, 100))), 100);
        // No frame yet: keep the caret.
        assert_eq!(readout_byte(5, 100, None), 5);
    }

    #[test]
    fn caret_position_follows_the_caret_line_and_column() {
        // "abc\ndefg\nhi": the caret drives the line, the column and the offset,
        // so a click or a drag moves the readout in the status bar.
        let dir = TempDir::new();
        let path = dir.file("pos.txt", b"abc\ndefg\nhi");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        // Finish the index without waiting for the worker thread.
        doc.handle_index_msg(IndexMsg::new(
            1,
            Encoding::Utf8,
            IndexData::Done {
                total_newlines: 2,
                cr_total: 0,
            },
        ));

        doc.sel = Selection::caret(0);
        assert_eq!(doc.caret_position(), (1, Exactness::Exact, 1));
        doc.sel = Selection::caret(5);
        assert_eq!(doc.caret_position(), (2, Exactness::Exact, 2));
        // Byte 8 is the newline that ends the second line; the third line
        // starts right after it.
        doc.sel = Selection::caret(8);
        assert_eq!(doc.caret_position(), (2, Exactness::Exact, 5));
        doc.sel = Selection::caret(9);
        assert_eq!(doc.caret_position(), (3, Exactness::Exact, 1));
        doc.sel = Selection::caret(doc.len());
        assert_eq!(doc.caret_position(), (3, Exactness::Exact, 3));

        // A selection reports the caret end, not the anchor.
        doc.sel = Selection { anchor: 0, head: 6 };
        assert_eq!(doc.caret_position(), (2, Exactness::Exact, 3));
    }

    #[test]
    fn markdown_toggle_is_limited_to_markdown_names() {
        let dir = TempDir::new();
        let path = dir.file("notes.md", b"# Title\n");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        assert!(doc.is_markdown());
        doc.toggle_markdown();
        assert!(doc.showing_markdown());
        doc.toggle_markdown();
        assert!(!doc.showing_markdown());

        let path = dir.file("notes.txt", b"# Title\n");
        let opened = open_blocking(&path).unwrap();
        let mut plain = Doc::new(opened, 2, Box::new(|| {}));
        plain.toggle_markdown();
        assert!(!plain.showing_markdown());
    }

    #[test]
    fn csv_opens_in_the_table_view_and_can_toggle_to_source() {
        let dir = TempDir::new();
        let path = dir.file("data.csv", b"name,value\nalpha,1\nbeta,2\n");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        assert_eq!(doc.table_kind(), Some(TableKind::Csv));
        assert!(doc.showing_table());
        assert!(doc.showing_rendered());
        doc.ensure_table(Box::new(|| {})).unwrap();
        let table = doc.table().unwrap();
        assert_eq!(table.headers, ["name", "value"]);
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[0], ["alpha", "1"]);
        assert!(!table.truncated);

        doc.toggle_table();
        assert!(!doc.showing_table());
        doc.toggle_table();
        assert!(doc.showing_table());
    }

    #[test]
    fn a_huge_csv_pages_instead_of_stopping() {
        let dir = TempDir::new();
        let mut text = String::from("a,b\n");
        while text.len() < table::CSV_PREFIX_BYTES + 8_000 {
            text.push_str("1,2\n");
        }
        let path = dir.file("big.csv", text.as_bytes());
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        doc.ensure_table(Box::new(|| {})).unwrap();
        let first_page = doc.table().expect("table").rows.len();
        assert_eq!(doc.table().unwrap().headers, ["a", "b"]);
        assert!(
            doc.table().unwrap().next_offset.is_some(),
            "the rest of the file is offered as a next page"
        );
        assert!(doc.load_next_table_page().unwrap(), "a page was read");
        let table_doc = doc.table().expect("table");
        assert!(
            table_doc.rows.len() > first_page,
            "the next page adds rows: {} then {}",
            first_page,
            table_doc.rows.len()
        );
        assert_eq!(table_doc.headers, ["a", "b"], "the header stays put");
        assert!(!table_doc.rows[first_page - 1].is_empty());
    }

    #[test]
    fn reload_preserves_a_csv_source_view_choice() {
        let dir = TempDir::new();
        let path = dir.file("data.csv", b"name,value\nalpha,1\n");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        doc.toggle_table();
        assert!(!doc.showing_table());

        let reopened = open_blocking(&path).unwrap();
        doc.reset_for_reload(reopened, 2, Box::new(|| {}));
        assert!(!doc.showing_table(), "reload keeps the source view");
    }

    #[test]
    fn parquet_table_is_always_on_and_cannot_be_toggled_off() {
        let dir = TempDir::new();
        let path = dir.file("data.parquet", b"");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        assert_eq!(doc.table_kind(), Some(TableKind::Parquet));
        assert!(doc.showing_table());
        doc.toggle_table();
        assert!(doc.showing_table());
        doc.ensure_table(Box::new(|| {})).unwrap();
        for _ in 0..200 {
            if doc.poll_table_job() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(doc.table().is_some());
        #[cfg(not(feature = "parquet"))]
        assert!(
            doc.table()
                .unwrap()
                .error
                .as_deref()
                .is_some_and(|error| error.contains("not enabled"))
        );
    }

    #[test]
    fn csv_preview_reads_only_the_prefix_and_marks_truncation() {
        let mut bytes = b"a,b\n".to_vec();
        bytes.resize(table::CSV_PREFIX_BYTES + 16, b'x');
        let dir = TempDir::new();
        let path = dir.file("large.csv", &bytes);
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        doc.ensure_table(Box::new(|| {})).unwrap();
        assert!(doc.table().unwrap().truncated);
    }

    #[test]
    fn markdown_model_is_cached_until_the_buffer_changes() {
        let mut doc = seeded_doc(b"# One\n");
        doc.name = "notes.md".to_owned();
        doc.ensure_markdown().unwrap();
        let first = doc.markdown().unwrap() as *const markdown::MarkdownDoc;
        assert!(matches!(
            doc.markdown().unwrap().blocks.first().map(|b| &b.kind),
            Some(markdown::BlockKind::Heading { level: 1, .. })
        ));

        doc.ensure_markdown().unwrap();
        assert_eq!(
            first,
            doc.markdown().unwrap() as *const markdown::MarkdownDoc,
            "unchanged buffer reuses the parsed model"
        );

        let end = doc.len();
        doc.apply_edit(end..end, b"\n## Two\n", EditOrigin::Text, false)
            .unwrap();
        doc.ensure_markdown().unwrap();
        assert_eq!(
            doc.markdown()
                .unwrap()
                .blocks
                .iter()
                .filter(|b| matches!(b.kind, markdown::BlockKind::Heading { .. }))
                .count(),
            2
        );
    }

    #[test]
    fn markdown_ignores_a_leading_bom() {
        let mut doc = seeded_doc(b"\xEF\xBB\xBF# Title\n");
        doc.name = "bom.md".to_owned();
        doc.ensure_markdown().unwrap();
        assert!(matches!(
            doc.markdown().unwrap().blocks.first().map(|b| &b.kind),
            Some(markdown::BlockKind::Heading { level: 1, .. })
        ));
    }

    #[test]
    fn markdown_preview_reads_only_the_cap() {
        let mut bytes = b"# Start\n".to_vec();
        bytes.resize(markdown::RENDER_CAP + 8, b'x');
        let mut doc = seeded_doc(&bytes);
        doc.name = "large.md".to_owned();
        doc.ensure_markdown().unwrap();
        let rendered = doc.markdown().unwrap();
        assert!(rendered.truncated);
        assert!(matches!(
            rendered.blocks.first().map(|b| &b.kind),
            Some(markdown::BlockKind::Heading { level: 1, .. })
        ));
    }

    struct GeneratedMarkdownSource {
        len: u64,
        max_requested: std::sync::atomic::AtomicU64,
    }

    impl TextSource for GeneratedMarkdownSource {
        fn len(&self) -> u64 {
            self.len
        }

        fn version(&self) -> u64 {
            0
        }

        fn read_range(&self, start: u64, buf: &mut [u8]) -> Result<(), SourceError> {
            self.max_requested
                .fetch_max(buf.len() as u64, std::sync::atomic::Ordering::Relaxed);
            let prefix = b"# Big\n";
            for (i, byte) in buf.iter_mut().enumerate() {
                let pos = start.saturating_add(i as u64);
                if pos < prefix.len() as u64 {
                    *byte = prefix[pos as usize];
                } else {
                    *byte = b'x';
                }
            }
            Ok(())
        }
    }

    #[test]
    fn markdown_never_requests_more_than_the_cap_from_the_source() {
        let source = std::sync::Arc::new(GeneratedMarkdownSource {
            len: 4 * 1024 * 1024,
            max_requested: std::sync::atomic::AtomicU64::new(0),
        });
        let mut doc = Doc::new_empty(1);
        doc.journal_broken = true;
        doc.name = "huge.md".to_owned();
        doc.buffer = PieceTable::from_source(source.clone() as std::sync::Arc<dyn TextSource>);
        doc.undo.clear(doc.buffer.version());
        doc.ensure_markdown().unwrap();
        assert!(doc.markdown().unwrap().truncated);
        assert!(
            source
                .max_requested
                .load(std::sync::atomic::Ordering::Relaxed)
                <= markdown::RENDER_CAP as u64
        );
    }

    #[test]
    fn markdown_table_rewrite_updates_the_source_and_undoes() {
        let mut doc = Doc::new_empty(1);
        doc.journal_broken = true;
        doc.name = "table.md".to_owned();
        let source = "# Table\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n\nafter\n";
        doc.apply_edit(0..0, source.as_bytes(), EditOrigin::Text, false)
            .unwrap();
        doc.ensure_markdown().unwrap();
        let range = doc
            .markdown()
            .unwrap()
            .blocks
            .iter()
            .find_map(|block| match &block.kind {
                crate::markdown::BlockKind::Table { source, .. } => source.clone(),
                _ => None,
            })
            .expect("table source range");
        doc.apply_markdown_table(range, "| A | B |\n| --- | --- |\n| 1 | 3 |\n")
            .unwrap();
        let text = String::from_utf8(read_clamped(&doc.buffer, 0, 256).unwrap()).unwrap();
        assert!(text.contains("| 1 | 3 |"), "{text:?}");
        assert!(text.contains("after"), "{text:?}");
        assert!(doc.undo());
        let text = String::from_utf8(read_clamped(&doc.buffer, 0, 256).unwrap()).unwrap();
        assert!(text.contains("| 1 | 2 |"), "{text:?}");
    }

    #[test]
    fn markdown_table_commit_applies_edits_to_multiple_tables() {
        let mut doc = Doc::new_empty(1);
        doc.journal_broken = true;
        doc.name = "multi.md".to_owned();
        doc.apply_edit(
            0..0,
            b"| A |\n| --- |\n| 1 |\n\n| C |\n| --- |\n| 3 |\n",
            EditOrigin::Text,
            false,
        )
        .unwrap();
        doc.ensure_markdown().unwrap();
        let version = doc.buffer.version();
        let mut states = markdown::TableUiStates::default();
        states.set_pending_for_test(0, version, "11", "1");
        states.set_pending_for_test(1, version, "33", "3");
        assert!(doc.commit_pending_markdown_table_edit(&mut states).unwrap());
        let text = String::from_utf8(read_clamped(&doc.buffer, 0, 256).unwrap()).unwrap();
        assert!(text.contains("| 11 |"), "{text:?}");
        assert!(text.contains("| 33 |"), "{text:?}");
        assert!(!states.has_pending_edit());
    }

    #[test]
    fn markdown_table_failed_rewrite_keeps_pending_editor() {
        let source = "> - | A |\n>   | --- |\n>   | 1 |\n";
        let mut doc = Doc::new_empty(1);
        doc.journal_broken = true;
        doc.name = "nested.md".to_owned();
        doc.apply_edit(0..0, source.as_bytes(), EditOrigin::Text, false)
            .unwrap();
        doc.ensure_markdown().unwrap();
        assert!(
            doc.markdown()
                .unwrap()
                .blocks
                .iter()
                .any(|block| matches!(block.kind, crate::markdown::BlockKind::Table { .. })),
            "source must parse as a table"
        );
        let version = doc.buffer.version();
        let mut states = markdown::TableUiStates::default();
        states.set_pending_for_test(0, version, "2", "1");
        assert!(doc.commit_pending_markdown_table_edit(&mut states).is_err());
        assert!(states.has_pending_edit());
        assert_eq!(states.pending_editor_for_test(0), Some(("2", "1")));
    }

    #[test]
    fn markdown_table_rewrite_preserves_quote_prefix_with_cr_eol() {
        let mut doc = Doc::new_empty(1);
        doc.journal_broken = true;
        doc.name = "quote-cr.md".to_owned();
        doc.eol = EolKind::Cr;
        doc.apply_edit(
            0..0,
            b"> | A |\r> | --- |\r> | 1 |\r",
            EditOrigin::Text,
            false,
        )
        .unwrap();
        doc.ensure_markdown().unwrap();
        let range = doc
            .markdown()
            .unwrap()
            .blocks
            .iter()
            .find_map(|block| match &block.kind {
                crate::markdown::BlockKind::Table { source, .. } => source.clone(),
                _ => None,
            })
            .expect("table source range");
        doc.apply_markdown_table(range, "| A |\n| --- |\n| 2 |\n")
            .unwrap();
        let text = String::from_utf8(read_clamped(&doc.buffer, 0, 256).unwrap()).unwrap();
        assert!(text.contains("> | 2 |\r"), "{text:?}");
        assert!(!text.contains("> | 1 |"), "{text:?}");
    }

    #[test]
    fn markdown_table_rewrite_preserves_list_indentation() {
        let source = "- item\n\n  | A |\n  | --- |\n  | 1 |\n";
        let mut doc = Doc::new_empty(1);
        doc.journal_broken = true;
        doc.name = "list.md".to_owned();
        doc.apply_edit(0..0, source.as_bytes(), EditOrigin::Text, false)
            .unwrap();
        doc.ensure_markdown().unwrap();
        let range = doc
            .markdown()
            .unwrap()
            .blocks
            .iter()
            .find_map(|block| match &block.kind {
                crate::markdown::BlockKind::Table { source, .. } => source.clone(),
                _ => None,
            })
            .expect("table source range");
        doc.apply_markdown_table(range, "| A |\n| --- |\n| 2 |\n")
            .unwrap();
        let text = String::from_utf8(read_clamped(&doc.buffer, 0, 256).unwrap()).unwrap();
        assert!(text.contains("  | 2 |"), "{text:?}");
        assert!(!text.contains("  | 1 |"), "{text:?}");
    }

    #[test]
    fn markdown_table_rewrite_preserves_blockquote_prefixes() {
        let source = "> intro\n>\n> | A |\n> | --- |\n> | 1 |\n";
        let mut doc = Doc::new_empty(1);
        doc.journal_broken = true;
        doc.name = "quote.md".to_owned();
        doc.apply_edit(0..0, source.as_bytes(), EditOrigin::Text, false)
            .unwrap();
        doc.ensure_markdown().unwrap();
        let range = doc
            .markdown()
            .unwrap()
            .blocks
            .iter()
            .find_map(|block| match &block.kind {
                crate::markdown::BlockKind::Table { source, .. } => source.clone(),
                _ => None,
            })
            .expect("table source range");
        doc.apply_markdown_table(range, "| A |\n| --- |\n| 2 |\n")
            .unwrap();
        let text = String::from_utf8(read_clamped(&doc.buffer, 0, 256).unwrap()).unwrap();
        assert!(text.contains("> | 2 |"), "{text:?}");
        assert!(!text.contains("> | 1 |"), "{text:?}");
        assert!(text.contains("> intro"), "{text:?}");
    }

    #[test]
    fn markdown_table_rewrite_maps_cr_only_offsets() {
        let mut doc = Doc::new_empty(1);
        doc.journal_broken = true;
        doc.name = "cr.md".to_owned();
        doc.eol = EolKind::Cr;
        doc.apply_edit(0..0, b"| A |\r| --- |\r| 1 |\r", EditOrigin::Text, false)
            .unwrap();
        doc.ensure_markdown().unwrap();
        let range = doc
            .markdown()
            .unwrap()
            .blocks
            .iter()
            .find_map(|block| match &block.kind {
                crate::markdown::BlockKind::Table { source, .. } => source.clone(),
                _ => None,
            })
            .expect("table source range");
        doc.apply_markdown_table(range, "| A |\n| --- |\n| 2 |\n")
            .unwrap();
        let text = String::from_utf8(read_clamped(&doc.buffer, 0, 256).unwrap()).unwrap();
        assert!(text.contains("| 2 |\r"), "{text:?}");
        assert!(!text.contains("| 1 |"), "{text:?}");
    }

    #[test]
    fn markdown_table_rewrite_maps_utf8_bom_offsets() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(b"# T\n\n| A |\n| --- |\n| 1 |\n");
        let mut doc = Doc::new_empty(1);
        doc.journal_broken = true;
        doc.name = "bom.md".to_owned();
        doc.has_bom = true;
        doc.buffer =
            PieceTable::from_source(std::sync::Arc::new(crate::source::MemSource::new(bytes))
                as std::sync::Arc<dyn TextSource>);
        doc.undo.clear(doc.buffer.version());
        doc.ensure_markdown().unwrap();
        let range = doc
            .markdown()
            .unwrap()
            .blocks
            .iter()
            .find_map(|block| match &block.kind {
                crate::markdown::BlockKind::Table { source, .. } => source.clone(),
                _ => None,
            })
            .expect("table source range");
        doc.apply_markdown_table(range, "| A |\n| --- |\n| 2 |\n")
            .unwrap();
        let bytes = read_clamped(&doc.buffer, 0, 256).unwrap();
        assert_eq!(&bytes[..3], &[0xEF, 0xBB, 0xBF]);
        let decoded = String::from_utf8(bytes).unwrap();
        assert!(decoded.contains("| 2 |"), "{decoded:?}");
    }

    #[test]
    fn markdown_table_rewrite_maps_utf16be_crlf_offsets() {
        let source = "# T \u{1f600}\r\n\r\n| A |\r\n| --- |\r\n| 1 |\r\n";
        let mut bytes = vec![0xFE, 0xFF];
        bytes.extend_from_slice(&Encoding::Utf16Be.encode_text(source));
        let mut doc = Doc::new_empty(1);
        doc.journal_broken = true;
        doc.name = "be.md".to_owned();
        doc.encoding = Encoding::Utf16Be;
        doc.eol = EolKind::Crlf;
        doc.has_bom = true;
        doc.buffer =
            PieceTable::from_source(std::sync::Arc::new(crate::source::MemSource::new(bytes))
                as std::sync::Arc<dyn TextSource>);
        doc.undo.clear(doc.buffer.version());
        doc.ensure_markdown().unwrap();
        let range = doc
            .markdown()
            .unwrap()
            .blocks
            .iter()
            .find_map(|block| match &block.kind {
                crate::markdown::BlockKind::Table { source, .. } => source.clone(),
                _ => None,
            })
            .expect("table source range");
        doc.apply_markdown_table(range, "| A |\n| --- |\n| 2 |\n")
            .unwrap();
        let bytes = read_clamped(&doc.buffer, 0, 512).unwrap();
        assert_eq!(&bytes[..2], &[0xFE, 0xFF]);
        let decoded = decode_bytes(&bytes, Encoding::Utf16Be);
        assert!(decoded.contains("| 2 |\r\n"), "{decoded:?}");
    }

    #[test]
    fn markdown_table_rewrite_maps_utf16_offsets() {
        let text = "# T\n\n| A |\n| --- |\n| 1 |\n";
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(Encoding::Utf16Le.encode_text(text));
        let mut doc = Doc::new_empty(1);
        doc.journal_broken = true;
        doc.name = "utf16.md".to_owned();
        doc.encoding = Encoding::Utf16Le;
        doc.has_bom = true;
        doc.buffer =
            PieceTable::from_source(std::sync::Arc::new(crate::source::MemSource::new(bytes))
                as std::sync::Arc<dyn TextSource>);
        doc.undo.clear(doc.buffer.version());
        doc.ensure_markdown().unwrap();
        let range = doc
            .markdown()
            .unwrap()
            .blocks
            .iter()
            .find_map(|block| match &block.kind {
                crate::markdown::BlockKind::Table { source, .. } => source.clone(),
                _ => None,
            })
            .expect("table source range");
        doc.apply_markdown_table(range, "| A |\n| --- |\n| 2 |\n")
            .unwrap();
        let bytes = read_clamped(&doc.buffer, 0, 256).unwrap();
        let decoded = decode_bytes(&bytes, Encoding::Utf16Le);
        assert!(decoded.contains("| 2 |"), "{decoded:?}");
    }

    #[test]
    fn external_change_invalidates_the_markdown_cache() {
        let dir = TempDir::new();
        let path = dir.file("live.md", b"# One\n");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        doc.ensure_markdown().unwrap();
        assert!(doc.markdown_cache.is_some());

        dir.file("live.md", b"# Two changed\n");
        doc.touch_poll();
        assert_eq!(doc.poll_change(Instant::now()), PollResult::Changed);
        assert!(doc.markdown_cache.is_none());
    }

    #[test]
    fn shared_undo_across_text_and_hex_and_dirty_flag() {
        let mut doc = Doc::new_empty(1);
        // Keep this test out of the real app-data recovery dir.
        doc.journal_broken = true;
        assert_eq!(doc.name, "Untitled");
        assert!(!doc.is_dirty());

        doc.apply_edit(0..0, b"hello", EditOrigin::Text, false)
            .unwrap();
        assert!(doc.is_dirty());
        assert_eq!(read_clamped(&doc.buffer, 0, 10).unwrap(), b"hello");

        doc.toggle_mode();
        doc.overwrite_byte(0, b'H').unwrap();
        assert_eq!(read_clamped(&doc.buffer, 0, 10).unwrap(), b"Hello");

        // Switch back to text and undo hex overwrite, then undo text insert.
        doc.toggle_mode();
        assert!(doc.undo());
        assert_eq!(read_clamped(&doc.buffer, 0, 10).unwrap(), b"hello");
        assert!(doc.is_dirty());

        assert!(doc.undo());
        assert_eq!(doc.len(), 0);
        assert!(!doc.is_dirty());

        assert!(doc.redo());
        assert_eq!(read_clamped(&doc.buffer, 0, 10).unwrap(), b"hello");
        assert!(doc.is_dirty());
    }

    // ---- 04-03: save wiring + recovery journal integration ----

    use crate::journal::{JournalRecord, RecoveryJournal, scan_journals};
    use crate::save::SaveMsg;
    use std::path::Path;
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::Duration;

    /// Attaches a journal rooted at a temp dir so tests never touch the real
    /// app-data recovery dir (production `ensure_journal` uses `recovery_dir()`).
    fn attach_test_journal(doc: &mut Doc, dir: &Path) {
        doc.journal_dir = Some(dir.to_path_buf());
        let (file_len, mtime) = doc
            .file_source
            .as_ref()
            .map(|s| {
                let id = s.identity();
                (id.len, id.modified)
            })
            .unwrap_or((0, None));
        doc.journal =
            Some(RecoveryJournal::open(dir, doc.path.as_deref(), file_len, mtime).unwrap());
    }

    /// Drains the running save until a terminal outcome arrives.
    fn finish_save(doc: &mut Doc) -> SaveOutcome {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let job = doc.save_job.as_ref().expect("save job running");
            let msg = match job.rx.recv_timeout(Duration::from_millis(200)) {
                Ok(msg) => msg,
                Err(RecvTimeoutError::Disconnected) => panic!("save worker disconnected"),
                // A single quiet 200 ms window is not a hang: keep waiting until the
                // deadline below, so a loaded CI runner cannot fail a working save.
                Err(RecvTimeoutError::Timeout) => {
                    assert!(Instant::now() < deadline, "save worker timed out");
                    continue;
                }
            };
            if let Some(outcome) = doc.handle_save_msg(msg, Box::new(|| {})) {
                return outcome;
            }
            assert!(Instant::now() < deadline, "save timed out");
        }
    }

    #[test]
    fn save_rewrites_file_rebases_and_marks_clean() {
        let dir = TempDir::new();
        let jdir = TempDir::new();
        let path = dir.file("s.txt", b"hello\r\nworld\r\n");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        attach_test_journal(&mut doc, jdir.path());

        doc.apply_edit(5..5, b" big", EditOrigin::Text, false)
            .unwrap();
        assert!(doc.is_dirty());

        doc.start_save(path.clone(), Box::new(|| {})).unwrap();
        assert_eq!(finish_save(&mut doc), SaveOutcome::Saved);

        // Post-save state: clean, undo preserved (D-03), file and source updated (D-01).
        assert!(!doc.is_dirty());
        assert!(doc.undo.can_undo(), "undo history must survive a save");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"hello big\r\nworld\r\n",
            "unedited bytes (CRLF) preserved bit-for-bit (SAVE-04)"
        );
        assert_eq!(doc.file_source.as_ref().unwrap().path(), path);
        let mut buf = [0u8; 5];
        doc.buffer.read_range(6, &mut buf).unwrap();
        assert_eq!(&buf, b"big\r\n", "re-based source reads the new content");

        // Clean save deleted the journal (D-10).
        assert!(doc.journal.is_none());
        assert!(scan_journals(jdir.path()).is_empty());

        // Undo still works after the save; undoing makes the doc dirty again, so a
        // fresh journal is created for the undone-into state.
        assert!(doc.undo());
        assert_eq!(
            read_clamped(&doc.buffer, 0, 14).unwrap(),
            b"hello\r\nworld\r\n"
        );
    }

    #[test]
    fn save_as_updates_path_and_name_leaves_original() {
        let dir = TempDir::new();
        let jdir = TempDir::new();
        let path = dir.file("a.txt", b"content\n");
        let dest = dir.path().join("b.txt");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        attach_test_journal(&mut doc, jdir.path());

        doc.apply_edit(0..0, b"X", EditOrigin::Text, false).unwrap();
        doc.start_save(dest.clone(), Box::new(|| {})).unwrap();
        assert_eq!(finish_save(&mut doc), SaveOutcome::Saved);

        assert_eq!(doc.path.as_deref(), Some(dest.as_path()));
        assert_eq!(doc.name, "b.txt");
        assert_eq!(std::fs::read(&dest).unwrap(), b"Xcontent\n");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"content\n",
            "Save As must not touch the original"
        );
    }

    #[test]
    fn hex_overwrite_saves_in_place_and_stays_clean() {
        let dir = TempDir::new();
        let jdir = TempDir::new();
        let path = dir.file("h.bin", b"abcdef");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        attach_test_journal(&mut doc, jdir.path());

        doc.overwrite_byte(2, b'Z').unwrap();
        doc.start_save(path.clone(), Box::new(|| {})).unwrap();
        assert_eq!(finish_save(&mut doc), SaveOutcome::Saved);

        // SAVE-02: same-length overwrite patched the file; doc is clean; undo kept.
        assert_eq!(std::fs::read(&path).unwrap(), b"abZdef");
        assert!(!doc.is_dirty());
        assert!(doc.undo.can_undo());
        assert!(scan_journals(jdir.path()).is_empty());
    }

    #[test]
    fn edits_append_to_journal_and_clean_save_removes_it() {
        let dir = TempDir::new();
        let jdir = TempDir::new();
        let path = dir.file("j.txt", b"orig");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        attach_test_journal(&mut doc, jdir.path());
        let jpath = doc.journal.as_ref().unwrap().path().to_path_buf();

        doc.apply_edit(0..0, b"X", EditOrigin::Text, false).unwrap();
        doc.apply_edit(4..4, b"Y", EditOrigin::Text, false).unwrap();
        doc.overwrite_byte(0, b'x').unwrap();

        let sessions = scan_journals(jdir.path());
        assert_eq!(sessions.len(), 1);
        assert_eq!(
            sessions[0].records,
            vec![
                JournalRecord {
                    offset: 0,
                    old_len: 0,
                    new_bytes: b"X".to_vec()
                },
                JournalRecord {
                    offset: 4,
                    old_len: 0,
                    new_bytes: b"Y".to_vec()
                },
                JournalRecord {
                    offset: 0,
                    old_len: 1,
                    new_bytes: b"x".to_vec()
                },
            ],
            "every edit is journaled immediately (D-10)"
        );

        doc.start_save(path, Box::new(|| {})).unwrap();
        assert_eq!(finish_save(&mut doc), SaveOutcome::Saved);
        assert!(doc.journal.is_none());
        assert!(!jpath.exists(), "clean save deletes the journal (D-10)");
    }

    #[test]
    fn undo_appends_inverse_records_never_resurrecting_undone_edits() {
        let dir = TempDir::new();
        let jdir = TempDir::new();
        let path = dir.file("u.txt", b"base");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        attach_test_journal(&mut doc, jdir.path());

        doc.apply_edit(0..0, b"A", EditOrigin::Text, false).unwrap();
        doc.apply_edit(1..1, b"B", EditOrigin::Text, false).unwrap();
        assert_eq!(scan_journals(jdir.path())[0].records.len(), 2);

        // Undo the second edit: the journal stays append-only and gains the
        // inverse record (replace the inserted byte with nothing); the undone
        // edit is neutralized on replay, never resurrected.
        assert!(doc.undo());
        let sessions = scan_journals(jdir.path());
        assert_eq!(sessions.len(), 1);
        assert_eq!(
            sessions[0].records,
            vec![
                JournalRecord {
                    offset: 0,
                    old_len: 0,
                    new_bytes: b"A".to_vec()
                },
                JournalRecord {
                    offset: 1,
                    old_len: 0,
                    new_bytes: b"B".to_vec()
                },
                JournalRecord {
                    offset: 1,
                    old_len: 1,
                    new_bytes: Vec::new()
                },
            ],
            "undo must append the inverse record, not rebuild the journal"
        );

        // Replay over the base file reproduces the post-undo buffer exactly.
        let jdir2 = TempDir::new();
        let opened2 = open_blocking(&path).unwrap();
        let mut doc2 = Doc::new(opened2, 2, Box::new(|| {}));
        attach_test_journal(&mut doc2, jdir2.path());
        assert_eq!(doc2.replay_journal(&sessions[0].records), 3);
        assert_eq!(
            read_clamped(&doc2.buffer, 0, doc2.len() as usize).unwrap(),
            b"Abase"
        );

        // Redo re-journals the edit (append-only keeps growing).
        assert!(doc.redo());
        assert_eq!(scan_journals(jdir.path())[0].records.len(), 4);

        // Undo both edits: the first keeps a journal with the inverse records,
        // the second reaches clean and removes the journal entirely.
        assert!(doc.undo());
        assert_eq!(scan_journals(jdir.path())[0].records.len(), 5);
        assert!(doc.undo());
        assert!(!doc.is_dirty());
        assert!(doc.journal.is_none());
        assert!(scan_journals(jdir.path()).is_empty());
    }

    #[test]
    fn undo_after_save_crash_recovers_post_undo_content() {
        // CR-1 regression: edit -> save -> undo -> crash -> replay. The saved
        // edit is baked into the on-disk baseline; the undo writes an inverse
        // record over that baseline, so recovery must reproduce the post-undo
        // buffer and never re-apply (double-record) the saved edit.
        let dir = TempDir::new();
        let jdir = TempDir::new();
        let path = dir.file("cr.txt", b"hello world");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        attach_test_journal(&mut doc, jdir.path());

        doc.apply_edit(5..5, b" big", EditOrigin::Text, false)
            .unwrap();
        doc.start_save(path.clone(), Box::new(|| {})).unwrap();
        assert_eq!(finish_save(&mut doc), SaveOutcome::Saved);
        assert!(doc.journal.is_none(), "clean save deletes the journal");

        // "I just saved, oh wait": undo the edit that is now on disk.
        assert!(doc.undo());
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            b"hello world"
        );

        // Crash: the fresh journal (inverse record over the saved baseline)
        // survives; recovery replays it into a freshly opened doc.
        let sessions = scan_journals(jdir.path());
        assert_eq!(sessions.len(), 1);
        let s = sessions.into_iter().next().unwrap();
        assert_eq!(
            s.records,
            vec![JournalRecord {
                offset: 5,
                old_len: 4,
                new_bytes: Vec::new()
            }],
            "the undo journals exactly the inverse of the saved edit"
        );

        let jdir2 = TempDir::new();
        let opened2 = open_blocking(&path).unwrap();
        let mut doc2 = Doc::new(opened2, 2, Box::new(|| {}));
        attach_test_journal(&mut doc2, jdir2.path());
        assert_eq!(doc2.replay_journal(&s.records), 1);
        assert_eq!(
            read_clamped(&doc2.buffer, 0, doc2.len() as usize).unwrap(),
            b"hello world",
            "recovered content must equal the post-undo buffer, not double-apply the saved edit"
        );
    }

    #[test]
    fn journal_survives_undo_stack_eviction() {
        // WR-3 regression: the undo stack is bounded, the journal is not. Edits
        // evicted from the stack must still appear in the journal, and an undo
        // after eviction must not drop them (no rebuild from the stack).
        let dir = TempDir::new();
        let jdir = TempDir::new();
        let path = dir.file("ev.txt", b"0123456789");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        attach_test_journal(&mut doc, jdir.path());
        // Bound the undo stack so the oldest edits get evicted.
        doc.undo = UndoStack::with_limits(doc.buffer.version(), 2, usize::MAX);

        for b in [b"0", b"1", b"2", b"3"] {
            doc.apply_edit(0..0, b, EditOrigin::Text, false).unwrap();
        }
        assert_eq!(doc.undo.undo_len(), 2, "precondition: two entries evicted");
        // All four edits are journaled even though the stack kept only two.
        assert_eq!(scan_journals(jdir.path())[0].records.len(), 4);

        // Undo appends the inverse; the evicted records must survive.
        assert!(doc.undo());
        let recs = scan_journals(jdir.path()).remove(0).records;
        assert_eq!(recs.len(), 5);
        assert_eq!(
            recs[0].new_bytes, b"0",
            "evicted oldest edit still journaled"
        );

        // Replay reproduces the post-undo buffer exactly.
        let jdir2 = TempDir::new();
        let opened2 = open_blocking(&path).unwrap();
        let mut doc2 = Doc::new(opened2, 2, Box::new(|| {}));
        attach_test_journal(&mut doc2, jdir2.path());
        assert_eq!(doc2.replay_journal(&recs), 5);
        assert_eq!(
            read_clamped(&doc2.buffer, 0, doc2.len() as usize).unwrap(),
            b"2100123456789"
        );
    }

    #[test]
    fn recovery_replays_journal_into_fresh_doc() {
        // Simulate a crash: a kept journal with two edits over a base file.
        let dir = TempDir::new();
        let jdir = TempDir::new();
        let base = dir.file("r.txt", b"line one\nline two\n");
        let meta = std::fs::metadata(&base).unwrap();
        {
            let mut j =
                RecoveryJournal::open(jdir.path(), Some(&base), meta.len(), meta.modified().ok())
                    .unwrap();
            assert!(j.record(0, 0, b"# ").unwrap());
            assert!(j.record(2, 8, b"ONE").unwrap());
            j.keep(); // crash: Drop never runs
        }

        // Startup discovery + replay into a freshly opened doc (D-11).
        let sessions = scan_journals(jdir.path());
        assert_eq!(sessions.len(), 1);
        let s = sessions.into_iter().next().unwrap();
        assert!(s.has_edits());
        // The app deletes the journal when recovery starts; do the same here.
        std::fs::remove_file(&s.journal_path).unwrap();

        let opened = open_blocking(&base).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        attach_test_journal(&mut doc, jdir.path());
        let applied = doc.replay_journal(&s.records);
        assert_eq!(applied, 2);
        assert!(doc.is_dirty(), "recovered edits stay unsaved");
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            b"# ONE\nline two\n"
        );
        // The recovered (still unsaved) edits are re-journalled, so a second crash
        // recovers them too.
        let re = scan_journals(jdir.path());
        assert_eq!(re.len(), 1);
        assert_eq!(re[0].records.len(), 2);
    }

    #[test]
    fn hostile_journal_offsets_are_rejected_without_mutating_the_document() {
        let dir = TempDir::new();
        let jdir = TempDir::new();
        let path = dir.file("hostile.txt", b"abc");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        attach_test_journal(&mut doc, jdir.path());
        let before = read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap();

        let out_of_range = [JournalRecord {
            offset: 2,
            old_len: 9,
            new_bytes: b"overwrite".to_vec(),
        }];
        let error = doc.replay_journal_checked(&out_of_range).unwrap_err();
        assert!(
            matches!(
                error,
                crate::journal::JournalReplayError::OutOfRange { record: 0, .. }
            ),
            "unexpected error: {error}"
        );
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            before
        );
        assert!(
            !doc.is_dirty(),
            "a rejected journal must not create an undo entry"
        );

        let overflow = [JournalRecord {
            offset: u64::MAX,
            old_len: 1,
            new_bytes: Vec::new(),
        }];
        assert!(matches!(
            doc.replay_journal_checked(&overflow).unwrap_err(),
            crate::journal::JournalReplayError::Overflow { .. }
        ));
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            before
        );
    }

    #[test]
    fn crash_recovery_boundary_replays_after_relaunch() {
        // Simulate process death at the recovery boundary: the journal survives the
        // Doc without running Drop, then a fresh Doc replays it over the base file.
        let dir = TempDir::new();
        let jdir = TempDir::new();
        let path = dir.file("crash.txt", b"base\n");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        attach_test_journal(&mut doc, jdir.path());
        doc.apply_edit(5..5, b" unsaved", EditOrigin::Text, false)
            .unwrap();
        let mut journal = doc.journal.take().expect("edit journaled");
        journal.keep();
        drop(journal);
        drop(doc);

        let sessions = scan_journals(jdir.path());
        assert_eq!(sessions.len(), 1, "crashed journal remains discoverable");
        let session = sessions.into_iter().next().unwrap();
        assert_eq!(session.file_len, 5);

        let opened = open_blocking(&path).unwrap();
        let mut relaunched = Doc::new(opened, 2, Box::new(|| {}));
        attach_test_journal(&mut relaunched, jdir.path());
        assert_eq!(
            relaunched.replay_journal_checked(&session.records).unwrap(),
            1
        );
        assert_eq!(
            read_clamped(&relaunched.buffer, 0, relaunched.len() as usize).unwrap(),
            b"base\n unsaved"
        );
        assert!(relaunched.is_dirty());
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"base\n",
            "base file untouched"
        );
    }

    #[test]
    fn save_msgs_from_stale_generations_are_ignored() {
        let dir = TempDir::new();
        let path = dir.file("g.txt", b"data");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        let jdir = TempDir::new();
        attach_test_journal(&mut doc, jdir.path());
        doc.apply_edit(0..0, b"x", EditOrigin::Text, false).unwrap();
        doc.start_save(path.clone(), Box::new(|| {})).unwrap();
        let job_gen = doc.save_job.as_ref().unwrap().generation;

        assert!(
            doc.handle_save_msg(
                SaveMsg::Progress {
                    generation: job_gen + 99,
                    done: 1,
                    total: 2
                },
                Box::new(|| {})
            )
            .is_none()
        );
        assert!(
            doc.handle_save_msg(
                SaveMsg::Done {
                    generation: job_gen + 99,
                    path: path.clone()
                },
                Box::new(|| {})
            )
            .is_none()
        );
        assert!(doc.save_in_progress());
        finish_save(&mut doc);
        assert!(!doc.save_in_progress());
    }

    #[test]
    fn a_failed_save_keeps_the_document_dirty_and_its_journal() {
        let dir = TempDir::new();
        let path = dir.file("keep.txt", b"hello\n");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        let jdir = TempDir::new();
        attach_test_journal(&mut doc, jdir.path());
        doc.apply_edit(0..0, b"x", EditOrigin::Text, false).unwrap();
        assert!(doc.is_dirty());

        // The folder does not exist, so the save fails before it writes anything.
        let missing = dir.path().join("no-such-dir").join("keep.txt");
        doc.start_save(missing, Box::new(|| {})).unwrap();
        match finish_save(&mut doc) {
            SaveOutcome::Failed(error) => {
                assert!(
                    !error.is_empty(),
                    "the failure reaches the UI with a message"
                )
            }
            other => panic!("a failed save must surface as Failed, got {other:?}"),
        }
        assert!(
            !doc.save_in_progress(),
            "the job finishes even when it failed"
        );
        assert!(doc.is_dirty(), "a failed save leaves the document unsaved");
        assert!(
            doc.journal.is_some(),
            "the recovery journal must survive a failed save"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"hello\n",
            "the original file is untouched"
        );
    }

    // ---- 05-01: streaming Convert & Save integration (ENC-02, ENC-03) ----

    #[test]
    fn start_convert_rewrites_encoding_and_updates_state() {
        let dir = TempDir::new();
        let path = dir.file("c.txt", b"hello\nworld\n");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        let jdir = TempDir::new();
        attach_test_journal(&mut doc, jdir.path());

        doc.start_convert(Encoding::Utf16Le, None, Box::new(|| {}))
            .unwrap();
        assert_eq!(finish_save(&mut doc), SaveOutcome::Saved);

        // The file on disk is now UTF-16LE with a BOM.
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..2], &[0xFF, 0xFE]);
        let (text, _e, err) = Encoding::Utf16Le.encoding_rs().decode(&bytes);
        assert!(!err);
        assert_eq!(text, "hello\nworld\n");

        // Doc state follows the new bytes.
        assert_eq!(doc.encoding, Encoding::Utf16Le);
        assert!(doc.has_bom);
        assert!(!doc.is_dirty());
        assert!(doc.journal.is_none());

        // The buffer reads the converted bytes through the re-based source.
        let mut buf = [0u8; 4];
        doc.buffer.read_range(2, &mut buf).unwrap();
        assert_eq!(buf, [b'h', 0, b'e', 0]);
    }

    #[test]
    fn start_convert_eol_lf_to_crlf() {
        let dir = TempDir::new();
        let path = dir.file("e.txt", b"a\nb\nc\n");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        let jdir = TempDir::new();
        attach_test_journal(&mut doc, jdir.path());

        doc.start_convert(Encoding::Utf8, Some(EolKind::Crlf), Box::new(|| {}))
            .unwrap();
        assert_eq!(finish_save(&mut doc), SaveOutcome::Saved);

        assert_eq!(std::fs::read(&path).unwrap(), b"a\r\nb\r\nc\r\n");
        assert_eq!(doc.eol, EolKind::Crlf);
        assert_eq!(doc.encoding, Encoding::Utf8);
    }

    #[test]
    fn start_convert_rejects_identity_and_pathless() {
        let dir = TempDir::new();
        let path = dir.file("i.txt", b"data\n");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));

        // Same codec, no EOL change, same BOM state -> nothing to convert.
        let err = doc
            .start_convert(Encoding::Utf8, None, Box::new(|| {}))
            .unwrap_err();
        assert_eq!(err, "nothing to convert");
        assert!(doc.save_job.is_none());

        // A pathless "Untitled" doc has no file to convert.
        let mut empty = Doc::new_empty(1);
        empty.journal_broken = true;
        let err = empty
            .start_convert(Encoding::Utf16Le, None, Box::new(|| {}))
            .unwrap_err();
        assert!(err.contains("no file"), "got: {err}");
    }

    // ---- 05-01 Task 8: codec-aware input encoding and EOL (ENC-04) ----

    #[test]
    fn encode_input_utf8_is_byte_identical() {
        let mut doc = Doc::new_empty(1);
        doc.encoding = Encoding::Utf8;
        assert_eq!(doc.encode_input("hello 日"), "hello 日".as_bytes());
    }

    #[test]
    fn encode_input_utf16_le_routes_through_active_codec() {
        // encode_input must delegate to the doc's active codec rather than taking the
        // UTF-8 fast path. encoding_rs has no UTF-16 encoder, so the codec writes
        // code units directly.
        let mut doc = Doc::new_empty(1);
        doc.encoding = Encoding::Utf16Le;
        let sample = "日本語 abc";
        let encoded = doc.encode_input(sample);
        let expected = vec![
            0xE5, 0x65, 0x2C, 0x67, 0x9E, 0x8A, 0x20, 0x00, 0x61, 0x00, 0x62, 0x00, 0x63, 0x00,
        ];
        assert_eq!(encoded, expected);
    }

    #[test]
    fn eol_bytes_for_respects_encoding_width() {
        let mut doc = Doc::new_empty(1);

        // UTF-8 / 8-bit: single-byte EOLs from eol_bytes().
        doc.encoding = Encoding::Utf8;
        doc.eol = EolKind::Lf;
        assert_eq!(doc.eol_bytes_for().as_ref(), b"\n");
        doc.eol = EolKind::Crlf;
        assert_eq!(doc.eol_bytes_for().as_ref(), b"\r\n");

        // UTF-16LE: two-byte code units.
        doc.encoding = Encoding::Utf16Le;
        doc.eol = EolKind::Lf;
        assert_eq!(doc.eol_bytes_for().as_ref(), b"\x0a\x00");
        doc.eol = EolKind::Cr;
        assert_eq!(doc.eol_bytes_for().as_ref(), b"\x0d\x00");
        doc.eol = EolKind::Crlf;
        assert_eq!(doc.eol_bytes_for().as_ref(), b"\x0d\x00\x0a\x00");

        // UTF-16BE: two-byte code units, big-endian order.
        doc.encoding = Encoding::Utf16Be;
        doc.eol = EolKind::Lf;
        assert_eq!(doc.eol_bytes_for().as_ref(), b"\x00\x0a");
        doc.eol = EolKind::Crlf;
        assert_eq!(doc.eol_bytes_for().as_ref(), b"\x00\x0d\x00\x0a");
    }

    // ---- 05-03: external change tracking (SAVE-06, SAVE-07) ----

    /// Appends `bytes` to `path` as an external writer would.
    fn append_external(path: &std::path::Path, bytes: &[u8]) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        f.write_all(bytes).unwrap();
    }

    #[test]
    fn poll_change_tracks_change_adopt_and_unchanged() {
        let dir = TempDir::new();
        let path = dir.file("fc.txt", b"hello\n");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        doc.journal_broken = true;
        let t = Instant::now() + Duration::from_secs(10);

        // First poll: the identity matches -> Unchanged.
        assert_eq!(doc.poll_change(t), PollResult::Unchanged);
        // Throttled: an immediate second poll is a no-op.
        assert_eq!(doc.poll_change(t + Duration::from_secs(1)), PollResult::NA);

        // An external rewrite (new content, new length) is detected.
        std::fs::write(&path, b"HELLO world\n").unwrap();
        let t2 = t + Duration::from_secs(10);
        assert_eq!(doc.poll_change(t2), PollResult::Changed);
        let detected = doc.external_change.expect("external change detected");
        assert_eq!(detected.len, 12);

        // A dirty edit survives the adopt at its recorded offset ...
        doc.apply_edit(0..0, b"X", EditOrigin::Text, false).unwrap();
        assert!(doc.is_dirty());
        doc.adopt_external(Box::new(|| {})).unwrap();
        assert!(doc.is_dirty(), "unsaved edits survive Keep editing");
        // The piece layout is untouched: the add edit stays at offset 0 and the
        // unedited original region now reads the NEW file's bytes at the same
        // offsets ("HELLO " = the first 6 bytes of the new content).
        assert_eq!(read_clamped(&doc.buffer, 0, 8).unwrap(), b"XHELLO ");
        assert_eq!(doc.len(), 7);
        // ... and the doc is quiet again.
        assert_eq!(
            doc.poll_change(t2 + Duration::from_secs(10)),
            PollResult::Unchanged
        );
        assert!(doc.external_change.is_none());
        assert_eq!(
            doc.accepted_identity,
            Some(doc.file_source.as_ref().unwrap().identity()),
            "the adopted identity becomes the accepted one"
        );
    }

    #[test]
    fn adopt_external_keeps_a_clean_doc_clean() {
        let dir = TempDir::new();
        let path = dir.file("clean.txt", b"hello\n");
        // Backdate the file before opening it: the rewrite below keeps the length, so change
        // detection rests on `modified`, and a same-tick write on a coarse-timestamp filesystem
        // would otherwise be invisible and make this test flaky.
        let aged = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        aged.set_modified(std::time::SystemTime::now() - Duration::from_secs(5))
            .unwrap();
        drop(aged);

        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        doc.journal_broken = true;
        let t = Instant::now() + Duration::from_secs(10);

        // Same-length in-place modification.
        std::fs::write(&path, b"HELLO\n").unwrap();
        assert_eq!(doc.poll_change(t), PollResult::Changed);
        doc.adopt_external(Box::new(|| {})).unwrap();
        assert!(!doc.is_dirty(), "a clean doc that adopted stays clean");
        assert_eq!(read_clamped(&doc.buffer, 0, 6).unwrap(), b"HELLO\n");
    }

    #[test]
    fn poll_change_gone_then_recreated() {
        let dir = TempDir::new();
        let path = dir.file("gone.txt", b"hello\n");
        // The recreated content below keeps the length, so detection rests on `modified`:
        // backdate the original so a same-tick recreation is still a visible change.
        let aged = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        aged.set_modified(std::time::SystemTime::now() - Duration::from_secs(5))
            .unwrap();
        drop(aged);

        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        doc.journal_broken = true;
        let t = Instant::now() + Duration::from_secs(10);

        // Deletion: path_gone latches, no panic, and the open handle keeps reads
        // valid (Windows/Unix keep unlinked-but-open files readable) (SAVE-07).
        std::fs::remove_file(&path).unwrap();
        assert_eq!(doc.poll_change(t), PollResult::Gone);
        assert!(doc.path_gone);
        assert!(doc.external_change.is_none());
        assert_eq!(read_clamped(&doc.buffer, 0, 5).unwrap(), b"hello");

        // Recreation: path_gone clears and the (different) content re-arms detection.
        std::fs::write(&path, b"fresh\n").unwrap();
        let res = doc.poll_change(t + Duration::from_secs(10));
        assert!(!doc.path_gone);
        assert_eq!(res, PollResult::Changed);
        assert_eq!(doc.external_change.expect("change detected").len, 6);
    }

    #[test]
    fn poll_change_noops_for_untitled_and_during_save() {
        let mut untitled = Doc::new_empty(1);
        untitled.journal_broken = true;
        let t = Instant::now() + Duration::from_secs(10);
        assert_eq!(
            untitled.poll_change(t),
            PollResult::NA,
            "untitled docs are never polled"
        );

        let dir = TempDir::new();
        let path = dir.file("sv.txt", b"data");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        doc.journal_broken = true;
        doc.apply_edit(0..0, b"x", EditOrigin::Text, false).unwrap();
        doc.start_save(path.clone(), Box::new(|| {})).unwrap();
        assert_eq!(
            doc.poll_change(t),
            PollResult::NA,
            "no probe while a save is in flight"
        );
        doc.cancel_save();
    }

    #[test]
    fn ignore_external_suppresses_same_change_but_not_new_ones() {
        let dir = TempDir::new();
        let path = dir.file("ig.txt", b"one\n");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        doc.journal_broken = true;
        let t = Instant::now() + Duration::from_secs(10);

        append_external(&path, b"two\n");
        assert_eq!(doc.poll_change(t), PollResult::Changed);
        doc.ignore_external();
        assert!(doc.external_change.is_none());
        // The SAME identity polled again stays suppressed (no re-banner) ...
        assert_eq!(
            doc.poll_change(t + Duration::from_secs(10)),
            PollResult::Unchanged
        );
        // ... but a FURTHER change re-triggers the banner.
        append_external(&path, b"three\n");
        assert_eq!(
            doc.poll_change(t + Duration::from_secs(20)),
            PollResult::Changed
        );
    }

    #[test]
    fn adopt_external_errors_without_a_change() {
        let dir = TempDir::new();
        let path = dir.file("na.txt", b"x");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        doc.journal_broken = true;
        assert!(doc.adopt_external(Box::new(|| {})).is_err());
    }

    // ---- 06-02: Replace All transaction and lifecycle ----

    fn replace_plan(spans: Vec<(Range<u64>, &[u8])>) -> ReplacePlan {
        ReplacePlan {
            total_matches: spans.len() as u64,
            spans: spans
                .into_iter()
                .map(|(range, bytes)| ReplaceSpan {
                    range,
                    bytes: bytes.to_vec(),
                })
                .collect(),
            scanned: 0,
        }
    }

    fn seeded_doc(bytes: &[u8]) -> Doc {
        let mut doc = Doc::new_empty(1);
        doc.journal_broken = true;
        doc.apply_edit(0..0, bytes, EditOrigin::Text, false)
            .unwrap();
        doc.undo.clear(doc.buffer.version());
        doc
    }

    #[test]
    fn replace_plan_is_one_undo_transaction_and_redo_reapplies() {
        let mut doc = seeded_doc(b"aXbXc");
        let start_version = doc.buffer.version();
        let plan = replace_plan(vec![(1..2, b"Y"), (3..4, b"Y")]);

        let summary = doc.apply_replace_plan(plan).unwrap();
        assert_eq!(summary.count, 2);
        assert_eq!(summary.first_offset, Some(1));
        assert_eq!(summary.byte_delta, 0);
        assert_eq!(read_clamped(&doc.buffer, 0, 5).unwrap(), b"aYbYc");
        assert!(doc.is_dirty());
        assert_eq!(doc.undo.undo_len(), 1, "Replace All occupies one undo slot");

        assert!(doc.undo());
        assert_eq!(read_clamped(&doc.buffer, 0, 5).unwrap(), b"aXbXc");
        assert!(!doc.is_dirty(), "one undo returns to the clean baseline");
        assert_eq!(doc.undo.redo_len(), 1);

        assert!(doc.redo());
        assert_eq!(read_clamped(&doc.buffer, 0, 5).unwrap(), b"aYbYc");
        assert!(doc.is_dirty());
        assert_ne!(doc.buffer.version(), start_version);
    }

    #[test]
    fn replace_plan_changing_lengths_keeps_offsets_and_index_correct() {
        let mut doc = seeded_doc(b"foo\nbar\n");
        let plan = replace_plan(vec![(0..3, b"longer\nline")]);
        let summary = doc.apply_replace_plan(plan).unwrap();
        assert_eq!(summary.byte_delta, 8);
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            b"longer\nline\nbar\n"
        );
        assert_eq!(doc.index.line_of(&doc.buffer, doc.len() - 1).unwrap().0, 2);

        // Two spans with a length-changing earlier replacement: applying the
        // later span first keeps its original offset valid.
        let mut doc = seeded_doc(b"foo foo");
        let plan = replace_plan(vec![(0..3, b"much-longer"), (4..7, b"x")]);
        let summary = doc.apply_replace_plan(plan).unwrap();
        assert_eq!(summary.count, 2);
        assert_eq!(summary.byte_delta, 6);
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            b"much-longer x"
        );
        assert!(doc.undo());
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            b"foo foo"
        );
        assert!(doc.redo());
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            b"much-longer x"
        );
    }

    #[test]
    fn replace_current_returns_delta_and_uses_one_undo_entry() {
        let mut doc = Doc::new_empty(1);
        doc.journal_broken = true;
        assert_eq!(doc.replace_current(0..0, b"ab").unwrap(), 2);
        assert_eq!(doc.replace_current(0..1, b"XYZ").unwrap(), 2);
        assert_eq!(read_clamped(&doc.buffer, 0, 4).unwrap(), b"XYZb");
        assert_eq!(doc.undo.undo_len(), 2);
        assert!(doc.undo());
        assert_eq!(read_clamped(&doc.buffer, 0, 4).unwrap(), b"ab");
    }

    #[test]
    fn replace_plan_journals_each_span_and_replays_after_crash() {
        let dir = TempDir::new();
        let jdir = TempDir::new();
        let path = dir.file("rr.txt", b"foo foo");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        attach_test_journal(&mut doc, jdir.path());

        let plan = replace_plan(vec![(0..3, b"bar"), (4..7, b"bar")]);
        doc.apply_replace_plan(plan).unwrap();
        let records = {
            let mut journal = doc.journal.take().unwrap();
            journal.keep();
            drop(journal);
            let sessions = scan_journals(jdir.path());
            assert_eq!(sessions.len(), 1);
            sessions[0].records.clone()
        };
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].offset, 4, "spans are journaled high-to-low");
        assert_eq!(records[1].offset, 0);

        let jdir2 = TempDir::new();
        let opened2 = open_blocking(&path).unwrap();
        let mut recovered = Doc::new(opened2, 2, Box::new(|| {}));
        attach_test_journal(&mut recovered, jdir2.path());
        assert_eq!(recovered.replay_journal(&records), 2);
        assert_eq!(
            read_clamped(&recovered.buffer, 0, recovered.len() as usize).unwrap(),
            b"bar bar"
        );
    }

    #[test]
    fn replace_all_worker_applies_done_and_cancel_is_byte_identical() {
        let dir = TempDir::new();
        let path = dir.file("live.txt", b"foo foo");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        doc.journal_broken = true;
        let query = CompiledQuery::new(
            "foo",
            crate::search::SearchOptions {
                case_sensitive: true,
                whole_word: false,
                regex: false,
            },
        )
        .unwrap();
        doc.start_replace_all(query, "bar".to_owned(), Box::new(|| {}))
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let msg = {
                let job = doc.replace_job.as_ref().expect("replace job");
                job.rx.recv_timeout(Duration::from_millis(100))
            };
            match msg {
                Ok(ReplaceMsg::Progress { .. }) => {}
                Ok(ReplaceMsg::Done { plan, .. }) => {
                    let summary = doc
                        .handle_replace_msg(ReplaceMsg::Done {
                            generation: doc.replace_job.as_ref().unwrap().generation,
                            plan,
                        })
                        .unwrap()
                        .unwrap();
                    assert_eq!(summary.count, 2);
                    break;
                }
                Ok(other) => panic!("unexpected replace message: {other:?}"),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => panic!("replace worker disconnected"),
            }
            assert!(Instant::now() < deadline, "replace worker timed out");
        }
        assert_eq!(read_clamped(&doc.buffer, 0, 7).unwrap(), b"bar bar");
        assert_eq!(doc.undo.undo_len(), 1);
        assert!(doc.undo());
        assert_eq!(read_clamped(&doc.buffer, 0, 7).unwrap(), b"foo foo");

        // Cancelled before commit changes no bytes.
        doc.start_replace_all(
            CompiledQuery::new(
                "foo",
                crate::search::SearchOptions {
                    case_sensitive: true,
                    whole_word: false,
                    regex: false,
                },
            )
            .unwrap(),
            "nope".to_owned(),
            Box::new(|| {}),
        )
        .unwrap();
        let generation = doc.replace_job.as_ref().unwrap().generation;
        doc.cancel_replace_all();
        assert!(
            doc.handle_replace_msg(ReplaceMsg::Cancelled { generation })
                .is_none()
        );
        assert_eq!(read_clamped(&doc.buffer, 0, 7).unwrap(), b"foo foo");
        assert!(doc.replace_saving_label.is_none());
        assert!(doc.replace_progress.is_none());
    }

    #[test]
    fn replace_done_is_refused_after_read_only_turns_on() {
        let mut doc = seeded_doc(b"foo foo");
        let query = CompiledQuery::new(
            "foo",
            crate::search::SearchOptions {
                case_sensitive: true,
                whole_word: false,
                regex: false,
            },
        )
        .unwrap();
        doc.start_replace_all(query, "bar".to_owned(), Box::new(|| {}))
            .unwrap();
        let generation = doc.replace_job.as_ref().unwrap().generation;
        doc.read_only = true;

        let result = doc.handle_replace_msg(ReplaceMsg::Done {
            generation,
            plan: Stamped::new(
                doc.encoding,
                replace_plan(vec![(0..3, b"bar"), (4..7, b"bar")]),
            ),
        });

        assert!(matches!(result, Some(Err(ref message)) if message.contains("Read-only")));
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            b"foo foo",
            "a plan that finishes after the toggle must not land"
        );
        assert!(!doc.replace_running());
        assert!(doc.replace_saving_label.is_none());
    }

    #[test]
    fn replace_done_is_refused_after_document_changed() {
        let mut doc = seeded_doc(b"foo foo");
        let query = CompiledQuery::new(
            "foo",
            crate::search::SearchOptions {
                case_sensitive: true,
                whole_word: false,
                regex: false,
            },
        )
        .unwrap();
        doc.start_replace_all(query, "bar".to_owned(), Box::new(|| {}))
            .unwrap();
        let generation = doc.replace_job.as_ref().unwrap().generation;
        doc.apply_edit(0..0, b"changed ", EditOrigin::Text, false)
            .unwrap();
        let before = read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap();
        let result = doc.handle_replace_msg(ReplaceMsg::Done {
            generation,
            plan: Stamped::new(doc.encoding, replace_plan(vec![(0..3, b"bar")])),
        });
        assert!(matches!(result, Some(Err(ref message)) if message.contains("changed")));
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            before
        );
        assert!(!doc.replace_running());
    }

    #[test]
    fn replace_progress_updates_tuple_and_tail_is_disabled() {
        let mut doc = seeded_doc(b"foo");
        doc.tail = true;
        let query = CompiledQuery::new(
            "foo",
            crate::search::SearchOptions {
                case_sensitive: true,
                whole_word: false,
                regex: false,
            },
        )
        .unwrap();
        assert!(
            doc.start_replace_all(query, "bar".to_owned(), Box::new(|| {}))
                .unwrap_err()
                .contains("tail")
        );

        doc.tail = false;
        let query = CompiledQuery::new(
            "foo",
            crate::search::SearchOptions {
                case_sensitive: true,
                whole_word: false,
                regex: false,
            },
        )
        .unwrap();
        doc.start_replace_all(query, "bar".to_owned(), Box::new(|| {}))
            .unwrap();
        let generation = doc.replace_job.as_ref().unwrap().generation;
        assert!(
            doc.handle_replace_msg(ReplaceMsg::Progress {
                generation,
                scanned: 1,
                total: 2,
                matches: 1,
            })
            .is_none()
        );
        assert_eq!(doc.replace_progress, Some((1, 2, 1)));
        assert_eq!(doc.replace_saving_label.as_deref(), Some("Replacing 50%"));
    }

    #[test]
    fn replace_plan_counts_three_and_accepts_unordered_spans() {
        let mut doc = seeded_doc(b"foo foo foo");
        let plan = replace_plan(vec![(8..11, b"bar"), (0..3, b"bar"), (4..7, b"bar")]);
        let summary = doc.apply_replace_plan(plan).unwrap();
        assert_eq!(summary.count, 3);
        assert_eq!(summary.first_offset, Some(0));
        assert_eq!(summary.byte_delta, 0);
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            b"bar bar bar"
        );
        assert!(doc.undo());
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            b"foo foo foo"
        );
    }

    #[test]
    fn cancelled_done_does_not_apply_a_plan() {
        let mut doc = seeded_doc(b"foo");
        let query = CompiledQuery::new(
            "foo",
            crate::search::SearchOptions {
                case_sensitive: true,
                whole_word: false,
                regex: false,
            },
        )
        .unwrap();
        doc.start_replace_all(query, "bar".to_owned(), Box::new(|| {}))
            .unwrap();
        let generation = doc.replace_job.as_ref().unwrap().generation;
        doc.cancel_replace_all();
        let result = doc.handle_replace_msg(ReplaceMsg::Done {
            generation,
            plan: Stamped::new(doc.encoding, replace_plan(vec![(0..3, b"bar")])),
        });
        assert!(result.is_none());
        assert_eq!(read_clamped(&doc.buffer, 0, 3).unwrap(), b"foo");
        assert!(!doc.replace_running());
    }

    #[test]
    fn group_undo_after_length_changes_journals_inverses_and_replays() {
        let dir = TempDir::new();
        let jdir = TempDir::new();
        let path = dir.file("grp.txt", b"foo foo");
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        attach_test_journal(&mut doc, jdir.path());

        // Leave the document dirty before Replace All so undoing the group does
        // not return to the clean baseline (and must retain inverse records).
        doc.apply_edit(doc.len()..doc.len(), b"!", EditOrigin::Text, false)
            .unwrap();
        let plan = replace_plan(vec![(0..3, b"longer"), (4..7, b"x")]);
        doc.apply_replace_plan(plan).unwrap();
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            b"longer x!"
        );
        assert!(doc.undo());
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            b"foo foo!"
        );
        assert!(doc.is_dirty());

        let records = scan_journals(jdir.path())[0].records.clone();
        assert_eq!(records.len(), 5, "append, two spans, two inverses");
        let jdir2 = TempDir::new();
        let opened2 = open_blocking(&path).unwrap();
        let mut recovered = Doc::new(opened2, 2, Box::new(|| {}));
        attach_test_journal(&mut recovered, jdir2.path());
        assert_eq!(recovered.replay_journal(&records), 5);
        assert_eq!(
            read_clamped(&recovered.buffer, 0, recovered.len() as usize).unwrap(),
            b"foo foo!"
        );
    }

    struct FailAfter {
        data: Vec<u8>,
        reads: std::sync::atomic::AtomicU64,
        fail_after: u64,
    }

    impl TextSource for FailAfter {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }

        fn version(&self) -> u64 {
            0
        }

        fn read_range(&self, start: u64, buf: &mut [u8]) -> Result<(), SourceError> {
            let n = self
                .reads
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n >= self.fail_after {
                return Err(SourceError::Changed);
            }
            let end = start + buf.len() as u64;
            if end > self.len() {
                return Err(SourceError::Changed);
            }
            buf.copy_from_slice(&self.data[start as usize..end as usize]);
            Ok(())
        }
    }

    #[test]
    fn replace_preflight_prevents_partial_application_on_read_failure() {
        let mut doc = Doc::new_empty(1);
        doc.journal_broken = true;
        let source = std::sync::Arc::new(FailAfter {
            data: b"foo foo".to_vec(),
            reads: std::sync::atomic::AtomicU64::new(0),
            fail_after: 1,
        });
        doc.buffer = PieceTable::from_source(source);
        doc.undo.clear(doc.buffer.version());
        let version = doc.buffer.version();
        let plan = replace_plan(vec![(0..3, b"bar"), (4..7, b"bar")]);
        assert!(doc.apply_replace_plan(plan).is_err());
        assert_eq!(doc.buffer.version(), version);
        assert_eq!(doc.undo.undo_len(), 0);
    }

    #[test]
    fn zero_width_replace_all_applies_and_undoes() {
        let mut doc = seeded_doc(b"foo\nbar");
        let query = CompiledQuery::new(
            "(?m)^",
            crate::search::SearchOptions {
                case_sensitive: true,
                whole_word: false,
                regex: true,
            },
        )
        .unwrap();
        let plan = crate::replace::build_replace_plan(
            &doc.buffer,
            Encoding::Utf8,
            false,
            &query,
            "> ",
            ScanConfig::default(),
            &std::sync::atomic::AtomicBool::new(false),
            &mut |_, _, _| {},
        )
        .unwrap();
        assert_eq!(plan.spans.len(), 2);
        assert_eq!(plan.spans[0].range, 0..0);
        assert_eq!(plan.spans[1].range, 4..4);
        doc.apply_replace_plan(plan).unwrap();
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            b"> foo\n> bar"
        );
        assert!(doc.undo());
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            b"foo\nbar"
        );
    }

    #[test]
    fn utf16_replace_all_keeps_document_bytes_and_undoes() {
        let mut doc = Doc::new_empty(1);
        doc.journal_broken = true;
        doc.encoding = Encoding::Utf16Le;
        let seed = Encoding::Utf16Le.encode_text("foo 日本");
        doc.apply_edit(0..0, &seed, EditOrigin::Text, false)
            .unwrap();
        doc.undo.clear(doc.buffer.version());
        let query = CompiledQuery::new(
            "foo",
            crate::search::SearchOptions {
                case_sensitive: true,
                whole_word: false,
                regex: false,
            },
        )
        .unwrap();
        let plan = crate::replace::build_replace_plan(
            &doc.buffer,
            Encoding::Utf16Le,
            false,
            &query,
            "日本",
            ScanConfig::default(),
            &std::sync::atomic::AtomicBool::new(false),
            &mut |_, _, _| {},
        )
        .unwrap();
        assert_eq!(plan.spans.len(), 1);
        doc.apply_replace_plan(plan).unwrap();
        let expected = [0xE5, 0x65, 0x2C, 0x67, 0x20, 0x00, 0xE5, 0x65, 0x2C, 0x67];
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            expected
        );
        assert!(doc.undo());
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            seed
        );
    }

    #[test]
    fn tail_toggled_while_running_discards_done() {
        let mut doc = seeded_doc(b"foo");
        let query = CompiledQuery::new(
            "foo",
            crate::search::SearchOptions {
                case_sensitive: true,
                whole_word: false,
                regex: false,
            },
        )
        .unwrap();
        doc.start_replace_all(query, "bar".to_owned(), Box::new(|| {}))
            .unwrap();
        let generation = doc.replace_job.as_ref().unwrap().generation;
        doc.tail = true;
        let result = doc.handle_replace_msg(ReplaceMsg::Done {
            generation,
            plan: Stamped::new(doc.encoding, replace_plan(vec![(0..3, b"bar")])),
        });
        assert!(matches!(result, Some(Err(ref message)) if message.contains("tail")));
        assert_eq!(read_clamped(&doc.buffer, 0, 3).unwrap(), b"foo");
        assert!(!doc.replace_running());
    }

    #[test]
    fn three_length_changing_spans_undo_and_redo_in_offset_order() {
        let mut doc = seeded_doc(b"aXbXcXd");
        let plan = replace_plan(vec![(5..6, b""), (1..2, b"LONG"), (3..4, b"Y")]);
        let summary = doc.apply_replace_plan(plan).unwrap();
        assert_eq!(summary.count, 3);
        assert_eq!(summary.byte_delta, 2);
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            b"aLONGbYcd"
        );
        assert!(doc.undo());
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            b"aXbXcXd"
        );
        assert!(doc.redo());
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            b"aLONGbYcd"
        );
    }

    #[test]
    fn zero_width_insert_combines_with_length_changing_spans() {
        let mut doc = seeded_doc(b"foo bar");
        let plan = replace_plan(vec![(0..0, b">> "), (0..3, b"LONG"), (4..7, b"X")]);
        doc.apply_replace_plan(plan).unwrap();
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            b">> LONG X"
        );
        assert!(doc.undo());
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            b"foo bar"
        );
        assert!(doc.redo());
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            b">> LONG X"
        );
    }

    #[test]
    fn reinterpret_preserves_bytes_disk_and_undo() {
        let dir = TempDir::new();
        let path = dir.file("legacy.txt", "caf\u{e9}\n".as_bytes());
        let disk_before = std::fs::read(&path).unwrap();
        let opened = open_blocking(&path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        doc.apply_edit(0..0, b"# ", EditOrigin::Text, false)
            .unwrap();
        let edited = read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap();
        let undo_len = doc.undo.undo_len();
        doc.convert_offer = Some("Convert & Save as UTF-16 LE".to_owned());
        doc.convert_target = Some((Encoding::Utf16Le, None));

        doc.reinterpret(Encoding::Utf16Le).unwrap();
        assert!(doc.convert_offer.is_none());
        assert!(doc.convert_target.is_none());
        assert_eq!(doc.encoding, Encoding::Utf16Le);
        assert_eq!(doc.encoding_source, EncodingSource::Manual);
        assert!(!doc.has_bom);
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            edited,
            "reinterpretation must not rewrite the buffer"
        );
        assert_eq!(std::fs::read(&path).unwrap(), disk_before);
        assert_eq!(doc.undo.undo_len(), undo_len, "undo history preserved");

        assert!(doc.undo());
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            disk_before
        );
    }

    #[test]
    fn reinterpret_recomputes_bom_for_new_codec() {
        let dir = TempDir::new();
        let utf8_bom = dir.file("u8bom.txt", b"\xEF\xBB\xBFhello\n");
        let mut a = Doc::new(open_blocking(&utf8_bom).unwrap(), 1, Box::new(|| {}));
        a.reinterpret(Encoding::Utf16Le).unwrap();
        assert!(!a.has_bom, "UTF-8 BOM is not a UTF-16LE BOM");

        let mut le = vec![0xFF, 0xFE];
        le.extend_from_slice(
            &"hello\n"
                .encode_utf16()
                .flat_map(|u| u.to_le_bytes())
                .collect::<Vec<_>>(),
        );
        let utf16_bom = dir.file("le.txt", &le);
        let mut b = Doc::new(open_blocking(&utf16_bom).unwrap(), 1, Box::new(|| {}));
        b.reinterpret(Encoding::Utf8).unwrap();
        assert!(!b.has_bom, "UTF-16LE BOM is not a UTF-8 BOM");
    }

    /// Text painted by the table preview for the current model, taken from a headless
    /// render of the real widget.
    fn painted_table_texts(doc: &Doc) -> Vec<String> {
        fn collect(shape: &eframe::egui::Shape, out: &mut Vec<String>) {
            match shape {
                eframe::egui::Shape::Text(text) => out.push(text.galley.text().to_owned()),
                eframe::egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        collect(shape, out);
                    }
                }
                _ => {}
            }
        }
        let ctx = eframe::egui::Context::default();
        let input = eframe::egui::RawInput {
            screen_rect: Some(eframe::egui::Rect::from_min_size(
                eframe::egui::Pos2::ZERO,
                eframe::egui::vec2(900.0, 700.0),
            )),
            ..Default::default()
        };
        let mut texts = Vec::new();
        for _ in 0..2 {
            let mut frame = ctx.run_ui(input.clone(), |ui| {
                let table = doc.table().expect("table model");
                table::show(ui, table, 44, TableKind::Csv);
            });
            frame.textures_delta.clear();
            texts.clear();
            for clipped in &frame.shapes {
                collect(&clipped.shape, &mut texts);
            }
        }
        texts
    }

    #[test]
    fn a_reinterpret_rebuilds_the_csv_table_header_and_rows() {
        let dir = TempDir::new();
        let mut bytes = vec![0xFF, 0xFE];
        for unit in "id,prénom,漢字\r\n1,é,上\r\n2,ü,下\r\n".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let path = dir.file("data.csv", &bytes);
        let mut doc = Doc::new(open_blocking(&path).unwrap(), 1, Box::new(|| {}));
        assert_eq!(doc.encoding, Encoding::Utf16Le);
        assert!(doc.showing_table(), "a CSV opens in the table preview");
        doc.ensure_table(Box::new(|| {})).unwrap();
        assert_eq!(doc.table().unwrap().headers, ["id", "prénom", "漢字"]);
        assert_eq!(doc.table().unwrap().rows[0], ["1", "é", "上"]);
        let utf16_texts = painted_table_texts(&doc);
        assert!(
            utf16_texts.iter().any(|text| text == "prénom"),
            "UTF-16 header must be painted: {utf16_texts:?}"
        );

        // Re-interpret the same bytes as UTF-8: the header row and every data row
        // decode to something else, and the painted grid must follow them.
        doc.reinterpret(Encoding::Utf8).unwrap();
        doc.ensure_table(Box::new(|| {})).unwrap();
        assert_ne!(doc.table().unwrap().headers, ["id", "prénom", "漢字"]);
        assert_ne!(doc.table().unwrap().rows[0], ["1", "é", "上"]);
        let utf8_texts = painted_table_texts(&doc);
        assert!(
            !utf8_texts.iter().any(|text| text == "prénom"),
            "the old header must not stay painted: {utf8_texts:?}"
        );

        // Back to UTF-16 LE: header and data rows must both come back.
        doc.reinterpret(Encoding::Utf16Le).unwrap();
        doc.ensure_table(Box::new(|| {})).unwrap();
        assert_eq!(doc.table().unwrap().headers, ["id", "prénom", "漢字"]);
        assert_eq!(doc.table().unwrap().rows[0], ["1", "é", "上"]);
        assert_eq!(doc.table().unwrap().rows[1], ["2", "ü", "下"]);
        let back_texts = painted_table_texts(&doc);
        assert!(
            back_texts.iter().any(|text| text == "prénom")
                && back_texts.iter().any(|text| text == "上"),
            "header and data rows must both re-decode: {back_texts:?}"
        );
    }

    /// Text painted by the text view for the whole document, from a headless render.
    /// Paints two frames so a cache left by the first frame also shows up.
    fn painted_text_rows(doc: &mut Doc) -> Vec<String> {
        let ctx = eframe::egui::Context::default();
        let mut texts = Vec::new();
        for _ in 0..2 {
            texts = one_text_frame(&ctx, doc);
        }
        texts
    }

    /// Text painted by one frame of the text view, from a headless render. Reuse
    /// `ctx` to paint real consecutive frames.
    fn one_text_frame(ctx: &eframe::egui::Context, doc: &mut Doc) -> Vec<String> {
        fn collect(shape: &eframe::egui::Shape, out: &mut Vec<String>) {
            match shape {
                eframe::egui::Shape::Text(text) => out.push(text.galley.text().to_owned()),
                eframe::egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        collect(shape, out);
                    }
                }
                _ => {}
            }
        }
        let input = eframe::egui::RawInput {
            screen_rect: Some(eframe::egui::Rect::from_min_size(
                eframe::egui::Pos2::ZERO,
                eframe::egui::vec2(900.0, 700.0),
            )),
            ..Default::default()
        };
        let mut frame = ctx.run_ui(input, |ui| {
            let cx = crate::view::textview::TextViewCtx {
                source: &doc.buffer,
                index: &doc.index,
                frozen: doc.frozen,
                keys_blocked: true,
                encoding: doc.encoding,
            };
            let _ = doc.text_view.show(ui, &cx, &mut doc.sel);
        });
        frame.textures_delta.clear();
        let mut texts = Vec::new();
        for clipped in &frame.shapes {
            collect(&clipped.shape, &mut texts);
        }
        // The debug codec marker is not a document row.
        texts.retain(|text| !text.starts_with("codec: "));
        texts
    }

    #[test]
    fn a_reinterpret_rebuilds_the_markdown_cache_for_the_new_codec() {
        // The cache holds decoded text, so a re-interpret must drop it: reusing
        // the old model would paint the old codec's characters.
        let dir = TempDir::new();
        let path = dir.file("notes.md", "# caf\u{e9}\n\nplain\n".as_bytes());
        let mut doc = Doc::new(open_blocking(&path).unwrap(), 1, Box::new(|| {}));
        assert_eq!(doc.encoding, Encoding::Utf8);
        doc.ensure_markdown().expect("first render");
        let old = doc.markdown().cloned().expect("cache");

        doc.reinterpret(Encoding::Utf16Le).unwrap();
        assert!(doc.markdown().is_none(), "the old model is dropped");

        doc.ensure_markdown().expect("re-render");
        let bytes = read_clamped(&doc.buffer, 0, markdown::RENDER_CAP).unwrap();
        let expected = markdown::parse(&decode_bytes(&bytes, Encoding::Utf16Le), false);
        assert_eq!(
            doc.markdown(),
            Some(&expected),
            "the model is the new decode"
        );
        assert_ne!(doc.markdown(), Some(&old), "and not the old decode");
    }

    #[test]
    fn a_reinterpret_clears_the_freeze_from_a_read_error() {
        // A read error freezes the view on the rows it painted last, and a
        // re-interpret must lift that freeze: the bytes did not change, so the
        // new decode has to be painted without reopening the file.
        let dir = TempDir::new();
        let mut bytes = vec![0xFF, 0xFE];
        for unit in "id;name;note\r\n1;é;上上上\r\n2;ü;漢字\r\n".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let path = dir.file("java.csv", &bytes);
        let mut doc = Doc::new(open_blocking(&path).unwrap(), 1, Box::new(|| {}));
        assert_eq!(doc.encoding, Encoding::Utf16Le);

        // The user's file opened under the wrong codec.
        doc.reinterpret(Encoding::Utf8).unwrap();
        let old_rows = painted_text_rows(&mut doc);
        assert!(!old_rows.is_empty(), "the wrong codec paints something");

        // A read error froze the view (this is what the app does after `show`
        // reports an error).
        doc.frozen = true;
        assert_eq!(
            painted_text_rows(&mut doc),
            old_rows,
            "a frozen view keeps the rows it painted last"
        );

        // The fix: a re-interpret clears the freeze, like a reload does.
        doc.reinterpret(Encoding::Utf16Le).unwrap();
        assert!(!doc.frozen, "a re-interpret lifts the freeze");

        // Two full frames, both painted from the new codec.
        for frame in 0..2 {
            let texts = painted_text_rows(&mut doc);
            for expected in ["id;name;note", "1;é;上上上", "2;ü;漢字"] {
                assert!(
                    texts
                        .iter()
                        .any(|text| text.trim_start_matches('\u{feff}') == expected),
                    "frame {frame} must paint {expected:?} after the re-interpret: {texts:?}"
                );
            }
            assert_ne!(texts, old_rows, "frame {frame} must not paint the old text");
        }
    }

    #[test]
    fn a_utf8_bom_csv_reinterpreted_as_utf16_le_drops_the_old_rows() {
        // The user's file: an accented CSV with a UTF-8 BOM, opened as UTF-8 and
        // then re-interpreted as UTF-16 LE. Both views must show the new decode,
        // and the first row must not keep the old text.
        let dir = TempDir::new();
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes
            .extend_from_slice("id,prénom,ville\r\n1,José,Montréal\r\n2,Åsa,Zürich\r\n".as_bytes());
        let path = dir.file("accents.csv", &bytes);
        let mut doc = Doc::new(open_blocking(&path).unwrap(), 1, Box::new(|| {}));
        assert_eq!(doc.encoding, Encoding::Utf8);
        assert!(doc.showing_table(), "a CSV opens in the table preview");
        doc.ensure_table(Box::new(|| {})).unwrap();

        let ctx = eframe::egui::Context::default();
        let old_rows = one_text_frame(&ctx, &mut doc);
        let old_table = painted_table_texts(&doc);
        assert!(
            old_rows
                .iter()
                .any(|text| text.trim_start_matches('\u{feff}') == "id,prénom,ville"),
            "the UTF-8 header row must be painted first: {old_rows:?}"
        );
        assert!(
            old_table.iter().any(|text| text == "prénom"),
            "the UTF-8 table header must be painted: {old_table:?}"
        );

        doc.reinterpret(Encoding::Utf16Le).unwrap();
        doc.ensure_table(Box::new(|| {})).unwrap();
        assert!(!doc.frozen, "a re-interpret must not leave a frozen view");

        // Oracle: what these exact bytes say in UTF-16 LE, with no BOM.
        let (decoded, _) = encoding_rs::UTF_16LE.decode_without_bom_handling(&bytes);
        let expected: Vec<String> = decoded
            .split('\n')
            .map(|line| line.trim_end_matches('\r').to_owned())
            .filter(|line| !line.is_empty())
            .collect();

        // Frame by frame in one context: the user sees the first frame.
        for frame in 0..2 {
            let rows = one_text_frame(&ctx, &mut doc);
            for line in &expected {
                assert!(
                    rows.iter().any(|text| text == line),
                    "frame {frame} must paint {line:?} from the UTF-16 LE view: {rows:?}"
                );
            }
            assert!(
                !rows
                    .iter()
                    .any(|text| text.trim_start_matches('\u{feff}') == "id,prénom,ville"),
                "frame {frame} still paints the old UTF-8 first row: {rows:?}"
            );
        }

        let table = painted_table_texts(&doc);
        assert!(
            !table.iter().any(|text| text == "prénom"),
            "the table preview still paints the old UTF-8 header: {table:?}"
        );
        let first_cell = expected[0].split(',').next().unwrap_or_default();
        assert!(
            table.iter().any(|text| text == first_cell),
            "the table header must come from the UTF-16 LE view: {table:?}"
        );
    }

    #[test]
    fn a_table_parse_started_before_a_reinterpret_cannot_install_its_rows() {
        // The Parquet preview parses on a worker. A parse that was still running
        // when the user changes the codec must not install its old rows after it.
        let dir = TempDir::new();
        let path = dir.file("data.parquet", b"");
        #[cfg(feature = "parquet")]
        crate::table::write_test_parquet_fixture(&path);
        let mut doc = Doc::new(open_blocking(&path).unwrap(), 1, Box::new(|| {}));
        assert!(doc.is_parquet(), "the preview parses on a worker");
        doc.ensure_table(Box::new(|| {})).unwrap();
        assert!(doc.table_loading(), "the parse is in flight");

        doc.reinterpret(Encoding::Utf16Le).unwrap();
        assert!(
            !doc.table_loading(),
            "the re-interpret detaches the parse that was in flight"
        );
        assert!(doc.table().is_none(), "and drops the old rows");

        // A parse that outlived the re-interpret still finishes and sends its rows.
        let stale = spawn_table_job(
            doc.buffer.version(),
            Encoding::Utf8,
            doc.buffer.len(),
            doc.accepted_identity,
            TableKind::Parquet,
            Arc::new(doc.buffer.snapshot()) as Arc<dyn TextSource>,
            Box::new(|| {}),
        )
        .expect("stale parse");
        doc.table_job = Some(stale);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if doc.poll_table_job() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!doc.table_loading(), "the stale parse finished");
        assert!(
            doc.table().is_none(),
            "the old rows must not install: {:?}",
            doc.table().map(|table| table.headers.clone())
        );
    }

    #[test]
    fn reinterpret_refuses_while_save_in_flight() {
        let dir = TempDir::new();
        let path = dir.file("busy.txt", b"hello\n");
        let mut doc = Doc::new(open_blocking(&path).unwrap(), 1, Box::new(|| {}));
        doc.start_save(path, Box::new(|| {})).unwrap();
        let error = doc.reinterpret(Encoding::Latin1).unwrap_err();
        assert!(error.contains("save is in progress"), "got: {error}");
        doc.cancel_save();
    }

    // ---- 06-05: tail mode (OPEN-08) ----

    #[test]
    fn tail_requires_a_file_and_appends_cleanly() {
        let mut untitled = Doc::new_empty(1);
        assert!(untitled.set_tail(true).is_err());

        let dir = TempDir::new();
        let path = dir.file("tail.log", b"one\ntwo\n");
        let mut doc = Doc::new(open_blocking(&path).unwrap(), 1, Box::new(|| {}));
        doc.journal_broken = true;
        let undo_len = doc.undo.undo_len();
        doc.set_tail(true).unwrap();
        append_external(&path, b"three\nfour\n");
        let t = Instant::now() + Duration::from_secs(1);
        assert_eq!(doc.poll_tail(t), TailPoll::Appended(11));
        assert_eq!(
            read_clamped(&doc.buffer, 0, 64).unwrap(),
            b"one\ntwo\nthree\nfour\n"
        );
        assert!(
            !doc.is_dirty(),
            "tail bytes are a baseline shift, not an edit"
        );
        assert_eq!(doc.undo.undo_len(), undo_len);
        assert!(doc.tail);
        assert!(doc.tail_follow);

        // A second poll inside the 250 ms window does not touch the file.
        assert_eq!(doc.poll_tail(t + Duration::from_millis(100)), TailPoll::NA);
        doc.set_tail(false).unwrap();
        assert!(!doc.tail);
    }

    #[test]
    fn tail_stops_on_truncate_and_delete() {
        let dir = TempDir::new();
        let path = dir.file("shrink.log", b"one\ntwo\n");
        let mut doc = Doc::new(open_blocking(&path).unwrap(), 1, Box::new(|| {}));
        doc.journal_broken = true;
        doc.set_tail(true).unwrap();
        std::fs::write(&path, b"one\n").unwrap();
        let t = Instant::now() + Duration::from_secs(1);
        assert_eq!(doc.poll_tail(t), TailPoll::Truncated);
        assert!(!doc.tail);
        assert!(!doc.tail_follow);
        assert!(doc.external_change.is_some());
        assert_eq!(read_clamped(&doc.buffer, 0, 64).unwrap(), b"one\ntwo\n");

        let gone_path = dir.file("gone.log", b"hello\n");
        let mut gone = Doc::new(open_blocking(&gone_path).unwrap(), 1, Box::new(|| {}));
        gone.journal_broken = true;
        gone.set_tail(true).unwrap();
        std::fs::remove_file(&gone_path).unwrap();
        assert_eq!(gone.poll_tail(t + Duration::from_secs(2)), TailPoll::Gone);
        assert!(!gone.tail);
        assert!(gone.path_gone);
    }

    #[test]
    fn tail_keeps_a_dirty_document_dirty_and_updates_utf16_lines() {
        let dir = TempDir::new();
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend_from_slice(
            &"one\r\n"
                .encode_utf16()
                .flat_map(|u| u.to_le_bytes())
                .collect::<Vec<_>>(),
        );
        let path = dir.file("u16.log", &bytes);
        let mut doc = Doc::new(open_blocking(&path).unwrap(), 1, Box::new(|| {}));
        doc.journal_broken = true;
        assert_eq!(doc.encoding, Encoding::Utf16Le);
        doc.apply_edit(0..0, b"X", EditOrigin::Text, false).unwrap();
        assert!(doc.is_dirty());
        doc.set_tail(true).unwrap();
        let mut appended = Vec::new();
        appended.extend_from_slice(
            &"two\r\n"
                .encode_utf16()
                .flat_map(|u| u.to_le_bytes())
                .collect::<Vec<_>>(),
        );
        append_external(&path, &appended);
        assert_eq!(
            doc.poll_tail(Instant::now() + Duration::from_secs(1)),
            TailPoll::Appended(appended.len() as u64)
        );
        assert!(doc.is_dirty(), "a dirty document stays dirty after tailing");
        assert_eq!(doc.index.total_lines().0, 2);
    }
}
