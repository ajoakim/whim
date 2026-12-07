//! Cross-module integration tests for Phase 5: encoding detection and codec
//! round-trips, EOL detection, multi-file (tab-model) lifecycles, and the
//! file-change safety guarantees (SAVE-06/07).
//!
//! These tests use only the public `whim` library surface, so they exercise the
//! same units the app wires together without duplicating `src/` unit tests:
//! `open` -> `Doc` -> `save` -> re-open, plus `poll_change`/`adopt_external`/
//! `reset_for_reload` against real files on disk.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use whim::doc::{Doc, PollResult, SaveOutcome};
use whim::encoding::{self, ConvertStream, ConvertTransform, Encoding, EncodingSource};
use whim::open::{OpenOptions, open_blocking, open_blocking_with};
use whim::source::{EolKind, read_clamped};
use whim::undo::EditOrigin;

// ---- Test file-system helpers (the crate's `testutil` is unit-test-only) ----

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A unique directory under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("whim-int-{}-{n}-{nanos}", std::process::id()));
        std::fs::create_dir(&path).expect("create unique temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.0.join(name);
        std::fs::write(&p, bytes).expect("write fixture file");
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ---- Shared helpers ----

/// Encodes `s` with `enc`. UTF-16 has no `encoding_rs` encoder, so code units
/// are written directly (same as `ConvertStream` does in production).
fn encode_with(enc: Encoding, s: &str) -> Vec<u8> {
    match enc {
        Encoding::Utf16Le => s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect(),
        Encoding::Utf16Be => s.encode_utf16().flat_map(|u| u.to_be_bytes()).collect(),
        _ => enc.encoding_rs().encode(s).0.into_owned(),
    }
}

/// Runs the production streaming converter UTF-8 -> `to` (with optional EOL
/// normalization), returning the converted bytes.
fn converted_bytes(sample: &str, to: Encoding, eol: Option<EolKind>, to_has_bom: bool) -> Vec<u8> {
    let t = ConvertTransform {
        from: Encoding::Utf8,
        to,
        eol,
        from_has_bom: false,
        to_has_bom,
    };
    let mut stream = ConvertStream::new(&t);
    let mut out = Vec::new();
    stream.push(sample.as_bytes(), &mut out);
    stream.finish(&mut out);
    out
}

fn open_doc(path: &Path) -> Doc {
    let opened = open_blocking(path).expect("open fixture");
    Doc::new(opened, 1, Box::new(|| {}))
}

fn doc_bytes(doc: &Doc) -> Vec<u8> {
    read_clamped(&doc.buffer, 0, doc.len() as usize).expect("read whole test doc")
}

/// Drains the running save worker until a terminal outcome arrives.
fn finish_save(doc: &mut Doc) -> SaveOutcome {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let job = doc.save_job.as_ref().expect("save job running");
        let msg = job
            .rx
            .recv_timeout(Duration::from_millis(500))
            .unwrap_or_else(|e| match e {
                RecvTimeoutError::Disconnected => panic!("save worker disconnected"),
                RecvTimeoutError::Timeout => panic!("save worker timed out"),
            });
        if let Some(outcome) = doc.handle_save_msg(msg, Box::new(|| {})) {
            return outcome;
        }
        assert!(Instant::now() < deadline, "save timed out");
    }
}

fn force_poll(doc: &mut Doc) -> PollResult {
    doc.touch_poll();
    doc.poll_change(Instant::now())
}

// ---- Encoding detection (ENC-01) ----

#[test]
fn detect_utf8_and_utf16_boms() {
    let dir = TempDir::new();

    let utf8_bom = dir.file("u8.txt", b"\xEF\xBB\xBFhello\n");
    let doc = open_doc(&utf8_bom);
    assert_eq!(doc.encoding, Encoding::Utf8);
    assert!(doc.has_bom);

    let mut le = vec![0xFF, 0xFE];
    le.extend_from_slice(&encode_with(Encoding::Utf16Le, "hello"));
    let le_doc = open_doc(&dir.file("le.txt", &le));
    assert_eq!(le_doc.encoding, Encoding::Utf16Le);
    assert!(le_doc.has_bom);

    let mut be = vec![0xFE, 0xFF];
    be.extend_from_slice(&encode_with(Encoding::Utf16Be, "hello"));
    let be_doc = open_doc(&dir.file("be.txt", &be));
    assert_eq!(be_doc.encoding, Encoding::Utf16Be);
    assert!(be_doc.has_bom);
}

