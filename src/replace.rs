//! Streaming replace planning (SRCH-04, SRCH-05).
//!
//! Replace All never makes a second whole-file copy. The source is scanned once
//! through [`search::scan_with_progress`], and only the matched spans plus their
//! replacement bytes are retained. Spans are exact file byte offsets and are
//! applied in descending order by [`crate::doc::Doc::apply_replace_plan`], so a
//! later replacement cannot shift an earlier one.
//!
//! Replacement templates are expanded on the decoded match text (regex mode) and
//! encoded with the document's codec. A plan is proportional to the matched and
//! replacement text, never to the file size: replacing a 10-byte word in a 20 GB
//! log stores only the matches.

use crate::encoding::{Encoding, Stamped};
use crate::search::{self, CompiledQuery, ScanConfig, SearchMatch};
use crate::source::{SourceError, TextSource};
use crate::undo::UndoEntry;
use std::ops::Range;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const PROGRESS_CHUNKS: u32 = 16;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

/// Memory budget for one Replace All: the plan plus the undo group that
/// applying it creates.
///
/// A match count alone is the wrong bound. It rejects a legitimate bulk replace
/// (cleaning a large CSV) where every match is tiny, while a handful of large
/// replacements can exhaust memory long before the count is reached. Charging
/// what the transaction actually retains — span structures, the replacement
/// bytes (moved from the plan into the undo entry, never held twice), and the
/// removed bytes undo must restore — keeps the peak near this number instead of
/// several times it. At the charge below this allows roughly 860,000 empty or
/// one-byte replacements, or about 250 one-megabyte ones.
pub const MAX_REPLACE_BYTES: usize = 256 * 1024 * 1024;

/// Bytes charged per span before its byte payloads.
///
/// `ReplaceSpan` is charged 3x because during `Vec` growth the old and new
/// arrays coexist, so a span can occupy three structs' worth at the peak.
/// `UndoEntry` is collected into a `Vec` with an exact capacity, so it is
/// charged once. The 64 bytes cover the temporary span-order vector and
/// per-allocation headers.
const SPAN_OVERHEAD_BYTES: usize =
    std::mem::size_of::<ReplaceSpan>() * 3 + std::mem::size_of::<UndoEntry>() + 64;

/// One replacement at exact file byte offsets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplaceSpan {
    pub range: Range<u64>,
    pub bytes: Vec<u8>,
}

/// A complete, sorted Replace All plan.
///
/// `spans` are ascending and non-overlapping. The bytes only cover the
/// replacement text; the source remains streamed and is never copied whole.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReplacePlan {
    pub spans: Vec<ReplaceSpan>,
    pub scanned: u64,
    pub total_matches: u64,
}

impl ReplacePlan {
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    /// Bytes retained for replacement text (not source bytes).
    pub fn byte_len(&self) -> u64 {
        self.spans.iter().map(|span| span.bytes.len() as u64).sum()
    }

    /// Offset of the earliest replacement, if any.
    pub fn first_offset(&self) -> Option<u64> {
        self.spans.first().map(|span| span.range.start)
    }
}

/// Why a replacement plan could not be built.
#[derive(Debug)]
pub enum ReplaceError {
    /// The caller cancelled before a plan was committed.
    Cancelled,
    /// The source could not be read.
    Source(SourceError),
    /// The replacement text cannot be represented in the document's codec.
    Encoding(String),
    /// The scanner found an unsafe span layout or exceeded its match bound.
    Scan(String),
}

impl std::fmt::Display for ReplaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("replace cancelled"),
            Self::Source(error) => error.fmt(f),
            Self::Encoding(message) | Self::Scan(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ReplaceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Source(error) => Some(error),
            _ => None,
        }
    }
}

impl From<SourceError> for ReplaceError {
    fn from(error: SourceError) -> Self {
        Self::Source(error)
    }
}

