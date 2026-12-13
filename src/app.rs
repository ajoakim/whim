//! App shell: menu bar, tab strip, binary banner, Go-to box, dialogs, status bar and central view.

use crate::backend::BACKEND;
use crate::bench::{self, BenchMarks, BenchOptions, StartupClock, Workload};
use crate::clipboard::{self, ReadMsg};
use crate::config::{
    Config, DEFAULT_MARKDOWN_MARGIN_H, DEFAULT_MARKDOWN_MARGIN_V, MAX_MARKDOWN_MARGIN, SessionTab,
};
use crate::copy::{self, CopyKind, CopyMsg, CopyTier, spawn_copy};
use crate::dialogs::{
    CloseChoice, ConfirmRequest, CopyDialog, CopyResult, SaveConflictChoice, close_dialog_worker,
    confirm_copy_ui, confirm_dialog_worker, folder_dialog_worker, open_dialog_worker,
    save_conflict_dialog_worker, save_dialog_worker,
};
use crate::doc::{Doc, LARGE_WRAP_LIMIT, PendingJump, PollResult, SaveOutcome, ViewMode};
use crate::encoding::{self, Encoding};
use crate::filesource::{self, FileIdentity, ProbeError};
use crate::goto;
use crate::instance::Incoming;
use crate::journal::{RecoveredSession, journal_from_live_process, recovery_dir, scan_journals};
use crate::lineindex::Exactness;
use crate::markdown;
use crate::open::{self, OpenResult};
use crate::reveal;
use crate::save::SaveMsg;
use crate::search::{self, CompiledQuery, ScanConfig};
use crate::selection::Selection;
use crate::source::{EolKind, TextSource, read_clamped};
use crate::status::{self, Status, StatusCtx, copy_size_text};
use crate::table;
use crate::theme;
use crate::undo::EditOrigin;
use crate::view::foldertree::{FolderAction, FolderBrowser};
use crate::view::hexview::{self, HexEditIntent};
use crate::view::searchpanel::{self, SearchAction, SearchPanelCtx, SearchState};
use crate::view::textview::{TextEditIntent, TextViewCtx};
use eframe::egui::{
    self, Align, Align2, Key, KeyboardShortcut, Layout, Modifiers, RichText, Stroke, vec2,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

const NOTICE_TTL: Duration = Duration::from_secs(6);

/// Shown when an edit reaches a tab the user made read-only (Edit > Read-only).
const READ_ONLY_NOTICE: &str = "Read-only \u{2014} turn it off in Edit to make changes";

/// How long the Settings interface-scale slider must sit still before the whole
/// UI rescales. Zooming on every step would drag the control out from under the
/// pointer mid-drag, which is disorienting.
const UI_SCALE_SETTLE: Duration = Duration::from_millis(450);

/// Tallest the Settings body gets before it scrolls.
const SETTINGS_BODY_MAX_H: f32 = 360.0;
/// The Settings dialog is a fixed, modest size instead of growing to the window.
const SETTINGS_WINDOW_W: f32 = 640.0;
const SETTINGS_WINDOW_H: f32 = 460.0;

#[derive(Clone, Debug)]
enum PendingClipboardOp {
    Copy(CopyKind),
    Cut {
        range: std::ops::Range<u64>,
        kind: CopyKind,
    },
    Paste(String),
    /// Bytes parsed from a hex clipboard, applied with the same edit path as text.
    PasteBytes(Vec<u8>),
}

/// A file open in flight on a background worker (05-02): the result must carry the
/// same generation the worker was spawned with, or it is dropped as stale.
struct PendingOpen {
    path: PathBuf,
    generation: u64,
    /// A saved per-file encoding choice, applied once the doc is installed.
    forced_encoding: Option<Encoding>,
    rx: Receiver<OpenResult>,
}

/// One tab of the editor (05-02, OPEN-01): an optional document and/or an in-flight
/// open. Every command (save, undo, hex toggle, go-to, copy) acts on the active tab.
struct Tab {
    id: u64,
    doc: Option<Doc>,
    pending_open: Option<PendingOpen>,
    markdown_table_states: markdown::TableUiStates,
    /// Per-tab Find/Replace panel and streaming results (SRCH-01/03).
    search: SearchState,
}

/// A tab context-menu command. The strip only records the choice while it is
/// iterating the tab list; the app applies it once the strip has been drawn.
#[derive(Debug)]
enum TabMenuAction {
    Reveal(PathBuf),
    Copy { text: String, notice: &'static str },
    NewTab,
    CloseOthers(usize),
    CloseRight(usize),
}

/// What the tab strip asked for during one frame. Actions are applied after the
/// strip has been drawn, so nothing mutates the tab list it is iterating.
#[derive(Debug, Default)]
struct TabStripActions {
    activate: Option<usize>,
    close: Option<usize>,
    new_tab: bool,
    move_to: Option<(usize, usize)>,
    menu: Option<TabMenuAction>,
    /// Absolute horizontal scroll offset requested by the `<`/`>` controls.
    scroll_to: Option<f32>,
}

/// One tab as painted this pass. The rects are collected before any painting so
/// a drag can draw its insertion caret once every gap is known.
struct DrawnTab {
    rect: egui::Rect,
    close_rect: egui::Rect,
    title: Arc<egui::Galley>,
    color: egui::Color32,
    active: bool,
    hovered: bool,
    dragging: bool,
    show_close: bool,
    over_close: bool,
}

/// Horizontal padding inside a tab, before the title and after the close glyph.
const TAB_PAD_X: f32 = 10.0;
/// Width always reserved for the close glyph so tabs never shift on hover.
const TAB_CLOSE_W: f32 = 18.0;
const TAB_MIN_W: f32 = 64.0;
const TAB_MAX_W: f32 = 200.0;
/// Space reserved after the scroll area for the `<`/`>` controls.
const TAB_ARROW_W: f32 = 22.0;
/// Space reserved at the far right for the new-tab button.
const TAB_PLUS_W: f32 = 26.0;
/// A title is laid out to one row at this width and ellipsized beyond it.
const TAB_TITLE_MAX: f32 = 160.0;

/// Lays a tab title out on one row, truncating with `…` when it does not fit.
fn tab_title_galley(ui: &egui::Ui, title: &str, color: egui::Color32) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(
        title.to_owned(),
        egui::FontId::proportional(12.0),
        color,
    );
    job.wrap.max_width = TAB_TITLE_MAX;
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('\u{2026}');
    ui.painter().layout_job(job)
}

/// Paints the active underline, hover/drag fills, title and close glyph.
fn paint_tab(ui: &egui::Ui, tab: &DrawnTab) {
    let painter = ui.painter();
    if tab.active {
        // The active tab shares the editor's fill so it reads as connected to
        // the document below, with an accent bar on the top edge where the
        // floating horizontal scrollbar cannot cover it. A drag overlays the
        // active fill below, so dragging the active tab visibly moves it too.
        painter.rect_filled(
            tab.rect,
            egui::CornerRadius {
                nw: 4,
                ne: 4,
                sw: 0,
                se: 0,
            },
            theme::dominant(),
        );
        painter.rect_filled(
            egui::Rect::from_min_max(
                tab.rect.left_top(),
                egui::pos2(tab.rect.right(), tab.rect.top() + 2.0),
            ),
            egui::CornerRadius::ZERO,
            theme::accent(),
        );
    }
    if tab.dragging {
        painter.rect_filled(tab.rect, egui::CornerRadius::same(4), theme::drop_fill());
    } else if !tab.active && tab.hovered {
        painter.rect_filled(tab.rect, egui::CornerRadius::same(4), theme::separator());
    }
    painter.galley(
        egui::pos2(
            tab.rect.left() + TAB_PAD_X,
            tab.rect.center().y - tab.title.size().y / 2.0,
        ),
        tab.title.clone(),
        tab.color,
    );
    if tab.show_close {
        if tab.over_close {
            painter.circle_filled(tab.close_rect.center(), 7.0, theme::separator());
        }
        painter.text(
            tab.close_rect.center(),
            Align2::CENTER_CENTER,
            "\u{00d7}",
            egui::FontId::proportional(13.0),
            if tab.over_close {
                theme::text()
            } else {
                theme::muted()
            },
        );
    }
}

/// A 2 px accent bar in the gap the dragged tab would land in.
fn paint_tab_drag_caret(ui: &egui::Ui, tabs: &[DrawnTab], index: usize) {
    let Some(first) = tabs.first() else {
        return;
    };
    let x = match tabs.get(index) {
        Some(tab) => tab.rect.left() - 1.0,
        None => tabs
            .last()
            .map_or(first.rect.right(), |tab| tab.rect.right() + 1.0),
    };
    // Keep the caret inside the viewport: the first and last gaps would
    // otherwise be clipped away by the scroll area.
    let view = ui.clip_rect();
    let (low, high) = (view.left() + 1.0, view.right() - 1.0);
    let x = if low <= high {
        x.clamp(low, high)
    } else {
        view.center().x
    };
    ui.painter().rect_filled(
        egui::Rect::from_min_max(
            egui::pos2(x - 1.0, first.rect.top() + 2.0),
            egui::pos2(x + 1.0, first.rect.bottom() - 2.0),
        ),
        egui::CornerRadius::ZERO,
        theme::accent(),
    );
}

/// One of the tab bar's `<`/`>` scroll controls. Disabled arrows stay visible
/// but muted, so the strip never shifts when the tabs start or stop overflowing.
fn tab_arrow(ui: &mut egui::Ui, glyph: &str, tip: &str, enabled: bool) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(vec2(TAB_ARROW_W, theme::TAB_H), egui::Sense::click());
    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let color = if !enabled {
        theme::muted_dim()
    } else if response.hovered() {
        theme::text()
    } else {
        theme::muted()
    };
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        glyph,
        egui::FontId::proportional(14.0),
        color,
    );
    response.on_hover_text(tip)
}

/// The tab Ctrl+Tab / Ctrl+Shift+Tab should switch to, if either shortcut was
/// pressed. The shifted shortcut is consumed first on purpose: egui's logical
/// modifier matching lets Shift+Ctrl+Tab also satisfy Ctrl+Tab, so checking the
/// specific one second would make "previous" cycle forward.
fn tab_cycle_target(
    input: &mut egui::InputState,
    active: usize,
    count: usize,
    next: &KeyboardShortcut,
    prev: &KeyboardShortcut,
) -> Option<usize> {
    if count == 0 {
        return None;
    }
    if input.consume_shortcut(prev) {
        Some((active + count - 1) % count)
    } else if input.consume_shortcut(next) {
        Some((active + 1) % count)
    } else {
        None
    }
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
    /// A saved per-file encoding choice, applied once the reload lands.
    forced_encoding: Option<Encoding>,
    rx: Receiver<OpenResult>,
}

/// A save intercepted by an external change, waiting for the native
/// save-conflict dialog (SAVE-06).
struct SaveConflictPending {
    tab: u64,
    rx: Receiver<SaveConflictChoice>,
}

/// The Settings window's left-hand sections. View state only; not persisted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SettingsSection {
    #[default]
    General,
    Editor,
    NewDocument,
    Files,
    Markdown,
}

impl SettingsSection {
    const ALL: [Self; 5] = [
        Self::General,
        Self::Editor,
        Self::NewDocument,
        Self::Files,
        Self::Markdown,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Editor => "Editor",
            Self::NewDocument => "New Document",
            Self::Files => "Files",
            Self::Markdown => "Markdown",
        }
    }
}

/// Values the Settings window stages before the app applies them. Editing a
/// copy keeps every control from mutating the config it is drawing from.
struct SettingsDraft {
    theme: theme::ThemeMode,
    ui_scale: u32,
    editor_font_size: u32,
    word_wrap: bool,
    line_numbers: bool,
    syntax_highlight: bool,
    encoding: Option<Encoding>,
    new_eol: EolKind,
    restore_session: bool,
    recent_limit: u32,
    markdown_h: u32,
    markdown_v: u32,
    markdown_body: u32,
    markdown_width: u32,
    markdown_code_light: theme::CodeTheme,
    markdown_code_dark: theme::CodeTheme,
}

impl SettingsDraft {
    fn from_config(config: &Config) -> Self {
        Self {
            theme: config.theme,
            ui_scale: config.ui_scale,
            editor_font_size: config.editor_font_size,
            word_wrap: config.word_wrap,
            line_numbers: config.line_numbers,
            syntax_highlight: config.syntax_highlight,
            encoding: config.default_encoding(),
            new_eol: config.new_eol,
            restore_session: config.restore_session,
            recent_limit: config.recent_limit,
            markdown_h: config.markdown_margin_h,
            markdown_v: config.markdown_margin_v,
            markdown_body: config.markdown_body_size,
            markdown_width: config.markdown_content_width,
            markdown_code_light: config.markdown_code_light,
            markdown_code_dark: config.markdown_code_dark,
        }
    }

    /// Back to the shipped defaults. Recent files are history, not a
    /// preference, so they are left alone.
    fn restore_defaults(&mut self) {
        *self = Self {
            theme: theme::ThemeMode::default(),
            ui_scale: crate::config::DEFAULT_UI_SCALE,
            editor_font_size: crate::config::DEFAULT_EDITOR_FONT_SIZE,
            word_wrap: true,
            line_numbers: true,
            syntax_highlight: true,
            encoding: None,
            new_eol: EolKind::Lf,
            restore_session: true,
            recent_limit: crate::config::MAX_RECENT_PATHS as u32,
            markdown_h: DEFAULT_MARKDOWN_MARGIN_H,
            markdown_v: DEFAULT_MARKDOWN_MARGIN_V,
            markdown_body: crate::config::DEFAULT_MARKDOWN_BODY_SIZE,
            markdown_width: crate::config::DEFAULT_MARKDOWN_CONTENT_WIDTH,
            markdown_code_light: theme::CodeTheme::default(),
            markdown_code_dark: theme::CodeTheme::default(),
        };
    }
}

/// One-shot requests collected while the Settings window lays out.
#[derive(Default)]
struct SettingsActions {
    close: bool,
    clear_recent: bool,
    open_recent: Option<PathBuf>,
    reveal_settings: bool,
}

pub struct WhimApp {
    tabs: Vec<Tab>,
    active: usize,
    /// Set when the active tab changes; the strip scrolls that tab into view
    /// once and then clears it.
    scroll_active_tab: bool,
    /// One-frame request from the tab strip's arrow controls. Applied to the
    /// scroll area on the next frame, then cleared.
    tab_scroll_request: Option<f32>,
    next_tab_id: u64,
    open_error: Option<String>,
    last_dir: Option<PathBuf>,
    close_prompt: Option<ClosePrompt>,
    pending_dialog: Option<Receiver<Option<PathBuf>>>,
    pending_save_dialog: Option<Receiver<Option<PathBuf>>>,
    /// Left folder browser: the open folder, its open folders and their rows.
    folder: FolderBrowser,
    /// In-flight native "Open Folder..." dialog for the folder browser.
    folder_dialog: Option<Receiver<Option<PathBuf>>>,
    open_gen: u64,
    copy_gen: u64,
    copy_dialog: CopyDialog,
    pending_clip_op: Option<PendingClipboardOp>,
    /// The in-flight clipboard read, if a Paste is waiting on the worker.
    clipboard_read: Option<clipboard::ReadJob>,
    /// The tab that asked for [`Self::clipboard_read`], by [`Tab::id`].
    clipboard_target: Option<u64>,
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
    /// End-to-end workload requested on the command line (`--bench-workload`).
    bench_options: BenchOptions,
    bench_marks: BenchMarks,
    /// Start of the initial file open, for `open_ms`/`first_text_paint_ms`.
    bench_open_start: Option<Instant>,
    /// Start of the non-open workload, after the first text frame is painted.
    bench_workload_start: Option<Instant>,
    bench_search_start: Option<Instant>,
    bench_finished: bool,
    /// A workload completed on frame 1, before `startup_ms` is emitted on frame 2.
    /// Hold `bench_ready` until the base contract lines exist.
    bench_pending_finish: bool,
    bench_scroll_active: bool,
    bench_scroll_seen: u32,
    bench_scroll_frames: Vec<f64>,
    bench_frame_start: Option<Instant>,
    /// Persisted preferences, loaded at startup and updated by Settings.
    config: Config,
    show_settings: bool,
    /// Active section of the Settings window.
    settings_section: SettingsSection,
    /// The stored interface scale still has to be handed to egui, which can
    /// only use it once a frame has reported the native pixels-per-point.
    ui_scale_dirty: bool,
    /// Scale staged from the Settings slider, with the instant its settle delay
    /// expires. The UI keeps its current size until the user pauses.
    scale_pending: Option<(u32, Instant)>,
    show_about: bool,
    /// Help > Keyboard Shortcuts window is open.
    show_shortcuts: bool,
    /// App icon uploaded for the About window on first use.
    about_icon: Option<egui::TextureHandle>,
    /// View > Show codec marker: name the codec of every painted row.
    diag_codec: bool,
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
    /// Last height of the bottom Find panel, preserved for the session.
    search_panel_height: f32,
    /// Paths forwarded by a second launch (Phase 8). Drained on the UI thread;
    /// the forwarding thread repaints so an idle window picks them up at once.
    incoming: Option<Incoming>,
    /// Session positions waiting for a tab's background open to finish.
    restore_pending: HashMap<u64, (u64, u64)>,
    /// Disk state of the File > Recent Files rows, checked on a worker thread.
    recent_probe: RecentProbe,
    /// Disk state of the Settings → Files rows, checked on a worker thread.
    settings_probe: RecentProbe,
    /// Tests and bench runs must not write the real user config/session.
    persist_session: bool,
}