#[test]
fn detect_ascii_and_multibyte_utf8() {
    let dir = TempDir::new();

    let ascii = open_doc(&dir.file("ascii.txt", b"plain ascii text\n"));
    assert_eq!(ascii.encoding, Encoding::Utf8);
    assert!(!ascii.has_bom);

    let multi = open_doc(&dir.file("multi.txt", "café 日本語 中文\n".as_bytes()));
    assert_eq!(multi.encoding, Encoding::Utf8);
    assert!(!multi.has_bom);
}

#[test]
fn detect_legacy_encodings() {
    let dir = TempDir::new();

    let sjis_sample = "日本語テスト".repeat(40);
    let sjis = open_doc(&dir.file("sjis.txt", &encode_with(Encoding::ShiftJis, &sjis_sample)));
    assert_eq!(sjis.encoding, Encoding::ShiftJis, "Shift-JIS detected");

    let gbk_sample = "中文漢字測試".repeat(40);
    let gbk = open_doc(&dir.file("gbk.txt", &encode_with(Encoding::Gbk, &gbk_sample)));
    assert_eq!(gbk.encoding, Encoding::Gbk, "GBK detected");

    let latin_sample = "café naïve résumé ".repeat(40);
    let latin = open_doc(&dir.file("latin.txt", &encode_with(Encoding::Latin1, &latin_sample)));
    assert_eq!(
        latin.encoding,
        Encoding::Latin1,
        "windows-1252 detected as Latin-1"
    );
}

#[test]
fn reinterpret_is_byte_identical_preserves_undo_and_disk() {
    let dir = TempDir::new();
    let path = dir.file("legacy.txt", b"caf\xe9\n");
    let disk_before = std::fs::read(&path).unwrap();
    let mut doc = open_doc(&path);
    doc.apply_edit(0..0, b"# ", EditOrigin::Text, false)
        .unwrap();
    let edited = doc_bytes(&doc);

    doc.reinterpret(Encoding::Utf16Le).unwrap();
    assert_eq!(doc.encoding, Encoding::Utf16Le);
    assert_eq!(doc.encoding_source, EncodingSource::Manual);
    assert_eq!(doc_bytes(&doc), edited, "buffer bytes are untouched");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        disk_before,
        "reinterpretation never writes the source file"
    );
    assert!(doc.undo(), "undo history survives a codec change");
    assert_eq!(doc_bytes(&doc), disk_before);
}

#[test]
fn configured_default_is_a_low_confidence_fallback_only() {
    let dir = TempDir::new();
    let empty = dir.file("empty.txt", b"");
    let opened = open_blocking_with(
        &empty,
        OpenOptions {
            default_encoding: Some(Encoding::Utf16Le),
        },
    )
    .unwrap();
    assert_eq!(opened.encoding, Encoding::Utf16Le);
    assert_eq!(opened.encoding_source, EncodingSource::Default);

    let sample = "\u{65e5}\u{672c}\u{8a9e}\u{30c6}\u{30b9}\u{30c8}".repeat(40);
    let sjis = dir.file("sjis-wins.txt", &encode_with(Encoding::ShiftJis, &sample));
    let opened = open_blocking_with(
        &sjis,
        OpenOptions {
            default_encoding: Some(Encoding::Utf16Le),
        },
    )
    .unwrap();
    assert_eq!(opened.encoding, Encoding::ShiftJis);
    assert_eq!(opened.encoding_source, EncodingSource::Detected);
}

