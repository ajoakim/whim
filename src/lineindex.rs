//! Sparse, cancellable background line index (D-03, CORE-04, CORE-07).
//!
//! Stores one `u64` cumulative newline count per 64 KiB block (128 KiB per GiB of file).
//! Inside the indexed prefix `line_of`/`offset_of` are exact; beyond it they estimate
//! from the average line length seen so far.

use crate::encoding::{Encoding, Stamped};
use crate::source::{EolKind, SourceError, TextSource, read_clamped};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const BLOCK: u64 = 65_536;
/// One background read. Much smaller than the old 4 MiB so a slow disk or
/// network share cannot hold a scan read (and therefore input response) for
/// long; sequential file-cache reads keep the throughput cost small.
pub const INDEX_READ: usize = 256 * 1024;
pub const BATCH_INTERVAL: Duration = Duration::from_millis(100);
/// After the UI reports input, background scanning stays quiet for this long.
/// Every new input event restarts the window, so continuous typing/scrolling
/// never competes with the foreground for disk or CPU.
const ACTIVITY_QUIET: Duration = Duration::from_millis(300);
const ACTIVITY_POLL: Duration = Duration::from_millis(10);

/// How the background indexer counts newlines (ENC-04, ENC-05).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewlineScan {
    /// Byte-level `\n`/`\r` scans: exact for UTF-8 and every 8-bit legacy
    /// codec, whose trail bytes can never be `0x0A`/`0x0D` (Shift-JIS trail
    /// 0x40-0xFC, GBK/Big5 trail >= 0x40, EUC trail >= 0xA1).
    Bytes,
    /// UTF-16: count only code units equal to U+000A / U+000D. `phase` is the
    /// parity of the global byte offset of the `0x0A`/`0x0D` byte: 0 for
    /// little-endian (BOM or not — the 2-byte BOM keeps parity), 1 for
    /// big-endian. The partner byte of the pair must be `0x00`, so a CJK code
    /// unit like U+4E0A (LE bytes `0A 4E`) is never mistaken for a newline.
    Aligned2 { phase: usize },
}

