//! App shell: menu bar, tab strip, binary banner, Go-to box, dialogs, status bar and central view.

use crate::backend::BACKEND;
use crate::bench::StartupClock;
use crate::config::Config;
use crate::copy::{self, CopyKind, CopyMsg, CopyTier, spawn_copy};
use crate::dialogs::{
    CloseChoice, ConfirmRequest, CopyDialog, CopyResult, SaveConflictChoice, close_dialog_worker,
    confirm_copy_ui, confirm_dialog_worker, open_dialog_worker, save_conflict_dialog_worker,
    save_dialog_worker,
};
use crate::doc::{Doc, LARGE_WRAP_LIMIT, PendingJump, PollResult, SaveOutcome, ViewMode};
use crate::encoding::Encoding;
use crate::filesource::{self, FileIdentity, ProbeError};
use crate::goto;
use crate::journal::{RecoveredSession, journal_from_live_process, recovery_dir, scan_journals};
use crate::lineindex::Exactness;
use crate::open::{self, OpenResult};
use crate::save::SaveMsg;
use crate::selection::Selection;
use crate::source::{EolKind, TextSource, read_clamped};
use crate::status::{self, Status, StatusCtx, copy_size_text};
use crate::theme;
use crate::undo::EditOrigin;
use crate::view::hexview::HexEditIntent;
use crate::view::textview::{TextEditIntent, TextViewCtx};
use eframe::egui::{
    self, Align, Align2, Key, KeyboardShortcut, Layout, Modifiers, RichText, Stroke, vec2,
};
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

const NOTICE_TTL: Duration = Duration::from_secs(6);

#[derive(Clone, Debug)]
enum PendingClipboardOp {
    Copy(CopyKind),
    Cut(std::ops::Range<u64>),
    Paste(String),
}

/// A file open in flight on a background worker (05-02): the result must carry the
/// same generation the worker was spawned with, or it is dropped as stale.
struct PendingOpen {
    path: PathBuf,
    generation: u64,
    rx: Receiver<OpenResult>,
}

/// One tab of the editor (05-02, OPEN-01): an optional document and/or an in-flight
/// open. Every command (save, undo, hex toggle, go-to, copy) acts on the active tab.
struct Tab {
    id: u64,
    doc: Option<Doc>,
    pending_open: Option<PendingOpen>,
}

/// In-flight close confirmation for a dirty tab (05-02, OPEN-01).
enum ClosePrompt {
    /// The native Save / Don't Save / Cancel dialog is up for the tab with this id.
    Asking { tab: u64, rx: Receiver<CloseChoice> },
    /// A save was started to gate the close: the tab closes only when that save
    /// reaches a terminal Saved outcome; Cancelled/Failed keep the tab.
    SavingThenClose { tab: u64 },
}

/// A banner **Reload** on a possibly-dirty doc waiting for the native
/// "Discard unsaved changes?" confirmation (SAVE-06).
struct ReloadPrompt {
    tab: u64,
    rx: Receiver<Option<usize>>,
}

/// A confirmed reload (SAVE-06): the file re-opens on a worker; on success the
/// tab's doc is replaced in place via [`Doc::reset_for_reload`].
struct PendingReload {
    tab: u64,
    generation: u64,
    rx: Receiver<OpenResult>,
}

/// A save intercepted by an external change, waiting for the native
/// save-conflict dialog (SAVE-06).
struct SaveConflictPending {
    tab: u64,
    rx: Receiver<SaveConflictChoice>,
}

pub struct WhimApp {
    tabs: Vec<Tab>,
    active: usize,
    next_tab_id: u64,
    open_error: Option<String>,
    last_dir: Option<PathBuf>,
    close_prompt: Option<ClosePrompt>,
    pending_dialog: Option<Receiver<Option<PathBuf>>>,
    pending_save_dialog: Option<Receiver<Option<PathBuf>>>,
    open_gen: u64,
    copy_gen: u64,
    copy_dialog: CopyDialog,
    pending_clip_op: Option<PendingClipboardOp>,
    /// Leftover recovery journals found at startup (D-11); the first one drives the
    /// recovery banner.
    recovery_sessions: Vec<RecoveredSession>,
    /// A crash-recovery session (D-11) whose base file is being opened for replay:
    /// the records replay into the opened doc, and the journal *file* is deleted
    /// only after a full replay succeeds (WR-1). A mismatched or failed open
    /// re-surfaces the session in the recovery banner instead of losing it.
    pending_replay: Option<RecoveredSession>,
    /// The tab that owns [`pending_replay`] (by [`Tab::id`]); 05-02 recovery opens
    /// into its own tab instead of replacing the active doc.
    replay_tab: Option<u64>,
    status: Status,
    goto_visible: bool,
    goto_input: String,
    goto_just_opened: bool,
    clock: StartupClock,
    bench: bool,
    show_about: bool,
    /// Encoding dropdown open (status-bar encoding label clicked, ENC-02).
    encoding_menu_open: bool,
    /// Line-ending dropdown open (status-bar EOL label clicked, ENC-03).
    eol_menu_open: bool,
    /// Window-focus tracking for change polling (SAVE-06): a `false -> true`
    /// edge forces an immediate poll of every doc via [`Doc::touch_poll`].
    was_focused: bool,
    /// In-flight reload confirmation for the file-change banner / save-conflict
    /// "Reload first" (SAVE-06).
    reload_prompt: Option<ReloadPrompt>,
    /// In-flight confirmed reload (SAVE-06).
    pending_reload: Option<PendingReload>,
    /// In-flight save-conflict dialog (SAVE-06).
    save_conflict: Option<SaveConflictPending>,
}