#[test]
fn reinterpret_refuses_while_save_is_in_flight_then_succeeds() {
    let dir = TempDir::new();
    let path = dir.file("busy.txt", b"hello\n");
    let mut doc = open_doc(&path);
    doc.start_save(path.clone(), Box::new(|| {})).unwrap();
    assert!(doc.reinterpret(Encoding::Latin1).is_err());
    assert_eq!(finish_save(&mut doc), SaveOutcome::Saved);
    doc.reinterpret(Encoding::Latin1).unwrap();
    assert_eq!(doc.encoding_source, EncodingSource::Manual);
}

// ---- EOL detection (ENC-03) ----

#[test]
fn detect_eol_styles() {
    let dir = TempDir::new();

    assert_eq!(open_doc(&dir.file("lf.txt", b"a\nb\nc\n")).eol, EolKind::Lf);
    assert_eq!(
        open_doc(&dir.file("crlf.txt", b"a\r\nb\r\n")).eol,
        EolKind::Crlf
    );
    assert_eq!(open_doc(&dir.file("cr.txt", b"a\rb\rc\r")).eol, EolKind::Cr);
    assert_eq!(
        open_doc(&dir.file("mixed.txt", b"a\r\nb\nc\r\n")).eol,
        EolKind::Mixed
    );
}

// ---- Codec round-trips (ENC-04/05/06) ----

#[test]
fn codec_round_trip_utf8_and_utf16() {
    let dir = TempDir::new();
    let sample = "café 日本語 中文\nsecond line\n";

    for enc in [Encoding::Utf8, Encoding::Utf16Le, Encoding::Utf16Be] {
        let bom = matches!(enc, Encoding::Utf16Le | Encoding::Utf16Be);
        let bytes = converted_bytes(sample, enc, None, bom);
        let path = dir.file(&format!("rt-{}.txt", enc.label().replace(' ', "_")), &bytes);
        let doc = open_doc(&path);
        assert_eq!(doc.encoding, enc, "detected {enc:?}");
        // `Encoding::decode` strips a leading BOM; the buffer holds the raw bytes.
        let raw = doc_bytes(&doc);
        let (decoded, _, had_errors) = doc.encoding.encoding_rs().decode(&raw);
        assert!(!had_errors, "{enc:?} decoded cleanly");
        assert_eq!(decoded, sample, "{enc:?} round-trips");
    }
}

#[test]
fn codec_round_trip_legacy() {
    let dir = TempDir::new();
    let cases: &[(Encoding, &str, &str)] = &[
        (Encoding::ShiftJis, "日本語テスト半角", "sjis"),
        (Encoding::Gbk, "中文漢字測試", "gbk"),
        (Encoding::Latin1, "café naïve résumé", "latin1"),
    ];

    for &(enc, text, name) in cases {
        let sample = text.repeat(40);
        let path = dir.file(&format!("{name}.txt"), &encode_with(enc, &sample));
        let doc = open_doc(&path);
        assert_eq!(doc.encoding, enc, "{name} detection");
        assert_eq!(
            encoding::decode_bytes(&doc_bytes(&doc), doc.encoding),
            sample,
            "{name} decodes back to the original text"
        );
    }
}

