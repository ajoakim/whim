//! Folder browser: a panel on the left that lists a folder tree. A click on a
//! file asks the app to open it in a tab, so the editor keeps the rest of the
//! window. The tree reads a folder only when the user first opens it and keeps
//! the rows, so a wide folder costs one read and not one per frame.

use crate::open::display_name;
use crate::theme;
use eframe::egui::{self, RichText};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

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
struct Listing {
    entries: Vec<Entry>,
    error: Option<String>,
}

/// State of the left panel: which folder is the root, which folders are open,
/// the rows read for each of them, and how wide the panel is.
pub struct FolderBrowser {
    /// The panel is on screen. View > Folder Browser sets this.
    pub open: bool,
    /// Width of the panel in points, set by a drag on the divider.
    width: f32,
    root: Option<PathBuf>,
    expanded: HashSet<PathBuf>,
    listings: HashMap<PathBuf, Listing>,
}

impl Default for FolderBrowser {
    fn default() -> Self {
        Self {
            open: false,
            width: DEFAULT_WIDTH,
            root: None,
            expanded: HashSet::new(),
            listings: HashMap::new(),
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

    /// Makes `dir` the root and reads it now. The old tree is dropped, so a new
    /// folder never shows the rows of the one before it.
    pub fn set_root(&mut self, dir: PathBuf) {
        self.listings.clear();
        self.expanded.clear();
        self.load(&dir);
        self.expanded.insert(dir.clone());
        self.root = Some(dir);
        self.open = true;
    }

    /// Reads one folder and keeps its rows. A second read of the same folder
    /// replaces them.
    fn load(&mut self, dir: &Path) {
        let (entries, error) = list_dir(dir);
        self.listings
            .insert(dir.to_path_buf(), Listing { entries, error });
    }

    /// Opens a closed folder (reading its rows) or closes an open one.
    fn toggle(&mut self, dir: &Path) {
        if self.expanded.remove(dir) {
            return;
        }
        self.expanded.insert(dir.to_path_buf());
        if !self.listings.contains_key(dir) {
            self.load(dir);
        }
    }

    /// Reads every open folder again, so files made outside Whim appear.
    fn refresh(&mut self) {
        let open: Vec<PathBuf> = self.expanded.iter().cloned().collect();
        for dir in open {
            self.load(&dir);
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
        let mut action = FolderAction::None;
        let mut toggles: Vec<PathBuf> = Vec::new();
        let mut refresh = false;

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

        match self.root.clone() {
            Some(root) => {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // Rows are full-width and carry their own height, so the
                        // tree does not need a gap between them.
                        ui.spacing_mut().item_spacing.y = 0.0;
                        self.tree(ui, &root, 0, active, &mut action, &mut toggles);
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

        if refresh {
            self.refresh();
        }
        for dir in toggles {
            self.toggle(&dir);
        }
        action
    }

    /// Draws `dir` and, when it is open, the rows under it. Folders recurse;
    /// files are leaves that ask for an open.
    fn tree(
        &self,
        ui: &mut egui::Ui,
        dir: &Path,
        depth: usize,
        active: Option<&Path>,
        action: &mut FolderAction,
        toggles: &mut Vec<PathBuf>,
    ) {
        let expanded = self.expanded.contains(dir);
        if tree_row(ui, depth, &display_name(dir), Some(expanded), false).clicked() {
            toggles.push(dir.to_path_buf());
        }
        if !expanded || depth >= MAX_DEPTH {
            return;
        }
        let Some(listing) = self.listings.get(dir) else {
            return;
        };
        if let Some(error) = &listing.error {
            note_row(ui, depth + 1, error, theme::destructive());
        } else if listing.entries.is_empty() {
            note_row(ui, depth + 1, "(empty)", theme::muted());
        }
        for entry in &listing.entries {
            if entry.is_dir {
                self.tree(ui, &entry.path, depth + 1, active, action, toggles);
                continue;
            }
            let selected = active.is_some_and(|path| path == entry.path);
            if tree_row(ui, depth + 1, &entry.name, None, selected).clicked() {
                *action = FolderAction::Open(entry.path.clone());
            }
        }
    }
}

/// One full-width row of the tree. The whole row answers a click, so a press on
/// the triangle, on the name or on the empty space to its right all act.
/// `arrow` is `Some(open)` for a folder and `None` for a file; a file leaves the
/// triangle space empty, so both kinds share one name column.
fn tree_row(
    ui: &mut egui::Ui,
    depth: usize,
    name: &str,
    arrow: Option<bool>,
    selected: bool,
) -> egui::Response {
    let height = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::click(),
    );
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        if selected {
            ui.painter().rect_filled(rect, 4.0, theme::selection());
        } else if response.hovered() {
            ui.painter()
                .rect_filled(rect, 4.0, theme::selection_inactive());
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
        browser.set_root(folder.path().to_path_buf());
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
        browser.set_root(folder.path().to_path_buf());
        let child = folder.path().join("alpha");
        assert!(!browser.listings.contains_key(&child));
        browser.toggle(&child);
        assert!(
            browser.expanded.contains(&child),
            "the first press opens it"
        );
        assert!(browser.listings.contains_key(&child), "and reads its rows");
        browser.toggle(&child);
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
        browser.set_root(first.path().to_path_buf());
        browser.toggle(&first.path().join("alpha"));
        let second = make_folder();
        browser.set_root(second.path().to_path_buf());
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
        browser.set_root(folder.path().to_path_buf());
        folder.file("later.txt", b"x");
        browser.refresh();
        let names: Vec<&str> = browser.listings[folder.path()]
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert!(names.contains(&"later.txt"), "a new file appears");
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
            let response = tree_row(ui, 0, "folder", Some(false), false);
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
        browser.set_root(folder.path().to_path_buf());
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
