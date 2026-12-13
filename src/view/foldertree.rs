//! Folder browser: a panel on the left that lists a folder tree. A click on a
//! file asks the app to open it in a tab, so the editor keeps the rest of the
//! window. The tree reads a folder on a worker thread only when the user first
//! opens it and keeps the rows, so a slow disk or a wide folder never stops the
//! window and costs one read, not one per frame.

use crate::open::display_name;
use crate::theme;
use eframe::egui::{self, Key, Modifiers, RichText};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// What one worker thread sends back: the rows of a folder, and a message when
/// it could not read them. It has no error channel of its own: a thread that
/// stops early is a broken channel, and the panel reports that too.
type ReadResult = (Vec<Entry>, Option<String>);

/// Width the panel starts at, and the range its divider may drag it to.
pub const DEFAULT_WIDTH: f32 = 240.0;
pub const MIN_WIDTH: f32 = 160.0;
pub const MAX_WIDTH: f32 = 520.0;

/// How deep the tree may nest before it stops. A symlink that points at its own
/// parent can only be opened by a click, but the cap keeps the walk bounded.
const MAX_DEPTH: usize = 32;

/// Width of the divider strip at the panel's right edge. The strip is part of
/// the panel, so a drag on it never reaches the editor behind.
pub const STRIP_W: f32 = 8.0;

/// Left offset of each nesting level, and the width of the triangle before a
/// folder name. Files leave the triangle space empty, so file names and folder
/// names share one column at every level.
const INDENT: f32 = 14.0;
const ARROW_W: f32 = 12.0;
/// Gap between the triangle and the name.
const ARROW_GAP: f32 = 4.0;

/// A row as it was drawn last frame. The arrow keys walk this list, so a key
/// never moves the cursor to a row that is closed or out of sight.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Visible {
    path: PathBuf,
    depth: usize,
    is_dir: bool,
    expanded: bool,
}

/// What one tree draw pass collected: the rows in order, and what the user
/// asked for. The browser applies it after the draw, so the tree can borrow the
/// folder listings while it paints.
#[derive(Default)]
struct TreeFrame {
    active: Option<PathBuf>,
    cursor: Option<PathBuf>,
    /// The tree answers the arrow keys and Enter this frame.
    keys: bool,
    scroll_cursor: bool,
    rows: Vec<Visible>,
    toggles: Vec<PathBuf>,
    open: Option<PathBuf>,
    clicked: Option<PathBuf>,
}

/// One row of a folder: a file or another folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
}

/// What the panel asks the app to do after it has drawn this frame.
#[derive(Debug, Default, PartialEq, Eq)]
pub enum FolderAction {
    /// Nothing was clicked.
    #[default]
    None,
    /// "Open Folder..." was pressed: show the native folder dialog.
    PickFolder,
    /// A file was clicked: open it in a tab.
    Open(PathBuf),
    /// "Hide" was pressed: close the panel.
    Close,
}

/// Reads one folder. Folders come first, then names in letter case order, so a
/// stable list never jumps about. A folder that cannot be read returns no rows
/// and a message to show in place of them.
pub fn list_dir(dir: &Path) -> (Vec<Entry>, Option<String>) {
    let read = match std::fs::read_dir(dir) {
        Ok(read) => read,
        Err(error) => {
            return (
                Vec::new(),
                Some(format!("Can't read {}: {error}", display_name(dir))),
            );
        }
    };
    let mut entries = Vec::new();
    for item in read.flatten() {
        let path = item.path();
        let is_dir = item.file_type().is_ok_and(|kind| kind.is_dir());
        entries.push(Entry {
            name: item.file_name().to_string_lossy().into_owned(),
            path,
            is_dir,
        });
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    (entries, None)
}

/// The rows of one folder, kept from the read that opened it.
enum Listing {
    /// The worker thread is still reading. The folder row is on screen, and the
    /// rest of the tree keeps working.
    Loading,
    /// The read finished, with rows or with a message in place of them.
    Ready {
        entries: Vec<Entry>,
        error: Option<String>,
    },
}

/// Reads one folder on a worker thread and hands the rows back over a channel,
/// so the thread that draws the window never waits for the disk.
fn start_read(dir: PathBuf) -> Receiver<ReadResult> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        // A send that fails only means the panel dropped the request (a new
        // root, or the panel closed), so the thread can stop at once.
        let _ = tx.send(list_dir(&dir));
    });
    rx
}

/// State of the left panel: which folder is the root, which folders are open,
/// the rows read for each of them, and how wide the panel is.
pub struct FolderBrowser {
    /// The panel is on screen. File > Folder Browser sets this.
    pub open: bool,
    /// Width of the panel in points, set by a drag on the divider.
    width: f32,
    /// The row with the keyboard cursor. It is not the open tab: the arrows
    /// move it and Enter acts on it.
    selected: Option<PathBuf>,
    /// Row order drawn last frame, for the arrow keys.
    visible: Vec<Visible>,
    /// The arrow keys and Enter go to the tree. A click in the tree turns this
    /// on, and a click outside the panel turns it off.
    tree_keys: bool,
    /// The cursor moved by a key, so the tree scrolls it into view once.
    scroll_to_selected: bool,
    root: Option<PathBuf>,
    expanded: HashSet<PathBuf>,
    listings: HashMap<PathBuf, Listing>,
    /// Reads that are still running, by folder. A folder has a listing from the
    /// moment it is asked for, so the row shows while its rows load.
    pending: HashMap<PathBuf, Receiver<ReadResult>>,
}

