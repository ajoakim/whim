//! Open pipeline: non-blocking classification, worker-thread open, bounded first-block
//! sample, and binary / UTF-16 / EOL heuristics (D-10, D-19, HEX-05, CORE-01).

use crate::encoding::{self, Encoding, EncodingSource};
use crate::filesource::FileSource;
use crate::source::{EolKind, read_clamped};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

pub const HEAD_BYTES: usize = 65_536;
pub const SNIFF_BYTES: usize = 8_192;

/// Options for the open pipeline. The configured default is a fallback only:
/// BOM, strict UTF-8 and chardetng signal always win.
#[derive(Clone, Copy, Debug, Default)]
pub struct OpenOptions {
    pub default_encoding: Option<Encoding>,
}

#[derive(Debug)]
pub enum OpenError {
    NotRegular { name: String },
    Io { name: String, reason: String },
}

impl OpenError {
    pub fn message(&self) -> String {
        match self {
            Self::NotRegular { name } => {
                format!("Couldn't open {name}: it is not a regular file (folder, pipe or device).")
            }
            Self::Io { name, reason } => format!(
                "Couldn't open {name}: {reason}. Check that the file exists and you have permission to read it."
            ),
        }
    }

    pub fn short_message(&self) -> String {
        match self {
            Self::NotRegular { name } => format!("Can't open {name}: not a regular file"),
            Self::Io { .. } => self.message(),
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::NotRegular { name } | Self::Io { name, .. } => name,
        }
    }
}

pub fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

pub struct Opened {
    pub source: FileSource,
    pub path: PathBuf,
    pub name: String,
    pub len: u64,
    pub head: Vec<u8>,
    pub binary: bool,
    /// Detected codec of the file's bytes (ENC-01).
    pub encoding: Encoding,
    /// How confident the detection is.
    pub encoding_source: EncodingSource,
    /// The file starts with a byte-order mark.
    pub has_bom: bool,
    pub eol: EolKind,
}

/// Checks `path` via `metadata()` (follows symlinks; does not block on FIFOs) and rejects
/// non-regular files (directories, pipes, devices).
pub fn classify(path: &Path) -> Result<u64, OpenError> {
    let name = display_name(path);
    let meta = std::fs::metadata(path).map_err(|e| OpenError::Io {
        name: name.clone(),
        reason: e.to_string(),
    })?;
    if !meta.file_type().is_file() {
        return Err(OpenError::NotRegular { name });
    }
    Ok(meta.len())
}

/// Classifies, opens a [`FileSource`], reads at most [`HEAD_BYTES`], and computes the initial
/// heuristics. Run on a worker thread via [`spawn_open`] so the UI thread never blocks (D-19).
pub fn open_blocking(path: &Path) -> Result<Opened, OpenError> {
    open_blocking_with(path, OpenOptions::default())
}