impl WhimApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        initial_path: Option<PathBuf>,
        clock: StartupClock,
        bench: bool,
        ppp: Option<f32>,
    ) -> Self {
        theme::apply(&cc.egui_ctx);
        if let Some(p) = ppp {
            cc.egui_ctx.set_pixels_per_point(p);
        }
        let mut app = Self::bare(clock, bench);
        // Crash recovery (D-11): leftover journals from a previous crash drive the
        // startup recovery banner. Journals are removed on clean exit, so an empty
        // list is the normal case.
        if let Some(dir) = recovery_dir() {
            app.recovery_sessions = scan_journals(&dir)
                .into_iter()
                .filter(|s| s.has_edits())
                // WR-2: a journal whose embedded pid is a *running* process
                // belongs to a live Whim instance still appending to it; offering
                // it would let Recover steal another document's edits or Discard
                // delete its crash protection.
                .filter(|s| !journal_from_live_process(&s.journal_path))
                .collect();
        }
        if let Some(path) = initial_path {
            // 05-02: `whim <path>` opens into its own tab alongside any others.
            app.add_opening_tab(&cc.egui_ctx, path);
        }
        app
    }

    /// Field-default constructor without any egui context (unit tests build the app
    /// through this; `new` layers theme/ppp/recovery/initial-path on top).
    fn bare(clock: StartupClock, bench: bool) -> Self {
        Self {
            tabs: Vec::new(),
            active: 0,
            next_tab_id: 1,
            open_error: None,
            last_dir: None,
            close_prompt: None,
            pending_dialog: None,
            pending_save_dialog: None,
            open_gen: 0,
            copy_gen: 0,
            copy_dialog: CopyDialog::default(),
            pending_clip_op: None,
            recovery_sessions: Vec::new(),
            pending_replay: None,
            replay_tab: None,
            status: Status::new(),
            goto_visible: false,
            goto_input: String::new(),
            goto_just_opened: false,
            clock,
            bench,
            show_about: false,
            encoding_menu_open: false,
            eol_menu_open: false,
            was_focused: false,
            reload_prompt: None,
            pending_reload: None,
            save_conflict: None,
        }
    }

    // ---- Tab model (05-02, OPEN-01) ----

    /// Index of the tab with this id, if still open.
    fn tab_index(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    fn active_doc(&self) -> Option<&Doc> {
        self.active_tab().and_then(|t| t.doc.as_ref())
    }

    fn active_doc_mut(&mut self) -> Option<&mut Doc> {
        self.tabs.get_mut(self.active).and_then(|t| t.doc.as_mut())
    }

    /// Appends a new empty "Untitled" tab *after the active tab* and activates it.
    /// Returns its index. No hard tab limit.
    fn add_tab(&mut self) -> usize {
        self.open_error = None;
        let idx = (self.active + 1).min(self.tabs.len());
        let id = self.next_tab_id;
        self.next_tab_id = self.next_tab_id.wrapping_add(1);
        self.tabs.insert(
            idx,
            Tab {
                id,
                doc: Some(Doc::new_empty(self.open_gen)),
                pending_open: None,
            },
        );
        self.activate(idx);
        idx
    }

    /// File > New / Ctrl+N / Ctrl+T (05-02): a NEW Untitled tab, never replacing the
    /// current doc.
    fn new_tab(&mut self) -> usize {
        self.add_tab()
    }

    /// Starts opening `path` on a background worker thread (D-19) in a NEW tab after
    /// the active one (05-02); returns its index. The tab shows `nameâ€¦` until the
    /// open result lands. Updates `last_dir` like the old single-doc `request_open`.
    fn add_opening_tab(&mut self, ctx: &egui::Context, path: PathBuf) -> usize {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            self.last_dir = Some(parent.to_path_buf());
        }
        self.open_error = None;
        self.open_gen = self.open_gen.wrapping_add(1);
        let generation = self.open_gen;
        let ctx_c = ctx.clone();
        let idx = (self.active + 1).min(self.tabs.len());
        let id = self.next_tab_id;
        self.next_tab_id = self.next_tab_id.wrapping_add(1);
        self.tabs.insert(
            idx,
            Tab {
                id,
                doc: None,
                pending_open: Some(PendingOpen {
                    path: path.clone(),
                    generation,
                    rx: open::spawn_open(
                        generation,
                        path,
                        Box::new(move || ctx_c.request_repaint()),
                    ),
                }),
            },
        );
        self.activate(idx);
        idx
    }

    /// Makes the tab at `idx` active (clamped). Status messages belong to the
    /// previously active doc, so a change clears the transient status.
    fn activate(&mut self, idx: usize) {
        if self.tabs.is_empty() {
            self.active = 0;
            return;
        }
        let idx = idx.min(self.tabs.len() - 1);
        if idx != self.active {
            self.active = idx;
            self.status.clear();
        }
    }

    /// Removes the tab at `idx` and fixes up `active` so it keeps pointing at the
    /// same doc (or falls back to the last tab). An empty vec is the "No file open"
    /// state.
    fn close_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        let removed_id = self.tabs[idx].id;
        let prev_active = self.active;
        self.tabs.remove(idx);
        if idx < self.active {
            self.active -= 1;
        }
        if self.tabs.is_empty() {
            self.active = 0;
        } else if self.active >= self.tabs.len() {
            self.active = self.tabs.len() - 1;
        }
        if self.active != prev_active {
            self.status.clear();
        }
        // A close prompt (or pending replay) for the removed tab must not dangle.
        if let Some(ClosePrompt::Asking { tab, .. }) | Some(ClosePrompt::SavingThenClose { tab }) =
            &self.close_prompt
            && *tab == removed_id
        {
            self.close_prompt = None;
        }
        if self
            .reload_prompt
            .as_ref()
            .is_some_and(|p| p.tab == removed_id)
        {
            self.reload_prompt = None;
        }
        if self
            .pending_reload
            .as_ref()
            .is_some_and(|p| p.tab == removed_id)
        {
            self.pending_reload = None;
        }
        if self
            .save_conflict
            .as_ref()
            .is_some_and(|p| p.tab == removed_id)
        {
            self.save_conflict = None;
        }
        if self.replay_tab == Some(removed_id) {
            // WR-1: the tab that owned the replay vanished; re-surface the session.
            self.replay_tab = None;
            if let Some(session) = self.pending_replay.take() {
                self.recovery_sessions.push(session);
            }
        }
    }

    /// Requests closing the tab at `tab_idx` (Ã— button, middle-click, Ctrl+W):
    /// clean or still-opening tabs close immediately; dirty tabs spawn the native
    /// Save / Don't Save / Cancel worker (05-02, OPEN-01). Requests are ignored
    /// while a prompt is already open for another tab.
    fn request_close(&mut self, ctx: &egui::Context, tab_idx: usize) {
        if self.close_prompt.is_some() {
            return;
        }
        let Some(tab) = self.tabs.get(tab_idx) else {
            return;
        };
        match &tab.doc {
            // Still opening: dropping the pending open closes it without a prompt.
            None => self.close_tab(tab_idx),
            Some(doc) if doc.is_dirty() => {
                let rx = close_dialog_worker(ctx.clone(), doc.name.clone());
                self.close_prompt = Some(ClosePrompt::Asking { tab: tab.id, rx });
            }
            Some(_) => self.close_tab(tab_idx),
        }
    }

    /// File > Save / Ctrl+S (D-06): saves a backed dirty doc in place, or opens the
    /// Save As dialog for "Untitled". No-ops for clean docs, during a save, and
    /// while the doc's file is gone (SAVE-07). A save over an externally changed
    /// file is intercepted by the native conflict dialog BEFORE the save worker
    /// starts (SAVE-06).
    fn trigger_save(&mut self, ctx: &egui::Context) {
        let Some(tab_id) = self.active_tab().map(|t| t.id) else {
            return;
        };
        let Some(doc) = self.active_doc() else {
            return;
        };
        if doc.save_in_progress() || !doc.is_dirty() {
            return;
        }
        // SAVE-07: in-place Save is disabled while the file is gone. Save As stays
        // available on purpose — the open handle survives unlink on Windows/Unix,
        // so streaming the snapshot to a new location usually still evacuates the
        // full buffer. (A TRUNCATED file whose handle reads now hit EOF surfaces
        // the existing SourceError::Changed -> frozen view + clear save error;
        // only cached regions remain savable.)
        if doc.path_gone {
            return;
        }
        match doc.path.clone() {
            Some(p) => {
                if self.save_conflict.is_some() {
                    return;
                }
                // SAVE-06: a fresh metadata probe catches changes the 2 s poll has
                // not seen yet; a mismatch intercepts the save with the conflict
                // dialog instead of silently overwriting.
                let probed = filesource::probe_identity(&p);
                if save_needs_conflict_prompt(
                    true,
                    doc.external_change,
                    doc.accepted_identity,
                    &probed,
                ) {
                    let rx = save_conflict_dialog_worker(ctx.clone(), p.display().to_string());
                    self.save_conflict = Some(SaveConflictPending { tab: tab_id, rx });
                } else {
                    self.begin_save_to(ctx, p);
                }
            }
            None => self.trigger_save_as(ctx),
        }
    }

    /// Spawns the reload for a tab (SAVE-06): confirms first when the doc is dirty
    /// ("Discard unsaved changes?"), otherwise re-opens silently. The banner stays
    /// until the reload lands or the confirmation is cancelled.
    fn request_reload(&mut self, ctx: &egui::Context, tab_idx: usize) {
        if self.reload_prompt.is_some() || self.pending_reload.is_some() {
            return;
        }
        let Some(tab_id) = self.tabs.get(tab_idx).map(|t| t.id) else {
            return;
        };
        let dirty = self
            .tabs
            .get(tab_idx)
            .and_then(|t| t.doc.as_ref())
            .is_some_and(Doc::is_dirty);
        if dirty {
            let rx = confirm_dialog_worker(
                ctx.clone(),
                ConfirmRequest {
                    title: "Discard unsaved changes?".to_owned(),
                    description: "Reloading replaces your unsaved edits with the file on disk."
                        .to_owned(),
                    buttons: vec!["Reload".to_owned(), "Cancel".to_owned()],
                },
            );
            self.reload_prompt = Some(ReloadPrompt { tab: tab_id, rx });
        } else {
            self.begin_reload(ctx, tab_id);
        }
    }

    /// Starts the background re-open whose result replaces the tab's doc via
    /// [`Doc::reset_for_reload`] (cancel save, drop journal, re-detect encoding/EOL).
    fn begin_reload(&mut self, ctx: &egui::Context, tab_id: u64) {
        let Some(path) = self
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .and_then(|t| t.doc.as_ref())
            .and_then(|d| d.path.clone())
        else {
            return;
        };
        self.open_gen = self.open_gen.wrapping_add(1);
        let generation = self.open_gen;
        let ctx_c = ctx.clone();
        self.pending_reload = Some(PendingReload {
            tab: tab_id,
            generation,
            rx: open::spawn_open(generation, path, Box::new(move || ctx_c.request_repaint())),
        });
    }

    /// File > Save As... / Ctrl+Shift+S (D-06, SAVE-03): non-blocking native save
    /// dialog on a background worker.
    fn trigger_save_as(&mut self, ctx: &egui::Context) {
        if self.pending_save_dialog.is_some() {
            return;
        }
        let default_name = self
            .active_doc()
            .and_then(|d| {
                d.path
                    .as_ref()
                    .map(|p| open::display_name(p))
                    .filter(|n| !n.is_empty())
            })
            .unwrap_or_else(|| "untitled.txt".to_owned());
        self.pending_save_dialog = Some(save_dialog_worker(
            ctx.clone(),
            self.last_dir.clone(),
            default_name,
        ));
    }

    /// Starts the cancellable background save of the active doc to `dest` (D-01,
    /// D-04). Progress and cancellation surface in the status bar.
    fn begin_save_to(&mut self, ctx: &egui::Context, dest: PathBuf) {
        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
        {
            self.last_dir = Some(parent.to_path_buf());
        }
        let Some(doc) = self.active_doc_mut() else {
            // The active doc vanished (tab closed) mid-save; nothing to save.
            return;
        };
        if doc.save_in_progress() {
            return;
        }
        let ctx_c = ctx.clone();
        match doc.start_save(dest, Box::new(move || ctx_c.request_repaint())) {
            Ok(()) => {
                doc.saving_label = Some("Saving\u{2026}".to_owned());
            }
            Err(e) => self.status.show_error(e),
        }
    }

    /// Starts recovering one journal session (D-11) **into its own tab** (05-02):
    /// the base file opens in a new tab with the replay queued for it, or the edits
    /// replay straight into a fresh "Untitled" tab. The current doc â€” even a dirty
    /// one â€” is never touched, so the old WR-6 "save or close first" guard is gone.
    /// The journal file is kept until its records have been replayed successfully
    /// (WR-1): the Untitled path deletes it here after a full replay; the base-file
    /// path deletes it in the open-worker success branch once the replay completes.
    fn start_recovery(&mut self, ctx: &egui::Context, session: RecoveredSession) {
        match session.base_path.clone() {
            Some(base) if base.is_file() => {
                // Identity note: warn (but still recover) when the base file changed
                // since the edits were recorded.
                if let Ok(meta) = std::fs::metadata(&base) {
                    let unchanged = meta.len() == session.file_len
                        && session
                            .mtime
                            .is_none_or(|m| meta.modified().is_ok_and(|t| t == m));
                    if !unchanged {
                        self.status.show(
                            "Note: file changed since these edits were recorded",
                            Some(NOTICE_TTL),
                        );
                        ctx.request_repaint_after(NOTICE_TTL);
                    }
                }
                let idx = self.add_opening_tab(ctx, base);
                if let Some(tab) = self.tabs.get(idx) {
                    self.replay_tab = Some(tab.id);
                }
                self.pending_replay = Some(session);
            }
            _ => {
                // Untitled session, or the base file vanished: recover into a new
                // Untitled tab alongside whatever is open.
                let total = session.records.len();
                let idx = self.new_tab();
                let applied = self
                    .tabs
                    .get_mut(idx)
                    .and_then(|t| t.doc.as_mut())
                    .map(|d| d.replay_journal(&session.records))
                    .unwrap_or(0);
                if applied == total {
                    // Full replay: the journal has served its purpose (WR-1). A
                    // partial replay keeps the file on disk as a manual fallback.
                    let _ = std::fs::remove_file(&session.journal_path);
                }
                self.status.show(
                    format!("Recovered {applied} of {total} unsaved edit(s) into Untitled"),
                    Some(NOTICE_TTL),
                );
                ctx.request_repaint_after(NOTICE_TTL);
            }
        }
    }

    fn start_copy(
        &mut self,
        ctx: &egui::Context,
        kind: CopyKind,
        cut_range: Option<std::ops::Range<u64>>,
    ) {
        if !self.active_doc().is_some_and(|d| !d.sel.is_empty()) {
            return;
        }
        self.copy_gen = self.copy_gen.wrapping_add(1);
        let generation = self.copy_gen;
        let Some(doc) = self.active_doc_mut() else {
            return;
        };
        let range = cut_range.clone().unwrap_or_else(|| doc.sel.range());
        let snap = doc.buffer.snapshot();
        let encoding = doc.encoding;
        let ctx_c = ctx.clone();
        doc.active_cut_range = cut_range;
        doc.copy_job = Some(spawn_copy(
            generation,
            Box::new(snap),
            range,
            kind,
            Box::new(move || ctx_c.request_repaint()),
            encoding,
        ));
    }

    fn trigger_copy(&mut self, ctx: &egui::Context) {
        let Some(doc) = self.active_doc() else {
            return;
        };
        if doc.sel.is_empty() || doc.frozen {
            return;
        }
        let kind = match doc.mode {
            ViewMode::Text => CopyKind::Text,
            ViewMode::Hex => CopyKind::Hex,
        };
        let bytes = doc.sel.len();
        let out_bytes = copy::output_size(kind, bytes);
        match copy::tier(kind, bytes) {
            CopyTier::Immediate => self.start_copy(ctx, kind, None),
            CopyTier::Confirm => {
                self.pending_clip_op = Some(PendingClipboardOp::Copy(kind));
                self.copy_dialog = CopyDialog::new(CopyTier::Confirm, copy_size_text(out_bytes));
            }
            CopyTier::OverCap => {
                self.pending_clip_op = None;
                self.copy_dialog = CopyDialog::new(CopyTier::OverCap, copy_size_text(out_bytes));
            }
        }
    }

    fn trigger_cut(&mut self, ctx: &egui::Context) {
        let Some(doc) = self.active_doc() else {
            return;
        };
        if doc.mode != ViewMode::Text || doc.sel.is_empty() || doc.frozen {
            return;
        }
        let range = doc.sel.range();
        let bytes = range.end - range.start;
        match copy::tier(CopyKind::Text, bytes) {
            CopyTier::Immediate => self.start_copy(ctx, CopyKind::Text, Some(range)),
            CopyTier::Confirm => {
                self.pending_clip_op = Some(PendingClipboardOp::Cut(range));
                self.copy_dialog = CopyDialog::new(CopyTier::Confirm, copy_size_text(bytes));
            }
            CopyTier::OverCap => {
                self.pending_clip_op = None;
                self.copy_dialog = CopyDialog::new(CopyTier::OverCap, copy_size_text(bytes));
            }
        }
    }

    fn trigger_paste(&mut self, text: String) {
        let Some(doc) = self.active_doc_mut() else {
            return;
        };
        if doc.mode != ViewMode::Text || doc.frozen || text.is_empty() {
            return;
        }
        let bytes = text.len() as u64;
        match copy::tier(CopyKind::Text, bytes) {
            CopyTier::Immediate => {
                let range = doc.sel.range();
                let encoded = doc.encode_input(&text);
                if let Err(e) = doc.apply_edit(range, &encoded, EditOrigin::Text, false) {
                    doc.frozen = true;
                    self.status.show_error(e.to_string());
                } else {
                    let _ = doc
                        .text_view
                        .ensure_caret_visible(&doc.buffer, doc.sel.head);
                }
            }
            CopyTier::Confirm => {
                self.pending_clip_op = Some(PendingClipboardOp::Paste(text));
                self.copy_dialog = CopyDialog::new(CopyTier::Confirm, copy_size_text(bytes));
            }
            CopyTier::OverCap => {
                self.pending_clip_op = None;
                self.copy_dialog = CopyDialog::new(CopyTier::OverCap, copy_size_text(bytes));
            }
        }
    }

    fn apply_text_intents(&mut self, ctx: &egui::Context, intents: Vec<TextEditIntent>) {
        for intent in intents {
            match intent {
                TextEditIntent::Cut => self.trigger_cut(ctx),
                TextEditIntent::Paste(s) => self.trigger_paste(s),
                TextEditIntent::InsertText(s) => {
                    if let Some(doc) = self.active_doc_mut() {
                        let range = doc.sel.range();
                        let coalescable = range.is_empty() && s.chars().count() == 1;
                        let encoded = doc.encode_input(&s);
                        if let Err(e) =
                            doc.apply_edit(range, &encoded, EditOrigin::Text, coalescable)
                        {
                            doc.frozen = true;
                            self.status.show_error(e.to_string());
                        } else {
                            let _ = doc
                                .text_view
                                .ensure_caret_visible(&doc.buffer, doc.sel.head);
                        }
                    }
                }
                TextEditIntent::ImeCommit(s) => {
                    if let Some(doc) = self.active_doc_mut() {
                        let range = doc.sel.range();
                        let encoded = doc.encode_input(&s);
                        if let Err(e) = doc.apply_edit(range, &encoded, EditOrigin::Text, false) {
                            doc.frozen = true;
                            self.status.show_error(e.to_string());
                        } else {
                            let _ = doc
                                .text_view
                                .ensure_caret_visible(&doc.buffer, doc.sel.head);
                        }
                    }
                }
                TextEditIntent::Enter => {
                    if let Some(doc) = self.active_doc_mut() {
                        let range = doc.sel.range();
                        let eol = doc.eol_bytes_for();
                        if let Err(e) = doc.apply_edit(range, &eol, EditOrigin::Text, false) {
                            doc.frozen = true;
                            self.status.show_error(e.to_string());
                        } else {
                            let _ = doc
                                .text_view
                                .ensure_caret_visible(&doc.buffer, doc.sel.head);
                        }
                    }
                }
                TextEditIntent::Tab => {
                    if let Some(doc) = self.active_doc_mut() {
                        let range = doc.sel.range();
                        if let Err(e) = doc.apply_edit(range, b"\t", EditOrigin::Text, false) {
                            doc.frozen = true;
                            self.status.show_error(e.to_string());
                        } else {
                            let _ = doc
                                .text_view
                                .ensure_caret_visible(&doc.buffer, doc.sel.head);
                        }
                    }
                }
                TextEditIntent::Backspace => {
                    if let Some(doc) = self.active_doc_mut() {
                        let range = if !doc.sel.is_empty() {
                            doc.sel.range()
                        } else if doc.sel.head > 0 {
                            let prev = prev_char_start(&doc.buffer, doc.sel.head);
                            prev..doc.sel.head
                        } else {
                            continue;
                        };
                        let coalescable = doc.sel.is_empty();
                        if let Err(e) = doc.apply_edit(range, &[], EditOrigin::Text, coalescable) {
                            doc.frozen = true;
                            self.status.show_error(e.to_string());
                        } else {
                            let _ = doc
                                .text_view
                                .ensure_caret_visible(&doc.buffer, doc.sel.head);
                        }
                    }
                }
                TextEditIntent::Delete => {
                    if let Some(doc) = self.active_doc_mut() {
                        let len = doc.len();
                        let range = if !doc.sel.is_empty() {
                            doc.sel.range()
                        } else if doc.sel.head < len {
                            let next = next_char_end(&doc.buffer, doc.sel.head);
                            doc.sel.head..next
                        } else {
                            continue;
                        };
                        if let Err(e) = doc.apply_edit(range, &[], EditOrigin::Text, false) {
                            doc.frozen = true;
                            self.status.show_error(e.to_string());
                        }
                    }
                }
            }
        }
    }

    fn drain_workers(&mut self, ctx: &egui::Context) {
        // 1. Native File > Open dialog result: opens into a NEW tab (05-02).
        if let Some(rx) = &self.pending_dialog
            && let Ok(picked) = rx.try_recv()
        {
            self.pending_dialog = None;
            if let Some(path) = picked {
                self.add_opening_tab(ctx, path);
            }
        }

        // 1b. Native File > Save As dialog result (D-06, SAVE-03). A cancelled
        // dialog also releases a close-prompt waiting on it (Untitled save-then-
        // close), keeping the tab open.
        if let Some(rx) = &self.pending_save_dialog
            && let Ok(picked) = rx.try_recv()
        {
            self.pending_save_dialog = None;
            match picked {
                Some(path) => self.begin_save_to(ctx, path),
                None => {
                    if matches!(self.close_prompt, Some(ClosePrompt::SavingThenClose { .. })) {
                        self.close_prompt = None;
                    }
                }
            }
        }

        // 1c. Close-confirmation dialog result (05-02, OPEN-01).
        if let Some(ClosePrompt::Asking { tab, rx }) = &self.close_prompt
            && let Ok(choice) = rx.try_recv()
        {
            let tab_id = *tab;
            match choice {
                CloseChoice::Cancel => self.close_prompt = None,
                CloseChoice::DontSave => {
                    self.close_prompt = None;
                    if let Some(idx) = self.tab_index(tab_id) {
                        self.close_tab(idx);
                    }
                }
                CloseChoice::Save => {
                    // Save first; the tab closes only when that save reaches a
                    // terminal Saved outcome (SavingThenClose). The tab becomes
                    // active so the save â€” and any Save As dialog â€” target it.
                    if let Some(idx) = self.tab_index(tab_id) {
                        self.activate(idx);
                        let path = self.active_doc().and_then(|d| d.path.clone());
                        match path {
                            Some(p) => self.begin_save_to(ctx, p),
                            // Untitled doc: Save As gates the close.
                            None => self.trigger_save_as(ctx),
                        }
                        self.close_prompt = Some(ClosePrompt::SavingThenClose { tab: tab_id });
                    } else {
                        self.close_prompt = None;
                    }
                }
            }
        }

        // 1d. Reload confirmation result (SAVE-06): the banner's Reload on a dirty
        // doc. Confirmed -> start the background re-open; Cancel/dismissal keeps
        // the banner (the doc still carries `external_change`).
        if let Some(prompt) = &self.reload_prompt
            && let Ok(idx) = prompt.rx.try_recv()
        {
            let tab = prompt.tab;
            self.reload_prompt = None;
            if idx == Some(0) {
                self.begin_reload(ctx, tab);
            }
        }

        // 1e. Confirmed reload result (SAVE-06): replace the tab's doc in place
        // through Doc::reset_for_reload (cancel save, drop journal, re-detect).
        if let Some(pending) = &self.pending_reload
            && let Ok((generation, _path, result)) = pending.rx.try_recv()
        {
            let (tab, reload_gen) = (pending.tab, pending.generation);
            self.pending_reload = None;
            if generation == reload_gen
                && let Some(idx) = self.tab_index(tab)
            {
                match result {
                    Ok(opened) => {
                        let ctx_r = ctx.clone();
                        if let Some(doc) = self.tabs[idx].doc.as_mut() {
                            doc.reset_for_reload(
                                opened,
                                reload_gen,
                                Box::new(move || ctx_r.request_repaint()),
                            );
                        }
                        if idx == self.active {
                            self.status.show("Reloaded from disk", Some(NOTICE_TTL));
                            ctx.request_repaint_after(NOTICE_TTL);
                        }
                    }
                    Err(e) => {
                        // The re-open failed: the doc keeps its previous content
                        // and the banner state is untouched.
                        if idx == self.active {
                            self.status.show_error(e.short_message());
                        }
                    }
                }
            }
        }

        // 1f. Save-conflict dialog result (SAVE-06): a save over an externally
        // changed file was intercepted before the save worker started.
        if let Some(pending) = &self.save_conflict
            && let Ok(choice) = pending.rx.try_recv()
        {
            let tab = pending.tab;
            self.save_conflict = None;
            if let Some(idx) = self.tab_index(tab) {
                // The save targeted that tab; make it active so the choice acts
                // on the right document.
                self.activate(idx);
                match choice {
                    SaveConflictChoice::SaveAnyway => {
                        // Rebase onto the external change (keeping the user's
                        // edits), then save. The WR-4 in-place identity backstop
                        // still applies inside the save worker.
                        let adopted = self.active_doc_mut().map(|doc| {
                            let ctx_a = ctx.clone();
                            doc.adopt_external(Box::new(move || ctx_a.request_repaint()))
                        });
                        match adopted {
                            Some(Ok(())) => {
                                if let Some(p) = self.active_doc().and_then(|d| d.path.clone()) {
                                    self.begin_save_to(ctx, p);
                                }
                            }
                            Some(Err(e)) => self.status.show_error(e),
                            None => {}
                        }
                    }
                    SaveConflictChoice::ReloadFirst => {
                        // The save is NOT performed; reload instead
                        // (confirm-if-dirty, then re-open).
                        self.request_reload(ctx, self.active);
                    }
                    SaveConflictChoice::SaveAs => self.trigger_save_as(ctx),
                    SaveConflictChoice::Cancel => {}
                }
            }
        }

        // 2. Per-tab open worker results (05-02): every tab's open is drained.
        for idx in 0..self.tabs.len() {
            self.drain_tab_open(ctx, idx);
        }

        // 3-5. Background workers of ALL tabs (indexer, copy, save) are drained
        // every frame (05-02); status messages follow the active tab, except
        // terminal save failures, which surface as "{tab name}: {error}".
        for idx in 0..self.tabs.len() {
            let mut close_after = false;
            let Some(tab_id) = self.tabs.get(idx).map(|t| t.id) else {
                continue;
            };
            {
                let Some(doc) = self.tabs.get_mut(idx).and_then(|t| t.doc.as_mut()) else {
                    continue;
                };
                let is_active = idx == self.active;
                let tab_name = doc.name.clone();

                // 3. Background line indexer messages.
                let mut msgs = Vec::new();
                if let Some(job) = &doc.index_job {
                    while let Ok(m) = job.rx.try_recv() {
                        msgs.push(m);
                    }
                }
                for m in msgs {
                    if let Some(err) = doc.handle_index_msg(m) {
                        doc.frozen = true;
                        if is_active {
                            self.status.show_error(err);
                        }
                    }
                }

                // 4. Copy worker messages.
                let mut cmsgs = Vec::new();
                if let Some(job) = &doc.copy_job {
                    while let Ok(m) = job.rx.try_recv() {
                        cmsgs.push(m);
                    }
                }
                for m in cmsgs {
                    if let CopyMsg::Progress { done, total, .. } = &m {
                        doc.copying_label = Some(format!(
                            "Copying {} of {}",
                            copy_size_text(*done),
                            copy_size_text(*total)
                        ));
                        continue;
                    }
                    if let Some(res) = doc.handle_copy_msg(m) {
                        doc.copying_label = None;
                        let cut_range = doc.active_cut_range.take();
                        match res {
                            Ok(text) => {
                                ctx.copy_text(text);
                                if let Some(r) = cut_range
                                    && let Err(e) = doc.apply_edit(r, &[], EditOrigin::Text, false)
                                {
                                    doc.frozen = true;
                                    if is_active {
                                        self.status.show_error(e.to_string());
                                    }
                                }
                            }
                            Err(e) => {
                                if is_active {
                                    self.status.show_error(e);
                                }
                            }
                        }
                    } else {
                        doc.copying_label = None;
                        doc.active_cut_range = None;
                    }
                }

                // 5. Save worker messages (D-04): throttled progress, then the
                // terminal outcome (clean state + preserved undo on success).
                let mut smsgs = Vec::new();
                if let Some(job) = &doc.save_job {
                    while let Ok(m) = job.rx.try_recv() {
                        smsgs.push(m);
                    }
                }
                for m in smsgs {
                    if let SaveMsg::Progress { done, total, .. } = &m {
                        doc.saving_label = Some(status::saving_pct_text(*done, *total));
                        continue;
                    }
                    let ctx_save = ctx.clone();
                    let notify: Box<dyn Fn() + Send> = Box::new(move || ctx_save.request_repaint());
                    if let Some(outcome) = doc.handle_save_msg(m, notify) {
                        doc.saving_label = None;
                        // Close-with-prompt flow (05-02): the SavingThenClose tab
                        // closes on a terminal Saved outcome and stays open on
                        // Cancelled/Failed (the status already shows the outcome).
                        if let Some(ClosePrompt::SavingThenClose { tab }) = self.close_prompt
                            && tab == tab_id
                        {
                            match &outcome {
                                SaveOutcome::Saved | SaveOutcome::SavedWithWarning(_) => {
                                    self.close_prompt = None;
                                    close_after = true;
                                }
                                SaveOutcome::Cancelled | SaveOutcome::Failed(_) => {
                                    self.close_prompt = None;
                                }
                            }
                        }
                        match outcome {
                            SaveOutcome::Saved => {
                                if is_active {
                                    self.status.show("Saved", Some(NOTICE_TTL));
                                    ctx.request_repaint_after(NOTICE_TTL);
                                }
                            }
                            SaveOutcome::SavedWithWarning(w) => {
                                if is_active {
                                    self.status.show_error(w);
                                } else {
                                    self.status.show_error(format!("{tab_name}: {w}"));
                                }
                            }
                            SaveOutcome::Cancelled => {
                                if is_active {
                                    self.status.show("Save cancelled", Some(NOTICE_TTL));
                                    ctx.request_repaint_after(NOTICE_TTL);
                                }
                            }
                            SaveOutcome::Failed(e) => {
                                if is_active {
                                    self.status.show_error(e);
                                } else {
                                    self.status.show_error(format!("{tab_name}: {e}"));
                                }
                            }
                        }
                    }
                }
            }
            if close_after {
                self.close_tab(idx);
            }
        }
    }

    /// Drains one tab's pending open worker (05-02). Stale generations are dropped;
    /// a success installs the doc (replaying a recovery session when this tab owns
    /// one, WR-1); a failure drops the tab and surfaces the error.
    fn drain_tab_open(&mut self, ctx: &egui::Context, idx: usize) {
        let Some(pending) = self.tabs.get_mut(idx).and_then(|t| t.pending_open.take()) else {
            return;
        };
        let Ok((generation, _path, result)) = pending.rx.try_recv() else {
            // Worker still running: keep the pending open for the next frame.
            if let Some(tab) = self.tabs.get_mut(idx) {
                tab.pending_open = Some(pending);
            }
            return;
        };
        let Some(tab_id) = self.tabs.get(idx).map(|t| t.id) else {
            return;
        };
        if generation != pending.generation {
            // Stale result for a superseded generation: drop it, tab untouched.
            return;
        }
        match result {
            Ok(opened) => {
                self.open_error = None;
                if idx == self.active {
                    self.status.clear();
                }
                let ctx_c = ctx.clone();
                let mut doc = Doc::new(
                    opened,
                    generation,
                    Box::new(move || ctx_c.request_repaint()),
                );
                if doc.wrap_auto_disabled && idx == self.active {
                    self.status
                        .show("Word wrap off for large files", Some(NOTICE_TTL));
                    ctx.request_repaint_after(NOTICE_TTL);
                }
                // Crash recovery (D-11, 05-02): replay journaled edits into the
                // freshly opened document of the tab that owns the pending replay.
                // WR-1: the journal file is deleted only after every record applied;
                // a partial replay keeps it as a manual fallback; a path mismatch
                // re-surfaces the session in the banner.
                if self.replay_tab == Some(tab_id) {
                    self.replay_tab = None;
                    if let Some(session) = self.pending_replay.take() {
                        if session.base_path.as_deref() == doc.path.as_deref() {
                            let total = session.records.len();
                            let n = doc.replay_journal(&session.records);
                            if idx == self.active {
                                self.status.show(
                                    format!(
                                        "Recovered {n} of {total} unsaved edit(s) \u{2014} review and save"
                                    ),
                                    Some(NOTICE_TTL),
                                );
                                ctx.request_repaint_after(NOTICE_TTL);
                            }
                            if n == total {
                                let _ = std::fs::remove_file(&session.journal_path);
                            }
                        } else {
                            self.recovery_sessions.push(session);
                        }
                    }
                }
                if let Some(tab) = self.tabs.get_mut(idx) {
                    tab.doc = Some(doc);
                }
            }
            Err(e) => {
                // WR-1: an open failure must not strand a pending replay â€”
                // put the session back so the banner offers it again.
                if self.replay_tab == Some(tab_id) {
                    self.replay_tab = None;
                    if let Some(session) = self.pending_replay.take() {
                        self.recovery_sessions.push(session);
                    }
                }
                // The tab never got a doc: drop it. With other tabs open the error
                // is a status message; as the only tab it becomes the central error.
                self.close_tab(idx);
                if self.tabs.is_empty() {
                    self.open_error = Some(e.message());
                } else {
                    self.status.show_error(e.short_message());
                }
            }
        }
    }
}

