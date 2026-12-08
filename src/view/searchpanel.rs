//! Bottom Find/Replace panel and per-tab search state (SRCH-01/02/03/04/05).
//!
//! The search engine in [`crate::search`] streams exact file-byte offsets. This
//! module keeps that stream bounded, renders only the visible result rows, and
//! exposes pure helpers for navigation and result maintenance so the app can
//! wire them without duplicating the state machine.

use crate::encoding::{self, Encoding};
use crate::lineindex::{Exactness, LineIndex};
use crate::search::{CompiledQuery, SearchJob, SearchMatch, SearchMsg, SearchOptions};
use crate::selection::Selection;
use crate::source::{TextSource, read_clamped};
use crate::theme;
use eframe::egui::{self, Align, Layout, RichText};
use std::time::{Duration, Instant};

/// Hard cap on stored rows. Matching continues past this so the true count is
/// still reported in [`SearchState::total`].
pub const RESULT_CAP: usize = 50_000;

/// Wait after a query edit before restarting the scan, so typing in a huge file
/// does not start one whole-file worker per keystroke.
pub const QUERY_DEBOUNCE: Duration = Duration::from_millis(180);

/// Per-tab Find/Replace state. The worker handle lives here so a tab switch or
/// close cancels only that tab's scan.
pub struct SearchState {
    pub open: bool,
    pub replace_open: bool,
    pub query: String,
    pub replacement: String,
    pub options: SearchOptions,
    pub results: Vec<SearchMatch>,
    /// True number of matches seen by the worker (not capped by `RESULT_CAP`).
    pub total: u64,
    pub truncated: bool,
    pub running: bool,
    pub error: Option<String>,
    pub active: Option<usize>,
    /// Incremented whenever the query/options change; stale worker batches are
    /// discarded before they can touch the result list.
    pub generation: u64,
    /// Buffer version captured when the scan started; a mismatch means the
    /// document was edited outside replace and the rows are stale.
    pub started_version: Option<u64>,
    pub focus_query: bool,
    pub height: f32,
    pub job: Option<SearchJob>,
    /// Query compiled for the current result set (used by replace-current).
    pub compiled: Option<CompiledQuery>,
    pub scanned: u64,
    pub scan_total: u64,
    /// True after a wrap until the search/caret changes again, so the
    /// "Wrapped" notice is shown once per wrap sequence.
    pub wrapped_notice: bool,
    /// Deadline for a debounced restart after a query edit; `None` when no
    /// restart is pending.
    pub pending_restart: Option<Instant>,
}

impl Default for SearchState {
    fn default() -> Self {
        Self {
            open: false,
            replace_open: false,
            query: String::new(),
            replacement: String::new(),
            options: SearchOptions::default(),
            results: Vec::new(),
            total: 0,
            truncated: false,
            running: false,
            error: None,
            active: None,
            generation: 0,
            started_version: None,
            focus_query: false,
            height: 180.0,
            job: None,
            compiled: None,
            scanned: 0,
            scan_total: 0,
            wrapped_notice: false,
            pending_restart: None,
        }
    }
}

impl SearchState {
    pub fn open_find(&mut self, replace: bool) {
        let was_open = self.open;
        self.open = true;
        self.replace_open = replace || (was_open && self.replace_open);
        self.focus_query = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.focus_query = false;
        self.pending_restart = None;
    }

    /// Schedules a restart after [`QUERY_DEBOUNCE`] and returns how long the UI
    /// should wait. The running scan is cancelled now, so typing never leaves
    /// several workers reading the same huge file.
    pub fn schedule_restart(&mut self) -> Duration {
        self.cancel_running();
        self.pending_restart = Some(Instant::now() + QUERY_DEBOUNCE);
        QUERY_DEBOUNCE
    }

    /// True once the debounce window elapsed; clears the deadline.
    pub fn take_due_restart(&mut self, now: Instant) -> bool {
        if self.pending_restart.is_some_and(|deadline| now >= deadline) {
            self.pending_restart = None;
            return true;
        }
        false
    }

    /// Time left before a pending restart is due.
    pub fn restart_wait(&self, now: Instant) -> Option<Duration> {
        self.pending_restart
            .map(|deadline| deadline.saturating_duration_since(now))
    }

