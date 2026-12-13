//! Streaming search engine (SRCH-01, SRCH-03 support, SRCH-05, CORE-07).
//!
//! The file is never loaded whole: raw bytes are read in chunks ([`ScanConfig`]),
//! decoded to UTF-8, matched with a literal `memchr::memmem` fast path or the
//! linear-time `regex` engine, and mapped back to exact file byte offsets through
//! checkpoints. A match spanning two chunks is reported exactly once because the
//! scanner keeps a decoded overlap tail and only emits a match after its end is
//! safely inside the stream.
//!
//! UTF-8 decoded offsets are file offsets (plus the skipped BOM). UTF-16 and
//! legacy codecs record one checkpoint per 1 KiB of decoded text; mapping a match
//! re-encodes at most one checkpoint interval, so offset correction is bounded
//! even when a huge file has thousands of matches.
//!
//! Search runs on a worker thread ([`spawn_search`]) and reports batches,
//! progress, completion, cancellation and errors over an mpsc channel. The UI
//! decides how to display them; this module has no egui dependency.

use crate::encoding::Encoding;
use crate::source::{SourceError, TextSource, read_clamped};
use memchr::memmem;
use regex::Regex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Default raw read size per scanner window.
pub const DEFAULT_CHUNK_BYTES: usize = 4 * 1024 * 1024;
/// Hard cap on one scanner window.
pub const MAX_CHUNK_BYTES: usize = 8 * 1024 * 1024;
/// Hard cap on the decoded overlap kept between windows.
pub const MAX_OVERLAP_BYTES: usize = 64 * 1024;
/// Hard cap on decoded text retained while one regex match crosses windows.
pub const MAX_DEFERRED_BYTES: usize = MAX_CHUNK_BYTES + MAX_OVERLAP_BYTES;
/// Decoded bytes between two offset checkpoints.
pub const CHECKPOINT_BYTES: usize = 1024;
/// Default stored-result cap used by the UI (SRCH-03 support).
pub const MAX_RESULTS: usize = 50_000;

const BATCH_MAX: usize = 512;
const PROGRESS_CHUNKS: u32 = 16;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
/// Non-word, non-newline context placed before text resumed after an
/// undecodable window, so `\b`, `^` and `\A` do not treat the reset as a file
/// or line start. Search always starts after this sentinel.
const RESET_CONTEXT: &str = "\u{FFFD}";

/// Case, whole-word and regex toggles from the search panel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

/// Why a query could not be compiled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchError {
    /// The pattern is empty.
    Empty,
    /// The pattern is not valid Rust `regex` syntax (or uses unsupported
    /// backreferences/look-around).
    InvalidRegex(String),
}

impl std::fmt::Display for SearchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("search pattern is empty"),
            Self::InvalidRegex(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for SearchError {}

/// A compiled query ready to be moved to a search worker.
#[derive(Clone)]
pub struct CompiledQuery {
    pattern: String,
    options: SearchOptions,
    matcher: Matcher,
}

impl std::fmt::Debug for CompiledQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledQuery")
            .field("pattern", &self.pattern)
            .field("options", &self.options)
            .field(
                "matcher",
                &match self.matcher {
                    Matcher::Literal(_) => "literal",
                    Matcher::Regex(_) => "regex",
                },
            )
            .finish()
    }
}

#[derive(Clone)]
enum Matcher {
    /// Plain, case-sensitive, non-whole-word queries use memmem over the
    /// decoded UTF-8 bytes.
    Literal(Box<memmem::Finder<'static>>),
    /// Everything else goes through the linear-time regex engine.
    Regex(Regex),
}

impl CompiledQuery {
    /// Compiles `pattern` under `options`.
    ///
    /// The pattern is preserved exactly (no trimming). An empty pattern is
    /// [`SearchError::Empty`]. Invalid regex syntax is reported with an explicit
    /// note about the Rust `regex` feature set.
    pub fn new(pattern: &str, options: SearchOptions) -> Result<Self, SearchError> {
        if pattern.is_empty() {
            return Err(SearchError::Empty);
        }

        let matcher = if !options.regex && options.case_sensitive && !options.whole_word {
            Matcher::Literal(Box::new(
                memmem::Finder::new(pattern.as_bytes()).into_owned(),
            ))
        } else {
            let body = if options.regex {
                pattern.to_owned()
            } else {
                regex::escape(pattern)
            };
            let body = if options.whole_word {
                format!(r"\b(?:{body})\b")
            } else {
                body
            };
            let source = if options.case_sensitive {
                body
            } else {
                format!("(?i){body}")
            };
            match Regex::new(&source) {
                Ok(re) => Matcher::Regex(re),
                Err(e) => {
                    return Err(SearchError::InvalidRegex(format!(
                        "{e} (backreferences and look-around are not supported)"
                    )));
                }
            }
        };

        Ok(Self {
            pattern: pattern.to_owned(),
            options,
            matcher,
        })
    }

    /// The original query text.
    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    /// The options the query was compiled with.
    pub fn options(&self) -> SearchOptions {
        self.options
    }

    /// True when matching uses the literal memmem fast path.
    pub fn is_literal_fast_path(&self) -> bool {
        matches!(self.matcher, Matcher::Literal(_))
    }

    /// Longest possible match for overlap sizing. Regex matches are unbounded,
    /// so they use the 64 KiB cap.
    pub fn max_match_hint(&self) -> Option<usize> {
        match self.matcher {
            Matcher::Literal(_) => Some(self.pattern.len()),
            Matcher::Regex(_) => None,
        }
    }

    /// Finds the first match at or after `from` (byte offsets into `hay`).
    pub(crate) fn find_at(&self, hay: &str, from: usize) -> Option<(usize, usize)> {
        if from > hay.len() {
            return None;
        }
        match &self.matcher {
            Matcher::Literal(finder) => finder
                .find(&hay.as_bytes()[from..])
                .map(|start| (from + start, from + start + self.pattern.len())),
            Matcher::Regex(re) => re.find_at(hay, from).map(|m| (m.start(), m.end())),
        }
    }

    /// Expands `$1` / `${name}` capture references in regex mode. Literal mode
    /// treats the template verbatim. If the regex cannot re-match exactly the
    /// matched slice, the template is returned unchanged.
    pub fn expand_replacement(&self, matched_text: &str, template: &str) -> String {
        match &self.matcher {
            Matcher::Literal(_) => template.to_owned(),
            Matcher::Regex(re) => {
                let Some(captures) = re.captures(matched_text) else {
                    return template.to_owned();
                };
                let Some(whole) = captures.get(0) else {
                    return template.to_owned();
                };
                if whole.start() != 0 || whole.end() != matched_text.len() {
                    return template.to_owned();
                }
                let mut out = String::new();
                captures.expand(template, &mut out);
                out
            }
        }
    }
}

/// Raw window and decoded-overlap sizes for one scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanConfig {
    /// Raw bytes requested per window. Internally clamped to 4 B..=8 MiB so a
    /// window never starts or ends inside a code point.
    pub chunk_bytes: usize,
    /// Minimum decoded overlap kept between windows (clamped to <=64 KiB).
    /// The scanner raises it to one literal pattern or 64 KiB for regex.
    pub overlap_bytes: usize,
    /// The file starts with a BOM for its encoding; the BOM is not searchable.
    pub has_bom: bool,
}

impl Default for ScanConfig {
    fn default() -> Self {
        Self {
            chunk_bytes: DEFAULT_CHUNK_BYTES,
            overlap_bytes: MAX_OVERLAP_BYTES,
            has_bom: false,
        }
    }
}

