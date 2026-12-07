//! Cross-module search, replace and tail coverage (SRCH-01..05, OPEN-08).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use whim::doc::{Doc, TailPoll};
use whim::encoding::{self, Encoding};
use whim::open::open_blocking;
use whim::replace::{ReplaceError, build_replace_plan};
use whim::search::{self, CompiledQuery, ScanConfig, SearchMsg, SearchOptions};
use whim::source::read_clamped;
use whim::view::searchpanel::{RESULT_CAP, SearchState, nav_index};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "whim-search-int-{}-{n}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir(&path).expect("unique temp dir");
        Self(path)
    }

    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).expect("write fixture");
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn open_doc(path: &Path) -> Doc {
    Doc::new(open_blocking(path).expect("open"), 1, Box::new(|| {}))
}

fn query(pattern: &str, options: SearchOptions) -> CompiledQuery {
    CompiledQuery::new(pattern, options).expect("compile query")
}

fn scan_doc(doc: &Doc, q: &CompiledQuery, config: ScanConfig) -> Vec<search::SearchMatch> {
    let cancel = AtomicBool::new(false);
    let mut matches = Vec::new();
    search::scan(
        &doc.buffer,
        doc.encoding,
        q,
        config,
        usize::MAX,
        &cancel,
        &mut |m, _| matches.push(m),
    )
    .expect("scan");
    matches
}

fn raw(doc: &Doc, m: search::SearchMatch) -> Vec<u8> {
    read_clamped(
        &doc.buffer,
        m.start,
        usize::try_from(m.end - m.start).expect("match length"),
    )
    .expect("read match")
}

#[test]
fn literal_case_and_whole_word_options() {
    let dir = TempDir::new();
    let path = dir.file("a.txt", b"Needle needle needless\nneedle\n");
    let doc = open_doc(&path);
    let literal = scan_doc(
        &doc,
        &query("needle", SearchOptions::default()),
        ScanConfig::default(),
    );
    assert_eq!(
        literal.len(),
        4,
        "needless also contains the literal substring"
    );

    let case = scan_doc(
        &doc,
        &query(
            "needle",
            SearchOptions {
                case_sensitive: true,
                ..SearchOptions::default()
            },
        ),
        ScanConfig::default(),
    );
    assert_eq!(case.len(), 3, "needless contains the substring");

    let whole = scan_doc(
        &doc,
        &query(
            "needle",
            SearchOptions {
                whole_word: true,
                ..SearchOptions::default()
            },
        ),
        ScanConfig::default(),
    );
    assert_eq!(whole.len(), 3, "needless must not match a whole word");
}

#[test]
fn regex_and_invalid_regex() {
    let dir = TempDir::new();
    let path = dir.file("n.txt", b"a1 b22 c333\n");
    let doc = open_doc(&path);
    let matches = scan_doc(
        &doc,
        &query(
            "\\d+",
            SearchOptions {
                regex: true,
                ..SearchOptions::default()
            },
        ),
        ScanConfig::default(),
    );
    assert_eq!(matches.len(), 3);
    assert!(
        CompiledQuery::new(
            "[",
            SearchOptions {
                regex: true,
                ..SearchOptions::default()
            }
        )
        .is_err()
    );
}

#[test]
fn chunk_boundary_match_is_reported_once() {
    let dir = TempDir::new();
    let path = dir.file("boundary.txt", b"xxneedleyy needle\n");
    let doc = open_doc(&path);
    let matches = scan_doc(
        &doc,
        &query("needle", SearchOptions::default()),
        ScanConfig::for_tests(8, 8).with_bom(doc.has_bom),
    );
    assert_eq!(matches.len(), 2);
    assert_eq!(raw(&doc, matches[0]), b"needle");
}

