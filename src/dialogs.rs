//! Dialogs and non-blocking native file picker worker (D-14, D-15, OPEN-09).

pub use crate::copy::CopyTier;
use crate::theme;
use eframe::egui::{self, Align, Align2, Layout, RichText, vec2};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyResult {
    Copy,
    DontCopy,
}

#[derive(Debug)]
pub struct CopyDialog {
    pub tier: CopyTier,
    pub size_text: String,
    pub open: bool,
}

impl Default for CopyDialog {
    fn default() -> Self {
        Self {
            tier: CopyTier::Immediate,
            size_text: String::new(),
            open: false,
        }
    }
}

impl CopyDialog {
    pub fn new(tier: CopyTier, size_text: String) -> Self {
        Self {
            tier,
            size_text,
            open: true,
        }
    }

    pub fn shown(&self) -> bool {
        self.open
    }

    pub fn body_text(&self) -> String {
        match self.tier {
            CopyTier::OverCap => format!(
                "The selection is {}, which is over the 256 MB copy limit. Select a smaller range.",
                self.size_text
            ),
            CopyTier::Confirm | CopyTier::Immediate => {
                format!("The selection is {}.", self.size_text)
            }
        }
    }

    pub fn primary_button_label(&self) -> String {
        match self.tier {
            CopyTier::OverCap => "Close".to_owned(),
            CopyTier::Confirm | CopyTier::Immediate => format!("Copy {}", self.size_text),
        }
    }
}

/// Spawns `rfd::FileDialog::pick_file()` on a background thread so the UI keeps repainting
/// (Pattern 5, D-15).
pub fn open_dialog_worker(
    ctx: egui::Context,
    last_dir: Option<PathBuf>,
) -> Receiver<Option<PathBuf>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut dlg = rfd::FileDialog::new();
        if let Some(dir) = last_dir
            && dir.is_dir()
        {
            dlg = dlg.set_directory(dir);
        }
        let picked = dlg.pick_file();
        if tx.send(picked).is_ok() {
            ctx.request_repaint();
        }
    });
    rx
}

/// Spawns `rfd::FileDialog::pick_folder()` on a background thread for the folder
/// browser (mirrors [`open_dialog_worker`]).
pub fn folder_dialog_worker(
    ctx: egui::Context,
    last_dir: Option<PathBuf>,
) -> Receiver<Option<PathBuf>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut dlg = rfd::FileDialog::new();
        if let Some(dir) = last_dir
            && dir.is_dir()
        {
            dlg = dlg.set_directory(dir);
        }
        let picked = dlg.pick_folder();
        if tx.send(picked).is_ok() {
            ctx.request_repaint();
        }
    });
    rx
}

/// Spawns `rfd::FileDialog::save_file()` on a background thread so the UI keeps
/// repainting (D-06, SAVE-03; mirrors [`open_dialog_worker`]). `default_name`
/// pre-fills the file-name box (e.g. the current doc's file name).
pub fn save_dialog_worker(
    ctx: egui::Context,
    last_dir: Option<PathBuf>,
    default_name: String,
) -> Receiver<Option<PathBuf>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut dlg = rfd::FileDialog::new();
        if let Some(dir) = last_dir
            && dir.is_dir()
        {
            dlg = dlg.set_directory(dir);
        }
        let picked = dlg.set_file_name(default_name).save_file();
        if tx.send(picked).is_ok() {
            ctx.request_repaint();
        }
    });
    rx
}

/// Spawns `rfd::MessageDialog` (Save / Don't Save / Cancel) on a background thread so
/// the UI keeps repainting while the native prompt is up (05-02, OPEN-01).
///
/// Note: rfd 0.17.2 has no `MessageButtons::SAVE_DONT_SAVE_CANCEL` variant, so we request
/// `YesNoCancelCustom("Save", "Don't Save", "Cancel")`. On Windows without the
/// common-controls-v6 feature that degrades to a plain Yes/No/Cancel MessageBox; both
/// shapes map through [`map_close_result`].
pub fn close_dialog_worker(ctx: egui::Context, doc_name: String) -> Receiver<CloseChoice> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let result = rfd::MessageDialog::new()
            .set_title("Unsaved Changes")
            .set_description(format!("Save changes to {doc_name}?"))
            .set_buttons(rfd::MessageButtons::YesNoCancelCustom(
                "Save".to_owned(),
                "Don't Save".to_owned(),
                "Cancel".to_owned(),
            ))
            .show();
        let choice = map_close_result(&result);
        if tx.send(choice).is_ok() {
            ctx.request_repaint();
        }
    });
    rx
}