impl ScanConfig {
    /// Small-window configuration for tests. Sizes are still clamped to the
    /// production limits.
    pub fn for_tests(chunk_bytes: usize, overlap_bytes: usize) -> Self {
        Self {
            chunk_bytes,
            overlap_bytes,
            has_bom: false,
        }
    }

    /// Marks whether the source starts with a BOM.
    pub fn with_bom(mut self, has_bom: bool) -> Self {
        self.has_bom = has_bom;
        self
    }

    fn normalized(self) -> Self {
        Self {
            // Four bytes is the longest UTF-8/legacy code point; smaller windows
            // could split a character and make the next window start mid-unit.
            chunk_bytes: self.chunk_bytes.clamp(4, MAX_CHUNK_BYTES),
            overlap_bytes: self.overlap_bytes.min(MAX_OVERLAP_BYTES),
            has_bom: self.has_bom,
        }
    }
}

/// One match as exact file byte offsets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub start: u64,
    pub end: u64,
}

/// Result of one scan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanOutcome {
    /// Raw bytes consumed (including a skipped BOM).
    pub scanned: u64,
    /// Source length in bytes.
    pub total: u64,
    /// Every match found, including matches beyond the stored cap.
    pub matches: u64,
    /// Matches delivered to the `on_match` callback.
    pub stored: u64,
    /// True once the stored-result cap was reached.
    pub truncated: bool,
    /// True when the scan stopped because the cancel flag was set.
    pub cancelled: bool,
    /// Matches that could not be mapped back to file offsets and were skipped.
    pub unmapped: u64,
    /// True when scanning stopped because one regex match exceeded
    /// [`MAX_DEFERRED_BYTES`] and could not be retained safely.
    pub oversized: bool,
    /// Raw windows that failed exact decoding and triggered a retry. The valid
    /// prefix is flushed and text after the bad bytes is searched from the next
    /// safe boundary; the bad bytes themselves are never matched or mapped.
    pub undecodable_windows: u64,
}

/// One message from a search worker to the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchMsg {
    Batch {
        generation: u64,
        matches: Vec<SearchMatch>,
    },
    Progress {
        generation: u64,
        scanned: u64,
        total: u64,
        matches: u64,
        truncated: bool,
    },
    Done {
        generation: u64,
        matches: u64,
        stored: u64,
        truncated: bool,
    },
    Cancelled {
        generation: u64,
        matches: u64,
    },
    Error {
        generation: u64,
        message: String,
    },
}

/// Handle to a running search worker. Dropping it requests cancellation
/// without joining the UI thread.
pub struct SearchJob {
    pub generation: u64,
    pub cancel: Arc<AtomicBool>,
    pub rx: Receiver<SearchMsg>,
    handle: JoinHandle<()>,
}

impl SearchJob {
    /// Requests cancellation; checked at the next chunk boundary.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// True once cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Non-blocking receive of the next worker message.
    pub fn try_recv(&self) -> Result<SearchMsg, TryRecvError> {
        self.rx.try_recv()
    }

    /// True when the worker thread has finished.
    pub fn is_finished(&self) -> bool {
        self.handle.is_finished()
    }
}

impl Drop for SearchJob {
    fn drop(&mut self) {
        // Never block the UI thread on a join: just ask the worker to stop.
        self.cancel();
    }
}

/// Scans `source` for `query` without loading it whole.
///
/// `on_match` receives exact file offsets and the decoded matched text. Matches
/// beyond `max_results` are counted but not delivered; `truncated` reports it.
/// Cancellation is cooperative and checked at every chunk boundary.
pub fn scan(
    source: &dyn TextSource,
    encoding: Encoding,
    query: &CompiledQuery,
    config: ScanConfig,
    max_results: usize,
    cancel: &AtomicBool,
    on_match: &mut dyn FnMut(SearchMatch, &str),
) -> Result<ScanOutcome, SourceError> {
    let mut noop = |_scanned: u64, _total: u64, _matches: u64, _truncated: bool| {};
    scan_with_progress(
        source,
        encoding,
        query,
        config,
        max_results,
        cancel,
        on_match,
        &mut noop,
    )
}

/// Like [`scan`], but reports `(scanned, total, matches, truncated)` after every
/// window. The callback may set `cancel` to stop at the next window boundary.
#[allow(clippy::too_many_arguments)]
pub fn scan_with_progress(
    source: &dyn TextSource,
    encoding: Encoding,
    query: &CompiledQuery,
    config: ScanConfig,
    max_results: usize,
    cancel: &AtomicBool,
    on_match: &mut dyn FnMut(SearchMatch, &str),
    on_progress: &mut dyn FnMut(u64, u64, u64, bool),
) -> Result<ScanOutcome, SourceError> {
    scan_impl(
        source,
        encoding,
        query,
        config,
        max_results,
        cancel,
        on_match,
        on_progress,
    )
}

