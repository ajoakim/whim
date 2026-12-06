//! B-tree-indexed piece table implementing [`TextSource`] (EDIT-01, D-01, D-12).
//!
//! Original file bytes stay in an immutable `Option<Arc<dyn TextSource>>` (never loaded into
//! memory); inserted and overwritten bytes append to an in-memory `add: Vec<u8>` buffer.
//! Pieces are stored in a weight-balanced B-tree (`B = 16`) keyed by cumulative byte length,
//! giving O(log N) lookup, insert, delete, replace, and overwrite.

use crate::source::{SourceError, TextSource};
use std::ops::Range;
use std::sync::Arc;

const MAX_LEAF: usize = 32;
const MIN_LEAF: usize = MAX_LEAF / 2;
const MAX_INTERNAL: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BufferId {
    Original,
    Add,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    pub buf: BufferId,
    pub start: u64,
    pub len: u64,
}

impl Piece {
    fn split_at(self, offset: u64) -> (Option<Piece>, Option<Piece>) {
        if offset == 0 {
            (None, Some(self))
        } else if offset >= self.len {
            (Some(self), None)
        } else {
            (
                Some(Piece {
                    buf: self.buf,
                    start: self.start,
                    len: offset,
                }),
                Some(Piece {
                    buf: self.buf,
                    start: self.start + offset,
                    len: self.len - offset,
                }),
            )
        }
    }

    fn can_merge_after(self, next: Piece) -> bool {
        self.buf == next.buf && self.start.saturating_add(self.len) == next.start
    }
}

#[derive(Clone, Debug)]
enum Node {
    Leaf {
        pieces: Vec<Piece>,
        len: u64,
    },
    Internal {
        children: Vec<Node>,
        child_lens: Vec<u64>,
        len: u64,
    },
}

impl Node {
    fn empty() -> Self {
        Self::Leaf {
            pieces: Vec::new(),
            len: 0,
        }
    }

    fn single(piece: Piece) -> Self {
        if piece.len == 0 {
            return Self::empty();
        }
        Self::Leaf {
            len: piece.len,
            pieces: vec![piece],
        }
    }

    fn len(&self) -> u64 {
        match self {
            Self::Leaf { len, .. } | Self::Internal { len, .. } => *len,
        }
    }

    fn recompute_len(&mut self) {
        match self {
            Self::Leaf { pieces, len } => {
                *len = pieces.iter().map(|p| p.len).sum();
            }
            Self::Internal {
                children,
                child_lens,
                len,
            } => {
                child_lens.clear();
                let mut total = 0u64;
                for c in children.iter() {
                    let cl = c.len();
                    child_lens.push(cl);
                    total = total.saturating_add(cl);
                }
                *len = total;
            }
        }
    }

    /// Visits every `(piece, piece_rel_offset, take_len)` overlapping `[start, start + want)`.
    fn visit_range<F>(&self, mut start: u64, mut want: u64, f: &mut F) -> Result<(), SourceError>
    where
        F: FnMut(Piece, u64, usize) -> Result<(), SourceError>,
    {
        if want == 0 {
            return Ok(());
        }
        match self {
            Self::Leaf { pieces, .. } => {
                let mut pos = 0u64;
                for &p in pieces {
                    let end = pos + p.len;
                    if start < end {
                        let rel = start - pos;
                        let avail = p.len - rel;
                        let take = avail.min(want);
                        f(p, rel, take as usize)?;
                        start += take;
                        want -= take;
                        if want == 0 {
                            break;
                        }
                    }
                    pos = end;
                }
                Ok(())
            }
            Self::Internal {
                children,
                child_lens,
                ..
            } => {
                let mut pos = 0u64;
                for (child, &cl) in children.iter().zip(child_lens.iter()) {
                    let end = pos + cl;
                    if start < end {
                        let rel = start - pos;
                        let take = (cl - rel).min(want);
                        child.visit_range(rel, take, f)?;
                        start += take;
                        want -= take;
                        if want == 0 {
                            break;
                        }
                    }
                    pos = end;
                }
                Ok(())
            }
        }
    }