/// SAVE-06: whether saving this doc would overwrite externally changed disk
/// content and must offer the native conflict dialog. Pure for testability:
/// `probed` is the result of a fresh [`filesource::probe_identity`] (or a mock).
///
/// - No path (Untitled) -> never prompts.
/// - A detected, unhandled [`Doc::external_change`] -> prompts.
/// - A fresh probe differing from the accepted identity -> prompts (Ignore does
///   NOT authorize an overwrite: acknowledging a banner is not consent).
/// - Gone / transient Io errors -> never prompt (a gone doc cannot save in place
///   at all; an Io error is transient and must not block a save).
fn save_needs_conflict_prompt(
    has_path: bool,
    external_change: Option<FileIdentity>,
    accepted: Option<FileIdentity>,
    probed: &Result<FileIdentity, ProbeError>,
) -> bool {
    if !has_path {
        return false;
    }
    if external_change.is_some() {
        return true;
    }
    match probed {
        Ok(id) => accepted.is_some_and(|a| *id != a),
        Err(_) => false,
    }
}

/// File > Save enable condition (SAVE-06/07): a doc exists, is dirty, no save is
/// in flight, and in-place saving is allowed (the file is not gone). Pure for
/// testability.
fn save_menu_enabled(
    has_doc: bool,
    is_dirty: bool,
    save_in_progress: bool,
    path_gone: bool,
) -> bool {
    has_doc && is_dirty && !save_in_progress && !path_gone
}