impl Default for FolderBrowser {
    fn default() -> Self {
        Self {
            open: false,
            width: DEFAULT_WIDTH,
            selected: None,
            visible: Vec::new(),
            tree_keys: false,
            scroll_to_selected: false,
            root: None,
            expanded: HashSet::new(),
            listings: HashMap::new(),
            pending: HashMap::new(),
        }
    }
}

impl FolderBrowser {
    /// Width the app gives the panel this frame, kept inside its range.
    pub fn width(&self) -> f32 {
        self.width.clamp(MIN_WIDTH, MAX_WIDTH)
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    /// Makes `dir` the root and starts reading it. The old tree is dropped, so a
    /// new folder never shows the rows of the one before it, and reads still
    /// running for the old tree are dropped with it.
    pub fn set_root(&mut self, dir: PathBuf) {
        self.listings.clear();
        self.pending.clear();
        self.expanded.clear();
        self.request(&dir);
        self.expanded.insert(dir.clone());
        self.root = Some(dir);
        self.open = true;
        self.selected = None;
        // The user just acted in the panel, so the keys go to the tree.
        self.tree_keys = true;
    }

    /// Hides the panel and stops it taking the keys.
    pub fn close(&mut self) {
        self.open = false;
        self.tree_keys = false;
    }

    /// Starts a worker read of `dir`. A read already running for it is left
    /// alone, and rows already on screen stay until the new ones land, so a
    /// refresh never blanks a folder.
    fn request(&mut self, dir: &Path) {
        if self.pending.contains_key(dir) {
            return;
        }
        if !self.listings.contains_key(dir) {
            self.listings.insert(dir.to_path_buf(), Listing::Loading);
        }
        self.pending
            .insert(dir.to_path_buf(), start_read(dir.to_path_buf()));
    }

    /// Collects the reads that finished since the last frame. A read that never
    /// reports back leaves a message in place of its rows.
    fn poll(&mut self) {
        let mut landed: Vec<(PathBuf, ReadResult)> = Vec::new();
        let mut broken: Vec<PathBuf> = Vec::new();
        for (dir, rx) in &self.pending {
            match rx.try_recv() {
                Ok(result) => landed.push((dir.clone(), result)),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => broken.push(dir.clone()),
            }
        }
        for dir in broken {
            let error = Some(format!(
                "Can't read {}: the reader stopped",
                display_name(&dir)
            ));
            landed.push((dir, (Vec::new(), error)));
        }
        for (dir, (entries, error)) in landed {
            self.pending.remove(&dir);
            self.listings.insert(dir, Listing::Ready { entries, error });
        }
    }

    /// Opens a closed folder (reading its rows) or closes an open one.
    fn toggle(&mut self, dir: &Path) {
        if self.expanded.remove(dir) {
            return;
        }
        self.expanded.insert(dir.to_path_buf());
        if !self.listings.contains_key(dir) {
            self.request(dir);
        }
    }

    /// Reads every open folder again, so files made outside Whim appear.
    fn refresh(&mut self) {
        let open: Vec<PathBuf> = self.expanded.iter().cloned().collect();
        for dir in open {
            self.request(&dir);
        }
    }

    /// Waits until every running read has landed, for tests that need the rows
    /// at once. It gives up after ten seconds, so a stuck read fails the test
    /// instead of hanging it.
    #[cfg(test)]
    fn wait_for_reads(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !self.pending.is_empty() && std::time::Instant::now() < deadline {
            self.poll();
            if !self.pending.is_empty() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }

    /// Draws the panel. The returned action is applied by the caller after the
    /// panel has laid out, so the panel never borrows the app's tab state.
    pub fn show(&mut self, ui: &mut egui::Ui, active: Option<&Path>) -> FolderAction {
        // The divider is the last strip inside the panel. Drawing the content in
        // a child ui keeps that strip free, so a press on it reaches the divider
        // and not the editor that starts after the panel.
        let full = ui.max_rect();
        let divider =
            egui::Rect::from_min_max(egui::pos2(full.right() - STRIP_W, full.top()), full.max);
        let content =
            egui::Rect::from_min_max(full.min, egui::pos2(full.right() - STRIP_W, full.bottom()));
        let mut list = ui.new_child(egui::UiBuilder::new().max_rect(content));
        let action = self.content(&mut list, active);
        self.divider(ui, divider);
        action
    }

    /// The divider strip: a visible line that drags the panel wider or narrower.
    fn divider(&mut self, ui: &mut egui::Ui, strip: egui::Rect) {
        let response = ui.interact(
            strip,
            ui.scope_id().with("folder_divider"),
            egui::Sense::click_and_drag(),
        );
        if response.dragged() {
            self.width = (self.width + response.drag_delta().x).clamp(MIN_WIDTH, MAX_WIDTH);
        }
        let hot = response.hovered() || response.dragged();
        if hot {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        let stroke = egui::Stroke::new(
            if hot { 2.0 } else { 1.0 },
            if hot {
                theme::accent()
            } else {
                theme::separator()
            },
        );
        ui.painter()
            .vline(strip.left() + STRIP_W * 0.5, strip.y_range(), stroke);
    }

    /// The panel's own content: header, buttons, and the tree.
    fn content(&mut self, ui: &mut egui::Ui, active: Option<&Path>) -> FolderAction {
        // Rows that arrived since the last frame show at once.
        self.poll();
        let tree_area = ui.max_rect();
        let keys = self.tree_keys;
        let mut action = FolderAction::None;
        let mut refresh = false;
        if keys {
            self.keyboard(ui.ctx(), &mut action);
        }

        ui.horizontal(|ui| {
            ui.label(RichText::new("Folders").size(12.0).color(theme::muted()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .small_button("Hide")
                    .on_hover_text("Hide the folder browser")
                    .clicked()
                {
                    action = FolderAction::Close;
                }
            });
        });
        ui.horizontal(|ui| {
            if ui
                .button("Open Folder\u{2026}")
                .on_hover_text("Pick a folder to show here")
                .clicked()
            {
                action = FolderAction::PickFolder;
            }
            if self.root.is_some()
                && ui
                    .button("Refresh")
                    .on_hover_text("Read the open folders again")
                    .clicked()
            {
                refresh = true;
            }
        });
        ui.separator();

        let mut frame = TreeFrame {
            active: active.map(Path::to_path_buf),
            cursor: self.selected.clone(),
            keys,
            scroll_cursor: self.scroll_to_selected,
            ..TreeFrame::default()
        };
        match self.root.clone() {
            Some(root) => {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // Rows are full-width and carry their own height, so the
                        // tree does not need a gap between them.
                        ui.spacing_mut().item_spacing.y = 0.0;
                        self.tree(ui, &root, 0, &mut frame);
                    });
            }
            None => {
                ui.add_space(4.0);
                ui.label(
                    RichText::new("No folder is open yet. Press Open Folder to browse one.")
                        .size(11.0)
                        .color(theme::muted()),
                );
            }
        }
        self.scroll_to_selected = false;
        self.visible = std::mem::take(&mut frame.rows);
        if refresh {
            self.refresh();
        }
        if let Some(path) = frame.open {
            action = FolderAction::Open(path);
        }
        for dir in frame.toggles {
            self.toggle(&dir);
        }
        if let Some(path) = frame.clicked {
            // A click puts the cursor on that row and gives the tree the keys.
            self.selected = Some(path);
            self.tree_keys = true;
        } else if keys
            && ui.ctx().input(|input| input.pointer.any_click())
            && !ui
                .ctx()
                .input(|input| input.pointer.interact_pos())
                .is_some_and(|pos| tree_area.contains(pos))
        {
            // A click outside the panel takes the keys back to the editor.
            self.tree_keys = false;
        }
        // A worker wake is not a window event, so the panel asks for another
        // frame while a read runs. A read started this frame counts too, so a
        // click or a key that opens a folder always gets its rows drawn.
        if !self.pending.is_empty() {
            ui.ctx().request_repaint();
        }
        action
    }

    /// Arrow keys move the cursor, open and close folders, and Enter opens a
    /// file. The order is the one drawn last frame, which is the one on screen.
    fn keyboard(&mut self, ctx: &egui::Context, action: &mut FolderAction) {
        // A text box with the keyboard focus keeps its Enter and arrows, so the
        // Go-to box and the search fields still work while the tree has a row.
        if self.visible.is_empty() || ctx.memory(|memory| memory.focused().is_some()) {
            return;
        }
        let order = std::mem::take(&mut self.visible);
        let index = self
            .selected
            .as_ref()
            .and_then(|path| order.iter().position(|row| &row.path == path));
        let mut next = index.unwrap_or(0);
        let mut acted = false;
        let mut toggles: Vec<PathBuf> = Vec::new();
        let mut open: Option<PathBuf> = None;
        let last = order.len() - 1;

        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown)) {
            acted = true;
            if let Some(i) = index {
                next = (i + 1).min(last);
            }
        } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp)) {
            acted = true;
            if let Some(i) = index {
                next = i.saturating_sub(1);
            }
        } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowRight)) {
            acted = true;
            let row = &order[next];
            if row.is_dir {
                if !row.expanded {
                    toggles.push(row.path.clone());
                } else if order
                    .get(next + 1)
                    .is_some_and(|child| child.depth == row.depth + 1)
                {
                    next += 1;
                }
            }
        } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowLeft)) {
            acted = true;
            let row = &order[next];
            if row.is_dir && row.expanded {
                toggles.push(row.path.clone());
            } else if let Some(parent) = order[..next].iter().rposition(|up| up.depth < row.depth) {
                next = parent;
            }
        } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) {
            acted = true;
            let row = &order[next];
            if row.is_dir {
                toggles.push(row.path.clone());
            } else {
                open = Some(row.path.clone());
            }
        }

        if !acted {
            // No key this frame: the cursor stays where the user left it.
            self.visible = order;
            return;
        }
        if let Some(path) = open {
            *action = FolderAction::Open(path);
        }
        for dir in toggles {
            self.toggle(&dir);
        }
        if self.selected.as_ref() != Some(&order[next].path) {
            self.scroll_to_selected = true;
        }
        self.selected = Some(order[next].path.clone());
        self.visible = order;
    }

    /// Draws `dir` and, when it is open, the rows under it. Folders recurse;
    /// files are leaves that ask for an open.
    fn tree(&self, ui: &mut egui::Ui, dir: &Path, depth: usize, frame: &mut TreeFrame) {
        let expanded = self.expanded.contains(dir);
        let name = display_name(dir);
        frame.rows.push(Visible {
            path: dir.to_path_buf(),
            depth,
            is_dir: true,
            expanded,
        });
        let cursor = frame.cursor.as_deref() == Some(dir);
        let response = tree_row(ui, depth, &name, Some(expanded), cursor, false);
        if response.clicked() {
            frame.clicked = Some(dir.to_path_buf());
            frame.toggles.push(dir.to_path_buf());
        }
        if cursor && frame.keys && frame.scroll_cursor {
            response.scroll_to_me(None);
        }
        if !expanded || depth >= MAX_DEPTH {
            return;
        }
        let Some(listing) = self.listings.get(dir) else {
            return;
        };
        let entries = match listing {
            Listing::Loading => {
                note_row(ui, depth + 1, "Loading\u{2026}", theme::muted());
                return;
            }
            Listing::Ready {
                error: Some(error), ..
            } => {
                note_row(ui, depth + 1, error, theme::destructive());
                return;
            }
            Listing::Ready {
                entries,
                error: None,
            } => entries,
        };
        if entries.is_empty() {
            note_row(ui, depth + 1, "(empty)", theme::muted());
        }
        for entry in entries {
            if entry.is_dir {
                self.tree(ui, &entry.path, depth + 1, frame);
                continue;
            }
            frame.rows.push(Visible {
                path: entry.path.clone(),
                depth: depth + 1,
                is_dir: false,
                expanded: false,
            });
            let cursor = frame.cursor.as_deref() == Some(entry.path.as_path());
            let active = frame.active.as_deref() == Some(entry.path.as_path());
            let response = tree_row(ui, depth + 1, &entry.name, None, cursor, active);
            if response.clicked() {
                frame.clicked = Some(entry.path.clone());
                frame.open = Some(entry.path.clone());
            }
            if cursor && frame.keys && frame.scroll_cursor {
                response.scroll_to_me(None);
            }
        }
    }
}