#[test]
fn round_trip_edit_save_reopen_with_encode_input() {
    let dir = TempDir::new();

    // UTF-8: `encode_input` is a byte-identical fast path.
    let utf8_path = dir.file("edit-utf8.txt", "start\n".as_bytes());
    let mut utf8 = open_doc(&utf8_path);
    let typed = "café 日\n";
    let bytes = utf8.encode_input(typed);
    utf8.apply_edit(utf8.len()..utf8.len(), &bytes, EditOrigin::Text, false)
        .unwrap();
    assert!(utf8.is_dirty());
    utf8.start_save(utf8_path.clone(), Box::new(|| {})).unwrap();
    assert_eq!(finish_save(&mut utf8), SaveOutcome::Saved);

    let reopened = open_doc(&utf8_path);
    assert_eq!(
        encoding::decode_bytes(&doc_bytes(&reopened), reopened.encoding),
        format!("start\n{typed}")
    );

    // Shift-JIS: `encode_input` routes through the document codec. Use enough
    // sample text for chardetng to identify the codec on re-open.
    let original = format!("{}\n", "日本語テスト".repeat(20));
    let sjis_path = dir.file("edit-sjis.txt", &encode_with(Encoding::ShiftJis, &original));
    let mut sjis = open_doc(&sjis_path);
    assert_eq!(sjis.encoding, Encoding::ShiftJis);
    let typed = "テスト日本語\n";
    let bytes = sjis.encode_input(typed);
    sjis.apply_edit(sjis.len()..sjis.len(), &bytes, EditOrigin::Text, false)
        .unwrap();
    sjis.start_save(sjis_path.clone(), Box::new(|| {})).unwrap();
    assert_eq!(finish_save(&mut sjis), SaveOutcome::Saved);

    let reopened = open_doc(&sjis_path);
    assert_eq!(reopened.encoding, Encoding::ShiftJis);
    assert_eq!(
        encoding::decode_bytes(&doc_bytes(&reopened), reopened.encoding),
        format!("{original}{typed}")
    );
}

#[test]
fn convert_and_save_utf16_le_round_trips() {
    let dir = TempDir::new();
    let sample = "café 日本語\nline two\n";
    let path = dir.file("convert.txt", sample.as_bytes());
    let mut doc = open_doc(&path);
    assert_eq!(doc.encoding, Encoding::Utf8);

    doc.start_convert(Encoding::Utf16Le, None, Box::new(|| {}))
        .unwrap();
    assert_eq!(finish_save(&mut doc), SaveOutcome::Saved);
    assert_eq!(doc.encoding, Encoding::Utf16Le, "doc codec updated");
    assert!(doc.has_bom, "UTF-16 conversion writes a BOM");

    let on_disk = std::fs::read(&path).unwrap();
    assert_eq!(&on_disk[..2], &[0xFF, 0xFE], "LE BOM on disk");
    let (decoded, had_errors) = encoding_rs::UTF_16LE.decode_without_bom_handling(&on_disk[2..]);
    assert!(!had_errors);
    assert_eq!(decoded, sample);

    // Re-opening the converted file detects the new encoding.
    let reopened = open_doc(&path);
    assert_eq!(reopened.encoding, Encoding::Utf16Le);
    let raw = doc_bytes(&reopened);
    let (decoded, _, had_errors) = reopened.encoding.encoding_rs().decode(&raw);
    assert!(!had_errors);
    assert_eq!(decoded, sample);
}

#[test]
fn convert_and_save_eol_to_crlf() {
    let dir = TempDir::new();
    let path = dir.file("eol.txt", b"alpha\nbeta\ngamma\n");
    let mut doc = open_doc(&path);
    assert_eq!(doc.eol, EolKind::Lf);

    doc.start_convert(Encoding::Utf8, Some(EolKind::Crlf), Box::new(|| {}))
        .unwrap();
    assert_eq!(finish_save(&mut doc), SaveOutcome::Saved);
    assert_eq!(doc.eol, EolKind::Crlf);
    assert_eq!(std::fs::read(&path).unwrap(), b"alpha\r\nbeta\r\ngamma\r\n");

    let reopened = open_doc(&path);
    assert_eq!(reopened.eol, EolKind::Crlf);
}

// ---- Tab model flows (OPEN-01, exercised at the per-document layer) ----