    /// Drops a pending restart without running it; true if one existed.
    pub fn flush_restart(&mut self) -> bool {
        self.pending_restart.take().is_some()
    }

    /// Clears the current result set and starts a new generation. The caller
    /// compiles and spawns the worker for the returned generation.
    pub fn query_changed(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.clear_results();
        self.generation
    }

    /// Prepares the state for a worker started with `generation`.
    pub fn begin(&mut self, generation: u64, version: u64) {
        self.cancel_running();
        self.pending_restart = None;
        self.generation = generation;
        self.running = true;
        self.started_version = Some(version);
        self.results.clear();
        self.total = 0;
        self.truncated = false;
        self.error = None;
        self.active = None;
        self.scanned = 0;
        self.scan_total = 0;
        self.wrapped_notice = false;
    }

    /// Stops the worker without blocking and keeps matches already found.
    pub fn cancel_running(&mut self) {
        if let Some(job) = self.job.take() {
            job.cancel();
        }
        self.running = false;
    }

    /// Drops everything derived from the current query/document snapshot.
    pub fn clear_results(&mut self) {
        self.cancel_running();
        self.results.clear();
        self.total = 0;
        self.truncated = false;
        self.active = None;
        self.started_version = None;
        self.error = None;
        self.scanned = 0;
        self.scan_total = 0;
        self.wrapped_notice = false;
    }

    /// Handles one worker message. Returns true when the UI should repaint.
    pub fn on_msg(&mut self, msg: SearchMsg) -> bool {
        let generation = match &msg {
            SearchMsg::Batch { generation, .. }
            | SearchMsg::Progress { generation, .. }
            | SearchMsg::Done { generation, .. }
            | SearchMsg::Cancelled { generation, .. }
            | SearchMsg::Error { generation, .. } => *generation,
        };
        if generation != self.generation {
            return false;
        }
        match msg {
            SearchMsg::Batch { matches, .. } => {
                let room = RESULT_CAP.saturating_sub(self.results.len());
                if room > 0 {
                    self.results.extend(matches.into_iter().take(room));
                }
                if self.results.len() >= RESULT_CAP {
                    self.truncated = true;
                }
                // The authoritative count arrives in Progress/Done; keep the
                // lower bound visible until then.
                self.total = self.total.max(self.results.len() as u64);
                true
            }
            SearchMsg::Progress {
                scanned,
                total,
                matches,
                truncated,
                ..
            } => {
                self.scanned = scanned.min(total);
                self.scan_total = total;
                self.total = matches;
                self.truncated |= truncated;
                true
            }
            SearchMsg::Done {
                matches,
                stored,
                truncated,
                ..
            } => {
                self.total = matches.max(stored);
                self.truncated |= truncated;
                self.running = false;
                self.scanned = self.scan_total;
                true
            }
            SearchMsg::Cancelled { matches, .. } => {
                self.total = self.total.max(matches);
                self.running = false;
                true
            }
            SearchMsg::Error { message, .. } => {
                self.error = Some(message);
                self.running = false;
                true
            }
        }
    }

    /// True when the document changed after this result set was captured.
    pub fn barrier_for(&self, doc_version: u64) -> bool {
        self.started_version.is_some_and(|v| v != doc_version)
    }

    pub fn status_text(&self) -> Option<String> {
        if !self.open || self.query.is_empty() {
            return None;
        }
        if self.error.is_some() {
            return None;
        }
        let n = self.total.max(self.results.len() as u64);
        if self.running {
            let pct = self
                .scanned
                .saturating_mul(100)
                .checked_div(self.scan_total)
                .unwrap_or(0);
            return Some(format!("Searching {}% \u{b7} {} matches", pct.min(100), n));
        }
        if self.truncated {
            return Some(format!("{RESULT_CAP}+ matches \u{2014} refine your search"));
        }
        if n == 0 {
            Some("No matches".to_owned())
        } else {
            Some(format!("{n} matches"))
        }
    }

    pub fn note_wrap(&mut self) -> bool {
        if self.wrapped_notice {
            false
        } else {
            self.wrapped_notice = true;
            true
        }
    }

    pub fn reset_wrap(&mut self) {
        self.wrapped_notice = false;
    }
}

