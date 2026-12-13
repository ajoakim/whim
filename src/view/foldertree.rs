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
/// and the rows read for each of them.
#[derive(Default)]
pub struct FolderBrowser {
    /// The panel is on screen. View > Folder Browser sets this.
    pub open: bool,
    root: Option<PathBuf>,
    expanded: HashSet<PathBuf>,
    listings: HashMap<PathBuf, Listing>,
}

impl FolderBrowser {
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
                egui::ScrollArea::both()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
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
        let clicked = ui
            .horizontal(|ui| {
                ui.add_space(depth as f32 * 12.0);
                paint_arrow(ui, expanded);
                ui.selectable_label(false, RichText::new(display_name(dir)).strong())
                    .clicked()
            })
            .inner;
        if clicked {
            toggles.push(dir.to_path_buf());
        }
        if !expanded || depth >= MAX_DEPTH {
            return;
        }
        let Some(listing) = self.listings.get(dir) else {
            return;
        };
        if let Some(error) = &listing.error {
            ui.horizontal(|ui| {
                ui.add_space((depth as f32 + 1.0) * 12.0);
                ui.label(RichText::new(error).size(11.0).color(theme::destructive()));
            });
        } else if listing.entries.is_empty() {
            ui.horizontal(|ui| {
                ui.add_space((depth as f32 + 1.0) * 12.0);
                ui.label(RichText::new("(empty)").size(11.0).color(theme::muted()));
            });
        }
        for entry in &listing.entries {
            if entry.is_dir {
                self.tree(ui, &entry.path, depth + 1, active, action, toggles);
                continue;
            }
            let selected = active.is_some_and(|path| path == entry.path);
            let clicked = ui
                .horizontal(|ui| {
                    ui.add_space((depth as f32 + 1.0) * 12.0);
                    ui.selectable_label(selected, RichText::new(&entry.name))
                        .clicked()
                })
                .inner;
            if clicked {
                *action = FolderAction::Open(entry.path.clone());
            }
        }
    }
}

/// A small triangle: down when the folder is open, right when it is closed.
fn paint_arrow(ui: &mut egui::Ui, open: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 12.0), egui::Sense::hover());
    let centre = rect.center();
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
            let response = egui::Panel::left("folder_browser_test").show(ui, |ui| {
                action = browser.show(ui, None);
            });
            panel_width = response.response.rect.width();
            editor_left = ui.available_rect_before_wrap().left();
        });
        assert!(
            panel_width >= MIN_WIDTH,
            "the panel takes its starting width, got {panel_width}"
        );
        assert!(
            editor_left >= panel_width - 1.0,
            "the editor starts where the panel ends"
        );
        assert_eq!(action, FolderAction::None, "no click, no action");
        assert!(!output.shapes.is_empty(), "the panel paints");
        output.drop_without_applying_deltas();
    }
}