    /// Inserts `piece` at `offset` (0..=self.len()), returning an optional right split sibling.
    fn insert(&mut self, offset: u64, piece: Piece) -> Option<Node> {
        if piece.len == 0 {
            return None;
        }
        match self {
            Self::Leaf { pieces, len } => {
                let mut pos = 0u64;
                let mut idx = pieces.len();
                let mut split_rel = 0u64;
                for (i, &p) in pieces.iter().enumerate() {
                    if offset <= pos + p.len {
                        idx = i;
                        split_rel = offset - pos;
                        break;
                    }
                    pos += p.len;
                }

                if idx == pieces.len() {
                    if let Some(last) = pieces.last_mut()
                        && last.can_merge_after(piece)
                    {
                        last.len += piece.len;
                    } else {
                        pieces.push(piece);
                    }
                } else if split_rel == 0 {
                    if idx > 0 && pieces[idx - 1].can_merge_after(piece) {
                        pieces[idx - 1].len += piece.len;
                    } else if piece.can_merge_after(pieces[idx]) {
                        pieces[idx].start = piece.start;
                        pieces[idx].len += piece.len;
                    } else {
                        pieces.insert(idx, piece);
                    }
                } else if split_rel == pieces[idx].len {
                    if pieces[idx].can_merge_after(piece) {
                        pieces[idx].len += piece.len;
                    } else if idx + 1 < pieces.len() && piece.can_merge_after(pieces[idx + 1]) {
                        pieces[idx + 1].start = piece.start;
                        pieces[idx + 1].len += piece.len;
                    } else {
                        pieces.insert(idx + 1, piece);
                    }
                } else {
                    let orig = pieces[idx];
                    let (left, right) = orig.split_at(split_rel);
                    pieces.remove(idx);
                    let mut ins = idx;
                    if let Some(l) = left {
                        pieces.insert(ins, l);
                        ins += 1;
                    }
                    pieces.insert(ins, piece);
                    ins += 1;
                    if let Some(r) = right {
                        pieces.insert(ins, r);
                    }
                }

                *len += piece.len;
                if pieces.len() > MAX_LEAF {
                    let mid = pieces.len() / 2;
                    let right_pieces = pieces.split_off(mid);
                    let right_len: u64 = right_pieces.iter().map(|p| p.len).sum();
                    *len -= right_len;
                    Some(Self::Leaf {
                        pieces: right_pieces,
                        len: right_len,
                    })
                } else {
                    None
                }
            }
            Self::Internal {
                children,
                child_lens,
                len,
            } => {
                let mut pos = 0u64;
                let mut idx = children.len() - 1;
                let mut rel = offset;
                for (i, &cl) in child_lens.iter().enumerate() {
                    if offset <= pos + cl || i + 1 == children.len() {
                        idx = i;
                        rel = offset - pos;
                        break;
                    }
                    pos += cl;
                }
                let split = children[idx].insert(rel, piece);
                child_lens[idx] = children[idx].len();
                if let Some(right) = split {
                    let rlen = right.len();
                    children.insert(idx + 1, right);
                    child_lens.insert(idx + 1, rlen);
                }
                *len += piece.len;

                if children.len() > MAX_INTERNAL {
                    let mid = children.len() / 2;
                    let r_children = children.split_off(mid);
                    let r_lens = child_lens.split_off(mid);
                    let r_total: u64 = r_lens.iter().sum();
                    *len -= r_total;
                    Some(Self::Internal {
                        children: r_children,
                        child_lens: r_lens,
                        len: r_total,
                    })
                } else {
                    None
                }
            }
        }
    }