/// Handle to a running replace-plan worker. Dropping it requests cancellation
/// without joining the UI thread; no plan is applied by the worker itself.
///
/// The codec travels inside the `Done` payload ([`Stamped`]), not on the job, so
/// there is no separate stamp to forget to check.
pub struct ReplaceJob {
    pub generation: u64,
    pub cancel: Arc<AtomicBool>,
    pub rx: Receiver<ReplaceMsg>,
    handle: JoinHandle<()>,
}

impl ReplaceJob {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub fn try_recv(&self) -> Result<ReplaceMsg, TryRecvError> {
        self.rx.try_recv()
    }

    pub fn is_finished(&self) -> bool {
        self.handle.is_finished()
    }
}

impl Drop for ReplaceJob {
    fn drop(&mut self) {
        // The UI must never block on a multi-gigabyte scan.
        self.cancel();
    }
}

/// One message from a replace worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplaceMsg {
    Progress {
        generation: u64,
        scanned: u64,
        total: u64,
        matches: u64,
    },
    Done {
        generation: u64,
        /// Found with the codec the planner started under; read it through
        /// [`Stamped::into_value_if`] so a re-interpret cannot apply offsets that
        /// now mean different text.
        plan: Stamped<ReplacePlan>,
    },
    Cancelled {
        generation: u64,
    },
    Error {
        generation: u64,
        message: String,
    },
}

impl ReplaceMsg {
    pub fn generation(&self) -> u64 {
        match self {
            Self::Progress { generation, .. }
            | Self::Done { generation, .. }
            | Self::Cancelled { generation }
            | Self::Error { generation, .. } => *generation,
        }
    }
}

/// Builds a replacement plan without loading the source whole.
///
/// Regex `$1`/`${name}` references are expanded on each decoded match before the
/// result is encoded with `encoding`. The BOM, when present, is skipped by the
/// scan and is never emitted again inside a replacement.
#[allow(clippy::too_many_arguments)]
pub fn build_replace_plan(
    source: &dyn TextSource,
    encoding: Encoding,
    has_bom: bool,
    query: &CompiledQuery,
    replacement: &str,
    config: ScanConfig,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64, u64),
) -> Result<ReplacePlan, ReplaceError> {
    build_replace_plan_limited(
        source,
        encoding,
        has_bom,
        query,
        replacement,
        config,
        cancel,
        progress,
        MAX_REPLACE_BYTES,
    )
}