impl WhimApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        initial_paths: Vec<PathBuf>,
        incoming: Option<Incoming>,
        clock: StartupClock,
        bench: bool,
        ppp: Option<f32>,
        bench_options: BenchOptions,
    ) -> Self {
        let mut app = Self::bare(clock, bench);
        if let Some(incoming) = incoming.as_ref() {
            incoming.attach_ui(&cc.egui_ctx);
        }
        app.incoming = incoming;
        app.persist_session = !bench;
        app.bench_options = bench_options;
        app.config = crate::config::load();
        theme::set_mode(app.config.theme.resolve(cc.egui_ctx.system_theme()));
        theme::apply(&cc.egui_ctx, app.config.theme);
        if let Some(p) = ppp {
            cc.egui_ctx.set_pixels_per_point(p);
        }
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
        if initial_paths.is_empty() && !bench {
            // Phase 8: restore only on a no-argument launch, so an explicit open
            // never silently adds unrelated tabs.
            app.restore_session(&cc.egui_ctx);
        }
        for path in initial_paths {
            // 05-02: `whim <path>` opens into its own tab alongside any others;
            // a file that already has a tab is focused instead of duplicated.
            app.open_or_focus(&cc.egui_ctx, path);
        }
        app
    }

    /// Field-default constructor without any egui context (unit tests build the app
    /// through this; `new` layers theme/ppp/recovery/initial-path on top).
    fn bare(clock: StartupClock, bench: bool) -> Self {
        Self {
            tabs: Vec::new(),
            active: 0,
            scroll_active_tab: false,
            tab_scroll_request: None,
            next_tab_id: 1,
            open_error: None,
            last_dir: None,
            close_prompt: None,
            pending_dialog: None,
            pending_save_dialog: None,
            folder: FolderBrowser::default(),
            folder_dialog: None,
            open_gen: 0,
            copy_gen: 0,
            copy_dialog: CopyDialog::default(),
            pending_clip_op: None,
            clipboard_read: None,
            clipboard_target: None,
            recovery_sessions: Vec::new(),
            pending_replay: None,
            replay_tab: None,
            status: Status::new(),
            goto_visible: false,
            goto_input: String::new(),
            goto_just_opened: false,
            clock,
            bench,
            bench_options: BenchOptions::default(),
            bench_marks: BenchMarks::default(),
            bench_open_start: None,
            bench_workload_start: None,
            bench_search_start: None,
            bench_finished: false,
            bench_pending_finish: false,
            bench_scroll_active: false,
            bench_scroll_seen: 0,
            bench_scroll_frames: Vec::new(),
            bench_frame_start: None,
            config: Config::default(),
            show_settings: false,
            settings_section: SettingsSection::default(),
            ui_scale_dirty: true,
            scale_pending: None,
            show_about: false,
            show_shortcuts: false,
            about_icon: None,
            diag_codec: false,
            encoding_menu_open: false,
            eol_menu_open: false,
            was_focused: false,
            reload_prompt: None,
            pending_reload: None,
            save_conflict: None,
            search_panel_height: 180.0,
            incoming: None,
            restore_pending: HashMap::new(),
            recent_probe: RecentProbe::default(),
            settings_probe: RecentProbe::default(),
            persist_session: false,
        }
    }

    /// Opens the bounded last-session file list. Missing files are skipped; a
    /// failed open still creates a tab with the normal error, so the user can see
    /// what happened.
    fn restore_session(&mut self, ctx: &egui::Context) {
        if !self.config.restore_session {
            return;
        }
        let entries = self.config.session_tabs.clone();
        for entry in entries {
            let path = PathBuf::from(&entry.path);
            if !path.is_file() {
                continue;
            }
            let idx = self.add_opening_tab(ctx, path);
            if let Some(tab) = self.tabs.get(idx) {
                self.restore_pending
                    .insert(tab.id, (entry.scroll, entry.caret));
            }
        }
    }

    /// Records paths only, never content. Untitled tabs are not restorable.
    fn capture_session(&mut self) {
        let mut session = Vec::new();
        for tab in &self.tabs {
            let Some(doc) = tab.doc.as_ref() else {
                continue;
            };
            let Some(path) = doc.path.as_ref() else {
                continue;
            };
            if !path.is_file() {
                continue;
            }
            let Some(text) = path.to_str() else {
                continue;
            };
            session.push(SessionTab {
                path: text.to_owned(),
                scroll: doc.text_view.top(),
                caret: doc.sel.head,
            });
        }
        self.config.set_session_tabs(session);
    }

    // ---- End-to-end bench workloads (Plan 5) ----

    fn bench_active_workload(&self) -> Option<Workload> {
        if self.bench && !self.bench_finished {
            self.bench_options.workload
        } else {
            None
        }
    }

    fn bench_mark_paint(&mut self, started: Instant) -> f64 {
        started.elapsed().as_secs_f64() * 1000.0
    }

    /// Called only after the text view has painted at least one frame. This is
    /// deliberately separate from `startup_ms`: a window can appear long before
    /// a file's first row is laid out and painted.
    fn bench_after_text_paint(&mut self, ctx: &egui::Context) {
        let Some(workload) = self.bench_active_workload() else {
            return;
        };
        let Some(open_start) = self.bench_open_start else {
            return;
        };
        if self.bench_marks.first_text_paint_ms.is_none() {
            self.bench_marks.first_text_paint_ms = Some(self.bench_mark_paint(open_start));
        }
        match workload {
            Workload::Open => {
                if self.bench_marks.open_ms.is_none() {
                    self.bench_marks.open_ms = Some(self.bench_mark_paint(open_start));
                }
                self.bench_finish();
            }
            Workload::Goto | Workload::Search | Workload::Scroll => {
                if self.bench_workload_start.is_some() {
                    return;
                }
                self.bench_workload_start = Some(Instant::now());
                match workload {
                    Workload::Goto => self.bench_start_goto(),
                    Workload::Search => self.bench_start_search(ctx),
                    Workload::Scroll => self.bench_start_scroll(ctx),
                    Workload::Open => unreachable!(),
                }
            }
        }
    }

    fn bench_start_goto(&mut self) {
        let Some(start) = self.bench_workload_start else {
            return;
        };
        let line = self.bench_options.goto_line.max(1);
        let jumped = self.active_doc_mut().is_some_and(|doc| {
            let Ok(target) = goto::parse_goto(&line.to_string(), false) else {
                return false;
            };
            let Ok(resolved) = goto::resolve(target, &doc.buffer, &doc.index) else {
                return false;
            };
            doc.text_view.jump_to(&doc.buffer, resolved.offset).is_ok()
        });
        if jumped {
            self.bench_marks.goto_resolve_ms = Some(self.bench_mark_paint(start));
        } else {
            self.status
                .show_error("bench goto: could not resolve the requested line");
        }
        self.bench_finish();
    }

    fn bench_start_search(&mut self, ctx: &egui::Context) {
        self.bench_search_start = Some(Instant::now());
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.search.open = true;
            tab.search.replace_open = false;
            tab.search.query = self.bench_options.query.clone();
            tab.search.options = search::SearchOptions::default();
        }
        self.restart_search(ctx);
    }

    fn bench_start_scroll(&mut self, ctx: &egui::Context) {
        if self.active_doc().is_some_and(|doc| !doc.is_empty()) {
            self.bench_scroll_active = true;
            self.bench_scroll_seen = 0;
            self.bench_scroll_frames.clear();
            self.bench_jump_scroll();
            ctx.request_repaint();
        } else {
            self.status.show_error("bench scroll: the fixture is empty");
            self.bench_finish();
        }
    }

    fn bench_jump_scroll(&mut self) {
        let seen = self.bench_scroll_seen;
        // Spread the requested frames across the rest of the file instead of
        // saturating at EOF after a handful of jumps.
        let frames = u64::from(self.bench_options.scroll_frames.max(1));
        if let Some(doc) = self.active_doc_mut() {
            let len = doc.len();
            if len == 0 {
                return;
            }
            let step = (len / (frames.saturating_add(1))).max(1);
            let offset = (len / 8)
                .saturating_add(step.saturating_mul(u64::from(seen)))
                .min(len - 1);
            let _ = doc.text_view.jump_to(&doc.buffer, offset);
        }
    }

    /// Records one real UI frame while the scroll workload is running, then
    /// advances to the next anchor and requests another frame. The sample is the
    /// whole update (text layout + paint + chrome), not a synthetic input event.
    fn bench_after_frame(&mut self, ctx: &egui::Context) {
        if !self.bench_scroll_active || self.bench_finished {
            return;
        }
        let Some(frame_start) = self.bench_frame_start.take() else {
            return;
        };
        let frame_ms = self.bench_mark_paint(frame_start);
        self.bench_scroll_frames.push(frame_ms);
        self.bench_scroll_seen = self.bench_scroll_seen.saturating_add(1);
        if self.bench_scroll_seen >= self.bench_options.scroll_frames.max(1) {
            self.bench_marks.scroll_p95_ms = bench::p95(&self.bench_scroll_frames);
            self.bench_finish();
        } else {
            self.bench_jump_scroll();
            ctx.request_repaint();
        }
    }

    fn bench_finish(&mut self) {
        if self.bench_finished {
            return;
        }
        let Some(workload) = self.bench_options.workload else {
            return;
        };
        // `StartupClock` writes `startup_ms`/`first_frame_unix_us` on frame 2.
        // A very small file can reach first paint on frame 1; hold the workload
        // record so the parser always sees the base lines first.
        if self.clock.startup_ms().is_none() {
            self.bench_pending_finish = true;
            return;
        }
        bench::emit(&self.bench_marks, workload);
        self.bench_finished = true;
        self.bench_pending_finish = false;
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

    /// Applies the editor preferences to one document. A file over the wrap
    /// limit always stays unwrapped, whatever the setting says.
    fn apply_editor_prefs(doc: &mut Doc, config: &Config) {
        doc.text_view.wrap = config.word_wrap && doc.len() <= LARGE_WRAP_LIMIT;
        doc.text_view.line_numbers = config.line_numbers;
        doc.text_view.set_font_size(config.editor_font_size as f32);
        doc.hex_view.set_font_size(config.editor_font_size as f32);
    }

    /// The About icon, uploaded once per process on first use.
    fn about_icon_texture(&mut self, ctx: &egui::Context) -> egui::TextureHandle {
        self.about_icon
            .get_or_insert_with(|| {
                let icon = crate::icon::window_icon();
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [icon.width as usize, icon.height as usize],
                    &icon.rgba,
                );
                ctx.load_texture("whim-about", image, egui::TextureOptions::LINEAR)
            })
            .clone()
    }

    /// The About card: app icon, version, release stage, build facts, license.
    /// Every fact comes from the build, so it cannot drift from the binary the
    /// user runs. Split from `update` so a headless test can lay it out.
    fn about_window(&mut self, ctx: &egui::Context) {
        let icon = self.about_icon_texture(ctx);
        let mut open = true;
        let mut close = false;
        let mut copied = false;
        egui::Window::new("About Whim")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .max_width(440.0)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| about_card(ui, &icon, &mut copied, &mut close));
        if copied {
            ctx.copy_text(about_copy_text());
            self.status.show("Version copied", None);
        }
        self.show_about = open && !close;
    }

    /// Help > Keyboard Shortcuts: the keys the app listens for, grouped like
    /// the menus. Split from `update` so a headless test can lay it out.
    fn shortcuts_window(&mut self, ctx: &egui::Context) {
        let mut open = true;
        let mut close = false;
        let groups = Shortcuts::new().groups(ctx);
        egui::Window::new("Keyboard Shortcuts")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .max_width(460.0)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| shortcuts_card(ui, &groups, &mut close));
        self.show_shortcuts = open && !close;
    }

    /// One paste-ready report for an encoding or rendering problem (Help >
    /// Copy diagnostics). It names the codec of the bytes and of the rows on
    /// screen, so a stale line can be told from a wrong decode without a debug
    /// build.
    fn diagnostics_text(&self) -> String {
        let mut out = format!(
            "Whim {}\n{}\n",
            env!("CARGO_PKG_VERSION"),
            build_signature()
        );
        let Some(doc) = self.active_doc() else {
            out.push_str("file: none\n");
            return out;
        };
        out.push_str(&format!("file: {} ({} bytes)\n", doc.name, doc.len()));
        out.push_str(&format!(
            "codec: {} (bom: {}, eol: {})\n",
            doc.encoding.label(),
            if doc.has_bom { "yes" } else { "no" },
            status::eol_label(doc.eol)
        ));
        out.push_str(&format!(
            "view: {:?}, binary: {}, frozen: {}\n",
            doc.mode, doc.binary, doc.frozen
        ));
        if let Some(table) = doc.table_codec() {
            out.push_str(&format!("table rows built with: {}\n", table.label()));
        }
        if let Some(built) = doc.text_view.built_codec() {
            out.push_str(&format!("text rows built with: {}\n", built.label()));
        }
        let head = crate::source::read_clamped(&doc.buffer, 0, 32).unwrap_or_default();
        let hex: Vec<String> = head.iter().map(|b| format!("{b:02X}")).collect();
        out.push_str(&format!("first bytes: {}\n", hex.join(" ")));
        out
    }

    /// Applies the editor preferences to every open document.
    fn apply_editor_prefs_all(&mut self) {
        let config = self.config.clone();
        for tab in &mut self.tabs {
            if let Some(doc) = tab.doc.as_mut() {
                Self::apply_editor_prefs(doc, &config);
            }
        }
    }

    /// Stages the draft into the live config. Returns whether the config
    /// changed and whether an editor option that touches every open document
    /// (word wrap or line numbers) changed. Other settings leave a tab's own
    /// View menu choices alone.
    fn apply_settings_draft(&mut self, draft: &SettingsDraft) -> (bool, bool) {
        let mut changed = false;
        let mut editor_changed = false;
        if draft.markdown_h != self.config.markdown_margin_h {
            self.config.markdown_margin_h = draft.markdown_h;
            changed = true;
        }
        if draft.markdown_v != self.config.markdown_margin_v {
            self.config.markdown_margin_v = draft.markdown_v;
            changed = true;
        }
        if draft.markdown_body != self.config.markdown_body_size {
            self.config.markdown_body_size = draft.markdown_body;
            changed = true;
        }
        if draft.markdown_width != self.config.markdown_content_width {
            self.config.markdown_content_width = draft.markdown_width;
            changed = true;
        }
        if draft.markdown_code_light != self.config.markdown_code_light {
            self.config.markdown_code_light = draft.markdown_code_light;
            changed = true;
        }
        if draft.markdown_code_dark != self.config.markdown_code_dark {
            self.config.markdown_code_dark = draft.markdown_code_dark;
            changed = true;
        }
        if draft.encoding != self.config.default_encoding() {
            self.config.default_encoding = draft.encoding.map(|enc| enc.label().to_owned());
            changed = true;
        }
        if draft.restore_session != self.config.restore_session {
            self.config.restore_session = draft.restore_session;
            changed = true;
        }
        if draft.new_eol != self.config.new_eol {
            self.config.new_eol = draft.new_eol;
            changed = true;
        }
        if draft.recent_limit != self.config.recent_limit {
            self.config.recent_limit = draft.recent_limit;
            self.config
                .recent_paths
                .truncate(self.config.recent_limit as usize);
            changed = true;
        }
        if draft.word_wrap != self.config.word_wrap {
            self.config.word_wrap = draft.word_wrap;
            changed = true;
            editor_changed = true;
        }
        if draft.line_numbers != self.config.line_numbers {
            self.config.line_numbers = draft.line_numbers;
            changed = true;
            editor_changed = true;
        }
        if draft.syntax_highlight != self.config.syntax_highlight {
            self.config.syntax_highlight = draft.syntax_highlight;
            changed = true;
        }
        if draft.editor_font_size != self.config.editor_font_size {
            self.config.editor_font_size = draft.editor_font_size;
            changed = true;
            editor_changed = true;
        }
        if editor_changed {
            self.apply_editor_prefs_all();
        }
        (changed, editor_changed)
    }

    /// Writes preferences to disk when this process owns the user config, so
    /// bench runs and tests never touch the real settings file.
    fn persist_config(&mut self) {
        if !self.persist_session {
            return;
        }
        if let Err(error) = self.config.save() {
            self.status
                .show_error(format!("Could not save settings: {error}"));
        }
    }

    /// The modal Settings window: a section list on the left, that section's
    /// controls on the right and one footer. Everything is staged in a
    /// [`SettingsDraft`] and applied here once the window has laid out.
    fn settings_window(&mut self, ctx: &egui::Context) {
        // Modal scrim: settings floats over the editor, and clicks cannot
        // reach the tab strip or menu behind it.
        let screen = ctx.content_rect();
        egui::Area::new(egui::Id::unique("settings_scrim"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                ui.painter().rect_filled(rect, 0.0, theme::overlay_scrim());
            });

        let mut open = true;
        let mut section = self.settings_section;
        let mut draft = SettingsDraft::from_config(&self.config);
        // A staged scale is not in the config yet, but the slider has to keep
        // showing the value the user just picked.
        if let Some((pending, _)) = self.scale_pending {
            draft.ui_scale = pending;
        }
        let mut actions = SettingsActions::default();
        // A fixed, modest size: the dialog used to grow to the whole window.
        // The body scrolls inside it, and a small screen still keeps a margin.
        let size = vec2(
            SETTINGS_WINDOW_W.min((screen.width() - 32.0).max(520.0)),
            SETTINGS_WINDOW_H.min((screen.height() - 32.0).max(280.0)),
        );
        egui::Window::new("Settings")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .fixed_size(size)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.with_layout(egui::Layout::left_to_right(egui::Align::TOP), |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(124.0);
                        for item in SettingsSection::ALL {
                            if ui.selectable_label(section == item, item.label()).clicked() {
                                section = item;
                            }
                        }
                    });
                    ui.separator();
                    ui.vertical(|ui| {
                        ui.set_min_width(340.0);
                        // No minimum height: the scroll area shrinks to its
                        // content and only scrolls once it hits the cap.
                        egui::ScrollArea::vertical()
                            .id_salt("settings_body")
                            .max_height(SETTINGS_BODY_MAX_H)
                            .show(ui, |ui| {
                                ui.set_min_width(332.0);
                                settings_body(
                                    ui,
                                    section,
                                    &mut draft,
                                    &self.config.recent_paths,
                                    &mut self.settings_probe,
                                    &mut actions,
                                );
                            });
                    });
                });
                ui.add_space(6.0);
                ui.separator();
                ui.horizontal(|ui| {
                    if ui
                        .button("Restore defaults")
                        .on_hover_text(
                            "Reset appearance, editor, session and Markdown settings; recent files stay",
                        )
                        .clicked()
                    {
                        draft.restore_defaults();
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Close").clicked() {
                            actions.close = true;
                        }
                    });
                });
            });

        if draft.theme != self.config.theme {
            self.set_theme(ctx, draft.theme);
        }
        // Rescaling is deferred until the slider settles (see `stage_ui_scale`).
        self.stage_ui_scale(ctx, draft.ui_scale);
        let (mut changed, _) = self.apply_settings_draft(&draft);
        if actions.clear_recent && !self.config.recent_paths.is_empty() {
            self.config.recent_paths.clear();
            changed = true;
        }
        if changed {
            self.persist_config();
        }
        if actions.reveal_settings {
            // Writing first means the file exists to select; on Linux the file
            // manager opens its folder, which is the useful result anyway.
            self.persist_config();
            match crate::config::config_dir() {
                Some(dir) => {
                    if let Err(error) = reveal::reveal(&crate::config::config_path_in(&dir)) {
                        self.status.show_error(error);
                    }
                }
                None => self.status.show_error("Could not find the settings folder"),
            }
        }
        if let Some(path) = actions.open_recent {
            self.add_opening_tab(ctx, path);
            open = false;
        }
        if actions.close {
            open = false;
        }
        self.settings_section = section;
        self.set_settings_open(ctx, open);
    }

    /// Opens or closes the modal Settings window, taking the keyboard with it.
    ///
    /// Settings owns the keyboard while it is up: opening it surrenders the
    /// focused widget (normally the editor) so no keystroke can reach the
    /// document behind the scrim, and closing it hands focus back to the
    /// active view. The editors also honour `keys_blocked`, but that only stops
    /// them reading input — egui's focus would otherwise stay on a widget the
    /// dialog covers, leaving Tab, IME and caret painting pointing behind it.
    fn set_settings_open(&mut self, ctx: &egui::Context, open: bool) {
        if self.show_settings == open {
            return;
        }
        self.show_settings = open;
        if open {
            if let Some(focused) = ctx.memory(|memory| memory.focused()) {
                ctx.memory_mut(|memory| memory.surrender_focus(focused));
            }
            return;
        }
        // The window is gone: the Files list checks the disk again when it
        // next shows.
        self.settings_probe.close();
        // Closing commits a scale the user was still adjusting.
        if let Some((scale, _)) = self.scale_pending.take() {
            self.apply_ui_scale(ctx, scale);
        }
        if let Some(doc) = self.active_doc_mut() {
            match doc.mode {
                ViewMode::Text => doc.text_view.request_focus(),
                ViewMode::Hex => doc.hex_view.request_focus(),
            }
        }
    }

    /// Stages an interface scale picked in Settings. The UI keeps its current
    /// size until the value has been still for [`UI_SCALE_SETTLE`], so dragging
    /// the slider does not zoom the control out from under the pointer.
    fn stage_ui_scale(&mut self, ctx: &egui::Context, scale: u32) {
        if scale == self.config.ui_scale {
            self.scale_pending = None;
            return;
        }
        if self.scale_pending.is_some_and(|(value, _)| value == scale) {
            return;
        }
        self.scale_pending = Some((scale, Instant::now() + UI_SCALE_SETTLE));
        ctx.request_repaint_after(UI_SCALE_SETTLE);
    }

    /// Applies a staged scale once its settle delay has passed.
    fn flush_pending_ui_scale(&mut self, ctx: &egui::Context) {
        if let Some((scale, due)) = self.scale_pending
            && Instant::now() >= due
        {
            self.scale_pending = None;
            self.apply_ui_scale(ctx, scale);
        }
    }

    /// Hands a settled scale to egui, the config and the disk.
    fn apply_ui_scale(&mut self, ctx: &egui::Context, scale: u32) {
        if self.config.ui_scale == scale {
            return;
        }
        self.config.ui_scale = scale;
        self.ui_scale_dirty = true;
        self.persist_config();
        ctx.request_repaint();
    }

    /// Switches the appearance from a user control. The process mode is updated
    /// before the UI-wide state so paint-only code sees the new palette on the
    /// same frame.
    fn set_theme(&mut self, ctx: &egui::Context, mode: theme::ThemeMode) {
        if self.config.theme == mode {
            return;
        }
        theme::set_mode(mode.resolve(ctx.system_theme()));
        self.apply_theme(ctx, mode);
    }

    /// Applies a mode to the config, egui widgets and cached document layouts.
    /// Split from [`Self::set_theme`] so tests can exercise the app orchestration
    /// without mutating the process-wide mode used by other tests.
    fn apply_theme(&mut self, ctx: &egui::Context, mode: theme::ThemeMode) {
        self.config.theme = mode;
        theme::apply_theme(ctx, mode);
        self.refresh_theme_painting(ctx);
        if self.persist_session
            && let Err(error) = self.config.save()
        {
            self.status
                .show_error(format!("Could not save theme: {error}"));
        }
    }

    /// Drops cached text layouts and repaints after the palette changed.
    fn refresh_theme_painting(&mut self, ctx: &egui::Context) {
        for tab in &mut self.tabs {
            if let Some(doc) = tab.doc.as_mut() {
                doc.text_view.invalidate_theme();
            }
        }
        ctx.request_repaint();
    }

    /// Keeps Whim's own painting in step with the OS while the user picked
    /// Auto. egui's widgets follow on their own; this moves the palette that
    /// every view paints with, and only touches the process mode on a change.
    fn follow_auto_theme(&mut self, ctx: &egui::Context) {
        if !self.config.theme.is_auto() {
            return;
        }
        let resolved = self.config.theme.resolve(ctx.system_theme());
        if theme::mode() == resolved {
            return;
        }
        theme::set_mode(resolved);
        self.refresh_theme_painting(ctx);
    }

    /// Draws the tab strip and reports what the user asked for. Separate from
    /// `update` so a headless test can drive real egui pointer events through
    /// the same layout, drag and context-menu code.
    fn tab_strip(
        &self,
        ui: &mut egui::Ui,
        close_text: &str,
        new_tab_text: &str,
        scroll_active: bool,
        scroll_request: Option<f32>,
    ) -> TabStripActions {
        let mut actions = TabStripActions::default();
        if !self.tabs.is_empty() {
            egui::Panel::top("tabs")
                .exact_size(theme::TAB_H)
                .frame(
                    egui::Frame::NONE
                        .fill(theme::secondary())
                        .inner_margin(egui::Margin::symmetric(8, 0)),
                )
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        // The + and arrow controls sit outside the scroll area,
                        // so they stay reachable however many tabs overflow.
                        let gap = ui.spacing().item_spacing.x;
                        let controls_width = TAB_PLUS_W + TAB_ARROW_W * 2.0;
                        let strip_width =
                            (ui.available_width() - controls_width - gap * 3.0).max(0.0);
                        let output = ui.allocate_ui_with_layout(
                            vec2(strip_width, theme::TAB_H),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                // A horizontal-only scroll area would otherwise
                                // ignore the vertical wheel. Allow it to use the
                                // ordinary wheel over the tabs; shift+wheel still
                                // works as the explicit horizontal gesture.
                                ui.style_mut().always_scroll_the_only_direction = true;
                                let mut scroll = egui::ScrollArea::horizontal()
                                    .id_salt("tab_strip")
                                    // Keep the strip's full width even with one
                                    // tab, so the arrows stay at its far end.
                                    .auto_shrink([false, false]);
                                if let Some(offset) = scroll_request {
                                    scroll = scroll.horizontal_scroll_offset(offset);
                                }
                                scroll.show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            let pointer = ui.ctx().input(|i| i.pointer.interact_pos());
                                            let mut drawn: Vec<DrawnTab> = Vec::new();
                                            let mut drag_from = None;
                                            let mut drag_stopped = false;
                                            for (i, tab) in self.tabs.iter().enumerate() {
                                                let is_active = i == self.active;
                                                let (title, pending) = match &tab.doc {
                                                    Some(doc) => {
                                                        let base = truncate_middle(&doc.name, 30);
                                                        let title = if doc.is_dirty() {
                                                            format!("\u{2022} {base}")
                                                        } else {
                                                            base
                                                        };
                                                        (title, false)
                                                    }
                                                    // Still opening: `nameâ€¦` until the open
                                                    // worker lands, in MUTED like before.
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
                                                        (format!("{name}\u{2026}"), true)
                                                    }
                                                };
                                                let color = if pending || !is_active {
                                                    theme::muted()
                                                } else {
                                                    theme::text()
                                                };
                                                let galley = tab_title_galley(ui, &title, color);
                                                let width = (TAB_PAD_X * 2.0
                                                    + galley.size().x
                                                    + TAB_CLOSE_W)
                                                    .clamp(TAB_MIN_W, TAB_MAX_W);
                                                let (rect, resp) = ui.allocate_exact_size(
                                                    vec2(width, theme::TAB_H),
                                                    egui::Sense::click_and_drag(),
                                                );
                                                if is_active && scroll_active {
                                                    // Only scrolls when the tab is not already
                                                    // fully visible, so clicking never jumps.
                                                    ui.scroll_to_rect(rect, None);
                                                }
                                                let close_rect = egui::Rect::from_center_size(
                                                    egui::pos2(rect.right() - TAB_PAD_X - 7.0, rect.center().y),
                                                    vec2(14.0, 14.0),
                                                );
                                                let hovered = resp.hovered();
                                                let over_close = hovered
                                                    && pointer.is_some_and(|p| close_rect.contains(p));
                                                let dragging = resp.dragged() || resp.drag_stopped();
                                                let show_close = is_active || hovered || dragging;
                                                if hovered {
                                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                                }
                                                if resp.dragged() {
                                                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                                                    drag_from = Some(i);
                                                }
                                                if resp.drag_started() || resp.drag_stopped() {
                                                    drag_from = Some(i);
                                                }
                                                if resp.drag_stopped() {
                                                    drag_stopped = true;
                                                }
                                                if resp.clicked() {
                                                    // Only the glyph that is actually painted may
                                                    // close; a touch tap at the tab's right edge
                                                    // while the glyph is hidden selects instead.
                                                    if show_close
                                                        && pointer.is_some_and(|p| close_rect.contains(p))
                                                    {
                                                        actions.close = Some(i);
                                                    } else {
                                                        actions.activate = Some(i);
                                                    }
                                                }
                                                if resp.clicked_by(egui::PointerButton::Middle) {
                                                    actions.close = Some(i);
                                                }
                                                let is_last = i + 1 == self.tabs.len();
                                                resp.clone().context_menu(|ui| {
                                                    // Built only when the menu is actually
                                                    // open, so a strip full of tabs does not
                                                    // clone every path and name per frame.
                                                    let tab_path = tab
                                                        .doc
                                                        .as_ref()
                                                        .and_then(|doc| doc.path.clone())
                                                        .or_else(|| {
                                                            tab.pending_open.as_ref().map(|p| p.path.clone())
                                                        });
                                                    let tab_name = tab
                                                        .doc
                                                        .as_ref()
                                                        .map(|doc| doc.name.clone())
                                                        .or_else(|| {
                                                            tab.pending_open
                                                                .as_ref()
                                                                .map(|p| open::display_name(&p.path))
                                                        })
                                                        .unwrap_or_else(|| "Untitled".to_owned());
                                                    ui.set_min_width(190.0);
                                                    if let Some(path) = &tab_path {
                                                        if ui
                                                            .add_enabled(
                                                                path.is_file(),
                                                                egui::Button::new("Open File Location"),
                                                            )
                                                            .on_disabled_hover_text(
                                                                "The file is no longer on disk",
                                                            )
                                                            .clicked()
                                                        {
                                                            actions.menu =
                                                                Some(TabMenuAction::Reveal(path.clone()));
                                                            ui.close();
                                                        }
                                                        if ui.button("Copy Full Path").clicked() {
                                                            actions.menu = Some(TabMenuAction::Copy {
                                                                text: path.display().to_string(),
                                                                notice: "Full path copied",
                                                            });
                                                            ui.close();
                                                        }
                                                    }
                                                    if ui.button("Copy File Name").clicked() {
                                                        actions.menu = Some(TabMenuAction::Copy {
                                                            text: tab_name.clone(),
                                                            notice: "File name copied",
                                                        });
                                                        ui.close();
                                                    }
                                                    ui.separator();
                                                    if ui.button("New Tab").clicked() {
                                                        actions.menu = Some(TabMenuAction::NewTab);
                                                        ui.close();
                                                    }
                                                    ui.separator();
                                                    if ui
                                                        .add(
                                                            egui::Button::new("Close Tab")
                                                                .shortcut_text(close_text.to_owned()),
                                                        )
                                                        .clicked()
                                                    {
                                                        actions.close = Some(i);
                                                        ui.close();
                                                    }
                                                    if ui
                                                        .button("Close Other Tabs")
                                                        .on_hover_text(
                                                            "Tabs with unsaved changes stay open",
                                                        )
                                                        .clicked()
                                                    {
                                                        actions.menu = Some(TabMenuAction::CloseOthers(i));
                                                        ui.close();
                                                    }
                                                    if ui
                                                        .add_enabled(
                                                            !is_last,
                                                            egui::Button::new("Close Tabs to the Right"),
                                                        )
                                                        .on_hover_text(
                                                            "Tabs with unsaved changes stay open",
                                                        )
                                                        .clicked()
                                                    {
                                                        actions.menu = Some(TabMenuAction::CloseRight(i));
                                                        ui.close();
                                                    }
                                                });
                                                let _ = resp.on_hover_ui(|ui| {
                                                    let tooltip = match (&tab.doc, &tab.pending_open) {
                                                        (Some(doc), _) => doc
                                                            .path
                                                            .as_ref()
                                                            .map(|p| p.display().to_string())
                                                            .unwrap_or_else(|| "Untitled tab".to_owned()),
                                                        (None, Some(pending)) => {
                                                            format!("Opening {}", pending.path.display())
                                                        }
                                                        (None, None) => "Untitled tab".to_owned(),
                                                    };
                                                    ui.label(tooltip);
                                                    if tab
                                                        .doc
                                                        .as_ref()
                                                        .is_some_and(|doc| doc.read_only)
                                                    {
                                                        ui.label(
                                                            RichText::new("Read-only")
                                                                .size(11.0)
                                                                .color(theme::muted()),
                                                        );
                                                    }
                                                    ui.label(
                                                        RichText::new(
                                                            "Drag to reorder \u{00b7} Right-click for tab actions",
                                                        )
                                                        .size(11.0)
                                                        .color(theme::muted()),
                                                    );
                                                });
                                                drawn.push(DrawnTab {
                                                    rect,
                                                    close_rect,
                                                    title: galley,
                                                    color,
                                                    active: is_active,
                                                    hovered,
                                                    dragging,
                                                    show_close,
                                                    over_close,
                                                });
                                            }
                                            let insert_at = pointer.map(|p| {
                                                drawn
                                                    .iter()
                                                    .position(|tab| p.x < tab.rect.center().x)
                                                    .unwrap_or(drawn.len())
                                            });
                                            if drag_from.is_some()
                                                && let Some(at) = insert_at
                                            {
                                                paint_tab_drag_caret(ui, &drawn, at);
                                            }
                                            if drag_stopped
                                                && let (Some(from), Some(at)) = (drag_from, insert_at)
                                            {
                                                actions.move_to = Some((from, at));
                                            }
                                            for tab in &drawn {
                                                paint_tab(ui, tab);
                                            }
                                            // Dragging into either edge scrolls the
                                            // strip so a tab can be moved past the
                                            // visible viewport.
                                            if drag_from.is_some()
                                                && let Some(p) = pointer
                                            {
                                                let view = ui.clip_rect();
                                                let edge = 30.0;
                                                // Time-based so a 144 Hz window scrolls
                                                // at the same speed as a 60 Hz one.
                                                let dt = ui
                                                    .input(|i| i.stable_dt)
                                                    .clamp(1.0 / 240.0, 1.0 / 30.0);
                                                let step = 1080.0 * dt;
                                                let mut delta = 0.0;
                                                if p.x > view.right() - edge {
                                                    delta = -step
                                                        * ((p.x - (view.right() - edge)) / edge)
                                                            .clamp(0.0, 1.0);
                                                } else if p.x < view.left() + edge {
                                                    delta = step
                                                        * (((view.left() + edge) - p.x) / edge)
                                                            .clamp(0.0, 1.0);
                                                }
                                                if delta != 0.0 {
                                                    // Positive delta moves the content
                                                    // right; scrolling toward the right
                                                    // edge moves it left.
                                                    ui.scroll_with_delta(vec2(delta, 0.0));
                                                    ui.ctx().request_repaint();
                                                }
                                            }
                                        });
                                    })
                            },
                        )
                        .inner;
                        let max_offset =
                            (output.content_size.x - output.inner_rect.width()).max(0.0);
                        let offset = output.state.clamped_offset().x;
                        let page = (output.inner_rect.width() * 0.8).max(80.0);
                        let can_scroll = max_offset > 0.5;
                        let at_start = offset <= 0.5;
                        let at_end = offset >= max_offset - 0.5;
                        let left_tip = if !can_scroll {
                            "All tabs are visible"
                        } else if at_start {
                            "Already at the first tab"
                        } else {
                            "Scroll tabs left"
                        };
                        let right_tip = if !can_scroll {
                            "All tabs are visible"
                        } else if at_end {
                            "Already at the last tab"
                        } else {
                            "Scroll tabs right"
                        };
                        let left_enabled = can_scroll && !at_start;
                        let left = tab_arrow(ui, "<", left_tip, left_enabled);
                        if left_enabled && left.clicked() {
                            actions.scroll_to = Some((offset - page).max(0.0));
                        }
                        let right_enabled = can_scroll && !at_end;
                        let right = tab_arrow(ui, ">", right_tip, right_enabled);
                        if right_enabled && right.clicked() {
                            actions.scroll_to = Some((offset + page).min(max_offset));
                        }
                        let (plus_rect, plus) = ui.allocate_exact_size(
                            vec2(TAB_PLUS_W, theme::TAB_H),
                            egui::Sense::click(),
                        );
                        if plus.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        ui.painter().text(
                            plus_rect.center(),
                            Align2::CENTER_CENTER,
                            "+",
                            egui::FontId::proportional(15.0),
                            if plus.hovered() {
                                theme::text()
                            } else {
                                theme::muted()
                            },
                        );
                        if plus
                            .on_hover_text(format!("New tab ({new_tab_text})"))
                            .clicked()
                        {
                            actions.new_tab = true;
                        }
                        // The controls sit outside the ScrollArea, so a wheel
                        // over them would otherwise be a dead zone at the far
                        // end of the bar. Treat it as strip scrolling too.
                        let controls_rect = left.rect.union(right.rect).union(plus_rect);
                        if can_scroll && ui.rect_contains_pointer(controls_rect) {
                            let wheel = ui.input(|i| i.smooth_scroll_delta);
                            let step = wheel.x + wheel.y;
                            if step != 0.0 {
                                let target = (offset - step).clamp(0.0, max_offset);
                                if (target - offset).abs() > 0.01 {
                                    actions.scroll_to = Some(target);
                                }
                            }
                        }
                    });
                });
        }
        actions
    }

    // ---- Find/Replace panel (06-03/06-04, SRCH-01..05) ----

    /// Opens the bottom panel. A rendered Markdown/CSV view is switched back to
    /// Source first, with a notice: searching a hidden representation would make
    /// a visible match look wrong. Parquet has no source text view.
    fn open_search(&mut self, replace: bool) {
        if self.active_doc().is_none() || !self.commit_table_edit(self.active) {
            return;
        }
        let mut switched = false;
        if let Some(doc) = self.active_doc_mut() {
            if doc.showing_markdown() {
                doc.toggle_markdown();
                switched = true;
            } else if doc.showing_table() {
                if doc.is_parquet() {
                    self.status
                        .show_error("Find is unavailable in the Parquet preview (no source text)");
                    return;
                }
                doc.toggle_table();
                switched = true;
            }
        }
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.search.open_find(replace);
        }
        if switched {
            self.status.show(
                "Switched to Source to search \u{2014} find matches the text",
                None,
            );
        }
    }

    /// Recompiles the current query and starts a fresh streaming worker. An
    /// invalid regex is reported inline and starts no worker.
    fn restart_search(&mut self, ctx: &egui::Context) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let query = tab.search.query.clone();
        let options = tab.search.options;
        let generation = tab.search.query_changed();
        tab.search.compiled = None;
        if query.is_empty() {
            return;
        }
        let compiled = match CompiledQuery::new(&query, options) {
            Ok(q) => q,
            Err(error) => {
                tab.search.error = Some(error.to_string());
                return;
            }
        };
        let Some(doc) = tab.doc.as_ref() else {
            return;
        };
        let version = doc.buffer.version();
        let source: Arc<dyn TextSource> = Arc::new(doc.buffer.snapshot());
        let encoding = doc.encoding;
        let has_bom = doc.has_bom;
        tab.search.begin(generation, version);
        tab.search.compiled = Some(compiled.clone());
        let ctx_c = ctx.clone();
        tab.search.job = Some(search::spawn_search(
            generation,
            source,
            encoding,
            compiled,
            searchpanel::RESULT_CAP,
            ScanConfig::default().with_bom(has_bom),
            Box::new(move || ctx_c.request_repaint()),
        ));
    }

    fn close_search(&mut self) {
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.search.cancel_running();
            tab.search.close();
        }
    }

    fn handle_search_action(&mut self, ctx: &egui::Context, action: SearchAction) {
        // Rows can lag the query by one debounce window; an explicit nav or
        // replace must start the scan rather than act on the previous query.
        let needs_live_rows = matches!(
            &action,
            SearchAction::FindNext
                | SearchAction::FindPrev
                | SearchAction::ReplaceOne
                | SearchAction::ReplaceAll
        );
        if needs_live_rows && self.flush_pending_search(ctx) {
            return;
        }
        match action {
            SearchAction::None | SearchAction::ReplacementEdited => {}
            SearchAction::Close => self.close_search(),
            SearchAction::OpenReplace => {
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    tab.search.replace_open = true;
                    tab.search.focus_query = true;
                }
            }
            SearchAction::QueryEdited => self.schedule_search(ctx),
            SearchAction::ToggleCase
            | SearchAction::ToggleWholeWord
            | SearchAction::ToggleRegex => self.restart_search(ctx),
            SearchAction::FindNext => self.search_nav(ctx, true),
            SearchAction::FindPrev => self.search_nav(ctx, false),
            SearchAction::ReplaceOne => self.replace_one(ctx),
            SearchAction::ReplaceAll => self.replace_all(ctx),
            SearchAction::JumpTo(offset) => self.jump_to_search_match(offset),
        }
    }

    /// Debounces a query edit: cancel the running scan and restart after a short
    /// pause, so a huge file is not rescanned once per keystroke.
    fn schedule_search(&mut self, ctx: &egui::Context) {
        if let Some(tab) = self.tabs.get_mut(self.active) {
            let wait = tab.search.schedule_restart();
            ctx.request_repaint_after(wait);
        }
    }

    /// Starts a debounced restart immediately; true when one was pending, in
    /// which case the caller must not act on the previous query's rows.
    fn flush_pending_search(&mut self, ctx: &egui::Context) -> bool {
        let pending = self
            .tabs
            .get_mut(self.active)
            .is_some_and(|tab| tab.search.flush_restart());
        if pending {
            self.restart_search(ctx);
        }
        pending
    }

    /// Fires a debounced query restart once its window elapses.
    fn maybe_restart_search(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        let mut due = false;
        let mut wait = None;
        if let Some(tab) = self.tabs.get_mut(self.active) {
            due = tab.search.take_due_restart(now);
            if !due {
                wait = tab.search.restart_wait(now);
            }
        }
        if due {
            self.restart_search(ctx);
        } else if let Some(wait) = wait {
            ctx.request_repaint_after(wait.max(Duration::from_millis(1)));
        }
    }

    /// F3/Shift+F3 or Enter. A pending debounce means the rows belong to the
    /// previous query, so start the scan now instead of navigating stale rows.
    fn f3_nav(&mut self, ctx: &egui::Context, forward: bool) {
        if !self.flush_pending_search(ctx) {
            self.search_nav(ctx, forward);
        }
    }

    /// F3/Shift+F3. Waits for more batches while the scan can still reach the
    /// caret; wraps only after the worker has finished, and reports it once.
    fn search_nav(&mut self, _ctx: &egui::Context, forward: bool) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let Some(doc) = tab.doc.as_mut() else {
            return;
        };
        let caret = doc.sel.head;
        let has_candidate = if forward {
            tab.search.results.iter().any(|m| m.start >= caret)
        } else {
            tab.search.results.iter().any(|m| m.start < caret)
        };
        if !has_candidate && tab.search.running {
            return;
        }
        let (index, wrapped) = searchpanel::nav_index(&tab.search.results, caret, forward);
        let Some(index) = index else {
            if !tab.search.running {
                self.status.show("No matches", None);
            }
            return;
        };
        let Some(m) = tab.search.results.get(index).copied() else {
            return;
        };
        doc.sel = Selection {
            anchor: m.start,
            head: m.end,
        };
        let _ = doc.text_view.jump_to(&doc.buffer, m.start);
        doc.hex_view.jump_to(m.start);
        tab.search.active = Some(index);
        if wrapped {
            let notify = tab.search.note_wrap();
            if notify {
                self.status.show("Wrapped", Some(NOTICE_TTL));
            }
        } else {
            tab.search.reset_wrap();
        }
    }

    fn jump_to_search_match(&mut self, offset: u64) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let Some(doc) = tab.doc.as_mut() else {
            return;
        };
        let Some(index) = tab.search.results.iter().position(|m| m.start == offset) else {
            return;
        };
        let Some(m) = tab.search.results.get(index).copied() else {
            return;
        };
        doc.sel = Selection {
            anchor: m.start,
            head: m.end,
        };
        let _ = doc.text_view.jump_to(&doc.buffer, m.start);
        doc.hex_view.jump_to(m.start);
        tab.search.active = Some(index);
        tab.search.reset_wrap();
    }

    /// Replaces the match under the caret, or advances to the next one first.
    /// Later result offsets are shifted by the byte delta so click-to-jump stays
    /// correct after a shorter/longer replacement.
    fn replace_one(&mut self, _ctx: &egui::Context) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let Some(doc) = tab.doc.as_mut() else {
            return;
        };
        if doc.read_only {
            self.status.show(READ_ONLY_NOTICE, None);
            return;
        }
        if doc.save_in_progress() || doc.replace_running() || doc.tail {
            self.status.show(
                "Replace is unavailable while saving, replacing or tailing",
                None,
            );
            return;
        }
        if tab.search.query.is_empty() {
            self.status.show("No matches", None);
            return;
        }
        let index = match searchpanel::match_at(&tab.search.results, doc.sel) {
            Some(index) => index,
            None => match searchpanel::next_index(&tab.search.results, doc.sel.head) {
                Some(index) if !tab.search.running => index,
                Some(_) => {
                    self.status
                        .show("Search is still running; try again in a moment", None);
                    return;
                }
                None => {
                    self.status.show("No matches", None);
                    return;
                }
            },
        };
        let Some(m) = tab.search.results.get(index).copied() else {
            return;
        };
        let compiled = match tab.search.compiled.clone() {
            Some(q) => q,
            None => match CompiledQuery::new(&tab.search.query, tab.search.options) {
                Ok(q) => q,
                Err(error) => {
                    tab.search.error = Some(error.to_string());
                    return;
                }
            },
        };
        let len = match usize::try_from(m.end.saturating_sub(m.start)) {
            Ok(len) => len,
            Err(_) => {
                self.status.show_error("Match is too large to replace");
                return;
            }
        };
        let raw = match read_clamped(&doc.buffer, m.start, len) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.status.show_error(error.to_string());
                return;
            }
        };
        let matched = encoding::decode_bytes(&raw, doc.encoding);
        let expanded = compiled.expand_replacement(&matched, &tab.search.replacement);
        let bytes = doc.encode_input(&expanded);
        match doc.replace_current(m.start..m.end, &bytes) {
            Ok(delta) => {
                tab.search.results.remove(index);
                searchpanel::shift_results_after(&mut tab.search.results, m.end, delta);
                tab.search.total = tab.search.total.saturating_sub(1);
                tab.search.started_version = Some(doc.buffer.version());
                tab.search.active = if tab.search.results.is_empty() {
                    None
                } else {
                    Some(index.min(tab.search.results.len() - 1))
                };
                tab.search.reset_wrap();
                let _ = doc
                    .text_view
                    .ensure_caret_visible(&doc.buffer, doc.sel.head);
                self.status.show("Replaced 1 occurrence", Some(NOTICE_TTL));
            }
            Err(error) => self.status.show_error(error.to_string()),
        }
    }

    fn replace_all(&mut self, ctx: &egui::Context) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let Some(doc) = tab.doc.as_mut() else {
            return;
        };
        if tab.search.query.is_empty() {
            self.status.show("No matches", None);
            return;
        }
        if tab.search.running {
            self.status.show("Wait for the search to finish", None);
            return;
        }
        if doc.read_only {
            self.status.show(READ_ONLY_NOTICE, None);
            return;
        }
        if doc.save_in_progress() || doc.replace_running() || doc.tail {
            self.status.show(
                "Replace All is unavailable while saving, replacing or tailing",
                None,
            );
            return;
        }
        let compiled = match CompiledQuery::new(&tab.search.query, tab.search.options) {
            Ok(q) => q,
            Err(error) => {
                tab.search.error = Some(error.to_string());
                return;
            }
        };
        let replacement = tab.search.replacement.clone();
        let ctx_c = ctx.clone();
        match doc.start_replace_all(
            compiled,
            replacement,
            Box::new(move || ctx_c.request_repaint()),
        ) {
            Ok(()) => {
                tab.search.error = None;
                tab.search.active = None;
                tab.search.reset_wrap();
            }
            Err(error) => self.status.show_error(error),
        }
    }

    /// Drains search and Replace All workers for every tab. Search rows are
    /// cleared if the document version no longer matches the snapshot.
    fn drain_search_jobs(&mut self, ctx: &egui::Context) {
        self.maybe_restart_search(ctx);
        let mut bench_search_first = None;
        let mut bench_search_rate = None;
        let mut bench_search_done = false;
        for idx in 0..self.tabs.len() {
            let tab = &mut self.tabs[idx];
            let Some(doc) = tab.doc.as_mut() else {
                continue;
            };
            let version = doc.buffer.version();
            if tab.search.barrier_for(version) {
                tab.search.clear_results();
            }
            let mut search_msgs = Vec::new();
            if let Some(job) = &tab.search.job {
                while let Ok(msg) = job.try_recv() {
                    search_msgs.push(msg);
                }
            }
            let mut repaint = false;
            for msg in search_msgs {
                repaint |= tab.search.on_msg(msg);
            }
            if !tab.search.running {
                tab.search.job = None;
            }
            if repaint && idx == self.active {
                ctx.request_repaint();
            }
            if idx == self.active
                && self.bench
                && !self.bench_finished
                && self.bench_options.workload == Some(Workload::Search)
                && let Some(start) = self.bench_search_start
            {
                if tab.search.total > 0 {
                    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
                    bench_search_first.get_or_insert(elapsed_ms);
                }
                if !tab.search.running {
                    let secs = start.elapsed().as_secs_f64().max(0.001);
                    bench_search_rate = Some(tab.search.total as f64 / secs);
                    bench_search_done = true;
                }
            }

            let mut replace_msgs = Vec::new();
            if let Some(job) = &doc.replace_job {
                while let Ok(msg) = job.rx.try_recv() {
                    replace_msgs.push(msg);
                }
            }
            for msg in replace_msgs {
                match doc.handle_replace_msg(msg) {
                    Some(Ok(summary)) => {
                        tab.search.clear_results();
                        if idx == self.active {
                            self.status.show(
                                format!("Replaced {} occurrence(s)", summary.count),
                                Some(NOTICE_TTL),
                            );
                            ctx.request_repaint_after(NOTICE_TTL);
                        }
                    }
                    Some(Err(error)) => {
                        tab.search.clear_results();
                        if idx == self.active {
                            self.status.show_error(error);
                        }
                    }
                    None => {}
                }
            }
        }
        if bench_search_done {
            if self.bench_marks.search_first_match_ms.is_none() {
                self.bench_marks.search_first_match_ms = bench_search_first;
            }
            self.bench_marks.search_matches_per_sec = bench_search_rate;
            self.bench_finish();
        }
    }

    /// Commits an in-progress table cell edit for a tab. Returns false only when
    /// the commit failed, so callers can abort the save/close/toggle.
    fn commit_table_edit(&mut self, tab_idx: usize) -> bool {
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return true;
        };
        let Tab {
            doc,
            markdown_table_states,
            ..
        } = tab;
        let Some(doc) = doc.as_mut() else {
            return true;
        };
        // A read-only tab never applies a pending cell edit behind the toggle;
        // Save, Close and Quit still proceed without it.
        if doc.read_only {
            return true;
        }
        match doc.commit_pending_markdown_table_edit(markdown_table_states) {
            Ok(_) => true,
            Err(error) => {
                self.status.show_error(error.to_string());
                false
            }
        }
    }

    fn commit_all_table_edits(&mut self) -> bool {
        for tab in 0..self.tabs.len() {
            if !self.commit_table_edit(tab) {
                return false;
            }
        }
        true
    }

    fn toggle_markdown_active(&mut self) {
        if self.commit_table_edit(self.active)
            && let Some(doc) = self.active_doc_mut()
        {
            doc.toggle_markdown();
        }
    }

    /// Appends a new empty "Untitled" tab *after the active tab* and activates it.
    /// Returns its index. No hard tab limit.
    fn add_tab(&mut self) -> usize {
        self.open_error = None;
        let idx = (self.active + 1).min(self.tabs.len());
        let id = self.next_tab_id;
        self.next_tab_id = self.next_tab_id.wrapping_add(1);
        // A new Untitled document starts with the configured line endings.
        let mut doc = Doc::new_empty(self.open_gen);
        doc.eol = self.config.new_eol;
        Self::apply_editor_prefs(&mut doc, &self.config);
        self.tabs.insert(
            idx,
            Tab {
                id,
                doc: Some(doc),
                pending_open: None,
                markdown_table_states: markdown::TableUiStates::default(),
                search: SearchState::default(),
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
        if self.bench && self.bench_options.workload.is_some() && self.bench_open_start.is_none() {
            self.bench_open_start = Some(Instant::now());
        }
        self.open_error = None;
        self.open_gen = self.open_gen.wrapping_add(1);
        let generation = self.open_gen;
        let ctx_c = ctx.clone();
        // A saved per-file choice comes first; detection still runs and is
        // replaced once the doc is installed (see `drain_tab_open`).
        let forced_encoding = self.config.encoding_override(&path);
        let open_options = open::OpenOptions {
            default_encoding: forced_encoding.or_else(|| self.config.default_encoding()),
        };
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
                    forced_encoding,
                    rx: open::spawn_open_with(
                        generation,
                        path,
                        open_options,
                        Box::new(move || ctx_c.request_repaint()),
                    ),
                }),
                markdown_table_states: markdown::TableUiStates::default(),
                search: SearchState::default(),
            },
        );
        self.activate(idx);
        idx
    }

    /// Index of the tab that already shows `path`, including one whose open is
    /// still in flight. Paths are canonicalized so `./a.txt`, a symlink and an
    /// absolute forwarded path all name the same tab.
    fn tab_for_path(&self, path: &std::path::Path) -> Option<usize> {
        let target = std::fs::canonicalize(path).ok();
        self.tabs.iter().position(|tab| {
            let open = tab
                .doc
                .as_ref()
                .and_then(|doc| doc.path.as_deref())
                .or_else(|| tab.pending_open.as_ref().map(|p| p.path.as_path()));
            let Some(open) = open else {
                return false;
            };
            match (&target, std::fs::canonicalize(open).ok()) {
                (Some(a), Some(b)) => *a == b,
                _ => std::path::absolute(path).ok() == std::path::absolute(open).ok(),
            }
        })
    }

    /// Opens `path` in a new tab, or focuses the tab that already shows it. A
    /// forwarded or `whim <path>` launch of an open file must not create a
    /// second tab over the same file (OPEN-03, OPEN-05).
    fn open_or_focus(&mut self, ctx: &egui::Context, path: PathBuf) -> usize {
        if let Some(idx) = self.tab_for_path(&path) {
            self.activate(idx);
            return idx;
        }
        self.add_opening_tab(ctx, path)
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
            // Per-tab state survives a switch, but the worker belongs to the tab
            // that is no longer visible: cancel it and keep the matches found so far.
            if let Some(prev) = self.tabs.get_mut(self.active) {
                prev.search.cancel_running();
            }
            self.active = idx;
            self.scroll_active_tab = true;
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
            self.scroll_active_tab = true;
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

    /// Moves the tab at `from` into the gap before `insert_at` (`0..=len`, where
    /// `len` is after the last tab). The active tab follows its document, so a
    /// reorder never changes what is in view.
    fn move_tab(&mut self, from: usize, insert_at: usize) {
        if from >= self.tabs.len() {
            return;
        }
        let mut to = insert_at.min(self.tabs.len());
        if to > from {
            to -= 1;
        }
        if to == from {
            return;
        }
        let active_id = self.tabs.get(self.active).map(|tab| tab.id);
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        if let Some(id) = active_id {
            self.active = self.tab_index(id).unwrap_or(0);
        }
    }

    /// Applies a tab menu command that does not need the deferred post-frame
    /// close path (reveal, clipboard, new tab).
    fn apply_tab_action(&mut self, ctx: &egui::Context, action: TabMenuAction) {
        match action {
            TabMenuAction::Reveal(path) => {
                if let Err(error) = reveal::reveal(&path) {
                    self.status.show_error(error);
                }
            }
            TabMenuAction::Copy { text, notice } => {
                ctx.copy_text(text);
                self.status.show(notice, Some(NOTICE_TTL));
                ctx.request_repaint_after(NOTICE_TTL);
            }
            TabMenuAction::NewTab => {
                self.new_tab();
            }
            // Bulk closes are handled by the caller; a single close goes through
            // TabStripActions::close so it is deferred past this frame.
            TabMenuAction::CloseOthers(_) | TabMenuAction::CloseRight(_) => {}
        }
    }

    /// Closes every clean tab to the right of `anchor_idx`, or every clean tab
    /// other than it. Tabs with unsaved edits are kept rather than raising one
    /// dialog per tab; the status line reports both counts.
    fn close_tabs_where(&mut self, anchor_idx: usize, right_only: bool) {
        if !self.commit_all_table_edits() {
            return;
        }
        if anchor_idx >= self.tabs.len() {
            return;
        }
        let mut clean = Vec::new();
        let mut unsaved = 0usize;
        for (i, tab) in self.tabs.iter().enumerate() {
            let in_scope = if right_only {
                i > anchor_idx
            } else {
                i != anchor_idx
            };
            if !in_scope {
                continue;
            }
            if tab.doc.as_ref().is_some_and(Doc::is_dirty) {
                unsaved += 1;
            } else {
                clean.push(tab.id);
            }
        }
        for id in &clean {
            if let Some(idx) = self.tab_index(*id) {
                self.close_tab(idx);
            }
        }
        if clean.is_empty() && unsaved == 0 {
            return;
        }
        let closed = clean.len();
        let plural = |n: usize| if n == 1 { "" } else { "s" };
        let message = match (closed, unsaved) {
            (0, kept) => format!("Kept {kept} tab{} with unsaved changes", plural(kept)),
            (closed, 0) => format!("Closed {closed} tab{}", plural(closed)),
            (closed, kept) => format!(
                "Closed {closed} tab{}; kept {kept} with unsaved changes",
                plural(closed)
            ),
        };
        self.status.show(message, None);
    }

    fn close_other_tabs(&mut self, anchor_idx: usize) {
        self.close_tabs_where(anchor_idx, false);
    }

    fn close_tabs_to_right(&mut self, anchor_idx: usize) {
        self.close_tabs_where(anchor_idx, true);
    }

    /// Requests closing the tab at `tab_idx` (Ã— button, middle-click, Ctrl+W):
    /// clean or still-opening tabs close immediately; dirty tabs spawn the native
    /// Save / Don't Save / Cancel worker (05-02, OPEN-01). Requests are ignored
    /// while a prompt is already open for another tab.
    fn request_close(&mut self, ctx: &egui::Context, tab_idx: usize) {
        if self.close_prompt.is_some() {
            return;
        }
        if !self.commit_table_edit(tab_idx) {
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
        if !self.commit_table_edit(self.active) {
            return;
        }
        let Some(tab_id) = self.active_tab().map(|t| t.id) else {
            return;
        };
        let Some(doc) = self.active_doc() else {
            return;
        };
        if doc.tail {
            self.status
                .show("Tailing \u{2014} read-only; turn off Tail to edit", None);
            return;
        }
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
        if !self.commit_table_edit(tab_idx) {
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
        let forced_encoding = self.config.encoding_override(&path);
        let open_options = open::OpenOptions {
            default_encoding: forced_encoding.or_else(|| self.config.default_encoding()),
        };
        self.pending_reload = Some(PendingReload {
            tab: tab_id,
            generation,
            forced_encoding,
            rx: open::spawn_open_with(
                generation,
                path,
                open_options,
                Box::new(move || ctx_c.request_repaint()),
            ),
        });
    }

    /// File > Save As... / Ctrl+Shift+S (D-06, SAVE-03): non-blocking native save
    /// dialog on a background worker.
    fn trigger_save_as(&mut self, ctx: &egui::Context) {
        if !self.commit_table_edit(self.active) {
            return;
        }
        if self.active_doc().is_some_and(|doc| doc.tail) {
            self.status
                .show("Tailing \u{2014} read-only; turn off Tail to edit", None);
            return;
        }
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
                let replay = self
                    .tabs
                    .get_mut(idx)
                    .and_then(|t| t.doc.as_mut())
                    .map(|d| d.replay_journal_checked(&session.records));
                let applied = match replay {
                    Some(Ok(applied)) => applied,
                    Some(Err(error)) => {
                        // WR-1: never delete a rejected journal. Put it back in the
                        // banner so the user can inspect or discard it deliberately.
                        let message = format!(
                            "Recovery journal was not applied: {error}. It is kept for inspection."
                        );
                        self.recovery_sessions.push(session);
                        self.status.show_error(message);
                        ctx.request_repaint_after(NOTICE_TTL);
                        return;
                    }
                    None => 0,
                };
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

    /// Clipboard/selection enablement shared by the Edit menu and the editor's
    /// context menu, so the two cannot drift: copy, cut, paste, select all.
    fn clipboard_actions(&self) -> (bool, bool, bool, bool) {
        self.active_doc()
            .map(|doc| {
                // Copy and Select All stay available in a read-only tab; only the
                // operations that mutate the buffer are gated.
                let readable = !doc.showing_rendered() && !doc.frozen;
                let writable = readable && !doc.read_only;
                let has_selection = !doc.sel.is_empty();
                (
                    readable && has_selection,
                    writable && has_selection && !doc.tail,
                    writable && !doc.tail,
                    readable,
                )
            })
            .unwrap_or((false, false, false, false))
    }

    /// Edit > Read-only: flips the active tab's edit lock. Returns the new
    /// state, or `None` when no document is open.
    fn toggle_read_only(&mut self, ctx: &egui::Context) -> Option<bool> {
        let on = self.active_doc_mut().map(|doc| {
            doc.read_only = !doc.read_only;
            doc.read_only
        })?;
        self.status.show(
            if on {
                "Read-only; editing is blocked"
            } else {
                "Editing is allowed"
            },
            Some(NOTICE_TTL),
        );
        ctx.request_repaint_after(NOTICE_TTL);
        Some(on)
    }

    /// Edit > Copy Full Path: puts the active tab's path on the clipboard.
    /// Returns false for an untitled tab.
    fn copy_active_path(&mut self, ctx: &egui::Context) -> bool {
        let Some(path) = self.active_doc().and_then(|doc| doc.path.clone()) else {
            return false;
        };
        ctx.copy_text(path.display().to_string());
        self.status.show("Full path copied", Some(NOTICE_TTL));
        ctx.request_repaint_after(NOTICE_TTL);
        true
    }

    fn trigger_copy(&mut self, ctx: &egui::Context) {
        let Some(doc) = self.active_doc() else {
            return;
        };
        if doc.showing_rendered() || doc.sel.is_empty() || doc.frozen {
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
        if doc.read_only {
            self.status.show(READ_ONLY_NOTICE, Some(NOTICE_TTL));
            return;
        }
        if doc.showing_rendered() || doc.sel.is_empty() || doc.frozen || doc.tail {
            return;
        }
        let kind = match doc.mode {
            ViewMode::Text => CopyKind::Text,
            ViewMode::Hex => CopyKind::Hex,
        };
        let range = doc.sel.range();
        let bytes = range.end - range.start;
        let out = copy::output_size(kind, bytes);
        match copy::tier(kind, bytes) {
            CopyTier::Immediate => self.start_copy(ctx, kind, Some(range)),
            CopyTier::Confirm => {
                self.pending_clip_op = Some(PendingClipboardOp::Cut { range, kind });
                self.copy_dialog = CopyDialog::new(CopyTier::Confirm, copy_size_text(out));
            }
            CopyTier::OverCap => {
                self.pending_clip_op = None;
                self.copy_dialog = CopyDialog::new(CopyTier::OverCap, copy_size_text(out));
            }
        }
    }

    /// Starts a clipboard read. A menu click produces no egui paste event and the
    /// platform clipboard can be held open by another app, so Windows and Linux
    /// hand the read to a worker; macOS must keep `NSPasteboard` on the main
    /// thread and reads inline there. Either way [`Self::drain_clipboard`] applies
    /// the result on a later frame.
    fn paste_from_clipboard(&mut self, ctx: &egui::Context) {
        if self.active_doc().is_some_and(|doc| doc.read_only) {
            self.status.show(READ_ONLY_NOTICE, Some(NOTICE_TTL));
            return;
        }
        if self.clipboard_read.is_some() {
            // One read at a time: a clipboard owner that never yields must not
            // spawn a thread per keystroke.
            return;
        }
        let Some(tab_id) = self.active_tab().map(|tab| tab.id) else {
            return;
        };
        self.clipboard_target = Some(tab_id);
        let ctx_c = ctx.clone();
        self.clipboard_read = Some(clipboard::spawn_read(Box::new(move || {
            ctx_c.request_repaint()
        })));
    }

    /// Applies a finished clipboard read. A result for a tab that is no longer
    /// active is dropped, so a slow clipboard owner can never paste into a file
    /// the user has since switched to.
    fn drain_clipboard(&mut self) {
        let Some(job) = self.clipboard_read.as_ref() else {
            return;
        };
        let msg = match job.rx.try_recv() {
            Ok(msg) => msg,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.clipboard_read = None;
                self.clipboard_target = None;
                return;
            }
        };
        self.clipboard_read = None;
        let target = self.clipboard_target.take();
        if target.is_none() || target != self.active_tab().map(|tab| tab.id) {
            return;
        }
        match msg {
            ReadMsg::Text(text) => self.trigger_paste(text),
            ReadMsg::NoText => self.status.show("Clipboard has no text", Some(NOTICE_TTL)),
        }
    }

    fn trigger_paste(&mut self, text: String) {
        let Some((mode, tail, frozen, rendered, read_only)) = self.active_doc().map(|doc| {
            (
                doc.mode,
                doc.tail,
                doc.frozen,
                doc.showing_rendered(),
                doc.read_only,
            )
        }) else {
            return;
        };
        if read_only {
            self.status.show(READ_ONLY_NOTICE, Some(NOTICE_TTL));
            return;
        }
        if rendered || frozen || tail || text.is_empty() {
            return;
        }
        if mode == ViewMode::Hex {
            // Hex mode pastes bytes, so the clipboard must be an even run of hex
            // pairs (the same text Ctrl+C writes). Anything else is refused rather
            // than guessed at.
            let Some(bytes) = hexview::parse_hex_bytes(&text) else {
                self.status
                    .show("Clipboard has no hex bytes to paste", Some(NOTICE_TTL));
                return;
            };
            let out = bytes.len() as u64;
            match copy::tier(CopyKind::Text, out) {
                CopyTier::Immediate => self.apply_hex_paste(bytes),
                CopyTier::Confirm => {
                    self.pending_clip_op = Some(PendingClipboardOp::PasteBytes(bytes));
                    self.copy_dialog = CopyDialog::new(CopyTier::Confirm, copy_size_text(out));
                }
                CopyTier::OverCap => {
                    self.pending_clip_op = None;
                    self.copy_dialog = CopyDialog::new(CopyTier::OverCap, copy_size_text(out));
                }
            }
            return;
        }
        let Some(doc) = self.active_doc_mut() else {
            return;
        };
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

    /// Hex paste inserts: a non-empty selection is replaced, and with a bare
    /// caret the bytes are inserted and everything after them shifts. Typed
    /// nibble/ASCII entry stays overwrite-only. Both go through the normal edit
    /// path, so a paste is one undo entry like a text paste.
    fn apply_hex_paste(&mut self, bytes: Vec<u8>) {
        let Some(doc) = self.active_doc_mut() else {
            return;
        };
        let range = doc.sel.range();
        let inserts = range.is_empty();
        let at = range.start;
        let count = bytes.len();
        if let Err(e) = doc.apply_edit(range, &bytes, EditOrigin::Hex, false) {
            doc.frozen = true;
            self.status.show_error(e.to_string());
        } else {
            doc.hex_view.cancel_pending_nibble();
            if inserts {
                // An insert moves every following offset, so say so instead of
                // leaving it to be discovered.
                self.status.show(
                    format!("Inserted {count} bytes at 0x{at:08X}; offsets below shifted"),
                    Some(NOTICE_TTL),
                );
            }
        }
    }

    fn apply_text_intents(&mut self, ctx: &egui::Context, intents: Vec<TextEditIntent>) {
        if self.active_doc().is_some_and(|doc| doc.read_only) {
            if !intents.is_empty() {
                self.status.show(READ_ONLY_NOTICE, Some(NOTICE_TTL));
                ctx.request_repaint_after(NOTICE_TTL);
            }
            return;
        }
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
                TextEditIntent::Delete => self.delete_selection_or_forward(),
            }
        }
    }

    /// Edit > Delete and the Delete key: removes the selection, or one character
    /// after the caret when the selection is empty. Hex removes only a selection,
    /// because a bare caret there is a byte position, not a text caret.
    fn delete_selection_or_forward(&mut self) {
        let Some(doc) = self.active_doc_mut() else {
            return;
        };
        let len = doc.len();
        let range = if !doc.sel.is_empty() {
            doc.sel.range()
        } else if doc.mode == ViewMode::Text && doc.sel.head < len {
            let next = next_char_end(&doc.buffer, doc.sel.head);
            doc.sel.head..next
        } else {
            return;
        };
        let origin = if doc.mode == ViewMode::Hex {
            EditOrigin::Hex
        } else {
            EditOrigin::Text
        };
        if let Err(e) = doc.apply_edit(range, &[], origin, false) {
            doc.frozen = true;
            self.status.show_error(e.to_string());
        }
    }

    fn drain_workers(&mut self, ctx: &egui::Context) {
        // Any user input pauses the background indexer for a short quiet period.
        // A huge file must never make scrolling or typing wait on its scan.
        let input_active = ctx.input(|i| {
            !i.events.is_empty()
                || i.pointer.any_down()
                || i.smooth_scroll_delta != egui::Vec2::ZERO
        });

        // 1. Native File > Open dialog result: opens into a NEW tab (05-02).
        if let Some(rx) = &self.pending_dialog
            && let Ok(picked) = rx.try_recv()
        {
            self.pending_dialog = None;
            if let Some(path) = picked {
                self.add_opening_tab(ctx, path);
            }
        }

        // 1a. Native folder dialog result for the folder browser: the chosen
        // folder becomes the tree root and the panel shows it.
        if let Some(rx) = &self.folder_dialog
            && let Ok(picked) = rx.try_recv()
        {
            self.folder_dialog = None;
            if let Some(dir) = picked {
                self.last_dir = Some(dir.clone());
                self.folder.set_root(dir);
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
            let (tab, reload_gen, forced_encoding) =
                (pending.tab, pending.generation, pending.forced_encoding);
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
                            if let Some(enc) = forced_encoding
                                && doc.encoding != enc
                                && let Err(error) = doc.reinterpret(enc)
                            {
                                self.status.show_error(format!(
                                    "Could not apply the saved encoding: {error}"
                                ));
                            }
                        }
                        self.tabs[idx].markdown_table_states.clear();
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
                        if self.commit_table_edit(self.active) {
                            let adopted = self.active_doc_mut().map(|doc| {
                                let ctx_a = ctx.clone();
                                doc.adopt_external(Box::new(move || ctx_a.request_repaint()))
                            });
                            match adopted {
                                Some(Ok(())) => {
                                    if let Some(p) = self.active_doc().and_then(|d| d.path.clone())
                                    {
                                        self.begin_save_to(ctx, p);
                                    }
                                }
                                Some(Err(e)) => self.status.show_error(e),
                                None => {}
                            }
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

        // 2b. Search and Replace All workers (SRCH-01/03/04).
        self.drain_search_jobs(ctx);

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
                if input_active && let Some(job) = &doc.index_job {
                    job.mark_activity();
                }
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

                if doc.poll_table_job() {
                    ctx.request_repaint();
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
                                if let Some(r) = cut_range {
                                    let origin = if doc.mode == ViewMode::Hex {
                                        EditOrigin::Hex
                                    } else {
                                        EditOrigin::Text
                                    };
                                    if doc.showing_rendered() {
                                        if is_active {
                                            self.status.show(
                                                "Rendered view is read-only; cut cancelled.",
                                                Some(NOTICE_TTL),
                                            );
                                        }
                                    } else if doc.read_only {
                                        if is_active {
                                            self.status.show(
                                                "Read-only; cut cancelled.",
                                                Some(NOTICE_TTL),
                                            );
                                        }
                                    } else if let Err(e) = doc.apply_edit(r, &[], origin, false) {
                                        doc.frozen = true;
                                        if is_active {
                                            self.status.show_error(e.to_string());
                                        }
                                    } else {
                                        doc.hex_view.cancel_pending_nibble();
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
                Self::apply_editor_prefs(&mut doc, &self.config);
                // The saved per-file choice wins over detection. A choice saved
                // under another name is found again by the file's content stamp,
                // so a rename or a copy keeps its codec. Re-interpreting here also
                // clears every cache built from the detected codec.
                let forced = pending.forced_encoding.or_else(|| {
                    doc.content_stamp()
                        .and_then(|stamp| self.config.encoding_override_for_stamp(&stamp))
                });
                if let Some(enc) = forced
                    && doc.encoding != enc
                    && let Err(error) = doc.reinterpret(enc)
                {
                    self.status
                        .show_error(format!("Could not apply the saved encoding: {error}"));
                }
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
                            match doc.replay_journal_checked(&session.records) {
                                Ok(n) => {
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
                                }
                                Err(error) => {
                                    // The journal is invalid or stale. Do not delete it:
                                    // resurface the session so it can be retried/discarded.
                                    let message = format!(
                                        "Recovery journal was not applied: {error}. It is kept for inspection."
                                    );
                                    self.recovery_sessions.push(session);
                                    if idx == self.active {
                                        self.status.show_error(message);
                                        ctx.request_repaint_after(NOTICE_TTL);
                                    }
                                }
                            }
                        } else {
                            self.recovery_sessions.push(session);
                        }
                    }
                }
                if let Some((scroll, caret)) = self.restore_pending.remove(&tab_id) {
                    let len = doc.len();
                    let _ = doc
                        .text_view
                        .jump_to(&doc.buffer, scroll.min(len.saturating_sub(1)));
                    doc.sel = Selection::caret(caret.min(len));
                }
                if let Some(path) = doc.path.clone() {
                    self.config.remember_recent(&path);
                }
                if let Some(tab) = self.tabs.get_mut(idx) {
                    tab.doc = Some(doc);
                    tab.markdown_table_states.clear();
                }
                if self.bench
                    && self.bench_options.workload == Some(Workload::Open)
                    && self.bench_marks.open_ms.is_none()
                    && let Some(start) = self.bench_open_start
                {
                    self.bench_marks.open_ms = Some(self.bench_mark_paint(start));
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

/// Grammar name for a file path, or `None` when the file is painted plain. The
/// hint must match the colours, so a file without a grammar gets no name.
fn language_hint(path: &std::path::Path) -> Option<String> {
    #[cfg(feature = "syntax")]
    {
        crate::syntax::language_name_for_path(path).map(str::to_owned)
    }
    #[cfg(not(feature = "syntax"))]
    {
        let _ = path;
        None
    }
}

/// True when the text view can highlight a file of this size. Over the cap it
/// paints plain, so the status label stays empty too.
fn syntax_size_allowed(len: u64) -> bool {
    #[cfg(feature = "syntax")]
    {
        crate::syntax::file_size_allowed(len)
    }
    #[cfg(not(feature = "syntax"))]
    {
        let _ = len;
        false
    }
}

/// Paints one Settings section. Split from the window so a headless test can
/// render every section: egui windows are not painted by the test harness.
fn settings_body(
    ui: &mut egui::Ui,
    section: SettingsSection,
    draft: &mut SettingsDraft,
    recents: &[String],
    probe: &mut RecentProbe,
    actions: &mut SettingsActions,
) {
    // Fed on every frame the body draws: Files is the only section that lists
    // the recent files, so a switch away from it closes the edge too.
    probe.frame(ui.ctx(), recents, section == SettingsSection::Files);
    match section {
        SettingsSection::General => {
            ui.heading("Theme");
            hint(ui, "Appearance for the editor, panels and menus.");
            ui.horizontal(|ui| {
                ui.radio_value(&mut draft.theme, theme::ThemeMode::Dark, "Dark");
                ui.radio_value(&mut draft.theme, theme::ThemeMode::Light, "Light");
                ui.radio_value(&mut draft.theme, theme::ThemeMode::Auto, "Auto");
            });
            hint(ui, "Auto matches your OS light or dark setting.");
            ui.add_space(12.0);
            ui.separator();
            ui.add_space(8.0);
            ui.heading("Interface scale");
            hint(ui, "Scales text, spacing and both editor views together.");
            ui.add_space(4.0);
            ui.add(
                egui::Slider::new(
                    &mut draft.ui_scale,
                    crate::config::MIN_UI_SCALE..=crate::config::MAX_UI_SCALE,
                )
                .step_by(5.0)
                .suffix("%"),
            );
        }
        SettingsSection::Editor => {
            ui.heading("Text view");
            hint(
                ui,
                "Applies to every open text tab and to files you open later.",
            );
            ui.add_space(4.0);
            ui.checkbox(&mut draft.word_wrap, "Wrap long lines");
            hint(ui, "Files over 64 MB always open unwrapped.");
            ui.add_space(6.0);
            ui.checkbox(&mut draft.line_numbers, "Show line numbers");
            ui.add_space(12.0);
            ui.separator();
            ui.add_space(8.0);
            ui.heading("Font");
            hint(ui, "Size of the text rows in the editor view.");
            ui.add(
                egui::Slider::new(
                    &mut draft.editor_font_size,
                    crate::config::MIN_EDITOR_FONT_SIZE..=crate::config::MAX_EDITOR_FONT_SIZE,
                )
                .suffix(" pt"),
            );
            ui.add_space(12.0);
            ui.separator();
            ui.add_space(8.0);
            let syntax_available = cfg!(feature = "syntax");
            ui.add_enabled(
                syntax_available,
                egui::Checkbox::new(&mut draft.syntax_highlight, "Color code by language"),
            );
            if syntax_available {
                hint(
                    ui,
                    "Covers 100+ file types, including Essbase Calc (.csc) and MDX (.mdx).",
                );
            } else {
                hint(ui, "This build has no syntax highlighting.");
            }
        }
        SettingsSection::NewDocument => {
            ui.heading("New document");
            hint(
                ui,
                "Defaults for File > New and Ctrl+T. Opening a file still detects its own encoding.",
            );
            ui.add_space(4.0);
            ui.label("Encoding");
            hint(
                ui,
                "Used when detection has no clear signal; a BOM or valid UTF-8 still wins.",
            );
            ui.add_space(4.0);
            let selected = draft.encoding.map_or("Auto-detect", Encoding::label);
            egui::ComboBox::from_id_salt("settings_encoding")
                .selected_text(selected)
                .width(200.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut draft.encoding, None, "Auto-detect");
                    for enc in Encoding::ALL {
                        ui.selectable_value(&mut draft.encoding, Some(enc), enc.label());
                    }
                });
            ui.add_space(12.0);
            ui.separator();
            ui.add_space(8.0);
            ui.heading("Line endings");
            hint(ui, "Written for an Untitled document when it is saved.");
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.radio_value(&mut draft.new_eol, EolKind::Lf, "Unix (LF)");
                ui.radio_value(&mut draft.new_eol, EolKind::Crlf, "Windows (CRLF)");
                ui.radio_value(&mut draft.new_eol, EolKind::Cr, "Classic Mac (CR)");
            });
        }
        SettingsSection::Files => {
            ui.heading("Session");
            ui.checkbox(
                &mut draft.restore_session,
                "Reopen the last session's tabs on startup",
            );
            hint(
                ui,
                "Only file-backed tabs are remembered; Untitled tabs never are.",
            );
            ui.add_space(12.0);
            ui.separator();
            ui.add_space(8.0);
            ui.heading("Recent files");
            hint(
                ui,
                "Click an entry to open it; only paths are stored, never content.",
            );
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("Keep");
                ui.add(
                    egui::DragValue::new(&mut draft.recent_limit)
                        .range(0..=crate::config::MAX_RECENT_PATHS as u32)
                        .speed(1)
                        .suffix(" files"),
                )
                .on_hover_text("0 turns the recent-files list off");
            });
            if recents.is_empty() {
                hint(ui, "No recent files yet.");
            } else {
                egui::ScrollArea::vertical()
                    .id_salt("settings_recent")
                    .max_height(112.0)
                    .show(ui, |ui| {
                        for recent in recents {
                            let path = std::path::Path::new(recent);
                            let name = open::display_name(path);
                            let exists = probe.exists(recent);
                            if ui
                                .add_enabled(exists, egui::Button::new(name).frame(false))
                                .on_hover_text(path.display().to_string())
                                .on_disabled_hover_text("The file is no longer on disk")
                                .clicked()
                            {
                                actions.open_recent = Some(path.to_path_buf());
                            }
                        }
                    });
                if ui.button("Clear recent files").clicked() {
                    actions.clear_recent = true;
                }
            }
            ui.add_space(12.0);
            ui.separator();
            ui.add_space(8.0);
            ui.heading("Settings file");
            match crate::config::config_dir().map(|dir| crate::config::config_path_in(&dir)) {
                Some(path) => {
                    let shown = path.display().to_string();
                    ui.label(
                        RichText::new(truncate_middle(&shown, 48))
                            .monospace()
                            .size(11.0)
                            .color(theme::muted()),
                    )
                    .on_hover_text(shown);
                    if ui
                        .button("Show in file manager")
                        .on_hover_text(
                            "Reveal config.json; preferences, recents and the session live there",
                        )
                        .clicked()
                    {
                        actions.reveal_settings = true;
                    }
                }
                None => hint(ui, "No settings directory could be found on this system."),
            }
        }
        SettingsSection::Markdown => {
            ui.heading("Markdown preview");
            hint(ui, "Margins around rendered Markdown, in logical pixels.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label("Horizontal margin");
                ui.add(
                    egui::DragValue::new(&mut draft.markdown_h)
                        .range(0..=MAX_MARKDOWN_MARGIN)
                        .speed(1)
                        .suffix(" px"),
                );
            });
            ui.add(
                egui::Slider::new(&mut draft.markdown_h, 0..=MAX_MARKDOWN_MARGIN).show_value(false),
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("Vertical margin");
                ui.add(
                    egui::DragValue::new(&mut draft.markdown_v)
                        .range(0..=MAX_MARKDOWN_MARGIN)
                        .speed(1)
                        .suffix(" px"),
                );
            });
            ui.add(
                egui::Slider::new(&mut draft.markdown_v, 0..=MAX_MARKDOWN_MARGIN).show_value(false),
            );
            ui.add_space(12.0);
            ui.separator();
            ui.add_space(8.0);
            ui.heading("Text");
            hint(
                ui,
                "Body text size. Headings grow with it. A width limit keeps lines short on a wide screen; 0 fills the window.",
            );
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("Body text");
                ui.add(
                    egui::Slider::new(
                        &mut draft.markdown_body,
                        crate::config::MIN_MARKDOWN_BODY_SIZE
                            ..=crate::config::MAX_MARKDOWN_BODY_SIZE,
                    )
                    .suffix(" pt"),
                );
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("Content width");
                ui.add(
                    egui::Slider::new(
                        &mut draft.markdown_width,
                        0..=crate::config::MAX_MARKDOWN_CONTENT_WIDTH,
                    )
                    .suffix(" px"),
                )
                .on_hover_text("0 fills the window");
            });
            ui.add_space(12.0);
            ui.separator();
            ui.add_space(8.0);
            ui.heading("Code blocks");
            hint(
                ui,
                "Colors for fenced code. Light and dark follow the appearance picked under Appearance.",
            );
            ui.add_space(4.0);
            let syntax_available = cfg!(feature = "syntax");
            ui.add_enabled_ui(syntax_available, |ui| {
                for (label, choice) in [
                    ("Light", &mut draft.markdown_code_light),
                    ("Dark", &mut draft.markdown_code_dark),
                ] {
                    ui.horizontal(|ui| {
                        ui.label(label);
                        egui::ComboBox::from_id_salt(format!("settings_md_code_{label}"))
                            .selected_text(choice.name())
                            .width(160.0)
                            .show_ui(ui, |ui| {
                                for option in theme::CodeTheme::ALL {
                                    ui.selectable_value(choice, option, option.name());
                                }
                            });
                    });
                }
            });
            if !syntax_available {
                hint(ui, "This build has no syntax highlighting.");
            }
        }
    }
}