fn prev_char_start(src: &dyn TextSource, off: u64) -> u64 {
    if off == 0 {
        return 0;
    }
    let back = off.min(4);
    let start = off - back;
    let Ok(bytes) = read_clamped(src, start, back as usize) else {
        return off - 1;
    };
    // Handle CRLF as a single Backspace step.
    if bytes.len() >= 2 && bytes[bytes.len() - 2] == b'\r' && bytes[bytes.len() - 1] == b'\n' {
        return off - 2;
    }
    let mut i = bytes.len() - 1;
    while i > 0 && (bytes[i] & 0xC0) == 0x80 {
        i -= 1;
    }
    start + i as u64
}

fn next_char_end(src: &dyn TextSource, off: u64) -> u64 {
    let len = src.len();
    if off >= len {
        return len;
    }
    let Ok(bytes) = read_clamped(src, off, 4) else {
        return (off + 1).min(len);
    };
    if bytes.len() >= 2 && bytes[0] == b'\r' && bytes[1] == b'\n' {
        return (off + 2).min(len);
    }
    if let Some(chunk) = bytes.utf8_chunks().next()
        && let Some(c) = chunk.valid().chars().next()
    {
        return (off + c.len_utf8() as u64).min(len);
    }
    (off + 1).min(len)
}

fn truncate_middle(name: &str, max_chars: usize) -> String {
    let count = name.chars().count();
    if count <= max_chars || max_chars < 5 {
        return name.to_owned();
    }
    let keep = max_chars - 1;
    let left = keep / 2;
    let right = keep - left;
    let head: String = name.chars().take(left).collect();
    let tail: String = name.chars().skip(count - right).collect();
    format!("{head}\u{2026}{tail}")
}

