//! Virtualized real-line text view (CORE-03, CORE-06, EDIT-05, EDIT-06, UI-05).
//!
//! Lays out only segments overlapping the visible viewport (+1), supports soft wrap and
//! horizontal scroll (D-05, D-20), right-aligned exact/estimated line-number gutter (D-06),
//! lazy system font fallback (D-07), frozen dimmed rendering on read errors (D-01), and
//! Phase 1's IME composition probe. Selection/caret interaction is extended in plan 02-09.

use crate::encoding::Encoding;
use crate::fonts::FontFallback;
use crate::highlight::{self, SegmentView};
use crate::ime::ImeProbe;
use crate::lineindex::{Exactness, LineIndex};
use crate::scroll::{self, Segment};
use crate::search::SearchMatch;
use crate::selection::{self, Selection};
use crate::source::{SourceError, TextSource, read_clamped};
#[cfg(feature = "syntax")]
use crate::syntax::{self, Highlighter};
use crate::text::{self, Decoded, decode_segment_with};
use crate::theme;
use crate::view::scrollbar::{self, Axis, HBAR_H, VBAR_W};
use crate::view::snap;
use crate::view::stamp;
use eframe::egui::text::{LayoutJob, TextFormat, TextWrapping};
use eframe::egui::{self, Align2, FontId, Galley, Key, Rect, RichText, Sense, Stroke, pos2, vec2};
use std::collections::HashMap;
use std::sync::Arc;

const MAX_CACHE_ENTRIES: usize = 128;
const GUTTER_LEFT_PAD: f32 = 16.0;
const GUTTER_RIGHT_PAD: f32 = 8.0;
const TEXT_LEFT_PAD_WITH_GUTTER: f32 = 8.0;
const TEXT_LEFT_PAD_NO_GUTTER: f32 = 16.0;

// ---------------------------------------------------------------------------
// Pure row model (egui-free, unit-tested independently)
// ---------------------------------------------------------------------------

/// One visual row inside a decoded segment: display-char range `[first_char, first_char + chars)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RowSpan {
    pub first_char: usize,
    pub chars: usize,
}

pub(crate) trait RowLayouter {
    /// Returns at least one `RowSpan` (an empty segment yields one empty row).
    fn rows(&mut self, seg: &Segment, decoded: &Decoded) -> Vec<RowSpan>;
}

#[cfg(test)]
pub(crate) struct MonoLayouter {
    pub wrap_at: Option<usize>,
}

#[cfg(test)]
impl RowLayouter for MonoLayouter {
    fn rows(&mut self, _seg: &Segment, decoded: &Decoded) -> Vec<RowSpan> {
        let n = decoded.char_count();
        let Some(w) = self.wrap_at else {
            return vec![RowSpan {
                first_char: 0,
                chars: n,
            }];
        };
        let w = w.max(1);
        if n == 0 {
            return vec![RowSpan {
                first_char: 0,
                chars: 0,
            }];
        }
        let mut out = Vec::with_capacity(n.div_ceil(w));
        let mut i = 0;
        while i < n {
            let take = (n - i).min(w);
            out.push(RowSpan {
                first_char: i,
                chars: take,
            });
            i += take;
        }
        out
    }
}

pub(crate) fn decode_seg_from_source(
    src: &dyn TextSource,
    seg: &Segment,
    enc: Encoding,
) -> Result<Decoded, SourceError> {
    let seg_len =
        usize::try_from(seg.end.saturating_sub(seg.start)).map_err(|_| SourceError::Changed)?;
    let bytes = read_clamped(src, seg.start, seg_len)?;
    let next_is_newline = if !seg.newline_end && seg.end < src.len() {
        let mut next = [0u8; 1];
        src.read_range(seg.end, &mut next)?;
        next[0] == b'\n'
    } else {
        false
    };
    Ok(decode_segment_with(&bytes, next_is_newline, enc))
}

fn row_byte(seg: &Segment, decoded: &Decoded, row: RowSpan) -> u64 {
    seg.start
        .saturating_add(u64::from(decoded.byte_for_char(row.first_char)))
}

fn row_index_for_byte(seg: &Segment, decoded: &Decoded, rows: &[RowSpan], off: u64) -> usize {
    let mut best = 0usize;
    for (i, &r) in rows.iter().enumerate() {
        if row_byte(seg, decoded, r) <= off {
            best = i;
        } else {
            break;
        }
    }
    best
}

/// Start byte of the visual row containing `off`. Idempotent.
pub(crate) fn row_start_of(
    src: &dyn TextSource,
    lay: &mut dyn RowLayouter,
    off: u64,
    enc: Encoding,
) -> Result<u64, SourceError> {
    let len = src.len();
    if len == 0 {
        return Ok(0);
    }
    let clamped = off.min(len.saturating_sub(1));
    let seg_s = scroll::segment_start(src, clamped, enc)?;
    let seg = scroll::segment_at(src, seg_s, enc)?;
    let dec = decode_seg_from_source(src, &seg, enc)?;
    let rows = lay.rows(&seg, &dec);
    let idx = row_index_for_byte(&seg, &dec, &rows, clamped);
    Ok(row_byte(&seg, &dec, rows[idx]))
}

/// Steps `delta` visual rows from `anchor` (positive = down, negative = up), clamping to `[0, last_row_start]`.
pub(crate) fn step_rows(
    src: &dyn TextSource,
    lay: &mut dyn RowLayouter,
    anchor: u64,
    delta: i64,
    enc: Encoding,
) -> Result<u64, SourceError> {
    let len = src.len();
    if len == 0 || delta == 0 {
        return Ok(if len == 0 { 0 } else { anchor.min(len - 1) });
    }

    let clamped = anchor.min(len - 1);
    let mut seg = scroll::segment_at(src, scroll::segment_start(src, clamped, enc)?, enc)?;
    let mut dec = decode_seg_from_source(src, &seg, enc)?;
    let mut rows = lay.rows(&seg, &dec);
    let mut row_idx = row_index_for_byte(&seg, &dec, &rows, clamped);

    if delta > 0 {
        let mut rem = delta as u64;
        while rem > 0 {
            let avail_in_seg = (rows.len() - 1 - row_idx) as u64;
            if rem <= avail_in_seg {
                row_idx += rem as usize;
                break;
            }
            rem -= avail_in_seg;
            if seg.end >= len {
                row_idx = rows.len() - 1;
                break;
            }
            seg = scroll::segment_at(src, seg.end, enc)?;
            dec = decode_seg_from_source(src, &seg, enc)?;
            rows = lay.rows(&seg, &dec);
            row_idx = 0;
            rem -= 1;
        }
    } else {
        let mut rem = delta.unsigned_abs();
        while rem > 0 {
            if rem <= row_idx as u64 {
                row_idx -= rem as usize;
                break;
            }
            rem -= row_idx as u64;
            let Some(prev_s) = scroll::prev_segment_start(src, seg.start, enc)? else {
                row_idx = 0;
                break;
            };
            seg = scroll::segment_at(src, prev_s, enc)?;
            dec = decode_seg_from_source(src, &seg, enc)?;
            rows = lay.rows(&seg, &dec);
            row_idx = rows.len() - 1;
            rem -= 1;
        }
    }

    Ok(row_byte(&seg, &dec, rows[row_idx]))
}

/// Anchor that places the last visual row of the file on the last visible line (or 0 for short files).
pub(crate) fn anchor_for_end(
    src: &dyn TextSource,
    lay: &mut dyn RowLayouter,
    visible_rows: usize,
    enc: Encoding,
) -> Result<u64, SourceError> {
    let len = src.len();
    if len == 0 {
        return Ok(0);
    }
    let last_seg_s = scroll::last_segment_start(src, enc)?;
    let seg = scroll::segment_at(src, last_seg_s, enc)?;
    let dec = decode_seg_from_source(src, &seg, enc)?;
    let rows = lay.rows(&seg, &dec);
    let last_row_off = row_byte(&seg, &dec, rows[rows.len() - 1]);
    let back = visible_rows.saturating_sub(1) as i64;
    step_rows(src, lay, last_row_off, -back, enc)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GutterMark {
    Number(u64, Exactness),
    Continuation,
    Blank,
}

fn decimal_digits(mut n: u64) -> usize {
    let mut d = 1;
    while n >= 10 {
        n /= 10;
        d += 1;
    }
    d
}

/// Monotone gutter cell width: at least 4 digits, plus 1 cell for `~` when estimated.
pub(crate) fn gutter_cells(prev: usize, total: (u64, Exactness)) -> usize {
    let (count, ex) = total;
    let base = decimal_digits(count.max(1)).max(4);
    let need = match ex {
        Exactness::Exact => base,
        Exactness::Estimated => base + 1,
    };
    prev.max(need)
}

pub(crate) fn gutter_mark_for_row(
    seg: &Segment,
    row_in_seg: usize,
    line1: u64,
    index: &LineIndex,
) -> GutterMark {
    if row_in_seg > 0 {
        return GutterMark::Blank;
    }
    if seg.hard_continuation {
        return GutterMark::Continuation;
    }
    let ex = if index.is_complete() || seg.start <= index.covered() {
        Exactness::Exact
    } else {
        Exactness::Estimated
    };
    GutterMark::Number(line1, ex)
}

// ---------------------------------------------------------------------------
// egui TextView
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextEditIntent {
    InsertText(String),
    Backspace,
    Delete,
    Enter,
    Tab,
    Paste(String),
    Cut,
    ImeCommit(String),
}

pub struct TextViewCtx<'a> {
    pub source: &'a dyn TextSource,
    pub index: &'a LineIndex,
    pub frozen: bool,
    pub keys_blocked: bool,
    /// Document codec for segment decoding (ENC-06); switching it re-lays out.
    pub encoding: Encoding,
}

pub struct TextViewOutput {
    pub response: egui::Response,
    pub error: Option<SourceError>,
    pub top: u64,
    /// Bytes covered by the rows painted whole (the scrollbar thumb size).
    pub visible_bytes: u64,
    pub notice: Option<&'static str>,
    pub edits: Vec<TextEditIntent>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LayoutKey {
    content_w_bits: u32,
    wrap: bool,
    ppp_bits: u32,
    version: u64,
    len: u64,
    /// Codec the cached layouts were decoded with; changing it invalidates.
    encoding: Encoding,
}

#[derive(Clone)]
pub(crate) struct ParaLayout {
    pub decoded: Arc<Decoded>,
    pub galley: Arc<Galley>,
    pub rows: Vec<RowSpan>,
}

#[derive(Clone)]
pub(crate) struct VisibleRow {
    pub seg: Segment,
    pub decoded: Arc<Decoded>,
    pub galley: Arc<Galley>,
    pub row_in_seg: usize,
    /// Absolute source byte range covered by this visual row. The extra row
    /// built below the viewport is kept for scrolling, but decorations use
    /// these bounds to reject a pair with a hidden endpoint.
    pub row_start: u64,
    pub row_end: u64,
    pub mark: GutterMark,
}

/// A syntax color range in decoded display-text bytes. Keeping this local type
/// lets the text view compile unchanged when the optional `syntax` feature is
/// off (the range list is simply empty).
#[derive(Clone, Copy, Debug)]
struct HighlightSpan {
    start: usize,
    end: usize,
    color: egui::Color32,
}

pub struct TextView {
    pub wrap: bool,
    pub line_numbers: bool,
    pub scroll_epoch: u64,
    /// True when the last visible row reaches the document's final segment.
    /// Tail follows only while this is true; scrolling up pauses it.
    pub at_bottom: bool,

    anchor: u64,
    sub_px: f32,
    hscroll_px: f32,
    max_row_w: f32,
    gutter_cells: usize,
    layout_key: Option<LayoutKey>,
    cache: HashMap<u64, ParaLayout>,
    cache_order: Vec<u64>,
    last_good: Vec<VisibleRow>,
    /// Palette the cached `last_good` galleys were painted with. Frozen views
    /// rebuild those galleys when this no longer matches the active mode.
    theme_mode: Option<theme::ThemeMode>,
    /// Content width used for `last_good`, so a frozen recolor keeps the same
    /// wrapping instead of reflowing against a resized window.
    last_good_content_w: f32,
    fonts: FontFallback,
    ime: ImeProbe,
    focus_requested: bool,
    visible_rows: usize,
    /// Codec of the document shown last frame; the line-break rule depends on it
    /// (UTF-16 lines end with a two-byte code unit).
    enc: Encoding,
    /// Codec that built `last_good`, named by the codec marker.
    built_enc: Option<Encoding>,
    /// Monospace size for text rows (Settings > Editor > Font size).
    pub font_size: f32,
    /// Paint the codec marker (View > Show codec marker). Off by default.
    pub codec_marker: bool,
    language: Option<String>,
    search_marks: Vec<SearchMatch>,
    active_search: Option<usize>,
    search_marks_key: Option<(u64, u64, Option<usize>, usize)>,
    /// Occurrences of the selected text plus the bracket pair at the caret,
    /// computed from the viewport's decoded segments each frame.
    deco: highlight::Decorations,
    #[cfg(feature = "syntax")]
    highlighter: Option<Highlighter>,
}

impl Default for TextView {
    fn default() -> Self {
        Self::new()
    }
}

impl TextView {
    pub fn new() -> Self {
        Self {
            wrap: true,
            line_numbers: true,
            scroll_epoch: 0,
            at_bottom: true,
            anchor: 0,
            sub_px: 0.0,
            hscroll_px: 0.0,
            max_row_w: 0.0,
            gutter_cells: 4,
            layout_key: None,
            cache: HashMap::new(),
            cache_order: Vec::new(),
            last_good: Vec::new(),
            theme_mode: None,
            last_good_content_w: 0.0,
            fonts: FontFallback::new(),
            ime: ImeProbe::new(),
            focus_requested: false,
            visible_rows: 1,
            enc: Encoding::Utf8,
            built_enc: None,
            font_size: theme::MONO_SIZE,
            codec_marker: false,
            language: None,
            search_marks: Vec::new(),
            active_search: None,
            search_marks_key: None,
            deco: highlight::Decorations::default(),
            #[cfg(feature = "syntax")]
            highlighter: None,
        }
    }