/// First match at or after `caret`, else the first match (wrap).
pub fn next_index(results: &[SearchMatch], caret: u64) -> Option<usize> {
    if results.is_empty() {
        return None;
    }
    results.iter().position(|m| m.start >= caret).or(Some(0))
}

/// Last match starting before `caret`, else the last match (wrap).
pub fn prev_index(results: &[SearchMatch], caret: u64) -> Option<usize> {
    if results.is_empty() {
        return None;
    }
    results
        .iter()
        .rposition(|m| m.start < caret)
        .or(Some(results.len() - 1))
}

/// Navigation result: index plus whether the search wrapped.
pub fn nav_index(results: &[SearchMatch], caret: u64, forward: bool) -> (Option<usize>, bool) {
    if forward {
        match results.iter().position(|m| m.start >= caret) {
            Some(i) => (Some(i), false),
            None => (results.first().map(|_| 0), !results.is_empty()),
        }
    } else {
        match results.iter().rposition(|m| m.start < caret) {
            Some(i) => (Some(i), false),
            None => (
                results.last().map(|_| results.len() - 1),
                !results.is_empty(),
            ),
        }
    }
}

/// Index of the match exactly under `sel`; for a collapsed caret, the match
/// containing it. Exact range equality wins over containment.
pub fn match_at(results: &[SearchMatch], sel: Selection) -> Option<usize> {
    let range = sel.range();
    if !sel.is_empty()
        && let Some(i) = results
            .iter()
            .position(|m| m.start == range.start && m.end == range.end)
    {
        return Some(i);
    }
    let caret = sel.head;
    results
        .iter()
        .position(|m| m.start <= caret && caret <= m.end)
        .or_else(|| {
            (!sel.is_empty())
                .then(|| {
                    results.iter().position(|m| {
                        m.start <= range.start && range.end <= m.end && m.start < m.end
                    })
                })
                .flatten()
        })
}

/// Shifts every result after a single replacement by `delta`, dropping rows
/// that no longer describe a valid range. Call after removing the replaced row.
pub fn shift_results_after(results: &mut Vec<SearchMatch>, at: u64, delta: i128) {
    results.retain_mut(|m| {
        if m.start < at {
            return true;
        }
        let start = m.start as i128 + delta;
        let end = m.end as i128 + delta;
        if start < 0 || end < start {
            return false;
        }
        m.start = start as u64;
        m.end = end as u64;
        true
    });
}

/// Context needed to render visible result rows and decide replace gating.
pub struct SearchPanelCtx<'a> {
    pub source: &'a dyn TextSource,
    pub index: &'a LineIndex,
    pub encoding: Encoding,
    pub doc_len: u64,
    pub can_replace: bool,
    pub can_replace_all: bool,
    pub disabled_reason: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchAction {
    None,
    Close,
    FindNext,
    FindPrev,
    ReplaceOne,
    ReplaceAll,
    JumpTo(u64),
    QueryEdited,
    ReplacementEdited,
    OpenReplace,
    ToggleCase,
    ToggleWholeWord,
    ToggleRegex,
}

fn compact_snippet(text: &str, max_chars: usize) -> String {
    let one_line: String = text
        .chars()
        .map(|c| {
            if c == '\n' || c == '\r' || c == '\t' {
                ' '
            } else {
                c
            }
        })
        .collect();
    let count = one_line.chars().count();
    if count <= max_chars {
        return one_line;
    }
    let keep = max_chars.saturating_sub(1);
    let left = keep / 2;
    let right = keep - left;
    let head: String = one_line.chars().take(left).collect();
    let tail: String = one_line.chars().skip(count - right).collect();
    format!("{head}\u{2026}{tail}")
}

/// Formats one result row from a bounded read of its line prefix.
pub fn result_label(ctx: &SearchPanelCtx<'_>, m: SearchMatch) -> String {
    let (line, exact) = ctx
        .index
        .line_of(ctx.source, m.start)
        .unwrap_or((0, Exactness::Estimated));
    let line_start = ctx
        .index
        .offset_of(ctx.source, line)
        .map(|(off, _)| off)
        .unwrap_or(0);
    let col = m.start.saturating_sub(line_start).saturating_add(1);
    let read_len = ctx
        .doc_len
        .saturating_sub(line_start)
        .min(200)
        .min(usize::MAX as u64) as usize;
    let snippet = read_clamped(ctx.source, line_start, read_len)
        .map(|bytes| encoding::decode_bytes(&bytes, ctx.encoding))
        .unwrap_or_else(|_| String::new());
    let snippet = compact_snippet(&snippet, 96);
    let mark = if exact == Exactness::Exact { "" } else { " ~" };
    format!("{:>7}  {:>4}  {}{}", line + 1, col, snippet, mark)
}