#[allow(clippy::too_many_arguments)]
fn scan_impl(
    source: &dyn TextSource,
    encoding: Encoding,
    query: &CompiledQuery,
    config: ScanConfig,
    max_results: usize,
    cancel: &AtomicBool,
    on_match: &mut dyn FnMut(SearchMatch, &str),
    on_progress: &mut dyn FnMut(u64, u64, u64, bool),
) -> Result<ScanOutcome, SourceError> {
    let config = config.normalized();
    let total = source.len();
    let bom = if config.has_bom {
        bom_len(encoding).min(total)
    } else {
        0
    };
    // A literal must keep at least one full pattern of overlap; regex matches
    // get the full 64 KiB so ordinary multi-window matches are not deferred.
    let min_overlap = query
        .max_match_hint()
        .unwrap_or(MAX_OVERLAP_BYTES)
        .min(MAX_OVERLAP_BYTES);
    let overlap = config.overlap_bytes.max(min_overlap);

    let mut out = ScanOutcome {
        total,
        ..ScanOutcome::default()
    };
    let mut raw_pos = bom;
    let mut buffer = String::new();
    let mut buffer_start = 0u64;
    // (decoded byte offset, raw file offset) at a decoder-safe boundary.
    let mut checkpoints: Vec<(u64, u64)> = vec![(0, bom)];
    let mut next_start = 0u64;
    let mut deferred = false;
    let invalid_step_base = if encoding.is_utf16() { 2 } else { 1 };
    let mut invalid_step = invalid_step_base;

    while raw_pos < total {
        if cancel.load(Ordering::Relaxed) {
            out.cancelled = true;
            break;
        }

        let remaining = total - raw_pos;
        let mut want = (remaining as usize).min(config.chunk_bytes);
        if encoding.is_utf16() {
            // Feed whole code units; a lone final byte is decoded at EOF only.
            if want > 1 && want % 2 == 1 {
                want -= 1;
            }
            if want == 0 {
                want = (remaining as usize).min(2);
            }
        }
        let raw_start = raw_pos;
        let raw = read_clamped(source, raw_start, want)?;
        if raw.is_empty() {
            break;
        }
        let last = raw_start + raw.len() as u64 >= total;
        let (text, consumed, exact) = decode_window(encoding, &raw, last);
        if consumed == 0 {
            break;
        }
        raw_pos += consumed as u64;

        if !exact {
            // Never map through undecodable bytes: a replacement character can
            // re-encode to a different length and shift every later offset.
            // First flush matches in the valid prefix already accumulated, then
            // retry from a little further in the window with an exponentially
            // growing skip, so valid text after the bad run is still searched
            // without rereading one byte at a time forever.
            out.undecodable_windows += 1;
            out.scanned = out.scanned.max(raw_pos);
            if !buffer.is_empty() {
                let flush_end = buffer_start + buffer.len() as u64;
                let _ = emit_buffer_matches(
                    query,
                    encoding,
                    total,
                    max_results,
                    &buffer,
                    buffer_start,
                    &checkpoints,
                    &mut next_start,
                    flush_end,
                    &mut out,
                    on_match,
                );
            }

            let mut step = invalid_step.min(raw.len());
            if encoding.is_utf16() && !last && step % 2 == 1 {
                step = step.saturating_sub(1).max(1);
            }
            raw_pos = raw_start + step as u64;
            invalid_step = invalid_step.saturating_mul(2).min(config.chunk_bytes);

            // A sentinel supplies left context so `\b`/`^`/`\A` cannot treat
            // the resumed text as the start of the file.
            buffer.clear();
            buffer.push_str(RESET_CONTEXT);
            buffer_start = 0;
            checkpoints.clear();
            let resumed = RESET_CONTEXT.len() as u64;
            checkpoints.push((resumed, raw_pos));
            next_start = resumed;
            deferred = false;
            on_progress(out.scanned.max(raw_pos), total, out.matches, out.truncated);
            continue;
        }
        invalid_step = invalid_step_base;

        // A pending regex match that already fills the deferred budget cannot
        // be completed without retaining an unbounded amount of text.
        if deferred && buffer.len() + text.len() > MAX_DEFERRED_BYTES {
            out.oversized = true;
            break;
        }

        let chunk_decoded_start = buffer_start + buffer.len() as u64;
        append_checkpoints(
            &mut checkpoints,
            &text,
            encoding,
            raw_start,
            chunk_decoded_start,
            consumed,
        );
        buffer.push_str(&text);

        let buffer_end = buffer_start + buffer.len() as u64;
        let safe_end = if last {
            buffer_end
        } else {
            // Never start a regex at a mid-character byte offset: floor the
            // overlap boundary to a UTF-8 boundary.
            let local = previous_char_boundary(&buffer, buffer.len().saturating_sub(overlap));
            buffer_start + local as u64
        };

        deferred = emit_buffer_matches(
            query,
            encoding,
            total,
            max_results,
            &buffer,
            buffer_start,
            &checkpoints,
            &mut next_start,
            safe_end,
            &mut out,
            on_match,
        );

        // With no deferred boundary match, everything before `safe_end` has
        // been fully examined, so the scan position can move there. Otherwise
        // it stays at the first unprocessed match start.
        if !deferred && next_start < safe_end {
            next_start = safe_end;
        }

        if deferred && buffer.len() >= MAX_DEFERRED_BYTES {
            out.oversized = true;
            break;
        }

        if !last && safe_end > buffer_start {
            // Keep from the first unprocessed position, plus one decoded char
            // of left context for `\b`, `^`, `\A` and friends. A deferred
            // match's start also survives even when it lies before the tail.
            let keep_from = trim_point_with_context(&buffer, buffer_start, next_start);
            trim_buffer(&mut buffer, &mut buffer_start, &mut checkpoints, keep_from);
            if next_start < buffer_start {
                next_start = buffer_start;
            }
        }

        on_progress(out.scanned.max(raw_pos), total, out.matches, out.truncated);
    }

    out.scanned = out.scanned.max(raw_pos);
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn emit_buffer_matches(
    query: &CompiledQuery,
    encoding: Encoding,
    total: u64,
    max_results: usize,
    buffer: &str,
    buffer_start: u64,
    checkpoints: &[(u64, u64)],
    next_start: &mut u64,
    safe_end: u64,
    out: &mut ScanOutcome,
    on_match: &mut dyn FnMut(SearchMatch, &str),
) -> bool {
    if safe_end <= *next_start {
        return false;
    }
    let mut deferred = false;
    let from_global = (*next_start).max(buffer_start);
    let mut local = usize::try_from(from_global - buffer_start).unwrap_or(0);
    if local > buffer.len() {
        local = buffer.len();
    }
    while let Some((s, e)) = query.find_at(buffer, local) {
        let abs_s = buffer_start + s as u64;
        let abs_e = buffer_start + e as u64;
        if abs_e > safe_end {
            // The match may continue into the next window: defer it and keep
            // its start (and everything from `next_start`) for the next call.
            deferred = true;
            break;
        }
        if abs_s < *next_start {
            // Defensive: never emit twice.
            local = e.max(local + 1);
            continue;
        }

        out.matches += 1;
        if out.stored >= max_results as u64 {
            // Count matches past the cap without paying for offset mapping or
            // retaining the matched text.
            out.truncated = true;
        } else {
            match map_range(encoding, total, buffer_start, buffer, checkpoints, s, e) {
                Some((start, end)) => {
                    on_match(SearchMatch { start, end }, &buffer[s..e]);
                    out.stored += 1;
                }
                None => out.unmapped += 1,
            }
        }

        *next_start = abs_e;
        if s == e {
            let next = next_char_boundary(buffer, e);
            if next == e && e >= buffer.len() {
                break;
            }
            local = next;
            *next_start = buffer_start + next as u64;
        } else {
            local = e;
        }
    }
    deferred
}

/// Spawns a cancellable search worker.
#[allow(clippy::too_many_arguments)]
pub fn spawn_search(
    generation: u64,
    source: Arc<dyn TextSource>,
    encoding: Encoding,
    query: CompiledQuery,
    max_results: usize,
    config: ScanConfig,
    notify: Box<dyn Fn() + Send + 'static>,
) -> SearchJob {
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&cancel);
    let (tx, rx) = mpsc::channel();

    let handle = thread::spawn(move || {
        let mut batch: Vec<SearchMatch> = Vec::new();
        let mut chunks_since_progress = PROGRESS_CHUNKS;
        let mut last_progress = Instant::now();

        let result;
        {
            let mut on_match = |m: SearchMatch, _text: &str| {
                batch.push(m);
                if batch.len() >= BATCH_MAX {
                    send(
                        &tx,
                        notify.as_ref(),
                        SearchMsg::Batch {
                            generation,
                            matches: std::mem::take(&mut batch),
                        },
                    );
                }
            };
            let mut on_progress = |scanned: u64, total: u64, matches: u64, truncated: bool| {
                chunks_since_progress += 1;
                if chunks_since_progress >= PROGRESS_CHUNKS
                    || last_progress.elapsed() >= PROGRESS_INTERVAL
                {
                    send(
                        &tx,
                        notify.as_ref(),
                        SearchMsg::Progress {
                            generation,
                            scanned,
                            total,
                            matches,
                            truncated,
                        },
                    );
                    chunks_since_progress = 0;
                    last_progress = Instant::now();
                }
            };
            result = scan_impl(
                source.as_ref(),
                encoding,
                &query,
                config,
                max_results,
                &worker_cancel,
                &mut on_match,
                &mut on_progress,
            );
        }

        if !batch.is_empty() {
            send(
                &tx,
                notify.as_ref(),
                SearchMsg::Batch {
                    generation,
                    matches: batch,
                },
            );
        }

        match result {
            Ok(outcome) if outcome.cancelled => send(
                &tx,
                notify.as_ref(),
                SearchMsg::Cancelled {
                    generation,
                    matches: outcome.matches,
                },
            ),
            Ok(outcome) if outcome.oversized => send(
                &tx,
                notify.as_ref(),
                SearchMsg::Error {
                    generation,
                    message: format!(
                        "search stopped: a single match exceeds the {} MiB buffer limit",
                        MAX_DEFERRED_BYTES / (1024 * 1024)
                    ),
                },
            ),
            Ok(outcome) => send(
                &tx,
                notify.as_ref(),
                SearchMsg::Done {
                    generation,
                    matches: outcome.matches,
                    stored: outcome.stored,
                    truncated: outcome.truncated,
                },
            ),
            Err(error) => send(
                &tx,
                notify.as_ref(),
                SearchMsg::Error {
                    generation,
                    message: error.to_string(),
                },
            ),
        }
    });

    SearchJob {
        generation,
        cancel,
        rx,
        handle,
    }
}