#[test]
fn matches_decode_in_each_encoding() {
    let dir = TempDir::new();
    let cases: &[(Encoding, &str)] = &[
        (Encoding::Utf16Le, "alpha\r\nbeta\r\n"),
        (Encoding::Utf16Be, "alpha\r\nbeta\r\n"),
        (Encoding::ShiftJis, "alpha\nbeta\n"),
    ];
    for &(encoding, text) in cases {
        let mut bytes = if encoding == Encoding::Utf16Le {
            vec![0xFF, 0xFE]
        } else if encoding == Encoding::Utf16Be {
            vec![0xFE, 0xFF]
        } else {
            Vec::new()
        };
        bytes.extend_from_slice(&encoding.encode_text(text));
        let path = dir.file(&format!("{}.txt", encoding.label()), &bytes);
        let doc = open_doc(&path);
        let matches = scan_doc(
            &doc,
            &query("beta", SearchOptions::default()),
            ScanConfig::default().with_bom(doc.has_bom),
        );
        assert_eq!(matches.len(), 1, "{} matches", encoding.label());
        assert_eq!(
            encoding::decode_bytes(&raw(&doc, matches[0]), doc.encoding),
            "beta",
            "{} offsets map to the query",
            encoding.label()
        );
    }
}

#[test]
fn result_state_caps_at_fifty_thousand_and_keeps_true_total() {
    let mut state = SearchState {
        query: "x".to_owned(),
        ..SearchState::default()
    };
    let generation = state.query_changed();
    state.begin(generation, 1);
    let rows: Vec<search::SearchMatch> = (0..60_000)
        .map(|i| search::SearchMatch {
            start: i * 2,
            end: i * 2 + 1,
        })
        .collect();
    for chunk in rows.chunks(1_000) {
        state.on_msg(SearchMsg::Batch {
            generation,
            matches: chunk.to_vec(),
        });
    }
    state.on_msg(SearchMsg::Done {
        generation,
        matches: 60_000,
        stored: RESULT_CAP as u64,
        truncated: true,
    });
    assert_eq!(state.results.len(), RESULT_CAP);
    assert_eq!(state.total, 60_000);
    assert!(state.truncated);
}

#[test]
fn navigation_wraps_forward_and_backward() {
    let rows = vec![
        search::SearchMatch { start: 10, end: 12 },
        search::SearchMatch { start: 20, end: 22 },
    ];
    assert_eq!(nav_index(&rows, 0, true), (Some(0), false));
    assert_eq!(nav_index(&rows, 99, true), (Some(0), true));
    assert_eq!(nav_index(&rows, 0, false), (Some(1), true));
}

fn finish_replace(doc: &mut Doc) -> Option<Result<whim::doc::ReplaceSummary, String>> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let message = {
            let job = doc.replace_job.as_ref()?;
            job.rx.recv_timeout(Duration::from_millis(250)).ok()
        };
        if let Some(message) = message
            && let Some(result) = doc.handle_replace_msg(message)
        {
            return Some(result);
        }
        doc.replace_job.as_ref()?;
        assert!(Instant::now() < deadline, "replace worker timed out");
    }
}

#[test]
fn replace_all_is_one_undo_and_one_redo() {
    let dir = TempDir::new();
    let path = dir.file("replace.txt", b"one two one two one\n");
    let before = std::fs::read(&path).unwrap();
    let mut doc = open_doc(&path);
    doc.start_replace_all(
        query("one", SearchOptions::default()),
        "1".to_owned(),
        Box::new(|| {}),
    )
    .unwrap();
    let result = finish_replace(&mut doc)
        .expect("terminal result")
        .expect("replace ok");
    assert_eq!(result.count, 3);
    assert_eq!(
        read_clamped(&doc.buffer, 0, 64).unwrap(),
        b"1 two 1 two 1\n"
    );
    assert!(doc.is_dirty());
    assert!(doc.undo(), "one undo restores the whole plan");
    assert_eq!(read_clamped(&doc.buffer, 0, 64).unwrap(), before);
    assert!(doc.redo(), "one redo re-applies it");
    assert_eq!(
        read_clamped(&doc.buffer, 0, 64).unwrap(),
        b"1 two 1 two 1\n"
    );
}

