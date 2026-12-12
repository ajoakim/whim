//! Hex view: virtualized rows with offset, hex and ASCII columns, an adaptive row width,
//! cell-arithmetic hit testing, selection painting and byte-preserving switch (HEX-01, HEX-03, D-09).

use crate::copy::{CopyKind, hex_text};
use crate::encoding::Encoding;
use crate::scroll;
use crate::selection::Selection;
use crate::source::{SourceError, TextSource, read_clamped};
use crate::text::NON_PRINTABLE;
use crate::theme;
use crate::view::scrollbar::{self, Axis, HBAR_H, VBAR_W};
use crate::view::snap;
use eframe::egui::{self, Align2, FontId, Key, Rect, Sense, Stroke, pos2, vec2};

/// Narrowest row; rows grow in this step so offsets stay 16-byte aligned.
pub const MIN_BYTES_PER_ROW: u64 = 16;
/// Widest row the view grows to on very wide windows.
pub const MAX_BYTES_PER_ROW: usize = 256;
const LEFT_PAD: f32 = 16.0;
const OFFSET_HEX_GAP: f32 = 16.0;
const GROUP_GAP: f32 = 24.0;
const HEX_ASCII_GAP: f32 = 16.0;
const ASCII_LEFT_PAD: f32 = 12.0;
const RIGHT_PAD: f32 = 16.0;

/// The smallest and largest hex text the view accepts. `editor_font_size`
/// reaches this view through `set_font_size`, which keeps it in range.
pub const MIN_HEX_FONT_SIZE: f32 = 8.0;
pub const MAX_HEX_FONT_SIZE: f32 = 40.0;

#[derive(Clone, Copy, Debug)]
pub struct HexColumns {
    pub cell_w: f32,
    /// Height of one row. It follows the font size, like the cell width does.
    pub row_h: f32,
    pub bytes_per_row: usize,
    pub offset_x: f32,
    pub hex_x: f32,
    pub sep_x: f32,
    pub ascii_x: f32,
    pub total_w: f32,
    group_gap: f32,
    ascii_gap: f32,
}

impl HexColumns {
    pub fn compute(origin_x: f32, cell_w: f32, bytes_per_row: usize) -> Self {
        let cell_w = cell_w.max(1.0);
        let bytes_per_row = bytes_per_row.max(8);
        let mut cols = Self {
            cell_w,
            row_h: theme::ROW_HEIGHT,
            bytes_per_row,
            offset_x: origin_x + LEFT_PAD,
            hex_x: origin_x + LEFT_PAD + 16.0 * cell_w + OFFSET_HEX_GAP,
            sep_x: 0.0,
            ascii_x: 0.0,
            total_w: 0.0,
            group_gap: GROUP_GAP,
            ascii_gap: HEX_ASCII_GAP,
        };
        cols.relayout();
        cols
    }

    /// Sets the row height, which the row painter and the offset maths read.
    pub fn set_row_height(&mut self, height: f32) {
        self.row_h = height.max(1.0);
    }

    /// Widens the inter-group and hex/ASCII gaps so the row spans `target_w`.
    /// The dump keeps its columns; only the spacing between them grows.
    pub fn stretch_to(&mut self, target_w: f32) {
        let extra = target_w - self.total_w;
        let gaps = self.groups() as f32;
        if extra <= 0.0 || gaps <= 0.0 {
            return;
        }
        let add = extra / gaps;
        self.group_gap += add;
        self.ascii_gap += add;
        self.relayout();
    }

    fn groups(&self) -> usize {
        self.bytes_per_row.div_ceil(8).max(1)
    }

    /// Each group of 8 bytes: 8 * 2 hex digits + 7 single-cell spaces = 23 cells.
    fn group_w(&self) -> f32 {
        23.0 * self.cell_w
    }

    fn relayout(&mut self) {
        let groups = self.groups();
        let hex_w =
            groups as f32 * self.group_w() + groups.saturating_sub(1) as f32 * self.group_gap;
        self.sep_x = self.hex_x + hex_w + self.ascii_gap;
        self.ascii_x = self.sep_x + 1.0 + ASCII_LEFT_PAD;
        let origin_x = self.offset_x - LEFT_PAD;
        self.total_w =
            (self.ascii_x - origin_x) + self.bytes_per_row as f32 * self.cell_w + RIGHT_PAD;
    }

    /// X start of hex group `group` (8 bytes each).
    pub fn group_x(&self, group: usize) -> f32 {
        self.hex_x + group as f32 * (self.group_w() + self.group_gap)
    }

    /// X start of byte `col` in the hex column.
    pub fn hex_byte_x(&self, col: usize) -> f32 {
        self.group_x(col / 8) + (col % 8) as f32 * 3.0 * self.cell_w
    }

    /// X start of byte `col` in the ASCII column.
    pub fn ascii_byte_x(&self, col: usize) -> f32 {
        self.ascii_x + (col as f32) * self.cell_w
    }

    /// Pure cell-arithmetic hit test: maps `(x, row_idx)` to a byte offset clamped to `row_len`.
    pub fn hit_test_byte(&self, x: f32, row_start: u64, row_len: usize) -> u64 {
        if row_len == 0 {
            return row_start;
        }
        let max_col = row_len - 1;
        let col = if x >= self.ascii_x {
            let c = ((x - self.ascii_x) / self.cell_w).floor() as isize;
            c.clamp(0, max_col as isize) as usize
        } else if x >= self.hex_x {
            let stride = self.group_w() + self.group_gap;
            let rel = x - self.hex_x;
            let group = ((rel / stride).floor() as usize).min(self.groups() - 1);
            let within = rel - group as f32 * stride;
            let c = (within / (3.0 * self.cell_w)).floor() as isize;
            group * 8 + c.clamp(0, 7) as usize
        } else {
            0
        };
        row_start.saturating_add(col.min(max_col) as u64)
    }
}