    pub fn reset(&mut self) {
        self.at_bottom = true;
        self.anchor = 0;
        self.sub_px = 0.0;
        self.hscroll_px = 0.0;
        self.max_row_w = 0.0;
        self.gutter_cells = 4;
        self.layout_key = None;
        self.cache.clear();
        self.cache_order.clear();
        self.last_good.clear();
        self.built_enc = None;
        self.theme_mode = None;
        self.last_good_content_w = 0.0;
        self.deco = highlight::Decorations::default();
        self.focus_requested = false;
        self.reset_syntax();
    }

    /// Asks for keyboard focus again on the next frame. Used by the shell when a
    /// modal hands the keyboard back to the editor.
    pub fn request_focus(&mut self) {
        self.focus_requested = false;
    }

    /// Sets the language used for viewport highlighting. Called by the app from
    /// the document path; changing it drops cached layouts and parser state.
    pub fn set_language_hint(&mut self, language: Option<&str>) {
        let next = language.map(str::to_owned);
        if self.language == next {
            return;
        }
        self.language = next;
        self.reset_syntax();
    }

    fn reset_syntax(&mut self) {
        #[cfg(feature = "syntax")]
        {
            // Defer loading syntect until a visible line needs it and the file
            // is under the size gate; opening a 20 GiB log must not pay the
            // syntax-pack load at all.
            self.highlighter = None;
        }
        self.layout_key = None;
        self.cache.clear();
        self.cache_order.clear();
    }

    /// Copies the current per-tab search results for painting match overlays.
    /// The app refreshes this when results or the active match change; the text
    /// view never re-runs the regex in the painter.
    pub fn set_search_marks(&mut self, marks: Vec<SearchMatch>, active: Option<usize>) {
        self.search_marks = marks;
        self.active_search = active;
        self.search_marks_key = None;
    }

    /// Snapshot key used by the app to avoid cloning a large result set on every
    /// frame. `generation` changes when the query/document snapshot changes;
    /// `active` changes on F3/navigation; `len` changes when batches arrive.
    pub fn search_marks_key(&self) -> Option<(u64, u64, Option<usize>, usize)> {
        self.search_marks_key
    }

    pub fn set_search_marks_keyed(
        &mut self,
        key: (u64, u64, Option<usize>, usize),
        marks: Vec<SearchMatch>,
        active: Option<usize>,
    ) {
        self.search_marks = marks;
        self.active_search = active;
        self.search_marks_key = Some(key);
    }

    /// Recomputes the selected-text and bracket decorations from the segments
    /// already decoded for the viewport. No file reads happen here.
    fn refresh_decorations(&mut self, sel: &Selection) {
        let mut segments: Vec<SegmentView<'_>> = Vec::new();
        for row in &self.last_good {
            if segments.last().map(|s| s.start) != Some(row.seg.start) {
                segments.push(SegmentView {
                    start: row.seg.start,
                    end: row.seg.end,
                    decoded: row.decoded.as_ref(),
                });
            }
        }
        self.deco = highlight::decorations(&segments, sel.range(), sel.head);

        // `build_visible` decodes one extra row below the viewport for smooth
        // scrolling. A pair with an endpoint in that clipped row would paint a
        // one-sided outline, so only keep pairs fully inside visible rows.
        let (visible_start, visible_end) = self.visible_row_bounds().unwrap_or((0, u64::MAX));
        if self
            .deco
            .brackets
            .iter()
            .any(|range| range.start < visible_start || range.end > visible_end)
        {
            self.deco.brackets.clear();
        }
    }

    /// Absolute byte range of the rows painted last frame, top row first.
    /// `build_visible` decodes one extra row below the viewport for smooth
    /// scrolling, so that row is left out. None before the first frame.
    pub fn visible_row_bounds(&self) -> Option<(u64, u64)> {
        let first = self.last_good.first()?;
        let last = self.last_good.iter().take(self.visible_rows).next_back()?;
        Some((first.row_start, last.row_end))
    }

    /// Drops every cached layout so the next frame re-decodes and re-lays-out
    /// all visible lines (e.g. right after the document encoding is switched).
    /// The per-frame [`LayoutKey`] already invalidates on codec change; this is
    /// the explicit hook for callers that change `TextViewCtx::encoding`
    /// outside the render loop.
    pub fn invalidate_layout(&mut self) {
        self.layout_key = None;
        self.cache.clear();
        self.cache_order.clear();
    }

    /// Drops parser and decoration state after the document codec changes.
    ///
    /// Syntax checkpoints are keyed by logical line number, and the decorations
    /// are byte ranges. Both belong to the old decoding, so a re-interpret must
    /// not paint them over the new one. `last_good` stays: a frozen view paints
    /// only that buffer, and clearing it would blank the document.
    pub fn invalidate_codec(&mut self) {
        self.reset_syntax();
        self.deco = highlight::Decorations::default();
    }

    /// Sets the editor font size and rebuilds the cached rows around it.
    pub fn set_font_size(&mut self, size: f32) {
        if (self.font_size - size).abs() < f32::EPSILON {
            return;
        }
        self.font_size = size;
        self.invalidate_layout();
        self.invalidate_theme();
    }

    /// Codec that built the rows on screen; `None` before the first frame.
    pub fn built_codec(&self) -> Option<Encoding> {
        self.built_enc
    }

    /// Drops layouts and parser/theme state after an appearance change. Galleys
    /// bake their colors, so keeping them would leave dark syntax colors in a
    /// light editor (or vice versa).
    pub fn invalidate_theme(&mut self) {
        // Keep `last_good` on purpose: a frozen view paints only that buffer,
        // and clearing it would blank a document that hit a read error. The
        // frozen branch rebuilds those galleys in the new palette; normal views
        // replace them before painting the next successful frame.
        self.theme_mode = None;
        self.reset_syntax();
    }

    /// Rebuilds frozen rows without syntax spans so read-error content follows
    /// the active palette instead of keeping colors from the previous theme.
    fn recolor_frozen(&mut self, ui: &egui::Ui, content_w: f32, mode: theme::ThemeMode) {
        let wrap = self.wrap;
        let font = FontId::monospace(self.font_size);
        let mut built: HashMap<u64, Arc<Galley>> = HashMap::new();
        for row in &mut self.last_good {
            if let Some(galley) = built.get(&row.seg.start) {
                row.galley = Arc::clone(galley);
                continue;
            }
            let job = build_layout_job(&row.decoded, font.clone(), wrap, content_w, &[], mode);
            let galley = ui.fonts_mut(|f| f.layout_job(job));
            row.galley = Arc::clone(&galley);
            built.insert(row.seg.start, galley);
        }
        self.theme_mode = Some(mode);
    }

    pub fn top(&self) -> u64 {
        self.anchor
    }

    pub fn is_at_bottom(&self) -> bool {
        self.at_bottom
    }

    /// Jumps to the final segment and re-enables following.
    pub fn scroll_to_end(&mut self, src: &dyn TextSource) -> Result<(), SourceError> {
        let len = src.len();
        if len > 0 {
            self.jump_to(src, len.saturating_sub(1))?;
        } else {
            self.anchor = 0;
        }
        self.at_bottom = true;
        Ok(())
    }

    /// Jumps to the segment containing `off`. Does NOT bump `scroll_epoch` (Q8).
    pub fn jump_to(&mut self, src: &dyn TextSource, off: u64) -> Result<(), SourceError> {
        let len = src.len();
        self.anchor = if len == 0 {
            0
        } else {
            scroll::segment_start(src, off.min(len - 1), self.enc)?
        };
        self.sub_px = 0.0;
        Ok(())
    }

    /// Ensures byte `off` is within the visible viewport by jumping if it is above `anchor`
    /// or beyond the last visible row.
    pub fn ensure_caret_visible(
        &mut self,
        src: &dyn TextSource,
        off: u64,
    ) -> Result<(), SourceError> {
        let len = src.len();
        if len == 0 {
            self.anchor = 0;
            return Ok(());
        }
        let target = off.min(len.saturating_sub(1));
        if target < self.anchor {
            self.anchor = scroll::segment_start(src, target, self.enc)?;
            self.sub_px = 0.0;
            return Ok(());
        }
        if let Some(last) = self.last_good.last()
            && off > last.seg.end
        {
            self.anchor = scroll::segment_start(src, target, self.enc)?;
            self.sub_px = 0.0;
        }
        Ok(())
    }

    /// Screen-space `(x, y)` of a static caret at byte offset `off`, if `off` is in `last_good`.
    pub(crate) fn caret_screen_pos(
        &self,
        text_rect: Rect,
        off: u64,
        ppp: f32,
    ) -> Option<egui::Pos2> {
        if self.last_good.is_empty() {
            return Some(pos2(
                snap::snap(text_rect.left(), ppp),
                snap::snap(text_rect.top(), ppp),
            ));
        }
        for (vis_idx, row) in self.last_good.iter().enumerate() {
            let in_seg = (off >= row.seg.start && off < row.seg.end)
                || (off == row.seg.end
                    && !row.seg.newline_end
                    && vis_idx + 1 == self.last_good.len());
            if !in_seg {
                continue;
            }
            let Some(placed) = row.galley.rows.get(row.row_in_seg) else {
                continue;
            };
            let rel = off.saturating_sub(row.seg.start) as u32;
            let char_idx = text::char_for_byte(&row.decoded, rel);
            let mut row_first_c = 0usize;
            for prev in row.galley.rows.iter().take(row.row_in_seg) {
                let c: usize = prev.row.char_count_excluding_newline().into();
                row_first_c += c;
            }
            let row_len: usize = placed.row.char_count_excluding_newline().into();
            let row_end_c = row_first_c + row_len;
            let is_last_row_in_seg = row.row_in_seg + 1 == row.galley.rows.len();
            if char_idx >= row_first_c
                && (char_idx < row_end_c || (is_last_row_in_seg && char_idx == row_end_c))
            {
                let col_in_row = char_idx - row_first_c;
                let x = snap::snap(
                    text_rect.left() - self.hscroll_px + placed.row.x_offset(col_in_row.into()),
                    ppp,
                );
                let y = snap::row_y(text_rect.top(), vis_idx, theme::ROW_HEIGHT, ppp);
                return Some(pos2(x, y));
            }
        }
        None
    }

    fn bump_scroll(&mut self) {
        self.increment_scroll_epoch();
    }

    /// Increment `scroll_epoch` once per user-initiated movement so 02-11 can detect
    /// post-jump scrolling (Q8).
    pub(crate) fn increment_scroll_epoch(&mut self) {
        self.scroll_epoch = self.scroll_epoch.wrapping_add(1);
    }

    /// Mouse click / press at `(x, y)` inside `text_rect`. Returns the absolute byte offset
    /// of the character nearest `(x, y)` using `Galley::cursor_from_pos` + `byte_of_char`.
    pub(crate) fn handle_click(
        &mut self,
        cx: &TextViewCtx<'_>,
        text_rect: Rect,
        pos: egui::Pos2,
    ) -> u64 {
        let len = cx.source.len();
        if len == 0 || self.last_good.is_empty() {
            return 0;
        }
        let row_idx = ((pos.y - text_rect.top()).max(0.0) / theme::ROW_HEIGHT).floor() as usize;
        let Some(row) = self.last_good.get(row_idx) else {
            return len;
        };
        let local_x = (pos.x - (text_rect.left() - self.hscroll_px)).max(0.0);
        let local_y = (row.row_in_seg as f32 + 0.5) * theme::ROW_HEIGHT;
        let cursor = row.galley.cursor_from_pos(vec2(local_x, local_y));
        let char_idx: usize = cursor.index.into();
        let rel_byte = row.decoded.byte_for_char(char_idx);
        row.seg.start.saturating_add(u64::from(rel_byte)).min(len)
    }

    /// Double-click word selection at `off`: bounded 256-byte scan via `selection::word_bounds`.
    pub(crate) fn handle_word_select(
        &mut self,
        src: &dyn TextSource,
        off: u64,
    ) -> Result<std::ops::Range<u64>, SourceError> {
        selection::word_bounds(src, off)
    }

