//! Bounded, coalescing shared undo/redo stack across text and hex views (EDIT-03, HEX-04, D-08, D-10, D-11).

use crate::selection::Selection;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub const MAX_ENTRIES: usize = 1_000;
pub const MAX_BYTES: usize = 64 * 1024 * 1024;
pub const COALESCE_WINDOW: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditOrigin {
    Text,
    Hex,
}

#[derive(Clone, Debug)]
pub struct UndoEntry {
    pub offset: u64,
    pub old_bytes: Vec<u8>,
    pub new_bytes: Vec<u8>,
    pub sel_before: Selection,
    pub sel_after: Selection,
    pub origin: EditOrigin,
    pub version_before: u64,
    pub version_after: u64,
    pub coalescable: bool,
    pub timestamp: Instant,
}

impl UndoEntry {
    pub fn retained_bytes(&self) -> usize {
        self.old_bytes.len() + self.new_bytes.len()
    }
}

/// One undo stack slot: either a normal edit or a transaction group.
///
/// Groups are stored in ascending document order. Each entry's offset is the
/// offset at its point in the forward replay; undo applies inverses in reverse
/// order and redo re-applies them in forward order. Batch replace normalizes
/// the transaction's endpoint version/selection onto the first and last entry.
#[derive(Clone, Debug)]
pub enum UndoItem {
    Single(UndoEntry),
    Group(Vec<UndoEntry>),
}

impl UndoItem {
    /// Bytes retained by this slot, including every group member.
    pub fn retained_bytes(&self) -> usize {
        match self {
            Self::Single(entry) => entry.retained_bytes(),
            Self::Group(entries) => entries.iter().map(UndoEntry::retained_bytes).sum(),
        }
    }

    /// A group occupies exactly one undo/redo slot, like a single edit.
    pub fn len(&self) -> usize {
        1
    }

    /// A stack slot is never empty; empty groups are ignored by `push_group`.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// Version before the first edit in this slot, used for clean-state checks.
    pub fn version_before(&self) -> Option<u64> {
        match self {
            Self::Single(entry) => Some(entry.version_before),
            Self::Group(entries) => entries.first().map(|entry| entry.version_before),
        }
    }

    /// Version after the last edit in this slot, used for redo clean-state checks.
    pub fn version_after(&self) -> Option<u64> {
        match self {
            Self::Single(entry) => Some(entry.version_after),
            Self::Group(entries) => entries.last().map(|entry| entry.version_after),
        }
    }
}

pub struct UndoStack {
    undo: VecDeque<UndoItem>,
    redo: Vec<UndoItem>,
    retained_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
    clean_version: Option<u64>,
}

impl Default for UndoStack {
    fn default() -> Self {
        Self::new(0)
    }
}

impl UndoStack {
    pub fn new(clean_version: u64) -> Self {
        Self::with_limits(clean_version, MAX_ENTRIES, MAX_BYTES)
    }

