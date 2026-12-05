//! Per-tab document state (single tab in Phase 2–3, structured for Phase 5).
//!
//! Owns the editable [`PieceTable`], shared [`UndoStack`], [`LineIndex`], background workers,
//! [`TextView`], and [`HexView`].

use crate::copy::{CopyJob, CopyMsg};
use crate::filesource::FileSource;
use crate::goto::{self, GotoTarget};
use crate::lineindex::{IndexJob, IndexMsg, LineIndex, spawn_indexer};
use crate::open::Opened;
use crate::piecetable::PieceTable;
use crate::selection::Selection;
use crate::source::{EolKind, SourceError, TextSource, read_clamped};
use crate::undo::{EditOrigin, UndoEntry, UndoStack};
use crate::view::hexview::HexView;
use crate::view::textview::TextView;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

/// Files larger than 64 MiB open with word wrap disabled by default (D-05).
pub const LARGE_WRAP_LIMIT: u64 = 64 * 1024 * 1024;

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

pub struct Doc {
    pub path: Option<PathBuf>,
    pub name: String,
    pub file_source: Option<Arc<FileSource>>,
    pub buffer: PieceTable,
    pub undo: UndoStack,
    pub index: LineIndex,
    pub index_job: Option<IndexJob>,
    pub copy_job: Option<CopyJob>,
    pub text_view: TextView,
    pub hex_view: HexView,
    pub mode: ViewMode,
    pub sel: Selection,
    pub binary: bool,
    pub utf16_bom: bool,
    pub binary_banner_dismissed: bool,
    pub pending_jump: Option<PendingJump>,
    pub eol: EolKind,
    pub notice: Option<&'static str>,
    pub frozen: bool,
    pub wrap_auto_disabled: bool,
    pub generation: u64,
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
            index: LineIndex::new(0, &[]),
            index_job: None,
            copy_job: None,
            text_view: TextView::new(),
            hex_view: HexView::new(),
            mode: ViewMode::Text,
            sel: Selection::caret(0),
            binary: false,
            utf16_bom: false,
            binary_banner_dismissed: false,
            pending_jump: None,
            eol: EolKind::Lf,
            notice: None,
            frozen: false,
            wrap_auto_disabled: false,
            generation,
        }
    }

    /// Creates a new document from an [`Opened`] result and starts its background line indexer
    /// using `notify` to wake the UI on batched progress.
    pub fn new(opened: Opened, generation: u64, notify: Box<dyn Fn() + Send>) -> Self {
        let len = opened.len;
        let index = LineIndex::new(len, &opened.head);
        let index_job = if len > 0 {
            opened
                .source
                .reopen_for_scan()
                .ok()
                .map(|scan_src| spawn_indexer(generation, Box::new(scan_src), notify))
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

        Self {
            path: Some(opened.path),
            name: opened.name,
            file_source: Some(file_arc),
            buffer,
            undo,
            index,
            index_job,
            copy_job: None,
            text_view,
            hex_view: HexView::new(),
            mode: ViewMode::Text,
            sel: Selection::caret(0),
            binary: opened.binary,
            utf16_bom: opened.utf16_bom,
            binary_banner_dismissed: false,
            pending_jump: None,
            eol: opened.eol,
            notice: None,
            frozen: false,
            wrap_auto_disabled,
            generation,
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.undo.is_dirty(self.buffer.version())
    }

    /// Line-ending bytes inserted by Enter key (D-04).
    pub fn eol_bytes(&self) -> &'static [u8] {
        match self.eol {
            EolKind::Crlf => b"\r\n",
            EolKind::Lf | EolKind::Mixed | EolKind::Unknown => b"\n",
        }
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
        let start = range.start.min(len);
        let end = range.end.min(len);
        if start == end && insert.is_empty() {
            return Ok(());
        }

        let del_len = end - start;
        let old_bytes = if del_len > 0 {
            // Bound retained undo bytes to MAX_BYTES; for huge deletes we still read up to
            // the edit size (callers cap cut/delete selections appropriately).
            let cap = usize::try_from(del_len).map_err(|_| SourceError::Changed)?;
            read_clamped(&self.buffer, start, cap)?
        } else {
            Vec::new()
        };
        let old_nl = memchr::memchr_iter(b'\n', &old_bytes).count() as u64;
        let new_nl = memchr::memchr_iter(b'\n', insert).count() as u64;

        let sel_before = self.sel;
        let version_before = self.buffer.version();
        self.buffer.replace(start..end, insert);
        let version_after = self.buffer.version();
        self.index
            .apply_edit(start, del_len, old_nl, insert.len() as u64, new_nl);

        let new_caret = start.saturating_add(insert.len() as u64);
        let sel_after = Selection::caret(new_caret);
        self.sel = sel_after;

        self.undo.push(UndoEntry {
            offset: start,
            old_bytes,
            new_bytes: insert.to_vec(),
            sel_before,
            sel_after,
            origin,
            version_before,
            version_after,
            coalescable,
            timestamp: Instant::now(),
        });
        Ok(())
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
        Ok(())
    }

    /// Undoes the most recent edit across either text or hex view (HEX-04, D-10).
    pub fn undo(&mut self) -> bool {
        let Some(entry) = self.undo.pop_undo() else {
            return false;
        };
        let new_len = entry.new_bytes.len() as u64;
        let old_len = entry.old_bytes.len() as u64;
        let new_nl = memchr::memchr_iter(b'\n', &entry.new_bytes).count() as u64;
        let old_nl = memchr::memchr_iter(b'\n', &entry.old_bytes).count() as u64;

        self.buffer.replace(
            entry.offset..entry.offset.saturating_add(new_len),
            &entry.old_bytes,
        );
        self.index
            .apply_edit(entry.offset, new_len, new_nl, old_len, old_nl);
        // Restore clean state if we undid back to clean_version.
        if !self.undo.is_dirty(entry.version_before) {
            self.undo.mark_clean(self.buffer.version());
        }
        self.sel = entry.sel_before;
        self.sel.clamp(self.buffer.len());
        true
    }

    /// Redoes the most recently undone edit across either text or hex view (HEX-04, D-10).
    pub fn redo(&mut self) -> bool {
        let Some(entry) = self.undo.pop_redo() else {
            return false;
        };
        let old_len = entry.old_bytes.len() as u64;
        let new_len = entry.new_bytes.len() as u64;
        let old_nl = memchr::memchr_iter(b'\n', &entry.old_bytes).count() as u64;
        let new_nl = memchr::memchr_iter(b'\n', &entry.new_bytes).count() as u64;

        self.buffer.replace(
            entry.offset..entry.offset.saturating_add(old_len),
            &entry.new_bytes,
        );
        self.index
            .apply_edit(entry.offset, old_len, old_nl, new_len, new_nl);
        if !self.undo.is_dirty(entry.version_after) {
            self.undo.mark_clean(self.buffer.version());
        }
        self.sel = entry.sel_after;
        self.sel.clamp(self.buffer.len());
        true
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
        let prev_top = self.current_top();
        let file_arc = Arc::new(opened.source);
        self.path = Some(opened.path);
        self.name = opened.name;
        self.index = LineIndex::new(opened.len, &opened.head);
        self.index_job = if opened.len > 0 {
            file_arc
                .reopen_for_scan()
                .ok()
                .map(|scan_src| spawn_indexer(generation, Box::new(scan_src), notify))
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
        self.utf16_bom = opened.utf16_bom;
        self.binary_banner_dismissed = false;
        self.pending_jump = None;
        self.eol = opened.eol;
        self.frozen = false;
        self.generation = generation;
    }

    /// Processes an [`IndexMsg`], ignoring messages from stale generations.
    /// Returns `Some(err_msg)` if indexing failed.
    pub fn handle_index_msg(&mut self, msg: IndexMsg) -> Option<String> {
        if msg.generation() != self.generation {
            return None;
        }
        let mut failed = None;
        let finished = matches!(
            msg,
            IndexMsg::Done { .. } | IndexMsg::Failed { .. } | IndexMsg::Cancelled { .. }
        );
        if let IndexMsg::Failed { ref error, .. } = msg {
            failed = Some(error.clone());
        }
        self.index.apply(&msg);
        if finished {
            self.index_job = None;
            if let Some(eol) = self.index.eol() {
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
                Some(Ok(text))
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

    pub fn len(&self) -> u64 {
        self.buffer.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::open::open_blocking;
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
        doc.handle_index_msg(IndexMsg::Done {
            generation: 4,
            total_newlines: 99,
            cr_total: 0,
        });
        assert!(!doc.index.is_complete());

        doc.handle_index_msg(IndexMsg::Done {
            generation: 5,
            total_newlines: 2,
            cr_total: 0,
        });
        assert!(doc.index.is_complete());
        assert!(doc.index_job.is_none());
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
    fn shared_undo_across_text_and_hex_and_dirty_flag() {
        let mut doc = Doc::new_empty(1);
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
}