    /// Triple-click paragraph (segment) selection containing `off`:
    /// `[segment_start(off), next_boundary(segment_start(off)))`.
    pub(crate) fn handle_triple_select(
        &mut self,
        src: &dyn TextSource,
        off: u64,
    ) -> Result<std::ops::Range<u64>, SourceError> {
        let len = src.len();
        if len == 0 {
            return Ok(0..0);
        }
        let s = scroll::segment_start(src, off.min(len - 1), self.enc)?;
        let e = scroll::next_boundary(src, s, self.enc)?;
        Ok(s..e)
    }

    fn invalidate_cache_if_needed(&mut self, key: LayoutKey) {
        if self.layout_key != Some(key) {
            self.cache.clear();
            self.cache_order.clear();
            self.layout_key = Some(key);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn get_or_layout(
        &mut self,
        ui: &egui::Ui,
        src: &dyn TextSource,
        seg: Segment,
        content_w: f32,
        enc: Encoding,
        line0: u64,
        notice: &mut Option<&'static str>,
    ) -> Result<ParaLayout, SourceError> {
        if let Some(hit) = self.cache.get(&seg.start) {
            return Ok(hit.clone());
        }

        let decoded = Arc::new(decode_seg_from_source(src, &seg, enc)?);
        let font = FontId::monospace(self.font_size);
        if !decoded.text.is_ascii()
            && let Some(msg) = self.fonts.check(ui.ctx(), &font, &decoded.text)
        {
            *notice = Some(msg);
        }

        #[cfg(feature = "syntax")]
        let mut spans = Vec::new();
        #[cfg(not(feature = "syntax"))]
        let spans: Vec<HighlightSpan> = Vec::new();
        #[cfg(not(feature = "syntax"))]
        let _ = line0;
        #[cfg(feature = "syntax")]
        {
            if !syntax::file_size_allowed(src.len()) {
                *notice = Some("Syntax highlighting is off for very large files");
            } else {
                if self.highlighter.is_none()
                    && let Some(language) = self.language.as_deref()
                {
                    self.highlighter = Highlighter::for_language(language);
                }
                if let Some(highlighter) = self.highlighter.as_mut() {
                    // A logical line longer than the segment cap is split into
                    // hard continuations; block highlight it too, not just the
                    // first 10k-byte chunk.
                    let long_line = decoded.char_count() > syntax::MAX_LINE_CHARS
                        || seg.hard_continuation
                        || (seg.end < src.len() && !seg.newline_end);
                    if long_line {
                        *notice = Some("Syntax highlighting is off for very long lines");
                    } else {
                        spans = highlighter
                            .spans_for_line(line0, &decoded.text)
                            .into_iter()
                            .map(|span| HighlightSpan {
                                start: span.start,
                                end: span.end,
                                color: span.color,
                            })
                            .collect();
                    }
                }
            }
        }
        let job = build_layout_job(&decoded, font, self.wrap, content_w, &spans, theme::mode());
        let galley = ui.fonts_mut(|f| f.layout_job(job));
        let rows = spans_from_galley(&galley, decoded.char_count());
        let row_w = galley.size().x;
        if row_w > self.max_row_w {
            self.max_row_w = row_w;
        }

        let entry = ParaLayout {
            decoded,
            galley,
            rows,
        };
        if self.cache.len() >= MAX_CACHE_ENTRIES
            && let Some(old) = self.cache_order.first().copied()
        {
            self.cache_order.remove(0);
            self.cache.remove(&old);
        }
        self.cache.insert(seg.start, entry.clone());
        self.cache_order.push(seg.start);
        Ok(entry)
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_keys(
        &mut self,
        ui: &egui::Ui,
        src: &dyn TextSource,
        content_w: f32,
        visible_rows: usize,
        composing: bool,
        enc: Encoding,
        sel: &mut Selection,
        notice: &mut Option<&'static str>,
    ) -> Result<(), SourceError> {
        if composing {
            return Ok(());
        }
        let len = src.len();
        let page = (visible_rows as i64 - 1).max(1);
        let (
            mut delta,
            mut ctrl_home,
            mut ctrl_end,
            mut hdelta,
            mut select_all,
            mut shift_held,
            mut home_line,
            mut end_line,
            mut move_char,
        ) = (0i64, false, false, 0.0f32, false, false, false, false, 0i64);
        ui.input(|i| {
            let cmd = i.modifiers.command;
            let shift = i.modifiers.shift;
            shift_held = shift;
            if cmd && i.key_pressed(Key::A) {
                select_all = true;
                return;
            }
            if i.key_pressed(Key::ArrowDown) {
                delta += 1;
            }
            if i.key_pressed(Key::ArrowUp) {
                delta -= 1;
            }
            if i.key_pressed(Key::PageDown) {
                delta += page;
            }
            if i.key_pressed(Key::PageUp) {
                delta -= page;
            }
            if i.key_pressed(Key::Home) {
                if cmd {
                    ctrl_home = true;
                } else {
                    home_line = true;
                }
            }
            if i.key_pressed(Key::End) {
                if cmd {
                    ctrl_end = true;
                } else {
                    end_line = true;
                }
            }
            if i.key_pressed(Key::ArrowRight) {
                if shift {
                    move_char += 1;
                } else if !self.wrap {
                    hdelta += 40.0;
                } else {
                    move_char += 1;
                }
            }
            if i.key_pressed(Key::ArrowLeft) {
                if shift {
                    move_char -= 1;
                } else if !self.wrap {
                    hdelta -= 40.0;
                } else {
                    move_char -= 1;
                }
            }
        });

        if select_all {
            *sel = Selection::select_all(len);
            return Ok(());
        }
        if move_char != 0 && len > 0 {
            let next = if move_char > 0 {
                sel.head.saturating_add(1).min(len)
            } else {
                sel.head.saturating_sub(1)
            };
            if shift_held {
                sel.extend_to(next);
            } else {
                *sel = Selection::caret(next);
            }
        }
        if home_line && len > 0 {
            let seg_s = scroll::segment_start(src, sel.head.min(len - 1), enc)?;
            if shift_held {
                sel.extend_to(seg_s);
            } else {
                *sel = Selection::caret(seg_s);
            }
            if !self.wrap {
                self.hscroll_px = 0.0;
            }
        }
        if end_line && len > 0 {
            let seg_s = scroll::segment_start(src, sel.head.min(len - 1), enc)?;
            let seg_e = scroll::next_boundary(src, seg_s, enc)?;
            if shift_held {
                sel.extend_to(seg_e);
            } else {
                *sel = Selection::caret(seg_e);
            }
        }
        if delta != 0 {
            let cur_anchor = self.anchor;
            let mut lay = EguiLayouter {
                view: self,
                ui,
                content_w,
                notice,
            };
            let next = step_rows(src, &mut lay, cur_anchor, delta, enc)?;
            if next != cur_anchor {
                lay.view.anchor = next;
                lay.view.sub_px = 0.0;
                lay.view.bump_scroll();
            }
            if shift_held {
                sel.extend_to(next);
            }
        }
        if ctrl_home {
            if self.anchor != 0 {
                self.anchor = 0;
                self.sub_px = 0.0;
                self.bump_scroll();
            }
            if shift_held {
                sel.extend_to(0);
            } else {
                *sel = Selection::caret(0);
            }
        }
        if ctrl_end {
            let mut lay = EguiLayouter {
                view: self,
                ui,
                content_w,
                notice,
            };
            let end_a = anchor_for_end(src, &mut lay, visible_rows, enc)?;
            if end_a != lay.view.anchor {
                lay.view.anchor = end_a;
                lay.view.sub_px = 0.0;
                lay.view.bump_scroll();
            }
            if shift_held {
                sel.extend_to(len);
            } else {
                *sel = Selection::caret(len);
            }
        }
        if hdelta != 0.0 && !self.wrap {
            let max_h = (self.max_row_w - content_w).max(0.0);
            self.hscroll_px = (self.hscroll_px + hdelta).clamp(0.0, max_h);
        }
        Ok(())
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        cx: &TextViewCtx<'_>,
        sel: &mut Selection,
    ) -> TextViewOutput {
        let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, theme::dominant());

        let ppp = ui.pixels_per_point();
        let font = FontId::monospace(self.font_size);
        let cell_w = ui.fonts_mut(|f| f.glyph_width(&font, '0')).max(1.0);

        if self.wrap {
            self.hscroll_px = 0.0;
        }

        let len = cx.source.len();
        self.enc = cx.encoding;
        if len == 0 && !cx.frozen {
            self.anchor = 0;
            self.last_good.clear();
            let mut edits = Vec::new();
            if response.clicked() || !self.focus_requested {
                response.request_focus();
                self.focus_requested = true;
            }
            let focused = response.has_focus();
            if focused && !cx.keys_blocked && !ui.ctx().any_popup_open() {
                collect_edit_events(ui, &mut self.ime, &mut edits);
            }
            let ox = snap::snap(rect.left() + TEXT_LEFT_PAD_NO_GUTTER, ppp);
            let oy = snap::snap(rect.top(), ppp);
            if focused {
                let mut caret_x = ox;
                if self.ime.is_composing() {
                    let pre = painter.layout_no_wrap(
                        self.ime.preedit().to_owned(),
                        font.clone(),
                        theme::text(),
                    );
                    let w = pre.size().x;
                    painter.galley(pos2(ox, oy), pre, theme::text());
                    let uy = oy + theme::ROW_HEIGHT - 3.0;
                    painter.line_segment(
                        [pos2(ox, uy), pos2(ox + w, uy)],
                        Stroke::new(1.0, theme::accent()),
                    );
                    caret_x = snap::snap(ox + w, ppp);
                }
                let caret_rect =
                    Rect::from_min_size(pos2(caret_x, oy), vec2(2.0, theme::ROW_HEIGHT));
                painter.rect_filled(caret_rect, 0.0, theme::accent());
                ui.ctx().output_mut(|o| {
                    o.ime = Some(egui::output::IMEOutput {
                        purpose: egui::IMEPurpose::Normal,
                        rect,
                        cursor_rect: caret_rect,
                        should_interrupt_composition: false,
                    });
                });
            } else {
                painter.text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    "This file is empty.",
                    FontId::proportional(theme::MONO_SIZE),
                    theme::muted(),
                );
            }
            return TextViewOutput {
                response,
                error: None,
                top: 0,
                visible_bytes: 0,
                notice: None,
                edits,
            };
        }

        // Update monotone gutter width from index total lines.
        self.gutter_cells = gutter_cells(self.gutter_cells, cx.index.total_lines());
        let gutter_w = if self.line_numbers {
            GUTTER_LEFT_PAD + self.gutter_cells as f32 * cell_w + GUTTER_RIGHT_PAD
        } else {
            0.0
        };
        let text_left = if self.line_numbers {
            rect.left() + gutter_w + 1.0 + TEXT_LEFT_PAD_WITH_GUTTER
        } else {
            rect.left() + TEXT_LEFT_PAD_NO_GUTTER
        };

        let prelim_content_w = (rect.right() - VBAR_W - text_left).max(16.0);
        let show_hbar = !self.wrap && self.max_row_w > prelim_content_w;
        // A wider window (or wrap on) can remove the horizontal bar. The old
        // shift must not outlive the bar that can undo it.
        if show_hbar {
            self.hscroll_px = self
                .hscroll_px
                .clamp(0.0, (self.max_row_w - prelim_content_w).max(0.0));
        } else {
            self.hscroll_px = 0.0;
        }
        let vbar_bottom = if show_hbar {
            rect.bottom() - HBAR_H
        } else {
            rect.bottom()
        };
        // The marker keeps clear of both scrollbars.
        let marker_rect = Rect::from_min_max(rect.min, pos2(rect.right() - VBAR_W, vbar_bottom));
        let vtrack = Rect::from_min_max(
            pos2(rect.right() - VBAR_W, rect.top()),
            pos2(rect.right(), vbar_bottom),
        );
        let text_rect = Rect::from_min_max(
            pos2(text_left, rect.top()),
            pos2(vtrack.left(), vbar_bottom),
        );
        let content_w = text_rect.width().max(16.0);
        // Count only rows that fit whole. A partly clipped row would make
        // `anchor_for_end` reserve one row too few, so Ctrl+End would leave the
        // last row half below the fold.
        let visible_rows =
            ((text_rect.height().max(0.0) / theme::ROW_HEIGHT).floor() as usize).max(1);
        self.visible_rows = visible_rows;

        // Frozen state: paint last good rows dimmed to 40%, no I/O, no input.
        if cx.frozen {
            if self.theme_mode != Some(theme::mode()) {
                self.recolor_frozen(ui, self.last_good_content_w, theme::mode());
            }
            let mut dim_painter = ui.painter_at(rect);
            dim_painter.set_opacity(0.4);
            paint_rows(
                &dim_painter,
                rect,
                text_rect,
                gutter_w,
                self.line_numbers,
                self.hscroll_px,
                ppp,
                &font,
                &self.last_good,
                sel,
                &self.search_marks,
                self.active_search,
                &self.deco.occurrences,
                &self.deco.brackets,
                false,
                ui,
            );
            if self.codec_marker {
                stamp::paint_row_codec(ui, marker_rect, self.built_enc, cx.encoding, true);
            }
            return TextViewOutput {
                response,
                error: None,
                top: self.anchor,
                visible_bytes: 0,
                notice: None,
                edits: Vec::new(),
            };
        }

        self.invalidate_cache_if_needed(LayoutKey {
            content_w_bits: content_w.to_bits(),
            wrap: self.wrap,
            ppp_bits: ppp.to_bits(),
            version: cx.source.version(),
            len,
            encoding: cx.encoding,
        });

        // Focus & editing/IME events (D-05, D-07).
        if response.clicked() || !self.focus_requested {
            response.request_focus();
            self.focus_requested = true;
        }
        let focused = response.has_focus();
        let mut edits = Vec::new();
        if focused && !cx.keys_blocked && !ui.ctx().any_popup_open() {
            collect_edit_events(ui, &mut self.ime, &mut edits);
        }
        let composing = self.ime.is_composing();

        let mut notice: Option<&'static str> = None;
        let mut read_err: Option<SourceError> = None;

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
            if !self.wrap {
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
            }
            if !(shift && !self.wrap) && dy != 0.0 {
                self.sub_px += dy;
                let whole = (self.sub_px / theme::ROW_HEIGHT).trunc();
                if whole != 0.0 {
                    self.sub_px -= whole * theme::ROW_HEIGHT;
                    let cur_anchor = self.anchor;
                    let mut lay = EguiLayouter {
                        view: self,
                        ui,
                        content_w,
                        notice: &mut notice,
                    };
                    match step_rows(
                        cx.source,
                        &mut lay,
                        cur_anchor,
                        -(whole as i64),
                        cx.encoding,
                    ) {
                        Ok(next) => {
                            if next != cur_anchor {
                                lay.view.anchor = next;
                                lay.view.bump_scroll();
                            }
                        }
                        Err(e) => read_err = Some(e),
                    }
                }
            }
        }

        // Keyboard navigation & selection.
        if read_err.is_none()
            && focused
            && !cx.keys_blocked
            && !ui.ctx().any_popup_open()
            && let Err(e) = self.handle_keys(
                ui,
                cx.source,
                content_w,
                visible_rows,
                composing,
                cx.encoding,
                sel,
                &mut notice,
            )
        {
            read_err = Some(e);
        }

        // Build visible rows starting at `self.anchor` (+1 row for partial bottom line).
        let mut built: Vec<VisibleRow> = Vec::with_capacity(visible_rows + 1);
        let mut visible_bytes = 0u64;
        if read_err.is_none() {
            match self.build_visible(ui, cx, content_w, visible_rows + 1, &mut notice) {
                Ok((rows, _)) => {
                    built = rows;
                }
                Err(e) => read_err = Some(e),
            }
        }

        if read_err.is_none() {
            self.last_good = built;
            self.built_enc = Some(cx.encoding);
            self.theme_mode = Some(theme::mode());
            self.last_good_content_w = content_w;
            self.at_bottom = if len == 0 {
                true
            } else {
                match scroll::last_segment_start(cx.source, cx.encoding) {
                    Ok(last) => self
                        .last_good
                        .iter()
                        .any(|r| r.seg.start <= last && last < r.seg.end.max(r.seg.start + 1)),
                    Err(_) => self.at_bottom,
                }
            };
        }

        // Mouse click / drag / double-click word / triple-click paragraph selection.
        if read_err.is_none()
            && let Some(pos) = response.interact_pointer_pos()
            && text_rect.contains(pos)
        {
            let off = self.handle_click(cx, text_rect, pos);
            let shift = ui.input(|i| i.modifiers.shift);
            if response.triple_clicked() {
                match self.handle_triple_select(cx.source, off) {
                    Ok(r) => {
                        sel.anchor = r.start;
                        sel.head = r.end;
                        self.increment_scroll_epoch();
                    }
                    Err(e) => read_err = Some(e),
                }
            } else if response.double_clicked() {
                match self.handle_word_select(cx.source, off) {
                    Ok(r) => {
                        sel.anchor = r.start;
                        sel.head = r.end;
                        self.increment_scroll_epoch();
                    }
                    Err(e) => read_err = Some(e),
                }
            } else if response.drag_started() || response.clicked() {
                if shift {
                    sel.extend_to(off);
                } else {
                    *sel = Selection::caret(off);
                }
                self.increment_scroll_epoch();
            } else if response.dragged() {
                sel.extend_to(off);
                self.increment_scroll_epoch();
            }
        }

        // Same-string and bracket highlights come from the rows built above, so
        // they follow the selection without another read or a background scan.
        if read_err.is_none() {
            self.refresh_decorations(sel);
        }

        // Paint visible rows (or last_good on error) with selection highlights.
        let painted_rows = paint_rows(
            &painter,
            rect,
            text_rect,
            gutter_w,
            self.line_numbers,
            self.hscroll_px,
            ppp,
            &font,
            &self.last_good,
            sel,
            &self.search_marks,
            self.active_search,
            &self.deco.occurrences,
            &self.deco.brackets,
            focused,
            ui,
        );
        if self.codec_marker {
            stamp::paint_row_codec(
                ui,
                marker_rect,
                self.built_enc,
                cx.encoding,
                read_err.is_some(),
            );
        }
        // The scrollbar shows the rows painted whole. The row decoded below the
        // fold only smooths scrolling, so it must not enlarge the thumb.
        if read_err.is_none() {
            visible_bytes = whole_row_bytes(&self.last_good, painted_rows, self.anchor);
        }

        // Inline IME preedit + static caret at sel.head (D-05, D-07).
        if focused && let Some(caret_pos) = self.caret_screen_pos(text_rect, sel.head, ppp) {
            let mut caret_x = caret_pos.x;
            let oy = caret_pos.y;
            if composing {
                let pre = painter.layout_no_wrap(
                    self.ime.preedit().to_owned(),
                    font.clone(),
                    theme::text(),
                );
                let w = pre.size().x;
                let bg =
                    Rect::from_min_size(pos2(caret_x, oy), vec2(w.max(2.0), theme::ROW_HEIGHT));
                painter.rect_filled(bg, 0.0, theme::secondary());
                painter.galley(pos2(caret_x, oy), pre, theme::text());
                let underline_y = oy + theme::ROW_HEIGHT - 3.0;
                painter.line_segment(
                    [pos2(caret_x, underline_y), pos2(caret_x + w, underline_y)],
                    Stroke::new(1.0, theme::accent()),
                );
                caret_x = snap::snap(caret_x + w, ppp);
            }
            let caret_rect = Rect::from_min_size(pos2(caret_x, oy), vec2(2.0, theme::ROW_HEIGHT));
            if text_rect.contains(caret_rect.center()) {
                painter.rect_filled(caret_rect, 0.0, theme::accent());
            }
            ui.ctx().output_mut(|o| {
                o.ime = Some(egui::output::IMEOutput {
                    purpose: egui::IMEPurpose::Normal,
                    rect: text_rect,
                    cursor_rect: caret_rect,
                    should_interrupt_composition: false,
                });
            });
        }

        // Vertical scrollbar (f64 fractions). The thumb travels over
        // `len - visible`, so its size and its end position agree.
        let vis_frac = if len > 0 {
            (visible_bytes.max(1) as f64 / len as f64).min(1.0)
        } else {
            1.0
        };
        let start_frac = if len > 0 {
            scrollbar::travel_frac(self.anchor as f64 / len as f64, vis_frac)
        } else {
            0.0
        };
        // Search hits as ticks, so a far-away match is visible on the bar.
        let mark_fracs: Vec<(f64, f64)> = if len > 0 {
            let d = len as f64;
            self.search_marks
                .iter()
                .take(scrollbar::MAX_MARKS)
                .map(|m| (m.start as f64 / d, m.end as f64 / d))
                .collect()
        } else {
            Vec::new()
        };
        if let Some(new_frac) = scrollbar::scrollbar(
            ui,
            vtrack,
            response.id.with("vsb"),
            Axis::Vertical,
            start_frac,
            vis_frac,
            &mark_fracs,
            true,
        ) && read_err.is_none()
        {
            let target = scrollbar::target_offset(new_frac, vis_frac, len.saturating_sub(1));
            let mut lay = EguiLayouter {
                view: self,
                ui,
                content_w,
                notice: &mut notice,
            };
            match row_start_of(cx.source, &mut lay, target, cx.encoding) {
                Ok(snapped) => {
                    if snapped != lay.view.anchor {
                        lay.view.anchor = snapped;
                        lay.view.sub_px = 0.0;
                        lay.view.bump_scroll();
                    }
                }
                Err(e) => read_err = Some(e),
            }
        }

        // Horizontal scrollbar (wrap off only, when max_row_w > content_w).
        if show_hbar {
            let htrack = Rect::from_min_max(
                pos2(text_rect.left(), vbar_bottom),
                pos2(vtrack.left(), rect.bottom()),
            );
            let max_h = (self.max_row_w - content_w).max(1.0);
            let h_start = f64::from(self.hscroll_px / max_h);
            let h_vis = f64::from((content_w / self.max_row_w).min(1.0));
            if let Some(new_h) = scrollbar::scrollbar(
                ui,
                htrack,
                response.id.with("hsb"),
                Axis::Horizontal,
                h_start,
                h_vis,
                &[],
                false,
            ) {
                self.hscroll_px = (new_h as f32 * max_h).clamp(0.0, max_h);
            }
        }

        TextViewOutput {
            response,
            error: read_err,
            top: self.anchor,
            visible_bytes,
            notice,
            edits,
        }
    }