/// The user's answer to the unsaved-changes close prompt (05-02, OPEN-01).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseChoice {
    /// Save first; the tab closes once the save reaches a terminal Saved outcome.
    Save,
    /// Discard the edits and close.
    DontSave,
    /// Keep the tab open (also the safe fallback on dialog close / Esc).
    Cancel,
}

/// Pure mapping from a native dialog result to a [`CloseChoice`]. Handles both the
/// custom-button shapes (`Custom("Save")` / `Custom("Don't Save")` on GTK/macOS) and
/// the degraded Yes/No/Cancel shapes (Windows MessageBox fallback). Anything not
/// recognised maps to Cancel so a close can never lose work by accident.
fn map_close_result(result: &rfd::MessageDialogResult) -> CloseChoice {
    match result {
        rfd::MessageDialogResult::Yes => CloseChoice::Save,
        rfd::MessageDialogResult::No => CloseChoice::DontSave,
        rfd::MessageDialogResult::Custom(text) if text == "Save" => CloseChoice::Save,
        rfd::MessageDialogResult::Custom(text) if text == "Don't Save" => CloseChoice::DontSave,
        _ => CloseChoice::Cancel,
    }
}

// ---- 05-03: generic confirm worker + save-conflict dialog (SAVE-06) ----

/// A generic native confirmation prompt: title, description and the requested
/// buttons (first button = primary). rfd caps customizable buttons at three, so
/// longer requests degrade: only the first three are clickable and Cancel /
/// dismissal maps to the LAST index (the conventional "Cancel" slot).
#[derive(Clone, Debug)]
pub struct ConfirmRequest {
    pub title: String,
    pub description: String,
    pub buttons: Vec<String>,
}

/// Runs a [`ConfirmRequest`] as a native `rfd::MessageDialog` on a background
/// thread (UI keeps repainting) and delivers the clicked button index (0-based),
/// or `None` when the dialog was dismissed (Esc / window close).
pub fn confirm_dialog_worker(ctx: egui::Context, req: ConfirmRequest) -> Receiver<Option<usize>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let dlg = rfd::MessageDialog::new()
            .set_title(&req.title)
            .set_description(&req.description);
        let buttons = &req.buttons;
        let result = match buttons.len() {
            2 => dlg.set_buttons(rfd::MessageButtons::OkCancel).show(),
            _ => dlg
                .set_buttons(rfd::MessageButtons::YesNoCancelCustom(
                    buttons.first().cloned().unwrap_or_default(),
                    buttons.get(1).cloned().unwrap_or_default(),
                    buttons.get(2).cloned().unwrap_or_default(),
                ))
                .show(),
        };
        let idx = map_confirm_result(buttons, &result);
        if tx.send(idx).is_ok() {
            ctx.request_repaint();
        }
    });
    rx
}

/// Pure mapping from a native dialog result to the clicked [`ConfirmRequest`]
/// button index. `Ok`/`Yes` are the first (primary) button, `No` the second,
/// `Cancel` the last, and `Custom(text)` looks the label up in `buttons`;
/// anything unrecognised is `None` (dismissal).
fn map_confirm_result(buttons: &[String], result: &rfd::MessageDialogResult) -> Option<usize> {
    let last = buttons.len().saturating_sub(1);
    let idx = match result {
        rfd::MessageDialogResult::Ok | rfd::MessageDialogResult::Yes => Some(0),
        rfd::MessageDialogResult::No => Some(1.min(last)),
        rfd::MessageDialogResult::Cancel => Some(last),
        rfd::MessageDialogResult::Custom(text) => buttons.iter().position(|b| b == text),
    };
    idx.filter(|i| *i < buttons.len())
}

/// The user's answer to the save-conflict prompt (SAVE-06): the file changed on
/// disk since the doc was opened and a save would overwrite that change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveConflictChoice {
    /// Rebase onto the external change (keeping the user's edits), then save over it.
    SaveAnyway,
    /// Reload first (confirm-if-dirty); the save is NOT performed.
    ReloadFirst,
    /// Open the Save As dialog for this tab.
    SaveAs,
    /// Keep everything (also the safe fallback on dismissal).
    Cancel,
}

/// The four save-conflict buttons, in display order (first = primary).
pub const SAVE_CONFLICT_BUTTONS: [&str; 4] = ["Save anyway", "Reload first", "Save As", "Cancel"];