    /// Deletes `[start, end)` relative to this node.
    fn delete(&mut self, start: u64, end: u64) {
        let start = start.min(self.len());
        let end = end.min(self.len());
        if start >= end {
            return;
        }
        match self {
            Self::Leaf { pieces, len } => {
                let mut new_pieces = Vec::with_capacity(pieces.len());
                let mut pos = 0u64;
                for &p in pieces.iter() {
                    let p_end = pos + p.len;
                    if p_end <= start || pos >= end {
                        push_merged(&mut new_pieces, p);
                    } else {
                        if pos < start {
                            let (left, _) = p.split_at(start - pos);
                            if let Some(l) = left {
                                push_merged(&mut new_pieces, l);
                            }
                        }
                        if p_end > end {
                            let (_, right) = p.split_at(end - pos);
                            if let Some(r) = right {
                                push_merged(&mut new_pieces, r);
                            }
                        }
                    }
                    pos = p_end;
                }
                *pieces = new_pieces;
                *len -= end - start;
            }
            Self::Internal {
                children,
                child_lens,
                len,
            } => {
                let mut pos = 0u64;
                let mut i = 0;
                while i < children.len() {
                    let cl = child_lens[i];
                    let c_end = pos + cl;
                    if c_end <= start {
                        pos = c_end;
                        i += 1;
                        continue;
                    }
                    if pos >= end {
                        break;
                    }
                    let d_start = start.saturating_sub(pos);
                    let d_end = (end - pos).min(cl);
                    if d_start == 0 && d_end == cl {
                        children.remove(i);
                        child_lens.remove(i);
                        pos = c_end;
                        continue;
                    }
                    children[i].delete(d_start, d_end);
                    let new_cl = children[i].len();
                    if new_cl == 0 {
                        children.remove(i);
                        child_lens.remove(i);
                    } else {
                        child_lens[i] = new_cl;
                        i += 1;
                    }
                    pos = c_end;
                }
                // Merge adjacent small leaves to avoid tree fragmentation over many deletes.
                let mut j = 0;
                while j + 1 < children.len() {
                    let can_merge = matches!(
                        (&children[j], &children[j + 1]),
                        (Self::Leaf { pieces: a, .. }, Self::Leaf { pieces: b, .. })
                            if a.len() + b.len() <= MIN_LEAF
                    );
                    if can_merge {
                        let right = children.remove(j + 1);
                        child_lens.remove(j + 1);
                        if let (
                            Self::Leaf {
                                pieces: a,
                                len: alen,
                            },
                            Self::Leaf {
                                pieces: b,
                                len: blen,
                            },
                        ) = (&mut children[j], right)
                        {
                            for p in b {
                                push_merged(a, p);
                            }
                            *alen += blen;
                            child_lens[j] = *alen;
                        }
                    } else {
                        j += 1;
                    }
                }
                *len -= end - start;
            }
        }
    }
}