    pub fn with_limits(clean_version: u64, max_entries: usize, max_bytes: usize) -> Self {
        Self {
            undo: VecDeque::new(),
            redo: Vec::new(),
            retained_bytes: 0,
            max_entries: max_entries.max(1),
            max_bytes: max_bytes.max(1),
            clean_version: Some(clean_version),
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }

    pub fn retained_bytes(&self) -> usize {
        self.retained_bytes
    }

    pub fn is_dirty(&self, current_version: u64) -> bool {
        self.clean_version != Some(current_version)
    }

    pub fn mark_clean(&mut self, version: u64) {
        self.clean_version = Some(version);
    }

    pub fn clear(&mut self, clean_version: u64) {
        self.undo.clear();
        self.redo.clear();
        self.retained_bytes = 0;
        self.clean_version = Some(clean_version);
    }

    /// Records a new edit, clearing redo history, coalescing rapid single-char typing when
    /// eligible, and evicting oldest entries to stay within both entry and byte caps.
    pub fn push(&mut self, entry: UndoEntry) {
        self.clear_redo();

        if let Some(UndoItem::Single(top)) = self.undo.back_mut()
            && can_coalesce(top, &entry)
        {
            if entry.old_bytes.is_empty() {
                // Contiguous typing append.
                self.retained_bytes += entry.new_bytes.len();
                top.new_bytes.extend_from_slice(&entry.new_bytes);
            } else {
                // Contiguous backspace prepend.
                self.retained_bytes += entry.old_bytes.len();
                let mut combined = entry.old_bytes;
                combined.extend_from_slice(&top.old_bytes);
                top.old_bytes = combined;
                top.offset = entry.offset;
            }
            top.sel_after = entry.sel_after;
            top.version_after = entry.version_after;
            top.timestamp = entry.timestamp;
            self.evict_if_needed();
            return;
        }

        self.retained_bytes += entry.retained_bytes();
        self.undo.push_back(UndoItem::Single(entry));
        self.evict_if_needed();
    }

    /// Records a whole transaction as one undo slot. Empty groups are ignored and
    /// groups never coalesce with neighbouring typing.
    pub fn push_group(&mut self, entries: Vec<UndoEntry>) {
        if entries.is_empty() {
            return;
        }
        self.clear_redo();
        self.retained_bytes += entries.iter().map(UndoEntry::retained_bytes).sum::<usize>();
        self.undo.push_back(UndoItem::Group(entries));
        self.evict_if_needed();
    }

    /// Pops the top undo entry and moves it to the redo stack, returning a clone to apply.
    pub fn pop_undo(&mut self) -> Option<UndoItem> {
        let item = self.undo.pop_back()?;
        self.redo.push(item.clone());
        Some(item)
    }

    /// Pops the top redo entry and moves it back to the undo stack, returning a clone to apply.
    pub fn pop_redo(&mut self) -> Option<UndoItem> {
        let item = self.redo.pop()?;
        self.undo.push_back(item.clone());
        Some(item)
    }

    fn clear_redo(&mut self) {
        for item in self.redo.drain(..) {
            self.retained_bytes = self.retained_bytes.saturating_sub(item.retained_bytes());
        }
    }

    fn evict_if_needed(&mut self) {
        while self.undo.len() > self.max_entries
            || (self.retained_bytes > self.max_bytes && self.undo.len() > 1)
        {
            if let Some(old) = self.undo.pop_front() {
                self.retained_bytes = self.retained_bytes.saturating_sub(old.retained_bytes());
                // If we evicted the entry that transitioned away from clean_version,
                // undoing can no longer reach clean_version.
                if old.version_before() == self.clean_version {
                    self.clean_version = None;
                }
            } else {
                break;
            }
        }
    }
}

fn is_single_non_ws_char(bytes: &[u8]) -> bool {
    let Ok(s) = std::str::from_utf8(bytes) else {
        return false;
    };
    let mut chars = s.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => !c.is_whitespace(),
        _ => false,
    }
}

fn ends_with_whitespace(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|s| s.chars().next_back())
        .is_some_and(char::is_whitespace)
}