/// Disk state of a recent-files list. File > Recent Files and Settings → Files
/// each keep one. One `is_file` call can take seconds when a recent path sits
/// on an offline network drive, so the check runs on a worker thread. The list
/// never waits on a slow path. The rows use the last answer. A path with no
/// answer yet stays enabled, and an opening of it reports its own error.
#[derive(Default)]
struct RecentProbe {
    /// One `(path, alive)` pair per path of the last answer, in the order
    /// they were checked. `alive` is true when the file was on disk.
    rows: Vec<(String, bool)>,
    /// The check in flight, if any.
    pending: Option<Receiver<Vec<(String, bool)>>>,
    /// The list was on screen on the last frame.
    open: bool,
}

impl RecentProbe {
    /// Feeds one frame of the list. `open` is false on every frame the list is
    /// not drawn, so a close shows up as an edge.
    fn frame(&mut self, ctx: &egui::Context, recents: &[String], open: bool) {
        self.poll();
        if open && !self.open {
            // The list just appeared: check the disk again, off the UI thread.
            self.start(ctx, recents);
        }
        self.open = open;
    }

    /// Marks the list as gone from the screen, so the next time it appears
    /// checks the disk again. For a list that stops drawing as a whole.
    fn close(&mut self) {
        self.open = false;
    }