/// [`build_replace_plan`] with an explicit byte budget. Tests use small budgets.
#[allow(clippy::too_many_arguments)]
fn build_replace_plan_limited(
    source: &dyn TextSource,
    encoding: Encoding,
    has_bom: bool,
    query: &CompiledQuery,
    replacement: &str,
    config: ScanConfig,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64, u64),
    max_bytes: usize,
) -> Result<ReplacePlan, ReplaceError> {
    let config = ScanConfig {
        has_bom: config.has_bom || has_bom,
        ..config
    };
    let mut spans: Vec<ReplaceSpan> = Vec::new();
    let mut encode_error: Option<String> = None;
    let mut plan_bytes = 0usize;
    let mut over_budget = false;

    let outcome = {
        let mut on_match = |matched: SearchMatch, text: &str| {
            if cancel.load(Ordering::Relaxed) || encode_error.is_some() {
                return;
            }
            let expanded = query.expand_replacement(text, replacement);
            match encode_replacement(encoding, &expanded) {
                Ok(bytes) => {
                    // Applying moves the replacement into the undo entry, so it
                    // is charged once alongside the bytes undo must restore.
                    let removed = usize::try_from(matched.end.saturating_sub(matched.start))
                        .unwrap_or(usize::MAX);
                    let cost = SPAN_OVERHEAD_BYTES
                        .saturating_add(removed)
                        .saturating_add(bytes.len());
                    if plan_bytes.saturating_add(cost) > max_bytes {
                        // A plan over budget can never be applied, so stop
                        // reading the file instead of building the rest of it.
                        over_budget = true;
                        cancel.store(true, Ordering::Relaxed);
                        return;
                    }
                    plan_bytes += cost;
                    spans.push(ReplaceSpan {
                        range: matched.start..matched.end,
                        bytes,
                    });
                }
                Err(message) => encode_error = Some(message),
            }
        };
        let mut on_progress = |scanned: u64, total: u64, matches: u64, _truncated: bool| {
            progress(scanned, total, matches);
        };
        search::scan_with_progress(
            source,
            encoding,
            query,
            config,
            // The byte budget, not a match count, bounds the plan; the scan
            // stops at the next window boundary once the budget is exceeded.
            usize::MAX,
            cancel,
            &mut on_match,
            &mut on_progress,
        )?
    };

    if over_budget {
        return Err(ReplaceError::Scan(format!(
            "too many matches to replace safely: the plan would exceed the {} MiB replace-all memory budget \u{2014} narrow the search or use Replace",
            max_bytes / (1024 * 1024)
        )));
    }
    if cancel.load(Ordering::Relaxed) || outcome.cancelled {
        return Err(ReplaceError::Cancelled);
    }
    if let Some(message) = encode_error {
        return Err(ReplaceError::Encoding(message));
    }
    if outcome.oversized {
        return Err(ReplaceError::Scan(
            "a match was too large to replace safely".to_owned(),
        ));
    }

    // The scanner emits in order, but sorting makes the invariant explicit and
    // protects callers from a future scanner change.
    spans.sort_by_key(|span| (span.range.start, span.range.end));
    spans.dedup_by(|a, b| a.range == b.range);
    let mut previous_end = 0u64;
    let mut have_previous = false;
    for span in &spans {
        if have_previous && span.range.start < previous_end {
            return Err(ReplaceError::Scan(
                "overlapping replacement spans were rejected".to_owned(),
            ));
        }
        if span.range.end > previous_end {
            previous_end = span.range.end;
        }
        have_previous = true;
    }

    let plan = ReplacePlan {
        total_matches: spans.len() as u64,
        scanned: outcome.scanned,
        spans,
    };
    progress(plan.scanned, outcome.total, plan.total_matches);
    if cancel.load(Ordering::Relaxed) {
        return Err(ReplaceError::Cancelled);
    }
    Ok(plan)
}

fn encode_replacement(encoding: Encoding, text: &str) -> Result<Vec<u8>, String> {
    let (bytes, had_errors) = encoding.encode_text_checked(text);
    if had_errors {
        return Err(format!(
            "replacement text cannot be represented in {}",
            encoding.label()
        ));
    }
    Ok(bytes)
}