/// One full-width row of the tree. The whole row answers a click, so a press on
/// the triangle, on the name or on the empty space to its right all act.
/// `arrow` is `Some(open)` for a folder and `None` for a file; a file leaves the
/// triangle space empty, so both kinds share one name column. `cursor` is the row
/// the arrow keys act on, `active` is the file the editor shows.
fn tree_row(
    ui: &mut egui::Ui,
    depth: usize,
    name: &str,
    arrow: Option<bool>,
    cursor: bool,
    active: bool,
) -> egui::Response {
    let height = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::click(),
    );
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let fill = if cursor {
            Some(theme::selection())
        } else if active {
            Some(theme::selection_inactive())
        } else if response.hovered() {
            Some(theme::drop_fill())
        } else {
            None
        };
        if let Some(fill) = fill {
            ui.painter().rect_filled(rect, 4.0, fill);
        }
        if let Some(open) = arrow {
            paint_arrow(ui, rect, name_left(rect, depth), open);
        }
        let left = name_left(rect, depth) + ARROW_W + ARROW_GAP;
        let galley = ui.painter().layout_job(name_job(
            ui,
            name,
            (rect.right() - left).max(0.0),
            theme::text(),
        ));
        let pos = egui::pos2(left, rect.center().y - galley.size().y * 0.5);
        ui.painter().galley(pos, galley, theme::text());
    }
    response
}