    /// True when `path` was on disk at the last check, or is not checked yet.
    fn exists(&self, path: &str) -> bool {
        self.rows
            .iter()
            .find(|(p, _)| p == path)
            .is_none_or(|(_, alive)| *alive)
    }

    /// Starts one check of `recents` on a worker thread.
    fn start(&mut self, ctx: &egui::Context, recents: &[String]) {
        if self.pending.is_some() {
            // The check of the previous opening still runs; keep its answer.
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let wake = ctx.clone();
        let work = recents.to_vec();
        // If the spawn fails, `tx` drops with the closure and `poll` sees a
        // closed channel, so the next opening tries again.
        let _ = std::thread::Builder::new()
            .name("whim-recent-check".to_owned())
            .spawn(move || {
                let rows = work
                    .iter()
                    .map(|p| (p.clone(), std::path::Path::new(p).is_file()))
                    .collect();
                let _ = tx.send(rows);
                wake.request_repaint();
            });
        self.pending = Some(rx);
    }

    /// Takes the worker's answer, if it is ready.
    fn poll(&mut self) {
        let Some(rx) = &self.pending else {
            return;
        };
        match rx.try_recv() {
            Ok(rows) => {
                self.rows = rows;
                self.pending = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            // The worker stopped without an answer: the next opening retries.
            Err(std::sync::mpsc::TryRecvError::Disconnected) => self.pending = None,
        }
    }
}

/// One row of File > Recent Files: the name to show and the full path.
fn recent_label(recent: &str) -> (String, String) {
    let path = std::path::Path::new(recent);
    (open::display_name(path), path.display().to_string())
}

/// File > Recent Files. A path whose file is gone stays listed but disabled, so
/// a list never shrinks without the user acting. `probe` holds the disk state
/// from the check that started when the submenu opened.
fn recent_files_menu(
    ui: &mut egui::Ui,
    recents: &[String],
    probe: &RecentProbe,
) -> Option<PathBuf> {
    if recents.is_empty() {
        ui.label(RichText::new("No recent files").color(theme::muted()));
        return None;
    }
    let mut picked = None;
    for recent in recents {
        let (name, full) = recent_label(recent);
        if ui
            .add_enabled(probe.exists(recent), egui::Button::new(name))
            .on_hover_text(full)
            .on_disabled_hover_text("The file is no longer on disk")
            .clicked()
        {
            picked = Some(PathBuf::from(recent));
        }
    }
    picked
}

/// One-line muted explanation under a Settings heading.
fn hint(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(12.0).color(theme::muted()));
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

/// Brings the window forward when a forwarded launch adds a tab (OPEN-05).
///
/// Windows is raised directly instead of via `ViewportCommand::Focus`: winit's
/// Windows focus path injects a synthetic Alt keypress to defeat the foreground
/// lock, which can leak into whatever else is running. The forwarding process
/// already handed this process the foreground right, so `SetForegroundWindow`
/// is enough here. The raise itself lives in [`crate::instance::raise_window`],
/// which the accept thread also calls to restore a minimized window.
#[cfg(windows)]
fn raise_window(_ctx: &egui::Context, frame: &eframe::Frame) {
    if let Some(window) = window_handle(frame) {
        crate::instance::raise_window(window);
    }
}

/// eframe's live Win32 window handle. The UI thread records it on every frame so
/// the accept thread can restore a minimized window before asking for a repaint.
#[cfg(windows)]
fn window_handle(frame: &eframe::Frame) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
    match frame.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
        _ => None,
    }
}

#[cfg(not(windows))]
fn raise_window(ctx: &egui::Context, _frame: &eframe::Frame) {
    // The compositor may refuse activation, but asking is the correct request.
    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
}

impl WhimApp {
    /// The copy-size modal sits above every view, so it takes Esc before them;
    /// closing it also drops the clip operation it was asking about. Returns
    /// whether this keystroke closed it.
    fn claim_modal_escape(&mut self, ctx: &egui::Context) -> bool {
        if !self.copy_dialog.shown() {
            return false;
        }
        if !ctx.input_mut(|i| i.consume_shortcut(&Shortcuts::escape())) {
            return false;
        }
        self.copy_dialog.open = false;
        self.pending_clip_op = None;
        true
    }

    /// The Esc priority chain (D-12): Go-to box > Settings > About > cancel
    /// Replace All > cancel search > close search panel > cancel save > cancel
    /// copy > cancel indexing. A first Esc while searching cancels but keeps the
    /// panel; a second closes it. Returns whether this keystroke dismissed
    /// something, so the caller can take the key before the view under the panel
    /// sees it and clears a selection of its own.
    fn dismiss_with_escape(&mut self, ctx: &egui::Context) -> bool {
        if self.goto_visible {
            self.goto_visible = false;
            return true;
        }
        if self.show_settings {
            self.set_settings_open(ctx, false);
            return true;
        }
        if self.show_shortcuts {
            self.show_shortcuts = false;
            return true;
        }
        if self.show_about {
            self.show_about = false;
            return true;
        }
        if self.active_tab().is_some_and(|tab| {
            tab.search.open
                || tab.search.running
                || tab.doc.as_ref().is_some_and(Doc::replace_running)
        }) {
            if let Some(tab) = self.tabs.get_mut(self.active) {
                if tab.doc.as_ref().is_some_and(Doc::replace_running) {
                    if let Some(doc) = tab.doc.as_mut() {
                        doc.cancel_replace_all();
                    }
                } else if tab.search.running {
                    tab.search.cancel_running();
                } else {
                    tab.search.close();
                }
            }
            return true;
        }
        let Some(doc) = self.active_doc_mut() else {
            return false;
        };
        if doc.save_job.is_some() {
            doc.cancel_save();
            true
        } else if doc.copy_job.is_some() {
            doc.cancel_copy();
            doc.copying_label = None;
            true
        } else if doc.index_job.is_some() {
            doc.cancel_index();
            true
        } else {
            false
        }
    }
}

/// The frame of the central view. It keeps no margin, so an editor can draw to
/// the edge, but it must fill the page: the text and hex views paint their own
/// background, while the Markdown preview and the empty and error states paint
/// nothing. A transparent frame shows the raw window color there, and light-mode
/// text on it is unreadable.
fn central_frame(mode: theme::ThemeMode) -> egui::Frame {
    egui::Frame::NONE.fill(theme::palette_for(mode).dominant)
}

impl eframe::App for WhimApp {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.follow_auto_theme(&ctx);
        #[cfg(windows)]
        if let Some(incoming) = self.incoming.as_ref()
            && let Some(window) = window_handle(frame)
        {
            incoming.attach_window(window);
        }
        if self.bench_scroll_active && !self.bench_finished {
            self.bench_frame_start = Some(Instant::now());
        }
        self.clock.on_frame(&ctx);
        // The interface scale is owned by Settings. egui can only apply it after
        // a frame has reported the native pixels-per-point, so the stored value
        // is handed over once, and again whenever the setting changes.
        if self.ui_scale_dirty {
            self.ui_scale_dirty = false;
            ctx.set_zoom_factor(self.config.ui_scale as f32 / 100.0);
            ctx.request_repaint();
        }
        self.flush_pending_ui_scale(&ctx);
        if self.bench_pending_finish {
            self.bench_finish();
        }
        self.status.poll();
        self.drain_workers(&ctx);
        self.drain_clipboard();

        // Phase 8: a second launch forwards paths over the per-user endpoint.
        let mut forwarded_all = Vec::new();
        if let Some(rx) = self.incoming.as_ref() {
            while let Ok(paths) = rx.try_recv() {
                forwarded_all.push(paths);
            }
        }
        if !forwarded_all.is_empty() {
            for paths in forwarded_all {
                for path in paths {
                    self.open_or_focus(&ctx, path);
                }
            }
            raise_window(&ctx, frame);
        }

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
        let mut any_tailing = false;
        let mut tail_truncated = false;
        let mut tail_gone = false;
        for idx in 0..self.tabs.len() {
            let Some(doc) = self.tabs.get_mut(idx).and_then(|t| t.doc.as_mut()) else {
                continue;
            };
            if !doc.tail {
                continue;
            }
            any_tailing = true;
            match doc.poll_tail(now) {
                crate::doc::TailPoll::Appended(_) => {
                    if idx == active_idx && doc.tail_follow {
                        let _ = doc.text_view.scroll_to_end(&doc.buffer);
                    }
                }
                crate::doc::TailPoll::Truncated => {
                    if idx == active_idx {
                        tail_truncated = true;
                    }
                }
                crate::doc::TailPoll::Gone => {
                    if idx == active_idx {
                        tail_gone = true;
                    }
                }
                crate::doc::TailPoll::NA | crate::doc::TailPoll::Unchanged => {}
            }
        }
        if tail_truncated {
            self.status
                .show("File truncated \u{2014} tail stopped", None);
        }
        if tail_gone {
            self.status
                .show_error("File unavailable \u{2014} tail stopped");
        }
        if any_tailing {
            ctx.request_repaint_after(crate::doc::Doc::TAIL_POLL);
        }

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

        // Save commands run after the central panel so an edit made in this frame
        // (including a table cell) is in the buffer before the save snapshot.
        let mut save_after_ui = false;
        let mut save_as_after_ui = false;
        // Close commands also run after the central panel, so a cell edit typed
        // in this frame is committed before the close prompt is raised.
        let mut close_after_ui = None;
        // A recent-file pick opens after the menu bar, so the new tab exists
        // before the tab strip lays out this frame.
        let mut recent_after_ui: Option<PathBuf> = None;

        // Global shortcuts, defined once in `Shortcuts` so the Help window
        // lists exactly the keys this loop listens for.
        let sc = Shortcuts::new();

        if !self.copy_dialog.shown() && ui.input_mut(|i| i.consume_shortcut(&sc.settings)) {
            self.set_settings_open(&ctx, true);
        }
        // Settings is modal: commands behind it are disabled until it closes.
        if !self.show_settings {
            if ui.input_mut(|i| i.consume_shortcut(&sc.quit)) && self.commit_all_table_edits() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            if ui.input_mut(|i| i.consume_shortcut(&sc.new)) {
                self.new_tab();
            }
            if ui.input_mut(|i| i.consume_shortcut(&sc.new_tab)) {
                // Ctrl+T (05-02, OPEN-01): new Untitled tab after the active one.
                self.add_tab();
            }
            if !self.tabs.is_empty() {
                let count = self.tabs.len();
                let target = ui.input_mut(|i| {
                    tab_cycle_target(i, self.active, count, &sc.next_tab, &sc.prev_tab)
                });
                if let Some(target) = target {
                    self.activate(target);
                }
            }
            if ui.input_mut(|i| i.consume_shortcut(&sc.close)) {
                // Ctrl+W (05-02): close the active tab through the prompt flow.
                // Deferred until after the central panel, like saves.
                close_after_ui = Some(self.active);
            }
            if ui.input_mut(|i| i.consume_shortcut(&sc.open)) && self.pending_dialog.is_none() {
                self.pending_dialog = Some(open_dialog_worker(ctx.clone(), self.last_dir.clone()));
            }
            if self.active_doc().is_some() {
                if ui.input_mut(|i| i.consume_shortcut(&sc.hex))
                    && let Some(doc) = self.active_doc_mut()
                {
                    doc.toggle_mode();
                } else if ui.input_mut(|i| i.consume_shortcut(&sc.replace)) {
                    self.open_search(true);
                } else if ui.input_mut(|i| i.consume_shortcut(&sc.find)) {
                    self.open_search(false);
                }
                if ui.input_mut(|i| i.consume_shortcut(&sc.save)) {
                    save_after_ui = true;
                }
                if ui.input_mut(|i| i.consume_shortcut(&sc.save_as)) {
                    save_as_after_ui = true;
                }
                if ui.input_mut(|i| i.consume_shortcut(&sc.goto)) {
                    self.goto_visible = true;
                    self.goto_just_opened = true;
                }
                if ui.input_mut(|i| i.consume_shortcut(&sc.wrap))
                    && let Some(doc) = self.active_doc_mut()
                    && !doc.showing_rendered()
                {
                    doc.text_view.wrap = !doc.text_view.wrap;
                    if doc.text_view.wrap && doc.len() > LARGE_WRAP_LIMIT {
                        self.status
                            .show("Word wrap off for large files", Some(NOTICE_TTL));
                        ctx.request_repaint_after(NOTICE_TTL);
                    }
                }
                if !self.copy_dialog.shown() && ui.input_mut(|i| i.consume_shortcut(&sc.markdown)) {
                    self.toggle_markdown_active();
                }
                if !self.goto_visible
                    && !self.copy_dialog.shown()
                    && !self.show_about
                    && !self.show_settings
                {
                    let (table_view, markdown_view) = self
                        .active_doc()
                        .map(|d| (d.showing_table(), d.showing_markdown()))
                        .unwrap_or((false, false));
                    // A focused cell editor owns Ctrl+Z/Ctrl+Y/Ctrl+C, so only run the
                    // document-level command when no widget has keyboard focus.
                    let widget_focused = ctx.memory(|memory| memory.focused().is_some());
                    let can_undo_document = !table_view
                        && !widget_focused
                        && !self
                            .active_doc()
                            .is_some_and(|doc| doc.tail || doc.read_only);
                    if can_undo_document
                        && ui.input_mut(|i| {
                            i.consume_shortcut(&sc.redo_shift) || i.consume_shortcut(&sc.redo)
                        })
                        && self.commit_table_edit(self.active)
                        && let Some(doc) = self.active_doc_mut()
                        && doc.redo()
                    {
                        let _ = doc
                            .text_view
                            .ensure_caret_visible(&doc.buffer, doc.sel.head);
                    }
                    if can_undo_document
                        && ui.input_mut(|i| i.consume_shortcut(&sc.undo))
                        && self.commit_table_edit(self.active)
                        && let Some(doc) = self.active_doc_mut()
                        && doc.undo()
                    {
                        let _ = doc
                            .text_view
                            .ensure_caret_visible(&doc.buffer, doc.sel.head);
                    }
                    if !table_view
                        && !markdown_view
                        && ui.input_mut(|i| i.consume_shortcut(&sc.copy))
                    {
                        self.trigger_copy(&ctx);
                    }
                    if !table_view
                        && !markdown_view
                        && !self.active_doc().is_some_and(|doc| doc.tail)
                        && ui.input_mut(|i| i.consume_shortcut(&sc.cut))
                    {
                        self.trigger_cut(&ctx);
                    }
                    // The text view consumes Ctrl+V itself as a paste event; the
                    // hex view has no such event, so it reads the clipboard here.
                    if !table_view
                        && !markdown_view
                        && self
                            .active_doc()
                            .is_some_and(|doc| doc.mode == ViewMode::Hex)
                        && ui.input_mut(|i| i.consume_shortcut(&sc.paste))
                    {
                        self.paste_from_clipboard(&ctx);
                    }
                }
            }
        }