/// Spawns a cancellable replace planner. Progress is sent every 16 windows or
/// 250 ms; every message calls `notify` so the UI can request a repaint.
#[allow(clippy::too_many_arguments)]
pub fn spawn_replace_plan(
    generation: u64,
    source: Arc<dyn TextSource>,
    encoding: Encoding,
    has_bom: bool,
    query: CompiledQuery,
    replacement: String,
    config: ScanConfig,
    notify: Box<dyn Fn() + Send + 'static>,
) -> ReplaceJob {
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&cancel);
    let (tx, rx) = mpsc::channel();
    // `notify` only promises `Send`, so serialize calls from the progress
    // closure and the terminal message. The callback is tiny (repaint request).
    let notify = Arc::new(Mutex::new(notify));
    let progress_notify = Arc::clone(&notify);

    let handle = thread::spawn(move || {
        let tx_progress = tx.clone();
        let mut chunks_since_progress = PROGRESS_CHUNKS;
        let mut last_progress = Instant::now();
        let mut progress = move |scanned: u64, total: u64, matches: u64| {
            chunks_since_progress += 1;
            if chunks_since_progress >= PROGRESS_CHUNKS
                || last_progress.elapsed() >= PROGRESS_INTERVAL
            {
                chunks_since_progress = 0;
                last_progress = Instant::now();
                let _ = tx_progress.send(ReplaceMsg::Progress {
                    generation,
                    scanned,
                    total,
                    matches,
                });
                (progress_notify.lock().unwrap())();
            }
        };

        let result = build_replace_plan(
            source.as_ref(),
            encoding,
            has_bom,
            &query,
            &replacement,
            config,
            worker_cancel.as_ref(),
            &mut progress,
        );
        drop(progress);

        let message = match result {
            Ok(_) if worker_cancel.load(Ordering::Relaxed) => ReplaceMsg::Cancelled { generation },
            Ok(plan) => ReplaceMsg::Done {
                generation,
                plan: Stamped::new(encoding, plan),
            },
            Err(ReplaceError::Cancelled) => ReplaceMsg::Cancelled { generation },
            Err(error) => ReplaceMsg::Error {
                generation,
                message: error.to_string(),
            },
        };
        let _ = tx.send(message);
        (notify.lock().unwrap())();
    });

    ReplaceJob {
        generation,
        cancel,
        rx,
        handle,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::SearchOptions;
    use crate::source::MemSource;

    fn query(pattern: &str, regex: bool) -> CompiledQuery {
        CompiledQuery::new(
            pattern,
            SearchOptions {
                case_sensitive: true,
                whole_word: false,
                regex,
            },
        )
        .unwrap()
    }

    fn encode_for(encoding: Encoding, text: &str) -> Vec<u8> {
        match encoding {
            Encoding::Utf16Le => text
                .encode_utf16()
                .flat_map(|unit| unit.to_le_bytes())
                .collect(),
            Encoding::Utf16Be => text
                .encode_utf16()
                .flat_map(|unit| unit.to_be_bytes())
                .collect(),
            _ => encoding.encoding_rs().encode(text).0.into_owned(),
        }
    }

    fn build(
        source: &dyn TextSource,
        encoding: Encoding,
        has_bom: bool,
        query: &CompiledQuery,
        replacement: &str,
        config: ScanConfig,
    ) -> Result<ReplacePlan, ReplaceError> {
        build_replace_plan(
            source,
            encoding,
            has_bom,
            query,
            replacement,
            config,
            &AtomicBool::new(false),
            &mut |_, _, _| {},
        )
    }

    fn build_limited(
        source: &dyn TextSource,
        query: &CompiledQuery,
        replacement: &str,
        cancel: &AtomicBool,
        max_bytes: usize,
    ) -> Result<ReplacePlan, ReplaceError> {
        build_replace_plan_limited(
            source,
            Encoding::Utf8,
            false,
            query,
            replacement,
            ScanConfig::default(),
            cancel,
            &mut |_, _, _| {},
            max_bytes,
        )
    }

    #[test]
    fn literal_single_span_has_exact_bytes() {
        let source = MemSource::new(b"say foo now".to_vec());
        let plan = build(
            &source,
            Encoding::Utf8,
            false,
            &query("foo", false),
            "X",
            ScanConfig::default(),
        )
        .unwrap();
        assert_eq!(plan.total_matches, 1);
        assert_eq!(plan.spans.len(), 1);
        assert_eq!(plan.spans[0].range, 4..7);
        assert_eq!(plan.spans[0].bytes, b"X");
        assert_eq!(plan.first_offset(), Some(4));
        assert_eq!(plan.byte_len(), 1);
    }

    #[test]
    fn regex_capture_expansion_uses_decoded_match() {
        let source = MemSource::new(b"user@host".to_vec());
        let plan = build(
            &source,
            Encoding::Utf8,
            false,
            &query(r"(\w+)@(\w+)", true),
            "$2/$1",
            ScanConfig::default(),
        )
        .unwrap();
        assert_eq!(plan.spans.len(), 1);
        assert_eq!(plan.spans[0].bytes, b"host/user");
    }

    #[test]
    fn utf16le_replacement_is_encoded_for_the_document() {
        let text = "foo 日本 foo";
        let encoded = encode_for(Encoding::Utf16Le, text);
        let mut data = vec![0xFF, 0xFE];
        data.extend_from_slice(&encoded);
        let source = MemSource::new(data);
        let plan = build(
            &source,
            Encoding::Utf16Le,
            true,
            &query("foo", false),
            "日本",
            ScanConfig::default().with_bom(true),
        )
        .unwrap();
        let expected = vec![0xE5, 0x65, 0x2C, 0x67];
        assert_eq!(plan.spans.len(), 2);
        assert_eq!(plan.spans[0].range, 2..8);
        assert_eq!(plan.spans[1].bytes, expected);
    }

    #[test]
    fn shift_jis_replacement_is_encoded_for_the_document() {
        let source = MemSource::new(b"foo bar foo".to_vec());
        let plan = build(
            &source,
            Encoding::ShiftJis,
            false,
            &query("foo", false),
            "日本",
            ScanConfig::default(),
        )
        .unwrap();
        let expected = encode_for(Encoding::ShiftJis, "日本");
        assert_eq!(plan.spans.len(), 2);
        assert_eq!(plan.spans[0].bytes, expected);
        assert_eq!(plan.spans[1].bytes, expected);
    }

    #[test]
    fn small_chunks_produce_ordered_nonoverlapping_spans() {
        let source = MemSource::new(b"foo foo foo foo foo foo foo foo foo foo".to_vec());
        let plan = build(
            &source,
            Encoding::Utf8,
            false,
            &query("foo", false),
            "bar",
            ScanConfig::for_tests(16, 16),
        )
        .unwrap();
        assert_eq!(plan.spans.len(), 10);
        assert!(
            plan.spans
                .windows(2)
                .all(|pair| pair[0].range.end <= pair[1].range.start)
        );
        assert_eq!(plan.spans[0].range, 0..3);
        assert_eq!(plan.spans[9].range, 36..39);
    }

    #[test]
    fn cancellation_returns_no_plan() {
        let source = MemSource::new(b"foo foo foo foo foo foo foo foo foo foo".to_vec());
        let cancel = AtomicBool::new(false);
        let mut calls = 0;
        let result = build_replace_plan(
            &source,
            Encoding::Utf8,
            false,
            &query("foo", false),
            "bar",
            ScanConfig::for_tests(16, 16),
            &cancel,
            &mut |_, _, _| {
                calls += 1;
                cancel.store(true, Ordering::Relaxed);
            },
        );
        assert!(calls > 0);
        assert!(matches!(result, Err(ReplaceError::Cancelled)));
    }

    #[test]
    fn cancellation_during_final_progress_is_honored() {
        let source = MemSource::new(b"foo".to_vec());
        let cancel = AtomicBool::new(false);
        let mut calls = 0;
        let result = build_replace_plan(
            &source,
            Encoding::Utf8,
            false,
            &query("foo", false),
            "bar",
            ScanConfig::default(),
            &cancel,
            &mut |_, _, _| {
                calls += 1;
                if calls >= 2 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
        );
        assert!(calls >= 2, "scan and final progress both reported");
        assert!(matches!(result, Err(ReplaceError::Cancelled)));
    }

    #[test]
    fn zero_matches_returns_empty_plan() {
        let source = MemSource::new(b"nothing here".to_vec());
        let plan = build(
            &source,
            Encoding::Utf8,
            false,
            &query("absent", false),
            "X",
            ScanConfig::default(),
        )
        .unwrap();
        assert!(plan.is_empty());
        assert_eq!(plan.total_matches, 0);
        assert_eq!(plan.first_offset(), None);
    }

    #[test]
    fn zero_width_matches_and_empty_replacements_are_planned() {
        let source = MemSource::new(b"foo\nbar".to_vec());
        let plan = build(
            &source,
            Encoding::Utf8,
            false,
            &query("(?m)^", true),
            "> ",
            ScanConfig::default(),
        )
        .unwrap();
        assert_eq!(plan.spans.len(), 2);
        assert_eq!(plan.spans[0].range, 0..0);
        assert_eq!(plan.spans[1].range, 4..4);
        assert_eq!(plan.spans[0].bytes, b"> ");

        let source = MemSource::new(b"foo foo".to_vec());
        let plan = build(
            &source,
            Encoding::Utf8,
            false,
            &query("foo", false),
            "",
            ScanConfig::default(),
        )
        .unwrap();
        assert_eq!(plan.spans.len(), 2);
        assert!(plan.spans.iter().all(|span| span.bytes.is_empty()));

        let source = MemSource::new(b"foo\nbar\nbaz".to_vec());
        let plan = build(
            &source,
            Encoding::Utf8,
            false,
            &query("(?m)^", true),
            "> ",
            ScanConfig::for_tests(8, 8),
        )
        .unwrap();
        assert_eq!(
            plan.spans
                .iter()
                .map(|span| span.range.clone())
                .collect::<Vec<_>>(),
            vec![0..0, 4..4, 8..8]
        );
    }

    #[test]
    fn replace_plan_allows_exactly_the_byte_budget() {
        // Two spans whose charge (overhead, one removed byte, one replacement
        // byte) is exactly the budget.
        let cost = SPAN_OVERHEAD_BYTES + 1 + 1;
        let source = MemSource::new(b"a a".to_vec());
        let cancel = AtomicBool::new(false);
        let plan = build_limited(&source, &query("a", false), "x", &cancel, 2 * cost)
            .expect("a plan exactly at the budget is allowed");
        assert_eq!(plan.spans.len(), 2);
        assert!(!cancel.load(Ordering::Relaxed));
    }

    #[test]
    fn replace_plan_over_the_byte_budget_is_rejected() {
        // The same charge, but a third match would push the plan past it.
        let source = MemSource::new(b"a a a".to_vec());
        let cancel = AtomicBool::new(false);
        let result = build_limited(
            &source,
            &query("a", false),
            "x",
            &cancel,
            2 * (SPAN_OVERHEAD_BYTES + 1 + 1),
        );
        match result {
            Err(ReplaceError::Scan(message)) => {
                assert!(message.contains("too many matches"), "{message}");
                assert!(message.contains("budget"), "{message}");
            }
            other => panic!("expected an over-budget error, got {other:?}"),
        }
        assert!(
            cancel.load(Ordering::Relaxed),
            "the scan must be stopped at the budget, not run to the end"
        );
    }

    #[test]
    fn bulk_replace_above_the_old_count_cap_is_allowed() {
        // 250,000 one-byte deletions exceed the old 200,000-span count cap and
        // still fit the byte budget, so CSV-style cleanup is not rejected.
        let source = MemSource::new(b"a ".repeat(250_000));
        let plan = build(
            &source,
            Encoding::Utf8,
            false,
            &query("a", false),
            "",
            ScanConfig::default(),
        )
        .expect("a large but memory-cheap plan is allowed");
        assert_eq!(plan.spans.len(), 250_000);
    }

    #[test]
    fn production_budget_is_bounded_and_covers_the_transaction() {
        assert_eq!(MAX_REPLACE_BYTES, 256 * 1024 * 1024);
        // The per-span charge must cover the plan's 3x growth peak, the undo
        // entry, and the 64 bytes of temporaries it was derived from.
        let structs = std::mem::size_of::<ReplaceSpan>() * 3 + std::mem::size_of::<UndoEntry>();
        assert!(
            structs + 64 <= SPAN_OVERHEAD_BYTES,
            "span charge no longer covers plan + undo structures"
        );
    }

    #[test]
    fn reads_stay_bounded_by_scanned_bytes() {
        let data = b"foo foo foo foo foo foo foo foo foo".to_vec();
        let len = data.len() as u64;
        let source = MemSource::new(data);
        let _ = build(
            &source,
            Encoding::Utf8,
            false,
            &query("foo", false),
            "bar",
            ScanConfig::for_tests(16, 16),
        )
        .unwrap();
        assert!(
            source.bytes_read() <= len + 64,
            "read {} bytes for a {} byte source",
            source.bytes_read(),
            len
        );
    }

    #[test]
    fn unrepresentable_replacement_is_rejected() {
        let source = MemSource::new(b"foo".to_vec());
        let result = build(
            &source,
            Encoding::ShiftJis,
            false,
            &query("foo", false),
            "😀",
            ScanConfig::default(),
        );
        assert!(matches!(result, Err(ReplaceError::Encoding(_))));
    }
}