#[test]
fn tab_flow_three_files_independent_state() {
    let dir = TempDir::new();
    let a = dir.file("a.txt", b"alpha\n");
    let b = dir.file("b.txt", b"bravo\n");
    let c = dir.file("c.txt", b"charlie\n");

    // Opening three files creates three independent documents (the app stores
    // one Doc per tab; this is the same model without the egui layer).
    let mut tabs: Vec<Doc> = vec![open_doc(&a), open_doc(&b), open_doc(&c)];
    assert_eq!(tabs.len(), 3);
    assert_eq!(tabs[0].name, "a.txt");
    assert_eq!(tabs[1].name, "b.txt");
    assert_eq!(tabs[2].name, "c.txt");

    // Dirtying one tab leaves the others clean.
    tabs[1]
        .apply_edit(0..0, b">> ", EditOrigin::Text, false)
        .unwrap();
    assert!(!tabs[0].is_dirty());
    assert!(tabs[1].is_dirty());
    assert!(!tabs[2].is_dirty());

    // Saving one tab writes only that tab's file.
    tabs[1].start_save(b.clone(), Box::new(|| {})).unwrap();
    assert_eq!(finish_save(&mut tabs[1]), SaveOutcome::Saved);
    assert!(!tabs[1].is_dirty());
    assert_eq!(std::fs::read(&b).unwrap(), b">> bravo\n");
    assert_eq!(std::fs::read(&a).unwrap(), b"alpha\n");
    assert_eq!(std::fs::read(&c).unwrap(), b"charlie\n");
}

#[test]
fn tab_close_prompt_save_dontsave_cancel_semantics() {
    let dir = TempDir::new();
    let paths = [
        dir.file("one.txt", b"one\n"),
        dir.file("two.txt", b"two\n"),
        dir.file("three.txt", b"three\n"),
    ];
    let mut tabs: Vec<Doc> = paths.iter().map(|p| open_doc(p)).collect();
    assert_eq!(tabs.len(), 3);

    // Save -> write, then the tab closes.
    tabs[0]
        .apply_edit(0..0, b"# ", EditOrigin::Text, false)
        .unwrap();
    tabs[0]
        .start_save(paths[0].clone(), Box::new(|| {}))
        .unwrap();
    assert_eq!(finish_save(&mut tabs[0]), SaveOutcome::Saved);
    tabs.remove(0);
    assert_eq!(tabs.len(), 2);
    assert_eq!(std::fs::read(&paths[0]).unwrap(), b"# one\n");

    // Don't Save -> close without touching the file.
    tabs[0]
        .apply_edit(0..0, b"# ", EditOrigin::Text, false)
        .unwrap();
    assert!(tabs[0].is_dirty());
    tabs.remove(0);
    assert_eq!(tabs.len(), 1);
    assert_eq!(std::fs::read(&paths[1]).unwrap(), b"two\n");

    // Cancel -> keep the tab (and its dirty edit) open.
    tabs[0]
        .apply_edit(0..0, b"# ", EditOrigin::Text, false)
        .unwrap();
    assert_eq!(tabs.len(), 1);
    assert!(tabs[0].is_dirty());
    assert_eq!(std::fs::read(&paths[2]).unwrap(), b"three\n");
}

// ---- File-change safety (SAVE-06/07) ----

#[test]
fn external_change_poll_append_adopt_keeps_edits() {
    let dir = TempDir::new();
    let path = dir.file("live.txt", b"alpha\n");
    let mut doc = open_doc(&path);

    assert_eq!(force_poll(&mut doc), PollResult::Unchanged);
    assert!(doc.external_change.is_none());

    // A local edit at the end of the original range.
    doc.apply_edit(doc.len()..doc.len(), b"EDIT", EditOrigin::Text, false)
        .unwrap();
    assert!(doc.is_dirty());

    // Another program rewrites the file (different length guarantees detection).
    std::fs::write(&path, b"ALPHA\nplus more\n").unwrap();
    assert_eq!(force_poll(&mut doc), PollResult::Changed);
    let detected = doc.external_change.expect("change recorded");
    assert_eq!(detected.len, 16);

    // Keep editing: rebase onto the new file, keeping the add-buffer edit.
    doc.adopt_external(Box::new(|| {})).unwrap();
    assert!(doc.external_change.is_none());
    assert!(!doc.path_gone);
    let bytes = doc_bytes(&doc);
    assert_eq!(bytes.len(), 10, "6 original bytes + 4 edit bytes");
    assert_eq!(
        &bytes[..6],
        b"ALPHA\n",
        "in-range original reads new content"
    );
    assert_eq!(&bytes[6..], b"EDIT", "unsaved edit survives at its offset");
    assert_eq!(force_poll(&mut doc), PollResult::Unchanged);
}