        // F3 / Shift+F3 search navigation (SRCH-02). Enter belongs to the query
        // field; the global path only handles Enter when no widget is focused, so
        // the editor's normal newline is never swallowed.
        let search_open = self.active_tab().is_some_and(|tab| tab.search.open);
        if ui.input_mut(|i| i.consume_shortcut(&sc.find_prev)) {
            self.f3_nav(&ctx, false);
        } else if ui.input_mut(|i| i.consume_shortcut(&sc.find_next)) {
            self.f3_nav(&ctx, true);
        } else if search_open && ctx.memory(|memory| memory.focused().is_none()) {
            if ui.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::Enter)) {
                self.f3_nav(&ctx, false);
            } else if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) {
                self.f3_nav(&ctx, true);
            }
        }

        // Esc priority (D-12). A branch that acts takes the keystroke with it, so
        // one press never dismisses two things. The modal is top-most, so it gets
        // first refusal on the key; the views under it never see a press it took.
        if !self.claim_modal_escape(&ctx)
            && ctx.input(|i| i.key_pressed(Key::Escape))
            && self.dismiss_with_escape(&ctx)
        {
            ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        }

        let new_text = ctx.format_shortcut(&sc.new);
        let new_tab_text = ctx.format_shortcut(&sc.new_tab);
        let open_text = ctx.format_shortcut(&sc.open);
        let save_text = ctx.format_shortcut(&sc.save);
        let save_as_text = ctx.format_shortcut(&sc.save_as);
        let quit_text = ctx.format_shortcut(&sc.quit);
        let close_text = ctx.format_shortcut(&sc.close);
        let undo_text = ctx.format_shortcut(&sc.undo);
        let redo_text = ctx.format_shortcut(&sc.redo);
        let cut_text_sc = ctx.format_shortcut(&sc.cut);
        let copy_text_sc = ctx.format_shortcut(&sc.copy);
        let paste_text_sc = ctx.format_shortcut(&sc.paste);
        let select_all_text = ctx.format_shortcut(&sc.select_all);
        let goto_text = ctx.format_shortcut(&sc.goto);
        let find_text = ctx.format_shortcut(&sc.find);
        let replace_text = ctx.format_shortcut(&sc.replace);
        let hex_text = ctx.format_shortcut(&sc.hex);
        let wrap_text = ctx.format_shortcut(&sc.wrap);
        let markdown_text = ctx.format_shortcut(&sc.markdown);
        let settings_text = ctx.format_shortcut(&sc.settings);

        // Menu bar (24 pt).
        egui::Panel::top("menu")
            .exact_size(24.0)
            .frame(
                egui::Frame::NONE
                    .fill(theme::secondary())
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
                        let mut recent_open = false;
                        ui.menu_button("Recent Files", |ui| {
                            recent_open = true;
                            if let Some(path) =
                                recent_files_menu(ui, &self.config.recent_paths, &self.recent_probe)
                            {
                                recent_after_ui = Some(path);
                                ui.close();
                            }
                        });
                        // Fed every frame the File menu draws, so the probe sees
                        // the opening and the closing of the submenu.
                        self.recent_probe
                            .frame(&ctx, &self.config.recent_paths, recent_open);
                        ui.separator();
                        let folder_lbl = checked_label(self.folder.open, "Folder Browser");
                        if ui
                            .add(egui::Button::new(folder_lbl))
                            .on_hover_text(
                                "Lists a folder on the left; click a file to open it in a tab",
                            )
                            .clicked()
                        {
                            self.folder.open = !self.folder.open;
                            ui.close();
                        }
                        ui.separator();
                        let pending_table_edit = self
                            .active_tab()
                            .is_some_and(|t| t.markdown_table_states.has_pending_edit());
                        let save_enabled = self
                            .active_doc()
                            .map(|d| {
                                !d.tail
                                    && save_menu_enabled(
                                        true,
                                        d.is_dirty() || pending_table_edit,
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
                            save_after_ui = true;
                            ui.close();
                        }
                        // Save As stays ENABLED while path_gone: the open handle
                        // survives unlink on Windows/Unix, so the snapshot can
                        // usually still be streamed to a new location (SAVE-07).
                        let save_as_enabled =
                            self.active_doc().is_some_and(|d| !d.tail);
                        if ui
                            .add_enabled(
                                save_as_enabled,
                                egui::Button::new("Save As...").shortcut_text(save_as_text),
                            )
                            .clicked()
                        {
                            save_as_after_ui = true;
                            ui.close();
                        }
                        ui.separator();
                        if ui
                            .button("Set as Default App...")
                            .on_hover_text(
                                "Register Whim as a candidate default app for supported file types",
                            )
                            .clicked()
                        {
                            match crate::assoc::register_default_app() {
                                Ok(message) => self.status.show(message, None),
                                Err(error) => self.status.show_error(error),
                            }
                            ui.close();
                        }
                        ui.separator();
                        if ui
                            .add(egui::Button::new("Quit").shortcut_text(quit_text))
                            .clicked()
                            && self.commit_all_table_edits()
                        {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    });
                    ui.menu_button("Edit", |ui| {
                        let has_doc = self.active_doc().is_some();
                        if ui
                            .add_enabled(
                                has_doc,
                                egui::Button::new("Find...").shortcut_text(find_text),
                            )
                            .clicked()
                        {
                            self.open_search(false);
                            ui.close();
                        }
                        if ui
                            .add_enabled(
                                has_doc,
                                egui::Button::new("Replace...").shortcut_text(replace_text),
                            )
                            .clicked()
                        {
                            self.open_search(true);
                            ui.close();
                        }
                        ui.separator();
                        let (can_copy, can_cut, can_paste, can_select_all) =
                            self.clipboard_actions();
                        let (can_undo, can_redo) = self
                            .active_doc()
                            .map(|d| {
                                // Markdown tables are source-backed and undoable even
                                // though the surrounding text remains read-only.
                                let can_undo_text = !d.showing_table();
                                (
                                    d.undo.can_undo()
                                        && !d.frozen
                                        && !d.read_only
                                        && can_undo_text
                                        && !d.tail,
                                    d.undo.can_redo()
                                        && !d.frozen
                                        && !d.read_only
                                        && can_undo_text
                                        && !d.tail,
                                )
                            })
                            .unwrap_or((false, false));
                        if ui
                            .add_enabled(
                                can_undo,
                                egui::Button::new("Undo").shortcut_text(undo_text),
                            )
                            .clicked()
                        {
                            if self.commit_table_edit(self.active)
                                && let Some(doc) = self.active_doc_mut()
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
                            if self.commit_table_edit(self.active)
                                && let Some(doc) = self.active_doc_mut()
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
                        if ui
                            .add_enabled(
                                can_paste,
                                egui::Button::new("Paste").shortcut_text(paste_text_sc),
                            )
                            .clicked()
                        {
                            self.paste_from_clipboard(&ctx);
                            ui.close();
                        }
                        let delete_text = ctx.format_shortcut(&sc.delete);
                        let can_delete = self.active_doc().is_some_and(|doc| {
                            let editable = !doc.showing_rendered()
                                && !doc.frozen
                                && !doc.read_only
                                && !doc.tail
                                && !doc.save_in_progress();
                            // Hex has a byte caret, so only a selection is removable.
                            let removable = !doc.sel.is_empty()
                                || (doc.mode == ViewMode::Text && doc.sel.head < doc.len());
                            editable && removable
                        });
                        if ui
                            .add_enabled(
                                can_delete,
                                egui::Button::new("Delete").shortcut_text(delete_text),
                            )
                            .clicked()
                        {
                            self.delete_selection_or_forward();
                            ui.close();
                        }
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
                        ui.separator();
                        let has_path = self.active_doc().is_some_and(|doc| doc.path.is_some());
                        if ui
                            .add_enabled(has_path, egui::Button::new("Copy Full Path"))
                            .clicked()
                        {
                            self.copy_active_path(&ctx);
                            ui.close();
                        }
                        ui.separator();
                        let read_only_on = self.active_doc().is_some_and(|doc| doc.read_only);
                        let read_only_lbl = checked_label(read_only_on, "Read-only");
                        if ui
                            .add_enabled(has_doc, egui::Button::new(read_only_lbl))
                            .on_hover_text("Refuse edits to this tab until you turn this off")
                            .clicked()
                        {
                            self.toggle_read_only(&ctx);
                            ui.close();
                        }
                    });
                    ui.menu_button("View", |ui| {
                        let has_doc = self.active_doc().is_some();
                        let (wrap_on, ln_on, hex_on, is_md, md_on, is_table, table_on) = self
                            .active_doc()
                            .map(|d| {
                                (
                                    d.text_view.wrap,
                                    d.text_view.line_numbers,
                                    d.mode == ViewMode::Hex,
                                    d.is_markdown(),
                                    d.showing_markdown(),
                                    d.is_tabular(),
                                    d.showing_table(),
                                )
                            })
                            .unwrap_or((true, true, false, false, false, false, false));
                        let wrap_lbl = checked_label(wrap_on, "Word wrap");
                        if ui
                            .add_enabled(
                                has_doc && !hex_on && !md_on && !table_on,
                                egui::Button::new(wrap_lbl).shortcut_text(wrap_text),
                            )
                            .clicked()
                        {
                            if let Some(doc) = self.active_doc_mut() {
                                doc.text_view.wrap = !doc.text_view.wrap;
                            }
                            ui.close();
                        }
                        let ln_lbl = checked_label(ln_on, "Line numbers");
                        if ui
                            .add_enabled(
                                has_doc && !hex_on && !md_on && !table_on,
                                egui::Button::new(ln_lbl),
                            )
                            .clicked()
                        {
                            if let Some(doc) = self.active_doc_mut() {
                                doc.text_view.line_numbers = !doc.text_view.line_numbers;
                            }
                            ui.close();
                        }
                        let md_lbl = checked_label(md_on, "Rendered Markdown");
                        let md_resp = ui.add_enabled(
                            has_doc && !hex_on && is_md && !self.copy_dialog.shown(),
                            egui::Button::new(md_lbl).shortcut_text(markdown_text),
                        );
                        let md_resp = if is_md {
                            md_resp
                        } else {
                            md_resp.on_disabled_hover_text("Only Markdown files can be rendered")
                        };
                        if md_resp.clicked() {
                            self.toggle_markdown_active();
                            ui.close();
                        }
                        let table_lbl = checked_label(table_on, "Rendered Table");
                        let is_parquet = self.active_doc().is_some_and(|doc| doc.is_parquet());
                        let table_resp = ui.add_enabled(
                            has_doc
                                && !hex_on
                                && is_table
                                && !is_parquet
                                && !self.copy_dialog.shown(),
                            egui::Button::new(table_lbl),
                        );
                        let table_resp = if is_parquet {
                            table_resp.on_disabled_hover_text(
                                "Parquet files always open in the read-only table view",
                            )
                        } else if !is_table {
                            table_resp.on_disabled_hover_text(
                                "Only CSV, TSV and Parquet files can be shown as a table",
                            )
                        } else {
                            table_resp
                        };
                        if table_resp.clicked() {
                            if let Some(doc) = self.active_doc_mut() {
                                doc.toggle_table();
                            }
                            ui.close();
                        }
                        let hex_lbl = checked_label(hex_on, "Hex view");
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
                        let tail_on = self.active_doc().is_some_and(|doc| doc.tail);
                        let tail_lbl = checked_label(tail_on, "Tail (Follow File)");
                        if ui
                            .add_enabled(has_doc, egui::Button::new(tail_lbl))
                            .on_hover_text("Follow appended data; editing is disabled while tailing")
                            .clicked()
                        {
                            let result = self
                                .active_doc_mut()
                                .map(|doc| doc.set_tail(!doc.tail))
                                .unwrap_or(Ok(()));
                            if let Err(error) = result {
                                self.status.show_error(error);
                            }
                            ui.close();
                        }
                        ui.separator();
                        let marker_lbl = checked_label(self.diag_codec, "Show codec marker");
                        if ui
                            .add(egui::Button::new(marker_lbl))
                            .on_hover_text("Names the codec of the painted rows; used to diagnose wrong text")
                            .clicked()
                        {
                            self.diag_codec = !self.diag_codec;
                            ui.close();
                        }
                        ui.separator();
                        ui.menu_button("Theme", |ui| {
                            let current = self.config.theme;
                            for (mode, label) in [
                                (theme::ThemeMode::Dark, "Dark"),
                                (theme::ThemeMode::Light, "Light"),
                                (theme::ThemeMode::Auto, "Auto"),
                            ] {
                                if ui.selectable_label(current == mode, label).clicked() {
                                    self.set_theme(&ctx, mode);
                                    ui.close();
                                }
                            }
                        });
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
                    ui.menu_button("Settings", |ui| {
                        if ui
                            .add(egui::Button::new("Settings...").shortcut_text(settings_text))
                            .clicked()
                        {
                            self.show_settings = true;
                            ui.close();
                        }
                    });
                    ui.menu_button("Help", |ui| {
                        if ui.button("Keyboard Shortcuts").clicked() {
                            self.show_shortcuts = true;
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("About Whim").clicked() {
                            self.show_about = true;
                            ui.close();
                        }
                        if ui
                            .button("Copy diagnostics")
                            .on_hover_text(
                                "Copy the codec, size and first bytes of the active file",
                            )
                            .clicked()
                        {
                            let text = self.diagnostics_text();
                            ui.ctx().copy_text(text);
                            self.status.show("Diagnostics copied", None);
                            ui.close();
                        }
                    });
                });
            });

        // Tab strip (24 pt, UI-SPEC D-08/D-11, 05-02 OPEN-01): visible when at
        // least one tab is open; `â€¢` dirty prefix, `Ã—` close button on hover/active,
        // accent underline on the active tab, and horizontal scrolling on overflow
        // (mouse wheel over the strip, or the `<`/`>` buttons at its far end).
        // Each tab is one custom-painted widget (title, close glyph and drag hit
        // area share it) with no per-tab layout cache; the title string and galley
        // are the only per-tab work, so hundreds of tabs stay responsive. Drag to
        // reorder, middle-click to close, right-click for path and bulk-close actions.
        let scroll_request = self.tab_scroll_request.take();
        let tab_actions = self.tab_strip(
            ui,
            &close_text,
            &new_tab_text,
            self.scroll_active_tab,
            scroll_request,
        );
        self.scroll_active_tab = false;
        if let Some(offset) = tab_actions.scroll_to {
            self.tab_scroll_request = Some(offset);
            ctx.request_repaint();
        }
        if let Some(i) = tab_actions.activate {
            self.activate(i);
        }
        if let Some((from, at)) = tab_actions.move_to {
            self.move_tab(from, at);
        }
        if tab_actions.new_tab {
            self.new_tab();
        }
        match tab_actions.menu {
            Some(TabMenuAction::CloseOthers(i)) => self.close_other_tabs(i),
            Some(TabMenuAction::CloseRight(i)) => self.close_tabs_to_right(i),
            Some(action) => self.apply_tab_action(&ctx, action),
            None => {}
        }
        if let Some(i) = tab_actions.close {
            close_after_ui = Some(i);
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
                        .fill(theme::secondary())
                        .inner_margin(egui::Margin::symmetric(12, 0)),
                )
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.label(
                            RichText::new(format!("Unsaved edits found for {banner_name}."))
                                .size(12.0)
                                .color(theme::text()),
                        );
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Recover").size(12.0).color(theme::accent()),
                                )
                                .frame(false),
                            )
                            .on_hover_text("Restore the unsaved edits from the recovery journal")
                            .clicked()
                        {
                            recover = true;
                        }
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Discard").size(12.0).color(theme::muted()),
                                )
                                .frame(false),
                            )
                            .on_hover_text(
                                "Delete the recovery journal; unsaved edits will be lost",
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
        let show_binary_banner = self.active_doc().is_some_and(|d| {
            d.binary && !d.binary_banner_dismissed && d.mode == ViewMode::Text && !d.showing_table()
        });
        if show_binary_banner {
            let mut switch_hex = false;
            let mut dismiss = false;
            egui::Panel::top("binary_banner")
                .exact_size(theme::BANNER_H)
                .frame(
                    egui::Frame::NONE
                        .fill(theme::secondary())
                        .inner_margin(egui::Margin::symmetric(12, 0)),
                )
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.label(
                            RichText::new("This looks like a binary file.")
                                .size(12.0)
                                .color(theme::text()),
                        );
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("View as hex")
                                        .size(12.0)
                                        .color(theme::accent()),
                                )
                                .frame(false),
                            )
                            .on_hover_text("Open this file in the byte-level hex view")
                            .clicked()
                        {
                            switch_hex = true;
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("\u{2715}")
                                            .monospace()
                                            .size(12.0)
                                            .color(theme::muted()),
                                    )
                                    .frame(false),
                                )
                                .on_hover_text("Dismiss this notice")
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
                        .fill(theme::secondary())
                        .inner_margin(egui::Margin::symmetric(12, 0)),
                )
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.label(
                            RichText::new("File changed on disk.")
                                .size(12.0)
                                .color(theme::text()),
                        );
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Reload").size(12.0).color(theme::accent()),
                                )
                                .frame(false),
                            )
                            .on_hover_text(
                                "Reload from disk (asks before discarding unsaved edits)",
                            )
                            .clicked()
                        {
                            banner_action = Some(0);
                        }
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Keep editing")
                                        .size(12.0)
                                        .color(theme::muted()),
                                )
                                .frame(false),
                            )
                            .on_hover_text("Merge the disk changes while keeping your edits")
                            .clicked()
                        {
                            banner_action = Some(1);
                        }
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Ignore").size(12.0).color(theme::muted()),
                                )
                                .frame(false),
                            )
                            .on_hover_text("Ignore this change until the file changes again")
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
                        if self.commit_table_edit(self.active)
                            && let Some(doc) = self.active_doc_mut()
                        {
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
        let (
            has_doc,
            show_position,
            line1,
            line_exact,
            col1,
            offset,
            len,
            encoding,
            encoding_manual,
            eol,
            indexing_pct,
        ) = if let Some(doc) = self.active_doc() {
            // The readout follows the caret while it is on screen, and the top
            // visible row once it scrolls away, so scrolling moves it too. It
            // used to show the viewport anchor and a fixed column of 1.
            let (off, ln, ex, col) = doc.status_position();
            let pct = if doc.index_job.is_some() && !doc.index.is_complete() {
                Some(doc.index.progress_pct())
            } else {
                None
            };
            let enc = doc.encoding.label();
            (
                true,
                !doc.showing_table(),
                ln,
                ex,
                col,
                off,
                doc.len(),
                enc,
                doc.encoding_source == crate::encoding::EncodingSource::Manual,
                doc.eol,
                pct,
            )
        } else {
            (
                false,
                false,
                1,
                Exactness::Exact,
                1,
                0,
                0,
                "UTF-8",
                false,
                EolKind::Unknown,
                None,
            )
        };

        let copying_text = self.active_doc().and_then(|d| d.copying_label.as_deref());
        let saving_text = self.active_doc().and_then(|d| d.saving_label.as_deref());
        let search_state_text = self.active_tab().and_then(|t| t.search.status_text());
        let search_text = search_state_text.as_deref();
        let search_cancel = self.active_tab().is_some_and(|t| t.search.running);
        let tail_on = self.active_doc().is_some_and(|d| d.tail);
        let tail_paused = self.active_doc().is_some_and(|d| d.tail && !d.tail_follow);
        let convert_offer = self.active_doc().and_then(|d| d.convert_offer.as_deref());
        // The label follows the painter: the toggle on, a file small enough to
        // colour and no table view. Otherwise the file is plain and says nothing.
        let language = self
            .active_doc()
            .filter(|_| self.config.syntax_highlight)
            .filter(|doc| !doc.showing_table() && syntax_size_allowed(doc.len()))
            .and_then(|doc| doc.path.as_deref())
            .and_then(language_hint);
        // Words of the rendered Markdown, counted once when the page was parsed.
        let words = self
            .active_doc()
            .filter(|doc| doc.showing_markdown())
            .and_then(|doc| doc.markdown())
            .map(|doc| doc.words);
        let status_action = egui::Panel::bottom("status")
            .exact_size(24.0)
            .frame(
                egui::Frame::NONE
                    .fill(theme::secondary())
                    .inner_margin(egui::Margin::symmetric(8, 0)),
            )
            .show(ui, |ui| {
                let scx = StatusCtx {
                    has_doc,
                    show_position,
                    line1,
                    line_exact,
                    col1,
                    offset,
                    len,
                    encoding,
                    encoding_manual,
                    eol,
                    indexing_pct,
                    copying_text,
                    saving_text,
                    search_text,
                    search_cancel,
                    read_only: self.active_doc().is_some_and(|doc| doc.read_only),
                    language: language.as_deref(),
                    tail: tail_on,
                    tail_paused,
                    transient: self.status.transient.as_ref(),
                    bench: self.bench,
                    startup_ms: self.clock.startup_ms(),
                    convert_offer,
                    words,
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
            if status_action.follow_clicked {
                doc.tail_follow = true;
                let _ = doc.text_view.scroll_to_end(&doc.buffer);
            }
        }
        if status_action.cancel_search
            && let Some(tab) = self.tabs.get_mut(self.active)
        {
            tab.search.cancel_running();
        }

        // Bottom Find/Replace panel: created after the status panel so it stacks
        // directly above it, and before CentralPanel so the editor gets the rest.
        let mut search_action = SearchAction::None;
        if self
            .tabs
            .get(self.active)
            .is_some_and(|tab| tab.search.open)
        {
            let default_height = self.search_panel_height;
            let mut new_height = default_height;
            if let Some(tab) = self.tabs.get_mut(self.active) {
                let Tab {
                    doc,
                    search: search_state,
                    ..
                } = tab;
                if let Some(doc) = doc.as_mut() {
                    let disabled_reason = if doc.tail {
                        Some("Tailing is read-only; turn off Tail to replace")
                    } else if doc.read_only {
                        Some("This tab is read-only; turn it off in Edit to replace")
                    } else if doc.save_in_progress() {
                        Some("A save is in progress")
                    } else if doc.replace_running() {
                        Some("A Replace All is already in progress")
                    } else {
                        None
                    };
                    let panel_ctx = SearchPanelCtx {
                        source: &doc.buffer,
                        index: &doc.index,
                        encoding: doc.encoding,
                        doc_len: doc.len(),
                        can_replace: disabled_reason.is_none(),
                        can_replace_all: disabled_reason.is_none(),
                        disabled_reason,
                    };
                    let resp = egui::Panel::bottom("search_panel")
                        .resizable(true)
                        .default_size(default_height)
                        .min_size(110.0)
                        .frame(
                            egui::Frame::NONE
                                .fill(theme::secondary())
                                .inner_margin(egui::Margin::symmetric(8, 2)),
                        )
                        .show(ui, |ui| searchpanel::show(ui, &panel_ctx, search_state));
                    new_height = resp.response.rect.height().max(110.0);
                    search_state.height = new_height;
                    search_action = resp.inner;
                }
            }
            self.search_panel_height = new_height;
        }
        self.handle_search_action(&ctx, search_action);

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
            let can_reinterpret = self.active_doc().is_some_and(|doc| !doc.save_in_progress());
            let override_active = self
                .active_doc()
                .and_then(|doc| doc.path.as_ref())
                .and_then(|path| self.config.encoding_override(path))
                .is_some();
            let mut reinterpret: Option<Encoding> = None;
            let mut convert: Option<Encoding> = None;
            let mut def: Option<Encoding> = None;
            let mut forget = false;
            egui::Window::new("encoding_menu")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::LEFT_BOTTOM, vec2(8.0, -32.0))
                .open(&mut self.encoding_menu_open)
                .show(&ctx, |ui| {
                    ui.label(
                        RichText::new("Re-interpret (file bytes stay unchanged)")
                            .size(11.0)
                            .color(theme::muted()),
                    );
                    for enc in Encoding::ALL {
                        if ui
                            .add_enabled(
                                can_reinterpret && enc != cur_enc,
                                egui::Button::new(format!("Re-interpret as {}", enc.label())),
                            )
                            .on_hover_text("Decode the existing bytes with this encoding; nothing is written")
                            .clicked()
                        {
                            reinterpret = Some(enc);
                        }
                    }
                    ui.separator();
                    ui.collapsing("Convert & Save (rewrites the file)", |ui| {
                        ui.label(
                            RichText::new(
                                "Re-encode the document and replace the file on disk. This changes the original.",
                            )
                            .size(11.0)
                            .color(theme::muted()),
                        );
                        for enc in Encoding::ALL {
                            if enc != cur_enc
                                && ui
                                    .button(format!("Convert & Save as {}", enc.label()))
                                    .clicked()
                            {
                                convert = Some(enc);
                            }
                        }
                    });
                    ui.separator();
                    if ui
                        .button("Set as default")
                        .on_hover_text("Prefer this encoding when detection has no signal")
                        .clicked()
                    {
                        def = Some(cur_enc);
                    }
                    if override_active {
                        ui.separator();
                        if ui
                            .button("Use automatic detection for this file")
                            .on_hover_text("Forget the saved choice for this path and detect again")
                            .clicked()
                        {
                            forget = true;
                        }
                    }
                });
            if forget {
                self.encoding_menu_open = false;
                if let Some(path) = self.active_doc().and_then(|doc| doc.path.clone()) {
                    self.config.set_encoding_override(&path, None);
                    self.persist_config();
                }
                self.request_reload(&ctx, self.active);
            }
            if let Some(enc) = reinterpret {
                self.encoding_menu_open = false;
                if self.commit_table_edit(self.active) {
                    // A codec swap invalidates every offset in the result set.
                    // Cancel the worker and clear rows before the document changes,
                    // so no stale batch can land against the new decoding.
                    if let Some(tab) = self.tabs.get_mut(self.active) {
                        tab.search.cancel_running();
                        tab.search.clear_results();
                    }
                    let ctx_c = ctx.clone();
                    let result = self.active_doc_mut().map(|doc| {
                        doc.reinterpret_with_notify(enc, Box::new(move || ctx_c.request_repaint()))
                    });
                    match result {
                        // The encoding label already shows the new codec, so no
                        // message replaces the status bar. Clear any older one so
                        // the labels come back at once.
                        Some(Ok(())) => {
                            self.status.clear();
                            // Remember the choice for this path: automatic
                            // detection would pick the same wrong codec on reopen.
                            if let Some(path) = self.active_doc().and_then(|doc| doc.path.clone()) {
                                let stamp = self.active_doc().and_then(|doc| doc.content_stamp());
                                self.config
                                    .set_encoding_override_stamped(&path, Some(enc), stamp);
                                self.persist_config();
                            }
                        }
                        Some(Err(e)) => self
                            .status
                            .show_error(format!("Could not re-interpret: {e}")),
                        None => {}
                    }
                }
            }
            if let Some(enc) = convert {
                self.encoding_menu_open = false;
                if let Some(doc) = self.active_doc_mut() {
                    doc.convert_offer = Some(format!("Convert & Save as {}", enc.label()));
                    doc.convert_target = Some((enc, None));
                }
                // The accent button in the status bar names the pending
                // conversion, so no extra message is needed.
                self.status.clear();
            }
            if let Some(enc) = def {
                self.encoding_menu_open = false;
                self.config.default_encoding = Some(enc.label().to_owned());
                match self.config.save() {
                    Ok(()) => self
                        .status
                        .show(format!("Default encoding set to {}", enc.label()), None),
                    Err(e) => self
                        .status
                        .show_error(format!("Could not save settings: {e}")),
                }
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
                    self.status.clear();
                }
            }
        }

        // Central panel: TextView / HexView / error / empty state.
        let keys_blocked =
            self.show_settings || self.show_about || self.goto_visible || self.copy_dialog.shown();
        let markdown_style = markdown::MarkdownStyle {
            horizontal: self.config.markdown_margin_h,
            vertical: self.config.markdown_margin_v,
            body_size: self.config.markdown_body_size,
            content_width: self.config.markdown_content_width,
            code_light: self.config.markdown_code_light,
            code_dark: self.config.markdown_code_dark,
        };
        let mut view_error: Option<String> = None;
        let mut font_notice: Option<&'static str> = None;
        let mut text_painted = false;
        let mut editor_response: Option<egui::Response> = None;
        let mut text_edits: Vec<TextEditIntent> = Vec::new();
        let mut hex_edits: Vec<HexEditIntent> = Vec::new();
        let mut table_action: Option<markdown::TableAction> = None;
        let active_tab_id = self.tabs.get(self.active).map(|tab| tab.id);
        let mut table_states = self
            .tabs
            .get_mut(self.active)
            .map(|tab| std::mem::take(&mut tab.markdown_table_states))
            .unwrap_or_default();
        // Search marks are painted by the text view, not re-run in the painter.
        // Only clone the result snapshot when its key (query generation, active
        // row, count) actually changed; a 50k-row scan must not allocate a copy
        // on every frame.
        let search_snapshot = self.tabs.get(self.active).and_then(|tab| {
            let key = (
                tab.search.generation,
                tab.search.started_version.unwrap_or(0),
                tab.search.active,
                tab.search.results.len(),
            );
            let current = tab
                .doc
                .as_ref()
                .and_then(|doc| doc.text_view.search_marks_key());
            (current != Some(key)).then(|| (key, tab.search.results.clone(), tab.search.active))
        });
        // The rendered Markdown view tints matches from the compiled query
        // itself; it has no buffer offsets to match the text view's ranges to.
        let rendered_search = self
            .tabs
            .get(self.active)
            .and_then(|tab| tab.search.compiled.clone());

        // Read before the document borrow: the paint path needs it while the
        // active doc is mutably borrowed.
        let syntax_highlight = self.config.syntax_highlight;
        let diag_codec = self.diag_codec;

        // Left folder browser: it comes out from the left edge and the editor
        // keeps the rest of the window. Its action is applied after it lays
        // out, so the panel never holds the tab state.
        if self.folder.open {
            let active_path = self.active_doc().and_then(|doc| doc.path.clone());
            let folder = &mut self.folder;
            let mut folder_action = FolderAction::None;
            // The panel owns its divider strip, so the width comes from the
            // panel state and not from egui's own resize handle, which loses a
            // press to the editor beside it.
            egui::Panel::left("folder_browser")
                .exact_size(folder.width())
                .frame(
                    egui::Frame::NONE
                        .fill(theme::secondary())
                        .inner_margin(egui::Margin {
                            left: 8,
                            right: 2,
                            top: 4,
                            bottom: 4,
                        }),
                )
                .show(ui, |ui| {
                    folder_action = folder.show(ui, active_path.as_deref());
                });
            match folder_action {
                FolderAction::None => {}
                FolderAction::Close => self.folder.open = false,
                FolderAction::PickFolder => {
                    if self.folder_dialog.is_none() {
                        self.folder_dialog =
                            Some(folder_dialog_worker(ctx.clone(), self.last_dir.clone()));
                    }
                }
                FolderAction::Open(path) => {
                    self.open_or_focus(&ctx, path);
                }
            }
        }

        egui::CentralPanel::default()
            .frame(central_frame(theme::mode()))
            .show(ui, |ui| {
                if let Some(doc) = self.active_doc_mut() {
                    match doc.mode {
                        ViewMode::Text => {
                            if doc.showing_table() {
                                let notify = {
                                    let ctx = ctx.clone();
                                    Box::new(move || ctx.request_repaint())
                                };
                                if let Err(e) = doc.ensure_table(notify) {
                                    view_error = Some(e.to_string());
                                } else if let (Some(table), Some(kind)) =
                                    (doc.table(), doc.table_kind())
                                {
                                    let load_more = table::show(
                                        ui,
                                        table,
                                        active_tab_id.unwrap_or(doc.generation),
                                        kind,
                                    );
                                    if load_more && let Err(e) = doc.load_next_table_page() {
                                        view_error = Some(e.to_string());
                                    }
                                    if diag_codec {
                                        crate::view::stamp::paint_row_codec(
                                            ui,
                                            ui.max_rect().shrink2(egui::vec2(12.0, 12.0)),
                                            doc.table_codec(),
                                            doc.encoding,
                                            false,
                                        );
                                    }
                                } else if doc.table_loading()
                                    && let Some(kind) = doc.table_kind()
                                {
                                    table::show_loading(ui, kind);
                                }
                            } else if doc.showing_markdown() {
                                if let Err(e) = doc.ensure_markdown() {
                                    view_error = Some(e.to_string());
                                } else if let Some(md) = doc.markdown() {
                                    let allow_table_editing = doc.can_edit_markdown_tables()
                                        && !doc.frozen
                                        && !doc.read_only
                                        && !doc.save_in_progress();
                                    table_action = markdown::show_with_table_editing(
                                        ui,
                                        md,
                                        active_tab_id.unwrap_or(doc.generation),
                                        &mut table_states,
                                        doc.buffer.version(),
                                        markdown_style,
                                        allow_table_editing,
                                        rendered_search.as_ref(),
                                    );
                                }
                            } else {
                                let language = if syntax_highlight {
                                    doc.path.as_ref().and_then(|path| language_hint(path))
                                } else {
                                    None
                                };
                                doc.text_view.set_language_hint(language.as_deref());
                                doc.text_view.codec_marker = diag_codec;
                                if let Some((key, marks, active)) = &search_snapshot {
                                    doc.text_view.set_search_marks_keyed(
                                        *key,
                                        marks.clone(),
                                        *active,
                                    );
                                }
                                let cx = TextViewCtx {
                                    source: &doc.buffer,
                                    index: &doc.index,
                                    frozen: doc.frozen,
                                    keys_blocked,
                                    encoding: doc.encoding,
                                };
                                let out = doc.text_view.show(ui, &cx, &mut doc.sel);
                                text_painted = true;
                                if let Some(err) = out.error {
                                    view_error = Some(err.to_string());
                                }
                                if let Some(n) = out.notice {
                                    font_notice = Some(n);
                                }
                                text_edits = out.edits;
                                editor_response = Some(out.response);
                            }
                        }
                        ViewMode::Hex => {
                            doc.hex_view.frozen = doc.frozen;
                            doc.hex_view.keys_blocked = keys_blocked;
                            let buf = &doc.buffer;
                            let mask_fn =
                                |start: u64, count: usize| buf.modified_mask(start, count);
                            editor_response = Some(doc.hex_view.show_with_modified(
                                ui,
                                buf,
                                &mut doc.sel,
                                Some(&mask_fn),
                            ));
                            if let Some(err) = doc.hex_view.last_error.take() {
                                view_error = Some(err.to_string());
                            }
                            hex_edits = std::mem::take(&mut doc.hex_view.pending_edits);
                        }
                    }
                } else if let Some(err) = &self.open_error {
                    ui.centered_and_justified(|ui| {
                        ui.label(RichText::new(err).size(14.0).color(theme::destructive()));
                    });
                } else {
                    ui.vertical_centered(|ui| {
                        ui.add_space((ui.available_height() / 2.0 - 20.0).max(0.0));
                        ui.label(
                            RichText::new("No file open")
                                .size(14.0)
                                .color(theme::text()),
                        );
                        ui.label(
                            RichText::new(
                                "Drop a file here, or choose File > Open (or File > New) to start.",
                            )
                            .size(14.0)
                            .color(theme::muted()),
                        );
                    });
                }
            });

        // Standard editor context menu. It reuses the same clipboard, selection
        // and undo paths as the shortcuts and the Edit menu.
        if let Some(response) = editor_response {
            let cut_text = ctx.format_shortcut(&sc.cut);
            let copy_text = ctx.format_shortcut(&sc.copy);
            let paste_text = ctx.format_shortcut(&sc.paste);
            let select_all_text = ctx.format_shortcut(&sc.select_all);
            response.context_menu(|ui| {
                let (can_copy, can_cut, can_paste, can_select_all) = self.clipboard_actions();
                if ui
                    .add_enabled(can_cut, egui::Button::new("Cut").shortcut_text(cut_text))
                    .clicked()
                {
                    self.trigger_cut(&ctx);
                    ui.close();
                }
                if ui
                    .add_enabled(can_copy, egui::Button::new("Copy").shortcut_text(copy_text))
                    .clicked()
                {
                    self.trigger_copy(&ctx);
                    ui.close();
                }
                if ui
                    .add_enabled(
                        can_paste,
                        egui::Button::new("Paste").shortcut_text(paste_text),
                    )
                    .clicked()
                {
                    self.paste_from_clipboard(&ctx);
                    ui.close();
                }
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
        }

        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.markdown_table_states = table_states;
        }
        if text_painted {
            self.bench_after_text_paint(&ctx);
        }
        self.bench_after_frame(&ctx);

        // Tail is read-only: a user scroll can pause follow, and any edit intent
        // is dropped with a visible reason rather than silently mutating the file.
        if let Some(doc) = self.active_doc_mut()
            && doc.tail
            && doc.tail_follow
            && !doc.text_view.is_at_bottom()
        {
            doc.tail_follow = false;
        }
        let edits_waiting =
            !text_edits.is_empty() || !hex_edits.is_empty() || table_action.is_some();
        if self.active_doc().is_some_and(|doc| doc.tail) && edits_waiting {
            text_edits.clear();
            hex_edits.clear();
            table_action = None;
            self.status
                .show("Tailing \u{2014} read-only; turn off Tail to edit", None);
        } else if self.active_doc().is_some_and(|doc| doc.read_only) && edits_waiting {
            text_edits.clear();
            hex_edits.clear();
            table_action = None;
            self.status.show(READ_ONLY_NOTICE, Some(NOTICE_TTL));
            ctx.request_repaint_after(NOTICE_TTL);
        }

        // Edits collected while a save is in flight are dropped, not applied: the
        // save re-bases the buffer onto the saved file on success, so post-snapshot
        // edits could not survive it anyway (the save is cancellable via Esc).
        if self.active_doc().is_some_and(Doc::save_in_progress) {
            text_edits.clear();
            hex_edits.clear();
            table_action = None;
        }

        if let Some(action) = table_action {
            let mut table_error = None;
            if let Some(doc) = self.active_doc_mut()
                && let Err(e) = doc.apply_markdown_table(action.source, &action.markdown)
            {
                table_error = Some(e.to_string());
            }
            if let Some(error) = table_error {
                self.status.show_error(error);
            }
            // The source changed; repaint even without another input event so the
            // re-parsed table appears immediately.
            ctx.request_repaint();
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

        if let Some(path) = recent_after_ui {
            self.open_or_focus(&ctx, path);
        }

        // Deferred so this frame's text/table edits are included in the snapshot.
        if save_as_after_ui {
            self.trigger_save_as(&ctx);
        } else if save_after_ui {
            self.trigger_save(&ctx);
        }
        if let Some(index) = close_after_ui {
            self.request_close(&ctx, index);
        }
        // The window close button must not discard a typed table cell. This is
        // checked after the central panel so a cell edit from this frame is in
        // the editor state; a failed rewrite cancels the close.
        if ctx.input(|i| i.viewport().close_requested()) && !self.commit_all_table_edits() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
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
                        .fill(theme::secondary())
                        .stroke(Stroke::new(1.0, theme::separator()))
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
                        theme::muted()
                    } else {
                        theme::destructive()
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
                    doc.markdown_rendered = false;
                    if doc.showing_table() && doc.is_parquet() {
                        // Parquet has no editable source view; jump to the byte in Hex instead.
                        doc.mode = ViewMode::Hex;
                        doc.hex_view.jump_to(resolved.offset);
                    } else {
                        if !doc.is_parquet() {
                            doc.table_rendered = false;
                        }
                        match doc.mode {
                            ViewMode::Text => {
                                let _ = doc.text_view.jump_to(&doc.buffer, resolved.offset);
                            }
                            ViewMode::Hex => {
                                doc.hex_view.jump_to(resolved.offset);
                            }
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
                    PendingClipboardOp::Cut { range, kind } => {
                        if !self.active_doc().is_some_and(|doc| doc.showing_rendered()) {
                            self.start_copy(&ctx, kind, Some(range));
                        }
                    }
                    PendingClipboardOp::Paste(text) => {
                        if let Some(doc) = self.active_doc_mut() {
                            if doc.showing_rendered() {
                                self.status.show(
                                    "Rendered view is read-only; switch to Source to edit.",
                                    Some(NOTICE_TTL),
                                );
                            } else {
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
                    PendingClipboardOp::PasteBytes(bytes) => self.apply_hex_paste(bytes),
                }
            }
        }

        // Settings (Ctrl+, or the Settings menu). Modal: it owns Esc and the
        // other commands stay disabled while it is open.
        if self.show_settings {
            self.settings_window(&ctx);
        }

        // About dialog.
        if self.show_about {
            self.about_window(&ctx);
        }

        // Keyboard shortcuts reference.
        if self.show_shortcuts {
            self.shortcuts_window(&ctx);
        }
    }
}

/// Toolkit, renderer and platform: one line for About and the diagnostics copy.
fn build_signature() -> String {
    format!(
        "egui 0.37 \u{00b7} {} renderer \u{00b7} {} {}",
        BACKEND,
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}

/// The About card body, separate from the window so a test can lay it out.
fn about_card(ui: &mut egui::Ui, icon: &egui::TextureHandle, copied: &mut bool, close: &mut bool) {
    ui.set_min_width(380.0);
    ui.horizontal(|ui| {
        ui.add(egui::Image::new((icon.id(), vec2(72.0, 72.0))).corner_radius(12));
        ui.add_space(8.0);
        ui.vertical(|ui| {
            ui.label(RichText::new("Whim").size(26.0).strong());
            ui.label(
                RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION")))
                    .color(theme::muted()),
            );
        });
    });
    ui.add_space(10.0);
    ui.label(
        "A fast editor for files of any size. Text, hex, Markdown and tables, without loading \
         the whole file into memory.",
    );
    if let Some(stage) = stage_label(env!("CARGO_PKG_VERSION")) {
        ui.add_space(6.0);
        ui.label(RichText::new(stage).size(12.0).color(theme::accent()));
    }
    ui.add_space(10.0);
    ui.separator();
    ui.add_space(6.0);
    ui.label(
        RichText::new(about_details())
            .size(11.0)
            .color(theme::muted()),
    );
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        if ui
            .button("Copy version")
            .on_hover_text("Copy the version and build line for a bug report")
            .clicked()
        {
            *copied = true;
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("Close").clicked() {
                *close = true;
            }
        });
    });
}