/// Renders the bottom panel. Exactly two control rows plus the virtualized
/// result list; row formatting/decoding happens only for visible rows.
pub fn show(ui: &mut egui::Ui, ctx: &SearchPanelCtx<'_>, state: &mut SearchState) -> SearchAction {
    let mut action = SearchAction::None;
    let field_w = (ui.available_width() * 0.40).clamp(180.0, 560.0);
    let mono = egui::FontId::monospace(12.0);

    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let resp = ui.add_sized(
            [field_w, 22.0],
            egui::TextEdit::singleline(&mut state.query)
                .id_salt("search_query")
                .font(egui::FontId::monospace(13.0))
                .hint_text("Find"),
        );
        if state.focus_query {
            resp.request_focus();
            state.focus_query = false;
        }
        if resp.changed() {
            action = SearchAction::QueryEdited;
        }
        if resp.has_focus() {
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::Enter)) {
                action = SearchAction::FindPrev;
            } else if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)) {
                action = SearchAction::FindNext;
            }
        }

        let toggled = |ui: &mut egui::Ui, on: bool, label: &str| -> egui::Response {
            ui.add(
                egui::Button::new(RichText::new(label).size(12.0).color(if on {
                    theme::accent()
                } else {
                    theme::muted()
                }))
                .frame(false)
                .selected(on),
            )
        };
        if toggled(ui, state.options.case_sensitive, "Aa")
            .on_hover_text("Match case")
            .clicked()
        {
            state.options.case_sensitive = !state.options.case_sensitive;
            action = SearchAction::ToggleCase;
        }
        if toggled(ui, state.options.whole_word, "W")
            .on_hover_text("Whole word")
            .clicked()
        {
            state.options.whole_word = !state.options.whole_word;
            action = SearchAction::ToggleWholeWord;
        }
        if toggled(ui, state.options.regex, ".*")
            .on_hover_text("Regular expression")
            .clicked()
        {
            state.options.regex = !state.options.regex;
            action = SearchAction::ToggleRegex;
        }
        if ui
            .add(egui::Button::new(RichText::new("\u{25b2}").monospace().size(12.0)).frame(false))
            .on_hover_text("Previous match (Shift+F3)")
            .clicked()
        {
            action = SearchAction::FindPrev;
        }
        if ui
            .add(egui::Button::new(RichText::new("\u{25bc}").monospace().size(12.0)).frame(false))
            .on_hover_text("Next match (F3)")
            .clicked()
        {
            action = SearchAction::FindNext;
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
                .on_hover_text("Close find (Esc)")
                .clicked()
            {
                action = SearchAction::Close;
            } else if let Some(text) = state.status_text() {
                ui.label(RichText::new(text).size(11.0).color(theme::muted()));
            }
        });
    });

    if let Some(error) = &state.error {
        ui.horizontal(|ui| {
            ui.add_space(2.0);
            ui.label(RichText::new(error).size(11.0).color(theme::destructive()));
        });
    }

    if state.replace_open {
        ui.horizontal(|ui| {
            let resp = ui.add_sized(
                [field_w, 22.0],
                egui::TextEdit::singleline(&mut state.replacement)
                    .id_salt("replace_text")
                    .font(egui::FontId::monospace(13.0))
                    .hint_text("Replace with"),
            );
            if resp.changed() {
                action = SearchAction::ReplacementEdited;
            }
            let replace_reason = replace_disabled_reason(
                ctx.disabled_reason,
                ctx.can_replace,
                state.running,
                state.query.is_empty(),
                false,
            );
            let can_replace = replace_reason.is_none();
            let replace = ui.add_enabled(
                can_replace,
                egui::Button::new("Replace").shortcut_text("Ctrl+Shift+1"),
            );
            let replace = if let Some(reason) = replace_reason {
                replace.on_disabled_hover_text(reason)
            } else {
                replace
            };
            if replace.clicked() {
                action = SearchAction::ReplaceOne;
            }
            let all_reason = replace_disabled_reason(
                ctx.disabled_reason,
                ctx.can_replace_all,
                state.running,
                state.query.is_empty(),
                state.total == 0,
            );
            let can_all = all_reason.is_none();
            let all = ui.add_enabled(can_all, egui::Button::new("Replace All"));
            let all = if let Some(reason) = all_reason {
                all.on_disabled_hover_text(reason)
            } else {
                all
            };
            if all.clicked() {
                action = SearchAction::ReplaceAll;
            }
            if !state.replace_open
                && ui
                    .add(egui::Button::new("Show replace").frame(false))
                    .clicked()
            {
                action = SearchAction::OpenReplace;
            }
        });
    } else {
        ui.horizontal(|ui| {
            if ui
                .add(
                    egui::Button::new(
                        RichText::new("Replace\u{2026}")
                            .size(12.0)
                            .color(theme::muted()),
                    )
                    .frame(false),
                )
                .on_hover_text("Show the replace row")
                .clicked()
            {
                action = SearchAction::OpenReplace;
            }
        });
    }

    let footer_h = if state.truncated { 18.0 } else { 0.0 };
    let list_h = (ui.available_height() - footer_h).max(0.0);
    if state.query.is_empty() {
        ui.add_space(6.0);
        ui.label(
            RichText::new("Type to search")
                .size(12.0)
                .color(theme::muted()),
        );
    } else if state.results.is_empty() && !state.running {
        ui.add_space(6.0);
        ui.label(RichText::new("No matches").size(12.0).color(theme::muted()));
    } else {
        egui::ScrollArea::vertical()
            .id_salt("search_results")
            .auto_shrink([false, false])
            .max_height(list_h)
            .show_rows(ui, theme::ROW_HEIGHT, state.results.len(), |ui, range| {
                for i in range {
                    let Some(m) = state.results.get(i).copied() else {
                        continue;
                    };
                    let label = result_label(ctx, m);
                    let active = state.active == Some(i);
                    let text = RichText::new(label).font(mono.clone()).color(if active {
                        theme::text()
                    } else {
                        theme::muted()
                    });
                    let resp = ui.add_sized(
                        [ui.available_width(), theme::ROW_HEIGHT],
                        egui::Button::new(text).frame(false).fill(if active {
                            theme::selection()
                        } else {
                            egui::Color32::TRANSPARENT
                        }),
                    );
                    if resp.clicked() {
                        action = SearchAction::JumpTo(m.start);
                    }
                }
            });
    }

    if state.truncated {
        ui.label(
            RichText::new(format!("{RESULT_CAP}+ matches \u{2014} refine your search"))
                .size(11.0)
                .color(theme::muted()),
        );
    }

    action
}