#[test]
fn replace_all_cancel_leaves_bytes_unchanged() {
    let dir = TempDir::new();
    let mut contents = Vec::new();
    for _ in 0..20_000 {
        contents.extend_from_slice(b"one two\n");
    }
    let path = dir.file("cancel.txt", &contents);
    let mut doc = open_doc(&path);
    let before = read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap();
    doc.start_replace_all(
        query("one", SearchOptions::default()),
        "1".to_owned(),
        Box::new(|| {}),
    )
    .unwrap();
    doc.cancel_replace_all();
    let _ = finish_replace(&mut doc);
    assert_eq!(
        read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
        before
    );
    assert!(!doc.is_dirty());
}

#[test]
fn replace_current_expands_captures_and_encodes_utf16() {
    let dir = TempDir::new();
    let mut bytes = vec![0xFF, 0xFE];
    bytes.extend_from_slice(&Encoding::Utf16Le.encode_text("name: bob\r\n"));
    let path = dir.file("u16.txt", &bytes);
    let mut doc = open_doc(&path);
    assert_eq!(doc.encoding, Encoding::Utf16Le);
    let q = query(
        "name: (\\w+)",
        SearchOptions {
            regex: true,
            ..SearchOptions::default()
        },
    );
    let matches = scan_doc(&doc, &q, ScanConfig::default().with_bom(doc.has_bom));
    assert_eq!(matches.len(), 1);
    let m = matches[0];
    let matched = encoding::decode_bytes(&raw(&doc, m), doc.encoding);
    let replacement = q.expand_replacement(&matched, "user: $1");
    doc.replace_current(m.start..m.end, &doc.encode_input(&replacement))
        .unwrap();
    let after = encoding::decode_bytes(
        &read_clamped(&doc.buffer, 0, doc.len() as usize).unwrap(),
        doc.encoding,
    );
    assert!(after.contains("user: bob"), "{after:?}");
}

#[test]
fn cancel_before_building_a_plan_is_an_error() {
    let dir = TempDir::new();
    let path = dir.file("c.txt", b"one one\n");
    let doc = open_doc(&path);
    let cancel = AtomicBool::new(true);
    let result = build_replace_plan(
        &doc.buffer,
        doc.encoding,
        doc.has_bom,
        &query("one", SearchOptions::default()),
        "1",
        ScanConfig::default(),
        &cancel,
        &mut |_, _, _| {},
    );
    assert!(matches!(result, Err(ReplaceError::Cancelled)));
}

#[test]
fn tail_appends_cleanly_and_stops_on_truncate_and_delete() {
    let dir = TempDir::new();
    let path = dir.file("tail.log", b"one\ntwo\n");
    let mut doc = open_doc(&path);
    doc.set_tail(true).unwrap();
    let undo_len = doc.undo.undo_len();
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"three\n")
        .unwrap();
    assert_eq!(
        doc.poll_tail(Instant::now() + Duration::from_secs(1)),
        TailPoll::Appended(6)
    );
    assert_eq!(
        read_clamped(&doc.buffer, 0, 64).unwrap(),
        b"one\ntwo\nthree\n"
    );
    assert!(!doc.is_dirty());
    assert_eq!(doc.undo.undo_len(), undo_len);

    std::fs::write(&path, b"one\n").unwrap();
    assert_eq!(
        doc.poll_tail(Instant::now() + Duration::from_secs(2)),
        TailPoll::Truncated
    );
    assert!(!doc.tail);
    assert!(doc.external_change.is_some());
    std::fs::remove_file(&path).unwrap();
    assert_eq!(
        doc.poll_tail(Instant::now() + Duration::from_secs(3)),
        TailPoll::NA,
        "tail already stopped on truncation"
    );
}

#[test]
fn tail_rejects_untitled_and_disables_replace_all() {
    let mut untitled = Doc::new_empty(1);
    assert!(untitled.set_tail(true).is_err());
    let dir = TempDir::new();
    let path = dir.file("tail.txt", b"one one\n");
    let mut doc = open_doc(&path);
    doc.set_tail(true).unwrap();
    let result = doc.start_replace_all(
        query("one", SearchOptions::default()),
        "1".to_owned(),
        Box::new(|| {}),
    );
    assert!(result.unwrap_err().contains("tailing"));
}

use std::io::Write;
