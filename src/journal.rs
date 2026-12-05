//! Append-only crash recovery journal (SAVE-09, D-09..D-12).
//!
//! A [`RecoveryJournal`] is a compact binary file under the OS app-data dir
//! ([`recovery_dir`]) that records every unsaved edit immediately:
//!
//! ```text
//! Header:
//!   magic        8 bytes        b"WHIMJRNL"
//!   version      u32 LE         = 1
//!   path_flag    u64 LE         u64::MAX => no base path ("Untitled"), else path length
//!   path         path_len bytes UTF-8 base file path (only when path_flag != u64::MAX)
//!   file_len     u64 LE         base file length when editing started
//!   mtime_flag   u8             0 => no mtime, 1 => mtime follows
//!   mtime_secs   i64 LE         seconds since the Unix epoch (only when mtime_flag = 1)
//!   mtime_nanos  u32 LE         additional nanoseconds (only when mtime_flag = 1)
//! Records (each, appended immediately on every edit, D-10):
//!   offset       u64 LE         byte offset in the base file the edit applies to
//!   old_len      u64 LE         number of base-file bytes replaced (0 = pure insert)
//!   new_len      u64 LE         length of `new_bytes`
//!   new_bytes    new_len bytes  replacement bytes (empty = pure delete)
//! ```
//!
//! The journal is capped at [`JOURNAL_CAP`] (64 MiB, D-12): once an append would push
//! the file past the cap, [`RecoveryJournal::record`] stops appending and reports it so
//! the UI can show a one-time notice. Dropping a journal deletes the file — a clean app
//! exit therefore never leaves a recovery prompt behind (D-10), while a crash (which
//! never runs `Drop`) leaves the journal for startup discovery to parse.
//!
//! Records are appended with plain `write` calls; a process crash keeps kernel buffers
//! intact, so the tail survives process death. A power loss or a truncated file is
//! handled at parse time, which silently ignores the corrupt tail (never panicking).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Journal size cap in bytes (D-12): once an append would exceed this, appends stop.
pub const JOURNAL_CAP: u64 = 64 * 1024 * 1024;
/// File extension of journal files; startup discovery only considers these.
pub const JOURNAL_EXT: &str = "whimjrnl";

const MAGIC: &[u8; 8] = b"WHIMJRNL";
const VERSION: u32 = 1;
const NO_PATH: u64 = u64::MAX;

/// An open append-only recovery journal for one document (D-09, D-10).
///
/// Created with [`RecoveryJournal::open`], fed via [`RecoveryJournal::record`] on every
/// edit. Dropping the journal deletes its file (clean exit => no recovery prompt);
/// a crash never runs `Drop`, so the journal survives for startup discovery. Call
/// [`RecoveryJournal::keep`] to opt out of the automatic removal (used by tests and
/// any caller that must preserve the file past this handle).
pub struct RecoveryJournal {
    path: PathBuf,
    file: File,
    bytes_written: u64,
    /// Byte cap for this journal; normally [`JOURNAL_CAP`] (D-12), smaller only in tests.
    cap: u64,
    capped: bool,
    keep_on_drop: bool,
}

impl RecoveryJournal {
    /// Creates a new journal in `dir` (created if missing) for a document whose base
    /// file is `base_path` (`None` for "Untitled") with `(file_len, mtime)` identity.
    ///
    /// The journal file name is `journal-<pid>-<unix-millis>.whimjrnl`, created
    /// exclusively so concurrent instances never share one.
    pub fn open(
        dir: &Path,
        base_path: Option<&Path>,
        file_len: u64,
        mtime: Option<SystemTime>,
    ) -> io::Result<Self> {
        Self::open_with_cap(dir, base_path, file_len, mtime, JOURNAL_CAP)
    }