fn push_merged(out: &mut Vec<Piece>, p: Piece) {
    if p.len == 0 {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.can_merge_after(p)
    {
        last.len += p.len;
        return;
    }
    out.push(p);
}

/// Immutable snapshot of a [`PieceTable`] that implements [`TextSource`] for background workers.
pub struct PieceSnapshot {
    orig: Option<Arc<dyn TextSource>>,
    add: Arc<[u8]>,
    root: Node,
    version: u64,
}

impl TextSource for PieceSnapshot {
    fn len(&self) -> u64 {
        self.root.len()
    }

    fn version(&self) -> u64 {
        self.version
    }

    fn read_range(&self, start: u64, buf: &mut [u8]) -> Result<(), SourceError> {
        read_from_node(self.orig.as_deref(), &self.add, &self.root, start, buf)
    }
}

fn read_from_node(
    orig: Option<&dyn TextSource>,
    add: &[u8],
    root: &Node,
    start: u64,
    buf: &mut [u8],
) -> Result<(), SourceError> {
    let end = start
        .checked_add(buf.len() as u64)
        .ok_or(SourceError::Changed)?;
    if end > root.len() {
        return Err(SourceError::Changed);
    }
    if buf.is_empty() {
        return Ok(());
    }
    let mut out_pos = 0usize;
    root.visit_range(start, buf.len() as u64, &mut |piece, rel, take| {
        let dst = &mut buf[out_pos..out_pos + take];
        match piece.buf {
            BufferId::Original => {
                let src = orig.ok_or(SourceError::Changed)?;
                src.read_range(piece.start + rel, dst)?;
            }
            BufferId::Add => {
                let s = usize::try_from(piece.start + rel).map_err(|_| SourceError::Changed)?;
                let e = s.checked_add(take).ok_or(SourceError::Changed)?;
                let slice = add.get(s..e).ok_or(SourceError::Changed)?;
                dst.copy_from_slice(slice);
            }
        }
        out_pos += take;
        Ok(())
    })?;
    Ok(())
}

/// Editable byte buffer over an optional read-only original source + append-only add buffer.
pub struct PieceTable {
    orig: Option<Arc<dyn TextSource>>,
    add: Vec<u8>,
    root: Node,
    version: u64,
}

impl PieceTable {
    pub fn new_empty() -> Self {
        Self {
            orig: None,
            add: Vec::new(),
            root: Node::empty(),
            version: 0,
        }
    }

    pub fn from_source(src: Arc<dyn TextSource>) -> Self {
        let len = src.len();
        let root = if len == 0 {
            Node::empty()
        } else {
            Node::single(Piece {
                buf: BufferId::Original,
                start: 0,
                len,
            })
        };
        Self {
            orig: Some(src),
            add: Vec::new(),
            root,
            version: 0,
        }
    }

    pub fn add_buffer_bytes(&self) -> usize {
        self.add.len()
    }

    /// Inserts `bytes` at `offset` (clamped to `self.len()`).
    pub fn insert(&mut self, offset: u64, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let offset = offset.min(self.root.len());
        let start = self.add.len() as u64;
        self.add.extend_from_slice(bytes);
        let piece = Piece {
            buf: BufferId::Add,
            start,
            len: bytes.len() as u64,
        };
        if let Some(right) = self.root.insert(offset, piece) {
            let left = std::mem::replace(&mut self.root, Node::empty());
            let mut new_root = Node::Internal {
                children: vec![left, right],
                child_lens: Vec::new(),
                len: 0,
            };
            new_root.recompute_len();
            self.root = new_root;
        }
        self.version = self.version.wrapping_add(1);
    }

    /// Appends `bytes` at the end of the buffer (tail mode / batch replace helper).
    /// Returns the length before the append.
    pub fn append_bytes(&mut self, bytes: &[u8]) -> u64 {
        let old_len = self.root.len();
        self.insert(old_len, bytes);
        old_len
    }

    /// Deletes `range` (clamped to `self.len()`).
    pub fn delete(&mut self, range: Range<u64>) {
        let len = self.root.len();
        let start = range.start.min(len);
        let end = range.end.min(len);
        if start >= end {
            return;
        }
        self.root.delete(start, end);
        // Collapse single-child internal root.
        while let Node::Internal { children, .. } = &mut self.root {
            if children.is_empty() {
                self.root = Node::empty();
                break;
            } else if children.len() == 1 {
                self.root = children.remove(0);
            } else {
                break;
            }
        }
        self.version = self.version.wrapping_add(1);
    }

    /// Replaces `range` with `bytes`, bumping `version` once.
    pub fn replace(&mut self, range: Range<u64>, bytes: &[u8]) {
        let len = self.root.len();
        let start = range.start.min(len);
        let end = range.end.min(len);
        if start == end && bytes.is_empty() {
            return;
        }
        let v_before = self.version;
        if start < end {
            self.delete(start..end);
        }
        if !bytes.is_empty() {
            self.insert(start, bytes);
        }
        self.version = v_before.wrapping_add(1);
    }

    /// Fixed-length 1-byte overwrite for hex view (D-09). Returns `Err(Changed)` if `offset >= len`.
    pub fn overwrite_byte(&mut self, offset: u64, byte: u8) -> Result<(), SourceError> {
        if offset >= self.root.len() {
            return Err(SourceError::Changed);
        }
        self.replace(offset..offset + 1, &[byte]);
        Ok(())
    }

    /// Returns a boolean mask for `[start, start + count)` where `true` means the byte comes
    /// from the `Add` buffer (modified relative to original file, D-12).
    pub fn modified_mask(&self, start: u64, count: usize) -> Vec<bool> {
        let len = self.root.len();
        if start >= len || count == 0 {
            return Vec::new();
        }
        let take = (len - start).min(count as u64) as usize;
        let mut mask = Vec::with_capacity(take);
        let _ = self
            .root
            .visit_range(start, take as u64, &mut |piece, _rel, n| {
                let is_mod = piece.buf == BufferId::Add;
                mask.resize(mask.len() + n, is_mod);
                Ok(())
            });
        mask
    }

    /// Creates a thread-safe read-only snapshot for background workers (e.g. copy worker).
    pub fn snapshot(&self) -> PieceSnapshot {
        PieceSnapshot {
            orig: self.orig.clone(),
            add: Arc::from(self.add.as_slice()),
            root: self.root.clone(),
            version: self.version,
        }
    }

    /// Detects whether every edit is an in-place same-length overwrite of the original
    /// source (SAVE-02, D-05), returning the contiguous changed runs as
    /// `(file_offset, new_bytes)` pairs for fast in-place patching.
    ///
    /// Returns `None` (not eligible) when there is no original source (e.g. "Untitled"),
    /// when the total length differs from the original, or when any original byte sits at
    /// a buffer position different from its file offset (content shifted by an
    /// insert/delete elsewhere). Returns `Some(vec![])` when nothing was edited.
    pub fn same_length_patches(&self) -> Option<Vec<(u64, Vec<u8>)>> {
        let orig = self.orig.as_ref()?;
        let len = self.root.len();
        if len != orig.len() {
            return None;
        }
        let mut patches: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut pos = 0u64;
        let ok = self.root.visit_range(0, len, &mut |piece, rel, take| {
            match piece.buf {
                BufferId::Original => {
                    // In-place patching requires every original byte to sit exactly at its
                    // file offset; anything earlier that shifted content disqualifies.
                    if piece.start != pos {
                        return Err(SourceError::Changed);
                    }
                }
                BufferId::Add => {
                    let s = usize::try_from(piece.start + rel).map_err(|_| SourceError::Changed)?;
                    let e = s.checked_add(take).ok_or(SourceError::Changed)?;
                    let bytes = self.add.get(s..e).ok_or(SourceError::Changed)?;
                    // Merge into the previous patch when it ends exactly where this run starts.
                    let contiguous = patches
                        .last()
                        .is_some_and(|(off, buf)| off.saturating_add(buf.len() as u64) == pos);
                    if contiguous {
                        patches
                            .last_mut()
                            .expect("checked above")
                            .1
                            .extend_from_slice(bytes);
                    } else {
                        patches.push((pos, bytes.to_vec()));
                    }
                }
            }
            pos += take as u64;
            Ok(())
        });
        ok.ok()?;
        Some(patches)
    }

    /// Replaces the piece tree with a single [`BufferId::Original`] piece over `src` and
    /// clears the add buffer, for use after a successful save (D-03).
    ///
    /// `version` is bumped exactly once so the post-save state is monotonic with respect
    /// to [`UndoStack`] version tracking: callers mark the stack clean at the *new*
    /// version, and stale pre-save undo entries can never falsely match it.
    pub fn rebase_to_source(&mut self, src: Arc<dyn TextSource>) {
        let len = src.len();
        self.root = if len == 0 {
            Node::empty()
        } else {
            Node::single(Piece {
                buf: BufferId::Original,
                start: 0,
                len,
            })
        };
        self.orig = Some(src);
        self.add.clear();
        self.version = self.version.wrapping_add(1);
    }

    /// Swaps the original source while KEEPING every existing piece: the add-buffer
    /// content and the piece layout are untouched (SAVE-06 "Keep editing"). Pieces
    /// referencing original ranges beyond the new source's length will surface
    /// [`SourceError::Changed`] on read — callers (`Doc::adopt_external`) reset the
    /// line index afterwards. `version` is bumped once, like every other mutation.
    pub fn swap_original(&mut self, new_orig: Arc<dyn TextSource>) {
        self.orig = Some(new_orig);
        self.version = self.version.wrapping_add(1);
    }
}

impl TextSource for PieceTable {
    fn len(&self) -> u64 {
        self.root.len()
    }

    fn version(&self) -> u64 {
        self.version
    }

    fn read_range(&self, start: u64, buf: &mut [u8]) -> Result<(), SourceError> {
        read_from_node(self.orig.as_deref(), &self.add, &self.root, start, buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{MemSource, read_clamped};
    use crate::testutil::XorShift;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct CountingVirtualSource {
        len: u64,
        reads: AtomicU64,
    }

    impl TextSource for CountingVirtualSource {
        fn len(&self) -> u64 {
            self.len
        }
        fn version(&self) -> u64 {
            0
        }
        fn read_range(&self, start: u64, buf: &mut [u8]) -> Result<(), SourceError> {
            let end = start
                .checked_add(buf.len() as u64)
                .ok_or(SourceError::Changed)?;
            if end > self.len {
                return Err(SourceError::Changed);
            }
            self.reads.fetch_add(buf.len() as u64, Ordering::Relaxed);
            for (i, b) in buf.iter_mut().enumerate() {
                *b = ((start + i as u64) & 0x7F) as u8;
            }
            Ok(())
        }
    }

    #[test]
    fn empty_insert_delete_replace() {
        let mut pt = PieceTable::new_empty();
        assert_eq!(pt.len(), 0);
        assert_eq!(pt.version(), 0);

        pt.insert(0, b"hello world");
        assert_eq!(pt.len(), 11);
        assert_eq!(pt.version(), 1);
        assert_eq!(read_clamped(&pt, 0, 100).unwrap(), b"hello world");

        pt.replace(6..11, b"whim!");
        assert_eq!(pt.version(), 2);
        assert_eq!(read_clamped(&pt, 0, 100).unwrap(), b"hello whim!");

        pt.delete(5..10);
        assert_eq!(read_clamped(&pt, 0, 100).unwrap(), b"hello!");
    }

    #[test]
    fn overwrite_byte_and_modified_mask() {
        let orig = Arc::new(MemSource::new(b"abcdef".to_vec()));
        let mut pt = PieceTable::from_source(orig);
        assert_eq!(pt.modified_mask(0, 6), vec![false; 6]);

        pt.overwrite_byte(2, b'Z').unwrap();
        assert_eq!(read_clamped(&pt, 0, 6).unwrap(), b"abZdef");
        assert_eq!(
            pt.modified_mask(0, 6),
            vec![false, false, true, false, false, false]
        );
        assert!(pt.overwrite_byte(6, b'X').unwrap_err().is_changed());
    }

    #[test]
    fn random_edits_match_vec_reference() {
        let mut rng = XorShift::new(0xC0FFEE);
        let init: Vec<u8> = (0..500).map(|i| b'a' + (i % 26) as u8).collect();
        let mut reference = init.clone();
        let mut pt = PieceTable::from_source(Arc::new(MemSource::new(init)));

        for step in 0..500 {
            let op = rng.below(4);
            let cur_len = reference.len();
            match op {
                0 => {
                    // insert
                    let pos = rng.below(cur_len as u64 + 1) as usize;
                    let n = 1 + rng.below(20) as usize;
                    let payload: Vec<u8> = (0..n).map(|_| b'A' + (rng.below(26) as u8)).collect();
                    reference.splice(pos..pos, payload.iter().copied());
                    pt.insert(pos as u64, &payload);
                }
                1 if cur_len > 0 => {
                    // delete
                    let a = rng.below(cur_len as u64) as usize;
                    let max_del = (cur_len - a).min(30);
                    let d = 1 + rng.below(max_del as u64) as usize;
                    reference.drain(a..a + d);
                    pt.delete(a as u64..(a + d) as u64);
                }
                2 if cur_len > 0 => {
                    // replace
                    let a = rng.below(cur_len as u64) as usize;
                    let max_del = (cur_len - a).min(16);
                    let d = rng.below(max_del as u64 + 1) as usize;
                    let n = rng.below(16) as usize;
                    let payload: Vec<u8> = (0..n).map(|_| b'0' + (rng.below(10) as u8)).collect();
                    reference.splice(a..a + d, payload.iter().copied());
                    pt.replace(a as u64..(a + d) as u64, &payload);
                }
                _ if cur_len > 0 => {
                    // overwrite_byte
                    let a = rng.below(cur_len as u64) as usize;
                    let b = b'!';
                    reference[a] = b;
                    pt.overwrite_byte(a as u64, b).unwrap();
                }
                _ => {}
            }

            assert_eq!(pt.len(), reference.len() as u64, "step {step}");
            if step % 25 == 0 {
                let got = read_clamped(&pt, 0, reference.len()).unwrap();
                assert_eq!(got, reference, "mismatch at step {step}");
            }
        }

        let got = read_clamped(&pt, 0, reference.len()).unwrap();
        assert_eq!(got, reference);

        // Snapshot matches too.
        let snap = pt.snapshot();
        assert_eq!(snap.len(), pt.len());
        assert_eq!(snap.version(), pt.version());
        assert_eq!(read_clamped(&snap, 0, reference.len()).unwrap(), reference);
    }

    #[test]
    fn huge_20gib_edits_read_zero_original_bytes() {
        let gib20 = 20u64 * 1024 * 1024 * 1024;
        let orig = Arc::new(CountingVirtualSource {
            len: gib20,
            reads: AtomicU64::new(0),
        });
        let mut pt = PieceTable::from_source(Arc::clone(&orig) as Arc<dyn TextSource>);

        pt.insert(10 * 1024 * 1024 * 1024, b"INSERTED");
        pt.delete(100..200);
        pt.overwrite_byte(0, 0xFF).unwrap();

        assert_eq!(orig.reads.load(Ordering::Relaxed), 0);
        assert_eq!(pt.len(), gib20 + 8 - 100);

        let mut buf = [0u8; 8];
        pt.read_range(10 * 1024 * 1024 * 1024 - 100, &mut buf)
            .unwrap();
        assert_eq!(&buf, b"INSERTED");
        assert_eq!(orig.reads.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn same_length_patches_none_without_original() {
        let mut pt = PieceTable::new_empty();
        assert_eq!(pt.same_length_patches(), None);
        pt.insert(0, b"hello");
        assert_eq!(pt.same_length_patches(), None);
    }

    #[test]
    fn same_length_patches_detects_pure_overwrites() {
        let orig = Arc::new(MemSource::new(b"abcdef".to_vec()));
        let mut pt = PieceTable::from_source(orig);

        // No edits: eligible with an empty patch list.
        assert_eq!(pt.same_length_patches(), Some(Vec::new()));

        // Single-byte hex overwrite -> one patch at the file offset.
        pt.overwrite_byte(2, b'Z').unwrap();
        assert_eq!(pt.same_length_patches(), Some(vec![(2, b"Z".to_vec())]));

        // Same-length replace of the first 3 bytes -> merged patch at offset 0.
        pt.replace(0..3, b"123");
        assert_eq!(pt.same_length_patches(), Some(vec![(0, b"123".to_vec())]));

        // Two disjoint overwrite runs -> two patches.
        let orig = Arc::new(MemSource::new(b"0123456789".to_vec()));
        let mut pt = PieceTable::from_source(orig);
        pt.overwrite_byte(1, b'A').unwrap();
        pt.overwrite_byte(5, b'B').unwrap();
        assert_eq!(
            pt.same_length_patches(),
            Some(vec![(1, b"A".to_vec()), (5, b"B".to_vec())])
        );

        // Adjacent overwrite runs merge into one contiguous patch.
        let orig = Arc::new(MemSource::new(b"0123456789".to_vec()));
        let mut pt = PieceTable::from_source(orig);
        pt.overwrite_byte(2, b'A').unwrap();
        pt.overwrite_byte(3, b'B').unwrap();
        assert_eq!(pt.same_length_patches(), Some(vec![(2, b"AB".to_vec())]));
    }

    #[test]
    fn same_length_patches_none_when_content_shifts() {
        // Length change disqualifies.
        let orig = Arc::new(MemSource::new(b"abcdef".to_vec()));
        let mut pt = PieceTable::from_source(orig);
        pt.insert(3, b"XY");
        assert_eq!(pt.same_length_patches(), None);

        let orig = Arc::new(MemSource::new(b"abcdef".to_vec()));
        let mut pt = PieceTable::from_source(orig);
        pt.delete(1..3);
        assert_eq!(pt.same_length_patches(), None);

        // Same total length but content shifted: delete 2 bytes, append 2 bytes at the end.
        // Original bytes after the delete sit at buffer positions different from their file
        // offsets, so in-place patching would corrupt the file.
        let orig = Arc::new(MemSource::new(b"abcdef".to_vec()));
        let mut pt = PieceTable::from_source(orig);
        pt.delete(1..3); // "adef" (4 bytes)
        pt.insert(4, b"XY"); // "adefXY" (6 bytes, same as original length)
        assert_eq!(pt.len(), 6);
        assert_eq!(pt.same_length_patches(), None);

        // Delete + same-length insert at the same spot IS a pure overwrite and stays eligible.
        let orig = Arc::new(MemSource::new(b"abcdef".to_vec()));
        let mut pt = PieceTable::from_source(orig);
        pt.delete(1..3);
        pt.insert(1, b"XY"); // "aXYdef"
        assert_eq!(pt.same_length_patches(), Some(vec![(1, b"XY".to_vec())]));
    }

    #[test]
    fn rebase_to_source_replaces_tree_and_bumps_version() {
        let orig = Arc::new(MemSource::new(b"hello world".to_vec()));
        let mut pt = PieceTable::from_source(orig);
        pt.insert(5, b" there");
        pt.overwrite_byte(0, b'H').unwrap();
        let v_before = pt.version();
        assert!(pt.add_buffer_bytes() > 0);
        assert_eq!(
            read_clamped(&pt, 0, 100).unwrap(),
            b"Hello there world".to_vec()
        );

        // Simulate a successful save: rebase onto the saved content.
        let saved = Arc::new(MemSource::new(read_clamped(&pt, 0, 100).unwrap()));
        pt.rebase_to_source(Arc::clone(&saved) as Arc<dyn TextSource>);

        assert_eq!(pt.version(), v_before.wrapping_add(1));
        assert_eq!(pt.add_buffer_bytes(), 0);
        assert_eq!(pt.len(), 17);
        // Content is unchanged and now reads through the new original source.
        assert_eq!(
            read_clamped(&pt, 0, 100).unwrap(),
            b"Hello there world".to_vec()
        );
        // Editing after rebase still works and stays monotonic.
        pt.overwrite_byte(0, b'h').unwrap();
        assert_eq!(pt.version(), v_before.wrapping_add(2));
        assert_eq!(
            read_clamped(&pt, 0, 100).unwrap(),
            b"hello there world".to_vec()
        );
        // A freshly rebased table with no edits is eligible for empty in-place patching.
        let mut pt2 = PieceTable::from_source(Arc::clone(&saved) as Arc<dyn TextSource>);
        pt2.rebase_to_source(saved);
        assert_eq!(pt2.same_length_patches(), Some(Vec::new()));
    }

    #[test]
    fn rebase_to_empty_source() {
        let mut pt = PieceTable::from_source(Arc::new(MemSource::new(b"x".to_vec())));
        pt.insert(1, b"y");
        pt.rebase_to_source(Arc::new(MemSource::new(Vec::new())));
        assert_eq!(pt.len(), 0);
        assert_eq!(pt.add_buffer_bytes(), 0);
        assert_eq!(pt.same_length_patches(), Some(Vec::new()));
    }

    // ---- 05-03: external-change original swap (SAVE-06) ----

    #[test]
    fn swap_original_keeps_add_pieces_and_bumps_version() {
        let a = Arc::new(MemSource::new(b"abcdef".to_vec()));
        let mut pt = PieceTable::from_source(a);
        pt.insert(3, b"XYZ"); // buffer: "abc" + XYZ + "def"
        let v_before = pt.version();
        assert!(pt.add_buffer_bytes() > 0);

        // Adopt an external change: the original source is replaced (here with a
        // SHORTER one) while every piece — including the add piece — survives.
        let b = Arc::new(MemSource::new(b"AB".to_vec()));
        pt.swap_original(Arc::clone(&b) as Arc<dyn TextSource>);

        assert_eq!(pt.version(), v_before.wrapping_add(1));
        assert!(pt.add_buffer_bytes() > 0, "add-buffer content survives");
        // len() reflects the unchanged piece mix (original pieces keep their lengths).
        assert_eq!(pt.len(), 9);
        // The add piece still reads from the add buffer at its recorded offset.
        assert_eq!(read_clamped(&pt, 3, 3).unwrap(), b"XYZ");
        // Original regions now read through the NEW source.
        assert_eq!(read_clamped(&pt, 0, 2).unwrap(), b"AB");
        // An original range beyond the new source's length surfaces Changed, not panic.
        assert!(pt.read_range(0, &mut [0u8; 3]).unwrap_err().is_changed());
        assert!(pt.read_range(5, &mut [0u8; 2]).unwrap_err().is_changed());
        // Editing after the swap still works and stays monotonic.
        pt.insert(3, b"!");
        assert_eq!(pt.version(), v_before.wrapping_add(2));
    }
}