    fn build_visible(
        &mut self,
        ui: &egui::Ui,
        cx: &TextViewCtx<'_>,
        content_w: f32,
        max_rows: usize,
        notice: &mut Option<&'static str>,
    ) -> Result<(Vec<VisibleRow>, u64), SourceError> {
        let len = cx.source.len();
        if len == 0 {
            return Ok((Vec::new(), 0));
        }

        let anchor = self.anchor.min(len - 1);
        let first_seg_s = scroll::segment_start(cx.source, anchor, cx.encoding)?;
        let (first_line0, _) = cx.index.line_of(cx.source, first_seg_s)?;
        let mut line1 = first_line0.saturating_add(1);

        let mut seg = scroll::segment_at(cx.source, first_seg_s, cx.encoding)?;
        let mut para = self.get_or_layout(
            ui,
            cx.source,
            seg,
            content_w,
            cx.encoding,
            line1.saturating_sub(1),
            notice,
        )?;
        let mut row_in_seg = row_index_for_byte(&seg, &para.decoded, &para.rows, anchor);

        let mut out = Vec::with_capacity(max_rows);
        let mut last_end = anchor;

        while out.len() < max_rows {
            let mark = gutter_mark_for_row(&seg, row_in_seg, line1, cx.index);
            let row_start_byte = row_byte(&seg, &para.decoded, para.rows[row_in_seg]);
            let row_end_byte = if row_in_seg + 1 < para.rows.len() {
                row_byte(&seg, &para.decoded, para.rows[row_in_seg + 1])
            } else {
                seg.end
            };
            last_end = row_end_byte;
            out.push(VisibleRow {
                seg,
                decoded: Arc::clone(&para.decoded),
                galley: Arc::clone(&para.galley),
                row_in_seg,
                row_start: row_start_byte,
                row_end: row_end_byte,
                mark,
            });

            if row_in_seg + 1 < para.rows.len() {
                row_in_seg += 1;
            } else {
                if seg.end >= len {
                    break;
                }
                if seg.newline_end {
                    line1 = line1.saturating_add(1);
                }
                seg = scroll::segment_at(cx.source, seg.end, cx.encoding)?;
                para = self.get_or_layout(
                    ui,
                    cx.source,
                    seg,
                    content_w,
                    cx.encoding,
                    line1.saturating_sub(1),
                    notice,
                )?;
                row_in_seg = 0;
            }
        }

        Ok((out, last_end.saturating_sub(anchor)))
    }
}

struct EguiLayouter<'a> {
    view: &'a mut TextView,
    ui: &'a egui::Ui,
    content_w: f32,
    notice: &'a mut Option<&'static str>,
}

impl RowLayouter for EguiLayouter<'_> {
    fn rows(&mut self, seg: &Segment, decoded: &Decoded) -> Vec<RowSpan> {
        if let Some(hit) = self.view.cache.get(&seg.start) {
            return hit.rows.clone();
        }
        let font = FontId::monospace(self.view.font_size);
        if !decoded.text.is_ascii()
            && let Some(msg) = self.view.fonts.check(self.ui.ctx(), &font, &decoded.text)
        {
            *self.notice = Some(msg);
        }
        let job = build_layout_job(
            decoded,
            font,
            self.view.wrap,
            self.content_w,
            &[],
            theme::mode(),
        );
        let galley = self.ui.fonts_mut(|f| f.layout_job(job));
        let rows = spans_from_galley(&galley, decoded.char_count());
        let row_w = galley.size().x;
        if row_w > self.view.max_row_w {
            self.view.max_row_w = row_w;
        }
        rows
    }
}