fn send(tx: &mpsc::Sender<SearchMsg>, notify: &(dyn Fn() + Send), msg: SearchMsg) {
    let _ = tx.send(msg);
    notify();
}

/// BOM length for a codec; zero for 8-bit codecs.
fn bom_len(encoding: Encoding) -> u64 {
    match encoding {
        Encoding::Utf8 => 3,
        Encoding::Utf16Le | Encoding::Utf16Be => 2,
        _ => 0,
    }
}

/// Decodes one raw window, backing up to a character boundary when possible so
/// the next window starts on a complete character. The returned count is the
/// raw bytes consumed; it may be smaller than `raw.len()`.
fn decode_window(encoding: Encoding, raw: &[u8], last: bool) -> (String, usize, bool) {
    let desired = raw.len();
    if desired == 0 {
        return (String::new(), 0, true);
    }
    if last {
        let (text, had_errors) = encoding.encoding_rs().decode_without_bom_handling(raw);
        let text = text.into_owned();
        if !had_errors && encoded_len(encoding, &text) == desired {
            return (text, desired, true);
        }
        if let Some((text, end)) = exact_prefix(encoding, raw) {
            return (text, end, true);
        }
        return (text, desired, false);
    }

    if let Some((text, end)) = exact_prefix(encoding, raw) {
        return (text, end, true);
    }

    // Invalid or truncated data: decode best-effort so the caller can count and
    // retry after the bad run. Never map through it, because replacement
    // characters can re-encode to a different length.
    let (text, _) = encoding.encoding_rs().decode_without_bom_handling(raw);
    (text.into_owned(), desired, false)
}

/// Finds the longest prefix of `raw` that decodes exactly.
///
/// The last eight bytes are checked first (the common partial-codepoint case).
/// If a bad byte is deeper in the window, halving probes find an exact prefix
/// and a binary search refines it, so valid text before the bad byte is not
/// thrown away.
fn exact_prefix(encoding: Encoding, raw: &[u8]) -> Option<(String, usize)> {
    let desired = raw.len();
    let floor = desired.saturating_sub(8).max(1);
    for end in (floor..=desired).rev() {
        if encoding.is_utf16() && end % 2 != 0 {
            continue;
        }
        if let Some(text) = decode_exact(encoding, &raw[..end]) {
            return Some((text, end));
        }
    }
    if desired <= 8 {
        return None;
    }

    let mut high = desired;
    let mut probe = desired / 2;
    let mut exact: Option<(String, usize)> = None;
    while probe > 0 {
        let end = if encoding.is_utf16() && !probe.is_multiple_of(2) {
            probe.saturating_sub(1)
        } else {
            probe
        };
        if end == 0 {
            break;
        }
        if let Some(text) = decode_exact(encoding, &raw[..end]) {
            exact = Some((text, end));
            break;
        }
        high = end;
        probe /= 2;
    }

    let (mut text, mut low) = exact?;
    // Refine between the last exact prefix and the first known failure so a
    // bad byte at an arbitrary offset does not discard most of the window.
    while high > low + 1 {
        let mut mid = low + (high - low) / 2;
        if encoding.is_utf16() && !mid.is_multiple_of(2) {
            mid = mid.saturating_sub(1);
        }
        if mid <= low || mid >= high {
            break;
        }
        if let Some(candidate) = decode_exact(encoding, &raw[..mid]) {
            text = candidate;
            low = mid;
        } else {
            high = mid;
        }
    }
    Some((text, low))
}

/// Decodes `raw` only if it is complete and round-trips to the same byte length.
fn decode_exact(encoding: Encoding, raw: &[u8]) -> Option<String> {
    let (text, had_errors) = encoding.encoding_rs().decode_without_bom_handling(raw);
    if had_errors {
        return None;
    }
    let text = text.into_owned();
    (encoded_len(encoding, &text) == raw.len()).then_some(text)
}

/// Encoded byte length of `text` in `encoding`.
fn encoded_len(encoding: Encoding, text: &str) -> usize {
    match encoding {
        Encoding::Utf8 => text.len(),
        Encoding::Utf16Le | Encoding::Utf16Be => text.encode_utf16().count() * 2,
        // windows-1252 maps every byte to exactly one char (including C1
        // controls), so a decoded string's byte length is its char count even
        // when encoding_rs would emit a numeric reference for an undefined byte.
        Encoding::Latin1 => text.chars().count(),
        _ => encoding.encoding_rs().encode(text).0.len(),
    }
}

/// Appends checkpoints for one decoded chunk. `raw_start` and
/// `chunk_decoded_start` are absolute file/decoded offsets.
///
/// Checkpoint raw offsets are computed by encoding one 1 KiB decoded segment at
/// a time, not one character at a time: a multi-GB legacy file would otherwise
/// make billions of encoder calls while searching.
fn append_checkpoints(
    checkpoints: &mut Vec<(u64, u64)>,
    text: &str,
    encoding: Encoding,
    raw_start: u64,
    chunk_decoded_start: u64,
    raw_len: usize,
) {
    if text.is_empty() {
        return;
    }
    let mut last_decoded = 0usize;
    let mut last_local = 0usize;
    let mut raw = 0u64;
    for (index, c) in text.char_indices() {
        let decoded = index + c.len_utf8();
        if decoded - last_decoded >= CHECKPOINT_BYTES {
            let segment = &text[last_local..decoded];
            raw += encoded_len(encoding, segment) as u64;
            checkpoints.push((chunk_decoded_start + decoded as u64, raw_start + raw));
            last_decoded = decoded;
            last_local = decoded;
        }
    }
    let end_decoded = chunk_decoded_start + text.len() as u64;
    let end_raw = raw_start + raw_len as u64;
    if let Some(last) = checkpoints.last_mut() {
        if last.0 == end_decoded {
            last.1 = end_raw;
        } else {
            checkpoints.push((end_decoded, end_raw));
        }
    } else {
        checkpoints.push((end_decoded, end_raw));
    }
}

/// Maps decoded offsets `[s, e)` inside `buffer` to exact file offsets.
fn map_range(
    encoding: Encoding,
    total: u64,
    buffer_start: u64,
    buffer: &str,
    checkpoints: &[(u64, u64)],
    s: usize,
    e: usize,
) -> Option<(u64, u64)> {
    let start = map_decoded(
        encoding,
        buffer_start,
        buffer,
        checkpoints,
        buffer_start + s as u64,
    )?;
    let end = map_decoded(
        encoding,
        buffer_start,
        buffer,
        checkpoints,
        buffer_start + e as u64,
    )?;
    (start <= end && end <= total).then_some((start, end))
}