/// Spawns the native save-conflict dialog for `path` on a background thread and
/// delivers the [`SaveConflictChoice`]. rfd 0.17.2 has no four-button shape, so
/// the request degrades to `YesNoCancelCustom("Save anyway", "Reload first",
/// "Save As")` with Cancel / dismissal mapping to [`SaveConflictChoice::Cancel`]
/// (same limitation as the 05-02 close prompt; Save As remains reachable via
/// Ctrl+Shift+S).
pub fn save_conflict_dialog_worker(
    ctx: egui::Context,
    path: String,
) -> Receiver<SaveConflictChoice> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let buttons: Vec<String> = SAVE_CONFLICT_BUTTONS
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let result = rfd::MessageDialog::new()
            .set_title("File Changed")
            .set_description(format!(
                "The file changed on disk since it was opened.\n\n{path}"
            ))
            .set_buttons(rfd::MessageButtons::YesNoCancelCustom(
                buttons[0].clone(),
                buttons[1].clone(),
                buttons[2].clone(),
            ))
            .show();
        let choice = map_save_conflict_choice(map_confirm_result(&buttons, &result));
        if tx.send(choice).is_ok() {
            ctx.request_repaint();
        }
    });
    rx
}

/// Pure mapping from a confirm-dialog button index to a [`SaveConflictChoice`];
/// anything unrecognised (including dismissal) is Cancel.
fn map_save_conflict_choice(idx: Option<usize>) -> SaveConflictChoice {
    match idx {
        Some(0) => SaveConflictChoice::SaveAnyway,
        Some(1) => SaveConflictChoice::ReloadFirst,
        Some(2) => SaveConflictChoice::SaveAs,
        _ => SaveConflictChoice::Cancel,
    }
}