fn collect_edit_events(ui: &egui::Ui, ime: &mut ImeProbe, edits: &mut Vec<TextEditIntent>) {
    ui.input(|i| {
        for ev in &i.events {
            match ev {
                egui::Event::Ime(ime_ev) => {
                    ime.apply(ime_ev);
                    if let egui::ImeEvent::Commit(text) = ime_ev
                        && !text.is_empty()
                    {
                        edits.push(TextEditIntent::ImeCommit(text.clone()));
                    }
                }
                egui::Event::Text(text) => {
                    if !ime.is_composing()
                        && !text.is_empty()
                        && !text.chars().all(char::is_control)
                    {
                        edits.push(TextEditIntent::InsertText(text.clone()));
                    }
                }
                egui::Event::Paste(text) => {
                    if !ime.is_composing() && !text.is_empty() {
                        edits.push(TextEditIntent::Paste(text.clone()));
                    }
                }
                egui::Event::Cut => {
                    if !ime.is_composing() {
                        edits.push(TextEditIntent::Cut);
                    }
                }
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } if !ime.is_composing() && !modifiers.command && !modifiers.alt => match key {
                    Key::Backspace => edits.push(TextEditIntent::Backspace),
                    Key::Delete => edits.push(TextEditIntent::Delete),
                    Key::Enter => edits.push(TextEditIntent::Enter),
                    Key::Tab => edits.push(TextEditIntent::Tab),
                    _ => {}
                },
                _ => {}
            }
        }
    });
    if !ime.is_composing() && ui.input(|i| i.key_pressed(Key::Escape)) {
        ime.escape();
    }
}

fn build_layout_job(
    decoded: &Decoded,
    font: FontId,
    wrap: bool,
    content_w: f32,
    spans: &[HighlightSpan],
    mode: theme::ThemeMode,
) -> LayoutJob {
    let palette = theme::palette_for(mode);
    let mut job = LayoutJob {
        wrap: if wrap {
            TextWrapping::wrap_at_width(content_w)
        } else {
            TextWrapping::no_max_width()
        },
        ..Default::default()
    };

    let fmt = |color| TextFormat {
        font_id: font.clone(),
        color,
        line_height: Some(theme::ROW_HEIGHT),
        ..Default::default()
    };

    let total_chars = decoded.char_count();
    if total_chars == 0 {
        return job;
    }

    // Syntax ranges and dim ranges are both expressed in display characters.
    // Build a color per character so overlapping spans (a string inside a
    // comment, an invalid control inside a keyword) resolve predictably: dim
    // markers always win, then the last syntax span wins, then body text.
    let mut colors = vec![palette.text; total_chars];
    let boundaries: Vec<usize> = decoded
        .text
        .char_indices()
        .map(|(b, _)| b)
        .chain(std::iter::once(decoded.text.len()))
        .collect();
    let char_for_byte = |byte: usize| {
        boundaries
            .partition_point(|&edge| edge < byte.min(decoded.text.len()))
            .min(total_chars)
    };
    for span in spans {
        let start = char_for_byte(span.start);
        let end = char_for_byte(span.end);
        for color in &mut colors[start..end] {
            *color = span.color;
        }
    }
    for range in &decoded.dim {
        let start = range.start.min(total_chars);
        let end = range.end.min(total_chars);
        for color in &mut colors[start..end] {
            *color = palette.muted_dim;
        }
    }

    if spans.is_empty() && decoded.dim.is_empty() {
        job.append(&decoded.text, 0.0, fmt(palette.text));
        return job;
    }

    let mut i = 0usize;
    while i < total_chars {
        let color = colors[i];
        let mut j = i + 1;
        while j < total_chars && colors[j] == color {
            j += 1;
        }
        job.append(&decoded.text[boundaries[i]..boundaries[j]], 0.0, fmt(color));
        i = j;
    }
    job
}

fn spans_from_galley(galley: &Galley, total_chars: usize) -> Vec<RowSpan> {
    if galley.rows.is_empty() {
        return vec![RowSpan {
            first_char: 0,
            chars: total_chars,
        }];
    }
    let mut out = Vec::with_capacity(galley.rows.len());
    let mut first = 0usize;
    for placed in &galley.rows {
        let c: usize = placed.row.char_count_excluding_newline().into();
        out.push(RowSpan {
            first_char: first,
            chars: c,
        });
        first += c;
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn paint_rows(
    painter: &egui::Painter,
    rect: Rect,
    text_rect: Rect,
    gutter_w: f32,
    line_numbers: bool,
    hscroll_px: f32,
    ppp: f32,
    font: &FontId,
    rows: &[VisibleRow],
    sel: &Selection,
    search_marks: &[SearchMatch],
    active_search: Option<usize>,
    occurrences: &[std::ops::Range<u64>],
    brackets: &[std::ops::Range<u64>],
    focused: bool,
    ui: &egui::Ui,
) -> usize {
    if line_numbers {
        let sep_x = snap::snap(rect.left() + gutter_w + 0.5, ppp);
        painter.line_segment(
            [pos2(sep_x, rect.top()), pos2(sep_x, text_rect.bottom())],
            Stroke::new(1.0, theme::separator()),
        );
    }

    let text_painter = painter.with_clip_rect(text_rect);
    let gutter_right = rect.left() + gutter_w - GUTTER_RIGHT_PAD;
    let hover_pos = ui.input(|i| i.pointer.hover_pos());
    let sel_range = sel.range();
    let sel_fill = if focused {
        theme::selection()
    } else {
        theme::selection_inactive()
    };
    // Paint matching brackets only when both strokes land fully inside the
    // visible text area. Filtering each range independently would leave a
    // misleading one-sided outline when its partner is scrolled away.
    let show_brackets = brackets.len() == 2
        && brackets
            .iter()
            .all(|range| bracket_visible(rows, text_rect, hscroll_px, ppp, range));

    let mut painted_rows = 0usize;
    let mut idx = 0usize;
    while idx < rows.len() {
        let first = &rows[idx];
        let y = snap::row_y(text_rect.top(), idx, theme::ROW_HEIGHT, ppp);

        // Paint gutter marks and per-row selection rects for each visible row of this segment.
        let seg_start_idx = idx;
        let seg_start_row_in_seg = first.row_in_seg;
        while idx < rows.len() && rows[idx].seg.start == first.seg.start {
            let r = &rows[idx];
            let ry = snap::row_y(text_rect.top(), idx, theme::ROW_HEIGHT, ppp);
            if ry + theme::ROW_HEIGHT <= text_rect.bottom() + 0.5 {
                painted_rows += 1;
            }
            // Occurrences of the selected text sit under find matches and the
            // selection itself.
            if !occurrences.is_empty() {
                let first_hit = occurrences.partition_point(|m| m.end <= r.seg.start);
                for m in occurrences.iter().skip(first_hit) {
                    if m.start >= r.seg.end {
                        break;
                    }
                    // `char_for_byte` stops at the row's end and `row_x_span`
                    // cuts the span to the visible row, so a match that crosses
                    // a split paints its own half on each row.
                    let rel_s = m.start.saturating_sub(r.seg.start);
                    let rel_e = m.end.saturating_sub(r.seg.start);
                    let c_start = text::char_for_byte(&r.decoded, rel_s as u32);
                    let c_end = text::char_for_byte(&r.decoded, rel_e as u32);
                    if let Some((x0, x1)) =
                        row_x_span(r, text_rect, hscroll_px, c_start, c_end, 0.0)
                    {
                        let mrect =
                            Rect::from_min_max(pos2(x0, ry), pos2(x1, ry + theme::ROW_HEIGHT));
                        text_painter.rect_filled(mrect, 0.0, theme::occurrence_fill());
                    }
                }
            }
            if !search_marks.is_empty() {
                let first_match = search_marks.partition_point(|m| m.end <= r.seg.start);
                for (match_idx, m) in search_marks.iter().enumerate().skip(first_match) {
                    if m.start >= r.seg.end {
                        break;
                    }
                    let rel_s = m.start.saturating_sub(r.seg.start);
                    let rel_e = m.end.saturating_sub(r.seg.start);
                    let c_start = text::char_for_byte(&r.decoded, rel_s as u32);
                    let c_end = text::char_for_byte(&r.decoded, rel_e as u32);
                    if let Some((x0, x1)) =
                        row_x_span(r, text_rect, hscroll_px, c_start, c_end, 0.0)
                    {
                        let fill = if active_search == Some(match_idx) {
                            theme::search_active_fill()
                        } else {
                            theme::search_inactive_fill()
                        };
                        let mrect =
                            Rect::from_min_max(pos2(x0, ry), pos2(x1, ry + theme::ROW_HEIGHT));
                        text_painter.rect_filled(mrect, 0.0, fill);
                    }
                }
            }
            if !sel_range.is_empty() && sel_range.start < r.seg.end && sel_range.end > r.seg.start {
                let rel_s = sel_range.start.saturating_sub(r.seg.start);
                let rel_e = sel_range.end.min(r.seg.end).saturating_sub(r.seg.start);
                let c_start = text::char_for_byte(&r.decoded, rel_s as u32);
                let c_end = text::char_for_byte(&r.decoded, rel_e as u32);
                // A selection reaching the end of its segment gets a small tail
                // so a selected newline stays visible.
                let tail = if sel_range.end >= r.seg.end && r.row_in_seg + 1 == r.galley.rows.len()
                {
                    6.0
                } else {
                    0.0
                };
                if let Some((x0, x1)) = row_x_span(r, text_rect, hscroll_px, c_start, c_end, tail) {
                    let srect = Rect::from_min_max(pos2(x0, ry), pos2(x1, ry + theme::ROW_HEIGHT));
                    text_painter.rect_filled(srect, 0.0, sel_fill);
                }
            }
            // Matching bracket pair at the caret, above the fills.
            if show_brackets {
                for m in brackets {
                    if m.start >= r.seg.end || m.end <= r.seg.start {
                        continue;
                    }
                    let rel_s = m.start.saturating_sub(r.seg.start);
                    let rel_e = m.end.min(r.seg.end).saturating_sub(r.seg.start);
                    let c_start = text::char_for_byte(&r.decoded, rel_s as u32);
                    let c_end = text::char_for_byte(&r.decoded, rel_e as u32);
                    if let Some((x0, x1)) =
                        row_x_span(r, text_rect, hscroll_px, c_start, c_end, 0.0)
                    {
                        let brect = Rect::from_min_max(
                            pos2(x0 - 1.0, ry),
                            pos2(x1 + 1.0, ry + theme::ROW_HEIGHT),
                        );
                        text_painter.rect_stroke(
                            brect,
                            2.0,
                            Stroke::new(1.0, theme::accent().gamma_multiply(0.8)),
                            egui::StrokeKind::Inside,
                        );
                    }
                }
            }
            if line_numbers {
                match r.mark {
                    GutterMark::Number(n, ex) => {
                        let (label, color) = match ex {
                            Exactness::Exact => (n.to_string(), theme::muted()),
                            Exactness::Estimated => (format!("~{n}"), theme::muted_dim()),
                        };
                        painter.text(
                            pos2(snap::snap(gutter_right, ppp), ry + theme::ROW_HEIGHT * 0.5),
                            Align2::RIGHT_CENTER,
                            label,
                            font.clone(),
                            color,
                        );
                    }
                    GutterMark::Continuation => {
                        painter.text(
                            pos2(snap::snap(gutter_right, ppp), ry + theme::ROW_HEIGHT * 0.5),
                            Align2::RIGHT_CENTER,
                            "\u{203A}",
                            font.clone(),
                            theme::muted(),
                        );
                        let cell_rect = Rect::from_min_size(
                            pos2(rect.left(), ry),
                            vec2(gutter_w, theme::ROW_HEIGHT),
                        );
                        if hover_pos.is_some_and(|p| cell_rect.contains(p)) {
                            let chars = r.decoded.char_count();
                            egui::Tooltip::always_open(
                                ui.ctx().clone(),
                                ui.layer_id(),
                                ui.scope_id().with(("cont_tip", r.seg.start)),
                                egui::PopupAnchor::Pointer,
                            )
                            .show(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "Long line continued ({chars} chars/row)"
                                    ))
                                    .size(12.0),
                                );
                            });
                        }
                    }
                    GutterMark::Blank => {}
                }
            }
            idx += 1;
        }

        // Paint the segment's galley once, shifted up by `seg_start_row_in_seg * ROW_HEIGHT`
        // and clipped vertically to the rows of this segment that are in view.
        let vis_count = idx - seg_start_idx;
        let seg_clip = Rect::from_min_max(
            pos2(text_rect.left(), y),
            pos2(
                text_rect.right(),
                (y + vis_count as f32 * theme::ROW_HEIGHT).min(text_rect.bottom()),
            ),
        );
        let seg_painter = text_painter.with_clip_rect(seg_clip);
        let gx = snap::snap(text_rect.left() - hscroll_px, ppp);
        let gy = snap::snap(y - seg_start_row_in_seg as f32 * theme::ROW_HEIGHT, ppp);
        seg_painter.galley(pos2(gx, gy), Arc::clone(&first.galley), theme::text());
    }
    painted_rows
}