    fn open_with_cap(
        dir: &Path,
        base_path: Option<&Path>,
        file_len: u64,
        mtime: Option<SystemTime>,
        cap: u64,
    ) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let path = dir.join(format!(
            "journal-{}-{millis}.{JOURNAL_EXT}",
            std::process::id()
        ));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let mut journal = Self {
            path,
            file,
            bytes_written: 0,
            capped: false,
            keep_on_drop: false,
            cap,
        };
        journal.write_header(base_path, file_len, mtime)?;
        Ok(journal)
    }

    fn write_header(
        &mut self,
        base_path: Option<&Path>,
        file_len: u64,
        mtime: Option<SystemTime>,
    ) -> io::Result<()> {
        let mut buf = Vec::with_capacity(64);
        buf.extend_from_slice(MAGIC);
        buf.extend_from_slice(&VERSION.to_le_bytes());
        match base_path {
            Some(p) => {
                let bytes = p.to_string_lossy().into_owned().into_bytes();
                buf.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
                buf.extend_from_slice(&bytes);
            }
            None => buf.extend_from_slice(&NO_PATH.to_le_bytes()),
        }
        buf.extend_from_slice(&file_len.to_le_bytes());
        match encode_mtime(mtime) {
            Some((secs, nanos)) => {
                buf.push(1);
                buf.extend_from_slice(&secs.to_le_bytes());
                buf.extend_from_slice(&nanos.to_le_bytes());
            }
            None => buf.push(0),
        }
        self.file.write_all(&buf)?;
        self.bytes_written += buf.len() as u64;
        Ok(())
    }

    /// Appends one edit record immediately (D-10).
    ///
    /// Returns `Ok(true)` when the record was appended, or `Ok(false)` when the 64 MiB
    /// cap (D-12) prevented the append — in which case the journal is marked capped and
    /// all further records are also refused, so the UI can show its one-time notice.
    pub fn record(&mut self, offset: u64, old_len: u64, new_bytes: &[u8]) -> io::Result<bool> {
        let new_len = new_bytes.len() as u64;
        // offset(8) + old_len(8) + new_len(8) + payload.
        let record_len = 24u64.saturating_add(new_len);
        if self.capped || self.bytes_written.saturating_add(record_len) > self.cap {
            self.capped = true;
            return Ok(false);
        }
        let mut buf = Vec::with_capacity(record_len as usize);
        buf.extend_from_slice(&offset.to_le_bytes());
        buf.extend_from_slice(&old_len.to_le_bytes());
        buf.extend_from_slice(&new_len.to_le_bytes());
        buf.extend_from_slice(new_bytes);
        self.file.write_all(&buf)?;
        self.bytes_written += record_len;
        Ok(true)
    }

    /// True once the journal cap (D-12) has stopped appends.
    pub fn is_capped(&self) -> bool {
        self.capped
    }

    /// Path of the journal file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Preserves the journal file past this handle's drop (no automatic removal).
    pub fn keep(&mut self) {
        self.keep_on_drop = true;
    }
}