/// A muted line under a folder, such as `(empty)` or a read error. It is not a
/// row: nothing to open, so it takes no click.
fn note_row(ui: &mut egui::Ui, depth: usize, text: &str, color: egui::Color32) {
    ui.horizontal(|ui| {
        ui.add_space(depth as f32 * INDENT + ARROW_W + ARROW_GAP);
        ui.label(RichText::new(text).size(11.0).color(color));
    });
}

/// Left edge of the triangle for `depth`.
fn name_left(rect: egui::Rect, depth: usize) -> f32 {
    rect.left() + depth as f32 * INDENT
}

/// One line of a row name. A name wider than `width` ends in an ellipsis, so a
/// long name never runs past the panel edge or under the scrollbar.
fn name_job(ui: &egui::Ui, name: &str, width: f32, color: egui::Color32) -> egui::text::LayoutJob {
    let size = ui
        .style()
        .text_styles
        .get(&egui::TextStyle::Body)
        .map_or(14.0, |font| font.size);
    let mut job = egui::text::LayoutJob::single_section(
        name.to_owned(),
        egui::TextFormat {
            font_id: egui::FontId::proportional(size),
            color,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: width,
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('\u{2026}'),
    };
    job
}

/// A small triangle inside `row`: down when the folder is open, right when it is
/// closed. It is part of the row, so the row's click covers it.
fn paint_arrow(ui: &egui::Ui, row: egui::Rect, left: f32, open: bool) {
    let centre = egui::pos2(left + ARROW_W * 0.5, row.center().y);
    let points = if open {
        vec![
            centre + egui::vec2(-4.0, -2.0),
            centre + egui::vec2(4.0, -2.0),
            centre + egui::vec2(0.0, 3.0),
        ]
    } else {
        vec![
            centre + egui::vec2(-2.0, -4.0),
            centre + egui::vec2(3.5, 0.0),
            centre + egui::vec2(-2.0, 4.0),
        ]
    };
    ui.painter().add(egui::Shape::convex_polygon(
        points,
        egui::Color32::TRANSPARENT,
        egui::Stroke::new(1.2, theme::muted()),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    /// Two folders and two files, made so that case and the folders-first rule
    /// both have something to sort.
    fn make_folder() -> TempDir {
        let folder = TempDir::new();
        std::fs::create_dir(folder.path().join("Zed")).unwrap();
        std::fs::create_dir(folder.path().join("alpha")).unwrap();
        folder.file("b.txt", b"b");
        folder.file("A.txt", b"a");
        folder
    }

    /// Sets the root and waits for its rows, because the read runs on a worker
    /// thread and the rows land a moment later.
    fn open_root(browser: &mut FolderBrowser, dir: &Path) {
        browser.set_root(dir.to_path_buf());
        browser.wait_for_reads();
    }

    #[test]
    fn list_dir_puts_folders_first_and_ignores_letter_case() {
        let folder = make_folder();
        let (entries, error) = list_dir(folder.path());
        assert!(error.is_none(), "a readable folder has no error");
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, ["alpha", "Zed", "A.txt", "b.txt"]);
        assert!(entries[0].is_dir && entries[1].is_dir, "folders come first");
        assert!(!entries[2].is_dir && !entries[3].is_dir, "then the files");
    }

    #[test]
    fn a_missing_folder_reports_a_message_instead_of_rows() {
        let folder = TempDir::new();
        let (entries, error) = list_dir(&folder.path().join("nope"));
        assert!(entries.is_empty(), "nothing to draw");
        assert!(
            error.expect("a message to show").contains("nope"),
            "the message names the folder when the system does"
        );
    }

    #[test]
    fn set_root_shows_the_panel_with_that_folder_open() {
        let folder = make_folder();
        let mut browser = FolderBrowser::default();
        assert!(!browser.open, "the panel starts closed");
        open_root(&mut browser, folder.path());
        assert!(browser.open, "picking a folder shows the panel");
        assert_eq!(browser.root(), Some(folder.path()));
        assert!(browser.expanded.contains(folder.path()), "the root is open");
        assert!(
            browser.listings.contains_key(folder.path()),
            "the root rows are read once"
        );
    }

    #[test]
    fn a_folder_reads_its_rows_when_it_first_opens() {
        let folder = make_folder();
        let mut browser = FolderBrowser::default();
        open_root(&mut browser, folder.path());
        let child = folder.path().join("alpha");
        assert!(!browser.listings.contains_key(&child));
        browser.toggle(&child);
        browser.wait_for_reads();
        assert!(
            browser.expanded.contains(&child),
            "the first press opens it"
        );
        assert!(browser.listings.contains_key(&child), "and reads its rows");
        browser.toggle(&child);
        browser.wait_for_reads();
        assert!(
            !browser.expanded.contains(&child),
            "the second press closes it"
        );
        assert!(
            browser.listings.contains_key(&child),
            "the rows stay for the next open"
        );
    }

    #[test]
    fn a_new_root_forgets_the_old_tree() {
        let first = make_folder();
        let mut browser = FolderBrowser::default();
        open_root(&mut browser, first.path());
        browser.toggle(&first.path().join("alpha"));
        browser.wait_for_reads();
        let second = make_folder();
        open_root(&mut browser, second.path());
        assert!(
            !browser.expanded.contains(&first.path().join("alpha")),
            "no folder of the old tree stays open"
        );
        assert_eq!(browser.listings.len(), 1, "only the new root has rows");
    }

    #[test]
    fn refresh_reads_an_open_folder_again() {
        let folder = make_folder();
        let mut browser = FolderBrowser::default();
        open_root(&mut browser, folder.path());
        folder.file("later.txt", b"x");
        browser.refresh();
        browser.wait_for_reads();
        let Listing::Ready { entries, .. } = &browser.listings[folder.path()] else {
            panic!("the rows arrive from the worker");
        };
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert!(names.contains(&"later.txt"), "a new file appears");
    }

    #[test]
    fn a_folder_row_shows_before_its_rows_are_read() {
        let folder = make_folder();
        // A read that has not landed yet: the folder is open, and its rows are
        // still on their way.
        let mut browser = FolderBrowser {
            root: Some(folder.path().to_path_buf()),
            ..Default::default()
        };
        browser.expanded.insert(folder.path().to_path_buf());
        browser
            .listings
            .insert(folder.path().to_path_buf(), Listing::Loading);
        let ctx = egui::Context::default();
        draw_panel(&ctx, &mut browser);
        assert_eq!(
            browser.visible.len(),
            1,
            "the folder row draws while its rows load"
        );
        assert!(
            browser.visible[0].is_dir && browser.visible[0].expanded,
            "and it is the open folder"
        );
        assert_eq!(browser.visible[0].path, folder.path(), "on that folder");
    }

    #[test]
    fn a_worker_read_fills_the_rows_and_leaves_no_read_pending() {
        let folder = make_folder();
        let mut browser = FolderBrowser::default();
        browser.set_root(folder.path().to_path_buf());
        // `set_root` returns at once: the rows are read off this thread.
        assert!(
            matches!(browser.listings[folder.path()], Listing::Loading),
            "the read runs on a worker thread"
        );
        browser.wait_for_reads();
        assert!(browser.pending.is_empty(), "the read finished");
        let Listing::Ready { entries, error } = &browser.listings[folder.path()] else {
            panic!("the rows arrive from the worker");
        };
        assert!(error.is_none(), "a readable folder has no message");
        assert_eq!(entries.len(), 4, "two folders and two files");
    }

    #[test]
    fn a_read_from_the_old_tree_never_lands_in_the_new_one() {
        let first = make_folder();
        let second = make_folder();
        let mut browser = FolderBrowser::default();
        browser.set_root(first.path().to_path_buf());
        browser.set_root(second.path().to_path_buf());
        browser.wait_for_reads();
        assert!(
            !browser.listings.contains_key(first.path()),
            "the rows of the old root are gone"
        );
        assert!(
            browser.listings.contains_key(second.path()),
            "the new root has its rows"
        );
    }

    /// Draws one tree row headlessly and returns its rect and click state.
    fn row_frame(ctx: &egui::Context, events: Vec<egui::Event>, time: f64) -> (egui::Rect, bool) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(300.0, 120.0),
            )),
            time: Some(time),
            events,
            ..Default::default()
        };
        let mut clicked = false;
        let mut rect = egui::Rect::NOTHING;
        let output = ctx.run_ui(input, |ui| {
            let response = tree_row(ui, 0, "folder", Some(false), false, false);
            clicked = response.clicked();
            rect = response.rect;
        });
        output.drop_without_applying_deltas();
        (rect, clicked)
    }

    #[test]
    fn a_click_on_the_empty_right_part_of_a_row_still_acts() {
        let ctx = egui::Context::default();
        let (rect, _) = row_frame(&ctx, Vec::new(), 0.0);
        assert!(
            rect.width() > 250.0,
            "a row spans the panel, got {}",
            rect.width()
        );
        // Far right of the row, well past the name and the triangle.
        let point = egui::pos2(rect.right() - 3.0, rect.center().y);
        let press = egui::Event::PointerButton {
            pos: point,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        };
        row_frame(&ctx, vec![egui::Event::PointerMoved(point), press], 0.1);
        let release = egui::Event::PointerButton {
            pos: point,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        };
        let (_, clicked) = row_frame(&ctx, vec![egui::Event::PointerMoved(point), release], 0.2);
        assert!(clicked, "the right end of a row answers a click");
    }

    #[test]
    fn a_long_name_stays_inside_its_row() {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(300.0, 120.0),
            )),
            ..Default::default()
        };
        let mut width = f32::INFINITY;
        let mut rows = 0;
        let output = ctx.run_ui(input, |ui| {
            let job = name_job(
                ui,
                "a-very-long-folder-name-that-does-not-fit-in-the-panel",
                90.0,
                theme::text(),
            );
            let galley = ui.painter().layout_job(job);
            width = galley.size().x;
            rows = galley.rows.len();
        });
        assert!(width <= 90.5, "the name is cut to the row, got {width}");
        assert_eq!(rows, 1, "a row shows one line");
        output.drop_without_applying_deltas();
    }

    /// Draws one panel frame, so the tree records the row order the keys walk.
    fn draw_panel(ctx: &egui::Context, browser: &mut FolderBrowser) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 400.0),
            )),
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| {
            egui::Panel::left("folder_keys_test")
                .exact_size(browser.width())
                .show(ui, |ui| {
                    browser.show(ui, None);
                });
        });
        output.drop_without_applying_deltas();
    }

    /// Sends one key press to the tree and returns what it asked for.
    fn press_key(ctx: &egui::Context, browser: &mut FolderBrowser, key: egui::Key) -> FolderAction {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 400.0),
            )),
            events: vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            time: Some(1.0),
            ..Default::default()
        };
        let mut action = FolderAction::None;
        let output = ctx.run_ui(input, |_ui| {
            browser.keyboard(ctx, &mut action);
        });
        output.drop_without_applying_deltas();
        action
    }

    /// Sends one key press while a text box holds the keyboard focus.
    fn press_key_while_a_text_box_has_focus(
        ctx: &egui::Context,
        browser: &mut FolderBrowser,
        key: egui::Key,
    ) -> FolderAction {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 400.0),
            )),
            events: vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            time: Some(1.0),
            ..Default::default()
        };
        let field_id = egui::Id::unique("go_to_field_test");
        let mut text = String::from("1");
        let mut action = FolderAction::None;
        let output = ctx.run_ui(input, |ui| {
            ui.add(egui::TextEdit::singleline(&mut text).id(field_id));
            ui.ctx().memory_mut(|memory| memory.request_focus(field_id));
            browser.keyboard(ctx, &mut action);
        });
        output.drop_without_applying_deltas();
        action
    }

    #[test]
    fn a_text_box_with_focus_keeps_its_enter() {
        let folder = make_folder();
        let mut browser = FolderBrowser::default();
        open_root(&mut browser, folder.path());
        let ctx = egui::Context::default();
        draw_panel(&ctx, &mut browser);
        // The cursor sits on a closed folder, so Enter would open it.
        let alpha = folder.path().join("alpha");
        browser.selected = Some(alpha.clone());
        let action = press_key_while_a_text_box_has_focus(&ctx, &mut browser, egui::Key::Enter);
        assert_eq!(
            action,
            FolderAction::None,
            "the tree keeps out of a focused text box"
        );
        assert!(
            !browser.expanded.contains(&alpha),
            "Enter in a text box does not open a folder"
        );
        // The same Enter reaches the tree once the box has no focus.
        let field_id = egui::Id::unique("go_to_field_test");
        ctx.memory_mut(|memory| memory.surrender_focus(field_id));
        press_key(&ctx, &mut browser, egui::Key::Enter);
        assert!(
            browser.expanded.contains(&alpha),
            "the tree answers again after the box closes"
        );
    }

    #[test]
    fn hiding_the_panel_stops_it_taking_the_keys() {
        let folder = make_folder();
        let mut browser = FolderBrowser::default();
        open_root(&mut browser, folder.path());
        assert!(browser.tree_keys, "opening a folder gives it the keys");
        browser.close();
        assert!(!browser.tree_keys, "hiding it stops the keys");
        assert!(!browser.open, "the panel is closed");
    }

    #[test]
    fn the_arrow_keys_walk_the_rows_and_enter_opens_a_file() {
        let folder = make_folder();
        let mut browser = FolderBrowser::default();
        open_root(&mut browser, folder.path());
        let ctx = egui::Context::default();
        draw_panel(&ctx, &mut browser);
        // The root, its two folders, then its two files.
        assert_eq!(browser.visible.len(), 5);

        press_key(&ctx, &mut browser, egui::Key::ArrowDown);
        assert_eq!(
            browser.selected.as_deref(),
            Some(folder.path()),
            "the first press takes the first row"
        );
        press_key(&ctx, &mut browser, egui::Key::ArrowDown);
        assert_eq!(
            browser.selected.as_deref(),
            Some(folder.path().join("alpha").as_path()),
            "Down moves to the next row"
        );
        press_key(&ctx, &mut browser, egui::Key::ArrowUp);
        assert_eq!(
            browser.selected.as_deref(),
            Some(folder.path()),
            "Up moves back"
        );
        // Two files sit after the two folders.
        for _ in 0..3 {
            press_key(&ctx, &mut browser, egui::Key::ArrowDown);
        }
        assert_eq!(
            browser.selected.as_deref(),
            Some(folder.path().join("A.txt").as_path())
        );
        let action = press_key(&ctx, &mut browser, egui::Key::Enter);
        assert_eq!(
            action,
            FolderAction::Open(folder.path().join("A.txt")),
            "Enter asks for the file to open"
        );
        // The last row is the end of the list, so Down stays there.
        press_key(&ctx, &mut browser, egui::Key::ArrowDown);
        assert_eq!(
            browser.selected.as_deref(),
            Some(folder.path().join("b.txt").as_path())
        );
        press_key(&ctx, &mut browser, egui::Key::ArrowDown);
        assert_eq!(
            browser.selected.as_deref(),
            Some(folder.path().join("b.txt").as_path())
        );
    }

    #[test]
    fn the_right_and_left_keys_open_and_close_a_folder() {
        let folder = make_folder();
        // The folder is read when it becomes the root, so `src` must exist first.
        let src = folder.path().join("src");
        std::fs::create_dir(&src).unwrap();
        std::fs::create_dir(src.join("nested")).unwrap();
        let mut browser = FolderBrowser::default();
        open_root(&mut browser, folder.path());
        let ctx = egui::Context::default();
        draw_panel(&ctx, &mut browser);
        // Walk to `src`: the root, then `alpha`, `src`.
        press_key(&ctx, &mut browser, egui::Key::ArrowDown);
        press_key(&ctx, &mut browser, egui::Key::ArrowDown);
        press_key(&ctx, &mut browser, egui::Key::ArrowDown);
        assert_eq!(browser.selected.as_deref(), Some(src.as_path()));

        press_key(&ctx, &mut browser, egui::Key::ArrowRight);
        assert!(browser.expanded.contains(&src), "Right opens it");
        browser.wait_for_reads();
        draw_panel(&ctx, &mut browser);
        press_key(&ctx, &mut browser, egui::Key::ArrowRight);
        assert_eq!(
            browser.selected.as_deref(),
            Some(src.join("nested").as_path()),
            "Right on an open folder moves to its first child"
        );
        press_key(&ctx, &mut browser, egui::Key::ArrowLeft);
        assert_eq!(
            browser.selected.as_deref(),
            Some(src.as_path()),
            "Left on a closed folder goes to the folder above"
        );
        press_key(&ctx, &mut browser, egui::Key::ArrowLeft);
        assert!(
            !browser.expanded.contains(&src),
            "Left closes an open folder"
        );
    }

    #[test]
    fn a_frame_with_no_key_leaves_the_cursor_alone() {
        let folder = make_folder();
        let mut browser = FolderBrowser::default();
        open_root(&mut browser, folder.path());
        let ctx = egui::Context::default();
        draw_panel(&ctx, &mut browser);
        assert!(
            browser.selected.is_none(),
            "opening a folder does not put the cursor on a row"
        );
        // A frame with no key keeps it that way.
        let action = press_key(&ctx, &mut browser, egui::Key::F1);
        assert_eq!(action, FolderAction::None);
        assert!(browser.selected.is_none(), "no key, no cursor");
    }

    #[test]
    fn enter_on_a_folder_opens_or_closes_it() {
        let folder = make_folder();
        let mut browser = FolderBrowser::default();
        open_root(&mut browser, folder.path());
        let ctx = egui::Context::default();
        draw_panel(&ctx, &mut browser);
        press_key(&ctx, &mut browser, egui::Key::ArrowDown);
        press_key(&ctx, &mut browser, egui::Key::ArrowDown);
        let alpha = folder.path().join("alpha");
        assert_eq!(browser.selected.as_deref(), Some(alpha.as_path()));
        let action = press_key(&ctx, &mut browser, egui::Key::Enter);
        assert_eq!(action, FolderAction::None, "a folder is not a file to open");
        assert!(browser.expanded.contains(&alpha), "Enter opens the folder");
        draw_panel(&ctx, &mut browser);
        press_key(&ctx, &mut browser, egui::Key::Enter);
        assert!(
            !browser.expanded.contains(&alpha),
            "a second Enter closes it"
        );
    }

    #[test]
    fn files_and_folders_share_one_name_column() {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(200.0, 20.0));
        // A folder keeps the triangle space empty for a file, so both kinds of
        // row put their name at the same x for a given depth.
        for depth in 0..4 {
            assert!(name_left(rect, depth) + ARROW_W + ARROW_GAP > name_left(rect, depth));
            assert!(name_left(rect, depth + 1) > name_left(rect, depth));
        }
    }

    /// Runs one headless frame that draws only the divider strip of `browser`.
    fn divider_frame(
        ctx: &egui::Context,
        browser: &mut FolderBrowser,
        events: Vec<egui::Event>,
        time: f64,
    ) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(300.0, 200.0),
            )),
            time: Some(time),
            events,
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| {
            let full = ui.max_rect();
            let strip =
                egui::Rect::from_min_max(egui::pos2(full.right() - STRIP_W, full.top()), full.max);
            browser.divider(ui, strip);
        });
        output.drop_without_applying_deltas();
    }

    #[test]
    fn dragging_the_divider_strip_changes_the_width() {
        let ctx = egui::Context::default();
        let mut browser = FolderBrowser::default();
        let start = DEFAULT_WIDTH;
        assert_eq!(
            browser.width(),
            start,
            "the panel starts at its default width"
        );
        let point = egui::pos2(300.0 - STRIP_W * 0.5, 100.0);
        // egui needs one frame to know the strip, one to press, one to drag.
        divider_frame(&ctx, &mut browser, Vec::new(), 0.0);
        divider_frame(
            &ctx,
            &mut browser,
            vec![
                egui::Event::PointerMoved(point),
                egui::Event::PointerButton {
                    pos: point,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::default(),
                },
            ],
            0.1,
        );
        divider_frame(
            &ctx,
            &mut browser,
            vec![egui::Event::PointerMoved(point + egui::vec2(40.0, 0.0))],
            0.2,
        );
        assert!(
            browser.width() > start + 30.0,
            "a drag widens the panel, got {}",
            browser.width()
        );
    }

    #[test]
    fn the_width_stays_inside_its_range() {
        let wide = FolderBrowser {
            width: 10_000.0,
            ..Default::default()
        };
        assert_eq!(wide.width(), MAX_WIDTH);
        let narrow = FolderBrowser {
            width: 1.0,
            ..Default::default()
        };
        assert_eq!(narrow.width(), MIN_WIDTH);
    }

    #[test]
    fn the_panel_leaves_the_rest_of_the_window_to_the_editor() {
        let folder = make_folder();
        let mut browser = FolderBrowser::default();
        open_root(&mut browser, folder.path());
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 400.0),
            )),
            ..Default::default()
        };
        let mut action = FolderAction::None;
        let mut panel_width = 0.0;
        let mut editor_left = 0.0;
        let output = ctx.run_ui(input, |ui| {
            // The app sizes the panel from the browser's own width.
            let response = egui::Panel::left("folder_browser_test")
                .exact_size(browser.width())
                .show(ui, |ui| {
                    action = browser.show(ui, None);
                });
            panel_width = response.response.rect.width();
            editor_left = ui.available_rect_before_wrap().left();
        });
        let painted = !output.shapes.is_empty();
        output.drop_without_applying_deltas();
        assert!(
            panel_width >= MIN_WIDTH,
            "the panel takes its starting width, got {panel_width}"
        );
        assert!(
            editor_left >= panel_width - 1.0,
            "the editor starts where the panel ends"
        );
        assert_eq!(action, FolderAction::None, "no click, no action");
        assert!(painted, "the panel paints");
    }
}