/// Bytes from `anchor` through the rows painted whole. `rows` holds one extra
/// row decoded below the viewport for smooth scrolling.
fn whole_row_bytes(rows: &[VisibleRow], painted: usize, anchor: u64) -> u64 {
    if let Some(next) = rows.get(painted) {
        next.row_start.saturating_sub(anchor)
    } else if let Some(last) = rows.last() {
        last.row_end.saturating_sub(anchor)
    } else {
        0
    }
}

/// Screen-space `(x0, x1)` of the display chars `c_start..c_end` on this row,
/// clipped to the row. `pad` widens the right edge (selection tails).
fn row_x_span(
    row: &VisibleRow,
    text_rect: Rect,
    hscroll_px: f32,
    c_start: usize,
    c_end: usize,
    pad: f32,
) -> Option<(f32, f32)> {
    let placed = row.galley.rows.get(row.row_in_seg)?;
    let mut row_first_c = 0usize;
    for prev in row.galley.rows.iter().take(row.row_in_seg) {
        let c: usize = prev.row.char_count_excluding_newline().into();
        row_first_c += c;
    }
    let row_len: usize = placed.row.char_count_excluding_newline().into();
    let row_end_c = row_first_c + row_len;
    let lo = c_start.max(row_first_c).min(row_end_c) - row_first_c;
    let hi = c_end.max(row_first_c).min(row_end_c) - row_first_c;
    let x0 = text_rect.left() - hscroll_px + placed.row.x_offset(lo.into());
    let x1 = text_rect.left() - hscroll_px + placed.row.x_offset(hi.into()) + pad;
    (x1 > x0).then_some((x0, x1))
}