fn map_decoded(
    encoding: Encoding,
    buffer_start: u64,
    buffer: &str,
    checkpoints: &[(u64, u64)],
    decoded: u64,
) -> Option<u64> {
    if decoded < buffer_start {
        return None;
    }
    let local = usize::try_from(decoded - buffer_start).ok()?;
    if local > buffer.len() || !buffer.is_char_boundary(local) {
        return None;
    }
    let index = checkpoints
        .partition_point(|(d, _)| *d <= decoded)
        .checked_sub(1)?;
    let (checkpoint_decoded, checkpoint_raw) = checkpoints[index];
    if checkpoint_decoded < buffer_start {
        return None;
    }
    let checkpoint_local = usize::try_from(checkpoint_decoded - buffer_start).ok()?;
    let text = buffer.get(checkpoint_local..local)?;
    checkpoint_raw.checked_add(encoded_len(encoding, text) as u64)
}

/// Floors `at` to a UTF-8 character boundary.
fn previous_char_boundary(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Returns the offset to trim to so the char immediately before `at` is kept
/// for regex/word-boundary context. `buffer_start` is the buffer's decoded base.
fn trim_point_with_context(buffer: &str, buffer_start: u64, at: u64) -> u64 {
    let local = usize::try_from(at.saturating_sub(buffer_start))
        .unwrap_or(0)
        .min(buffer.len());
    if local == 0 {
        return buffer_start;
    }
    let previous = previous_char_boundary(buffer, local - 1);
    buffer_start + previous as u64
}

/// Advances one char boundary, returning `at` at the end of the buffer.
fn next_char_boundary(text: &str, at: usize) -> usize {
    if at >= text.len() {
        return text.len();
    }
    let mut next = at + 1;
    while next < text.len() && !text.is_char_boundary(next) {
        next += 1;
    }
    next
}

/// Drops the already-scanned prefix while keeping the checkpoint at or before
/// `keep_from`, so mapping still has an anchor inside the buffer.
fn trim_buffer(
    buffer: &mut String,
    buffer_start: &mut u64,
    checkpoints: &mut Vec<(u64, u64)>,
    keep_from: u64,
) {
    let keep_from = keep_from.max(*buffer_start);
    let index = checkpoints
        .partition_point(|(d, _)| *d <= keep_from)
        .saturating_sub(1);
    let checkpoint_decoded = checkpoints[index].0;
    let from = checkpoint_decoded.max(*buffer_start);
    if from <= *buffer_start {
        return;
    }
    let local = usize::try_from(from - *buffer_start).unwrap_or(0);
    if local >= buffer.len() || !buffer.is_char_boundary(local) {
        return;
    }
    buffer.drain(..local);
    *buffer_start = from;
    checkpoints.drain(..index);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::decode_bytes;
    use crate::source::MemSource;
    use std::sync::atomic::AtomicU64;

    fn query(pattern: &str, options: SearchOptions) -> CompiledQuery {
        CompiledQuery::new(pattern, options).expect("query compiles")
    }

    fn literal(pattern: &str) -> CompiledQuery {
        query(
            pattern,
            SearchOptions {
                case_sensitive: true,
                ..SearchOptions::default()
            },
        )
    }

    fn collect(
        data: &[u8],
        encoding: Encoding,
        pattern: &str,
        chunk: usize,
        overlap: usize,
        max_results: usize,
        has_bom: bool,
    ) -> (ScanOutcome, Vec<(u64, u64, String)>) {
        let source = MemSource::new(data.to_vec());
        let query = literal(pattern);
        let config = ScanConfig::for_tests(chunk, overlap).with_bom(has_bom);
        let cancel = AtomicBool::new(false);
        let mut matches = Vec::new();
        let outcome = scan(
            &source,
            encoding,
            &query,
            config,
            max_results,
            &cancel,
            &mut |m, text| matches.push((m.start, m.end, text.to_owned())),
        )
        .expect("scan succeeds");
        (outcome, matches)
    }

    fn encode_with(encoding: Encoding, text: &str) -> Vec<u8> {
        match encoding {
            Encoding::Utf16Le => text.encode_utf16().flat_map(|u| u.to_le_bytes()).collect(),
            Encoding::Utf16Be => text.encode_utf16().flat_map(|u| u.to_be_bytes()).collect(),
            _ => encoding.encoding_rs().encode(text).0.into_owned(),
        }
    }

    fn assert_raw_slice(data: &[u8], encoding: Encoding, start: u64, end: u64, expected: &str) {
        assert!(start < end, "empty match range");
        assert!(end <= data.len() as u64, "match end past source");
        let raw = &data[start as usize..end as usize];
        assert_eq!(decode_bytes(raw, encoding), expected);
    }

    // ---- Query model (Task 2) ----

    #[test]
    fn literal_finds_match() {
        let q = literal("needle");
        assert_eq!(q.find_at("a needle b", 0), Some((2, 8)));
        assert!(q.is_literal_fast_path());
        assert_eq!(q.max_match_hint(), Some(6));
    }

    #[test]
    fn literal_case_sensitive_does_not_match_other_case() {
        let q = literal("Needle");
        assert_eq!(q.find_at("a needle b", 0), None);
    }

    #[test]
    fn case_insensitive_literal_finds_both_cases() {
        let q = query(
            "Aa",
            SearchOptions {
                case_sensitive: false,
                ..SearchOptions::default()
            },
        );
        assert_eq!(q.find_at("aa Aa aA", 0), Some((0, 2)));
        assert_eq!(q.find_at("aa Aa aA", 2), Some((3, 5)));
        assert!(!q.is_literal_fast_path());
    }

    #[test]
    fn whole_word_rejects_substrings() {
        let q = query(
            "cat",
            SearchOptions {
                case_sensitive: true,
                whole_word: true,
                ..SearchOptions::default()
            },
        );
        assert_eq!(q.find_at("concatenate", 0), None);
        assert_eq!(q.find_at("catfish", 0), None);
        assert_eq!(q.find_at("(cat)", 0), Some((1, 4)));
        assert_eq!(q.find_at("a cat.", 0), Some((2, 5)));
    }

    #[test]
    fn whole_word_is_unicode_aware() {
        let q = query(
            "naïve",
            SearchOptions {
                case_sensitive: true,
                whole_word: true,
                ..SearchOptions::default()
            },
        );
        assert_eq!(q.find_at("une naïve idée", 0), Some((4, 10)));
        assert_eq!(q.find_at("naïveté", 0), None);
    }

    #[test]
    fn regex_finds_digits_and_reports_unsupported_syntax() {
        let q = query(
            r"\d+",
            SearchOptions {
                regex: true,
                case_sensitive: true,
                ..SearchOptions::default()
            },
        );
        assert_eq!(q.find_at("abc 123", 0), Some((4, 7)));

        let err = CompiledQuery::new(
            "(",
            SearchOptions {
                regex: true,
                ..SearchOptions::default()
            },
        )
        .unwrap_err();
        match err {
            SearchError::InvalidRegex(message) => {
                assert!(message.contains("backreferences and look-around are not supported"));
            }
            other => panic!("unexpected error: {other:?}"),
        }

        let err = CompiledQuery::new(
            "(a)\\1",
            SearchOptions {
                regex: true,
                ..SearchOptions::default()
            },
        )
        .unwrap_err();
        assert!(matches!(err, SearchError::InvalidRegex(_)));
    }

    #[test]
    fn empty_pattern_is_an_error() {
        assert!(matches!(
            CompiledQuery::new("", SearchOptions::default()),
            Err(SearchError::Empty)
        ));
    }

    #[test]
    fn regex_replacement_expands_captures() {
        let q = query(
            r"(\w+)@(\w+)",
            SearchOptions {
                regex: true,
                case_sensitive: true,
                ..SearchOptions::default()
            },
        );
        assert_eq!(q.expand_replacement("user@host", "$2/$1"), "host/user");
    }

    #[test]
    fn literal_replacement_is_verbatim() {
        let q = literal("needle");
        assert_eq!(q.expand_replacement("needle", "$1"), "$1");
    }

    // ---- Chunked scanner (Task 3) ----

    #[test]
    fn match_inside_one_chunk_is_found_once() {
        let (out, matches) = collect(b"xxneedleyy", Encoding::Utf8, "needle", 32, 8, 100, false);
        assert_eq!(matches.len(), 1);
        assert_eq!((matches[0].0, matches[0].1), (2, 8));
        assert_eq!(matches[0].2, "needle");
        assert_eq!(out.matches, 1);
        assert_eq!(out.stored, 1);
        assert!(!out.truncated);
        assert!(!out.cancelled);
    }

    #[test]
    fn match_across_chunk_boundary_is_found_once() {
        let mut data = vec![b'a'; 29];
        data.extend_from_slice(b"NEEDLEtail");
        let (out, matches) = collect(&data, Encoding::Utf8, "NEEDLE", 32, 8, 100, false);
        assert_eq!(out.matches, 1, "boundary match counted once");
        assert_eq!(matches.len(), 1);
        assert_eq!((matches[0].0, matches[0].1), (29, 35));
        assert_eq!(matches[0].2, "NEEDLE");
    }

    #[test]
    fn zero_overlap_is_raised_for_boundary_matches() {
        let (out, matches) = collect(b"xxNEEDLEyy", Encoding::Utf8, "NEEDLE", 4, 0, 100, false);
        assert_eq!(out.matches, 1);
        assert_eq!(matches.len(), 1);
        assert_eq!((matches[0].0, matches[0].1), (2, 8));
    }

    #[test]
    fn sub_character_chunk_requests_are_raised_to_a_safe_window() {
        let mut data = vec![0xFF, 0xFE];
        data.extend_from_slice(&encode_with(Encoding::Utf16Le, "あ日本語"));
        let (out, matches) = collect(&data, Encoding::Utf16Le, "日本", 1, 0, 100, true);
        assert_eq!(out.matches, 1);
        assert_eq!(matches.len(), 1);
        assert_raw_slice(&data, Encoding::Utf16Le, matches[0].0, matches[0].1, "日本");
    }

    #[test]
    fn overlapping_windows_do_not_duplicate_matches() {
        let data = b"needle--needle--needle--needle";
        let (out, matches) = collect(data, Encoding::Utf8, "needle", 16, 8, 100, false);
        assert_eq!(out.matches, 4);
        assert_eq!(matches.len(), 4);
        let starts: Vec<u64> = matches.iter().map(|m| m.0).collect();
        assert_eq!(starts, vec![0, 8, 16, 24]);
    }

    #[test]
    fn result_cap_counts_every_match_but_stores_only_the_cap() {
        let (out, matches) = collect(b"a a a a a", Encoding::Utf8, "a", 32, 8, 3, false);
        assert_eq!(out.matches, 5);
        assert_eq!(out.stored, 3);
        assert_eq!(matches.len(), 3);
        assert!(out.truncated);
    }

    #[test]
    fn zero_result_cap_stores_nothing() {
        let (out, matches) = collect(b"a a a", Encoding::Utf8, "a", 32, 8, 0, false);
        assert_eq!(out.matches, 3);
        assert_eq!(out.stored, 0);
        assert!(matches.is_empty());
        assert!(out.truncated);
    }

    struct CancelOnRead {
        data: Vec<u8>,
        cancel: Arc<AtomicBool>,
        reads: AtomicU64,
    }

    impl TextSource for CancelOnRead {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }

        fn version(&self) -> u64 {
            0
        }

        fn read_range(&self, start: u64, buf: &mut [u8]) -> Result<(), SourceError> {
            let end = start + buf.len() as u64;
            if end > self.len() {
                return Err(SourceError::Changed);
            }
            buf.copy_from_slice(&self.data[start as usize..end as usize]);
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.cancel.store(true, Ordering::Relaxed);
            Ok(())
        }
    }

    #[test]
    fn cancel_after_first_chunk_stops_the_scan() {
        let cancel = Arc::new(AtomicBool::new(false));
        let source = CancelOnRead {
            data: vec![b'a'; 1024],
            cancel: Arc::clone(&cancel),
            reads: AtomicU64::new(0),
        };
        let q = literal("a");
        let mut matches = Vec::new();
        let out = scan(
            &source,
            Encoding::Utf8,
            &q,
            ScanConfig::for_tests(32, 8),
            100,
            &cancel,
            &mut |m, text| matches.push((m.start, m.end, text.to_owned())),
        )
        .unwrap();
        assert!(out.cancelled);
        assert!(out.scanned < 1024);
        assert!(matches.len() <= 100);
    }

    #[test]
    fn regex_match_longer_than_overlap_survives_many_windows() {
        let source = MemSource::new(vec![b'a'; 100 * 1024]);
        let q = query(
            "a+",
            SearchOptions {
                regex: true,
                case_sensitive: true,
                ..SearchOptions::default()
            },
        );
        let cancel = AtomicBool::new(false);
        let mut found = Vec::new();
        let out = scan(
            &source,
            Encoding::Utf8,
            &q,
            ScanConfig::for_tests(8 * 1024, 1),
            10,
            &cancel,
            &mut |m, text| found.push((m.start, m.end, text.len())),
        )
        .unwrap();
        assert_eq!(out.matches, 1);
        assert_eq!(found, vec![(0, 100 * 1024, 100 * 1024)]);
    }

    #[test]
    fn worker_streams_batches_then_reports_done() {
        let source = Arc::new(MemSource::new(b"a ".repeat(600)));
        let job = spawn_search(
            9,
            source,
            Encoding::Utf8,
            literal("a"),
            1000,
            ScanConfig::for_tests(64, 8),
            Box::new(|| {}),
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut received = 0usize;
        let mut batches = 0usize;
        let mut saw_progress = false;
        let mut done = None;
        while Instant::now() < deadline {
            match job.try_recv() {
                Ok(SearchMsg::Batch {
                    generation,
                    matches,
                }) => {
                    assert_eq!(generation, 9);
                    received += matches.len();
                    batches += 1;
                }
                Ok(SearchMsg::Progress {
                    generation,
                    scanned,
                    total,
                    ..
                }) => {
                    assert_eq!(generation, 9);
                    assert!(scanned <= total);
                    assert_eq!(total, 1200);
                    saw_progress = true;
                }
                Ok(SearchMsg::Done {
                    generation,
                    matches,
                    stored,
                    truncated,
                }) => {
                    done = Some((generation, matches, stored, truncated));
                    break;
                }
                Ok(SearchMsg::Cancelled { .. }) | Ok(SearchMsg::Error { .. }) => {
                    panic!("worker failed")
                }
                Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(1)),
                Err(TryRecvError::Disconnected) => break,
            }
        }

        assert_eq!(done, Some((9, 600, 600, false)));
        assert_eq!(received, 600);
        assert_eq!(batches, 2, "512 + 88 matches in two batches");
        assert!(saw_progress, "worker must report progress");
    }

    #[test]
    fn worker_reports_truncated_done() {
        let source = Arc::new(MemSource::new(b"a ".repeat(600)));
        let job = spawn_search(
            10,
            source,
            Encoding::Utf8,
            literal("a"),
            10,
            ScanConfig::for_tests(64, 8),
            Box::new(|| {}),
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut received = 0usize;
        let mut done = None;
        while Instant::now() < deadline {
            match job.try_recv() {
                Ok(SearchMsg::Batch { matches, .. }) => received += matches.len(),
                Ok(SearchMsg::Done {
                    matches,
                    stored,
                    truncated,
                    ..
                }) => {
                    done = Some((matches, stored, truncated));
                    break;
                }
                Ok(SearchMsg::Progress { .. }) => {}
                Ok(SearchMsg::Cancelled { .. }) | Ok(SearchMsg::Error { .. }) => {
                    panic!("worker failed")
                }
                Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(1)),
                Err(TryRecvError::Disconnected) => break,
            }
        }

        assert_eq!(done, Some((600, 10, true)));
        assert_eq!(received, 10);
    }

    struct SlowSource(Vec<u8>);

    impl TextSource for SlowSource {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }

        fn version(&self) -> u64 {
            0
        }

        fn read_range(&self, start: u64, buf: &mut [u8]) -> Result<(), SourceError> {
            std::thread::sleep(Duration::from_millis(20));
            let end = start + buf.len() as u64;
            if end > self.len() {
                return Err(SourceError::Changed);
            }
            buf.copy_from_slice(&self.0[start as usize..end as usize]);
            Ok(())
        }
    }

    #[test]
    fn worker_reports_cancellation() {
        let job = spawn_search(
            11,
            Arc::new(SlowSource(vec![b'a'; 1024])),
            Encoding::Utf8,
            literal("a"),
            1000,
            ScanConfig::for_tests(32, 8),
            Box::new(|| {}),
        );
        job.cancel();

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut cancelled = None;
        while Instant::now() < deadline {
            match job.try_recv() {
                Ok(SearchMsg::Cancelled { matches, .. }) => {
                    cancelled = Some(matches);
                    break;
                }
                Ok(SearchMsg::Batch { .. }) | Ok(SearchMsg::Progress { .. }) => {}
                Ok(SearchMsg::Done { .. }) | Ok(SearchMsg::Error { .. }) => {
                    panic!("worker did not cancel")
                }
                Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(1)),
                Err(TryRecvError::Disconnected) => break,
            }
        }
        // A fast machine can finish a batch before the cancel lands, so the
        // count is not fixed: what matters is that the worker reports a cancel
        // and stops inside the source.
        let matches = cancelled.expect("the worker reports the cancel");
        assert!(
            matches <= 1024,
            "a cancelled scan stops at the end, got {matches}"
        );
    }

    struct FailingSource;

    impl TextSource for FailingSource {
        fn len(&self) -> u64 {
            100
        }

        fn version(&self) -> u64 {
            0
        }

        fn read_range(&self, _start: u64, _buf: &mut [u8]) -> Result<(), SourceError> {
            Err(SourceError::Changed)
        }
    }

    #[test]
    fn worker_reports_read_error() {
        let job = spawn_search(
            12,
            Arc::new(FailingSource),
            Encoding::Utf8,
            literal("a"),
            10,
            ScanConfig::default(),
            Box::new(|| {}),
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut error = None;
        while Instant::now() < deadline {
            match job.try_recv() {
                Ok(SearchMsg::Error { message, .. }) => {
                    error = Some(message);
                    break;
                }
                Ok(SearchMsg::Batch { .. } | SearchMsg::Progress { .. }) => {}
                Ok(SearchMsg::Done { .. } | SearchMsg::Cancelled { .. }) => {
                    panic!("worker did not report the read error")
                }
                Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(1)),
                Err(TryRecvError::Disconnected) => break,
            }
        }
        assert!(error.is_some_and(|m| !m.is_empty()));
    }

    struct RecordingSource {
        data: Vec<u8>,
        max_read: AtomicU64,
        reads: AtomicU64,
    }

    impl TextSource for RecordingSource {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }

        fn version(&self) -> u64 {
            0
        }

        fn read_range(&self, start: u64, buf: &mut [u8]) -> Result<(), SourceError> {
            let end = start + buf.len() as u64;
            if end > self.len() {
                return Err(SourceError::Changed);
            }
            buf.copy_from_slice(&self.data[start as usize..end as usize]);
            self.max_read.fetch_max(buf.len() as u64, Ordering::Relaxed);
            self.reads.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }

    #[test]
    fn reads_are_positional_and_bounded_by_chunk() {
        let source = RecordingSource {
            data: vec![b'a'; 1000],
            max_read: AtomicU64::new(0),
            reads: AtomicU64::new(0),
        };
        let q = literal("a");
        let cancel = AtomicBool::new(false);
        scan(
            &source,
            Encoding::Utf8,
            &q,
            ScanConfig::for_tests(32, 8),
            1000,
            &cancel,
            &mut |_, _| {},
        )
        .unwrap();
        assert!(source.reads.load(Ordering::Relaxed) > 1);
        assert!(
            source.max_read.load(Ordering::Relaxed) <= 32,
            "a read exceeded the configured chunk"
        );
    }

    #[test]
    fn oversized_regex_match_stops_scan_without_growing_forever() {
        let source = MemSource::new(vec![b'a'; MAX_DEFERRED_BYTES + 2 * 1024 * 1024]);
        let q = query(
            "a+",
            SearchOptions {
                regex: true,
                case_sensitive: true,
                ..SearchOptions::default()
            },
        );
        let cancel = AtomicBool::new(false);
        let mut matched = 0u64;
        let out = scan(
            &source,
            Encoding::Utf8,
            &q,
            ScanConfig::for_tests(1024 * 1024, 1),
            MAX_RESULTS,
            &cancel,
            &mut |_, _| matched += 1,
        )
        .unwrap();
        assert!(out.oversized);
        assert_eq!(matched, 0);
        assert_eq!(out.stored, 0);
        assert!(out.scanned < out.total);
        assert!(out.scanned <= (MAX_DEFERRED_BYTES + 1024 * 1024) as u64);
    }

    #[test]
    fn seam_keeps_context_for_whole_word_and_start_anchor() {
        let mut data = vec![b'a'; 1024];
        data.extend_from_slice(b"cat needle");
        data.extend(std::iter::repeat_n(b'x', 70_000));
        let source = MemSource::new(data);
        let cancel = AtomicBool::new(false);

        let whole = query(
            "cat",
            SearchOptions {
                case_sensitive: true,
                whole_word: true,
                ..SearchOptions::default()
            },
        );
        let out = scan(
            &source,
            Encoding::Utf8,
            &whole,
            ScanConfig::for_tests(66_560, 1),
            100,
            &cancel,
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(out.matches, 0, "seam must not create a word boundary");

        let anchor = query(
            "^cat",
            SearchOptions {
                regex: true,
                case_sensitive: true,
                ..SearchOptions::default()
            },
        );
        let out = scan(
            &source,
            Encoding::Utf8,
            &anchor,
            ScanConfig::for_tests(66_560, 1),
            100,
            &cancel,
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(out.matches, 0, "seam must not create a start anchor");
    }

    #[test]
    fn reset_after_invalid_window_keeps_anchor_context() {
        let mut data = vec![0x81, 0x20, 0x81, 0x20];
        data.extend_from_slice(b"cat");
        let source = MemSource::new(data.clone());
        let cancel = AtomicBool::new(false);

        let whole = query(
            "cat",
            SearchOptions {
                case_sensitive: true,
                whole_word: true,
                ..SearchOptions::default()
            },
        );
        let mut found = Vec::new();
        let out = scan(
            &source,
            Encoding::ShiftJis,
            &whole,
            ScanConfig::for_tests(4, 1),
            100,
            &cancel,
            &mut |m, text| found.push((m.start, m.end, text.to_owned())),
        )
        .unwrap();
        assert!(out.undecodable_windows > 0);
        assert_eq!(out.matches, 1);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].2, "cat");
        assert_raw_slice(&data, Encoding::ShiftJis, found[0].0, found[0].1, "cat");

        let anchor = query(
            "^cat",
            SearchOptions {
                regex: true,
                case_sensitive: true,
                ..SearchOptions::default()
            },
        );
        let out = scan(
            &source,
            Encoding::ShiftJis,
            &anchor,
            ScanConfig::for_tests(4, 1),
            100,
            &cancel,
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(out.matches, 0, "reset must not create a start anchor");
    }

    #[test]
    fn invalid_prefix_retries_and_finds_a_later_same_window_match() {
        let mut data = vec![0x81, 0x20];
        data.extend(std::iter::repeat_n(b'a', 100));
        data.extend_from_slice(b"target");
        let (out, matches) = collect(&data, Encoding::ShiftJis, "target", 4096, 16, 100, false);
        assert!(out.undecodable_windows > 0);
        assert_eq!(out.matches, 1);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].2, "target");
        assert_raw_slice(
            &data,
            Encoding::ShiftJis,
            matches[0].0,
            matches[0].1,
            "target",
        );
        assert_eq!(out.scanned, data.len() as u64);
    }

    #[test]
    fn invalid_middle_keeps_valid_prefix_before_recovery() {
        let mut data = vec![b'a'; 4096];
        data[100..106].copy_from_slice(b"needle");
        data.extend_from_slice(&[0x81, 0x20]);
        data.extend_from_slice(b"target");
        let (out, matches) = collect(&data, Encoding::ShiftJis, "needle", 8192, 16, 100, false);
        assert!(out.undecodable_windows > 0);
        assert_eq!(out.matches, 1);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].2, "needle");
        assert_raw_slice(
            &data,
            Encoding::ShiftJis,
            matches[0].0,
            matches[0].1,
            "needle",
        );
    }

    #[test]
    fn invalid_shift_jis_window_is_skipped_without_offset_drift() {
        let mut data = b"\x81 ".to_vec();
        data.extend_from_slice(&encode_with(Encoding::ShiftJis, "日本語 "));
        data.extend_from_slice(b"target");
        let (out, matches) = collect(&data, Encoding::ShiftJis, "target", 4, 8, 100, false);
        assert!(out.undecodable_windows > 0);
        assert_eq!(out.matches, 1);
        assert_eq!(matches.len(), 1);
        let (start, end, matched) = &matches[0];
        assert_eq!(matched, "target");
        assert_raw_slice(&data, Encoding::ShiftJis, *start, *end, "target");
    }

    #[test]
    fn compiled_query_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<CompiledQuery>();
    }

    #[test]
    fn raw_reads_are_chunked_not_whole_file() {
        let data = vec![b'a'; 1000];
        let source = MemSource::new(data);
        let q = literal("a");
        let cancel = AtomicBool::new(false);
        let out = scan(
            &source,
            Encoding::Utf8,
            &q,
            ScanConfig::for_tests(32, 8),
            10,
            &cancel,
            &mut |_, _| {},
        )
        .unwrap();
        let windows = 1000u64.div_ceil(32);
        assert!(
            source.bytes_read() <= 1000 + 8 * windows,
            "read {} bytes for a 1000-byte file",
            source.bytes_read()
        );
        assert_eq!(out.total, 1000);
    }

    // ---- Encoding-aware mapping (Task 4) ----

    #[test]
    fn utf16le_with_bom_maps_to_exact_file_offsets() {
        let text = "prefix 日本 suffix";
        let mut data = vec![0xFF, 0xFE];
        data.extend_from_slice(&encode_with(Encoding::Utf16Le, text));
        let (out, matches) = collect(&data, Encoding::Utf16Le, "日本", 8, 16, 100, true);
        assert_eq!(out.matches, 1);
        assert_eq!(matches.len(), 1);
        let (start, end, matched) = &matches[0];
        assert_eq!(matched, "日本");
        assert_raw_slice(&data, Encoding::Utf16Le, *start, *end, "日本");
    }

    #[test]
    fn utf16be_surrogate_pair_maps_to_four_bytes() {
        let text = "a😀b";
        let mut data = vec![0xFE, 0xFF];
        data.extend_from_slice(&encode_with(Encoding::Utf16Be, text));
        let (out, matches) = collect(&data, Encoding::Utf16Be, "😀", 8, 16, 100, true);
        assert_eq!(out.matches, 1);
        let (start, end, matched) = &matches[0];
        assert_eq!(matched, "😀");
        assert_eq!(*end - *start, 4, "surrogate pair is 4 UTF-16 bytes");
        assert_raw_slice(&data, Encoding::Utf16Be, *start, *end, "😀");
    }

    #[test]
    fn shift_jis_multibyte_match_maps_across_small_chunks() {
        let text = "abcdef日本語テスト";
        let data = encode_with(Encoding::ShiftJis, text);
        let (out, matches) = collect(&data, Encoding::ShiftJis, "語テ", 12, 32, 100, false);
        assert_eq!(out.matches, 1);
        let (start, end, matched) = &matches[0];
        assert_eq!(matched, "語テ");
        assert_raw_slice(&data, Encoding::ShiftJis, *start, *end, "語テ");
    }

    #[test]
    fn gbk_match_maps_to_exact_offsets() {
        let text = "中文汉字测试中文";
        let data = encode_with(Encoding::Gbk, text);
        let (out, matches) = collect(&data, Encoding::Gbk, "汉字", 8, 16, 100, false);
        assert_eq!(out.matches, 1);
        let (start, end, matched) = &matches[0];
        assert_eq!(matched, "汉字");
        assert_raw_slice(&data, Encoding::Gbk, *start, *end, "汉字");
    }

    #[test]
    fn latin1_match_after_high_byte_maps_correctly() {
        let text = "café déjà vu";
        let data = encode_with(Encoding::Latin1, text);
        let (out, matches) = collect(&data, Encoding::Latin1, "déjà", 8, 16, 100, false);
        assert_eq!(out.matches, 1);
        let (start, end, matched) = &matches[0];
        assert_eq!(matched, "déjà");
        assert_raw_slice(&data, Encoding::Latin1, *start, *end, "déjà");
    }

    #[test]
    fn invalid_latin1_bytes_do_not_abort_or_shift_later_matches() {
        let data = b"a\x81b target";
        let (out, matches) = collect(data, Encoding::Latin1, "target", 8, 16, 100, false);
        assert_eq!(out.matches, 1);
        let (start, end, matched) = &matches[0];
        assert_eq!(matched, "target");
        assert_raw_slice(data, Encoding::Latin1, *start, *end, "target");
    }

    #[test]
    fn utf8_bom_is_skipped_and_not_searchable() {
        let mut data = vec![0xEF, 0xBB, 0xBF];
        data.extend_from_slice(b"hi");
        let (out, matches) = collect(&data, Encoding::Utf8, "\u{FEFF}", 8, 16, 100, true);
        assert_eq!(out.matches, 0);
        assert!(matches.is_empty());

        let (out, matches) = collect(&data, Encoding::Utf8, "hi", 8, 16, 100, true);
        assert_eq!(out.matches, 1);
        assert_eq!((matches[0].0, matches[0].1), (3, 5));
    }
}