#[test]
fn external_delete_path_gone_and_save_as_evacuates() {
    let dir = TempDir::new();
    let path = dir.file("gone.txt", b"keep me\n");
    let mut doc = open_doc(&path);
    let dest = dir.path().join("evacuated.txt");

    std::fs::remove_file(&path).unwrap();
    assert_eq!(force_poll(&mut doc), PollResult::Gone);
    assert!(doc.path_gone);
    assert_eq!(doc_bytes(&doc), b"keep me\n", "buffer kept in memory");

    // Save As still reaches the open handle and evacuates the content.
    doc.start_save(dest.clone(), Box::new(|| {})).unwrap();
    assert_eq!(finish_save(&mut doc), SaveOutcome::Saved);
    assert_eq!(std::fs::read(&dest).unwrap(), b"keep me\n");
    assert_eq!(doc.path.as_deref(), Some(dest.as_path()));
    assert!(!doc.path_gone, "a successful Save As clears path_gone");
}

#[test]
fn truncate_to_zero_no_crash_and_save_fails_cleanly() {
    let dir = TempDir::new();
    let path = dir.file("trunc.txt", b"hello world\n");
    let mut doc = open_doc(&path);
    let dest = dir.path().join("trunc-copy.txt");

    std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&path)
        .unwrap();

    assert_eq!(force_poll(&mut doc), PollResult::Changed);
    // Adopting the truncated file must not panic; reads past the new EOF surface
    // the existing `Changed` error instead.
    doc.adopt_external(Box::new(|| {})).unwrap();
    let err = read_clamped(&doc.buffer, 0, 12).expect_err("source shorter than the piece");
    assert!(err.is_changed());

    // A Save As attempt fails with a clear message, never a panic.
    doc.start_save(dest, Box::new(|| {})).unwrap();
    match finish_save(&mut doc) {
        SaveOutcome::Failed(message) => assert!(!message.is_empty()),
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[test]
fn save_conflict_save_anyway_merges() {
    let dir = TempDir::new();
    let path = dir.file("conflict.txt", b"base\n");
    let mut doc = open_doc(&path);
    doc.apply_edit(doc.len()..doc.len(), b"mine\n", EditOrigin::Text, false)
        .unwrap();

    // External same-length rewrite, after the timestamp granularity.
    std::thread::sleep(Duration::from_millis(30));
    std::fs::write(&path, b"BASE\n").unwrap();
    assert_eq!(force_poll(&mut doc), PollResult::Changed);

    // "Save anyway": adopt the external change (keeping the user edit), then save.
    doc.adopt_external(Box::new(|| {})).unwrap();
    doc.start_save(path.clone(), Box::new(|| {})).unwrap();
    assert_eq!(finish_save(&mut doc), SaveOutcome::Saved);

    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"BASE\nmine\n",
        "saved result merges the external base with the local edit"
    );
}

#[test]
fn save_conflict_reload_first_discards_local_edits() {
    let dir = TempDir::new();
    let path = dir.file("reload.txt", b"base\n");
    let mut doc = open_doc(&path);
    doc.apply_edit(doc.len()..doc.len(), b"mine\n", EditOrigin::Text, false)
        .unwrap();
    assert!(doc.is_dirty());

    std::thread::sleep(Duration::from_millis(30));
    std::fs::write(&path, b"BASE\n").unwrap();
    assert_eq!(force_poll(&mut doc), PollResult::Changed);
    assert!(doc.external_change.is_some());

    // "Reload first": re-open the file and reset the document in place.
    let opened = open_blocking(&path).unwrap();
    doc.reset_for_reload(opened, 2, Box::new(|| {}));
    assert!(!doc.is_dirty(), "reload discards local edits");
    assert_eq!(doc_bytes(&doc), b"BASE\n");
    assert!(doc.external_change.is_none());
    assert!(!doc.path_gone);
}