/// True when the bracket glyph at `range` is fully inside a painted row and
/// the visible text width (including its 1 px outline).
fn bracket_visible(
    rows: &[VisibleRow],
    text_rect: Rect,
    hscroll_px: f32,
    ppp: f32,
    range: &std::ops::Range<u64>,
) -> bool {
    let Some((row_index, row)) = rows
        .iter()
        .enumerate()
        .find(|(_, row)| range.start >= row.row_start && range.start < row.row_end)
    else {
        return false;
    };
    let y = snap::row_y(text_rect.top(), row_index, theme::ROW_HEIGHT, ppp);
    if y < text_rect.top() || y + theme::ROW_HEIGHT > text_rect.bottom() {
        return false;
    }
    let rel_s = range.start.saturating_sub(row.seg.start);
    let rel_e = range.end.min(row.seg.end).saturating_sub(row.seg.start);
    let c_start = text::char_for_byte(&row.decoded, rel_s as u32);
    let c_end = text::char_for_byte(&row.decoded, rel_e as u32);
    let Some((x0, x1)) = row_x_span(row, text_rect, hscroll_px, c_start, c_end, 0.0) else {
        return false;
    };
    x0 >= text_rect.left() && x1 <= text_rect.right()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lineindex::spawn_indexer;
    use crate::source::MemSource;
    use crate::testutil::{XorShift, fixtures};
    use std::time::Duration;

    fn stroke_tops(shapes: &[egui::epaint::ClippedShape], color: egui::Color32) -> Vec<f32> {
        fn visit(shape: &egui::epaint::Shape, color: egui::Color32, out: &mut Vec<f32>) {
            match shape {
                egui::epaint::Shape::Rect(rect)
                    if rect.stroke.color == color && rect.stroke.width > 0.0 =>
                {
                    out.push(rect.rect.top());
                }
                egui::epaint::Shape::Vec(shapes) => {
                    for shape in shapes {
                        visit(shape, color, out);
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in shapes {
            visit(&clipped.shape, color, &mut out);
        }
        out
    }

    /// Rects filled with `fill`, in paint order.
    fn filled_rects(shapes: &[egui::epaint::ClippedShape], fill: egui::Color32) -> Vec<Rect> {
        fn visit(shape: &egui::epaint::Shape, fill: egui::Color32, out: &mut Vec<Rect>) {
            match shape {
                egui::epaint::Shape::Rect(rect) if rect.fill == fill => out.push(rect.rect),
                egui::epaint::Shape::Vec(shapes) => {
                    for shape in shapes {
                        visit(shape, fill, out);
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in shapes {
            visit(&clipped.shape, fill, &mut out);
        }
        out
    }

    fn complete_index(bytes: &[u8]) -> LineIndex {
        let mut idx = LineIndex::new(
            bytes.len() as u64,
            bytes,
            crate::lineindex::NewlineScan::Bytes,
        );
        let job = spawn_indexer(
            1,
            Box::new(MemSource::new(bytes.to_vec())),
            Box::new(|| {}),
            crate::encoding::Encoding::Utf8,
        );
        while let Ok(m) = job.rx.recv_timeout(Duration::from_secs(5)) {
            let (_, stamped) = m.into_parts();
            let Some(data) = stamped.into_value_if(crate::encoding::Encoding::Utf8) else {
                continue;
            };
            let done = matches!(data, crate::lineindex::IndexData::Done { .. });
            idx.apply(&data);
            if done {
                break;
            }
        }
        idx
    }

    #[test]
    fn step_inverse() {
        let mut rng = XorShift::new(4242);
        let wraps = [Some(7usize), Some(80), None];
        for case in 0..50 {
            let data = if case == 0 {
                fixtures::long_line(60_000)
            } else {
                let len = 50 + rng.below(4_000) as usize;
                fixtures::random_text(&mut rng, len, (case % 10) as u32)
            };
            let src = MemSource::new(data);
            let mut lay = MonoLayouter {
                wrap_at: wraps[case % wraps.len()],
            };
            let last = anchor_for_end(&src, &mut lay, 1, Encoding::Utf8).unwrap();
            for _ in 0..10 {
                let off = rng.below(src.len().max(1));
                let a = row_start_of(&src, &mut lay, off, Encoding::Utf8).unwrap();
                let k = 1 + rng.below(40) as i64;
                let fwd = step_rows(&src, &mut lay, a, k, Encoding::Utf8).unwrap();
                if fwd < last {
                    let back = step_rows(&src, &mut lay, fwd, -k, Encoding::Utf8).unwrap();
                    assert_eq!(back, a, "case={case} a={a} k={k} fwd={fwd}");
                }
            }
        }
    }

    #[test]
    fn step_clamps() {
        let src = MemSource::new(b"aa\nbb\ncc".to_vec());
        let mut lay = MonoLayouter { wrap_at: None };
        assert_eq!(step_rows(&src, &mut lay, 0, -1, Encoding::Utf8).unwrap(), 0);
        assert_eq!(
            step_rows(&src, &mut lay, 0, 100, Encoding::Utf8).unwrap(),
            6
        );
        assert_eq!(step_rows(&src, &mut lay, 6, 1, Encoding::Utf8).unwrap(), 6);
    }

    #[test]
    fn end_shows_last_row() {
        let data = fixtures::tiny_lines(30);
        let src = MemSource::new(data);
        let mut lay = MonoLayouter { wrap_at: None };
        let a = anchor_for_end(&src, &mut lay, 10, Encoding::Utf8).unwrap();
        let last = step_rows(&src, &mut lay, a, 9, Encoding::Utf8).unwrap();
        assert_eq!(
            step_rows(&src, &mut lay, last, 1, Encoding::Utf8).unwrap(),
            last
        );

        // Short file stays at 0.
        let short = MemSource::new(b"a\nb\nc".to_vec());
        assert_eq!(
            anchor_for_end(&short, &mut lay, 10, Encoding::Utf8).unwrap(),
            0
        );
    }

    #[test]
    fn row_start_snapping() {
        let src = MemSource::new(b"abcdefghij\nklmnop".to_vec());
        let mut lay = MonoLayouter { wrap_at: Some(4) };
        for off in 0..src.len() {
            let r = row_start_of(&src, &mut lay, off, Encoding::Utf8).unwrap();
            assert!(r <= off);
            assert_eq!(row_start_of(&src, &mut lay, r, Encoding::Utf8).unwrap(), r);
        }
    }

    #[test]
    fn gutter_marks() {
        let mut data = b"a\nbb\n".to_vec();
        data.extend_from_slice(&vec![b'x'; 25_000]);
        data.extend_from_slice(b"\nz");
        let idx = complete_index(&data);
        let src = MemSource::new(data);
        let mut lay = MonoLayouter { wrap_at: Some(7) };

        let mut seg = scroll::segment_at(&src, 0, Encoding::Utf8).unwrap();
        let mut marks = Vec::new();
        let mut line1 = 1u64;
        loop {
            let dec = decode_seg_from_source(&src, &seg, Encoding::Utf8).unwrap();
            let rows = lay.rows(&seg, &dec);
            for (i, _) in rows.iter().enumerate() {
                marks.push(gutter_mark_for_row(&seg, i, line1, &idx));
            }
            if seg.end >= src.len() {
                break;
            }
            if seg.newline_end {
                line1 += 1;
            }
            seg = scroll::segment_at(&src, seg.end, Encoding::Utf8).unwrap();
        }
        assert_eq!(marks[0], GutterMark::Number(1, Exactness::Exact));
        assert_eq!(marks[1], GutterMark::Number(2, Exactness::Exact));
        assert_eq!(marks[2], GutterMark::Number(3, Exactness::Exact));
        assert_eq!(marks[3], GutterMark::Blank);
        assert!(marks.contains(&GutterMark::Continuation));
        assert_eq!(
            *marks.last().unwrap(),
            GutterMark::Number(4, Exactness::Exact)
        );
    }

    #[test]
    fn gutter_cells_monotone() {
        let c1 = gutter_cells(4, (999, Exactness::Estimated));
        assert_eq!(c1, 5);
        let c2 = gutter_cells(c1, (12, Exactness::Exact));
        assert_eq!(c2, 5);
        let c3 = gutter_cells(c2, (123_456, Exactness::Exact));
        assert_eq!(c3, 6);
    }

    #[test]
    fn syntax_colors_reach_the_layout_job() {
        let decoded = crate::text::decode_segment(b"let x = 1;", false);
        let spans = [
            HighlightSpan {
                start: 0,
                end: 3,
                color: egui::Color32::RED,
            },
            HighlightSpan {
                start: 8,
                end: 9,
                color: egui::Color32::GREEN,
            },
        ];
        let job = build_layout_job(
            &decoded,
            FontId::monospace(theme::MONO_SIZE),
            false,
            800.0,
            &spans,
            theme::ThemeMode::Dark,
        );
        assert!(job.sections.len() >= 3);
        assert!(
            job.sections
                .iter()
                .any(|s| s.format.color == egui::Color32::RED)
        );
        assert!(
            job.sections
                .iter()
                .any(|s| s.format.color == egui::Color32::GREEN)
        );
        assert_eq!(job.text, "let x = 1;");
    }

    #[test]
    fn search_snapshot_key_avoids_duplicate_updates() {
        let mut view = TextView::new();
        view.set_search_marks_keyed(
            (7, 9, Some(1), 2),
            vec![SearchMatch { start: 1, end: 2 }],
            Some(1),
        );
        assert_eq!(view.search_marks_key(), Some((7, 9, Some(1), 2)));
        assert_eq!(view.search_marks.len(), 1);
    }

    #[test]
    fn theme_invalidation_keeps_the_frozen_content_buffer() {
        let data = b"alpha\nbeta\ngamma\n".to_vec();
        let idx = complete_index(&data);
        let src = MemSource::new(data);
        let mut view = TextView::new();
        let mut sel = Selection::caret(0);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))),
            ..Default::default()
        };
        let mut full = ctx.run_ui(input, |ui| {
            let cx = TextViewCtx {
                source: &src,
                index: &idx,
                frozen: false,
                keys_blocked: true,
                encoding: Encoding::Utf8,
            };
            let _ = view.show(ui, &cx, &mut sel);
        });
        full.textures_delta.clear();
        let painted = view.last_good.len();
        assert!(painted > 0, "a normal frame caches the visible rows");

        view.invalidate_theme();
        assert_eq!(
            view.last_good.len(),
            painted,
            "frozen views must keep content when the theme changes"
        );
    }

    #[test]
    fn an_encoding_change_rebuilds_the_first_row() {
        // Re-interpreting a document must repaint every row with the new codec,
        // including the one at the top of the viewport.
        let data = b"caf\xc3\xa9 alpha\nbeta\n".to_vec();
        let idx = complete_index(&data);
        let src = MemSource::new(data);
        let mut view = TextView::new();
        let mut sel = Selection::caret(0);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))),
            ..Default::default()
        };
        let mut render = |view: &mut TextView, enc: Encoding| {
            let mut full = ctx.run_ui(input.clone(), |ui| {
                let cx = TextViewCtx {
                    source: &src,
                    index: &idx,
                    frozen: false,
                    keys_blocked: true,
                    encoding: enc,
                };
                let _ = view.show(ui, &cx, &mut sel);
            });
            full.textures_delta.clear();
        };

        render(&mut view, Encoding::Utf8);
        let utf8 = view.last_good.first().expect("row").galley.job.text.clone();
        assert_eq!(utf8, "caf\u{e9} alpha");

        render(&mut view, Encoding::Utf16Le);
        let utf16 = view.last_good.first().expect("row").galley.job.text.clone();
        assert_ne!(utf16, utf8, "the first row must be decoded again");
    }

    #[test]
    fn every_row_of_a_utf16_document_decodes() {
        // UTF-16 lines end with a two-byte code unit. A byte-level split on `0x0A`
        // cuts the CJK unit U+4E0A (`0A 4E` in LE) and shifts every later row, so
        // only the first line decoded correctly. Every row must decode here.
        let text = "id,name\r\n1,上上上,x\r\n2,漢字,y\r\n3,z,w\r\n";
        let data: Vec<u8> = text.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let idx = complete_index(&data);
        let src = MemSource::new(data);
        let mut view = TextView::new();
        let mut sel = Selection::caret(0);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))),
            ..Default::default()
        };
        let mut full = ctx.run_ui(input.clone(), |ui| {
            let cx = TextViewCtx {
                source: &src,
                index: &idx,
                frozen: false,
                keys_blocked: true,
                encoding: Encoding::Utf16Le,
            };
            let _ = view.show(ui, &cx, &mut sel);
        });
        full.textures_delta.clear();
        let rows: Vec<String> = view
            .last_good
            .iter()
            .map(|row| {
                row.galley
                    .job
                    .text
                    .trim_end_matches(['\r', '\n'])
                    .to_owned()
            })
            .collect();
        assert_eq!(rows, vec!["id,name", "1,上上上,x", "2,漢字,y", "3,z,w"]);
    }

    fn painted_texts(shapes: &[egui::epaint::ClippedShape]) -> Vec<String> {
        fn visit(shape: &egui::epaint::Shape, out: &mut Vec<String>) {
            match shape {
                egui::epaint::Shape::Text(text) => out.push(text.galley.text().to_owned()),
                egui::epaint::Shape::Vec(shapes) => {
                    for shape in shapes {
                        visit(shape, out);
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in shapes {
            visit(&clipped.shape, &mut out);
        }
        // The debug codec marker is not a document row.
        out.retain(|text| !text.starts_with("codec: "));
        out
    }

    #[test]
    fn a_read_error_after_a_reinterpret_keeps_the_whole_view() {
        // A file that goes away between two repaints: every read fails, so the
        // view paints the rows it built last. After a re-interpret the whole view
        // must keep the old text. One row must never be newer than its neighbours.
        use std::sync::atomic::{AtomicBool, Ordering};

        struct FlakySource {
            data: Vec<u8>,
            fail: AtomicBool,
        }
        impl TextSource for FlakySource {
            fn len(&self) -> u64 {
                self.data.len() as u64
            }
            fn version(&self) -> u64 {
                0
            }
            fn read_range(&self, start: u64, buf: &mut [u8]) -> Result<(), SourceError> {
                if self.fail.load(Ordering::Relaxed) {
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

        let data = b"caf\xc3\xa9 alpha\nbeta\ngamma\n".to_vec();
        let idx = complete_index(&data);
        let src = FlakySource {
            data,
            fail: AtomicBool::new(false),
        };
        let mut view = TextView::new();
        let mut sel = Selection::caret(0);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))),
            ..Default::default()
        };
        let mut render = |enc: Encoding| {
            let mut shown = None;
            let mut full = ctx.run_ui(input.clone(), |ui| {
                let cx = TextViewCtx {
                    source: &src,
                    index: &idx,
                    frozen: false,
                    keys_blocked: true,
                    encoding: enc,
                };
                shown = Some(view.show(ui, &cx, &mut sel));
            });
            full.textures_delta.clear();
            let rows: Vec<String> = view
                .last_good
                .iter()
                .map(|row| row.galley.job.text.clone())
                .collect();
            (
                shown.expect("frame output"),
                painted_texts(&full.shapes),
                rows,
            )
        };

        let (first, before, rows_before) = render(Encoding::Utf8);
        assert!(first.error.is_none());
        assert_eq!(rows_before, ["caf\u{e9} alpha", "beta", "gamma"]);
        for expected in &rows_before {
            assert!(
                before.iter().any(|text| text == expected),
                "row {expected:?} was not painted: {before:?}"
            );
        }

        src.fail.store(true, Ordering::Relaxed);
        let (second, after, rows_after) = render(Encoding::Utf16Le);
        assert!(
            second.error.is_some(),
            "a failing read must reach the caller"
        );
        assert_eq!(
            rows_after, rows_before,
            "every row keeps the old text, so the whole view stays old"
        );
        assert_eq!(
            after, before,
            "the painted view does not mix old and new rows: {after:?}"
        );
    }

    #[test]
    fn frozen_rows_are_recolored_for_a_new_theme() {
        let data = b"alpha\nbeta\n".to_vec();
        let idx = complete_index(&data);
        let src = MemSource::new(data);
        let mut view = TextView::new();
        let mut sel = Selection::caret(0);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))),
            ..Default::default()
        };
        let mut full = ctx.run_ui(input.clone(), |ui| {
            let cx = TextViewCtx {
                source: &src,
                index: &idx,
                frozen: false,
                keys_blocked: true,
                encoding: Encoding::Utf8,
            };
            let _ = view.show(ui, &cx, &mut sel);
        });
        full.textures_delta.clear();
        assert!(!view.last_good.is_empty());

        let mut full = ctx.run_ui(input, |ui| {
            view.recolor_frozen(ui, 700.0, theme::ThemeMode::Light);
        });
        full.textures_delta.clear();

        assert_eq!(view.theme_mode, Some(theme::ThemeMode::Light));
        let row = view.last_good.first().expect("cached row");
        let section = row.galley.job.sections.first().expect("text section");
        assert_eq!(
            section.format.color,
            theme::palette_for(theme::ThemeMode::Light).text
        );
    }

    #[test]
    fn selected_word_occurrences_and_bracket_pair_are_computed_from_the_viewport() {
        // "(alpha) beta alpha x alpha": selecting the first word puts the caret
        // on ')' so the same frame must also resolve the enclosing pair.
        let data = b"(alpha) beta alpha x alpha".to_vec();
        let idx = complete_index(&data);
        let src = MemSource::new(data);
        let mut view = TextView::new();
        let mut sel = Selection { anchor: 1, head: 6 };
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))),
            ..Default::default()
        };
        let mut full = ctx.run_ui(input, |ui| {
            let cx = TextViewCtx {
                source: &src,
                index: &idx,
                frozen: false,
                keys_blocked: true,
                encoding: Encoding::Utf8,
            };
            let out = view.show(ui, &cx, &mut sel);
            assert!(out.error.is_none());
        });
        full.textures_delta.clear();

        assert_eq!(view.deco.occurrences, vec![1..6, 13..18, 21..26]);
        assert_eq!(view.deco.brackets, vec![0..1, 6..7]);
    }

    #[test]
    fn occurrence_across_a_hard_split_paints_on_both_rows() {
        // One 10004-byte line: the cap splits it at 10000, so "alpha" at
        // 9998..10003 is cut as "al" + "pha" over two segments. Selecting it
        // must tint the tail on the last row of the first segment and the head
        // on the first row of the second, each clipped to its own row.
        let mut data = vec![b'x'; 9998];
        data.extend_from_slice(b"alpha\n");
        let idx = complete_index(&data);
        let src = MemSource::new(data);
        let mut view = TextView::new();
        // Start on the row that holds the cut so both halves are visible.
        view.anchor = 9998;
        let mut sel = Selection {
            anchor: 9998,
            head: 10003,
        };
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))),
            ..Default::default()
        };
        let mut full = ctx.run_ui(input, |ui| {
            let cx = TextViewCtx {
                source: &src,
                index: &idx,
                frozen: false,
                keys_blocked: true,
                encoding: Encoding::Utf8,
            };
            let out = view.show(ui, &cx, &mut sel);
            assert!(out.error.is_none());
        });
        let halves = filled_rects(&full.shapes, theme::occurrence_fill());
        full.textures_delta.clear();

        assert_eq!(view.deco.occurrences, vec![9998..10003]);
        assert_eq!(halves.len(), 2, "one tint per row: {halves:?}");
        let (upper, lower) = (halves[0], halves[1]);
        assert!(
            (lower.top() - upper.top() - theme::ROW_HEIGHT).abs() < 1.0,
            "halves land on adjacent rows: {halves:?}"
        );
        assert!(
            upper.left() > lower.left(),
            "the tail paints at the end of its row: {halves:?}"
        );
        assert!(
            (upper.width() * 3.0 - lower.width() * 2.0).abs() < 1.5,
            "two chars above, three below: {halves:?}"
        );
    }

    #[test]
    fn search_match_across_a_hard_split_paints_on_both_rows() {
        // Same split as the occurrence test: a find match at 9998..10003 is
        // cut as "al" + "pha" over two segments. `char_for_byte` stops at the
        // row's end and `row_x_span` cuts the span to the row, so the match
        // must paint its tail and its head on their own rows.
        let mut data = vec![b'x'; 9998];
        data.extend_from_slice(b"alpha\n");
        let idx = complete_index(&data);
        let src = MemSource::new(data);
        let mut view = TextView::new();
        view.anchor = 9998;
        view.set_search_marks(
            vec![SearchMatch {
                start: 9998,
                end: 10003,
            }],
            None,
        );
        let mut sel = Selection::caret(9998);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))),
            ..Default::default()
        };
        let mut full = ctx.run_ui(input, |ui| {
            let cx = TextViewCtx {
                source: &src,
                index: &idx,
                frozen: false,
                keys_blocked: true,
                encoding: Encoding::Utf8,
            };
            let out = view.show(ui, &cx, &mut sel);
            assert!(out.error.is_none());
        });
        let halves = filled_rects(&full.shapes, theme::search_inactive_fill());
        full.textures_delta.clear();

        assert_eq!(halves.len(), 2, "one match fill per row: {halves:?}");
        let (upper, lower) = (halves[0], halves[1]);
        assert!(
            (lower.top() - upper.top() - theme::ROW_HEIGHT).abs() < 1.0,
            "halves land on adjacent rows: {halves:?}"
        );
        assert!(
            upper.left() > lower.left(),
            "the tail paints at the end of its row: {halves:?}"
        );
        assert!(
            (upper.width() * 3.0 - lower.width() * 2.0).abs() < 1.5,
            "two chars above, three below: {halves:?}"
        );
    }

    #[test]
    fn visible_rows_counts_only_whole_rows() {
        // 613 px holds whole rows plus a remainder. Counting the remainder as a
        // row makes Ctrl+End reserve one row too few, so the last row lands
        // half below the fold.
        let data = b"one\ntwo\nthree\n".to_vec();
        let idx = complete_index(&data);
        let src = MemSource::new(data);
        let mut view = TextView::new();
        let mut sel = Selection::caret(0);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 613.0))),
            ..Default::default()
        };
        let mut full = ctx.run_ui(input, |ui| {
            let cx = TextViewCtx {
                source: &src,
                index: &idx,
                frozen: false,
                keys_blocked: true,
                encoding: Encoding::Utf8,
            };
            let out = view.show(ui, &cx, &mut sel);
            assert!(out.error.is_none());
        });
        full.textures_delta.clear();

        assert_eq!(
            view.visible_rows,
            (613.0 / theme::ROW_HEIGHT).floor() as usize
        );
    }

    #[test]
    fn scrollbar_reports_only_the_rows_painted_whole() {
        // 613 px holds whole rows plus a remainder, so one more row is decoded
        // below the fold for smooth scrolling. That row is not on screen and
        // must not count as visible.
        let data = fixtures::tiny_lines(400);
        let len = data.len() as u64;
        let idx = complete_index(&data);
        let src = MemSource::new(data);
        let mut view = TextView::new();
        let mut sel = Selection::caret(0);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 613.0))),
            ..Default::default()
        };
        let mut out = None;
        let mut full = ctx.run_ui(input, |ui| {
            let cx = TextViewCtx {
                source: &src,
                index: &idx,
                frozen: false,
                keys_blocked: true,
                encoding: Encoding::Utf8,
            };
            let shown = view.show(ui, &cx, &mut sel);
            assert!(shown.error.is_none());
            out = Some((shown.top, shown.visible_bytes));
        });
        full.textures_delta.clear();

        let (top, visible) = out.expect("frame ran");
        let (_, end) = view.visible_row_bounds().expect("painted rows");
        assert!(end < len, "the end starts below the fold: {end}");
        assert_eq!(visible, end - top, "only whole rows count as visible");
    }

    #[test]
    fn ensure_caret_visible_scrolls_to_the_last_row() {
        // The demo shape: 9998 x, "alpha" across the split, 97 y, "alpha\n".
        // With the caret at the very end, the row that holds it must enter the
        // painted rows, not stay in the extra row decoded below the fold.
        let mut data = vec![b'x'; 9998];
        data.extend_from_slice(b"alpha");
        data.extend(std::iter::repeat_n(b'y', 97));
        data.extend_from_slice(b"alpha\n");
        let len = data.len() as u64;
        let idx = complete_index(&data);
        let src = MemSource::new(data);
        let mut view = TextView::new();
        let mut sel = Selection::caret(0);
        let ctx = egui::Context::default();
        let input = || egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))),
            ..Default::default()
        };
        let run = |view: &mut TextView, sel: &mut Selection| {
            let mut full = ctx.run_ui(input(), |ui| {
                let cx = TextViewCtx {
                    source: &src,
                    index: &idx,
                    frozen: false,
                    keys_blocked: true,
                    encoding: Encoding::Utf8,
                };
                let out = view.show(ui, &cx, sel);
                assert!(out.error.is_none());
            });
            full.textures_delta.clear();
        };

        run(&mut view, &mut sel);
        let (_, top_end) = view.visible_row_bounds().expect("painted rows");
        assert!(top_end < len, "the end starts below the fold: {top_end}");

        view.ensure_caret_visible(&src, len).expect("jump");
        run(&mut view, &mut sel);
        let (_, end) = view.visible_row_bounds().expect("painted rows");
        assert_eq!(end, len, "the last row must be on screen");
    }

    #[test]
    fn visible_row_bounds_cover_the_painted_rows() {
        // Four rows fit the frame, so the whole file is on screen and the
        // bounds run from the first row to the end of the last one.
        let data = b"one\ntwo\nthree\n".to_vec();
        let idx = complete_index(&data);
        let src = MemSource::new(data.clone());
        let mut view = TextView::new();
        let mut sel = Selection::caret(0);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))),
            ..Default::default()
        };
        let mut full = ctx.run_ui(input, |ui| {
            let cx = TextViewCtx {
                source: &src,
                index: &idx,
                frozen: false,
                keys_blocked: true,
                encoding: Encoding::Utf8,
            };
            let out = view.show(ui, &cx, &mut sel);
            assert!(out.error.is_none());
        });
        full.textures_delta.clear();

        assert_eq!(view.visible_row_bounds(), Some((0, data.len() as u64)));
    }

    #[test]
    fn bracket_pair_across_visible_lines_is_highlighted() {
        // The open brace is on the first line and its partner on the third;
        // both are visible, so the pair must cross segment boundaries.
        let data = b"{\nx\n}\n".to_vec();
        let idx = complete_index(&data);
        let src = MemSource::new(data);
        let mut view = TextView::new();
        let mut sel = Selection::caret(0);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))),
            ..Default::default()
        };
        let mut full = ctx.run_ui(input, |ui| {
            let cx = TextViewCtx {
                source: &src,
                index: &idx,
                frozen: false,
                keys_blocked: true,
                encoding: Encoding::Utf8,
            };
            let out = view.show(ui, &cx, &mut sel);
            assert!(out.error.is_none());
        });
        let bracket_strokes = stroke_tops(&full.shapes, theme::accent().gamma_multiply(0.8));
        full.textures_delta.clear();

        assert_eq!(view.deco.brackets, vec![0..1, 4..5]);
        assert_eq!(
            bracket_strokes.len(),
            2,
            "one outline per bracket: {bracket_strokes:?}"
        );
        assert!(
            (bracket_strokes[1] - bracket_strokes[0] - 2.0 * theme::ROW_HEIGHT).abs() < 1.0,
            "outlines land on different visible rows: {bracket_strokes:?}"
        );
    }

    #[test]
    fn bracket_pair_with_a_hidden_partner_is_not_partially_highlighted() {
        // One row fits; the second row is decoded for scrolling but clipped.
        // The pair must be rejected entirely, not outline only the visible `{`.
        let data = b"{\n}\n".to_vec();
        let idx = complete_index(&data);
        let src = MemSource::new(data);
        let mut view = TextView::new();
        let mut sel = Selection::caret(0);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(800.0, theme::ROW_HEIGHT),
            )),
            ..Default::default()
        };
        let mut full = ctx.run_ui(input, |ui| {
            let cx = TextViewCtx {
                source: &src,
                index: &idx,
                frozen: false,
                keys_blocked: true,
                encoding: Encoding::Utf8,
            };
            let out = view.show(ui, &cx, &mut sel);
            assert!(out.error.is_none());
        });
        let strokes = stroke_tops(&full.shapes, theme::accent().gamma_multiply(0.8));
        full.textures_delta.clear();

        assert!(view.deco.brackets.is_empty());
        assert!(strokes.is_empty(), "no half-pair outline: {strokes:?}");
    }

    #[test]
    fn bracket_pair_with_horizontally_hidden_partner_is_not_partially_highlighted() {
        let mut data = b"{".to_vec();
        data.extend(std::iter::repeat_n(b' ', 200));
        data.push(b'}');
        let idx = complete_index(&data);
        let src = MemSource::new(data);
        let mut view = TextView::new();
        view.wrap = false;
        let mut sel = Selection::caret(0);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(300.0, 200.0))),
            ..Default::default()
        };
        let mut full = ctx.run_ui(input, |ui| {
            let cx = TextViewCtx {
                source: &src,
                index: &idx,
                frozen: false,
                keys_blocked: true,
                encoding: Encoding::Utf8,
            };
            let out = view.show(ui, &cx, &mut sel);
            assert!(out.error.is_none());
        });
        let strokes = stroke_tops(&full.shapes, theme::accent().gamma_multiply(0.8));
        full.textures_delta.clear();

        // The `{` is visible, but `}` is far to the right. Neither should get
        // an outline unless both endpoints are on screen.
        assert!(strokes.is_empty(), "no half-pair outline: {strokes:?}");
    }

    #[cfg(feature = "syntax")]
    #[test]
    fn huge_file_skips_highlighting_with_a_notice() {
        let bytes: Vec<u8> = b"x\n"
            .iter()
            .copied()
            .cycle()
            .take(crate::syntax::MAX_HIGHLIGHT_BYTES as usize + 2)
            .collect();
        let idx = LineIndex::new(
            bytes.len() as u64,
            &bytes[..65_536],
            crate::lineindex::NewlineScan::Bytes,
        );
        let src = MemSource::new(bytes);
        let mut view = TextView::new();
        view.set_language_hint(Some("rs"));
        let mut sel = Selection::caret(0);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))),
            ..Default::default()
        };
        let mut notice = None;
        let mut full = ctx.run_ui(input, |ui| {
            let cx = TextViewCtx {
                source: &src,
                index: &idx,
                frozen: false,
                keys_blocked: false,
                encoding: Encoding::Utf8,
            };
            notice = view.show(ui, &cx, &mut sel).notice;
        });
        full.textures_delta.clear();
        assert_eq!(
            notice,
            Some("Syntax highlighting is off for very large files")
        );
    }

    #[cfg(feature = "syntax")]
    #[test]
    fn long_line_skips_highlighting_with_a_notice() {
        let mut bytes: Vec<u8> = vec![b'x'; crate::syntax::MAX_LINE_CHARS + 1];
        bytes.push(b'\n');
        let idx = LineIndex::new(
            bytes.len() as u64,
            &bytes,
            crate::lineindex::NewlineScan::Bytes,
        );
        let src = MemSource::new(bytes);
        let mut view = TextView::new();
        view.set_language_hint(Some("rs"));
        let mut sel = Selection::caret(0);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))),
            ..Default::default()
        };
        let mut notice = None;
        let mut full = ctx.run_ui(input, |ui| {
            let cx = TextViewCtx {
                source: &src,
                index: &idx,
                frozen: false,
                keys_blocked: false,
                encoding: Encoding::Utf8,
            };
            notice = view.show(ui, &cx, &mut sel).notice;
        });
        full.textures_delta.clear();
        assert_eq!(
            notice,
            Some("Syntax highlighting is off for very long lines")
        );
    }

    #[test]
    fn egui_smoke() {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))),
            ..Default::default()
        };

        // (a) CJK lines
        let cjk = fixtures::cjk_lines(200);
        let idx = complete_index(&cjk);
        let src = MemSource::new(cjk);
        let mut view = TextView::new();
        let mut sel = Selection::caret(0);
        let mut out_top = 1;
        let mut out_vis = 0;
        for _ in 0..2 {
            let mut full = ctx.run_ui(input.clone(), |ui| {
                let cx = TextViewCtx {
                    source: &src,
                    index: &idx,
                    frozen: false,
                    keys_blocked: false,
                    encoding: Encoding::Utf8,
                };
                let out = view.show(ui, &cx, &mut sel);
                assert!(out.error.is_none());
                out_top = out.top;
                out_vis = out.visible_bytes;
            });
            full.textures_delta.clear();
        }
        assert_eq!(out_top, 0);
        assert!(out_vis > 0);

        // (b) 3 MB single line with wrap off: reads < 1 MB in a frame
        let long = fixtures::long_line(3_000_000);
        let idx_l = LineIndex::new(
            long.len() as u64,
            &long[..65_536],
            crate::lineindex::NewlineScan::Bytes,
        );
        let src_l = MemSource::new(long);
        let mut view_l = TextView::new();
        view_l.wrap = false;
        for frame in 0..2 {
            if frame == 1 {
                src_l.reset_counter();
            }
            let mut full = ctx.run_ui(input.clone(), |ui| {
                let cx = TextViewCtx {
                    source: &src_l,
                    index: &idx_l,
                    frozen: false,
                    keys_blocked: false,
                    encoding: Encoding::Utf8,
                };
                let out = view_l.show(ui, &cx, &mut sel);
                assert!(out.error.is_none());
                assert_eq!(out.top, 0);
                assert!(out.visible_bytes > 0);
            });
            full.textures_delta.clear();
        }
        // Second frame hits the layout cache (well under 1 MB).
        assert!(
            src_l.bytes_read() < 1024 * 1024,
            "read {} bytes",
            src_l.bytes_read()
        );

        // (c) Empty source
        let empty = MemSource::new(Vec::new());
        let idx_e = LineIndex::new(0, &[], crate::lineindex::NewlineScan::Bytes);
        let mut view_e = TextView::new();
        for _ in 0..2 {
            let mut full = ctx.run_ui(input.clone(), |ui| {
                let cx = TextViewCtx {
                    source: &empty,
                    index: &idx_e,
                    frozen: false,
                    keys_blocked: false,
                    encoding: Encoding::Utf8,
                };
                let out = view_e.show(ui, &cx, &mut sel);
                assert!(out.error.is_none());
                assert_eq!(out.top, 0);
                assert_eq!(out.visible_bytes, 0);
            });
            full.textures_delta.clear();
        }
    }

    #[test]
    fn word_and_triple_select_and_click_hit_test() {
        let data = b"hello world_123\nsecond line\n".to_vec();
        let idx = complete_index(&data);
        let src = MemSource::new(data);
        let mut view = TextView::new();

        // Word select on 'w' in "world_123"
        assert_eq!(view.handle_word_select(&src, 6).unwrap(), 6..15);
        // Triple-click selects the entire paragraph including '\n'
        assert_eq!(view.handle_triple_select(&src, 6).unwrap(), 0..16);
        assert_eq!(view.handle_triple_select(&src, 18).unwrap(), 16..28);

        // Render one frame so last_good is populated, then click hit-test.
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))),
            ..Default::default()
        };
        let mut sel = Selection { anchor: 0, head: 5 };
        let mut full = ctx.run_ui(input, |ui| {
            let cx = TextViewCtx {
                source: &src,
                index: &idx,
                frozen: false,
                keys_blocked: false,
                encoding: Encoding::Utf8,
            };
            let _ = view.show(ui, &cx, &mut sel);
        });
        full.textures_delta.clear();

        let cx = TextViewCtx {
            source: &src,
            index: &idx,
            frozen: false,
            keys_blocked: false,
            encoding: Encoding::Utf8,
        };
        let text_rect = Rect::from_min_size(pos2(80.0, 0.0), vec2(700.0, 600.0));
        let b0 = view.handle_click(&cx, text_rect, pos2(80.0, 5.0));
        assert_eq!(b0, 0);
        let b_row2 = view.handle_click(&cx, text_rect, pos2(80.0, 25.0));
        assert_eq!(b_row2, 16);
        let b_past = view.handle_click(&cx, text_rect, pos2(80.0, 400.0));
        assert_eq!(b_past, src.len());

        let before = view.scroll_epoch;
        view.increment_scroll_epoch();
        assert_eq!(view.scroll_epoch, before + 1);

        // Caret position lookup on visible rows.
        let p0 = view.caret_screen_pos(text_rect, 0, 1.0).unwrap();
        let p5 = view.caret_screen_pos(text_rect, 5, 1.0).unwrap();
        assert!(p5.x > p0.x);
        assert_eq!(p5.y, p0.y);
        let p_row2 = view.caret_screen_pos(text_rect, 16, 1.0).unwrap();
        assert!(p_row2.y > p0.y);
    }

    #[test]
    fn tail_bottom_tracking_scrolls_to_the_last_segment() {
        let bytes: Vec<u8> = (0..200)
            .flat_map(|i| format!("line {i}\n").into_bytes())
            .collect();
        let src = MemSource::new(bytes);
        let mut view = TextView::new();
        assert!(view.is_at_bottom());
        view.jump_to(&src, 0).unwrap();
        view.scroll_to_end(&src).unwrap();
        assert!(view.is_at_bottom());
        assert!(view.top() > 0, "moved to the last segment");
    }
}