fn can_coalesce(top: &UndoEntry, next: &UndoEntry) -> bool {
    if !top.coalescable || !next.coalescable {
        return false;
    }
    if top.origin != EditOrigin::Text || next.origin != EditOrigin::Text {
        return false;
    }
    if next.timestamp.saturating_duration_since(top.timestamp) > COALESCE_WINDOW {
        return false;
    }
    // Pure single-char insert immediately after top's insert (and top must not end in whitespace).
    if top.old_bytes.is_empty()
        && next.old_bytes.is_empty()
        && is_single_non_ws_char(&next.new_bytes)
        && !ends_with_whitespace(&top.new_bytes)
        && next.offset == top.offset.saturating_add(top.new_bytes.len() as u64)
    {
        return true;
    }
    // Pure single-char backspace immediately before top's deletion.
    if top.new_bytes.is_empty()
        && next.new_bytes.is_empty()
        && is_single_non_ws_char(&next.old_bytes)
        && next.offset.saturating_add(next.old_bytes.len() as u64) == top.offset
    {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_insert(off: u64, s: &[u8], vb: u64, va: u64, t: Instant, coal: bool) -> UndoEntry {
        UndoEntry {
            offset: off,
            old_bytes: Vec::new(),
            new_bytes: s.to_vec(),
            sel_before: Selection::caret(off),
            sel_after: Selection::caret(off + s.len() as u64),
            origin: EditOrigin::Text,
            version_before: vb,
            version_after: va,
            coalescable: coal,
            timestamp: t,
        }
    }

    #[test]
    fn undo_redo_and_dirty_state() {
        let mut st = UndoStack::new(0);
        assert!(!st.is_dirty(0));
        let now = Instant::now();
        st.push(mk_insert(0, b"hi", 0, 1, now, false));
        assert!(st.is_dirty(1));
        assert!(st.can_undo());
        assert!(!st.can_redo());

        let u = match st.pop_undo().unwrap() {
            UndoItem::Single(entry) => entry,
            UndoItem::Group(_) => panic!("expected single entry"),
        };
        assert_eq!(u.version_before, 0);
        assert!(!st.is_dirty(u.version_before));
        assert!(st.can_redo());

        let r = match st.pop_redo().unwrap() {
            UndoItem::Single(entry) => entry,
            UndoItem::Group(_) => panic!("expected single entry"),
        };
        assert_eq!(r.version_after, 1);
        assert!(st.is_dirty(r.version_after));
    }

    #[test]
    fn coalesces_rapid_typing_and_breaks_on_space_or_timeout() {
        let mut st = UndoStack::new(0);
        let t0 = Instant::now();
        st.push(mk_insert(0, b"a", 0, 1, t0, true));
        st.push(mk_insert(
            1,
            b"b",
            1,
            2,
            t0 + Duration::from_millis(50),
            true,
        ));
        st.push(mk_insert(
            2,
            b"c",
            2,
            3,
            t0 + Duration::from_millis(100),
            true,
        ));
        assert_eq!(st.undo_len(), 1);

        // Space breaks coalescing.
        st.push(mk_insert(
            3,
            b" ",
            3,
            4,
            t0 + Duration::from_millis(150),
            true,
        ));
        assert_eq!(st.undo_len(), 2);

        // Timeout > 500ms breaks coalescing.
        st.push(mk_insert(
            4,
            b"x",
            4,
            5,
            t0 + Duration::from_millis(200),
            true,
        ));
        st.push(mk_insert(
            5,
            b"y",
            5,
            6,
            t0 + Duration::from_millis(900),
            true,
        ));
        assert_eq!(st.undo_len(), 4);
    }

    #[test]
    fn entry_cap_and_byte_budget_evict_oldest() {
        let mut st = UndoStack::with_limits(0, 5, 100);
        let t0 = Instant::now();
        for i in 0..10u64 {
            st.push(mk_insert(i, b"x", i, i + 1, t0, false));
        }
        assert_eq!(st.undo_len(), 5);

        let mut st_b = UndoStack::with_limits(0, 100, 30);
        for i in 0..10u64 {
            st_b.push(mk_insert(i * 10, b"0123456789", i, i + 1, t0, false));
        }
        assert!(st_b.retained_bytes() <= 30);
        assert_eq!(st_b.undo_len(), 3);
    }

    #[test]
    fn group_is_one_slot_and_keeps_every_entry() {
        let mut st = UndoStack::new(0);
        let t0 = Instant::now();
        st.push_group(vec![
            mk_insert(0, b"a", 0, 1, t0, false),
            mk_insert(1, b"b", 1, 2, t0, false),
        ]);
        assert_eq!(st.undo_len(), 1);
        assert_eq!(st.redo_len(), 0);
        assert_eq!(st.retained_bytes(), 2);
        match st.pop_undo().unwrap() {
            UndoItem::Group(entries) => {
                assert_eq!(entries.len(), 2);
                assert_eq!(entries[0].version_before, 0);
                assert_eq!(entries[1].version_after, 2);
            }
            UndoItem::Single(_) => panic!("expected group"),
        }
        assert_eq!(st.redo_len(), 1);
        assert_eq!(st.undo_len(), 0);
        assert!(matches!(st.pop_redo().unwrap(), UndoItem::Group(_)));
        assert_eq!(st.undo_len(), 1);
    }

    #[test]
    fn oversized_group_is_not_split_by_eviction() {
        let mut st = UndoStack::with_limits(0, 10, 4);
        let t0 = Instant::now();
        st.push(mk_insert(0, b"old", 0, 1, t0, false));
        st.push_group(vec![
            mk_insert(1, b"wide", 1, 2, t0, false),
            mk_insert(2, b"group", 2, 3, t0, false),
        ]);
        assert_eq!(st.undo_len(), 1, "the oversized group stays as one item");
        assert!(matches!(st.pop_undo().unwrap(), UndoItem::Group(_)));
    }
}