impl NewlineScan {
    /// The scan mode a document with `encoding` needs.
    pub fn for_encoding(encoding: Encoding) -> Self {
        match encoding {
            Encoding::Utf16Le => Self::Aligned2 { phase: 0 },
            Encoding::Utf16Be => Self::Aligned2 { phase: 1 },
            // UTF-8 and all 8-bit legacy codecs: byte scans are exact.
            _ => Self::Bytes,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exactness {
    Exact,
    Estimated,
}

/// The payload of one line-index message.
///
/// A handler can read it only through [`Stamped::into_value_if`] under the
/// codec the scan started with, so line counts from another codec cannot be
/// installed by accident.
#[derive(Debug)]
pub enum IndexData {
    Batch { cum_tail: Vec<u64>, covered: u64 },
    Done { total_newlines: u64, cr_total: u64 },
    Failed { error: String },
    Cancelled,
}

/// One message from the background indexer.
///
/// The payload, including the cancel signal, sits behind a [`Stamped`], so
/// `Doc::accept` is the only reader. A worker cannot send a bare result.
#[derive(Debug)]
pub struct IndexMsg {
    generation: u64,
    data: Stamped<IndexData>,
}

impl IndexMsg {
    pub fn new(generation: u64, encoding: Encoding, data: IndexData) -> Self {
        Self {
            generation,
            data: Stamped::new(encoding, data),
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Splits off the stamped payload. The value stays unreadable until the
    /// receiver names the live codec in [`Stamped::into_value_if`].
    pub fn into_parts(self) -> (u64, Stamped<IndexData>) {
        (self.generation, self.data)
    }
}

/// Counts LF newlines in `buf` under `scan`; `base` is the global byte offset
/// of `buf[0]`. For aligned scans a partner byte past the buffer end cannot be
/// verified, so a terminator at the very last byte is not counted.
pub fn count_newlines(buf: &[u8], base: u64, scan: NewlineScan) -> u64 {
    match scan {
        NewlineScan::Bytes => memchr::memchr_iter(b'\n', buf).count() as u64,
        NewlineScan::Aligned2 { phase } => {
            let mut n = 0u64;
            for i in memchr::memchr_iter(b'\n', buf) {
                if (base + i as u64) % 2 == phase as u64 && partner_zero(buf, i, phase, buf, 0) {
                    n += 1;
                }
            }
            n
        }
    }
}

/// Returns the offset (relative to `buf`) just past the `need`-th (0-based)
/// newline within the logical window `buf[..limit]`. For aligned scans the
/// result skips the whole 2-byte LF code unit (LE: `pos + 2`; BE: the `0x0A`
/// byte is the unit's second byte, so `pos + 1`), keeping line starts
/// code-unit aligned. `buf` may carry one byte of slack past `limit` for the
/// partner-byte lookahead.
fn nth_newline_end(
    buf: &[u8],
    limit: usize,
    base: u64,
    need: u64,
    scan: NewlineScan,
) -> Option<u64> {
    match scan {
        NewlineScan::Bytes => {
            let pos = memchr::memchr_iter(b'\n', &buf[..limit]).nth(need as usize)?;
            Some(pos as u64 + 1)
        }
        NewlineScan::Aligned2 { phase } => {
            let mut seen = 0u64;
            let mut i = 0usize;
            while i < limit {
                if buf[i] == b'\n'
                    && (base + i as u64) % 2 == phase as u64
                    && partner_zero(buf, i, phase, buf, 0)
                {
                    if seen == need {
                        let width = if phase == 0 { 2 } else { 1 };
                        return Some(i as u64 + width);
                    }
                    seen += 1;
                }
                i += 1;
            }
            None
        }
    }
}

pub struct LineIndex {
    len: u64,
    cum: Vec<u64>,
    /// Byte offsets corresponding to each checkpoint in `cum` (`offsets[0] == 0`).
    /// For an unedited file `offsets[i] == i * BLOCK`; edits shift subsequent offsets and counts.
    offsets: Vec<u64>,
    covered: u64,
    complete: bool,
    cancelled: bool,
    total_newlines: u64,
    cr_total: u64,
    head_avg: Option<f64>,
    /// Newline counting mode (byte vs code-unit aligned), matching the indexer.
    scan: NewlineScan,
}

impl LineIndex {
    pub fn new(len: u64, head: &[u8], scan: NewlineScan) -> Self {
        let head_nl = count_newlines(head, 0, scan);
        let head_avg = if head_nl > 0 {
            Some(head.len() as f64 / head_nl as f64)
        } else {
            None
        };
        let complete = len == 0;
        Self {
            len,
            cum: vec![0],
            offsets: vec![0],
            covered: 0,
            complete,
            cancelled: false,
            total_newlines: 0,
            cr_total: 0,
            head_avg,
            scan,
        }
    }

    /// Incrementally updates checkpoints after an edit replacing `[offset, offset + old_len)`
    /// (containing `old_nl` newlines) with `new_len` bytes (containing `new_nl` newlines) (D-02).
    pub fn apply_edit(
        &mut self,
        offset: u64,
        old_len: u64,
        old_nl: u64,
        new_len: u64,
        new_nl: u64,
    ) {
        let old_end = offset.saturating_add(old_len);
        let byte_delta = new_len as i128 - old_len as i128;
        let nl_delta = new_nl as i128 - old_nl as i128;

        self.len = ((self.len as i128) + byte_delta).max(0) as u64;
        if self.complete {
            self.total_newlines = ((self.total_newlines as i128) + nl_delta).max(0) as u64;
            self.covered = self.len;
        } else if offset <= self.covered {
            self.covered = ((self.covered as i128) + byte_delta).max(0) as u64;
        }

        // Remove any checkpoints strictly inside (offset, old_end] because their byte/newline
        // positions were invalidated by the deleted span; shift checkpoints strictly after old_end.
        let mut new_offsets = Vec::with_capacity(self.offsets.len());
        let mut new_cum = Vec::with_capacity(self.cum.len());
        new_offsets.push(0);
        new_cum.push(0);
        for (&off, &c) in self.offsets.iter().zip(self.cum.iter()).skip(1) {
            if off <= offset {
                new_offsets.push(off);
                new_cum.push(c);
            } else if off > old_end {
                let shifted_off = ((off as i128) + byte_delta).max(0) as u64;
                let shifted_c = ((c as i128) + nl_delta).max(0) as u64;
                new_offsets.push(shifted_off);
                new_cum.push(shifted_c);
            }
        }
        self.offsets = new_offsets;
        self.cum = new_cum;
    }

    pub fn apply(&mut self, data: &IndexData) {
        match data {
            IndexData::Batch { cum_tail, covered } => {
                let start_idx = self.offsets.len() as u64;
                for (i, &c) in cum_tail.iter().enumerate() {
                    self.offsets
                        .push((start_idx + i as u64).saturating_mul(BLOCK));
                    self.cum.push(c);
                }
                self.covered = (*covered).min(self.len);
            }
            IndexData::Done {
                total_newlines,
                cr_total,
            } => {
                self.total_newlines = *total_newlines;
                self.cr_total = *cr_total;
                self.covered = self.len;
                self.complete = true;
            }
            IndexData::Cancelled => {
                self.cancelled = true;
            }
            IndexData::Failed { .. } => {}
        }
    }

    pub fn mark_cancelled(&mut self) {
        self.cancelled = true;
    }

    pub fn is_complete(&self) -> bool {
        self.complete
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    pub fn covered(&self) -> u64 {
        self.covered
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn progress_pct(&self) -> u8 {
        if self.complete || self.len == 0 {
            return 100;
        }
        let pct = (u128::from(self.covered) * 100) / u128::from(self.len);
        pct.min(100) as u8
    }

    pub fn avg_line_bytes(&self) -> Option<f64> {
        let last = *self.cum.last().unwrap_or(&0);
        if last > 0 && self.covered > 0 {
            Some(self.covered as f64 / last as f64)
        } else {
            self.head_avg
        }
    }

    /// 0-based line number of byte `off`.
    pub fn line_of(&self, src: &dyn TextSource, off: u64) -> Result<(u64, Exactness), SourceError> {
        let off = off.min(self.len);
        if off == 0 {
            return Ok((0, Exactness::Exact));
        }
        if off <= self.covered {
            // Find largest checkpoint with offsets[b] <= off.
            let b = self
                .offsets
                .partition_point(|&o| o <= off)
                .saturating_sub(1);
            let blk_start = self.offsets[b];
            let delta = usize::try_from(off.saturating_sub(blk_start)).unwrap_or(0);
            let extra = if delta > 0 {
                let bytes = read_clamped(src, blk_start, delta)?;
                count_newlines(&bytes, blk_start, self.scan)
            } else {
                0
            };
            return Ok((self.cum[b].saturating_add(extra), Exactness::Exact));
        }

        let base = *self.cum.last().unwrap_or(&0);
        let est = match self.avg_line_bytes() {
            Some(avg) if avg > 0.0 => {
                let extra = ((off - self.covered) as f64 / avg) as u64;
                base.saturating_add(extra)
            }
            _ => base,
        };
        Ok((est, Exactness::Estimated))
    }

    /// Byte offset of the start of 0-based line `line0`.
    pub fn offset_of(
        &self,
        src: &dyn TextSource,
        line0: u64,
    ) -> Result<(u64, Exactness), SourceError> {
        if line0 == 0 || self.len == 0 {
            return Ok((0, Exactness::Exact));
        }

        let last_cum = *self.cum.last().unwrap_or(&0);
        let max_exact_line = if self.complete {
            self.total_newlines
        } else {
            last_cum
        };

        if line0 <= max_exact_line {
            if line0 <= last_cum {
                // Find first index i with cum[i] >= line0; then block is b = i - 1 (cum[b] < line0 <= cum[b+1]).
                let idx = self.cum.partition_point(|&c| c < line0);
                let b = idx.saturating_sub(1);
                let blk_start = self.offsets[b];
                let blk_end = self.offsets.get(b + 1).copied().unwrap_or(self.len);
                let scan_len = usize::try_from(blk_end.saturating_sub(blk_start))
                    .map_err(|_| SourceError::Changed)?;
                let need =
                    usize::try_from(line0 - self.cum[b] - 1).map_err(|_| SourceError::Changed)?;
                // One slack byte so an aligned terminator at the window end can
                // verify its code-unit partner.
                let buf = read_clamped(src, blk_start, scan_len + 1)?;
                if let Some(end) =
                    nth_newline_end(&buf, scan_len, blk_start, need as u64, self.scan)
                {
                    return Ok((
                        blk_start.saturating_add(end).min(self.len),
                        Exactness::Exact,
                    ));
                }
                return Err(SourceError::Changed);
            } else {
                // Complete index, line lies in the final partial block.
                let b = self.cum.len().saturating_sub(1);
                let blk_start = self.offsets[b];
                let need =
                    usize::try_from(line0 - last_cum - 1).map_err(|_| SourceError::Changed)?;
                let tail_len = usize::try_from(self.len.saturating_sub(blk_start))
                    .map_err(|_| SourceError::Changed)?;
                let buf = read_clamped(src, blk_start, tail_len + 1)?;
                if let Some(end) =
                    nth_newline_end(&buf, tail_len, blk_start, need as u64, self.scan)
                {
                    return Ok((
                        blk_start.saturating_add(end).min(self.len),
                        Exactness::Exact,
                    ));
                }
                return Err(SourceError::Changed);
            }
        }

        if self.complete {
            // Past last line: return start of last line (or 0 if no newlines).
            return self.offset_of(src, self.total_newlines);
        }

        // Estimate beyond indexed prefix.
        let est = match self.avg_line_bytes() {
            Some(avg) if avg > 0.0 => {
                let delta = (line0.saturating_sub(last_cum) as f64) * avg;
                let off = (self.covered as f64 + delta).min((self.len - 1) as f64);
                (off.max(0.0) as u64).min(self.len - 1)
            }
            _ => self.len - 1,
        };
        Ok((est, Exactness::Estimated))
    }

    pub fn total_lines(&self) -> (u64, Exactness) {
        if self.complete {
            return (self.total_newlines.saturating_add(1), Exactness::Exact);
        }
        let min_lines = self.cum.last().copied().unwrap_or(0).saturating_add(1);
        let est = match self.avg_line_bytes() {
            Some(avg) if avg > 0.0 => {
                let by_avg = ((self.len as f64 / avg) as u64).saturating_add(1);
                min_lines.max(by_avg)
            }
            _ => min_lines,
        };
        (est, Exactness::Estimated)
    }

    pub fn eol(&self) -> Option<EolKind> {
        if !self.complete {
            return None;
        }
        if self.total_newlines == 0 {
            // No `\n` at all: any `\r` is a lone CR terminator (classic Mac).
            Some(if self.cr_total > 0 {
                EolKind::Cr
            } else {
                EolKind::Unknown
            })
        } else if self.cr_total == 0 {
            Some(EolKind::Lf)
        } else if self.cr_total == self.total_newlines {
            Some(EolKind::Crlf)
        } else {
            Some(EolKind::Mixed)
        }
    }

    #[cfg(test)]
    pub(crate) fn checkpoints(&self) -> usize {
        self.cum.len()
    }
}

pub struct IndexJob {
    pub generation: u64,
    pub cancel: Arc<AtomicBool>,
    pub rx: Receiver<IndexMsg>,
    activity: Arc<AtomicU64>,
    handle: Option<JoinHandle<()>>,
}

impl IndexJob {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Tells the indexer that the user is interacting. The worker pauses for a
    /// short quiet period before its next read, keeping scrolling and typing
    /// responsive while a huge file is still being indexed.
    pub fn mark_activity(&self) {
        self.activity.fetch_add(1, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn activity_count(&self) -> u64 {
        self.activity.load(Ordering::Relaxed)
    }

    pub fn is_finished(&self) -> bool {
        self.handle.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for IndexJob {
    fn drop(&mut self) {
        // Cancel only; never block the UI thread by joining.
        self.cancel();
    }
}

pub fn spawn_indexer(
    generation: u64,
    src: Box<dyn TextSource>,
    notify: Box<dyn Fn() + Send>,
    encoding: Encoding,
) -> IndexJob {
    // The scan derives from the codec here, so the counting rule and the stamp
    // on every message cannot disagree.
    let scan = NewlineScan::for_encoding(encoding);
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_w = Arc::clone(&cancel);
    let activity = Arc::new(AtomicU64::new(0));
    let activity_w = Arc::clone(&activity);
    let (tx, rx) = mpsc::channel();

    let handle = std::thread::spawn(move || {
        lower_background_priority();
        let len = src.len();
        if len == 0 {
            if tx
                .send(IndexMsg::new(
                    generation,
                    encoding,
                    IndexData::Done {
                        total_newlines: 0,
                        cr_total: 0,
                    },
                ))
                .is_ok()
            {
                notify();
            }
            return;
        }

        let mut buf = vec![0u8; INDEX_READ];
        let mut pos = 0u64;
        let mut total_nl = 0u64;
        let mut cr_total = 0u64;
        let mut pending: Vec<u64> = Vec::new();
        let mut covered = 0u64;
        let mut last_sent = Instant::now();
        // Start from zero, not the current value: an input event that lands
        // between spawn and this thread's first check must still pause the scan.
        let mut seen_activity = 0;
        let mut quiet_until = Instant::now();

        while pos < len {
            if cancel_w.load(Ordering::Relaxed) {
                send_cancelled(&tx, generation, encoding, &notify);
                return;
            }

            // Yield to the foreground while the user is active. A single scan
            // read is allowed to finish, then the next read waits for quiet.
            if wait_for_quiet(&cancel_w, &activity_w, &mut seen_activity, &mut quiet_until) {
                send_cancelled(&tx, generation, encoding, &notify);
                return;
            }

            let step = (len - pos).min(INDEX_READ as u64) as usize;
            if let Err(e) = src.read_range(pos, &mut buf[..step]) {
                if tx
                    .send(IndexMsg::new(
                        generation,
                        encoding,
                        IndexData::Failed {
                            error: e.to_string(),
                        },
                    ))
                    .is_ok()
                {
                    notify();
                }
                return;
            }

            let mut off = 0usize;
            while off < step {
                let rem = step - off;
                let blk_len = rem.min(BLOCK as usize);
                let slice = &buf[off..off + blk_len];
                let (nl, cr) = match scan {
                    NewlineScan::Bytes => (
                        memchr::memchr_iter(b'\n', slice).count() as u64,
                        memchr::memchr_iter(b'\r', slice).count() as u64,
                    ),
                    NewlineScan::Aligned2 { phase } => {
                        count_aligned(slice, pos.saturating_add(off as u64), phase, &buf, off)
                    }
                };
                total_nl = total_nl.saturating_add(nl);
                cr_total = cr_total.saturating_add(cr);
                if blk_len == BLOCK as usize {
                    covered = covered.saturating_add(BLOCK);
                    pending.push(total_nl);
                }
                off += blk_len;
            }
            pos = pos.saturating_add(step as u64);

            if !pending.is_empty() && last_sent.elapsed() >= BATCH_INTERVAL {
                let cum_tail = std::mem::take(&mut pending);
                if tx
                    .send(IndexMsg::new(
                        generation,
                        encoding,
                        IndexData::Batch { cum_tail, covered },
                    ))
                    .is_err()
                {
                    return;
                }
                notify();
                last_sent = Instant::now();
            }
        }

        if !pending.is_empty() {
            if tx
                .send(IndexMsg::new(
                    generation,
                    encoding,
                    IndexData::Batch {
                        cum_tail: pending,
                        covered,
                    },
                ))
                .is_err()
            {
                return;
            }
            notify();
        }
        if tx
            .send(IndexMsg::new(
                generation,
                encoding,
                IndexData::Done {
                    total_newlines: total_nl,
                    cr_total,
                },
            ))
            .is_ok()
        {
            notify();
        }
    });

    IndexJob {
        generation,
        cancel,
        rx,
        activity,
        handle: Some(handle),
    }
}

fn send_cancelled(
    tx: &mpsc::Sender<IndexMsg>,
    generation: u64,
    encoding: Encoding,
    notify: &(dyn Fn() + Send),
) {
    if tx
        .send(IndexMsg::new(generation, encoding, IndexData::Cancelled))
        .is_ok()
    {
        notify();
    }
}

/// Waits for the activity quiet window, extending it on every new input mark.
/// Returns `true` when cancellation was requested during the wait.
fn wait_for_quiet(
    cancel: &AtomicBool,
    activity: &AtomicU64,
    seen: &mut u64,
    quiet_until: &mut Instant,
) -> bool {
    let mut latest = activity.load(Ordering::Relaxed);
    if latest != *seen {
        *seen = latest;
        *quiet_until = Instant::now() + ACTIVITY_QUIET;
    }
    while Instant::now() < *quiet_until {
        if cancel.load(Ordering::Relaxed) {
            return true;
        }
        latest = activity.load(Ordering::Relaxed);
        if latest != *seen {
            *seen = latest;
            *quiet_until = Instant::now() + ACTIVITY_QUIET;
        }
        std::thread::sleep(ACTIVITY_POLL);
    }
    false
}

/// Background scanning must never starve the UI thread of CPU.
#[cfg(windows)]
fn lower_background_priority() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
    // SAFETY: both calls operate on the current thread; failure is harmless.
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

#[cfg(not(windows))]
fn lower_background_priority() {}

/// Counts UTF-16-aligned LF/CR code units in `slice` (ENC-04).
///
/// `base` is the global byte offset of `slice` and `phase` the parity that the
/// `0x0A`/`0x0D` byte must have. A candidate only counts when the other byte
/// of its code unit is `0x00`, so CJK units like U+4E0A (LE `0A 4E`) are not
/// newlines. A partner byte sitting just past the block boundary is looked up
/// in `buf` (the whole read chunk), which keeps block-sized slices exact.
fn count_aligned(slice: &[u8], base: u64, phase: usize, buf: &[u8], buf_off: usize) -> (u64, u64) {
    let mut nl = 0u64;
    let mut cr = 0u64;
    for i in memchr::memchr_iter(b'\n', slice) {
        if (base + i as u64) % 2 == phase as u64 && partner_zero(slice, i, phase, buf, buf_off) {
            nl += 1;
        }
    }
    for i in memchr::memchr_iter(b'\r', slice) {
        if (base + i as u64) % 2 == phase as u64 && partner_zero(slice, i, phase, buf, buf_off) {
            cr += 1;
        }
    }
    (nl, cr)
}

/// True when the code-unit partner of the terminator byte at `slice[i]` is `0x00`.
fn partner_zero(slice: &[u8], i: usize, phase: usize, buf: &[u8], buf_off: usize) -> bool {
    if phase == 0 {
        // LE: the `0x0A`/`0x0D` low byte sits at an even offset; the `0x00`
        // high byte follows (possibly in the next block of the same chunk).
        if i + 1 < slice.len() {
            slice[i + 1] == 0
        } else {
            buf.get(buf_off + i + 1) == Some(&0)
        }
    } else {
        // BE: the `0x0A`/`0x0D` low byte sits at an odd offset; the `0x00`
        // high byte precedes it. `i == 0` would need the previous chunk; block
        // and chunk offsets are always even, so parity excludes that case.
        i >= 1 && slice[i - 1] == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::MemSource;
    use crate::testutil::{XorShift, fixtures};
    use std::sync::atomic::AtomicUsize;

    struct ZeroSource(u64);

    impl TextSource for ZeroSource {
        fn len(&self) -> u64 {
            self.0
        }
        fn version(&self) -> u64 {
            0
        }
        fn read_range(&self, start: u64, buf: &mut [u8]) -> Result<(), SourceError> {
            let end = start
                .checked_add(buf.len() as u64)
                .ok_or(SourceError::Changed)?;
            if end > self.0 {
                return Err(SourceError::Changed);
            }
            buf.fill(0);
            Ok(())
        }
    }

    struct FailingSource {
        len: u64,
        fail_at: u64,
    }

    struct GatedSource {
        len: u64,
        started: std::sync::Mutex<Option<mpsc::Sender<()>>>,
        gate: std::sync::Mutex<Option<mpsc::Receiver<()>>>,
        reads: std::sync::Arc<AtomicU64>,
    }

    impl TextSource for GatedSource {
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
            self.reads.fetch_add(1, Ordering::Relaxed);
            if let Some(tx) = self
                .started
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
            {
                let _ = tx.send(());
                if let Some(rx) = self.gate.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    let _ = rx.recv_timeout(Duration::from_secs(5));
                }
            }
            buf.fill(b'a');
            Ok(())
        }
    }

    impl TextSource for FailingSource {
        fn len(&self) -> u64 {
            self.len
        }
        fn version(&self) -> u64 {
            0
        }
        fn read_range(&self, start: u64, buf: &mut [u8]) -> Result<(), SourceError> {
            if start >= self.fail_at {
                return Err(SourceError::Changed);
            }
            buf.fill(b'a');
            Ok(())
        }
    }

    /// Reads a worker message under the codec it carries. Tests only: the app
    /// reads through `Doc::accept`, under the live document codec.
    fn msg_data(msg: IndexMsg) -> IndexData {
        let (_, stamped) = msg.into_parts();
        let encoding = stamped.stamp().encoding();
        stamped
            .into_value_if(encoding)
            .expect("a message can be read under its own codec")
    }

    fn drain(idx: &mut LineIndex, job: &IndexJob) -> usize {
        let mut msgs = 0;
        loop {
            let msg = job.rx.recv_timeout(Duration::from_secs(10)).unwrap();
            msgs += 1;
            let data = msg_data(msg);
            let done = matches!(
                data,
                IndexData::Done { .. } | IndexData::Failed { .. } | IndexData::Cancelled
            );
            idx.apply(&data);
            if done {
                break;
            }
        }
        msgs
    }

    #[test]
    fn matches_reference() {
        let mut rng = XorShift::new(2026);
        let rates = [0u32, 1, 5];
        for case in 0..30 {
            let len = if case == 0 {
                0
            } else {
                rng.below(600 * 1024) as usize
            };
            let rate = rates[case % rates.len()];
            let data = fixtures::random_text(&mut rng, len, rate);
            let head = &data[..data.len().min(65_536)];
            let mut idx = LineIndex::new(data.len() as u64, head, NewlineScan::Bytes);
            let job = spawn_indexer(
                1,
                Box::new(MemSource::new(data.clone())),
                Box::new(|| {}),
                Encoding::Utf8,
            );
            drain(&mut idx, &job);
            assert!(idx.is_complete());

            let src = MemSource::new(data.clone());
            let mut checks = 0;
            while checks < 20 && !data.is_empty() {
                let off = rng.below(data.len() as u64);
                let expected = memchr::memchr_iter(b'\n', &data[..off as usize]).count() as u64;
                let (got, ex) = idx.line_of(&src, off).unwrap();
                assert_eq!(ex, Exactness::Exact);
                assert_eq!(got, expected);

                let (start_off, ex2) = idx.offset_of(&src, got).unwrap();
                assert_eq!(ex2, Exactness::Exact);
                assert!(start_off <= off);
                if got < idx.total_newlines {
                    let (next_off, _) = idx.offset_of(&src, got + 1).unwrap();
                    assert!(off < next_off);
                }
                checks += 1;
            }
        }
    }

    #[test]
    fn partial_exact_prefix() {
        let mut data = Vec::new();
        for i in 0..20_000 {
            data.extend_from_slice(format!("line {i:05}\n").as_bytes());
        }
        let src = MemSource::new(data.clone());
        let mut idx = LineIndex::new(data.len() as u64, &data[..65_536], NewlineScan::Bytes);

        let c1 = memchr::memchr_iter(b'\n', &data[..65_536]).count() as u64;
        let c2 = c1 + memchr::memchr_iter(b'\n', &data[65_536..131_072]).count() as u64;
        idx.apply(&IndexData::Batch {
            cum_tail: vec![c1, c2],
            covered: 131_072,
        });

        let (l_in, ex_in) = idx.line_of(&src, 100_000).unwrap();
        assert_eq!(ex_in, Exactness::Exact);
        assert_eq!(
            l_in,
            memchr::memchr_iter(b'\n', &data[..100_000]).count() as u64
        );

        let mut prev = 0;
        for off in (131_073..data.len() as u64).step_by(4096) {
            let (l, ex) = idx.line_of(&src, off).unwrap();
            assert_eq!(ex, Exactness::Estimated);
            assert!(l >= prev);
            prev = l;
        }
    }

    #[test]
    fn offset_of_estimate() {
        let mut data = Vec::new();
        for i in 0..20_000 {
            data.extend_from_slice(format!("line {i:05}\n").as_bytes());
        }
        let src = MemSource::new(data.clone());
        let mut idx = LineIndex::new(data.len() as u64, &data[..65_536], NewlineScan::Bytes);
        let c1 = memchr::memchr_iter(b'\n', &data[..65_536]).count() as u64;
        idx.apply(&IndexData::Batch {
            cum_tail: vec![c1],
            covered: 65_536,
        });

        let mut prev = 0;
        for line in (c1 + 10..25_000).step_by(500) {
            let (off, ex) = idx.offset_of(&src, line).unwrap();
            assert_eq!(ex, Exactness::Estimated);
            assert!(off < data.len() as u64);
            assert!(off >= prev);
            prev = off;
        }
    }

    #[test]
    fn no_newlines() {
        let data = fixtures::long_line(200_000);
        let mut idx = LineIndex::new(data.len() as u64, &data[..65_536], NewlineScan::Bytes);
        let job = spawn_indexer(
            1,
            Box::new(MemSource::new(data.clone())),
            Box::new(|| {}),
            Encoding::Utf8,
        );
        drain(&mut idx, &job);
        assert_eq!(idx.total_lines(), (1, Exactness::Exact));
        let src = MemSource::new(data);
        assert_eq!(idx.line_of(&src, 150_000).unwrap(), (0, Exactness::Exact));
    }

    #[test]
    fn eol_from_counts() {
        for (bytes, expected) in [
            (b"a\nb\nc\n".to_vec(), EolKind::Lf),
            (b"a\r\nb\r\n".to_vec(), EolKind::Crlf),
            (b"a\r\nb\n".to_vec(), EolKind::Mixed),
            (b"no newlines".to_vec(), EolKind::Unknown),
            // Lone CRs only (ENC-03): no `\n` counted, so every `\r` is one.
            (b"a\rb\rc".to_vec(), EolKind::Cr),
        ] {
            let mut idx = LineIndex::new(bytes.len() as u64, &bytes, NewlineScan::Bytes);
            assert_eq!(idx.eol(), None);
            let job = spawn_indexer(
                1,
                Box::new(MemSource::new(bytes)),
                Box::new(|| {}),
                Encoding::Utf8,
            );
            drain(&mut idx, &job);
            assert_eq!(idx.eol(), Some(expected));
        }
    }

    #[test]
    fn worker_cancel() {
        let sixty_four_gib = 64u64 * 1024 * 1024 * 1024;
        let job = spawn_indexer(
            1,
            Box::new(ZeroSource(sixty_four_gib)),
            Box::new(|| {}),
            Encoding::Utf8,
        );
        std::thread::sleep(Duration::from_millis(50));
        job.cancel();
        let t0 = Instant::now();
        let mut saw_cancel = false;
        while t0.elapsed() < Duration::from_secs(2) {
            match job.rx.recv_timeout(Duration::from_millis(500)) {
                Ok(msg) => match msg_data(msg) {
                    IndexData::Cancelled => {
                        saw_cancel = true;
                        break;
                    }
                    _ => continue,
                },
                Err(_) => break,
            }
        }
        assert!(saw_cancel);
        assert!(t0.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn worker_yields_after_ui_activity() {
        let (started_tx, started_rx) = mpsc::channel();
        let (gate_tx, gate_rx) = mpsc::channel();
        let reads = std::sync::Arc::new(AtomicU64::new(0));
        let src = GatedSource {
            len: 8 * 1024 * 1024,
            started: std::sync::Mutex::new(Some(started_tx)),
            gate: std::sync::Mutex::new(Some(gate_rx)),
            reads: std::sync::Arc::clone(&reads),
        };
        let job = spawn_indexer(1, Box::new(src), Box::new(|| {}), Encoding::Utf8);
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("indexer never started its first read");
        job.mark_activity();
        let released = Instant::now();
        gate_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            reads.load(Ordering::Relaxed),
            1,
            "the scan kept reading during the activity quiet window"
        );

        loop {
            let msg = job.rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if matches!(msg_data(msg), IndexData::Done { .. }) {
                break;
            }
        }
        assert!(
            released.elapsed() >= Duration::from_millis(250),
            "activity did not delay background indexing"
        );
    }

    #[test]
    fn worker_cancel_after_blocked_read_is_quick() {
        let (started_tx, started_rx) = mpsc::channel();
        let (gate_tx, gate_rx) = mpsc::channel();
        let src = GatedSource {
            len: 8 * 1024 * 1024,
            started: std::sync::Mutex::new(Some(started_tx)),
            gate: std::sync::Mutex::new(Some(gate_rx)),
            reads: std::sync::Arc::new(AtomicU64::new(0)),
        };
        let job = spawn_indexer(1, Box::new(src), Box::new(|| {}), Encoding::Utf8);
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("indexer never started its first read");
        job.cancel();
        let released = Instant::now();
        gate_tx.send(()).unwrap();

        loop {
            let msg = job.rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if matches!(msg_data(msg), IndexData::Cancelled) {
                break;
            }
        }
        assert!(released.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn quiet_window_honors_a_mark_before_the_worker_starts() {
        let cancel = AtomicBool::new(false);
        let activity = AtomicU64::new(1);
        let mut seen = 0u64;
        let mut quiet_until = Instant::now();
        let t0 = Instant::now();
        assert!(!wait_for_quiet(
            &cancel,
            &activity,
            &mut seen,
            &mut quiet_until,
        ));
        assert!(
            t0.elapsed() >= Duration::from_millis(250),
            "an input mark from before the worker loop did not pause it"
        );
        assert_eq!(seen, 1);
    }

    #[cfg(windows)]
    #[test]
    fn background_thread_priority_is_below_normal() {
        let priority = std::thread::spawn(|| {
            lower_background_priority();
            // SAFETY: queries the priority of the current (test) thread.
            unsafe {
                windows_sys::Win32::System::Threading::GetThreadPriority(
                    windows_sys::Win32::System::Threading::GetCurrentThread(),
                )
            }
        })
        .join()
        .unwrap();
        assert!(
            priority < windows_sys::Win32::System::Threading::THREAD_PRIORITY_NORMAL,
            "background indexer priority was {priority}"
        );
    }

    #[test]
    fn worker_batches_throttled() {
        let len = 32u64 * 1024 * 1024;
        let notifies = Arc::new(AtomicUsize::new(0));
        let n2 = Arc::clone(&notifies);
        let t0 = Instant::now();
        let job = spawn_indexer(
            1,
            Box::new(ZeroSource(len)),
            Box::new(move || {
                n2.fetch_add(1, Ordering::Relaxed);
            }),
            Encoding::Utf8,
        );
        let mut batches = 0usize;
        let mut dones = 0usize;
        let mut total_msgs = 0usize;
        loop {
            let msg = job.rx.recv_timeout(Duration::from_secs(10)).unwrap();
            total_msgs += 1;
            match msg.into_parts().1.into_value_if(Encoding::Utf8) {
                Some(IndexData::Batch { .. }) => batches += 1,
                Some(IndexData::Done { .. }) => {
                    dones += 1;
                    break;
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        let elapsed_ms = t0.elapsed().as_millis() as usize;
        assert_eq!(dones, 1);
        assert!(
            batches <= elapsed_ms / 100 + 2,
            "batches={batches}, ms={elapsed_ms}"
        );
        // Wait briefly for the final notify().
        for _ in 0..50 {
            if notifies.load(Ordering::Relaxed) == total_msgs {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(notifies.load(Ordering::Relaxed), total_msgs);
    }

    #[test]
    fn worker_failed() {
        let src = FailingSource {
            len: 8 * 1024 * 1024,
            fail_at: 4 * 1024 * 1024,
        };
        let job = spawn_indexer(1, Box::new(src), Box::new(|| {}), Encoding::Utf8);
        let mut failed = false;
        while let Ok(msg) = job.rx.recv_timeout(Duration::from_secs(5)) {
            if matches!(
                msg.into_parts().1.into_value_if(Encoding::Utf8),
                Some(IndexData::Failed { .. })
            ) {
                failed = true;
                break;
            }
        }
        assert!(failed);
    }

    #[test]
    fn memory_per_block() {
        let len = 10u64 * 1024 * 1024;
        let mut idx = LineIndex::new(len, &[], NewlineScan::Bytes);
        let job = spawn_indexer(
            1,
            Box::new(ZeroSource(len)),
            Box::new(|| {}),
            Encoding::Utf8,
        );
        drain(&mut idx, &job);
        assert_eq!(idx.checkpoints(), (len / BLOCK) as usize + 1);
    }

    #[test]
    fn incremental_edit_keeps_line_numbers_exact() {
        use crate::piecetable::PieceTable;
        let mut data = Vec::new();
        for i in 0..10_000 {
            data.extend_from_slice(format!("row-{i:05}\n").as_bytes());
        }
        let mut pt = PieceTable::from_source(Arc::new(MemSource::new(data.clone())));
        let mut idx = LineIndex::new(data.len() as u64, &data[..65_536], NewlineScan::Bytes);
        let job = spawn_indexer(
            1,
            Box::new(MemSource::new(data.clone())),
            Box::new(|| {}),
            Encoding::Utf8,
        );
        drain(&mut idx, &job);
        assert!(idx.is_complete());

        // Insert 3 newlines near start.
        let ins = b"new1\nnew2\nnew3\n";
        pt.insert(10, ins);
        idx.apply_edit(10, 0, 0, ins.len() as u64, 3);

        // Delete a span across a 64 KiB boundary.
        let del_start = 65_000u64;
        let del_len = 2_000u64;
        let old = read_clamped(&pt, del_start, del_len as usize).unwrap();
        let old_nl = memchr::memchr_iter(b'\n', &old).count() as u64;
        pt.delete(del_start..del_start + del_len);
        idx.apply_edit(del_start, del_len, old_nl, 0, 0);

        let full = read_clamped(&pt, 0, pt.len() as usize).unwrap();
        for probe in [
            0u64,
            5,
            25,
            1_000,
            65_000,
            66_000,
            80_000,
            full.len() as u64 - 1,
        ] {
            let expected = memchr::memchr_iter(b'\n', &full[..probe as usize]).count() as u64;
            let (got, ex) = idx.line_of(&pt, probe).unwrap();
            assert_eq!(ex, Exactness::Exact);
            assert_eq!(got, expected, "probe={probe}");
        }
    }

    /// Encodes `lines` as UTF-16LE with `\n` separators (no trailing newline),
    /// interleaving a U+4E0A char (LE bytes `0A 4E`) into each line so a naive
    /// byte scan would over-count newlines.
    fn utf16le_fixture(lines: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            if i > 0 {
                out.extend_from_slice(&[0x0A, 0x00]); // LF code unit
            }
            for u in line.encode_utf16() {
                out.extend_from_slice(&u.to_le_bytes());
            }
            // Sprinkle U+4E0A (a false-newline byte pair) mid-line.
            for u in "\u{4E0A}\u{4E0A}".encode_utf16() {
                out.extend_from_slice(&u.to_le_bytes());
            }
        }
        out
    }

    #[test]
    fn aligned_utf16_counts_true_newlines() {
        // 3000 lines of UTF-16LE, each carrying two U+4E0A chars whose LE
        // bytes are `0A 4E`. A byte-level scan sees 2 extra `0x0A` per line;
        // the aligned scan must count exactly the 2999 real LF separators.
        let lines: Vec<String> = (0..3000).map(|i| format!("row-{i}")).collect();
        let refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
        let data = utf16le_fixture(&refs);
        let true_newlines = 2999u64;

        let mut idx = LineIndex::new(
            data.len() as u64,
            &data[..data.len().min(65_536)],
            NewlineScan::for_encoding(crate::encoding::Encoding::Utf16Le),
        );
        let job = spawn_indexer(
            1,
            Box::new(MemSource::new(data.clone())),
            Box::new(|| {}),
            crate::encoding::Encoding::Utf16Le,
        );
        drain(&mut idx, &job);
        assert!(idx.is_complete());
        assert_eq!(
            idx.total_newlines, true_newlines,
            "aligned scan must ignore U+4E0A false newlines"
        );

        // line_of is exact and agrees with a code-unit-aligned reference count.
        let src = MemSource::new(data.clone());
        let probe = 40_000u64.min(data.len() as u64 - 2) & !1u64; // even byte offset
        let (got, ex) = idx.line_of(&src, probe).unwrap();
        assert_eq!(ex, Exactness::Exact);
        // Reference: count LF code units before `probe`.
        let mut expected = 0u64;
        let mut b = 0usize;
        while b + 1 < probe as usize {
            if data[b] == 0x0A && data[b + 1] == 0x00 {
                expected += 1;
            }
            b += 2;
        }
        assert_eq!(got, expected, "probe={probe}");
    }

    #[test]
    fn aligned_utf16_be_counts_true_newlines() {
        // Big-endian: LF is `00 0A`, so the `0x0A` byte sits at odd offsets.
        let mut data = Vec::new();
        for i in 0..500u32 {
            if i > 0 {
                data.extend_from_slice(&[0x00, 0x0A]);
            }
            for u in format!("row-{i}").encode_utf16() {
                data.extend_from_slice(&u.to_be_bytes());
            }
            for u in "\u{4E0A}".encode_utf16() {
                data.extend_from_slice(&u.to_be_bytes()); // BE bytes `4E 0A`
            }
        }
        let mut idx = LineIndex::new(
            data.len() as u64,
            &data,
            NewlineScan::for_encoding(crate::encoding::Encoding::Utf16Be),
        );
        let job = spawn_indexer(
            1,
            Box::new(MemSource::new(data)),
            Box::new(|| {}),
            crate::encoding::Encoding::Utf16Be,
        );
        drain(&mut idx, &job);
        assert_eq!(
            idx.total_newlines, 499,
            "BE aligned scan counts real LFs only"
        );
    }

    #[test]
    fn newline_scan_for_encoding() {
        use crate::encoding::Encoding;
        assert_eq!(
            NewlineScan::for_encoding(Encoding::Utf16Le),
            NewlineScan::Aligned2 { phase: 0 }
        );
        assert_eq!(
            NewlineScan::for_encoding(Encoding::Utf16Be),
            NewlineScan::Aligned2 { phase: 1 }
        );
        // UTF-8 and every 8-bit legacy codec use exact byte scans.
        for enc in [
            Encoding::Utf8,
            Encoding::Latin1,
            Encoding::ShiftJis,
            Encoding::Gbk,
            Encoding::Big5,
            Encoding::EucJp,
            Encoding::EucKr,
            Encoding::EucTw,
        ] {
            assert_eq!(NewlineScan::for_encoding(enc), NewlineScan::Bytes);
        }
    }

    #[test]
    fn legacy_jump_is_estimated_then_exact() {
        // ENC-05: jumps into a legacy-encoded file are approximate until the
        // background index covers the region, then exact.
        use crate::encoding::Encoding;
        let text: String = (0..2000).map(|i| format!("日本語の行 {i}\n")).collect();
        let bytes = Encoding::ShiftJis
            .encoding_rs()
            .encode(&text)
            .0
            .into_owned();
        let src = MemSource::new(bytes.clone());

        let mut idx = LineIndex::new(
            bytes.len() as u64,
            &bytes[..bytes.len().min(65_536)],
            NewlineScan::Bytes,
        );
        // Before any batch arrives, everything past offset 0 is estimated.
        let probe = (bytes.len() as u64 / 2) & !1u64;
        let (_, ex) = idx.line_of(&src, probe).unwrap();
        assert_eq!(ex, Exactness::Estimated);

        let job = spawn_indexer(
            1,
            Box::new(MemSource::new(bytes.clone())),
            Box::new(|| {}),
            Encoding::Utf8,
        );
        drain(&mut idx, &job);
        assert!(idx.is_complete());
        let (got, ex) = idx.line_of(&src, probe).unwrap();
        assert_eq!(ex, Exactness::Exact);
        let expected = memchr::memchr_iter(b'\n', &bytes[..probe as usize]).count() as u64;
        assert_eq!(got, expected);
    }

    #[test]
    fn byte_scan_exact_for_legacy_codecs() {
        // ENC-05: for every 8-bit legacy codec, a multi-line string encodes so
        // that `0x0A` appears only at real line boundaries (trail bytes are
        // never `0x0A`), making byte-level newline counting exact.
        use crate::encoding::Encoding;
        let text = "café 日本語 中文 한국어\nsecond 中文 line\nthird日本語\n";
        for enc in [
            Encoding::Latin1,
            Encoding::ShiftJis,
            Encoding::Gbk,
            Encoding::Big5,
            Encoding::EucJp,
            Encoding::EucKr,
            Encoding::EucTw,
        ] {
            let bytes = enc.encoding_rs().encode(text).0.into_owned();
            let nl_positions: Vec<usize> = memchr::memchr_iter(b'\n', &bytes).collect();
            // The encoded text must contain exactly the 3 real newlines, and
            // each must be a genuine separator (the codec never emits 0x0A as
            // a trail byte), so the count equals the source newline count.
            assert_eq!(
                nl_positions.len(),
                3,
                "codec {enc:?} produced {} newlines",
                nl_positions.len()
            );
            // No 0x0D trail bytes either (CR count stays at zero for LF text).
            assert_eq!(
                memchr::memchr_iter(b'\r', &bytes).count(),
                0,
                "codec {enc:?} emitted a stray CR"
            );
        }
    }
}