/// Build facts shown in the About window: toolkit, renderer, platform, license.
fn about_details() -> String {
    format!("{}\nMIT OR Apache-2.0", build_signature())
}

/// One paste-ready line set for a bug report (About > Copy version).
fn about_copy_text() -> String {
    format!("Whim {}\n{}\n", env!("CARGO_PKG_VERSION"), about_details())
}

/// Names the release stage carried by `version`, or `None` for a final release.
fn stage_label(version: &str) -> Option<String> {
    let pre = version.split_once('-')?.1;
    Some(match pre.strip_prefix("rc.") {
        Some(number) => format!("Release candidate {number}"),
        None => format!("Pre-release ({pre})"),
    })
}

/// One row of the Keyboard Shortcuts window: what the keys do, then the keys.
type ShortcutRow = (&'static str, String);

/// Every key binding the app listens for, defined once.
///
/// The global shortcut loop and the Help > Keyboard Shortcuts list both read
/// these values, so a changed key shows up in the window without a second edit.
struct Shortcuts {
    new: KeyboardShortcut,
    new_tab: KeyboardShortcut,
    close: KeyboardShortcut,
    next_tab: KeyboardShortcut,
    prev_tab: KeyboardShortcut,
    quit: KeyboardShortcut,
    open: KeyboardShortcut,
    save: KeyboardShortcut,
    save_as: KeyboardShortcut,
    undo: KeyboardShortcut,
    redo: KeyboardShortcut,
    redo_shift: KeyboardShortcut,
    cut: KeyboardShortcut,
    copy: KeyboardShortcut,
    paste: KeyboardShortcut,
    delete: KeyboardShortcut,
    select_all: KeyboardShortcut,
    goto: KeyboardShortcut,
    find: KeyboardShortcut,
    replace: KeyboardShortcut,
    hex: KeyboardShortcut,
    wrap: KeyboardShortcut,
    markdown: KeyboardShortcut,
    settings: KeyboardShortcut,
    find_next: KeyboardShortcut,
    find_prev: KeyboardShortcut,
    escape: KeyboardShortcut,
}

impl Shortcuts {
    fn new() -> Self {
        let key = |modifiers: Modifiers, key: Key| KeyboardShortcut::new(modifiers, key);
        Self {
            new: key(Modifiers::COMMAND, Key::N),
            new_tab: key(Modifiers::COMMAND, Key::T),
            close: key(Modifiers::COMMAND, Key::W),
            // Ctrl+Tab / Ctrl+Shift+Tab cycle tabs on every platform. Ctrl (not
            // Command) because Cmd+Tab is the macOS app switcher.
            next_tab: key(Modifiers::CTRL, Key::Tab),
            prev_tab: key(Modifiers::CTRL | Modifiers::SHIFT, Key::Tab),
            quit: key(Modifiers::COMMAND, Key::Q),
            open: key(Modifiers::COMMAND, Key::O),
            save: key(Modifiers::COMMAND, Key::S),
            save_as: key(Modifiers::COMMAND | Modifiers::SHIFT, Key::S),
            undo: key(Modifiers::COMMAND, Key::Z),
            redo: key(Modifiers::COMMAND, Key::Y),
            redo_shift: key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z),
            cut: key(Modifiers::COMMAND, Key::X),
            copy: key(Modifiers::COMMAND, Key::C),
            paste: key(Modifiers::COMMAND, Key::V),
            delete: key(Modifiers::NONE, Key::Delete),
            select_all: key(Modifiers::COMMAND, Key::A),
            goto: key(Modifiers::COMMAND, Key::G),
            find: key(Modifiers::COMMAND, Key::F),
            // Ctrl+H opens Replace; hex view moves to Ctrl+Shift+H.
            replace: key(Modifiers::COMMAND, Key::H),
            hex: key(Modifiers::COMMAND | Modifiers::SHIFT, Key::H),
            wrap: key(Modifiers::ALT, Key::Z),
            markdown: key(Modifiers::COMMAND | Modifiers::SHIFT, Key::M),
            settings: key(Modifiers::COMMAND, Key::Comma),
            find_next: key(Modifiers::NONE, Key::F3),
            find_prev: key(Modifiers::SHIFT, Key::F3),
            escape: Self::escape(),
        }
    }

    /// Esc closes the top dialog or panel.
    fn escape() -> KeyboardShortcut {
        KeyboardShortcut::new(Modifiers::NONE, Key::Escape)
    }

    /// The list for Help > Keyboard Shortcuts, grouped like the menus. Every
    /// key text comes from `format_shortcut`, so a Mac shows the Command symbol
    /// where Windows and Linux show Ctrl. Rows that only describe a key (Page
    /// Up/Down, the arrows) carry plain text.
    fn groups(&self, ctx: &egui::Context) -> Vec<(&'static str, Vec<ShortcutRow>)> {
        let keys = |shortcut: &KeyboardShortcut| ctx.format_shortcut(shortcut);
        let key = |modifiers: Modifiers, key: Key| keys(&KeyboardShortcut::new(modifiers, key));
        vec![
            (
                "File",
                vec![
                    ("New", keys(&self.new)),
                    ("New tab", keys(&self.new_tab)),
                    ("Open", keys(&self.open)),
                    ("Save", keys(&self.save)),
                    ("Save As", keys(&self.save_as)),
                    ("Quit", keys(&self.quit)),
                ],
            ),
            (
                "Edit",
                vec![
                    ("Undo", keys(&self.undo)),
                    (
                        "Redo",
                        format!("{} / {}", keys(&self.redo), keys(&self.redo_shift)),
                    ),
                    ("Cut", keys(&self.cut)),
                    ("Copy", keys(&self.copy)),
                    ("Paste", keys(&self.paste)),
                    ("Delete selection", keys(&self.delete)),
                    ("Select all", keys(&self.select_all)),
                    ("Find", keys(&self.find)),
                    ("Replace", keys(&self.replace)),
                    ("Go to line or offset", keys(&self.goto)),
                ],
            ),
            (
                "Tabs",
                vec![
                    ("Close active tab", keys(&self.close)),
                    ("Next tab", keys(&self.next_tab)),
                    ("Previous tab", keys(&self.prev_tab)),
                ],
            ),
            (
                "View",
                vec![
                    ("Word wrap", keys(&self.wrap)),
                    ("Hex view", keys(&self.hex)),
                    ("Markdown preview", keys(&self.markdown)),
                    ("Settings", keys(&self.settings)),
                ],
            ),
            (
                "Search",
                vec![
                    ("Find next", keys(&self.find_next)),
                    ("Find previous", keys(&self.find_prev)),
                    (
                        "Find next or previous in the Find box",
                        "Enter / Shift + Enter".to_owned(),
                    ),
                ],
            ),
            (
                "Editor",
                vec![
                    ("Start of line", key(Modifiers::NONE, Key::Home)),
                    ("End of line", key(Modifiers::NONE, Key::End)),
                    ("Start of file", key(Modifiers::COMMAND, Key::Home)),
                    ("End of file", key(Modifiers::COMMAND, Key::End)),
                    ("Scroll one page", "Page Up / Page Down".to_owned()),
                    ("Extend selection", "Shift + arrow keys".to_owned()),
                    ("Switch hex column", key(Modifiers::NONE, Key::Tab)),
                ],
            ),
            (
                "Dialogs",
                vec![("Close a dialog or panel", keys(&self.escape))],
            ),
        ]
    }
}

/// The Keyboard Shortcuts body, separate from the window so a test can lay it
/// out. Each group is a heading and a two-column grid: action, then keys.
fn shortcuts_card(ui: &mut egui::Ui, groups: &[(&str, Vec<ShortcutRow>)], close: &mut bool) {
    ui.set_min_width(400.0);
    egui::ScrollArea::vertical()
        .id_salt("shortcuts_body")
        .max_height(420.0)
        .show(ui, |ui| {
            for (index, (title, rows)) in groups.iter().enumerate() {
                if index > 0 {
                    ui.add_space(10.0);
                }
                ui.label(RichText::new(*title).strong());
                egui::Grid::new(*title)
                    .num_columns(2)
                    .spacing([20.0, 3.0])
                    .show(ui, |ui| {
                        for (action, keys) in rows {
                            ui.label(*action);
                            ui.label(
                                RichText::new(keys.as_str())
                                    .monospace()
                                    .color(theme::muted()),
                            );
                            ui.end_row();
                        }
                    });
            }
        });
    ui.add_space(8.0);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if ui.button("Close").clicked() {
            *close = true;
        }
    });
}

/// A menu entry whose checked marker comes from the monospace font.
///
/// The bundled proportional font has no check mark, so `"\u{2713} Word wrap"` drew the
/// empty box that stands in for a glyph no font has. JetBrains Mono, which the
/// `bundled-mono` feature supplies, does have it; the label text stays proportional.
fn checked_label(checked: bool, label: &str) -> egui::WidgetText {
    use egui::Color32;
    use egui::text::{LayoutJob, TextFormat};
    let mut job = LayoutJob::default();
    job.append(
        if checked { "\u{2713} " } else { "  " },
        0.0,
        TextFormat::simple(egui::FontId::monospace(14.0), Color32::PLACEHOLDER),
    );
    job.append(
        label,
        0.0,
        TextFormat::simple(egui::FontId::proportional(14.0), Color32::PLACEHOLDER),
    );
    job.into()
}