/// Config-aware form of [`open_blocking`]. Reads at most three bounded samples
/// (head, middle, tail) when the head is ASCII-only or has no detection signal,
/// so a legacy body beyond the first 64 KiB can still be recognised without
/// ever reading the whole file.
pub fn open_blocking_with(path: &Path, options: OpenOptions) -> Result<Opened, OpenError> {
    let name = display_name(path);
    let _ = classify(path)?;
    let source = FileSource::open(path).map_err(|e| OpenError::Io {
        name: name.clone(),
        reason: e.to_string(),
    })?;
    let len = source.identity().len;
    let head = read_clamped(&source, 0, HEAD_BYTES).map_err(|e| OpenError::Io {
        name: name.clone(),
        reason: e.to_string(),
    })?;
    let (mut encoding, mut encoding_source, has_bom) =
        encoding::detect_with_default(&head, options.default_encoding);
    // A UTF-16 head is full of NUL bytes but is text, not a binary file.
    let binary = looks_binary(&head) && !encoding.is_utf16();
    let needs_body_sample = len > head.len() as u64
        && (encoding_source == EncodingSource::Default
            || (encoding_source == EncodingSource::Utf8Validated && head.is_ascii()));
    if needs_body_sample {
        let middle_at = len / 2;
        let tail_at = len.saturating_sub(HEAD_BYTES as u64);
        let mut samples = vec![head.clone()];
        if middle_at >= head.len() as u64
            && let Ok(sample) = read_clamped(&source, middle_at, HEAD_BYTES)
        {
            samples.push(sample);
        }
        if tail_at > 0
            && tail_at != middle_at
            && let Ok(sample) = read_clamped(&source, tail_at, HEAD_BYTES)
        {
            samples.push(sample);
        }
        let refs: Vec<&[u8]> = samples.iter().map(Vec::as_slice).collect();
        if let Some(found) =
            encoding::guess_from_samples(&refs, encoding_source == EncodingSource::Utf8Validated)
            && (encoding_source != EncodingSource::Utf8Validated || found != Encoding::Utf8)
        {
            encoding = found;
            encoding_source = EncodingSource::Detected;
        }
    }
    // EOL detection is byte-level and encoding-independent for 8-bit codecs;
    // UTF-16 needs code-unit alignment (ENC-03, ENC-04).
    let eol = if encoding.is_utf16() {
        eol_of_utf16(&head, encoding == Encoding::Utf16Le)
    } else {
        eol_of_sample(&head)
    };
    Ok(Opened {
        source,
        path: path.to_path_buf(),
        name,
        len,
        head,
        binary,
        encoding,
        encoding_source,
        has_bom,
        eol,
    })
}

/// D-10 binary heuristic over the first [`SNIFF_BYTES`] bytes: any NUL byte or >30% control
/// bytes (excluding `\t`, `\n`, `\r`, `0x0C`, `0x1B`; including `0x7F`).
pub fn looks_binary(sample: &[u8]) -> bool {
    let n = sample.len().min(SNIFF_BYTES);
    if n == 0 {
        return false;
    }
    let slice = &sample[..n];
    if memchr::memchr(0, slice).is_some() {
        return true;
    }
    let mut ctrl = 0usize;
    for &b in slice {
        let is_ctrl = (b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x0C | 0x1B)) || b == 0x7F;
        if is_ctrl {
            ctrl += 1;
        }
    }
    ctrl * 100 > 30 * n
}

/// Classifies the line endings in `sample` at byte level (ENC-03), counting
/// `\n` (LF or CRLF) and lone `\r` (classic Mac CR) terminators.
pub fn eol_of_sample(sample: &[u8]) -> EolKind {
    let mut lf = 0usize;
    let mut crlf = 0usize;
    for pos in memchr::memchr_iter(b'\n', sample) {
        lf += 1;
        if pos > 0 && sample[pos - 1] == b'\r' {
            crlf += 1;
        }
    }
    let mut lone_cr = 0usize;
    for pos in memchr::memchr_iter(b'\r', sample) {
        if sample.get(pos + 1) != Some(&b'\n') {
            lone_cr += 1;
        }
    }
    classify_eol(lf, crlf, lone_cr)
}

/// Code-unit-aligned EOL classification for UTF-16 `head` (ENC-04): scans
/// 2-byte code units (skipping a leading BOM); unit `0x000A` is LF and
/// `0x000D` is CR. Bytes that merely look like `0x0A`/`0x0D` inside another
/// code unit (e.g. U+4E0A in LE is `0A 4E`) are never counted.
pub fn eol_of_utf16(head: &[u8], le: bool) -> EolKind {
    let start = if matches!(head, [0xFF, 0xFE, ..] | [0xFE, 0xFF, ..]) {
        2
    } else {
        0
    };
    let mut lf = 0usize;
    let mut crlf = 0usize;
    let mut lone_cr = 0usize;
    let mut pending_cr = false;
    let mut i = start;
    while i + 1 < head.len() {
        let unit = if le {
            u16::from_le_bytes([head[i], head[i + 1]])
        } else {
            u16::from_be_bytes([head[i], head[i + 1]])
        };
        match unit {
            0x000A => {
                lf += 1;
                if pending_cr {
                    crlf += 1;
                }
                pending_cr = false;
            }
            0x000D => {
                if pending_cr {
                    // CR CR: two lone CR terminators.
                    lone_cr += 1;
                }
                pending_cr = true;
            }
            _ => {
                if pending_cr {
                    lone_cr += 1;
                }
                pending_cr = false;
            }
        }
        i += 2;
    }
    if pending_cr {
        lone_cr += 1;
    }
    classify_eol(lf, crlf, lone_cr)
}