impl eframe::App for WhimApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.clock.on_frame(&ctx);
        self.status.poll();
        self.drain_workers(&ctx);

        // SAVE-06/07: external-change polling. Every tab's doc probes its file's
        // metadata at most every 2 s (the throttle lives in Doc::poll_change, so
        // this is one syscall per tab per 2 s — never a whole-file read); a
        // window-focus edge forces an immediate probe of every doc.
        let focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        if focused && !self.was_focused {
            for tab in &mut self.tabs {
                if let Some(doc) = tab.doc.as_mut() {
                    doc.touch_poll();
                }
            }
        }
        self.was_focused = focused;
        let now = Instant::now();
        let active_idx = self.active;
        for idx in 0..self.tabs.len() {
            let Some(doc) = self.tabs.get_mut(idx).and_then(|t| t.doc.as_mut()) else {
                continue;
            };
            let was_gone = doc.path_gone;
            let result = doc.poll_change(now);
            if idx != active_idx {
                continue;
            }
            match result {
                PollResult::Gone => {
                    // SAVE-07: persistent, recoverable error — the buffer, undo
                    // history and journal stay in memory; the piece table is NEVER
                    // cleared so Save As can still evacuate it.
                    let path = doc
                        .path
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default();
                    self.status.show_error(format!("File unavailable: {path}"));
                    // Freeze only if the buffer can no longer be read at all;
                    // otherwise the view keeps rendering what it can.
                    if read_clamped(&doc.buffer, 0, 1).is_err() {
                        doc.frozen = true;
                    }
                }
                PollResult::Unchanged if was_gone => {
                    // The path is valid again: re-enable in-place Save.
                    self.status.show(
                        "Path available again \u{2014} save or reload",
                        Some(NOTICE_TTL),
                    );
                    ctx.request_repaint_after(NOTICE_TTL);
                }
                _ => {}
            }
        }

        // Drag & drop (OPEN-02, D-15, 05-02): take path() only, never .bytes();
        // EVERY dropped file opens in its own new tab.
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        for path in dropped {
            self.add_opening_tab(&ctx, path);
        }

        // Global shortcuts.
        let new_sc = KeyboardShortcut::new(Modifiers::COMMAND, Key::N);
        let new_tab_sc = KeyboardShortcut::new(Modifiers::COMMAND, Key::T);
        let close_sc = KeyboardShortcut::new(Modifiers::COMMAND, Key::W);
        let quit_sc = KeyboardShortcut::new(Modifiers::COMMAND, Key::Q);
        let open_sc = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);
        let save_sc = KeyboardShortcut::new(Modifiers::COMMAND, Key::S);
        let save_as_sc = KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::S);
        let undo_sc = KeyboardShortcut::new(Modifiers::COMMAND, Key::Z);
        let redo_sc = KeyboardShortcut::new(Modifiers::COMMAND, Key::Y);
        let redo_shift_sc = KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
        let cut_sc = KeyboardShortcut::new(Modifiers::COMMAND, Key::X);
        let copy_sc = KeyboardShortcut::new(Modifiers::COMMAND, Key::C);
        let paste_sc = KeyboardShortcut::new(Modifiers::COMMAND, Key::V);
        let select_all_sc = KeyboardShortcut::new(Modifiers::COMMAND, Key::A);
        let goto_sc = KeyboardShortcut::new(Modifiers::COMMAND, Key::G);
        let hex_sc = KeyboardShortcut::new(Modifiers::COMMAND, Key::H);
        let wrap_sc = KeyboardShortcut::new(Modifiers::ALT, Key::Z);

        if ui.input_mut(|i| i.consume_shortcut(&quit_sc)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if ui.input_mut(|i| i.consume_shortcut(&new_sc)) {
            self.new_tab();
        }
        if ui.input_mut(|i| i.consume_shortcut(&new_tab_sc)) {
            // Ctrl+T (05-02, OPEN-01): new Untitled tab after the active one.
            self.add_tab();
        }
        if ui.input_mut(|i| i.consume_shortcut(&close_sc)) {
            // Ctrl+W (05-02): close the active tab through the prompt flow.
            self.request_close(&ctx, self.active);
        }
        if ui.input_mut(|i| i.consume_shortcut(&open_sc)) && self.pending_dialog.is_none() {
            self.pending_dialog = Some(open_dialog_worker(ctx.clone(), self.last_dir.clone()));
        }
        if self.active_doc().is_some() {
            if ui.input_mut(|i| i.consume_shortcut(&save_sc)) {
                self.trigger_save(&ctx);
            }
            if ui.input_mut(|i| i.consume_shortcut(&save_as_sc)) {
                self.trigger_save_as(&ctx);
            }
            if ui.input_mut(|i| i.consume_shortcut(&goto_sc)) {
                self.goto_visible = true;
                self.goto_just_opened = true;
            }
            if ui.input_mut(|i| i.consume_shortcut(&hex_sc))
                && let Some(doc) = self.active_doc_mut()
            {
                doc.toggle_mode();
            }
            if ui.input_mut(|i| i.consume_shortcut(&wrap_sc))
                && let Some(doc) = self.active_doc_mut()
            {
                doc.text_view.wrap = !doc.text_view.wrap;
                if doc.text_view.wrap && doc.len() > LARGE_WRAP_LIMIT {
                    self.status
                        .show("Word wrap off for large files", Some(NOTICE_TTL));
                    ctx.request_repaint_after(NOTICE_TTL);
                }
            }
            if !self.goto_visible && !self.copy_dialog.shown() && !self.show_about {
                if ui.input_mut(|i| {
                    i.consume_shortcut(&redo_shift_sc) || i.consume_shortcut(&redo_sc)
                }) && let Some(doc) = self.active_doc_mut()
                    && doc.redo()
                {
                    let _ = doc
                        .text_view
                        .ensure_caret_visible(&doc.buffer, doc.sel.head);
                }
                if ui.input_mut(|i| i.consume_shortcut(&undo_sc))
                    && let Some(doc) = self.active_doc_mut()
                    && doc.undo()
                {
                    let _ = doc
                        .text_view
                        .ensure_caret_visible(&doc.buffer, doc.sel.head);
                }
                if ui.input_mut(|i| i.consume_shortcut(&copy_sc)) {
                    self.trigger_copy(&ctx);
                }
                if ui.input_mut(|i| i.consume_shortcut(&cut_sc)) {
                    self.trigger_cut(&ctx);
                }
            }
        }

        // Esc priority (D-12): Go-to box > copy dialog > About > cancel save > cancel
        // copy > cancel indexing.
        if !self.copy_dialog.shown() && ctx.input(|i| i.key_pressed(Key::Escape)) {
            if self.goto_visible {
                self.goto_visible = false;
            } else if self.show_about {
                self.show_about = false;
            } else if let Some(doc) = self.active_doc_mut() {
                if doc.save_job.is_some() {
                    doc.cancel_save();
                } else if doc.copy_job.is_some() {
                    doc.cancel_copy();
                    doc.copying_label = None;
                } else if doc.index_job.is_some() {
                    doc.cancel_index();
                }
            }
        }

        let new_text = ctx.format_shortcut(&new_sc);
        let open_text = ctx.format_shortcut(&open_sc);
        let save_text = ctx.format_shortcut(&save_sc);
        let save_as_text = ctx.format_shortcut(&save_as_sc);
        let quit_text = ctx.format_shortcut(&quit_sc);
        let undo_text = ctx.format_shortcut(&undo_sc);
        let redo_text = ctx.format_shortcut(&redo_sc);
        let cut_text_sc = ctx.format_shortcut(&cut_sc);
        let copy_text_sc = ctx.format_shortcut(&copy_sc);
        let paste_text_sc = ctx.format_shortcut(&paste_sc);
        let select_all_text = ctx.format_shortcut(&select_all_sc);
        let goto_text = ctx.format_shortcut(&goto_sc);
        let hex_text = ctx.format_shortcut(&hex_sc);
        let wrap_text = ctx.format_shortcut(&wrap_sc);

        // Menu bar (24 pt).
        egui::Panel::top("menu")
            .exact_size(24.0)
            .frame(
                egui::Frame::NONE
                    .fill(theme::SECONDARY)
                    .inner_margin(egui::Margin::symmetric(8, 0)),
            )
            .show(ui, |ui| {
                egui::MenuBar::new().ui(ui, |ui| {
                    ui.menu_button("File", |ui| {
                        if ui
                            .add(egui::Button::new("New").shortcut_text(new_text))
                            .clicked()
                        {
                            self.new_tab();
                            ui.close();
                        }
                        if ui
                            .add(egui::Button::new("Open...").shortcut_text(open_text))
                            .clicked()
                        {
                            if self.pending_dialog.is_none() {
                                self.pending_dialog =
                                    Some(open_dialog_worker(ctx.clone(), self.last_dir.clone()));
                            }
                            ui.close();
                        }
                        let save_enabled = self
                            .active_doc()
                            .map(|d| {
                                save_menu_enabled(
                                    true,
                                    d.is_dirty(),
                                    d.save_in_progress(),
                                    d.path_gone,
                                )
                            })
                            .unwrap_or(false);
                        // SAVE-07: explain why in-place Save is unavailable while
                        // the file is gone (Save As can still evacuate the buffer).
                        let path_gone = self.active_doc().is_some_and(|d| d.path_gone);
                        let save_resp = ui.add_enabled(
                            save_enabled,
                            egui::Button::new("Save").shortcut_text(save_text),
                        );
                        let save_resp = if path_gone {
                            save_resp.on_disabled_hover_text(
                                "File is no longer at its path \u{2014} use Save As to keep your work",
                            )
                        } else {
                            save_resp
                        };
                        if save_resp.clicked() {
                            self.trigger_save(&ctx);
                            ui.close();
                        }
                        // Save As stays ENABLED while path_gone: the open handle
                        // survives unlink on Windows/Unix, so the snapshot can
                        // usually still be streamed to a new location (SAVE-07).
                        let save_as_enabled = self.active_doc().is_some();
                        if ui
                            .add_enabled(
                                save_as_enabled,
                                egui::Button::new("Save As...").shortcut_text(save_as_text),
                            )
                            .clicked()
                        {
                            self.trigger_save_as(&ctx);
                            ui.close();
                        }
                        ui.separator();
                        if ui
                            .add(egui::Button::new("Quit").shortcut_text(quit_text))
                            .clicked()
                        {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    });
                    ui.menu_button("Edit", |ui| {
                        let (can_undo, can_redo, can_copy, can_cut, can_select_all) = self
                            .active_doc()
                            .map(|d| {
                                (
                                    d.undo.can_undo() && !d.frozen,
                                    d.undo.can_redo() && !d.frozen,
                                    !d.sel.is_empty() && !d.frozen,
                                    d.mode == ViewMode::Text && !d.sel.is_empty() && !d.frozen,
                                    !d.frozen,
                                )
                            })
                            .unwrap_or((false, false, false, false, false));
                        if ui
                            .add_enabled(
                                can_undo,
                                egui::Button::new("Undo").shortcut_text(undo_text),
                            )
                            .clicked()
                        {
                            if let Some(doc) = self.active_doc_mut()
                                && doc.undo()
                            {
                                let _ = doc
                                    .text_view
                                    .ensure_caret_visible(&doc.buffer, doc.sel.head);
                            }
                            ui.close();
                        }
                        if ui
                            .add_enabled(
                                can_redo,
                                egui::Button::new("Redo").shortcut_text(redo_text),
                            )
                            .clicked()
                        {
                            if let Some(doc) = self.active_doc_mut()
                                && doc.redo()
                            {
                                let _ = doc
                                    .text_view
                                    .ensure_caret_visible(&doc.buffer, doc.sel.head);
                            }
                            ui.close();
                        }
                        ui.separator();
                        if ui
                            .add_enabled(
                                can_cut,
                                egui::Button::new("Cut").shortcut_text(cut_text_sc),
                            )
                            .clicked()
                        {
                            self.trigger_cut(&ctx);
                            ui.close();
                        }
                        if ui
                            .add_enabled(
                                can_copy,
                                egui::Button::new("Copy").shortcut_text(copy_text_sc),
                            )
                            .clicked()
                        {
                            self.trigger_copy(&ctx);
                            ui.close();
                        }
                        ui.add_enabled(
                            false,
                            egui::Button::new("Paste").shortcut_text(paste_text_sc),
                        )
                        .on_disabled_hover_text("Use Ctrl+V / Cmd+V in the editor");
                        ui.separator();
                        if ui
                            .add_enabled(
                                can_select_all,
                                egui::Button::new("Select All").shortcut_text(select_all_text),
                            )
                            .clicked()
                        {
                            if let Some(doc) = self.active_doc_mut() {
                                doc.sel = Selection::select_all(doc.len());
                            }
                            ui.close();
                        }
                    });
                    ui.menu_button("View", |ui| {
                        let has_doc = self.active_doc().is_some();
                        let (wrap_on, ln_on, hex_on) = self
                            .active_doc()
                            .map(|d| {
                                (
                                    d.text_view.wrap,
                                    d.text_view.line_numbers,
                                    d.mode == ViewMode::Hex,
                                )
                            })
                            .unwrap_or((true, true, false));
                        let wrap_lbl = if wrap_on {
                            "\u{2713} Word wrap"
                        } else {
                            "   Word wrap"
                        };
                        if ui
                            .add_enabled(
                                has_doc && !hex_on,
                                egui::Button::new(wrap_lbl).shortcut_text(wrap_text),
                            )
                            .clicked()
                        {
                            if let Some(doc) = self.active_doc_mut() {
                                doc.text_view.wrap = !doc.text_view.wrap;
                            }
                            ui.close();
                        }
                        let ln_lbl = if ln_on {
                            "\u{2713} Line numbers"
                        } else {
                            "   Line numbers"
                        };
                        if ui
                            .add_enabled(has_doc && !hex_on, egui::Button::new(ln_lbl))
                            .clicked()
                        {
                            if let Some(doc) = self.active_doc_mut() {
                                doc.text_view.line_numbers = !doc.text_view.line_numbers;
                            }
                            ui.close();
                        }
                        let hex_lbl = if hex_on {
                            "\u{2713} Hex view"
                        } else {
                            "   Hex view"
                        };
                        if ui
                            .add_enabled(
                                has_doc,
                                egui::Button::new(hex_lbl).shortcut_text(hex_text),
                            )
                            .clicked()
                        {
                            if let Some(doc) = self.active_doc_mut() {
                                doc.toggle_mode();
                            }
                            ui.close();
                        }
                        ui.separator();
                        if ui
                            .add_enabled(
                                has_doc,
                                egui::Button::new("Go to...").shortcut_text(goto_text),
                            )
                            .clicked()
                        {
                            self.goto_visible = true;
                            self.goto_just_opened = true;
                            ui.close();
                        }
                    });
                    ui.menu_button("Help", |ui| {
                        if ui.button("About Whim").clicked() {
                            self.show_about = true;
                            ui.close();
                        }
                    });
                });
            });

        // Tab strip (24 pt, UI-SPEC D-08/D-11, 05-02 OPEN-01): visible when at
        // least one tab is open; `â€¢` dirty prefix, `Ã—` close button on hover/active,
        // accent underline on the active tab, horizontal scroll on overflow.
        // Virtualization budget: one label-button + one close button per tab and no
        // per-tab layout caches, so hundreds of tabs stay responsive; the labels are
        // the only per-tab cost.
        if !self.tabs.is_empty() {
            let mut activate_idx = None;
            let mut close_idx = None;
            egui::Panel::top("tabs")
                .exact_size(theme::TAB_H)
                .frame(
                    egui::Frame::NONE
                        .fill(theme::SECONDARY)
                        .inner_margin(egui::Margin::symmetric(8, 0)),
                )
                .show(ui, |ui| {
                    egui::ScrollArea::horizontal()
                        .id_salt("tab_strip")
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                for (i, tab) in self.tabs.iter().enumerate() {
                                    let is_active = i == self.active;
                                    let (title, color, full_path) = match &tab.doc {
                                        Some(doc) => {
                                            let base = truncate_middle(&doc.name, 30);
                                            let title = if doc.is_dirty() {
                                                format!("\u{2022} {base}")
                                            } else {
                                                base
                                            };
                                            let path = doc
                                                .path
                                                .as_ref()
                                                .map(|p| p.display().to_string())
                                                .unwrap_or_else(|| doc.name.clone());
                                            (
                                                title,
                                                if is_active { theme::TEXT } else { theme::MUTED },
                                                path,
                                            )
                                        }
                                        // Still opening: `nameâ€¦` in MUTED until the
                                        // open worker lands.
                                        None => {
                                            let name = tab
                                                .pending_open
                                                .as_ref()
                                                .map(|p| {
                                                    truncate_middle(
                                                        &open::display_name(&p.path),
                                                        30,
                                                    )
                                                })
                                                .unwrap_or_else(|| "Untitled".to_owned());
                                            (format!("{name}\u{2026}"), theme::MUTED, String::new())
                                        }
                                    };
                                    let resp = ui.add(
                                        egui::Button::new(
                                            RichText::new(title).size(12.0).color(color),
                                        )
                                        .frame(false),
                                    );
                                    let resp = if full_path.is_empty() {
                                        resp
                                    } else {
                                        resp.on_hover_text(full_path)
                                    };
                                    if is_active {
                                        let r = resp.rect;
                                        ui.painter().line_segment(
                                            [
                                                egui::pos2(r.left(), r.bottom() + 2.0),
                                                egui::pos2(r.right(), r.bottom() + 2.0),
                                            ],
                                            Stroke::new(2.0, theme::ACCENT),
                                        );
                                    }
                                    if resp.clicked() {
                                        activate_idx = Some(i);
                                    }
                                    if resp.clicked_by(egui::PointerButton::Middle) {
                                        close_idx = Some(i);
                                    }
                                    if resp.hovered() || is_active {
                                        let x = ui.add(
                                            egui::Button::new(
                                                RichText::new("\u{d7}")
                                                    .size(12.0)
                                                    .color(theme::MUTED),
                                            )
                                            .frame(false),
                                        );
                                        if x.clicked() {
                                            close_idx = Some(i);
                                        }
                                    }
                                }
                            });
                        });
                });
            if let Some(i) = activate_idx {
                self.activate(i);
            }
            if let Some(i) = close_idx {
                self.request_close(&ctx, i);
            }
        }

        // Recovery banner (D-11, SAVE-09): leftover journals from a crash offer
        // Recover (replay edits, doc stays dirty) or Discard (delete the journal).
        if let Some(session) = self.recovery_sessions.first() {
            let banner_name = session
                .base_path
                .as_ref()
                .map(|p| open::display_name(p))
                .unwrap_or_else(|| "Untitled".to_owned());
            let mut recover = false;
            let mut discard = false;
            egui::Panel::top("recovery_banner")
                .exact_size(theme::BANNER_H)
                .frame(
                    egui::Frame::NONE
                        .fill(theme::SECONDARY)
                        .inner_margin(egui::Margin::symmetric(12, 0)),
                )
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.label(
                            RichText::new(format!("Unsaved edits found for {banner_name}."))
                                .size(12.0)
                                .color(theme::TEXT),
                        );
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Recover").size(12.0).color(theme::ACCENT),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            recover = true;
                        }
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Discard").size(12.0).color(theme::MUTED),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            discard = true;
                        }
                    });
                });
            if discard {
                let s = self.recovery_sessions.remove(0);
                let _ = std::fs::remove_file(&s.journal_path);
            } else if recover {
                // 05-02: recovery opens into its OWN tab (the base file or a new
                // Untitled); the current doc â€” even a dirty one â€” is never replaced,
                // so the old WR-6 "save or close the current document first" guard
                // is gone.
                let s = self.recovery_sessions.remove(0);
                self.start_recovery(&ctx, s);
            }
        }

        // Binary-file banner (24 pt, D-10, HEX-05): never auto-switches.
        let show_binary_banner = self
            .active_doc()
            .is_some_and(|d| d.binary && !d.binary_banner_dismissed && d.mode == ViewMode::Text);
        if show_binary_banner {
            let mut switch_hex = false;
            let mut dismiss = false;
            egui::Panel::top("binary_banner")
                .exact_size(theme::BANNER_H)
                .frame(
                    egui::Frame::NONE
                        .fill(theme::SECONDARY)
                        .inner_margin(egui::Margin::symmetric(12, 0)),
                )
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.label(
                            RichText::new("This looks like a binary file.")
                                .size(12.0)
                                .color(theme::TEXT),
                        );
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("View as hex").size(12.0).color(theme::ACCENT),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            switch_hex = true;
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("\u{2715}").size(12.0).color(theme::MUTED),
                                    )
                                    .frame(false),
                                )
                                .clicked()
                            {
                                dismiss = true;
                            }
                        });
                    });
                });
            if let Some(doc) = self.active_doc_mut() {
                if switch_hex {
                    doc.toggle_mode();
                    doc.binary_banner_dismissed = true;
                } else if dismiss {
                    doc.binary_banner_dismissed = true;
                }
            }
        }

        // File-change banner (SAVE-06, UI-SPEC): the ACTIVE doc detected an
        // external change on disk. The state lives on the Doc, so switching tabs
        // reveals (or hides) it; any action clears it.
        if self
            .active_doc()
            .is_some_and(|d| d.external_change.is_some())
        {
            let mut banner_action = None;
            egui::Panel::top("file_change_banner")
                .exact_size(theme::BANNER_H)
                .frame(
                    egui::Frame::NONE
                        .fill(theme::SECONDARY)
                        .inner_margin(egui::Margin::symmetric(12, 0)),
                )
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.label(
                            RichText::new("File changed on disk.")
                                .size(12.0)
                                .color(theme::TEXT),
                        );
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Reload").size(12.0).color(theme::ACCENT),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            banner_action = Some(0);
                        }
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Keep editing").size(12.0).color(theme::MUTED),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            banner_action = Some(1);
                        }
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Ignore").size(12.0).color(theme::MUTED),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            banner_action = Some(2);
                        }
                    });
                });
            if let Some(action) = banner_action {
                match action {
                    0 => {
                        // Reload: confirm first when dirty, silent when clean.
                        self.request_reload(&ctx, self.active);
                    }
                    1 => {
                        // Keep editing: rebase onto the new content, keeping the
                        // user's edits at their recorded offsets.
                        if let Some(doc) = self.active_doc_mut() {
                            let ctx_k = ctx.clone();
                            match doc.adopt_external(Box::new(move || ctx_k.request_repaint())) {
                                Ok(()) => {
                                    self.status.show(
                                        "Kept your edits; unedited regions now match the file on disk",
                                        Some(NOTICE_TTL),
                                    );
                                    ctx.request_repaint_after(NOTICE_TTL);
                                }
                                Err(e) => self.status.show_error(e),
                            }
                        }
                    }
                    _ => {
                        // Ignore: record the identity so this change does not
                        // re-banner; a further change re-triggers it.
                        if let Some(doc) = self.active_doc_mut() {
                            doc.ignore_external();
                        }
                    }
                }
            }
        }

        // Status bar (24 pt, D-16): progress labels follow the active doc (05-02).
        let (has_doc, line1, line_exact, col1, offset, len, encoding, eol, indexing_pct) =
            if let Some(doc) = self.active_doc() {
                let off = doc.current_top();
                let (ln0, ex) = doc
                    .index
                    .line_of(&doc.buffer, off)
                    .unwrap_or((0, Exactness::Estimated));
                let pct = if doc.index_job.is_some() && !doc.index.is_complete() {
                    Some(doc.index.progress_pct())
                } else {
                    None
                };
                let enc = doc.encoding.label();
                (
                    true,
                    ln0.saturating_add(1),
                    ex,
                    1u64,
                    off,
                    doc.len(),
                    enc,
                    doc.eol,
                    pct,
                )
            } else {
                (
                    false,
                    1,
                    Exactness::Exact,
                    1,
                    0,
                    0,
                    "UTF-8",
                    EolKind::Unknown,
                    None,
                )
            };

        let copying_text = self.active_doc().and_then(|d| d.copying_label.as_deref());
        let saving_text = self.active_doc().and_then(|d| d.saving_label.as_deref());
        let convert_offer = self.active_doc().and_then(|d| d.convert_offer.as_deref());
        let status_action = egui::Panel::bottom("status")
            .exact_size(24.0)
            .frame(
                egui::Frame::NONE
                    .fill(theme::SECONDARY)
                    .inner_margin(egui::Margin::symmetric(8, 0)),
            )
            .show(ui, |ui| {
                let scx = StatusCtx {
                    has_doc,
                    line1,
                    line_exact,
                    col1,
                    offset,
                    len,
                    encoding,
                    eol,
                    indexing_pct,
                    copying_text,
                    saving_text,
                    transient: self.status.transient.as_ref(),
                    bench: self.bench,
                    startup_ms: self.clock.startup_ms(),
                    convert_offer,
                };
                status::render_status_bar(ui, &scx)
            })
            .inner;

        if let Some(doc) = self.active_doc_mut() {
            if status_action.cancel_indexing {
                doc.cancel_index();
            }
            if status_action.cancel_copy {
                doc.cancel_copy();
                doc.copying_label = None;
            }
            if status_action.cancel_saving {
                doc.cancel_save();
            }
        }

        // ---- 05-01 Task 7: encoding / EOL controls (ENC-02, ENC-03) ----
        if status_action.open_encoding_menu {
            self.encoding_menu_open = true;
            self.eol_menu_open = false;
        }
        if status_action.open_eol_menu {
            self.eol_menu_open = true;
            self.encoding_menu_open = false;
        }
        if status_action.convert_and_save
            && let Some((to, eol)) = self.active_doc().and_then(|d| d.convert_target)
        {
            let result = self.active_doc_mut().map(|doc| {
                let ctx_c = ctx.clone();
                doc.start_convert(to, eol, Box::new(move || ctx_c.request_repaint()))
            });
            match result {
                Some(Ok(())) => {
                    if let Some(doc) = self.active_doc_mut() {
                        doc.convert_offer = None;
                        doc.convert_target = None;
                        doc.saving_label = Some("Converting\u{2026}".to_owned());
                    }
                }
                Some(Err(e)) => self.status.show_error(e),
                None => {}
            }
        }

        let (cur_enc, cur_eol) = match self.active_doc() {
            Some(d) => (d.encoding, d.eol),
            None => (Encoding::Utf8, EolKind::Unknown),
        };

        if self.encoding_menu_open {
            let mut sel: Option<Encoding> = None;
            let mut def: Option<Encoding> = None;
            egui::Window::new("encoding_menu")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::LEFT_BOTTOM, vec2(8.0, -32.0))
                .open(&mut self.encoding_menu_open)
                .show(&ctx, |ui| {
                    for enc in Encoding::ALL {
                        if ui.selectable_label(enc == cur_enc, enc.label()).clicked() {
                            sel = Some(enc);
                        }
                    }
                    ui.separator();
                    if ui.button("Set as default").clicked() {
                        def = Some(cur_enc);
                    }
                });
            if let Some(enc) = sel {
                self.encoding_menu_open = false;
                if enc != cur_enc {
                    // Selecting offers a streaming rewrite from the file's current
                    // encoding to `enc`; the view updates when the conversion lands.
                    if let Some(doc) = self.active_doc_mut() {
                        doc.convert_offer = Some(format!("Convert & Save as {}", enc.label()));
                        doc.convert_target = Some((enc, None));
                    }
                    self.status.show(
                        format!(
                            "Selected {} â€” click Convert & Save to rewrite.",
                            enc.label()
                        ),
                        None,
                    );
                }
            }
            if let Some(enc) = def {
                self.encoding_menu_open = false;
                Config {
                    default_encoding: Some(enc.label().to_owned()),
                }
                .save();
                self.status
                    .show(format!("Default encoding set to {}", enc.label()), None);
            }
        }

        if self.eol_menu_open {
            let mut sel: Option<EolKind> = None;
            egui::Window::new("eol_menu")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::LEFT_BOTTOM, vec2(8.0, -32.0))
                .open(&mut self.eol_menu_open)
                .show(&ctx, |ui| {
                    for (kind, label) in [
                        (EolKind::Lf, "LF"),
                        (EolKind::Crlf, "CRLF"),
                        (EolKind::Cr, "CR"),
                    ] {
                        if ui.selectable_label(kind == cur_eol, label).clicked() {
                            sel = Some(kind);
                        }
                    }
                });
            if let Some(kind) = sel {
                self.eol_menu_open = false;
                if kind != cur_eol {
                    if let Some(doc) = self.active_doc_mut() {
                        doc.convert_offer = Some(format!(
                            "Convert & Save with {} line endings",
                            status::eol_label(kind)
                        ));
                        doc.convert_target = Some((cur_enc, Some(kind)));
                    }
                    self.status
                        .show("Click Convert & Save to rewrite line endings.", None);
                }
            }
        }

        // Central panel: TextView / HexView / error / empty state.
        let keys_blocked = self.show_about || self.goto_visible || self.copy_dialog.shown();
        let mut view_error: Option<String> = None;
        let mut font_notice: Option<&'static str> = None;
        let mut text_edits: Vec<TextEditIntent> = Vec::new();
        let mut hex_edits: Vec<HexEditIntent> = Vec::new();

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                if let Some(doc) = self.active_doc_mut() {
                    match doc.mode {
                        ViewMode::Text => {
                            let cx = TextViewCtx {
                                source: &doc.buffer,
                                index: &doc.index,
                                frozen: doc.frozen,
                                keys_blocked,
                                encoding: doc.encoding,
                            };
                            let out = doc.text_view.show(ui, &cx, &mut doc.sel);
                            if let Some(err) = out.error {
                                view_error = Some(err.to_string());
                            }
                            if let Some(n) = out.notice {
                                font_notice = Some(n);
                            }
                            text_edits = out.edits;
                        }
                        ViewMode::Hex => {
                            doc.hex_view.frozen = doc.frozen;
                            doc.hex_view.keys_blocked = keys_blocked;
                            let buf = &doc.buffer;
                            let mask_fn =
                                |start: u64, count: usize| buf.modified_mask(start, count);
                            let _ = doc.hex_view.show_with_modified(
                                ui,
                                buf,
                                &mut doc.sel,
                                Some(&mask_fn),
                            );
                            if let Some(err) = doc.hex_view.last_error.take() {
                                view_error = Some(err.to_string());
                            }
                            hex_edits = std::mem::take(&mut doc.hex_view.pending_edits);
                        }
                    }
                } else if let Some(err) = &self.open_error {
                    ui.centered_and_justified(|ui| {
                        ui.label(RichText::new(err).size(14.0).color(theme::DESTRUCTIVE));
                    });
                } else {
                    ui.vertical_centered(|ui| {
                        ui.add_space((ui.available_height() / 2.0 - 20.0).max(0.0));
                        ui.label(RichText::new("No file open").size(14.0).color(theme::TEXT));
                        ui.label(
                            RichText::new(
                                "Drop a file here, or choose File > Open (or File > New) to start.",
                            )
                            .size(14.0)
                            .color(theme::MUTED),
                        );
                    });
                }
            });

        // Edits collected while a save is in flight are dropped, not applied: the
        // save re-bases the buffer onto the saved file on success, so post-snapshot
        // edits could not survive it anyway (the save is cancellable via Esc).
        if self.active_doc().is_some_and(Doc::save_in_progress) {
            text_edits.clear();
            hex_edits.clear();
        }

        if !text_edits.is_empty() {
            self.apply_text_intents(&ctx, text_edits);
        }
        if !hex_edits.is_empty()
            && let Some(doc) = self.active_doc_mut()
        {
            for HexEditIntent::Overwrite { offset, byte } in hex_edits {
                if let Err(e) = doc.overwrite_byte(offset, byte) {
                    doc.frozen = true;
                    self.status.show_error(e.to_string());
                    break;
                }
            }
        }

        if let Some(err) = view_error {
            if let Some(doc) = self.active_doc_mut() {
                doc.frozen = true;
            }
            self.status.show_error(err);
        }
        if let Some(n) = font_notice {
            self.status.show(n, Some(NOTICE_TTL));
            ctx.request_repaint_after(NOTICE_TTL);
        }

        // One-time notice when the recovery journal cap (D-12) stops appends.
        if let Some(doc) = self.active_doc_mut()
            && doc.take_journal_capped_notice()
        {
            self.status.show(
                "Recovery journal is full; further edits won't be saved for recovery",
                Some(NOTICE_TTL),
            );
            ctx.request_repaint_after(NOTICE_TTL);
        }

        // Go-to box (Ctrl+G, D-11).
        if self.goto_visible && self.active_doc().is_some() {
            let (hex_mode, total_lines, doc_len) = self
                .active_doc()
                .map(|doc| {
                    (
                        doc.mode == ViewMode::Hex,
                        doc.index.total_lines(),
                        doc.len(),
                    )
                })
                .unwrap();
            let mut commit_jump = false;

            egui::Window::new("Go to")
                .title_bar(false)
                .collapsible(false)
                .resizable(false)
                .fixed_size(vec2(320.0, 0.0))
                .anchor(Align2::CENTER_TOP, vec2(0.0, 56.0))
                .frame(
                    egui::Frame::window(&ctx.global_style())
                        .fill(theme::SECONDARY)
                        .stroke(Stroke::new(1.0, theme::SEPARATOR))
                        .inner_margin(egui::Margin::same(10)),
                )
                .show(&ctx, |ui| {
                    let resp = ui.add_sized(
                        vec2(300.0, 24.0),
                        egui::TextEdit::singleline(&mut self.goto_input)
                            .font(egui::TextStyle::Monospace)
                            .hint_text(goto::hint(hex_mode)),
                    );
                    if self.goto_just_opened {
                        resp.request_focus();
                        self.goto_just_opened = false;
                    }
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        commit_jump = true;
                    }
                    let prev = goto::preview(&self.goto_input, hex_mode, doc_len, total_lines);
                    let color = if prev.valid || self.goto_input.trim().is_empty() {
                        theme::MUTED
                    } else {
                        theme::DESTRUCTIVE
                    };
                    let lbl = if self.goto_input.trim().is_empty() {
                        goto::hint(hex_mode).to_owned()
                    } else {
                        prev.text
                    };
                    ui.label(RichText::new(lbl).size(12.0).color(color));
                });

            if commit_jump && let Ok(target) = goto::parse_goto(&self.goto_input, hex_mode) {
                if let Some(doc) = self.active_doc_mut()
                    && let Ok(resolved) = goto::resolve(target, &doc.buffer, &doc.index)
                {
                    match doc.mode {
                        ViewMode::Text => {
                            let _ = doc.text_view.jump_to(&doc.buffer, resolved.offset);
                        }
                        ViewMode::Hex => {
                            doc.hex_view.jump_to(resolved.offset);
                        }
                    }
                    // Q8: if line jump happened before indexing completed, auto-re-anchor on Done.
                    if matches!(target, goto::GotoTarget::Line(_)) && !doc.index.is_complete() {
                        doc.pending_jump = Some(PendingJump {
                            target,
                            saved_scroll_epoch: doc.text_view.scroll_epoch,
                        });
                    } else {
                        doc.pending_jump = None;
                    }
                }
                self.goto_visible = false;
            }
        }

        // Copy/Cut/Paste confirmation / hard-cap dialog (D-14, D-06).
        if let Some(res) = confirm_copy_ui(&ctx, &mut self.copy_dialog) {
            let pending = self.pending_clip_op.take();
            if res == CopyResult::Copy
                && let Some(op) = pending
            {
                match op {
                    PendingClipboardOp::Copy(kind) => self.start_copy(&ctx, kind, None),
                    PendingClipboardOp::Cut(range) => {
                        self.start_copy(&ctx, CopyKind::Text, Some(range))
                    }
                    PendingClipboardOp::Paste(text) => {
                        if let Some(doc) = self.active_doc_mut() {
                            let range = doc.sel.range();
                            if let Err(e) =
                                doc.apply_edit(range, text.as_bytes(), EditOrigin::Text, false)
                            {
                                doc.frozen = true;
                                self.status.show_error(e.to_string());
                            } else {
                                let _ = doc
                                    .text_view
                                    .ensure_caret_visible(&doc.buffer, doc.sel.head);
                            }
                        }
                    }
                }
            }
        }

        // About dialog.
        if self.show_about {
            let mut open = true;
            egui::Window::new("About Whim")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(&ctx, |ui| {
                    ui.label(format!(
                        "Whim {} \u{2014} toolkit: egui 0.37 ({})",
                        env!("CARGO_PKG_VERSION"),
                        BACKEND
                    ));
                });
            self.show_about = open;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::StartupClock;
    use crate::open::open_blocking;
    use crate::testutil::TempDir;
    use std::sync::mpsc;
    use std::time::Instant;

    fn test_app() -> WhimApp {
        WhimApp::bare(StartupClock::new(Instant::now(), false), false)
    }

    #[test]
    fn add_tab_appends_after_active_and_activates() {
        let mut app = test_app();
        let a = app.add_tab();
        assert_eq!(a, 0);
        assert_eq!(app.active, 0);
        assert_eq!(app.tabs.len(), 1);
        // A new tab is appended after the active tab and activated (OPEN-01).
        let b = app.add_tab();
        assert_eq!(b, 1);
        assert_eq!(app.active, 1);
        assert_eq!(app.tabs.len(), 2);
        assert!(
            app.tabs[1]
                .doc
                .as_ref()
                .is_some_and(|d| d.name == "Untitled")
        );
        assert_eq!(app.tabs[0].id + 1, app.tabs[1].id);
        // No hard tab limit.
        for _ in 0..60 {
            app.add_tab();
        }
        assert_eq!(app.tabs.len(), 62);
    }

    #[test]
    fn close_tab_fixes_active_index() {
        let mut app = test_app();
        app.add_tab();
        app.add_tab();
        app.add_tab();
        assert_eq!(app.tabs.len(), 3);
        let middle_id = app.tabs[1].id;
        app.activate(1);
        assert_eq!(app.active, 1);
        // Closing a tab *before* the active one keeps active on the same doc.
        app.close_tab(0);
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.active, 0);
        assert_eq!(app.tabs[app.active].id, middle_id);
        // Closing the last tab falls back to the previous index.
        app.close_tab(1);
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.active, 0);
        // Closing the last remaining tab leaves the "No file open" state.
        app.close_tab(0);
        assert!(app.tabs.is_empty());
        assert_eq!(app.active, 0);
        assert!(app.active_doc().is_none());
        // Out-of-range closes are no-ops.
        app.close_tab(5);
        assert!(app.tabs.is_empty());
    }

    #[test]
    fn activate_clamps_out_of_range() {
        let mut app = test_app();
        app.add_tab();
        app.activate(99);
        assert_eq!(app.active, 0);
        app.activate(usize::MAX);
        assert_eq!(app.active, 0);
    }

    #[test]
    fn add_opening_tab_title_fallback_and_activation() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        let dir = TempDir::new();
        let path = dir.path().join("notes.txt");
        let idx = app.add_opening_tab(&ctx, path.clone());
        assert_eq!(idx, 0);
        assert_eq!(app.active, 0);
        let tab = &app.tabs[idx];
        assert!(tab.doc.is_none());
        let pending = tab.pending_open.as_ref().expect("pending open");
        assert_eq!(pending.path, path);
        assert_eq!(pending.generation, app.open_gen);
        // The tab label falls back to the opening path's display name.
        assert_eq!(open::display_name(&pending.path), "notes.txt");
        assert_eq!(app.last_dir.as_deref(), Some(dir.path()));
    }

    #[test]
    fn stale_open_generation_is_dropped() {
        let mut app = test_app();
        let dir = TempDir::new();
        let path = dir.file("s.txt", b"data\n");
        let (tx, rx) = mpsc::channel();
        app.tabs.push(Tab {
            id: app.next_tab_id,
            doc: None,
            pending_open: Some(PendingOpen {
                path: path.clone(),
                generation: 7,
                rx,
            }),
        });
        app.next_tab_id += 1;
        app.active = 0;
        let ctx = egui::Context::default();

        // A result from a stale generation leaves the tab untouched.
        let opened = open_blocking(&path).unwrap();
        tx.send((3, path.clone(), Ok(opened))).unwrap();
        app.drain_tab_open(&ctx, 0);
        assert!(
            app.tabs[0].doc.is_none(),
            "stale result must not install a doc"
        );
        assert!(app.tabs[0].pending_open.is_none());

        // A current-generation result installs the doc.
        let (tx2, rx2) = mpsc::channel();
        app.tabs[0].pending_open = Some(PendingOpen {
            path: path.clone(),
            generation: 7,
            rx: rx2,
        });
        let opened = open_blocking(&path).unwrap();
        tx2.send((7, path, Ok(opened))).unwrap();
        app.drain_tab_open(&ctx, 0);
        let doc = app.tabs[0].doc.as_ref().expect("doc installed");
        assert_eq!(doc.name, "s.txt");
        assert_eq!(doc.generation, 7);
    }

    #[test]
    fn open_failure_drops_tab_and_surfaces_status() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        let dir = TempDir::new();
        // A healthy tab so the failure surfaces as a status, not a central error.
        app.add_tab();
        let missing = dir.path().join("missing.txt");
        let idx = app.add_opening_tab(&ctx, missing);
        assert_eq!(idx, 1);
        // Wait for the open worker to deliver the failure.
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.tabs.len() > 1 && Instant::now() < deadline {
            app.drain_tab_open(&ctx, 1);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(app.tabs.len(), 1, "failed open drops its tab");
        assert!(app.status.transient.as_ref().is_some_and(|t| t.destructive));
    }

    #[test]
    fn close_tab_clears_prompt_and_replay_for_removed_tab() {
        let mut app = test_app();
        let (_tx, rx) = mpsc::channel();
        app.tabs.push(Tab {
            id: 42,
            doc: Some(Doc::new_empty(app.open_gen)),
            pending_open: None,
        });
        app.close_prompt = Some(ClosePrompt::Asking { tab: 42, rx });
        app.replay_tab = Some(42);
        app.pending_replay = Some(RecoveredSession {
            journal_path: PathBuf::from("nonexistent.journal"),
            base_path: None,
            file_len: 0,
            mtime: None,
            records: Vec::new(),
        });
        app.close_tab(0);
        assert!(app.close_prompt.is_none());
        assert!(app.replay_tab.is_none());
        // WR-1: the stranded session re-surfaces in the banner instead of being lost.
        assert_eq!(app.recovery_sessions.len(), 1);
    }

    // ---- 05-03: save-conflict interception + path-gone gating (SAVE-06/07) ----

    fn fid(len: u64) -> FileIdentity {
        FileIdentity {
            len,
            modified: None,
        }
    }

    #[test]
    fn save_needs_conflict_prompt_cases() {
        let a = fid(10);
        let b = fid(11);
        // No path (Untitled) -> never prompt.
        assert!(!save_needs_conflict_prompt(false, None, None, &Ok(a)));
        // Matching identity -> no prompt.
        assert!(!save_needs_conflict_prompt(true, None, Some(a), &Ok(a)));
        // Mismatching identity -> prompt.
        assert!(save_needs_conflict_prompt(true, None, Some(a), &Ok(b)));
        // A detected external change prompts even when the probe is unavailable.
        assert!(save_needs_conflict_prompt(
            true,
            Some(b),
            Some(a),
            &Err(ProbeError::Gone)
        ));
        // Transient Io errors never block a save.
        let io = Err(ProbeError::Io(std::io::Error::other("x")));
        assert!(!save_needs_conflict_prompt(true, None, Some(a), &io));
        // Unknown accepted identity (should not happen for path-backed docs).
        assert!(!save_needs_conflict_prompt(true, None, None, &Ok(a)));
    }

    #[test]
    fn save_menu_enabled_gating() {
        assert!(save_menu_enabled(true, true, false, false));
        assert!(!save_menu_enabled(true, false, false, false), "clean doc");
        assert!(!save_menu_enabled(true, true, true, false), "saving");
        assert!(!save_menu_enabled(true, true, false, true), "path gone");
        assert!(!save_menu_enabled(false, true, false, false), "no doc");
    }

    /// Pushes a real file-backed dirty doc as the only tab.
    fn push_dirty_file_tab(app: &mut WhimApp, path: &std::path::Path) {
        let opened = open_blocking(path).unwrap();
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        doc.journal_broken = true;
        doc.apply_edit(0..0, b"x", EditOrigin::Text, false).unwrap();
        app.tabs.push(Tab {
            id: app.next_tab_id,
            doc: Some(doc),
            pending_open: None,
        });
        app.next_tab_id += 1;
        app.active = 0;
    }

    #[test]
    fn trigger_save_noops_while_path_gone() {
        // SAVE-07: in-place Save is disabled while the file is gone — no save
        // job, no conflict dialog, no Save As dialog is spawned.
        let mut app = test_app();
        let ctx = egui::Context::default();
        let dir = TempDir::new();
        let path = dir.file("gone.txt", b"data\n");
        push_dirty_file_tab(&mut app, &path);
        app.tabs[0].doc.as_mut().unwrap().path_gone = true;

        app.trigger_save(&ctx);
        assert!(app.tabs[0].doc.as_ref().unwrap().save_job.is_none());
        assert!(app.save_conflict.is_none());
        assert!(app.pending_save_dialog.is_none());
    }

    #[test]
    fn trigger_save_proceeds_without_external_change() {
        // A matching probe goes straight to the save worker (no interception).
        let mut app = test_app();
        let ctx = egui::Context::default();
        let dir = TempDir::new();
        let path = dir.file("ok.txt", b"data\n");
        push_dirty_file_tab(&mut app, &path);

        app.trigger_save(&ctx);
        assert!(
            app.tabs[0].doc.as_ref().unwrap().save_job.is_some(),
            "clean probe -> straight to save"
        );
        assert!(app.save_conflict.is_none());
        app.tabs[0].doc.as_mut().unwrap().cancel_save();
    }

    #[test]
    fn close_tab_clears_reload_and_conflict_prompts() {
        let mut app = test_app();
        let (_tx1, rx1) = mpsc::channel::<Option<usize>>();
        let (_tx2, rx2) = mpsc::channel::<OpenResult>();
        let (_tx3, rx3) = mpsc::channel::<SaveConflictChoice>();
        app.tabs.push(Tab {
            id: 7,
            doc: Some(Doc::new_empty(app.open_gen)),
            pending_open: None,
        });
        app.reload_prompt = Some(ReloadPrompt { tab: 7, rx: rx1 });
        app.pending_reload = Some(PendingReload {
            tab: 7,
            generation: 1,
            rx: rx2,
        });
        app.save_conflict = Some(SaveConflictPending { tab: 7, rx: rx3 });
        app.close_tab(0);
        assert!(app.reload_prompt.is_none());
        assert!(app.pending_reload.is_none());
        assert!(app.save_conflict.is_none());
    }
}