fn replace_disabled_reason(
    document_reason: Option<&str>,
    can_replace: bool,
    running: bool,
    query_empty: bool,
    no_matches: bool,
) -> Option<&str> {
    if let Some(reason) = document_reason {
        return Some(reason);
    }
    if running {
        return Some("Wait for the search to finish");
    }
    if query_empty {
        return Some("Type a query first");
    }
    if !can_replace {
        return Some("Replacing is unavailable");
    }
    if no_matches {
        return Some("No matches");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_disabled_reason_prefers_the_most_specific_state() {
        assert_eq!(
            replace_disabled_reason(Some("Tailing is read-only"), true, true, true, true),
            Some("Tailing is read-only")
        );
        assert_eq!(
            replace_disabled_reason(None, true, true, false, false),
            Some("Wait for the search to finish")
        );
        assert_eq!(
            replace_disabled_reason(None, true, false, true, false),
            Some("Type a query first")
        );
        assert_eq!(
            replace_disabled_reason(None, false, false, false, false),
            Some("Replacing is unavailable")
        );
        assert_eq!(
            replace_disabled_reason(None, true, false, false, true),
            Some("No matches")
        );
        assert_eq!(
            replace_disabled_reason(None, true, false, false, false),
            None
        );
    }

    fn m(start: u64, end: u64) -> SearchMatch {
        SearchMatch { start, end }
    }

    fn batch(generation: u64, rows: &[(u64, u64)]) -> SearchMsg {
        SearchMsg::Batch {
            generation,
            matches: rows.iter().map(|&(s, e)| m(s, e)).collect(),
        }
    }

    fn done(generation: u64, matches: u64, stored: u64, truncated: bool) -> SearchMsg {
        SearchMsg::Done {
            generation,
            matches,
            stored,
            truncated,
        }
    }

    #[test]
    fn cap_and_true_count_are_separate() {
        let mut state = SearchState {
            query: "x".into(),
            ..SearchState::default()
        };
        state.open_find(false);
        let generation = state.query_changed();
        state.begin(generation, 1);
        let rows: Vec<(u64, u64)> = (0..60_000u64).map(|i| (i * 2, i * 2 + 1)).collect();
        for chunk in rows.chunks(700) {
            assert!(state.on_msg(batch(generation, chunk)));
        }
        assert_eq!(state.results.len(), RESULT_CAP);
        assert_eq!(state.results[RESULT_CAP - 1], m(99_998, 99_999));
        assert!(state.truncated);
        state.on_msg(done(generation, 60_000, RESULT_CAP as u64, true));
        assert_eq!(state.total, 60_000);
        assert!(!state.running);
    }

    #[test]
    fn stale_generation_is_ignored() {
        let mut state = SearchState {
            query: "x".into(),
            ..SearchState::default()
        };
        let generation = state.query_changed();
        state.begin(generation, 1);
        assert!(!state.on_msg(batch(generation + 1, &[(1, 2)])));
        assert!(state.results.is_empty());
        assert!(state.running);
    }

    #[test]
    fn error_stops_running_and_is_inline() {
        let mut state = SearchState::default();
        state.open_find(false);
        state.query = "[".into();
        let generation = state.query_changed();
        state.begin(generation, 1);
        assert!(state.on_msg(SearchMsg::Error {
            generation,
            message: "bad regex".into()
        }));
        assert_eq!(state.error.as_deref(), Some("bad regex"));
        assert!(!state.running);
        assert!(state.status_text().is_none());
    }

    #[test]
    fn query_change_clears_and_increments_generation() {
        let mut state = SearchState {
            query: "a".into(),
            ..SearchState::default()
        };
        let g1 = state.query_changed();
        state.begin(g1, 3);
        state.on_msg(batch(g1, &[(1, 2)]));
        state.error = Some("old".into());
        let g2 = state.query_changed();
        assert_eq!(g2, g1 + 1);
        assert!(state.results.is_empty());
        assert!(state.error.is_none());
        assert!(state.started_version.is_none());
        assert!(!state.running);
    }

    #[test]
    fn barrier_only_after_version_change() {
        let mut state = SearchState {
            query: "a".into(),
            ..SearchState::default()
        };
        let g = state.query_changed();
        state.begin(g, 7);
        assert!(!state.barrier_for(7));
        assert!(state.barrier_for(8));
        state.clear_results();
        assert!(!state.barrier_for(99));
    }

    #[test]
    fn status_transitions() {
        let mut state = SearchState {
            query: "a".into(),
            ..SearchState::default()
        };
        assert!(state.status_text().is_none());
        state.open_find(false);
        let g = state.query_changed();
        state.begin(g, 1);
        state.on_msg(SearchMsg::Progress {
            generation: g,
            scanned: 50,
            total: 100,
            matches: 2,
            truncated: false,
        });
        assert_eq!(
            state.status_text().as_deref(),
            Some("Searching 50% \u{b7} 2 matches")
        );
        state.on_msg(done(g, 2, 2, false));
        assert_eq!(state.status_text().as_deref(), Some("2 matches"));
        state.total = 0;
        assert_eq!(state.status_text().as_deref(), Some("No matches"));
        state.total = 60_000;
        state.truncated = true;
        assert_eq!(
            state.status_text().as_deref(),
            Some("50000+ matches \u{2014} refine your search")
        );
    }

    #[test]
    fn nav_and_wrap_helpers() {
        let rows = vec![m(10, 12), m(20, 22), m(30, 32)];
        assert_eq!(next_index(&rows, 0), Some(0));
        assert_eq!(next_index(&rows, 11), Some(1));
        assert_eq!(next_index(&rows, 99), Some(0));
        assert_eq!(prev_index(&rows, 99), Some(2));
        assert_eq!(prev_index(&rows, 25), Some(1));
        assert_eq!(prev_index(&rows, 0), Some(2));
        assert_eq!(nav_index(&rows, 0, true), (Some(0), false));
        assert_eq!(nav_index(&rows, 99, true), (Some(0), true));
        assert_eq!(nav_index(&rows, 0, false), (Some(2), true));
        assert_eq!(nav_index(&[], 0, true), (None, false));
    }

    #[test]
    fn query_restart_is_debounced_until_the_window_elapses() {
        let mut state = SearchState::default();
        assert_eq!(state.schedule_restart(), QUERY_DEBOUNCE);
        // Pin the deadline so the assertions do not depend on wall time.
        let start = Instant::now();
        state.pending_restart = Some(start + QUERY_DEBOUNCE);
        assert!(!state.take_due_restart(start));
        assert_eq!(state.restart_wait(start), Some(QUERY_DEBOUNCE));
        assert!(!state.take_due_restart(start + QUERY_DEBOUNCE - Duration::from_millis(1)));
        assert!(state.take_due_restart(start + QUERY_DEBOUNCE));
        assert!(state.restart_wait(start).is_none());
        assert!(!state.take_due_restart(start));
    }

    #[test]
    fn scheduling_a_restart_cancels_the_running_scan() {
        let mut state = SearchState {
            running: true,
            ..SearchState::default()
        };
        state.schedule_restart();
        assert!(!state.running);
        assert!(state.job.is_none());
    }

    #[test]
    fn flush_drops_a_pending_restart() {
        let mut state = SearchState::default();
        assert!(!state.flush_restart());
        state.schedule_restart();
        assert!(state.flush_restart());
        assert!(state.pending_restart.is_none());
        state.schedule_restart();
        state.close();
        assert!(state.pending_restart.is_none(), "closing drops the restart");
    }

    #[test]
    fn wrap_notice_is_once_until_reset() {
        let mut state = SearchState::default();
        assert!(state.note_wrap());
        assert!(!state.note_wrap());
        state.reset_wrap();
        assert!(state.note_wrap());
    }

    #[test]
    fn match_at_exact_then_caret_containment() {
        let rows = vec![m(10, 12), m(20, 25)];
        assert_eq!(
            match_at(
                &rows,
                Selection {
                    anchor: 20,
                    head: 25
                }
            ),
            Some(1)
        );
        assert_eq!(match_at(&rows, Selection::caret(22)), Some(1));
        assert_eq!(match_at(&rows, Selection::caret(12)), Some(0));
        assert_eq!(match_at(&rows, Selection::caret(19)), None);
    }

    #[test]
    fn shift_results_handles_shorter_and_longer_replacements() {
        let mut rows = vec![m(5, 7), m(20, 22), m(30, 31)];
        shift_results_after(&mut rows, 20, -2);
        assert_eq!(rows, vec![m(5, 7), m(18, 20), m(28, 29)]);
        shift_results_after(&mut rows, 18, 5);
        assert_eq!(rows, vec![m(5, 7), m(23, 25), m(33, 34)]);
    }

    #[test]
    fn result_label_is_bounded_and_decoded() {
        struct Src(Vec<u8>);
        impl TextSource for Src {
            fn len(&self) -> u64 {
                self.0.len() as u64
            }
            fn version(&self) -> u64 {
                1
            }
            fn read_range(
                &self,
                start: u64,
                buf: &mut [u8],
            ) -> Result<(), crate::source::SourceError> {
                let start = start as usize;
                if start + buf.len() > self.0.len() {
                    return Err(crate::source::SourceError::Changed);
                }
                buf.copy_from_slice(&self.0[start..start + buf.len()]);
                Ok(())
            }
        }
        let src = Src(b"alpha\nbeta gamma\n".to_vec());
        let index = LineIndex::new(src.len(), &src.0, crate::lineindex::NewlineScan::Bytes);
        let ctx = SearchPanelCtx {
            source: &src,
            index: &index,
            encoding: Encoding::Utf8,
            doc_len: src.len(),
            can_replace: true,
            can_replace_all: true,
            disabled_reason: None,
        };
        let label = result_label(&ctx, m(6, 10));
        assert!(label.contains("beta"), "{label}");
        assert!(label.len() < 140, "{label}");
    }

    struct HoverSrc(Vec<u8>);

    impl TextSource for HoverSrc {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }

        fn version(&self) -> u64 {
            1
        }

        fn read_range(&self, start: u64, buf: &mut [u8]) -> Result<(), crate::source::SourceError> {
            let start = start as usize;
            if start + buf.len() > self.0.len() {
                return Err(crate::source::SourceError::Changed);
            }
            buf.copy_from_slice(&self.0[start..start + buf.len()]);
            Ok(())
        }
    }

    fn painted_text(output: &egui::FullOutput) -> Vec<String> {
        fn visit(shape: &egui::Shape, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(text) => out.push(text.galley.text().to_owned()),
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

    fn hover_frame(
        ctx: &egui::Context,
        time: f64,
        pointer: Option<egui::Pos2>,
        panel: &SearchPanelCtx<'_>,
        state: &mut SearchState,
    ) -> Vec<String> {
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 300.0),
            )),
            time: Some(time),
            ..Default::default()
        };
        if let Some(pointer) = pointer {
            raw.events.push(egui::Event::PointerMoved(pointer));
        }
        let output = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let _ = show(ui, panel, state);
            });
        });
        let texts = painted_text(&output);
        output.drop_without_applying_deltas();
        texts
    }

    #[test]
    fn hover_renders_icon_and_disabled_replace_tooltips() {
        let src = HoverSrc(b"alpha\nbeta gamma\n".to_vec());
        let index = LineIndex::new(src.len(), &src.0, crate::lineindex::NewlineScan::Bytes);
        let mut panel = SearchPanelCtx {
            source: &src,
            index: &index,
            encoding: Encoding::Utf8,
            doc_len: src.len(),
            can_replace: true,
            can_replace_all: true,
            disabled_reason: None,
        };
        let mut state = SearchState {
            open: true,
            replace_open: true,
            query: "a".into(),
            total: 1,
            ..SearchState::default()
        };
        let ctx = egui::Context::default();
        ctx.global_style_mut(|style| {
            style.interaction.tooltip_delay = 0.0;
            style.interaction.tooltip_grace_time = 0.0;
            style.interaction.show_tooltips_only_when_still = false;
        });

        // Lay out once without a pointer so hit-testing can use the widget rects.
        let first = hover_frame(&ctx, 0.0, None, &panel, &mut state);
        let rects = ctx.interactive_rects_last_pass();
        assert!(
            rects.len() >= 9,
            "expected the search controls, got {rects:?}"
        );
        let first_y = rects[0].center().y;
        let mut first_row: Vec<_> = rects
            .iter()
            .copied()
            .filter(|rect| (rect.center().y - first_y).abs() < 1.0)
            .collect();
        first_row.sort_by(|a, b| a.left().total_cmp(&b.left()));
        let icon = first_row[1];

        let second_y = rects
            .iter()
            .map(|rect| rect.center().y)
            .find(|y| *y > first_y + 20.0)
            .expect("replace row");
        let mut second_row: Vec<_> = rects
            .iter()
            .copied()
            .filter(|rect| (rect.center().y - second_y).abs() < 1.0)
            .collect();
        second_row.sort_by(|a, b| a.left().total_cmp(&b.left()));
        let replace = second_row[1];

        assert!(
            !first.iter().any(|text| text == "Match case"),
            "tooltip should stay hidden without hover"
        );

        // egui opens the tooltip on the pass after the pointer arrives.
        let _ = hover_frame(&ctx, 1.0, Some(icon.center()), &panel, &mut state);
        let icon_hover = hover_frame(&ctx, 2.0, None, &panel, &mut state);
        assert!(
            icon_hover.iter().any(|text| text == "Match case"),
            "icon-only Aa control should paint its tooltip: {:?}",
            icon_hover
        );

        panel.disabled_reason = Some("Tailing is read-only; turn off Tail to replace");
        let _ = hover_frame(&ctx, 3.0, Some(replace.center()), &panel, &mut state);
        let _ = hover_frame(&ctx, 4.0, None, &panel, &mut state);
        let replace_hover = hover_frame(&ctx, 5.0, None, &panel, &mut state);
        assert!(
            replace_hover
                .iter()
                .any(|text| text == "Tailing is read-only; turn off Tail to replace"),
            "disabled Replace should paint its explanation: {:?}",
            replace_hover
        );
    }
}