/// Largest 16-byte-multiple row that still fits `content_w`.
pub fn choose_bytes_per_row(content_w: f32, cell_w: f32) -> usize {
    let step = MIN_BYTES_PER_ROW as usize;
    let mut best = step;
    let mut bpr = step;
    while bpr <= MAX_BYTES_PER_ROW {
        if HexColumns::compute(0.0, cell_w, bpr).total_w <= content_w {
            best = bpr;
        } else {
            break;
        }
        bpr += step;
    }
    best
}

/// Parses clipboard hex text ("DE AD BE EF", "deadbeef", "0xDE,0xAD") into bytes.
/// Returns `None` when the text is not an even run of hex pairs.
pub fn parse_hex_bytes(text: &str) -> Option<Vec<u8>> {
    let mut digits = String::with_capacity(text.len());
    for token in text.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
        let token = token
            .strip_prefix("0x")
            .or_else(|| token.strip_prefix("0X"))
            .unwrap_or(token);
        if token.is_empty() {
            continue;
        }
        if !token.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        digits.push_str(token);
    }
    if digits.is_empty() || !digits.len().is_multiple_of(2) {
        return None;
    }
    (0..digits.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&digits[i..i + 2], 16).ok())
        .collect()
}

pub fn align_row(off: u64, bytes_per_row: u64) -> u64 {
    let bpr = bytes_per_row.max(1);
    off - off % bpr
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HexSubColumn {
    Hex,
    Ascii,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HexEditIntent {
    Overwrite { offset: u64, byte: u8 },
}

pub fn hex_nibble(c: char) -> Option<u8> {
    match c {
        '0'..='9' => Some(c as u8 - b'0'),
        'a'..='f' => Some(c as u8 - b'a' + 10),
        'A'..='F' => Some(c as u8 - b'A' + 10),
        _ => None,
    }
}

pub struct HexView {
    anchor: u64,
    /// Text size of the dump; the row height follows it.
    pub font_size: f32,
    sub_px: f32,
    hscroll_px: f32,
    max_row_w: f32,
    bytes_per_row: usize,
    scroll_epoch: u64,
    focus_requested: bool,
    last_good_anchor: u64,
    last_good_bytes: Vec<u8>,
    /// Bytes covered by the rows the last frame painted whole; 0 before a frame.
    last_visible_bytes: u64,
    pub sub_col: HexSubColumn,
    pub pending_nibble: Option<(u64, u8)>,
    pub keys_blocked: bool,
    pub frozen: bool,
    pub last_error: Option<SourceError>,
    pub pending_edits: Vec<HexEditIntent>,
}

impl Default for HexView {
    fn default() -> Self {
        Self::new()
    }
}

impl HexView {
    pub fn new() -> Self {
        Self {
            anchor: 0,
            font_size: theme::MONO_SIZE,
            sub_px: 0.0,
            hscroll_px: 0.0,
            max_row_w: 0.0,
            bytes_per_row: MIN_BYTES_PER_ROW as usize,
            scroll_epoch: 0,
            focus_requested: false,
            last_good_anchor: 0,
            last_good_bytes: Vec::new(),
            last_visible_bytes: 0,
            sub_col: HexSubColumn::Hex,
            pending_nibble: None,
            keys_blocked: false,
            frozen: false,
            last_error: None,
            pending_edits: Vec::new(),
        }
    }

    /// Sets the text size of the dump, clamped to a readable range.
    pub fn set_font_size(&mut self, size: f32) {
        self.font_size = size.clamp(MIN_HEX_FONT_SIZE, MAX_HEX_FONT_SIZE);
    }

    /// Height of one row at the current text size.
    pub fn row_height(&self) -> f32 {
        theme::ROW_HEIGHT * self.font_size / theme::MONO_SIZE
    }

    /// Asks for keyboard focus again on the next frame. Used by the shell when a
    /// modal hands the keyboard back to the editor.
    pub fn request_focus(&mut self) {
        self.focus_requested = false;
    }

    /// Absolute byte range of the rows painted whole last frame, top row first.
    /// The read covers one extra row below the viewport for smooth scrolling,
    /// so that row is left out. None before the first frame.
    pub fn visible_row_bounds(&self) -> Option<(u64, u64)> {
        if self.last_good_bytes.is_empty() {
            return None;
        }
        let painted = self
            .last_visible_bytes
            .min(self.last_good_bytes.len() as u64);
        Some((
            self.last_good_anchor,
            self.last_good_anchor.saturating_add(painted),
        ))
    }

    pub fn reset(&mut self) {
        self.anchor = 0;
        self.sub_px = 0.0;
        self.hscroll_px = 0.0;
        self.max_row_w = 0.0;
        self.bytes_per_row = MIN_BYTES_PER_ROW as usize;
        self.focus_requested = false;
        self.last_good_anchor = 0;
        self.last_good_bytes.clear();
        self.last_visible_bytes = 0;
        self.sub_col = HexSubColumn::Hex;
        self.pending_nibble = None;
        self.last_error = None;
        self.pending_edits.clear();
    }

    /// Processes one typed character in hex or ASCII sub-column (HEX-02, D-09).
    /// Returns `Some(HexEditIntent)` when a full byte overwrite is ready.
    pub fn apply_typed_char(&mut self, c: char, caret: u64, len: u64) -> Option<HexEditIntent> {
        if caret >= len {
            return None;
        }
        match self.sub_col {
            HexSubColumn::Hex => {
                let nib = hex_nibble(c)?;
                match self.pending_nibble {
                    Some((off, hi)) if off == caret => {
                        self.pending_nibble = None;
                        Some(HexEditIntent::Overwrite {
                            offset: caret,
                            byte: (hi << 4) | nib,
                        })
                    }
                    _ => {
                        self.pending_nibble = Some((caret, nib));
                        None
                    }
                }
            }
            HexSubColumn::Ascii => {
                self.pending_nibble = None;
                if c.is_ascii() && (0x20..=0x7E).contains(&(c as u8)) {
                    Some(HexEditIntent::Overwrite {
                        offset: caret,
                        byte: c as u8,
                    })
                } else {
                    None
                }
            }
        }
    }

    pub fn cancel_pending_nibble(&mut self) -> bool {
        self.pending_nibble.take().is_some()
    }

    pub fn top(&self) -> u64 {
        self.anchor
    }

    /// Byte range of the rows the last frame painted; None before a frame.
    pub fn visible_bounds(&self) -> Option<(u64, u64)> {
        (self.last_visible_bytes > 0).then(|| {
            (
                self.anchor,
                self.anchor.saturating_add(self.last_visible_bytes),
            )
        })
    }

    /// Position-preserving switch from text view -> hex view (D-09).
    pub fn set_top_from_text(&mut self, text_top: u64) {
        self.anchor = align_row(text_top, self.bytes_per_row as u64);
        self.sub_px = 0.0;
    }

    /// Byte position to pass back when switching hex view -> text view (D-09).
    pub fn top_to_text(&self) -> u64 {
        self.anchor
    }

    /// Snapped text segment start corresponding to this hex view's anchor (D-09).
    pub fn top_to_text_segment(&self, src: &dyn TextSource) -> Result<u64, SourceError> {
        let len = src.len();
        if len == 0 {
            return Ok(0);
        }
        // The hex view shows raw bytes, so one-byte terminators are the right rule.
        scroll::segment_start(src, self.anchor.min(len - 1), Encoding::Utf8)
    }

    /// Jumps to `off` aligned down to the current row boundary; returns the snapped offset.
    pub fn jump_to(&mut self, off: u64) -> u64 {
        self.anchor = align_row(off, self.bytes_per_row as u64);
        self.sub_px = 0.0;
        self.anchor
    }

    pub fn scroll_epoch(&self) -> u64 {
        self.scroll_epoch
    }

    /// Helper exposing the copy kind for callers wiring Ctrl+C.
    pub fn copy_kind() -> CopyKind {
        CopyKind::Hex
    }

    fn bump_scroll(&mut self) {
        self.scroll_epoch = self.scroll_epoch.wrapping_add(1);
    }

    fn clamp_anchor(&mut self, len: u64) {
        if len == 0 {
            self.anchor = 0;
        } else {
            let max_row = align_row(len - 1, self.bytes_per_row as u64);
            self.anchor = align_row(self.anchor, self.bytes_per_row as u64).min(max_row);
        }
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        source: &dyn TextSource,
        sel: &mut Selection,
    ) -> egui::Response {
        self.show_with_modified(ui, source, sel, None)
    }

    /// Shows the hex view with an optional modified-byte mask provider (`modified_fn(start, count)`)
    /// so bytes overwritten in the `PieceTable` render in `ACCENT` (D-12).
    pub fn show_with_modified(
        &mut self,
        ui: &mut egui::Ui,
        source: &dyn TextSource,
        sel: &mut Selection,
        modified_fn: Option<&dyn Fn(u64, usize) -> Vec<bool>>,
    ) -> egui::Response {
        self.last_error = None;
        self.pending_edits.clear();
        let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, theme::dominant());

        let len = source.len();
        if len == 0 && !self.frozen {
            self.anchor = 0;
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "This file is empty.",
                FontId::proportional(self.font_size),
                theme::muted(),
            );
            return response;
        }

        let ppp = ui.pixels_per_point();
        let row_h = self.row_height();
        let font = FontId::monospace(self.font_size);
        let cell_w = ui.fonts_mut(|f| f.glyph_width(&font, '0')).max(1.0);
        // Adaptive row width: grow in 16-byte steps while the dump fits, then
        // spread the leftover width into the gaps so the row spans the window.
        let avail_w = (rect.width() - VBAR_W).max(16.0);
        let bpr = choose_bytes_per_row(avail_w, cell_w);
        if bpr != self.bytes_per_row {
            self.bytes_per_row = bpr;
            self.anchor = align_row(self.anchor, bpr as u64);
            self.hscroll_px = 0.0;
            self.bump_scroll();
        }
        let natural = HexColumns::compute(rect.left(), cell_w, bpr);
        let show_hbar = natural.total_w > avail_w;
        if show_hbar {
            self.max_row_w = natural.total_w;
        }
        let vbar_bottom = if show_hbar {
            rect.bottom() - HBAR_H
        } else {
            rect.bottom()
        };
        let vtrack = Rect::from_min_max(
            pos2(rect.right() - VBAR_W, rect.top()),
            pos2(rect.right(), vbar_bottom),
        );
        let content_rect = Rect::from_min_max(rect.min, pos2(vtrack.left(), vbar_bottom));
        let content_w = content_rect.width().max(16.0);
        // Count only rows that fit whole: Ctrl+End reserves `visible_rows - 1`
        // rows, so a counted-but-clipped row would leave the last row half
        // below the fold.
        let visible_rows = ((content_rect.height().max(0.0) / row_h).floor() as usize).max(1);

        if self.frozen {
            let mut dim_painter = ui.painter_at(content_rect);
            dim_painter.set_opacity(0.4);
            let mut cols = HexColumns::compute(content_rect.left() - self.hscroll_px, cell_w, bpr);
            if !show_hbar {
                cols.stretch_to(content_w);
            }
            cols.set_row_height(row_h);
            paint_hex_rows(
                &dim_painter,
                content_rect,
                &cols,
                self.last_good_anchor,
                &self.last_good_bytes,
                &[],
                None,
                sel,
                false,
                ppp,
                &font,
            );
            return response;
        }

        self.clamp_anchor(len);

        if response.clicked() || !self.focus_requested {
            response.request_focus();
            self.focus_requested = true;
        }
        let focused = response.has_focus();

        // Wheel scroll.
        if response.hovered()
            || focused
            || ui.input(|i| i.pointer.hover_pos().is_some_and(|p| rect.contains(p)))
        {
            let (dx, dy, shift) = ui.input(|i| {
                (
                    i.smooth_scroll_delta.x,
                    i.smooth_scroll_delta.y,
                    i.modifiers.shift,
                )
            });
            let horiz = if dx != 0.0 {
                -dx
            } else if shift && dy != 0.0 {
                -dy
            } else {
                0.0
            };
            if horiz != 0.0 {
                let max_h = (self.max_row_w - content_w).max(0.0);
                self.hscroll_px = (self.hscroll_px + horiz).clamp(0.0, max_h);
            }
            if !shift && dy != 0.0 {
                self.sub_px += dy;
                let whole = (self.sub_px / row_h).trunc();
                if whole != 0.0 {
                    self.sub_px -= whole * row_h;
                    self.step_rows(-(whole as i64), len);
                }
            }
        }

        // Keyboard navigation, selection & hex/ASCII byte overwrite (HEX-02, D-09).
        if focused && !self.keys_blocked && !ui.ctx().any_popup_open() {
            let page = (visible_rows as i64 - 1).max(1);
            let mut typed_chars: Vec<char> = Vec::new();
            let mut toggle_col = false;
            let mut cancel_nib = false;
            ui.input(|i| {
                let cmd = i.modifiers.command;
                let shift = i.modifiers.shift;
                if cmd && i.key_pressed(Key::A) {
                    *sel = Selection::select_all(len);
                    return;
                }
                if i.key_pressed(Key::Tab) {
                    toggle_col = true;
                }
                if i.key_pressed(Key::Escape) {
                    cancel_nib = true;
                }
                for ev in &i.events {
                    if let egui::Event::Text(s) = ev {
                        typed_chars.extend(s.chars());
                    }
                }
                if i.key_pressed(Key::ArrowDown) {
                    self.pending_nibble = None;
                    self.step_rows(1, len);
                }
                if i.key_pressed(Key::ArrowUp) {
                    self.pending_nibble = None;
                    self.step_rows(-1, len);
                }
                if i.key_pressed(Key::PageDown) {
                    self.pending_nibble = None;
                    self.step_rows(page, len);
                }
                if i.key_pressed(Key::PageUp) {
                    self.pending_nibble = None;
                    self.step_rows(-page, len);
                }
                if cmd && i.key_pressed(Key::Home) {
                    self.pending_nibble = None;
                    self.anchor = 0;
                    self.sub_px = 0.0;
                    self.bump_scroll();
                    if shift {
                        sel.extend_to(0);
                    } else {
                        *sel = Selection::caret(0);
                    }
                }
                if cmd && i.key_pressed(Key::End) {
                    self.pending_nibble = None;
                    let last_row = align_row(len - 1, bpr as u64);
                    let back = (visible_rows.saturating_sub(1) as u64).saturating_mul(bpr as u64);
                    self.anchor = last_row.saturating_sub(back);
                    self.sub_px = 0.0;
                    self.bump_scroll();
                    if shift {
                        sel.extend_to(len);
                    } else {
                        *sel = Selection::caret(len);
                    }
                }
                if i.key_pressed(Key::ArrowRight) {
                    self.pending_nibble = None;
                    let next = sel.head.saturating_add(1).min(len);
                    if shift {
                        sel.extend_to(next);
                    } else {
                        *sel = Selection::caret(next);
                    }
                }
                if i.key_pressed(Key::ArrowLeft) {
                    self.pending_nibble = None;
                    let prev = sel.head.saturating_sub(1);
                    if shift {
                        sel.extend_to(prev);
                    } else {
                        *sel = Selection::caret(prev);
                    }
                }
            });
            if toggle_col {
                self.pending_nibble = None;
                self.sub_col = match self.sub_col {
                    HexSubColumn::Hex => HexSubColumn::Ascii,
                    HexSubColumn::Ascii => HexSubColumn::Hex,
                };
            }
            if cancel_nib {
                self.pending_nibble = None;
            }
            let mut caret = sel.head.min(len);
            for ch in typed_chars {
                if let Some(edit) = self.apply_typed_char(ch, caret, len) {
                    self.pending_edits.push(edit);
                    caret = caret.saturating_add(1).min(len);
                }
            }
        }

        // Read visible bytes (16 * (visible_rows + 1)).
        let want_bytes = (visible_rows + 1).saturating_mul(bpr);
        match read_clamped(source, self.anchor, want_bytes) {
            Ok(bytes) => {
                self.last_good_anchor = self.anchor;
                self.last_good_bytes = bytes;
            }
            Err(e) => {
                self.last_error = Some(e);
            }
        }

        if !show_hbar {
            self.hscroll_px = 0.0;
        }
        let mut cols = HexColumns::compute(content_rect.left() - self.hscroll_px, cell_w, bpr);
        if !show_hbar {
            cols.stretch_to(content_w);
        }
        cols.set_row_height(row_h);

        // Pointer selection (single click, drag, Shift+click, double-click = 1 byte, triple-click = one row).
        if let Some(pos) = response.interact_pointer_pos()
            && content_rect.contains(pos)
        {
            let row_idx = ((pos.y - content_rect.top()).max(0.0) / row_h).floor() as u64;
            let row_start = self
                .last_good_anchor
                .saturating_add(row_idx.saturating_mul(bpr as u64));
            if row_start < len {
                let row_len = (len - row_start).min(bpr as u64) as usize;
                let byte_off = cols.hit_test_byte(pos.x, row_start, row_len);
                let shift = ui.input(|i| i.modifiers.shift);
                if response.triple_clicked() {
                    sel.anchor = row_start;
                    sel.head = row_start.saturating_add(row_len as u64);
                } else if response.double_clicked() {
                    sel.anchor = byte_off;
                    sel.head = byte_off.saturating_add(1).min(len);
                } else if response.drag_started() || response.clicked() {
                    self.pending_nibble = None;
                    self.sub_col = if pos.x >= cols.ascii_x {
                        HexSubColumn::Ascii
                    } else {
                        HexSubColumn::Hex
                    };
                    if shift {
                        sel.extend_to(byte_off.saturating_add(1).min(len));
                    } else {
                        *sel = Selection::caret(byte_off);
                    }
                } else if response.dragged() {
                    let end = if byte_off >= sel.anchor {
                        byte_off.saturating_add(1).min(len)
                    } else {
                        byte_off
                    };
                    sel.extend_to(end);
                }
            }
        }

        // Paint rows with optional modified-byte ACCENT highlighting (D-12).
        let modified = modified_fn
            .map(|f| f(self.last_good_anchor, self.last_good_bytes.len()))
            .unwrap_or_default();
        let content_painter = ui.painter_at(content_rect);
        let painted_rows = paint_hex_rows(
            &content_painter,
            content_rect,
            &cols,
            self.last_good_anchor,
            &self.last_good_bytes,
            &modified,
            self.pending_nibble,
            sel,
            focused,
            ppp,
            &font,
        );

        // Vertical scrollbar (exact proportional, f64).
        let visible_bytes = (painted_rows as u64).saturating_mul(bpr as u64);
        self.last_visible_bytes = visible_bytes;
        let vis_frac = (visible_bytes as f64 / len as f64).clamp(0.0, 1.0);
        let start_frac = scrollbar::travel_frac(self.anchor as f64 / len as f64, vis_frac);
        if let Some(new_frac) = scrollbar::scrollbar(
            ui,
            vtrack,
            response.id.with("hex_vsb"),
            Axis::Vertical,
            start_frac,
            vis_frac,
            &[],
            true,
        ) {
            let max_row = align_row(len - 1, bpr as u64);
            let target = align_row(
                scrollbar::target_offset(new_frac, vis_frac, max_row),
                bpr as u64,
            )
            .min(max_row);
            if target != self.anchor {
                self.anchor = target;
                self.sub_px = 0.0;
                self.bump_scroll();
            }
        }

        // Horizontal scrollbar if narrower than total columns.
        if show_hbar {
            let htrack = Rect::from_min_max(
                pos2(rect.left(), vbar_bottom),
                pos2(vtrack.left(), rect.bottom()),
            );
            let max_h = (self.max_row_w - content_w).max(1.0);
            let h_start = f64::from(self.hscroll_px / max_h);
            let h_vis = f64::from((content_w / self.max_row_w).min(1.0));
            if let Some(new_h) = scrollbar::scrollbar(
                ui,
                htrack,
                response.id.with("hex_hsb"),
                Axis::Horizontal,
                h_start,
                h_vis,
                &[],
                false,
            ) {
                self.hscroll_px = (new_h as f32 * max_h).clamp(0.0, max_h);
            }
        }

        response
    }

    fn step_rows(&mut self, delta: i64, len: u64) {
        if len == 0 || delta == 0 {
            return;
        }
        let bpr = self.bytes_per_row as u64;
        let max_row = align_row(len - 1, bpr);
        let next = if delta > 0 {
            self.anchor
                .saturating_add((delta as u64).saturating_mul(bpr))
                .min(max_row)
        } else {
            self.anchor
                .saturating_sub(delta.unsigned_abs().saturating_mul(bpr))
        };
        let aligned = align_row(next, bpr);
        if aligned != self.anchor {
            self.anchor = aligned;
            self.bump_scroll();
        }
    }
}