/// Renders the modal copy-size confirmation / over-cap dialog. Returns `Some(CopyResult)`
/// when the user clicks a button; Esc is claimed by the app before this renders, so the
/// modal never competes for the key with the view under its scrim.
pub fn confirm_copy_ui(ctx: &egui::Context, dialog: &mut CopyDialog) -> Option<CopyResult> {
    if !dialog.open {
        return None;
    }

    // Dimmed scrim behind modal.
    let screen = ctx.content_rect();
    egui::Area::new(egui::Id::unique("copy_scrim"))
        .order(egui::Order::Middle)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let (r, _) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
            ui.painter().rect_filled(r, 0.0, theme::overlay_scrim());
        });

    let mut result = None;
    let body = dialog.body_text();
    let primary = dialog.primary_button_label();
    let over_cap = dialog.tier == CopyTier::OverCap;

    egui::Window::new("Copy large selection?")
        .collapsible(false)
        .resizable(false)
        .fixed_size(vec2(400.0, 0.0))
        .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            ui.label(RichText::new(body).size(14.0).color(theme::text()));
            ui.add_space(12.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if over_cap {
                    if ui.button(&primary).clicked() {
                        result = Some(CopyResult::DontCopy);
                    }
                } else {
                    if ui.button(&primary).clicked() {
                        result = Some(CopyResult::Copy);
                    }
                    if ui.button("Don't Copy").clicked() {
                        result = Some(CopyResult::DontCopy);
                    }
                }
            });
        });

    if result.is_some() {
        dialog.open = false;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::copy::{COPY_HARD_CAP, COPY_IMMEDIATE_MAX, CopyKind, tier};
    use crate::open::eol_of_sample;
    use crate::source::EolKind;

    #[test]
    fn copy_tier_text() {
        let t_confirm = tier(CopyKind::Text, COPY_IMMEDIATE_MAX + 1);
        assert_eq!(t_confirm, CopyTier::Confirm);
        let dlg = CopyDialog::new(t_confirm, "16.0 MB".into());
        assert!(dlg.shown());
        assert_eq!(dlg.body_text(), "The selection is 16.0 MB.");
        assert_eq!(dlg.primary_button_label(), "Copy 16.0 MB");

        let t_over = tier(CopyKind::Text, COPY_HARD_CAP + 1);
        assert_eq!(t_over, CopyTier::OverCap);
        let dlg2 = CopyDialog::new(t_over, "256.0 MB".into());
        assert!(dlg2.body_text().contains("over the 256 MB copy limit"));
        assert_eq!(dlg2.primary_button_label(), "Close");
    }

    #[test]
    fn eol_detected_with_binary_header() {
        let sample = b"\x00\x01hdr\r\nline2\r\n";
        assert_eq!(eol_of_sample(sample), EolKind::Crlf);
    }

    // ---- 05-02: close-prompt button mapping ----

    #[test]
    fn map_close_result_covers_all_choices() {
        use rfd::MessageDialogResult;
        // Degraded Yes/No/Cancel shapes (Windows MessageBox fallback).
        assert_eq!(
            map_close_result(&MessageDialogResult::Yes),
            CloseChoice::Save
        );
        assert_eq!(
            map_close_result(&MessageDialogResult::No),
            CloseChoice::DontSave
        );
        assert_eq!(
            map_close_result(&MessageDialogResult::Cancel),
            CloseChoice::Cancel
        );
        // Custom-button shapes (GTK/macOS TaskDialog labels).
        assert_eq!(
            map_close_result(&MessageDialogResult::Custom("Save".to_owned())),
            CloseChoice::Save
        );
        assert_eq!(
            map_close_result(&MessageDialogResult::Custom("Don't Save".to_owned())),
            CloseChoice::DontSave
        );
        // Fallbacks: unknown custom text, Ok, and dialog-close all mean Cancel.
        assert_eq!(
            map_close_result(&MessageDialogResult::Custom("Whatever".to_owned())),
            CloseChoice::Cancel
        );
        assert_eq!(
            map_close_result(&MessageDialogResult::Ok),
            CloseChoice::Cancel
        );
    }

    // ---- 05-03: confirm / save-conflict mapping (SAVE-06) ----

    fn btns(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn map_confirm_result_indexes_and_dismissal() {
        use rfd::MessageDialogResult;
        // Two-button OkCancel shape (the reload confirmation).
        let two = btns(&["Reload", "Cancel"]);
        assert_eq!(map_confirm_result(&two, &MessageDialogResult::Ok), Some(0));
        assert_eq!(
            map_confirm_result(&two, &MessageDialogResult::Cancel),
            Some(1)
        );
        // Three-button custom shape.
        let three = btns(&["Save anyway", "Reload first", "Save As"]);
        assert_eq!(
            map_confirm_result(
                &three,
                &MessageDialogResult::Custom("Save anyway".to_owned())
            ),
            Some(0)
        );
        assert_eq!(
            map_confirm_result(
                &three,
                &MessageDialogResult::Custom("Reload first".to_owned())
            ),
            Some(1)
        );
        assert_eq!(
            map_confirm_result(&three, &MessageDialogResult::Custom("Save As".to_owned())),
            Some(2)
        );
        // Degraded Yes/No shapes map onto the first two buttons.
        assert_eq!(
            map_confirm_result(&three, &MessageDialogResult::Yes),
            Some(0)
        );
        assert_eq!(
            map_confirm_result(&three, &MessageDialogResult::No),
            Some(1)
        );
        // Unknown custom labels and unmatchable results are dismissal (None).
        assert_eq!(
            map_confirm_result(&three, &MessageDialogResult::Custom("Nope".to_owned())),
            None
        );
    }

    #[test]
    fn map_save_conflict_choice_covers_all_variants() {
        assert_eq!(
            map_save_conflict_choice(Some(0)),
            SaveConflictChoice::SaveAnyway
        );
        assert_eq!(
            map_save_conflict_choice(Some(1)),
            SaveConflictChoice::ReloadFirst
        );
        assert_eq!(
            map_save_conflict_choice(Some(2)),
            SaveConflictChoice::SaveAs
        );
        assert_eq!(
            map_save_conflict_choice(Some(3)),
            SaveConflictChoice::Cancel
        );
        // Dismissal and out-of-range indices are the safe Cancel.
        assert_eq!(map_save_conflict_choice(None), SaveConflictChoice::Cancel);
        assert_eq!(
            map_save_conflict_choice(Some(9)),
            SaveConflictChoice::Cancel
        );
        // End-to-end: a four-button request maps Cancel -> Cancel and the
        // degraded Windows Cancel result -> Cancel (last index = 3).
        let four = btns(&SAVE_CONFLICT_BUTTONS);
        assert_eq!(
            map_save_conflict_choice(map_confirm_result(&four, &rfd::MessageDialogResult::Cancel)),
            SaveConflictChoice::Cancel
        );
        assert_eq!(
            map_save_conflict_choice(map_confirm_result(
                &four,
                &rfd::MessageDialogResult::Custom("Save As".to_owned())
            )),
            SaveConflictChoice::SaveAs
        );
        assert_eq!(
            map_save_conflict_choice(map_confirm_result(
                &four,
                &rfd::MessageDialogResult::Custom("Save anyway".to_owned())
            )),
            SaveConflictChoice::SaveAnyway
        );
        assert_eq!(
            map_save_conflict_choice(map_confirm_result(
                &four,
                &rfd::MessageDialogResult::Custom("Reload first".to_owned())
            )),
            SaveConflictChoice::ReloadFirst
        );
    }
}