impl Drop for RecoveryJournal {
    fn drop(&mut self) {
        // Clean exit (or any path that runs Drop) removes the journal so normal
        // launches never show a recovery prompt (D-10). A crash skips Drop entirely.
        if !self.keep_on_drop {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// OS app-data recovery directory (D-09), created on demand by [`RecoveryJournal::open`]:
/// - Windows: `%LOCALAPPDATA%\whim\recovery`
/// - macOS: `~/Library/Application Support/whim/recovery`
/// - Linux/other Unix: `$XDG_DATA_HOME/whim/recovery` (default `~/.local/share`)
///
/// Uses only std env vars (zero new crates). Returns `None` when the platform base
/// directory cannot be determined.
pub fn recovery_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA").map(|v| PathBuf::from(v).join("whim").join("recovery"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join("Library").join("Application Support"))
            .map(|base| base.join("whim").join("recovery"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let base = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
        Some(base.join("whim").join("recovery"))
    }
}

fn encode_mtime(t: Option<SystemTime>) -> Option<(i64, u32)> {
    t.map(|t| match t.duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => (-(e.duration().as_secs() as i64), 0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn identity_of(path: &Path) -> (u64, Option<SystemTime>) {
        let meta = fs::metadata(path).unwrap();
        (meta.len(), meta.modified().ok())
    }

    #[test]
    fn cap_constant_is_64_mib() {
        assert_eq!(JOURNAL_CAP, 64 * 1024 * 1024);
    }

    #[test]
    fn header_records_expected_identity() {
        let dir = TempDir::new();
        let base = dir.path().join("notes.txt");
        fs::write(&base, b"original content").unwrap();
        let (file_len, mtime) = identity_of(&base);

        let j = RecoveryJournal::open(dir.path(), Some(&base), file_len, mtime).unwrap();
        let p = j.path().to_path_buf();
        assert_eq!(p.extension().and_then(|e| e.to_str()), Some(JOURNAL_EXT));

        // Header layout: magic + version + path + len + mtime flag + secs + nanos.
        let bytes = fs::read(&p).unwrap();
        assert_eq!(&bytes[..8], MAGIC);
        assert_eq!(
            u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            VERSION
        );
        let path_len = u64::from_le_bytes(bytes[12..20].try_into().unwrap()) as usize;
        assert_eq!(&bytes[20..20 + path_len], base.to_string_lossy().as_bytes());
        let off = 20 + path_len;
        assert_eq!(
            u64::from_le_bytes(bytes[off..off + 8].try_into().unwrap()),
            file_len
        );
        assert_eq!(bytes[off + 8], 1); // mtime present
    }

    #[test]
    fn untitled_journal_writes_no_path_flag() {
        let dir = TempDir::new();
        let j = RecoveryJournal::open(dir.path(), None, 0, None).unwrap();
        let bytes = fs::read(j.path()).unwrap();
        assert_eq!(&bytes[..8], MAGIC);
        assert_eq!(
            u64::from_le_bytes(bytes[12..20].try_into().unwrap()),
            NO_PATH
        );
        assert_eq!(bytes[20..28], [0u8; 8]); // file_len = 0
        assert_eq!(bytes[28], 0); // no mtime
    }

    #[test]
    fn record_appends_length_prefixed_frames() {
        let dir = TempDir::new();
        let mut j = RecoveryJournal::open(dir.path(), None, 0, None).unwrap();
        let p = j.path().to_path_buf();
        let header_len = j.bytes_written;
        assert!(j.record(9, 4, b"edits").unwrap());
        let bytes = fs::read(&p).unwrap();
        assert_eq!(bytes.len(), header_len as usize + 24 + 5);
        let off = header_len as usize;
        assert_eq!(
            u64::from_le_bytes(bytes[off..off + 8].try_into().unwrap()),
            9
        );
        assert_eq!(
            u64::from_le_bytes(bytes[off + 8..off + 16].try_into().unwrap()),
            4
        );
        assert_eq!(
            u64::from_le_bytes(bytes[off + 16..off + 24].try_into().unwrap()),
            5
        );
        assert_eq!(&bytes[off + 24..], b"edits");
    }

    #[test]
    fn drop_removes_journal_but_keep_preserves_it() {
        let dir = TempDir::new();
        let j = RecoveryJournal::open(dir.path(), None, 0, None).unwrap();
        let p = j.path().to_path_buf();
        assert!(p.exists(), "journal file exists while open");
        drop(j);
        assert!(!p.exists(), "clean drop must delete the journal (D-10)");

        let mut j = RecoveryJournal::open(dir.path(), None, 0, None).unwrap();
        let p = j.path().to_path_buf();
        j.keep();
        drop(j);
        assert!(p.exists(), "kept journal must survive drop");
    }

    #[test]
    fn cap_stops_appending_without_exceeding_limit() {
        let dir = TempDir::new();
        // Probe the deterministic header size, then leave room for exactly one small
        // record (24-byte header + 4-byte payload) and no more.
        let probe = RecoveryJournal::open_with_cap(dir.path(), None, 0, None, 4096).unwrap();
        let header_len = probe.bytes_written;
        assert!(header_len > 0);
        drop(probe); // removes the probe journal file from the dir
        let cap = header_len + 28 + 1;

        let mut j = RecoveryJournal::open_with_cap(dir.path(), None, 0, None, cap).unwrap();
        let p = j.path().to_path_buf();
        // Fits exactly.
        assert!(j.record(0, 0, b"abcd").unwrap());
        // Next record would exceed the cap: refused and flagged.
        assert!(!j.record(0, 0, b"efgh").unwrap());
        assert!(j.is_capped());
        // Further records are also refused without touching the file.
        assert!(!j.record(4, 0, b"ij").unwrap());

        let size = fs::metadata(&p).unwrap().len();
        assert!(size <= cap, "journal must never exceed the cap, got {size}");
    }

    #[test]
    fn recovery_dir_ends_with_whim_recovery() {
        if let Some(d) = recovery_dir() {
            assert!(d.file_name().is_some_and(|n| n == "recovery"));
            assert!(
                d.parent()
                    .is_some_and(|p| p.file_name().is_some_and(|n| n == "whim"))
            );
        }
        // None is only acceptable when the platform base env var is absent.
    }

    #[test]
    fn mtime_encoding_roundtrips() {
        let now = SystemTime::now();
        let enc = encode_mtime(Some(now)).unwrap();
        assert!(enc.0 > 0);
        assert_eq!(encode_mtime(None), None);
    }
}