/// Hex ASCII gutter cell: printable bytes as themselves, the rest as the dot.
fn ascii_cell(b: u8) -> (char, bool) {
    if (0x20..=0x7E).contains(&b) {
        (b as char, false)
    } else {
        (NON_PRINTABLE, true)
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_hex_rows(
    painter: &egui::Painter,
    content_rect: Rect,
    cols: &HexColumns,
    base_anchor: u64,
    bytes: &[u8],
    modified: &[bool],
    pending_nibble: Option<(u64, u8)>,
    sel: &Selection,
    focused: bool,
    ppp: f32,
    font: &FontId,
) -> usize {
    // Vertical separator before ASCII column.
    let sep_x = snap::snap(cols.sep_x + 0.5, ppp);
    painter.line_segment(
        [
            pos2(sep_x, content_rect.top()),
            pos2(sep_x, content_rect.bottom()),
        ],
        Stroke::new(1.0, theme::separator()),
    );

    let sel_range = sel.range();
    let sel_fill = if focused {
        theme::selection()
    } else {
        theme::selection_inactive()
    };
    let half_gap = cols.cell_w * 0.5;
    let hex_digits = b"0123456789ABCDEF";
    // Reused for every group so painting a row allocates nothing per group.
    let mut group_buf = String::with_capacity(23);

    let mut painted_rows = 0usize;
    for (row_i, chunk) in bytes.chunks(cols.bytes_per_row).enumerate() {
        let y = snap::row_y(content_rect.top(), row_i, cols.row_h, ppp);
        if y >= content_rect.bottom() {
            break;
        }
        if y + cols.row_h <= content_rect.bottom() + 0.5 {
            painted_rows += 1;
        }
        let row_start =
            base_anchor.saturating_add((row_i as u64).saturating_mul(cols.bytes_per_row as u64));
        let row_end = row_start.saturating_add(chunk.len() as u64);
        let row_base_idx = row_i * cols.bytes_per_row;

        // Paint selection highlights in both hex and ASCII columns before text.
        if !sel_range.is_empty() && sel_range.start < row_end && sel_range.end > row_start {
            let lo = (sel_range.start.max(row_start) - row_start) as usize;
            let hi = (sel_range.end.min(row_end) - row_start) as usize;
            for col in lo..hi {
                let hx = cols.hex_byte_x(col);
                let hrect = Rect::from_min_size(
                    pos2(hx - half_gap * 0.5, y),
                    vec2(2.0 * cols.cell_w + half_gap, cols.row_h),
                );
                painter.rect_filled(hrect, 0.0, sel_fill);

                let ax = cols.ascii_byte_x(col);
                let arect = Rect::from_min_size(pos2(ax, y), vec2(cols.cell_w, cols.row_h));
                painter.rect_filled(arect, 0.0, sel_fill);
            }
        } else if focused && sel.is_empty() && sel.head >= row_start && sel.head < row_end {
            // Static caret box on the active byte.
            let col = (sel.head - row_start) as usize;
            let hx = cols.hex_byte_x(col);
            let hrect = Rect::from_min_size(pos2(hx, y), vec2(2.0 * cols.cell_w, cols.row_h));
            painter.rect_stroke(
                hrect,
                0.0,
                Stroke::new(1.0, theme::accent()),
                egui::StrokeKind::Inside,
            );
        }

        let off_s = format!("{row_start:016X}");
        let cy = y + cols.row_h * 0.5;
        painter.text(
            pos2(snap::snap(cols.offset_x, ppp), cy),
            Align2::LEFT_CENTER,
            off_s,
            font.clone(),
            theme::muted(),
        );

        let any_row_mod = modified
            .get(row_base_idx..row_base_idx + chunk.len())
            .is_some_and(|m| m.iter().any(|&v| v));
        let has_pending = pending_nibble.is_some_and(|(po, _)| po >= row_start && po < row_end);

        if !any_row_mod && !has_pending {
            for (group, bytes8) in chunk.chunks(8).enumerate() {
                group_buf.clear();
                hex_text(bytes8, false, &mut group_buf);
                painter.text(
                    pos2(snap::snap(cols.group_x(group), ppp), cy),
                    Align2::LEFT_CENTER,
                    group_buf.as_str(),
                    font.clone(),
                    theme::text(),
                );
            }
        } else {
            for (col, &b) in chunk.iter().enumerate() {
                let abs_off = row_start + col as u64;
                let is_mod = modified.get(row_base_idx + col).copied().unwrap_or(false);
                let (label, color) = match pending_nibble {
                    Some((po, hi)) if po == abs_off => {
                        let s = format!("{}·", hex_digits[hi as usize] as char);
                        (s, theme::accent())
                    }
                    _ => {
                        let s = format!("{b:02X}");
                        (
                            s,
                            if is_mod {
                                theme::accent()
                            } else {
                                theme::text()
                            },
                        )
                    }
                };
                let hx = snap::snap(cols.hex_byte_x(col), ppp);
                painter.text(
                    pos2(hx, cy),
                    Align2::LEFT_CENTER,
                    label,
                    font.clone(),
                    color,
                );
                if matches!(pending_nibble, Some((po, _)) if po == abs_off) {
                    let uy = y + cols.row_h - 2.0;
                    painter.line_segment(
                        [pos2(hx, uy), pos2(hx + 2.0 * cols.cell_w, uy)],
                        Stroke::new(1.5, theme::accent()),
                    );
                }
            }
        }

        for (i, &b) in chunk.iter().enumerate() {
            let is_mod = modified.get(row_base_idx + i).copied().unwrap_or(false);
            let (ch, is_dim) = ascii_cell(b);
            let color = if is_mod {
                theme::accent()
            } else if is_dim {
                theme::muted_dim()
            } else {
                theme::text()
            };
            painter.text(
                pos2(snap::snap(cols.ascii_byte_x(i), ppp), cy),
                Align2::LEFT_CENTER,
                ch.to_string(),
                font.clone(),
                color,
            );
        }
    }
    painted_rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::MemSource;

    #[test]
    fn the_row_height_follows_the_font_size() {
        let mut view = HexView::new();
        let base = view.row_height();
        assert_eq!(view.font_size, theme::MONO_SIZE);
        view.set_font_size(theme::MONO_SIZE * 2.0);
        assert!((view.row_height() - base * 2.0).abs() < 0.01);
        // A silly size is clamped, so the dump stays readable.
        view.set_font_size(1_000.0);
        assert_eq!(view.font_size, MAX_HEX_FONT_SIZE);
        view.set_font_size(1.0);
        assert_eq!(view.font_size, MIN_HEX_FONT_SIZE);
        // The layout carries the height to the painter.
        let mut cols = HexColumns::compute(0.0, 8.0, 16);
        cols.set_row_height(view.row_height());
        assert!((cols.row_h - base * MIN_HEX_FONT_SIZE / theme::MONO_SIZE).abs() < 0.01);
    }

    #[test]
    fn hex_row_formatting() {
        let bytes: Vec<u8> = (0x18..0x28).collect();
        let mut g0 = String::new();
        hex_text(&bytes[..8], false, &mut g0);
        let mut g1 = String::new();
        hex_text(&bytes[8..], false, &mut g1);
        assert_eq!(g0, "18 19 1A 1B 1C 1D 1E 1F");
        assert_eq!(g1, "20 21 22 23 24 25 26 27");
        // The ASCII gutter shows printable bytes and dots the rest.
        assert_eq!(ascii_cell(0x18), (NON_PRINTABLE, true));
        assert_eq!(ascii_cell(b' '), (' ', false));
        assert_eq!(ascii_cell(b'\''), ('\'', false));
    }

    #[test]
    fn jump_to_and_switch_preserve_alignment() {
        let mut hv = HexView::new();
        assert_eq!(hv.jump_to(0x37), 0x30);
        assert_eq!(hv.top() % 16, 0);

        hv.set_top_from_text(0x49);
        assert_eq!(hv.top(), 0x40);
        assert_eq!(hv.top_to_text(), 0x40);

        let src = MemSource::new(b"hello\nworld\n0123456789abcdef\nmore".to_vec());
        hv.set_top_from_text(14);
        assert_eq!(hv.top(), 0);
        assert_eq!(hv.top_to_text_segment(&src).unwrap(), 0);

        hv.set_top_from_text(20);
        assert_eq!(hv.top(), 16);
        assert_eq!(hv.top_to_text_segment(&src).unwrap(), 12);
    }

    #[test]
    fn hit_test_cell_arithmetic() {
        let cols = HexColumns::compute(0.0, 8.0, 16);
        // Group 0 byte 3
        let x3 = cols.hex_byte_x(3) + 4.0;
        assert_eq!(cols.hit_test_byte(x3, 0x20, 16), 0x23);
        // Group 1 byte 10
        let x10 = cols.hex_byte_x(10) + 4.0;
        assert_eq!(cols.hit_test_byte(x10, 0x20, 16), 0x2A);
        // ASCII cell 15
        let xa = cols.ascii_byte_x(15) + 2.0;
        assert_eq!(cols.hit_test_byte(xa, 0x20, 16), 0x2F);
        // Clamped on short final row (row_len = 5)
        assert_eq!(cols.hit_test_byte(xa, 0x20, 5), 0x24);
    }

    #[test]
    fn adaptive_rows_fill_the_width() {
        let cell_w = 8.0;
        // Too narrow for more than the minimum row.
        assert_eq!(choose_bytes_per_row(200.0, cell_w), 16);
        let wide = choose_bytes_per_row(1400.0, cell_w);
        assert!(wide >= 16);
        assert!(HexColumns::compute(0.0, cell_w, wide).total_w <= 1400.0);
        // Stretching consumes the leftover width exactly.
        let mut cols = HexColumns::compute(0.0, cell_w, wide);
        cols.stretch_to(1400.0);
        assert!((cols.total_w - 1400.0).abs() < 0.5);
        assert!(cols.ascii_x > cols.group_x(wide / 8 - 1));
        // A wider row spreads into more groups, and hit testing follows them.
        let cols32 = HexColumns::compute(0.0, cell_w, 32);
        let x20 = cols32.hex_byte_x(20) + 2.0;
        assert_eq!(cols32.hit_test_byte(x20, 0, 32), 20);
        assert_eq!(
            cols32.hit_test_byte(cols32.ascii_byte_x(31) + 1.0, 0, 32),
            31
        );
        assert_eq!(align_row(0x37, 32), 0x20);
    }

    #[test]
    fn hex_clipboard_parsing() {
        assert_eq!(
            parse_hex_bytes("DE AD BE EF"),
            Some(vec![0xDE, 0xAD, 0xBE, 0xEF])
        );
        assert_eq!(
            parse_hex_bytes("deadbeef"),
            Some(vec![0xDE, 0xAD, 0xBE, 0xEF])
        );
        assert_eq!(parse_hex_bytes("0xDE, 0xAD"), Some(vec![0xDE, 0xAD]));
        assert_eq!(parse_hex_bytes("DE AD 0"), None);
        assert_eq!(parse_hex_bytes("hello"), None);
        assert_eq!(parse_hex_bytes("   "), None);
    }

    #[test]
    fn scrollbar_proportional_math() {
        let len = 16_000u64;
        let anchor = 8_000u64;
        let vis = 320u64;
        let vis_frac = vis as f64 / len as f64;
        let start = scrollbar::travel_frac(anchor as f64 / len as f64, vis_frac);
        let (t_start, t_len) = scrollbar::thumb(start, vis_frac, 400.0);
        let travel = scrollbar::frac_for_thumb(t_start, t_len, 400.0);
        let back = scrollbar::content_frac(travel, vis_frac);
        assert!((back - 0.5).abs() < 1e-4);
    }

    #[test]
    fn scrollbar_thumb_reaches_bottom_at_end() {
        let len = 16_000u64;
        let vis = 320u64;
        let vis_frac = vis as f64 / len as f64;
        let start = scrollbar::travel_frac((len - vis) as f64 / len as f64, vis_frac);
        let (t_start, t_len) = scrollbar::thumb(start, vis_frac, 400.0);
        assert!(
            (t_start + t_len - 400.0).abs() < 1e-3,
            "end={}",
            t_start + t_len
        );
    }

    #[test]
    fn hex_copy_text_uppercase_pairs() {
        let mut s = String::new();
        hex_text(&[0x4C, 0x9A, 0xFF], false, &mut s);
        assert_eq!(s, "4C 9A FF");
        assert_eq!(HexView::copy_kind(), CopyKind::Hex);
    }

    #[test]
    fn egui_smoke_hex_and_empty() {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(900.0, 600.0))),
            ..Default::default()
        };

        let src = MemSource::new((0..2048).map(|i| (i & 0xFF) as u8).collect());
        let mut hv = HexView::new();
        let mut sel = Selection {
            anchor: 4,
            head: 22,
        };
        for _ in 0..2 {
            let mut full = ctx.run_ui(input.clone(), |ui| {
                let _ = hv.show(ui, &src, &mut sel);
            });
            full.textures_delta.clear();
        }
        assert!(hv.last_error.is_none());
        assert_eq!(hv.top(), 0);

        let empty = MemSource::new(Vec::new());
        let mut hv_e = HexView::new();
        let mut sel_e = Selection::caret(0);
        let mut full = ctx.run_ui(input, |ui| {
            let _ = hv_e.show(ui, &empty, &mut sel_e);
        });
        full.textures_delta.clear();
        assert!(hv_e.last_error.is_none());
    }

    #[test]
    fn visible_rows_counts_only_whole_rows() {
        // 613 px is a whole number of rows plus a remainder. Counting the
        // remainder as a row makes Ctrl+End clip the last row.
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(900.0, 613.0))),
            ..Default::default()
        };
        let src = MemSource::new((0..4096).map(|i| (i & 0xFF) as u8).collect());
        let mut hv = HexView::new();
        let mut sel = Selection::caret(0);
        let mut full = ctx.run_ui(input, |ui| {
            let _ = hv.show(ui, &src, &mut sel);
        });
        full.textures_delta.clear();

        let rows = (613.0 / theme::ROW_HEIGHT).floor() as u64;
        assert_eq!(hv.last_visible_bytes, rows * hv.bytes_per_row as u64);
    }

    #[test]
    fn ctrl_end_puts_the_last_row_in_the_painted_rows() {
        // 613 px holds whole rows plus a remainder. Counting the remainder as
        // a row makes Ctrl+End reserve one row too few, so the last row lands
        // half below the fold.
        let ctx = egui::Context::default();
        let data: Vec<u8> = (0..4096u32).map(|i| (i & 0xFF) as u8).collect();
        let len = data.len() as u64;
        let src = MemSource::new(data);
        let mut hv = HexView::new();
        let mut sel = Selection::caret(0);
        let input = |events: Vec<egui::Event>| egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(900.0, 613.0))),
            events,
            ..Default::default()
        };
        let run = |hv: &mut HexView, sel: &mut Selection, events: Vec<egui::Event>| {
            let mut full = ctx.run_ui(input(events), |ui| {
                let _ = hv.show(ui, &src, sel);
            });
            full.textures_delta.clear();
        };

        // Two frames take focus; then Ctrl+End jumps to the end of the file.
        run(&mut hv, &mut sel, Vec::new());
        run(&mut hv, &mut sel, Vec::new());
        let (_, top_end) = hv.visible_row_bounds().expect("painted rows");
        assert!(top_end < len, "the end starts below the fold: {top_end}");

        // egui takes `command` from `ModifiersChanged`, not from the key event.
        run(
            &mut hv,
            &mut sel,
            vec![
                egui::Event::ModifiersChanged(egui::Modifiers::COMMAND),
                egui::Event::Key {
                    key: Key::End,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::COMMAND,
                },
            ],
        );
        assert_eq!(sel.head, len, "Ctrl+End must move the caret to the end");
        let (_, end) = hv.visible_row_bounds().expect("painted rows");
        assert_eq!(end, len, "the last row must be on screen");
    }

    #[test]
    fn nibble_and_ascii_overwrite_state_machine() {
        let mut hv = HexView::new();
        assert_eq!(hv.sub_col, HexSubColumn::Hex);
        // Non-hex ignored
        assert_eq!(hv.apply_typed_char('z', 4, 16), None);
        assert_eq!(hv.pending_nibble, None);

        // High nibble 'a', then Esc cancels
        assert_eq!(hv.apply_typed_char('a', 4, 16), None);
        assert_eq!(hv.pending_nibble, Some((4, 0x0A)));
        assert!(hv.cancel_pending_nibble());
        assert_eq!(hv.pending_nibble, None);

        // High nibble '4' + low nibble 'C' => 0x4C at offset 4
        assert_eq!(hv.apply_typed_char('4', 4, 16), None);
        assert_eq!(
            hv.apply_typed_char('c', 4, 16),
            Some(HexEditIntent::Overwrite {
                offset: 4,
                byte: 0x4C
            })
        );
        assert_eq!(hv.pending_nibble, None);

        // ASCII sub-column overwrites printable chars and ignores controls
        hv.sub_col = HexSubColumn::Ascii;
        assert_eq!(
            hv.apply_typed_char('Q', 5, 16),
            Some(HexEditIntent::Overwrite {
                offset: 5,
                byte: b'Q'
            })
        );
        assert_eq!(hv.apply_typed_char('\n', 5, 16), None);
        // Past EOF rejected
        assert_eq!(hv.apply_typed_char('A', 16, 16), None);
    }
}