impl Drop for WhimApp {
    fn drop(&mut self) {
        if !self.persist_session {
            return;
        }
        self.capture_session();
        // Best effort: a closed or read-only config directory must never turn a
        // clean exit into a crash. The next launch simply starts fresh.
        let _ = self.config.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::StartupClock;
    use crate::lineindex::spawn_indexer;
    use crate::open::open_blocking;
    use crate::source::{SourceError, TextSource};
    use crate::testutil::TempDir;
    use std::sync::mpsc;
    use std::time::Instant;

    fn test_app() -> WhimApp {
        WhimApp::bare(StartupClock::new(Instant::now(), false), false)
    }

    #[test]
    fn the_folder_browser_shows_beside_the_editor_only_when_it_is_open() {
        let ctx = warmed_context();
        let mut frame = eframe::Frame::_new_kittest();
        let mut app = test_app();
        let closed = app_frame(&mut app, &ctx, &mut frame, 0.0, Vec::new());
        assert!(
            !closed.iter().any(|(text, _)| text == "Folders"),
            "a closed browser paints nothing"
        );
        app.folder.open = true;
        let shown = app_frame(&mut app, &ctx, &mut frame, 0.1, Vec::new());
        assert!(
            shown.iter().any(|(text, _)| text == "Folders"),
            "the open browser names itself"
        );
        assert!(
            shown
                .iter()
                .any(|(text, _)| text.starts_with("Open Folder")),
            "and offers the folder picker"
        );
    }

    #[test]
    fn the_about_card_lays_out_and_paints() {
        let ctx = egui::Context::default();
        let mut app = test_app();
        let icon = app.about_icon_texture(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        let mut copied = false;
        let mut close = false;
        let mut width = 0.0;
        let mut output = ctx.run_ui(input, |ui| {
            about_card(ui, &icon, &mut copied, &mut close);
            width = ui.min_rect().width();
        });
        assert!(width >= 380.0, "the card keeps its minimum width");
        assert!(!output.shapes.is_empty(), "the card paints something");
        assert!(!copied && !close, "no button reacts without input");
        // This test has no painter to take the icon upload.
        output.textures_delta.clear();
    }

    /// A context that has already drawn one empty frame.
    ///
    /// A Mac asks the font for the Command symbol when it formats a shortcut,
    /// and egui raises "No fonts available until first call to Context::run()"
    /// before that first frame. Windows and Linux take the plain text path and
    /// never touch the font, so only a Mac test noticed.
    fn warmed_context() -> egui::Context {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        let output = ctx.run_ui(input, |_| {});
        // This test has no painter to take the font texture upload.
        output.drop_without_applying_deltas();
        ctx
    }

    #[test]
    fn the_shortcuts_card_lays_out_and_paints() {
        let ctx = warmed_context();
        let shortcuts = Shortcuts::new();
        let groups = shortcuts.groups(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        let mut close = false;
        let mut width = 0.0;
        let output = ctx.run_ui(input, |ui| {
            shortcuts_card(ui, &groups, &mut close);
            width = ui.min_rect().width();
        });
        assert!(width >= 400.0, "the card keeps its minimum width");
        assert!(!output.shapes.is_empty(), "the card paints something");
        assert!(!close, "Close does not react without input");
        output.drop_without_applying_deltas();
    }

    #[test]
    fn the_shortcut_list_names_the_common_actions() {
        let ctx = warmed_context();
        let shortcuts = Shortcuts::new();
        let groups = shortcuts.groups(&ctx);
        // Every group has rows, and no row has an empty action or empty keys.
        for (title, rows) in &groups {
            assert!(!rows.is_empty(), "{title} lists at least one shortcut");
            for (action, keys) in rows {
                assert!(!action.is_empty(), "{title} names every action");
                assert!(!keys.trim().is_empty(), "{action} names its keys");
            }
        }
        let names = |wanted: &str| {
            groups
                .iter()
                .flat_map(|(_, rows)| rows.iter())
                .any(|(action, _)| *action == wanted)
        };
        for action in [
            "New",
            "Open",
            "Save",
            "Undo",
            "Find",
            "Replace",
            "Next tab",
            "Word wrap",
            "Find next",
            "Find previous",
            "Close a dialog or panel",
        ] {
            assert!(names(action), "the list names {action}");
        }
        // The rows come from the same definitions the shortcut loop uses, so
        // both redo keys and Esc are shown without a second list to edit.
        let row = |wanted: &str| {
            groups
                .iter()
                .flat_map(|(_, rows)| rows.iter())
                .find(|(action, _)| *action == wanted)
                .map(|(_, keys)| keys.clone())
        };
        assert_eq!(row("Save"), Some(ctx.format_shortcut(&shortcuts.save)));
        assert_eq!(
            row("Close a dialog or panel"),
            Some(ctx.format_shortcut(&shortcuts.escape))
        );
        let redo = row("Redo").expect("Redo is listed");
        assert!(redo.contains(&ctx.format_shortcut(&shortcuts.redo_shift)));
    }

    #[test]
    fn the_about_icon_uploads_once_and_is_reused() {
        let ctx = egui::Context::default();
        let mut app = test_app();
        let first = app.about_icon_texture(&ctx);
        let second = app.about_icon_texture(&ctx);
        assert_eq!(
            first.id(),
            second.id(),
            "the About icon is uploaded once, not per frame"
        );
    }

    #[test]
    fn about_details_name_the_build_and_stage() {
        let details = about_details();
        assert!(details.contains(BACKEND), "renderer is named");
        assert!(details.contains(std::env::consts::OS), "platform is named");
        assert!(details.contains("MIT OR Apache-2.0"), "license is named");
        assert!(
            about_copy_text().contains(env!("CARGO_PKG_VERSION")),
            "the copied report carries the version"
        );
        assert_eq!(
            stage_label("0.1.0-rc.1").as_deref(),
            Some("Release candidate 1")
        );
        assert_eq!(stage_label("0.1.0").as_deref(), None);
        assert_eq!(
            stage_label("2.0.0-beta.3").as_deref(),
            Some("Pre-release (beta.3)")
        );
    }

    fn doc_bytes(doc: &Doc) -> Vec<u8> {
        read_clamped(&doc.buffer, 0, doc.len() as usize).expect("read whole doc")
    }

    /// Opens `bytes` as a real file-backed tab and switches it to the hex view.
    fn hex_file_tab(dir: &TempDir, name: &str, bytes: &[u8]) -> (WhimApp, std::path::PathBuf) {
        let path = dir.file(name, bytes);
        let mut app = test_app();
        app.add_tab();
        let opened = open_blocking(&path).expect("open fixture");
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        doc.journal_broken = true;
        doc.mode = ViewMode::Hex;
        app.tabs[0].doc = Some(doc);
        (app, path)
    }

    /// Runs worker messages the way `update` does until `done` holds.
    fn pump_workers(
        app: &mut WhimApp,
        ctx: &egui::Context,
        what: &str,
        done: impl Fn(&WhimApp) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            ctx.begin_pass(egui::RawInput::default());
            app.drain_workers(ctx);
            let mut out = ctx.end_pass();
            out.textures_delta.clear();
            if done(app) {
                return;
            }
            assert!(Instant::now() < deadline, "{what} timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn the_copy_modal_takes_escape_and_drops_the_pending_clip() {
        let mut app = test_app();
        app.copy_dialog = CopyDialog::new(CopyTier::Confirm, "16.0 MB".into());
        app.pending_clip_op = Some(PendingClipboardOp::Copy(CopyKind::Text));
        let ctx = egui::Context::default();
        let raw = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::default(),
            }],
            ..Default::default()
        };
        let mut claimed = false;
        let mut left_for_views = None;
        let mut frame = ctx.run_ui(raw, |ui| {
            claimed = app.claim_modal_escape(ui.ctx());
            left_for_views = Some(ui.input(|i| i.key_pressed(egui::Key::Escape)));
        });
        frame.textures_delta.clear();

        assert!(claimed, "the modal is up, so the press is its dismissal");
        assert!(!app.copy_dialog.shown(), "Esc closes the modal");
        assert!(
            app.pending_clip_op.is_none(),
            "and drops what it asked about"
        );
        assert_eq!(
            left_for_views,
            Some(false),
            "a view under the scrim must not also act on this press"
        );
    }

    #[test]
    fn clipboard_read_reports_back_once_and_drains() {
        let mut app = test_app();
        app.add_tab();
        let ctx = egui::Context::default();

        // Windows/Linux hand the read to a worker; macOS reads inline. Both leave
        // a job for the drain, which is what this test can rely on everywhere.
        app.paste_from_clipboard(&ctx);
        assert!(app.clipboard_read.is_some(), "a read job is in flight");
        assert!(app.clipboard_target.is_some());
        // A second request while one is in flight keeps the same job.
        let first = app
            .clipboard_read
            .as_ref()
            .map(|job| job as *const clipboard::ReadJob);
        app.paste_from_clipboard(&ctx);
        assert_eq!(
            app.clipboard_read
                .as_ref()
                .map(|job| job as *const clipboard::ReadJob),
            first
        );

        let deadline = Instant::now() + Duration::from_secs(30);
        while app.clipboard_read.is_some() && Instant::now() < deadline {
            ctx.begin_pass(egui::RawInput::default());
            app.drain_clipboard();
            let mut out = ctx.end_pass();
            out.textures_delta.clear();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.clipboard_read.is_none(), "clipboard read drains");
    }

    /// Builds a finished read for `tab`, as the worker would report it.
    fn finished_read(app: &mut WhimApp, tab: u64, text: &str) {
        let (tx, rx) = mpsc::channel();
        app.clipboard_read = Some(clipboard::ReadJob { rx });
        app.clipboard_target = Some(tab);
        tx.send(clipboard::ReadMsg::Text(text.to_owned()))
            .expect("queue read result");
    }

    #[test]
    fn clipboard_result_applies_to_the_requesting_tab() {
        let mut app = test_app();
        app.add_tab();
        let tab = app.tabs[0].id;
        finished_read(&mut app, tab, "PASTED");

        app.drain_clipboard();

        assert!(app.clipboard_read.is_none());
        assert!(app.clipboard_target.is_none());
        assert_eq!(doc_bytes(app.active_doc().expect("tab doc")), b"PASTED");
    }

    #[test]
    fn clipboard_result_is_dropped_after_a_tab_switch() {
        let mut app = test_app();
        app.add_tab();
        let requesting = app.tabs[0].id;
        app.add_tab();
        assert_ne!(requesting, app.active_tab().expect("second tab").id);

        // The user switches to the new tab before the read reports back.
        finished_read(&mut app, requesting, "PASTED");
        app.drain_clipboard();

        assert!(app.clipboard_read.is_none());
        assert!(app.clipboard_target.is_none());
        assert_eq!(
            doc_bytes(app.active_doc().expect("second tab doc")),
            b"",
            "the result must not paste into the tab the user switched to"
        );
        assert_eq!(
            doc_bytes(app.tabs[0].doc.as_ref().expect("first tab doc")),
            b"",
            "the result must not paste into the tab it came from either"
        );
    }

    /// Saves the active tab and waits for the production save worker to finish.
    fn save_active(app: &mut WhimApp, ctx: &egui::Context) {
        app.trigger_save(ctx);
        pump_workers(app, ctx, "save", |app| {
            app.active_doc().is_some_and(|doc| doc.save_job.is_none())
        });
        assert!(
            !app.active_doc().expect("tab doc").is_dirty(),
            "a finished save leaves the document clean"
        );
    }

    fn reopened_bytes(path: &std::path::Path, len: usize) -> Vec<u8> {
        let opened = open_blocking(path).expect("reopen saved file");
        assert_eq!(opened.len, len as u64, "reopened length");
        let mut bytes = vec![0u8; len];
        opened
            .source
            .read_range(0, &mut bytes)
            .expect("read reopened file");
        bytes
    }

    #[test]
    fn hex_paste_inserts_then_survives_save_reopen_and_undo_redo() {
        let dir = TempDir::new();
        let original = b"0123456789abcdef".to_vec();
        let (mut app, path) = hex_file_tab(&dir, "hex-paste.bin", &original);
        let ctx = egui::Context::default();

        // A bare caret means insert-at-offset, not overwrite: the file grows.
        app.active_doc_mut().expect("tab doc").sel = Selection::caret(4);
        app.trigger_paste("4D 5A".to_owned());

        let inserted = b"0123MZ456789abcdef".to_vec();
        {
            let doc = app.active_doc().expect("tab doc");
            assert_eq!(doc.len(), inserted.len() as u64, "paste inserts bytes");
            assert_eq!(doc_bytes(doc), inserted);
        }

        // Undo restores the old length; redo re-applies the insertion.
        app.active_doc_mut().expect("tab doc").undo();
        assert_eq!(doc_bytes(app.active_doc().expect("tab doc")), original);
        app.active_doc_mut().expect("tab doc").redo();
        assert_eq!(doc_bytes(app.active_doc().expect("tab doc")), inserted);

        // The inserted bytes go through the real save path and come back intact.
        save_active(&mut app, &ctx);
        assert_eq!(std::fs::read(&path).expect("read saved file"), inserted);
        assert_eq!(reopened_bytes(&path, inserted.len()), inserted);
    }

    #[test]
    fn hex_paste_invalid_utf8_survives_save_and_reopen() {
        let dir = TempDir::new();
        let original = b"0123456789abcdef".to_vec();
        let (mut app, path) = hex_file_tab(&dir, "hex-invalid-utf8.bin", &original);
        let ctx = egui::Context::default();

        {
            let doc = app.active_doc_mut().expect("tab doc");
            assert_eq!(doc.encoding, crate::encoding::Encoding::Utf8);
            doc.sel = Selection::caret(4);
        }
        // 0xFF is never valid UTF-8 (unlike 0xDE 0xAD, which is a legal
        // two-byte sequence), so this genuinely leaves the UTF-8 codec behind.
        app.trigger_paste("FF FE".to_owned());
        let expected = b"0123\xFF\xFE456789abcdef".to_vec();
        assert!(
            std::str::from_utf8(&expected).is_err(),
            "fixture must stay invalid UTF-8"
        );
        {
            let doc = app.active_doc().expect("tab doc");
            assert_eq!(doc.len(), expected.len() as u64);
            assert_eq!(doc_bytes(doc), expected);
        }

        // Save writes the bytes verbatim instead of re-encoding them, and a
        // reopen sees exactly the same bytes.
        save_active(&mut app, &ctx);
        assert_eq!(std::fs::read(&path).expect("read saved file"), expected);
        assert_eq!(reopened_bytes(&path, expected.len()), expected);
    }

    #[test]
    fn hex_cut_deletes_then_survives_save_reopen_and_undo_redo() {
        let dir = TempDir::new();
        let original = b"0123456789abcdef".to_vec();
        let (mut app, path) = hex_file_tab(&dir, "hex-cut.bin", &original);
        let ctx = egui::Context::default();

        // Cut copies the selected bytes as hex text, then deletes them once the
        // copy worker reports Done; the shorter buffer proves both happened.
        app.active_doc_mut().expect("tab doc").sel = Selection { anchor: 4, head: 8 };
        app.trigger_cut(&ctx);
        pump_workers(&mut app, &ctx, "cut", |app| {
            app.active_doc().is_some_and(|doc| doc.copy_job.is_none())
        });

        let cut = b"012389abcdef".to_vec();
        {
            let doc = app.active_doc().expect("tab doc");
            assert_eq!(doc.len(), cut.len() as u64, "cut deletes bytes");
            assert_eq!(doc_bytes(doc), cut);
        }

        app.active_doc_mut().expect("tab doc").undo();
        assert_eq!(doc_bytes(app.active_doc().expect("tab doc")), original);
        app.active_doc_mut().expect("tab doc").redo();
        assert_eq!(doc_bytes(app.active_doc().expect("tab doc")), cut);

        save_active(&mut app, &ctx);
        assert_eq!(std::fs::read(&path).expect("read saved file"), cut);
        assert_eq!(reopened_bytes(&path, cut.len()), cut);
    }

    #[test]
    fn session_restore_applies_scroll_and_caret() {
        let dir = TempDir::new();
        let path = dir.file("session.txt", b"one\ntwo\nthree\n");
        let mut app = test_app();
        app.config.session_tabs = vec![SessionTab {
            path: path.to_str().unwrap().to_owned(),
            scroll: 4,
            caret: 5,
        }];
        let ctx = egui::Context::default();
        app.restore_session(&ctx);
        assert_eq!(app.tabs.len(), 1);
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.tabs[0].doc.is_none() && Instant::now() < deadline {
            app.drain_tab_open(&ctx, 0);
            std::thread::sleep(Duration::from_millis(10));
        }
        let doc = app.tabs[0].doc.as_ref().expect("restored doc");
        assert_eq!(doc.sel.head, 5);
        assert_eq!(doc.text_view.top(), 4);
        app.capture_session();
        assert_eq!(app.config.session_tabs[0].caret, 5);
        assert_eq!(app.config.session_tabs[0].scroll, 4);
    }

    /// Paints one Settings section into a plain panel: the headless harness
    /// does not paint egui windows, so the sections are tested directly.
    fn settings_body_texts(
        ctx: &egui::Context,
        section: SettingsSection,
        draft: &mut SettingsDraft,
        recents: &[String],
    ) -> Vec<String> {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(700.0, 520.0),
            )),
            ..Default::default()
        };
        let mut actions = SettingsActions::default();
        let mut probe = RecentProbe::default();
        let output = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                settings_body(ui, section, draft, recents, &mut probe, &mut actions);
            });
        });
        let painted = strip_painted(&output)
            .into_iter()
            .map(|(text, _)| text)
            .collect();
        output.drop_without_applying_deltas();
        assert!(!actions.close, "the section body never closes the window");
        painted
    }

    /// The Markdown preview paints no background of its own, so the central
    /// frame must fill the page. Without the fill the preview showed the raw
    /// window color, and light-mode text on it was unreadable.
    #[test]
    fn the_central_view_fills_the_page() {
        for mode in [theme::ThemeMode::Dark, theme::ThemeMode::Light] {
            let ctx = egui::Context::default();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(700.0, 420.0));
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    egui::CentralPanel::default()
                        .frame(central_frame(mode))
                        .show(ui, |ui| {
                            ui.label("No file open");
                        });
                },
            );
            let page = theme::palette_for(mode).dominant;
            let filled = output.shapes.iter().any(|clipped| {
                matches!(
                    &clipped.shape,
                    egui::Shape::Rect(rect)
                        if rect.fill == page
                            && rect.rect.width() >= screen.width() - 1.0
                            && rect.rect.height() >= screen.height() - 1.0
                )
            });
            assert!(filled, "the central view fills the page in {mode:?}");
            output.drop_without_applying_deltas();
        }
    }

    #[test]
    fn settings_sections_show_their_own_controls() {
        let ctx = egui::Context::default();
        let mut draft = SettingsDraft::from_config(&Config::default());

        let general = settings_body_texts(&ctx, SettingsSection::General, &mut draft, &[]);
        assert!(
            general.iter().any(|text| text == "Interface scale")
                && general
                    .iter()
                    .any(|text| text == "Auto matches your OS light or dark setting."),
            "{general:?}"
        );
        assert!(!general.iter().any(|text| text == "Horizontal margin"));

        let new_document = settings_body_texts(&ctx, SettingsSection::NewDocument, &mut draft, &[]);
        assert!(
            new_document.iter().any(|text| text == "Auto-detect")
                && new_document.iter().any(|text| text == "Windows (CRLF)"),
            "{new_document:?}"
        );

        let files = settings_body_texts(&ctx, SettingsSection::Files, &mut draft, &[]);
        assert!(
            files
                .iter()
                .any(|text| text == "Reopen the last session's tabs on startup"),
            "{files:?}"
        );
        assert!(
            files.iter().any(|text| text == "No recent files yet."),
            "{files:?}"
        );

        let editor = settings_body_texts(&ctx, SettingsSection::Editor, &mut draft, &[]);
        assert!(
            editor.iter().any(|text| text == "Wrap long lines")
                && editor.iter().any(|text| text == "Show line numbers")
                && editor.iter().any(|text| text == "Color code by language"),
            "{editor:?}"
        );

        let markdown = settings_body_texts(&ctx, SettingsSection::Markdown, &mut draft, &[]);
        assert!(
            markdown.iter().any(|text| text == "Horizontal margin")
                && markdown.iter().any(|text| text == "Body text")
                && markdown.iter().any(|text| text == "Light")
                && markdown.iter().any(|text| text == "Dark"),
            "{markdown:?}"
        );
    }

    /// Draws the Settings → Files section once, so the probe sees a frame.
    fn draw_settings_files(
        ctx: &egui::Context,
        draft: &mut SettingsDraft,
        recents: &[String],
        probe: &mut RecentProbe,
    ) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(700.0, 520.0),
            )),
            ..Default::default()
        };
        let mut actions = SettingsActions::default();
        let output = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                settings_body(
                    ui,
                    SettingsSection::Files,
                    draft,
                    recents,
                    probe,
                    &mut actions,
                );
            });
        });
        output.drop_without_applying_deltas();
    }

    #[test]
    fn settings_recent_rows_use_the_worker_check() {
        let dir = TempDir::new();
        let live = dir.file("live.txt", b"x");
        let gone = dir.path().join("gone.txt");
        let recents = vec![
            live.to_str().unwrap().to_owned(),
            gone.to_str().unwrap().to_owned(),
        ];
        let ctx = egui::Context::default();
        let mut draft = SettingsDraft::from_config(&Config::default());
        let mut probe = RecentProbe::default();
        // The first draw starts the check; later draws only take its answer.
        let deadline = Instant::now() + Duration::from_secs(10);
        while (probe.pending.is_some() || probe.rows.is_empty()) && Instant::now() < deadline {
            draw_settings_files(&ctx, &mut draft, &recents, &mut probe);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(probe.pending.is_none(), "the check reports back");
        assert!(!probe.exists(&recents[1]), "a missing file greys out");
        assert!(probe.exists(&recents[0]), "an existing file stays enabled");

        // A file that goes away while the section stays up does not re-check.
        std::fs::remove_file(&live).unwrap();
        draw_settings_files(&ctx, &mut draft, &recents, &mut probe);
        assert!(probe.exists(&recents[0]), "an open list keeps its answer");

        // Closing the window is a close edge: the next opening checks again.
        probe.close();
        draw_settings_files(&ctx, &mut draft, &recents, &mut probe);
        assert!(probe.pending.is_some(), "a reopening starts a new check");
    }

    #[test]
    fn recent_files_menu_lists_paths_and_greys_out_missing_files() {
        let dir = TempDir::new();
        let live = dir.file("live.txt", b"x");
        let gone = dir.path().join("gone.txt");
        let recents = vec![
            live.to_str().unwrap().to_owned(),
            gone.to_str().unwrap().to_owned(),
        ];
        assert_eq!(
            recent_label(&recents[1]),
            ("gone.txt".to_owned(), gone.display().to_string()),
            "a missing file keeps its row"
        );

        let ctx = egui::Context::default();
        let mut probe = RecentProbe::default();
        assert!(
            probe.exists(&recents[1]),
            "before an answer lands a row stays usable"
        );
        // Opening the submenu starts exactly one check; the rows grey out when
        // its answer lands.
        probe.frame(&ctx, &recents, true);
        let deadline = Instant::now() + Duration::from_secs(10);
        while probe.pending.is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
            probe.frame(&ctx, &recents, true);
        }
        assert!(probe.pending.is_none(), "the check reports back");
        assert!(!probe.exists(&recents[1]), "a missing file greys out");
        assert!(probe.exists(&recents[0]), "an existing file stays enabled");

        // A close is an edge: the next opening checks the disk again.
        probe.frame(&ctx, &recents, false);
        probe.frame(&ctx, &recents, true);
        assert!(probe.pending.is_some(), "a reopening starts a new check");

        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(320.0, 240.0),
            )),
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| {
            assert!(
                recent_files_menu(ui, &recents, &probe).is_none(),
                "no click, no pick"
            );
        });
        let painted: Vec<String> = strip_painted(&output)
            .into_iter()
            .map(|(text, _)| text)
            .collect();
        output.drop_without_applying_deltas();
        assert!(
            painted.iter().any(|text| text == "live.txt")
                && painted.iter().any(|text| text == "gone.txt"),
            "{painted:?}"
        );

        let empty = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(320.0, 240.0),
                )),
                ..Default::default()
            },
            |ui| {
                recent_files_menu(ui, &[], &probe);
            },
        );
        let painted: Vec<String> = strip_painted(&empty)
            .into_iter()
            .map(|(text, _)| text)
            .collect();
        empty.drop_without_applying_deltas();
        assert!(
            painted.iter().any(|text| text == "No recent files"),
            "{painted:?}"
        );
    }

    #[test]
    fn settings_draft_restores_defaults_but_keeps_recent_files() {
        let config = Config {
            theme: theme::ThemeMode::Light,
            ui_scale: 125,
            default_encoding: Some(Encoding::ShiftJis.label().to_owned()),
            new_eol: EolKind::Crlf,
            restore_session: false,
            recent_limit: 3,
            markdown_margin_h: 80,
            markdown_margin_v: 70,
            recent_paths: vec!["a.txt".to_owned()],
            ..Config::default()
        };
        let mut draft = SettingsDraft::from_config(&config);
        draft.restore_defaults();

        assert_eq!(draft.theme, theme::ThemeMode::Auto);
        assert_eq!(draft.ui_scale, crate::config::DEFAULT_UI_SCALE);
        assert_eq!(draft.encoding, None);
        assert_eq!(draft.new_eol, EolKind::Lf);
        assert!(draft.restore_session);
        assert_eq!(draft.recent_limit, crate::config::MAX_RECENT_PATHS as u32);
        assert_eq!(draft.markdown_h, DEFAULT_MARKDOWN_MARGIN_H);
        assert_eq!(draft.markdown_v, DEFAULT_MARKDOWN_MARGIN_V);
        assert!(draft.word_wrap);
        assert!(draft.line_numbers);
        assert!(draft.syntax_highlight);
        assert_eq!(config.recent_paths, vec!["a.txt".to_owned()]);
    }

    #[test]
    fn other_settings_keep_per_tab_view_choices() {
        let mut app = test_app();
        app.add_tab();
        // A tab the user switched by hand: wrap on, line numbers off.
        {
            let doc = app.tabs[0].doc.as_mut().expect("doc");
            doc.text_view.wrap = true;
            doc.text_view.line_numbers = false;
        }
        let view = |app: &WhimApp| {
            let doc = app.tabs[0].doc.as_ref().expect("doc");
            (doc.text_view.wrap, doc.text_view.line_numbers)
        };

        // A Markdown margin is not an editor option.
        let mut draft = SettingsDraft::from_config(&app.config);
        draft.markdown_h = app.config.markdown_margin_h.saturating_add(10);
        let (changed, editor_changed) = app.apply_settings_draft(&draft);
        assert!(changed, "the margin is saved");
        assert!(!editor_changed, "the margin touches no tab");
        assert_eq!(
            view(&app),
            (true, false),
            "the tab keeps its own View choices"
        );

        // A theme is not an editor option either.
        let ctx = egui::Context::default();
        let mut draft = SettingsDraft::from_config(&app.config);
        draft.theme = if app.config.theme == theme::ThemeMode::Light {
            theme::ThemeMode::Dark
        } else {
            theme::ThemeMode::Light
        };
        // `apply_theme` skips the process-wide mode, so other tests keep theirs.
        app.apply_theme(&ctx, draft.theme);
        let (changed, editor_changed) = app.apply_settings_draft(&draft);
        assert!(!changed, "the theme was already applied");
        assert!(!editor_changed, "the theme touches no tab");
        assert_eq!(
            view(&app),
            (true, false),
            "the theme keeps the tab's own View choices"
        );

        // Word wrap is an editor option, so it does reach the tabs.
        let mut draft = SettingsDraft::from_config(&app.config);
        draft.word_wrap = false;
        let (changed, editor_changed) = app.apply_settings_draft(&draft);
        assert!(changed, "the wrap setting is saved");
        assert!(editor_changed, "wrap applies to the open tabs");
        assert_eq!(
            view(&app),
            (false, true),
            "the wrap setting reached the tab"
        );
    }

    #[cfg(feature = "syntax")]
    #[test]
    fn status_language_matches_the_painter() {
        assert_eq!(
            language_hint(std::path::Path::new("sample.h")).as_deref(),
            Some("C")
        );
        assert_eq!(language_hint(std::path::Path::new("Cargo.toml")), None);
        assert_eq!(language_hint(std::path::Path::new(".gitignore")), None);
        assert!(syntax_size_allowed(4096));
        assert!(!syntax_size_allowed(u64::MAX / 2));
    }

    #[test]
    fn new_documents_take_the_configured_line_endings() {
        let mut app = test_app();
        app.add_tab();
        assert_eq!(
            app.tabs[0].doc.as_ref().expect("new doc").eol,
            EolKind::Lf,
            "the default stays Unix"
        );

        app.config.new_eol = EolKind::Crlf;
        app.add_tab();
        assert_eq!(
            app.tabs[1].doc.as_ref().expect("new doc").eol,
            EolKind::Crlf,
            "a new Untitled document uses the setting"
        );
    }

    #[test]
    fn settings_owns_the_keyboard_and_hands_it_back() {
        let mut app = test_app();
        app.add_tab();
        let ctx = egui::Context::default();
        let mut frame = eframe::Frame::_new_kittest();
        let doc_len = |app: &WhimApp| app.tabs[0].doc.as_ref().expect("doc").len();

        // The first frame asks the editor for focus, the second one has it.
        let _ = app_frame(&mut app, &ctx, &mut frame, 0.0, Vec::new());
        let _ = app_frame(&mut app, &ctx, &mut frame, 0.1, Vec::new());
        let _ = app_frame(
            &mut app,
            &ctx,
            &mut frame,
            0.2,
            vec![egui::Event::Text("a".into())],
        );
        assert_eq!(doc_len(&app), 1, "typing reaches the focused editor");

        // Ctrl+, opens Settings; the editor must not keep the keyboard.
        let _ = app_frame(
            &mut app,
            &ctx,
            &mut frame,
            0.3,
            vec![egui::Event::Key {
                key: Key::Comma,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::COMMAND,
            }],
        );
        assert!(app.show_settings, "Ctrl+, opens Settings");
        assert!(
            ctx.memory(|memory| memory.focused()).is_none(),
            "no widget keeps focus behind the dialog"
        );
        let _ = app_frame(
            &mut app,
            &ctx,
            &mut frame,
            0.4,
            vec![egui::Event::Text("b".into())],
        );
        assert_eq!(doc_len(&app), 1, "typing behind the dialog edits nothing");

        // Esc closes it and the editor takes the keyboard again.
        let _ = app_frame(
            &mut app,
            &ctx,
            &mut frame,
            0.5,
            vec![egui::Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
        );
        assert!(!app.show_settings, "Esc closes Settings");
        let _ = app_frame(&mut app, &ctx, &mut frame, 0.6, Vec::new());
        let _ = app_frame(
            &mut app,
            &ctx,
            &mut frame,
            0.7,
            vec![egui::Event::Text("c".into())],
        );
        assert_eq!(
            doc_len(&app),
            2,
            "the editor types again once Settings closes"
        );
    }

    #[test]
    fn interface_scale_waits_for_the_slider_to_settle() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        let stored = app.config.ui_scale;

        app.stage_ui_scale(&ctx, 125);
        assert_eq!(app.config.ui_scale, stored, "a slider move does not zoom");
        app.flush_pending_ui_scale(&ctx);
        assert_eq!(
            app.config.ui_scale, stored,
            "the delay keeps running while the value is fresh"
        );

        // Once the settle delay has passed, the staged value lands.
        app.scale_pending = app.scale_pending.map(|(scale, _)| (scale, Instant::now()));
        app.flush_pending_ui_scale(&ctx);
        assert_eq!(app.config.ui_scale, 125);
        assert!(app.scale_pending.is_none());
        assert!(app.ui_scale_dirty, "egui is asked to rescale");

        // Dragging back to the stored value cancels the pending change.
        app.stage_ui_scale(&ctx, 140);
        app.stage_ui_scale(&ctx, 125);
        assert!(app.scale_pending.is_none());
    }

    #[test]
    fn closing_settings_commits_a_staged_scale() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        app.set_settings_open(&ctx, true);
        app.stage_ui_scale(&ctx, 130);
        app.set_settings_open(&ctx, false);
        assert_eq!(app.config.ui_scale, 130, "closing keeps the new scale");
        assert!(app.scale_pending.is_none());
    }

    #[test]
    fn settings_interface_scale_zooms_the_ui() {
        let mut app = test_app();
        app.config.ui_scale = 125;
        app.ui_scale_dirty = true;
        let ctx = egui::Context::default();
        let mut frame = eframe::Frame::_new_kittest();

        let _ = app_frame(&mut app, &ctx, &mut frame, 0.0, Vec::new());
        assert!(!app.ui_scale_dirty, "the stored scale is applied once");

        // egui only takes a new zoom factor into the following pass.
        let _ = app_frame(&mut app, &ctx, &mut frame, 0.1, Vec::new());
        assert!(
            (ctx.zoom_factor() - 1.25).abs() < 0.01,
            "interface scale applied: {}",
            ctx.zoom_factor()
        );
    }

    #[test]
    fn session_restore_honours_the_settings_toggle() {
        let dir = TempDir::new();
        let path = dir.file("session.txt", b"one\ntwo\n");
        let mut app = test_app();
        app.config.session_tabs = vec![SessionTab {
            path: path.to_str().unwrap().to_owned(),
            scroll: 0,
            caret: 0,
        }];
        let ctx = egui::Context::default();

        app.config.restore_session = false;
        app.restore_session(&ctx);
        assert!(app.tabs.is_empty(), "the toggle keeps the session closed");

        app.config.restore_session = true;
        app.restore_session(&ctx);
        assert_eq!(app.tabs.len(), 1, "the toggle opens the remembered tab");
    }

    struct BlockingIndexSource {
        len: u64,
        gate: std::sync::Mutex<Option<mpsc::Receiver<()>>>,
    }

    impl TextSource for BlockingIndexSource {
        fn len(&self) -> u64 {
            self.len
        }

        fn version(&self) -> u64 {
            0
        }

        fn read_range(&self, start: u64, buf: &mut [u8]) -> Result<(), SourceError> {
            if start.saturating_add(buf.len() as u64) > self.len {
                return Err(SourceError::Changed);
            }
            if let Some(rx) = self.gate.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = rx.recv_timeout(std::time::Duration::from_secs(2));
            }
            buf.fill(b'a');
            Ok(())
        }
    }

    fn activity_after_input(raw: egui::RawInput) -> u64 {
        let mut app = test_app();
        app.add_tab();
        let (gate_tx, gate_rx) = mpsc::channel();
        let job = spawn_indexer(
            1,
            Box::new(BlockingIndexSource {
                len: 8 * 1024 * 1024,
                gate: std::sync::Mutex::new(Some(gate_rx)),
            }),
            Box::new(|| {}),
            Encoding::Utf8,
        );
        app.tabs[0].doc.as_mut().expect("tab doc").index_job = Some(job);

        let ctx = egui::Context::default();
        ctx.begin_pass(raw);
        app.drain_workers(&ctx);
        let mut output = ctx.end_pass();
        output.textures_delta.clear();

        let activity = app.tabs[0]
            .doc
            .as_ref()
            .and_then(|d| d.index_job.as_ref())
            .expect("index job")
            .activity_count();
        gate_tx.send(()).unwrap();
        activity
    }

    #[test]
    fn typing_marks_the_active_indexer() {
        let mut raw = egui::RawInput::default();
        raw.events.push(egui::Event::Text("x".into()));
        assert_eq!(activity_after_input(raw), 1);
    }

    #[test]
    fn pointer_down_marks_the_active_indexer() {
        let mut raw = egui::RawInput::default();
        raw.events.push(egui::Event::PointerButton {
            pos: egui::pos2(10.0, 10.0),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        });
        assert_eq!(activity_after_input(raw), 1);
    }

    #[test]
    fn scroll_marks_the_active_indexer() {
        let mut raw = egui::RawInput::default();
        raw.events.push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, 10.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: egui::Modifiers::default(),
        });
        assert_eq!(activity_after_input(raw), 1);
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
    fn pending_table_cell_edit_is_committed_by_tab_commands() {
        let mut app = test_app();
        app.add_tab();
        let doc = app.active_doc_mut().expect("tab doc");
        doc.journal_broken = true;
        doc.name = "notes.md".to_owned();
        doc.apply_edit(
            0..0,
            b"# T\n\n| A |\n| --- |\n| 1 |\n",
            EditOrigin::Text,
            false,
        )
        .unwrap();
        doc.toggle_markdown();
        doc.ensure_markdown().unwrap();
        let table_index = doc
            .markdown()
            .unwrap()
            .blocks
            .iter()
            .position(|block| matches!(block.kind, markdown::BlockKind::Table { .. }))
            .expect("table block");
        let version = doc.buffer.version();
        app.tabs[0]
            .markdown_table_states
            .set_pending_for_test(table_index, version, "19", "1");

        assert!(app.commit_table_edit(0));
        let doc = app.active_doc().expect("tab doc");
        let bytes = read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap();
        assert!(
            String::from_utf8_lossy(&bytes).contains("| 19 |"),
            "{}",
            String::from_utf8_lossy(&bytes)
        );
        assert!(doc.is_dirty());
    }

    #[test]
    fn rendered_markdown_rejects_paste_and_cut() {
        let mut app = test_app();
        app.add_tab();
        let doc = app.active_doc_mut().expect("tab doc");
        doc.journal_broken = true;
        doc.name = "notes.md".to_owned();
        doc.apply_edit(0..0, b"# Title\n", EditOrigin::Text, false)
            .unwrap();
        doc.toggle_markdown();
        assert!(doc.showing_markdown());
        doc.sel = Selection { anchor: 0, head: 3 };
        let before = read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap();

        app.trigger_paste("x".to_owned());
        assert_eq!(
            read_clamped(
                &app.active_doc().unwrap().buffer,
                0,
                app.active_doc().unwrap().len() as usize
            )
            .unwrap(),
            before
        );

        let ctx = egui::Context::default();
        app.trigger_copy(&ctx);
        assert!(app.active_doc().unwrap().copy_job.is_none());
        app.trigger_cut(&ctx);
        let doc = app.active_doc().unwrap();
        assert!(doc.copy_job.is_none());
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            before
        );
    }

    #[test]
    fn rendered_table_rejects_paste_and_cut() {
        let mut app = test_app();
        app.add_tab();
        let doc = app.active_doc_mut().expect("tab doc");
        doc.journal_broken = true;
        doc.name = "data.csv".to_owned();
        doc.table_rendered = true;
        doc.apply_edit(0..0, b"name,value\nalpha,1\n", EditOrigin::Text, false)
            .unwrap();
        assert!(doc.showing_table());
        doc.sel = Selection { anchor: 0, head: 4 };
        let before = read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap();

        app.trigger_paste("x".to_owned());
        let doc = app.active_doc().unwrap();
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            before
        );

        let ctx = egui::Context::default();
        app.trigger_copy(&ctx);
        assert!(app.active_doc().unwrap().copy_job.is_none());
        app.trigger_cut(&ctx);
        let doc = app.active_doc().unwrap();
        assert!(doc.copy_job.is_none());
        assert_eq!(
            read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
            before
        );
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
    fn applying_a_theme_updates_config_visuals_and_open_views() {
        let dir = TempDir::new();
        let path = dir.file("theme.txt", b"alpha\n");
        let mut app = test_app();
        app.add_tab();
        let mut doc = Doc::new(
            open_blocking(&path).expect("open fixture"),
            1,
            Box::new(|| {}),
        );
        doc.journal_broken = true;
        app.tabs[0].doc = Some(doc);
        let ctx = egui::Context::default();

        app.apply_theme(&ctx, theme::ThemeMode::Light);
        assert_eq!(app.config.theme, theme::ThemeMode::Light);
        assert_eq!(ctx.theme(), egui::Theme::Light);
        assert_eq!(
            ctx.global_style().visuals.panel_fill,
            theme::palette_for(theme::ThemeMode::Light).dominant
        );

        app.apply_theme(&ctx, theme::ThemeMode::Dark);
        assert_eq!(app.config.theme, theme::ThemeMode::Dark);
        assert_eq!(ctx.theme(), egui::Theme::Dark);
        assert_eq!(
            ctx.global_style().visuals.panel_fill,
            theme::palette_for(theme::ThemeMode::Dark).dominant
        );

        // Auto is saved as its own preference; with no OS setting to read it
        // paints dark.
        app.apply_theme(&ctx, theme::ThemeMode::Auto);
        assert_eq!(app.config.theme, theme::ThemeMode::Auto);
        assert_eq!(ctx.theme(), egui::Theme::Dark);
        assert_eq!(
            ctx.global_style().visuals.panel_fill,
            theme::palette_for(theme::ThemeMode::Auto).dominant
        );
    }

    #[test]
    fn move_tab_reorders_and_keeps_the_active_tab() {
        let mut app = test_app();
        app.add_tab();
        app.add_tab();
        app.add_tab();
        let ids: Vec<u64> = app.tabs.iter().map(|tab| tab.id).collect();
        app.activate(1);

        // Drag the first tab into the gap just before the last tab.
        app.move_tab(0, 2);
        assert_eq!(
            app.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(),
            vec![ids[1], ids[0], ids[2]]
        );
        assert_eq!(
            app.active_tab().expect("active tab").id,
            ids[1],
            "the active document stays in view across a reorder"
        );

        // Dragging the active tab itself keeps it active at its new slot.
        app.move_tab(0, 3);
        assert_eq!(
            app.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(),
            vec![ids[0], ids[2], ids[1]]
        );
        assert_eq!(app.active_tab().expect("active tab").id, ids[1]);

        // A drop in the tab's own gap, or past the end clamp, is a no-op.
        app.move_tab(2, 2);
        app.move_tab(99, 0);
        assert_eq!(
            app.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(),
            vec![ids[0], ids[2], ids[1]]
        );
    }

    #[test]
    fn close_tabs_to_the_right_closes_clean_tabs() {
        let mut app = test_app();
        app.add_tab();
        app.add_tab();
        app.add_tab();
        let first = app.tabs[0].id;
        assert_eq!(app.active, 2, "each new tab starts active");

        app.close_tabs_to_right(0);

        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.tabs[0].id, first);
        assert_eq!(app.active, 0, "active falls back to the surviving tab");
    }

    #[test]
    fn bulk_close_keeps_tabs_with_unsaved_edits() {
        let mut app = test_app();
        app.add_tab();
        app.add_tab();
        app.add_tab();
        let ids: Vec<u64> = app.tabs.iter().map(|tab| tab.id).collect();
        let kept = app.tabs[1].doc.as_mut().expect("middle tab doc");
        kept.journal_broken = true;
        kept.apply_edit(0..0, b"unsaved", EditOrigin::Text, false)
            .expect("edit the middle tab");
        assert!(app.tabs[1].doc.as_ref().expect("middle doc").is_dirty());

        // Close Other Tabs from the first tab closes the clean third tab only.
        app.close_other_tabs(0);
        assert_eq!(
            app.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(),
            vec![ids[0], ids[1]]
        );

        // Close Tabs to the Right keeps the unsaved tab open.
        app.close_tabs_to_right(0);
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.tabs[1].id, ids[1]);
        assert!(app.tabs[1].doc.as_ref().expect("kept doc").is_dirty());
    }

    /// Painted text and where it landed, including clipped tabs: a scrolled-out
    /// tab still records a shape, so its position proves whether the strip moved.
    fn strip_painted(output: &egui::FullOutput) -> Vec<(String, egui::Rect)> {
        fn visit(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
            match shape {
                egui::Shape::Text(text) => out.push((
                    text.galley.text().to_owned(),
                    egui::Rect::from_min_size(text.pos, text.galley.size()),
                )),
                egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        visit(shape, out);
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in &output.shapes {
            visit(&clipped.shape, &mut out);
        }
        out
    }

    /// Runs one real tab-strip frame headlessly and returns its actions and the
    /// text it painted (including context-menu layers).
    fn strip_frame(
        app: &WhimApp,
        ctx: &egui::Context,
        time: f64,
        events: Vec<egui::Event>,
    ) -> (TabStripActions, Vec<String>) {
        strip_frame_sized(app, ctx, 800.0, time, events)
    }

    fn strip_frame_sized(
        app: &WhimApp,
        ctx: &egui::Context,
        width: f32,
        time: f64,
        events: Vec<egui::Event>,
    ) -> (TabStripActions, Vec<String>) {
        let (actions, painted) = strip_frame_observed(app, ctx, width, time, events);
        (actions, painted.into_iter().map(|(text, _)| text).collect())
    }

    fn strip_frame_observed(
        app: &WhimApp,
        ctx: &egui::Context,
        width: f32,
        time: f64,
        events: Vec<egui::Event>,
    ) -> (TabStripActions, Vec<(String, egui::Rect)>) {
        strip_frame_observed_request(app, ctx, width, time, events, None)
    }

    fn strip_frame_observed_request(
        app: &WhimApp,
        ctx: &egui::Context,
        width: f32,
        time: f64,
        events: Vec<egui::Event>,
        scroll_request: Option<f32>,
    ) -> (TabStripActions, Vec<(String, egui::Rect)>) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, 160.0),
            )),
            time: Some(time),
            events,
            ..Default::default()
        };
        let mut actions = None;
        let output = ctx.run_ui(input, |ui| {
            actions = Some(app.tab_strip(
                ui,
                "Ctrl+W",
                "Ctrl+T",
                app.scroll_active_tab,
                scroll_request,
            ));
        });
        let painted = strip_painted(&output);
        output.drop_without_applying_deltas();
        (actions.expect("the strip draws"), painted)
    }

    /// Runs one real shell frame (menu bar, tab strip, editor) headlessly.
    fn app_frame(
        app: &mut WhimApp,
        ctx: &egui::Context,
        frame: &mut eframe::Frame,
        time: f64,
        events: Vec<egui::Event>,
    ) -> Vec<(String, egui::Rect)> {
        app_frame_sized(app, ctx, frame, egui::vec2(360.0, 200.0), time, events)
    }

    fn app_frame_sized(
        app: &mut WhimApp,
        ctx: &egui::Context,
        frame: &mut eframe::Frame,
        size: egui::Vec2,
        time: f64,
        events: Vec<egui::Event>,
    ) -> Vec<(String, egui::Rect)> {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            time: Some(time),
            events,
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| eframe::App::ui(app, ui, frame));
        let painted = strip_painted(&output);
        output.drop_without_applying_deltas();
        painted
    }

    fn esc_event() -> egui::Event {
        egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// A tab showing a rendered one-line Markdown file, for tests that drive the whole
    /// shell and so go through the real panels around the preview.
    fn markdown_tab_app() -> WhimApp {
        let mut app = test_app();
        app.add_tab();
        let doc = app.active_doc_mut().expect("tab doc");
        doc.journal_broken = true;
        doc.name = "notes.md".to_owned();
        doc.apply_edit(0..0, b"alpha beta alpha\n", EditOrigin::Text, false)
            .unwrap();
        doc.toggle_markdown();
        doc.ensure_markdown().unwrap();
        app
    }

    #[test]
    fn escape_closes_find_and_keeps_the_preview_selection() {
        let mut app = markdown_tab_app();
        app.tabs[0].search.open = true;
        let tab_id = app.tabs[0].id;
        let ctx = egui::Context::default();
        let mut frame = eframe::Frame::_new_kittest();
        let size = egui::vec2(900.0, 700.0);

        let painted = app_frame_sized(&mut app, &ctx, &mut frame, size, 0.0, Vec::new());
        let word = painted
            .iter()
            .find(|(text, _)| text == "alpha beta alpha")
            .map(|(_, rect)| *rect)
            .expect("the preview paints the paragraph");
        let click = egui::pos2(word.left() + 45.0, word.center().y);
        let _ = app_frame_sized(&mut app, &ctx, &mut frame, size, 0.1, click_at(click));
        assert_eq!(
            markdown::preview_occurrence(&ctx, tab_id).as_deref(),
            Some("beta"),
            "the click selects the word under it"
        );

        let _ = app_frame_sized(&mut app, &ctx, &mut frame, size, 0.2, vec![esc_event()]);
        assert!(!app.tabs[0].search.open, "the first Esc closes Find");
        assert_eq!(
            markdown::preview_occurrence(&ctx, tab_id).as_deref(),
            Some("beta"),
            "and leaves the selection it was not dismissing"
        );

        let _ = app_frame_sized(&mut app, &ctx, &mut frame, size, 0.3, vec![esc_event()]);
        assert!(
            markdown::preview_occurrence(&ctx, tab_id).is_none(),
            "with nothing else open, Esc clears the selection"
        );
    }

    #[test]
    fn one_escape_closes_the_copy_modal_and_leaves_the_preview_alone() {
        let mut app = markdown_tab_app();
        let tab_id = app.tabs[0].id;
        let ctx = egui::Context::default();
        let mut frame = eframe::Frame::_new_kittest();
        let size = egui::vec2(900.0, 700.0);

        let painted = app_frame_sized(&mut app, &ctx, &mut frame, size, 0.0, Vec::new());
        let word = painted
            .iter()
            .find(|(text, _)| text == "alpha beta alpha")
            .map(|(_, rect)| *rect)
            .expect("the preview paints the paragraph");
        let click = egui::pos2(word.left() + 45.0, word.center().y);
        let _ = app_frame_sized(&mut app, &ctx, &mut frame, size, 0.1, click_at(click));
        app.copy_dialog = CopyDialog::new(CopyTier::Confirm, "16.0 MB".into());
        app.pending_clip_op = Some(PendingClipboardOp::Copy(CopyKind::Text));

        let _ = app_frame_sized(&mut app, &ctx, &mut frame, size, 0.2, vec![esc_event()]);
        assert!(!app.copy_dialog.shown(), "one Esc closes the modal");
        assert!(
            app.pending_clip_op.is_none(),
            "and drops the clip it was asking about"
        );
        assert_eq!(
            markdown::preview_occurrence(&ctx, tab_id).as_deref(),
            Some("beta"),
            "the selection under the scrim is untouched"
        );
    }

    fn wheel_event(delta_y: f32) -> egui::Event {
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, delta_y),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn click_at(pos: egui::Pos2) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    fn twenty_tab_app() -> WhimApp {
        let mut app = test_app();
        for i in 0..20 {
            app.add_tab();
            let doc = app.tabs[i].doc.as_mut().expect("tab doc");
            doc.journal_broken = true;
            doc.name = format!("tab{i:02}");
        }
        // add_tab activates each tab and asks for a scroll; these tests drive
        // the strip directly, so only wheel/arrow input should move it.
        app.scroll_active_tab = false;
        app
    }

    #[test]
    fn tab_strip_wheel_scrolls_overflowing_tabs() {
        let app = twenty_tab_app();
        let ctx = egui::Context::default();
        let (_, painted) = strip_frame_observed(&app, &ctx, 360.0, 0.0, Vec::new());
        let tab5_before = painted
            .iter()
            .find(|(text, _)| text == "tab05")
            .map(|(_, rect)| *rect)
            .expect("tab05 painted");
        assert!(
            tab5_before.left() > 340.0,
            "tab05 starts outside the viewport: {tab5_before:?}"
        );

        let pointer = egui::pos2(100.0, 12.0);
        let _ = strip_frame_observed(
            &app,
            &ctx,
            360.0,
            0.1,
            vec![egui::Event::PointerMoved(pointer)],
        );
        let wheel = wheel_event(-120.0);
        let mut tab5_after = None;
        for step in 0..30 {
            let mut events = vec![egui::Event::PointerMoved(pointer)];
            if step == 0 {
                events.push(wheel.clone());
            }
            let (_, painted) =
                strip_frame_observed(&app, &ctx, 360.0, 0.2 + step as f64 * 0.1, events);
            if let Some((_, rect)) = painted.iter().find(|(text, _)| text == "tab05")
                && rect.left() < 340.0
            {
                tab5_after = Some(*rect);
                break;
            }
        }
        let tab5_after = tab5_after.expect("the wheel scrolls tab05 into view");
        assert!(
            tab5_after.left() >= 7.0,
            "tab05 landed inside the viewport: {tab5_after:?}"
        );
    }

    #[test]
    fn tab_strip_wheel_scrolls_over_the_arrow_controls() {
        let app = twenty_tab_app();
        let ctx = egui::Context::default();
        let (_, painted) = strip_frame_observed(&app, &ctx, 360.0, 0.0, Vec::new());
        let plus = painted
            .iter()
            .find(|(text, _)| text == "+")
            .map(|(_, rect)| rect.center())
            .expect("new-tab button");
        let (actions, _) = strip_frame_observed(
            &app,
            &ctx,
            360.0,
            0.1,
            vec![egui::Event::PointerMoved(plus), wheel_event(-120.0)],
        );
        let target = actions
            .scroll_to
            .expect("a wheel over the controls scrolls the strip");
        assert!(target > 0.0, "the wheel pages toward later tabs");

        let (_, painted) =
            strip_frame_observed_request(&app, &ctx, 360.0, 0.2, Vec::new(), Some(target));
        let tab5 = painted
            .iter()
            .find(|(text, _)| text == "tab05")
            .map(|(_, rect)| *rect)
            .expect("tab05 after scrolling over the controls");
        assert!(tab5.left() < 340.0, "later tabs become visible: {tab5:?}");
    }

    #[test]
    fn tab_strip_arrows_are_disabled_when_all_tabs_fit() {
        let mut app = test_app();
        app.add_tab();
        app.scroll_active_tab = false;
        let ctx = egui::Context::default();
        let (_, painted) = strip_frame_observed(&app, &ctx, 800.0, 0.0, Vec::new());
        for glyph in ["<", ">"] {
            let center = painted
                .iter()
                .find(|(text, _)| text == glyph)
                .map(|(_, rect)| rect.center())
                .unwrap_or_else(|| panic!("{glyph} painted"));
            let (actions, _) = strip_frame_observed(&app, &ctx, 800.0, 0.1, click_at(center));
            assert_eq!(
                actions.scroll_to, None,
                "a disabled {glyph} arrow does nothing"
            );
        }
    }

    #[test]
    fn tab_strip_arrows_scroll_without_changing_the_active_tab() {
        let app = twenty_tab_app();
        let active = app.active;
        let ctx = egui::Context::default();
        let (_, painted) = strip_frame_observed(&app, &ctx, 360.0, 0.0, Vec::new());
        let right_rect = painted
            .iter()
            .find(|(text, _)| text == ">")
            .map(|(_, rect)| *rect)
            .expect("right scroll arrow");
        let plus_rect = painted
            .iter()
            .find(|(text, _)| text == "+")
            .map(|(_, rect)| *rect)
            .expect("new-tab button");
        assert!(
            right_rect.right() <= plus_rect.left(),
            "arrows sit before the + button"
        );
        assert!(
            plus_rect.right() > 330.0,
            "the + button stays at the far right: {plus_rect:?}"
        );

        let left_start = painted
            .iter()
            .find(|(text, _)| text == "<")
            .map(|(_, rect)| rect.center())
            .expect("left scroll arrow");
        let (actions, _) = strip_frame_observed(&app, &ctx, 360.0, 0.1, click_at(left_start));
        assert_eq!(
            actions.scroll_to, None,
            "the left arrow is disabled at the start"
        );

        let (actions, _) =
            strip_frame_observed(&app, &ctx, 360.0, 0.2, click_at(right_rect.center()));
        let target = actions.scroll_to.expect("the right arrow scrolls");
        assert!(target > 0.0, "the page moves toward later tabs");
        assert_eq!(app.active, active, "scrolling must not activate a tab");

        let (_, painted) =
            strip_frame_observed_request(&app, &ctx, 360.0, 0.3, Vec::new(), Some(target));
        let tab5 = painted
            .iter()
            .find(|(text, _)| text == "tab05")
            .map(|(_, rect)| *rect)
            .expect("tab05 painted after the arrow scroll");
        assert!(
            tab5.left() < 340.0,
            "the right arrow reveals later tabs: {tab5:?}"
        );

        let left = painted
            .iter()
            .find(|(text, _)| text == "<")
            .map(|(_, rect)| rect.center())
            .expect("left scroll arrow");
        let (actions, _) = strip_frame_observed(&app, &ctx, 360.0, 0.4, click_at(left));
        assert_eq!(actions.scroll_to, Some(0.0), "the left arrow returns home");

        let (_, painted) =
            strip_frame_observed_request(&app, &ctx, 360.0, 0.5, Vec::new(), Some(1_000_000.0));
        let right_end = painted
            .iter()
            .find(|(text, _)| text == ">")
            .map(|(_, rect)| rect.center())
            .expect("right scroll arrow at the end");
        let (actions, _) = strip_frame_observed(&app, &ctx, 360.0, 0.6, click_at(right_end));
        assert_eq!(
            actions.scroll_to, None,
            "the right arrow is disabled at the end"
        );
    }

    #[test]
    fn tab_strip_arrow_request_survives_into_the_next_app_frame() {
        let mut app = twenty_tab_app();
        let active = app.active;
        let ctx = egui::Context::default();
        let mut frame = eframe::Frame::_new_kittest();

        let painted = app_frame(&mut app, &ctx, &mut frame, 0.0, Vec::new());
        let right = painted
            .iter()
            .find(|(text, _)| text == ">")
            .map(|(_, rect)| rect.center())
            .expect("right scroll arrow in the app frame");
        let _ = app_frame(&mut app, &ctx, &mut frame, 0.1, click_at(right));
        assert!(
            app.tab_scroll_request.is_some(),
            "the app queues the arrow's offset for the next frame"
        );
        assert_eq!(app.active, active, "scrolling must not activate a tab");

        let painted = app_frame(&mut app, &ctx, &mut frame, 0.2, Vec::new());
        assert!(
            app.tab_scroll_request.is_none(),
            "the queued offset is consumed on the next frame"
        );
        let tab5 = painted
            .iter()
            .find(|(text, _)| text == "tab05")
            .map(|(_, rect)| *rect)
            .expect("tab05 in the full app frame");
        assert!(
            tab5.left() < 340.0,
            "the app frame applies the queued scroll: {tab5:?}"
        );
    }

    #[test]
    fn tab_strip_wheel_scrolls_inside_the_app_frame() {
        let mut app = twenty_tab_app();
        let ctx = egui::Context::default();
        let mut frame = eframe::Frame::_new_kittest();
        let painted = app_frame(&mut app, &ctx, &mut frame, 0.0, Vec::new());
        let pointer = painted
            .iter()
            .find(|(text, _)| text == "tab00")
            .map(|(_, rect)| rect.center())
            .expect("tab00 in the app frame");
        let tab5_before = painted
            .iter()
            .find(|(text, _)| text == "tab05")
            .map(|(_, rect)| *rect)
            .expect("tab05 before scrolling");
        assert!(
            tab5_before.left() > 340.0,
            "tab05 starts outside the app viewport: {tab5_before:?}"
        );

        let _ = app_frame(
            &mut app,
            &ctx,
            &mut frame,
            0.1,
            vec![egui::Event::PointerMoved(pointer)],
        );
        let wheel = wheel_event(-120.0);
        let mut tab5_after = None;
        for step in 0..30 {
            let mut events = vec![egui::Event::PointerMoved(pointer)];
            if step == 0 {
                events.push(wheel.clone());
            }
            let painted = app_frame(&mut app, &ctx, &mut frame, 0.2 + step as f64 * 0.1, events);
            if let Some((_, rect)) = painted.iter().find(|(text, _)| text == "tab05")
                && rect.left() < 340.0
            {
                tab5_after = Some(*rect);
                break;
            }
        }
        assert!(
            tab5_after.is_some(),
            "the wheel scrolls tab05 into view in the real app frame"
        );
    }

    #[test]
    fn tab_strip_drag_reorders_tabs() {
        let mut app = test_app();
        app.add_tab();
        app.add_tab();
        let ids: Vec<u64> = app.tabs.iter().map(|tab| tab.id).collect();
        let ctx = egui::Context::default();

        // Lay out once without a pointer so the tab rects are known.
        let _ = strip_frame(&app, &ctx, 0.0, Vec::new());
        let mut row = ctx.interactive_rects_last_pass();
        row.sort_by(|a, b| a.left().total_cmp(&b.left()));
        assert_eq!(
            row.len(),
            5,
            "two tabs, two scroll arrows and the new-tab button: {row:?}"
        );
        let (first, second) = (row[0], row[1]);

        let _ = strip_frame(
            &app,
            &ctx,
            1.0,
            vec![egui::Event::PointerMoved(first.center())],
        );
        let _ = strip_frame(
            &app,
            &ctx,
            2.0,
            vec![egui::Event::PointerButton {
                pos: first.center(),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        // Past the second tab's midpoint, so the drop gap is after it.
        let target = egui::pos2(second.center().x + 4.0, second.center().y);
        let _ = strip_frame(&app, &ctx, 3.0, vec![egui::Event::PointerMoved(target)]);
        let (actions, _) = strip_frame(
            &app,
            &ctx,
            4.0,
            vec![
                egui::Event::PointerMoved(target),
                egui::Event::PointerButton {
                    pos: target,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );

        assert_eq!(
            actions.move_to,
            Some((0, 2)),
            "the drag reports its drop gap"
        );
        let (from, at) = actions.move_to.expect("drag reorder");
        app.move_tab(from, at);
        assert_eq!(
            app.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(),
            vec![ids[1], ids[0]]
        );
    }

    #[test]
    fn tab_strip_new_tab_button_reports_a_new_tab() {
        let mut app = test_app();
        app.add_tab();
        let ctx = egui::Context::default();
        let _ = strip_frame(&app, &ctx, 0.0, Vec::new());
        let mut row = ctx.interactive_rects_last_pass();
        row.sort_by(|a, b| a.left().total_cmp(&b.left()));
        let plus = row.last().expect("new-tab button").center();

        let (actions, _) = strip_frame(
            &app,
            &ctx,
            0.1,
            vec![
                egui::Event::PointerMoved(plus),
                egui::Event::PointerButton {
                    pos: plus,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: plus,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );

        assert!(actions.new_tab, "the + button asks for a new tab");
    }

    /// Right-clicks the first tab and returns the painted menu text and positions.
    fn open_tab_menu_painted(app: &WhimApp, ctx: &egui::Context) -> Vec<(String, egui::Rect)> {
        let _ = strip_frame(app, ctx, 0.0, Vec::new());
        let mut row = ctx.interactive_rects_last_pass();
        row.sort_by(|a, b| a.left().total_cmp(&b.left()));
        let tab = row[0].center();
        let click = |pressed| egui::Event::PointerButton {
            pos: tab,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let _ = strip_frame(app, ctx, 0.1, vec![egui::Event::PointerMoved(tab)]);
        let (_, opening) =
            strip_frame_observed(app, ctx, 800.0, 0.2, vec![click(true), click(false)]);
        let (_, settled) = strip_frame_observed(app, ctx, 800.0, 0.3, Vec::new());
        opening.into_iter().chain(settled).collect()
    }

    fn open_tab_menu(app: &WhimApp, ctx: &egui::Context) -> Vec<String> {
        open_tab_menu_painted(app, ctx)
            .into_iter()
            .map(|(text, _)| text)
            .collect()
    }

    #[test]
    fn tab_strip_keeps_plus_visible_and_scrolls_while_dragging() {
        let mut app = test_app();
        for i in 0..20 {
            app.add_tab();
            let doc = app.tabs[i].doc.as_mut().expect("tab doc");
            doc.journal_broken = true;
            doc.name = format!("tab{i:02}");
        }
        // The real update clears this after one frame; here only the edge drag
        // should scroll.
        app.scroll_active_tab = false;
        let ctx = egui::Context::default();
        let (_, painted) = strip_frame_observed(&app, &ctx, 360.0, 0.0, Vec::new());
        let mut row = ctx.interactive_rects_last_pass();
        row.sort_by(|a, b| a.left().total_cmp(&b.left()));
        let plus = row
            .iter()
            .copied()
            .filter(|rect| rect.right() <= 360.5)
            .max_by(|a, b| a.right().total_cmp(&b.right()))
            .expect("plus control");
        assert!(
            plus.left() > 320.0,
            "the + stays pinned at the right edge: {plus:?}"
        );
        let tab5_before = painted
            .iter()
            .find(|(text, _)| text == "tab05")
            .map(|(_, rect)| *rect)
            .expect("tab05 painted");
        assert!(
            tab5_before.left() > 340.0,
            "tab05 starts outside the viewport: {tab5_before:?}"
        );

        let start = row[0].center();
        let edge = egui::pos2(357.0, start.y);
        let _ = strip_frame_sized(
            &app,
            &ctx,
            360.0,
            0.1,
            vec![egui::Event::PointerMoved(start)],
        );
        let _ = strip_frame_sized(
            &app,
            &ctx,
            360.0,
            0.2,
            vec![egui::Event::PointerButton {
                pos: start,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        let mut tab5_after = None;
        for step in 0..30 {
            let (_, painted) = strip_frame_observed(
                &app,
                &ctx,
                360.0,
                0.3 + step as f64 * 0.1,
                vec![egui::Event::PointerMoved(edge)],
            );
            if let Some((_, rect)) = painted.iter().find(|(text, _)| text == "tab05")
                && rect.left() < 340.0
            {
                tab5_after = Some(*rect);
                break;
            }
        }
        let tab5_after = tab5_after.expect("dragging at the edge scrolls tab05 into view");
        assert!(
            tab5_after.left() >= 7.0,
            "tab05 landed inside the viewport: {tab5_after:?}"
        );

        let (actions, _) = strip_frame_sized(
            &app,
            &ctx,
            360.0,
            1.6,
            vec![
                egui::Event::PointerMoved(edge),
                egui::Event::PointerButton {
                    pos: edge,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert!(
            actions.move_to.is_some(),
            "a release after edge scrolling still reports a drop: {actions:?}"
        );
    }

    #[test]
    fn activating_an_offscreen_tab_scrolls_it_into_view() {
        let mut app = test_app();
        for i in 0..20 {
            app.add_tab();
            let doc = app.tabs[i].doc.as_mut().expect("tab doc");
            doc.journal_broken = true;
            doc.name = format!("tab{i:02}");
        }
        let ctx = egui::Context::default();
        // The last added tab is active and far outside a 360 pt strip.
        assert!(app.scroll_active_tab, "activation asks for a scroll");
        // Frame 0 requests the scroll; the real update clears the flag right
        // after drawing, so later frames must not keep asking.
        let _ = strip_frame_observed(&app, &ctx, 360.0, 0.0, Vec::new());
        app.scroll_active_tab = false;
        let mut active_rect = None;
        for frame in 1..7 {
            let (_, painted) =
                strip_frame_observed(&app, &ctx, 360.0, frame as f64 * 0.1, Vec::new());
            if let Some((_, rect)) = painted.iter().find(|(text, _)| text == "tab19")
                && rect.left() >= 7.0
                && rect.right() <= 324.0
            {
                active_rect = Some(*rect);
                break;
            }
        }
        let active_rect = active_rect.expect("the active tab is scrolled into view");
        assert!(
            active_rect.left() >= 7.0 && active_rect.right() <= 324.0,
            "active tab is inside the viewport: {active_rect:?}"
        );
    }

    #[test]
    fn tab_strip_right_click_opens_the_tab_menu() {
        let mut app = test_app();
        app.add_tab();
        let ctx = egui::Context::default();
        let texts = open_tab_menu(&app, &ctx);

        assert!(
            texts.iter().any(|text| text == "Close Tab"),
            "right-click should open the tab menu: {texts:?}"
        );
        assert!(
            texts.iter().any(|text| text == "Copy File Name"),
            "untitled tabs can copy their name: {texts:?}"
        );
    }

    #[test]
    fn file_tab_menu_offers_the_path_actions() {
        let dir = TempDir::new();
        let path = dir.file("tab-menu.txt", b"hello");
        let mut app = test_app();
        app.add_tab();
        let opened = open_blocking(&path).expect("open fixture");
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        doc.journal_broken = true;
        app.tabs[0].doc = Some(doc);
        let ctx = egui::Context::default();

        let texts = open_tab_menu(&app, &ctx);

        assert!(
            texts.iter().any(|text| text == "Open File Location"),
            "a file tab can reveal its folder: {texts:?}"
        );
        assert!(
            texts.iter().any(|text| text == "Copy Full Path"),
            "a file tab can copy its path: {texts:?}"
        );
    }

    #[test]
    fn tab_strip_close_glyph_requests_that_tab() {
        let mut app = test_app();
        app.add_tab();
        app.add_tab();
        let ctx = egui::Context::default();
        let _ = strip_frame(&app, &ctx, 0.0, Vec::new());
        let mut row = ctx.interactive_rects_last_pass();
        row.sort_by(|a, b| a.left().total_cmp(&b.left()));
        let first = row[0];
        let close = egui::pos2(first.right() - 17.0, first.center().y);
        let _ = strip_frame(&app, &ctx, 0.1, vec![egui::Event::PointerMoved(close)]);
        let (actions, _) = strip_frame(
            &app,
            &ctx,
            0.2,
            vec![
                egui::Event::PointerMoved(close),
                egui::Event::PointerButton {
                    pos: close,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: close,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );

        assert_eq!(
            actions.close,
            Some(0),
            "the painted close glyph closes its tab"
        );
    }

    #[test]
    fn tab_menu_copy_path_item_reports_the_copy() {
        let dir = TempDir::new();
        let path = dir.file("tab-menu.txt", b"hello");
        let mut app = test_app();
        app.add_tab();
        let opened = open_blocking(&path).expect("open fixture");
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        doc.journal_broken = true;
        app.tabs[0].doc = Some(doc);
        let ctx = egui::Context::default();
        let painted = open_tab_menu_painted(&app, &ctx);
        let item = painted
            .iter()
            .rev()
            .find(|(text, _)| text == "Copy Full Path")
            .map(|(_, rect)| *rect)
            .expect("Copy Full Path item");
        let pos = item.center();

        let (actions, _) = strip_frame(
            &app,
            &ctx,
            0.4,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );

        match actions.menu {
            Some(TabMenuAction::Copy { text, notice }) => {
                assert_eq!(text, path.display().to_string());
                assert_eq!(notice, "Full path copied");
            }
            other => panic!("expected a copy action, got {other:?}"),
        }
    }

    #[test]
    fn ctrl_tab_cycles_forward_and_shift_ctrl_tab_cycles_back() {
        let next = KeyboardShortcut::new(Modifiers::CTRL, Key::Tab);
        let prev = KeyboardShortcut::new(Modifiers::CTRL | Modifiers::SHIFT, Key::Tab);
        let cycle = |modifiers: Modifiers| -> Option<usize> {
            let ctx = egui::Context::default();
            ctx.begin_pass(egui::RawInput {
                events: vec![egui::Event::Key {
                    key: Key::Tab,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                }],
                ..Default::default()
            });
            let target = ctx.input_mut(|input| tab_cycle_target(input, 1, 3, &next, &prev));
            let mut output = ctx.end_pass();
            output.textures_delta.clear();
            target
        };

        assert_eq!(cycle(Modifiers::CTRL), Some(2), "Ctrl+Tab goes forward");
        assert_eq!(
            cycle(Modifiers::CTRL | Modifiers::SHIFT),
            Some(0),
            "Shift+Ctrl+Tab goes back, not forward"
        );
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
    fn open_or_focus_reuses_the_tab_for_an_open_file() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        let dir = TempDir::new();
        let a = dir.file("a.txt", b"a");
        let b = dir.file("b.txt", b"b");

        let first = app.open_or_focus(&ctx, a.clone());
        assert_eq!(app.open_or_focus(&ctx, a.clone()), first);
        assert_eq!(app.tabs.len(), 1);

        let second = app.open_or_focus(&ctx, b);
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.active, second);

        // A different spelling of the same path focuses the original tab.
        let spelled = dir.path().join(".").join("a.txt");
        assert_eq!(app.open_or_focus(&ctx, spelled), first);
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.active, first);
    }

    #[test]
    fn opening_tab_uses_configured_default_encoding() {
        let mut app = test_app();
        app.config.default_encoding = Some(Encoding::Utf16Le.label().to_owned());
        let ctx = egui::Context::default();
        let dir = TempDir::new();
        let path = dir.file("empty.txt", b"");
        let idx = app.add_opening_tab(&ctx, path);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            app.drain_tab_open(&ctx, idx);
            if app.tabs[idx].doc.is_some() || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let doc = app.tabs[idx].doc.as_ref().expect("open completes");
        assert_eq!(
            doc.encoding,
            Encoding::Utf16Le,
            "saved default used for no-signal file"
        );
        assert_eq!(
            doc.encoding_source,
            crate::encoding::EncodingSource::Default
        );
    }

    #[test]
    fn a_saved_encoding_choice_wins_over_detection_on_reopen() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        let dir = TempDir::new();
        // Valid UTF-8: without the saved choice, detection would pick UTF-8.
        let path = dir.file("note.csv", b"name,note\nalice,hello\n");
        app.config
            .set_encoding_override(&path, Some(Encoding::Utf16Le));
        let idx = app.add_opening_tab(&ctx, path);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            app.drain_tab_open(&ctx, idx);
            if app.tabs[idx].doc.is_some() || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let doc = app.tabs[idx].doc.as_ref().expect("open completes");
        assert_eq!(
            doc.encoding,
            Encoding::Utf16Le,
            "the saved choice replaces detection"
        );
    }

    #[test]
    fn a_saved_choice_follows_a_renamed_file() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        let dir = TempDir::new();
        let original = dir.file("note.csv", b"name,note\nalice,hello\n");
        let renamed = dir.file("moved.csv", b"name,note\nalice,hello\n");
        // The choice is saved under the old name, stamped with the file content.
        let opened = open_blocking(&original).expect("open fixture");
        let doc = Doc::new(opened, 1, Box::new(|| {}));
        let stamp = doc.content_stamp().expect("content stamp");
        app.config
            .set_encoding_override_stamped(&original, Some(Encoding::Utf16Le), Some(stamp));
        let idx = app.add_opening_tab(&ctx, renamed);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            app.drain_tab_open(&ctx, idx);
            if app.tabs[idx].doc.is_some() || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let doc = app.tabs[idx].doc.as_ref().expect("open completes");
        assert_eq!(
            doc.encoding,
            Encoding::Utf16Le,
            "the renamed file is found by its content stamp"
        );
    }

    #[test]
    fn editor_font_size_reaches_the_text_view() {
        let mut app = test_app();
        app.config.editor_font_size = 20;
        app.add_tab();
        let dir = TempDir::new();
        let path = dir.file("a.txt", b"a\n");
        let opened = open_blocking(&path).expect("open fixture");
        app.tabs[0].doc = Some(Doc::new(opened, 1, Box::new(|| {})));
        app.apply_editor_prefs_all();
        let doc = app.tabs[0].doc.as_ref().expect("doc");
        assert_eq!(doc.text_view.font_size, 20.0);
        assert_eq!(
            doc.hex_view.font_size, 20.0,
            "the hex dump follows the same size"
        );
    }

    #[test]
    fn diagnostics_name_the_codec_and_the_first_bytes() {
        let mut app = test_app();
        app.add_tab();
        let dir = TempDir::new();
        let path = dir.file("a.csv", b"id,name\r\n1,x\r\n");
        let opened = open_blocking(&path).expect("open fixture");
        app.tabs[0].doc = Some(Doc::new(opened, 1, Box::new(|| {})));
        let text = app.diagnostics_text();
        assert!(text.contains("codec: UTF-8"), "{text}");
        assert!(text.contains("eol: CRLF"), "{text}");
        assert!(text.contains("first bytes: 69 64 2C"), "{text}");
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
                forced_encoding: None,
                rx,
            }),
            markdown_table_states: markdown::TableUiStates::default(),
            search: SearchState::default(),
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
            forced_encoding: None,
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
            markdown_table_states: markdown::TableUiStates::default(),
            search: SearchState::default(),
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
            markdown_table_states: markdown::TableUiStates::default(),
            search: SearchState::default(),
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

    /// Structural GUI-flow coverage: a real file is opened through the app's async
    /// open path, switched into its rendered/table view, painted by the same view
    /// functions the app uses, and closed. PNG snapshots are intentionally not
    /// asserted here: the headless egui harness has no byte-stable software
    /// rasterizer, so the stable gate is the shape geometry plus the visible text
    /// asserted by the Markdown/table render matrices.
    #[cfg(feature = "parquet")]
    #[test]
    fn render_app_flow_markdown_csv_and_parquet_and_closes_tabs() {
        let dir = TempDir::new();
        let markdown_path = dir.file(
            "notes.md",
            b"# Notes\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n\n```mermaid\ngraph TD\n  A --> B\n```\n",
        );
        let csv_path = dir.file(
            "data.csv",
            b"name,note\nalice,\"hello, world\"\nbob,\"line1\nline2\"\n",
        );
        let parquet_path = dir.file("data.parquet", b"");
        crate::table::write_test_parquet_fixture(&parquet_path);

        let mut app = test_app();
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 700.0),
            )),
            ..Default::default()
        };

        for path in [markdown_path, csv_path, parquet_path] {
            let idx = app.add_opening_tab(&ctx, path);
            let deadline = Instant::now() + Duration::from_secs(10);
            while app.tabs[idx].doc.is_none() && Instant::now() < deadline {
                app.drain_tab_open(&ctx, idx);
                std::thread::sleep(Duration::from_millis(10));
            }
            let doc = app.tabs[idx].doc.as_mut().expect("opened document");
            if doc.is_markdown() {
                doc.toggle_markdown();
                doc.ensure_markdown().expect("markdown model");
            }
            if doc.is_tabular() {
                doc.table_rendered = true;
                doc.ensure_table(Box::new(|| {})).expect("table model");
                if doc.is_parquet() {
                    let deadline = Instant::now() + Duration::from_secs(10);
                    while doc.table().is_none() && Instant::now() < deadline {
                        doc.poll_table_job();
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    assert!(doc.table().is_some(), "Parquet preview did not load");
                }
            }

            let kind = doc.table_kind();
            let markdown_doc = doc.markdown().cloned();
            let table_doc = doc.table().cloned();
            let mut frame = ctx.run_ui(input.clone(), |ui| {
                if let Some(markdown) = markdown_doc.as_ref() {
                    markdown::show(ui, markdown, 1, markdown::MarkdownStyle::default());
                } else if let (Some(table), Some(kind)) = (table_doc.as_ref(), kind) {
                    table::show(ui, table, 1, kind);
                }
            });
            frame.textures_delta.clear();
            assert!(!frame.shapes.is_empty(), "the active view painted nothing");

            app.close_tab(idx);
            assert!(
                app.tabs.is_empty(),
                "clean tab should close without a prompt"
            );
        }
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
            markdown_table_states: markdown::TableUiStates::default(),
            search: SearchState::default(),
        });
        app.reload_prompt = Some(ReloadPrompt { tab: 7, rx: rx1 });
        app.pending_reload = Some(PendingReload {
            tab: 7,
            generation: 1,
            forced_encoding: None,
            rx: rx2,
        });
        app.save_conflict = Some(SaveConflictPending { tab: 7, rx: rx3 });
        app.close_tab(0);
        assert!(app.reload_prompt.is_none());
        assert!(app.pending_reload.is_none());
        assert!(app.save_conflict.is_none());
    }

    /// Opens `path` as the active file-backed tab with journaling off, so the
    /// test never writes to the real recovery directory.
    fn file_tab(app: &mut WhimApp, path: &std::path::Path) {
        let idx = app.add_tab();
        let opened = open_blocking(path).expect("open fixture");
        let mut doc = Doc::new(opened, 1, Box::new(|| {}));
        doc.journal_broken = true;
        app.tabs[idx].doc = Some(doc);
        app.active = idx;
    }

    #[test]
    fn read_only_refuses_text_edits_and_says_why() {
        let dir = TempDir::new();
        let path = dir.file("read-only.txt", b"hello");
        let mut app = test_app();
        file_tab(&mut app, &path);
        let doc = app.active_doc_mut().expect("doc");
        doc.read_only = true;
        doc.sel = Selection::caret(5);
        let ctx = egui::Context::default();

        app.apply_text_intents(&ctx, vec![TextEditIntent::InsertText("!".into())]);

        let doc = app.active_doc().expect("doc");
        assert_eq!(doc_bytes(doc), b"hello", "read-only typed text is dropped");
        assert!(!doc.is_dirty(), "a refused edit must not dirty the tab");
        assert!(
            app.status
                .transient
                .as_ref()
                .is_some_and(|t| t.text.contains("Read-only")),
            "the refusal is explained in the status bar"
        );
    }

    #[test]
    fn read_only_toggle_flips_only_the_active_tab() {
        let dir = TempDir::new();
        let first = dir.file("first.txt", b"one");
        let second = dir.file("second.txt", b"two");
        let mut app = test_app();
        file_tab(&mut app, &first);
        file_tab(&mut app, &second);
        assert_eq!(app.active, 1, "the second tab is active");

        let ctx = egui::Context::default();
        assert_eq!(app.toggle_read_only(&ctx), Some(true));
        assert!(app.tabs[1].doc.as_ref().expect("doc").read_only);
        assert!(!app.tabs[0].doc.as_ref().expect("doc").read_only);
        assert!(
            app.status
                .transient
                .as_ref()
                .is_some_and(|t| t.text.contains("Read-only")),
            "the toggle is reported"
        );

        assert_eq!(app.toggle_read_only(&ctx), Some(false));
        assert!(!app.tabs[1].doc.as_ref().expect("doc").read_only);
    }

    #[test]
    fn read_only_keeps_copy_and_select_all_enabled() {
        let dir = TempDir::new();
        let path = dir.file("read-only-copy.txt", b"hello");
        let mut app = test_app();
        file_tab(&mut app, &path);
        let doc = app.active_doc_mut().expect("doc");
        doc.read_only = true;
        doc.sel = Selection { anchor: 0, head: 3 };

        let (can_copy, can_cut, can_paste, can_select_all) = app.clipboard_actions();
        assert!(can_copy, "reading a read-only tab is allowed");
        assert!(!can_cut, "cut would mutate the buffer");
        assert!(!can_paste, "paste would mutate the buffer");
        assert!(can_select_all);
    }

    #[test]
    fn delete_removes_the_selection_or_the_character_after_the_caret() {
        let dir = TempDir::new();
        let path = dir.file("delete.txt", b"hello");
        let mut app = test_app();
        file_tab(&mut app, &path);
        app.active_doc_mut().expect("doc").sel = Selection { anchor: 1, head: 4 };

        app.delete_selection_or_forward();
        assert_eq!(doc_bytes(app.active_doc().expect("doc")), b"ho");

        app.active_doc_mut().expect("doc").sel = Selection::caret(1);
        app.delete_selection_or_forward();
        assert_eq!(
            doc_bytes(app.active_doc().expect("doc")),
            b"h",
            "a bare caret deletes the character after it"
        );
    }

    #[test]
    fn copy_full_path_reports_and_copies_the_active_path() {
        let dir = TempDir::new();
        let path = dir.file("copy-path.txt", b"hello");
        let mut app = test_app();
        file_tab(&mut app, &path);
        let ctx = egui::Context::default();
        let expected = path.display().to_string();
        let mut copied = false;
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            copied = app.copy_active_path(ui.ctx());
        });
        frame.textures_delta.clear();

        assert!(copied, "a file-backed tab has a path to copy");
        assert!(
            frame
                .platform_output
                .commands
                .iter()
                .any(|command| matches!(
                    command,
                    egui::OutputCommand::CopyText(text) if text == &expected
                )),
            "the full path is put on the clipboard"
        );
        assert!(
            app.status
                .transient
                .as_ref()
                .is_some_and(|t| t.text == "Full path copied"),
            "the copy is reported"
        );
    }
}