/// Shared classification: no terminators -> Unknown; all LF -> Lf; all CRLF
/// -> Crlf; all lone CR -> Cr; anything else -> Mixed.
fn classify_eol(lf: usize, crlf: usize, lone_cr: usize) -> EolKind {
    if lf == 0 && lone_cr == 0 {
        EolKind::Unknown
    } else if lf == 0 {
        EolKind::Cr
    } else if crlf == lf && lone_cr == 0 {
        EolKind::Crlf
    } else if crlf == 0 && lone_cr == 0 {
        EolKind::Lf
    } else {
        EolKind::Mixed
    }
}

pub type OpenResult = (u64, PathBuf, Result<Opened, OpenError>);

/// Opens `path` on a background thread and calls `notify()` after delivering the result.
pub fn spawn_open(
    generation: u64,
    path: PathBuf,
    notify: Box<dyn Fn() + Send>,
) -> mpsc::Receiver<OpenResult> {
    spawn_open_with(generation, path, OpenOptions::default(), notify)
}

/// Config-aware form of [`spawn_open`].
pub fn spawn_open_with(
    generation: u64,
    path: PathBuf,
    options: OpenOptions,
    notify: Box<dyn Fn() + Send>,
) -> mpsc::Receiver<OpenResult> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let res = open_blocking_with(&path, options);
        if tx.send((generation, path, res)).is_ok() {
            notify();
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[test]
    fn binary_table() {
        assert!(!looks_binary(b""));
        assert!(!looks_binary(b"hello\n\t\r\x0C\x1Bworld"));
        assert!(looks_binary(b"abc\x00def"));

        let mut thirty_one = vec![b'a'; 100];
        for b in &mut thirty_one[..31] {
            *b = 0x01;
        }
        assert!(looks_binary(&thirty_one));

        let mut twenty_nine = vec![b'a'; 100];
        for b in &mut twenty_nine[..29] {
            *b = 0x01;
        }
        assert!(!looks_binary(&twenty_nine));

        let del_heavy = vec![0x7F; 40];
        assert!(looks_binary(&del_heavy));

        // NUL past SNIFF_BYTES is ignored.
        let mut late_nul = vec![b'a'; 9_001];
        late_nul[9_000] = 0;
        assert!(!looks_binary(&late_nul));
    }

    #[test]
    fn bomless_utf16_file_is_text_not_binary() {
        let dir = TempDir::new();
        let bytes: Vec<u8> = "name,city\r\ncaf\u{e9},M\u{fc}nchen\r\n"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        let path = dir.file("bomless.csv", &bytes);
        let opened = open_blocking(&path).unwrap();
        assert_eq!(opened.encoding, Encoding::Utf16Le);
        assert_eq!(opened.encoding_source, EncodingSource::Detected);
        assert!(!opened.has_bom);
        assert_eq!(opened.eol, EolKind::Crlf);
        assert!(!opened.binary, "UTF-16 has NUL bytes but is text");
    }

    #[test]
    fn eol_sample() {
        assert_eq!(eol_of_sample(b"a\nb\n"), EolKind::Lf);
        assert_eq!(eol_of_sample(b"a\r\nb\r\n"), EolKind::Crlf);
        assert_eq!(eol_of_sample(b"a\r\nb\n"), EolKind::Mixed);
        assert_eq!(eol_of_sample(b"abc"), EolKind::Unknown);
        // Lone CR terminators (ENC-03).
        assert_eq!(eol_of_sample(b"a\rb\rc"), EolKind::Cr);
        assert_eq!(eol_of_sample(b"a\r\nb\rc"), EolKind::Mixed);
        assert_eq!(eol_of_sample(b"a\r\nb\n"), EolKind::Mixed);
        // A trailing CR with nothing after it is still a terminator.
        assert_eq!(eol_of_sample(b"abc\r"), EolKind::Cr);
        // CR CR is two lone terminators.
        assert_eq!(eol_of_sample(b"a\r\rb"), EolKind::Cr);
    }

    #[test]
    fn eol_utf16_aligned() {
        let le = |s: &str| -> Vec<u8> {
            let mut v = Vec::new();
            for u in s.encode_utf16() {
                v.extend_from_slice(&u.to_le_bytes());
            }
            v
        };
        let be = |s: &str| -> Vec<u8> {
            let mut v = Vec::new();
            for u in s.encode_utf16() {
                v.extend_from_slice(&u.to_be_bytes());
            }
            v
        };
        assert_eq!(eol_of_utf16(&le("a\nb\n"), true), EolKind::Lf);
        assert_eq!(eol_of_utf16(&le("a\r\nb\r\n"), true), EolKind::Crlf);
        assert_eq!(eol_of_utf16(&le("a\rb\r"), true), EolKind::Cr);
        assert_eq!(eol_of_utf16(&le("a\r\nb\nc"), true), EolKind::Mixed);
        assert_eq!(eol_of_utf16(&be("a\nb\n"), false), EolKind::Lf);
        assert_eq!(eol_of_utf16(&be("a\r\nb\r\n"), false), EolKind::Crlf);
        assert_eq!(eol_of_utf16(&be("a\rb\rc"), false), EolKind::Cr);
        assert_eq!(eol_of_utf16(&be("abc"), false), EolKind::Unknown);
        // A leading BOM is skipped, not treated as text.
        let mut bom_le = vec![0xFF, 0xFE];
        bom_le.extend_from_slice(&le("a\nb"));
        assert_eq!(eol_of_utf16(&bom_le, true), EolKind::Lf);
        let mut bom_be = vec![0xFE, 0xFF];
        bom_be.extend_from_slice(&be("a\nb"));
        assert_eq!(eol_of_utf16(&bom_be, false), EolKind::Lf);
    }

    #[test]
    fn eol_utf16_false_newline_not_counted() {
        let le_bytes =
            |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect() };
        // U+4E0A in UTF-16LE is the bytes `0A 4E`: a byte-level scan would
        // see a newline, but at code-unit alignment it is just a CJK char.
        let data = le_bytes("a\u{4E0A}b\n");
        assert_eq!(&data[2..6], &[0x0A, 0x4E, 0x62, 0x00]);
        // Exactly one real newline (the trailing \n), not two.
        assert_eq!(eol_of_utf16(&data, true), EolKind::Lf);
        assert_eq!(memchr::memchr_iter(b'\n', &data).count(), 2);

        // Same in BE: U+4E0A is `4E 0A`.
        let be: Vec<u8> = "a\u{4E0A}b\n"
            .encode_utf16()
            .flat_map(|u| u.to_be_bytes())
            .collect();
        assert_eq!(eol_of_utf16(&be, false), EolKind::Lf);
    }

    #[test]
    fn dir_rejected() {
        let dir = TempDir::new();
        let err = classify(dir.path()).unwrap_err();
        assert!(matches!(err, OpenError::NotRegular { .. }));
        let name = display_name(dir.path());
        assert_eq!(
            err.message(),
            format!("Couldn't open {name}: it is not a regular file (folder, pipe or device).")
        );
        assert_eq!(
            err.short_message(),
            format!("Can't open {name}: not a regular file")
        );
    }

    #[cfg(unix)]
    #[test]
    fn fifo_rejected() {
        let dir = TempDir::new();
        let fifo = dir.path().join("pipe");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo");
        assert!(status.success());

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(classify(&fifo));
        });
        let err = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("classify must not block on FIFO")
            .unwrap_err();
        assert!(matches!(err, OpenError::NotRegular { .. }));
    }

    #[cfg(windows)]
    #[test]
    fn windows_reserved_name_rejected() {
        assert!(classify(Path::new("NUL")).is_err());
    }

    #[test]
    fn missing_file() {
        let err = open_blocking(Path::new("definitely/missing/nope.txt"))
            .err()
            .unwrap();
        let msg = err.message();
        assert!(msg.starts_with("Couldn't open nope.txt: "), "got: {msg}");
        assert!(
            msg.ends_with("Check that the file exists and you have permission to read it."),
            "got: {msg}"
        );
    }

    #[test]
    fn head_is_bounded() {
        let dir = TempDir::new();
        let big = dir.file("big.txt", &vec![b'a'; 1024 * 1024]);
        let o = open_blocking(&big).unwrap();
        assert_eq!(o.head.len(), HEAD_BYTES);
        assert_eq!(o.len, 1024 * 1024);

        let small = dir.file("small.txt", b"0123456789");
        let o = open_blocking(&small).unwrap();
        assert_eq!(o.head.len(), 10);

        let empty = dir.file("empty.txt", b"");
        let o = open_blocking(&empty).unwrap();
        assert!(o.head.is_empty());
        assert!(!o.binary);
        assert_eq!(o.eol, EolKind::Unknown);
    }

    #[test]
    fn configured_default_applies_only_without_signal() {
        let dir = TempDir::new();
        let empty = dir.file("empty.txt", b"");
        let o = open_blocking_with(
            &empty,
            OpenOptions {
                default_encoding: Some(Encoding::Utf16Le),
            },
        )
        .unwrap();
        assert_eq!(o.encoding, Encoding::Utf16Le);
        assert_eq!(o.encoding_source, EncodingSource::Default);

        let sjis_text = "\u{65e5}\u{672c}\u{8a9e}\u{30c6}\u{30b9}\u{30c8}".repeat(40);
        let sjis_bytes = Encoding::ShiftJis.encoding_rs().encode(&sjis_text).0;
        let sjis = dir.file("sjis.txt", &sjis_bytes);
        let o = open_blocking_with(
            &sjis,
            OpenOptions {
                default_encoding: Some(Encoding::Utf16Le),
            },
        )
        .unwrap();
        assert_eq!(o.encoding, Encoding::ShiftJis, "detected legacy codec wins");
        assert_eq!(o.encoding_source, EncodingSource::Detected);
    }

    #[test]
    fn ascii_header_with_legacy_body_is_sampled() {
        let dir = TempDir::new();
        let mut bytes = vec![b'a'; 120 * 1024];
        bytes.push(b'\n');
        let body = "\u{65e5}\u{672c}\u{8a9e}\u{30c6}\u{30b9}\u{30c8}".repeat(2_000);
        bytes.extend_from_slice(&Encoding::ShiftJis.encoding_rs().encode(&body).0);
        let path = dir.file("ascii-head-sjis-body.txt", &bytes);
        assert!(path.metadata().unwrap().len() > HEAD_BYTES as u64);

        let o = open_blocking(&path).unwrap();
        assert_eq!(
            o.encoding,
            Encoding::ShiftJis,
            "the legacy body beyond the first 64 KiB is recognized"
        );
        assert_eq!(o.encoding_source, EncodingSource::Detected);
    }

    #[test]
    fn spawn_open_delivers() {
        let dir = TempDir::new();
        let path = dir.file("hi.txt", b"hello\n");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits2 = Arc::clone(&hits);
        let rx = spawn_open(
            7,
            path.clone(),
            Box::new(move || {
                hits2.fetch_add(1, Ordering::Relaxed);
            }),
        );
        let (got_gen, got_path, res) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(got_gen, 7);
        assert_eq!(got_path, path);
        let opened = res.unwrap();
        assert_eq!(opened.len, 6);
        assert_eq!(opened.eol, EolKind::Lf);
        // Wait briefly for notify() which runs right after send().
        for _ in 0..50 {
            if hits.load(Ordering::Relaxed) == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(hits.load(Ordering::Relaxed), 1);
    }
}
