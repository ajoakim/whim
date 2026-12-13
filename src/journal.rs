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
//! never runs `Drop`) leaves the journal for [`scan_journals`] to discover at startup.
//!
//! Records are appended with plain `write` calls; a process crash keeps kernel buffers
//! intact, so the tail survives process death. A power loss or a truncated file is
//! handled by [`scan_journals`], which parses records until the first incomplete one and
//! silently ignores the corrupt tail (never panicking).

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Journal size cap in bytes (D-12): once an append would exceed this, appends stop.
pub const JOURNAL_CAP: u64 = 64 * 1024 * 1024;
/// File extension of journal files; [`scan_journals`] only considers these.
pub const JOURNAL_EXT: &str = "whimjrnl";

const MAGIC: &[u8; 8] = b"WHIMJRNL";
const VERSION: u32 = 1;
const NO_PATH: u64 = u64::MAX;

/// One recorded edit: "replace `old_len` bytes at `offset` with `new_bytes`".
///
/// `old_len == 0` is a pure insert; an empty `new_bytes` is a pure delete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalRecord {
    pub offset: u64,
    pub old_len: u64,
    pub new_bytes: Vec<u8>,
}

/// Why a journal cannot be replayed safely over a document of a given length.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JournalReplayError {
    /// `offset + old_len` overflowed `u64`.
    Overflow { record: usize },
    /// A record addresses bytes past the document as it exists after earlier records.
    OutOfRange {
        record: usize,
        offset: u64,
        old_len: u64,
        base_len: u64,
    },
    /// A hostile journal with an unreasonable number of records was refused.
    TooManyRecords { count: usize },
    /// A validated record still failed while being applied (for example a read error).
    Apply { record: usize, message: String },
}

impl fmt::Display for JournalReplayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Overflow { record } => {
                write!(f, "journal record {record} has an overflowing byte range")
            }
            Self::OutOfRange {
                record,
                offset,
                old_len,
                base_len,
            } => write!(
                f,
                "journal record {record} addresses {offset}..{} but the document is {base_len} bytes",
                offset.saturating_add(*old_len)
            ),
            Self::TooManyRecords { count } => {
                write!(
                    f,
                    "journal has {count} records; refusing to replay an unbounded journal"
                )
            }
            Self::Apply { record, message } => {
                write!(f, "journal record {record} could not be applied: {message}")
            }
        }
    }
}

impl std::error::Error for JournalReplayError {}

/// Maximum records accepted from one journal during recovery. The writer caps the
/// journal at [`JOURNAL_CAP`], so this is a second, cheap hostile-input bound.
pub const MAX_REPLAY_RECORDS: usize = 1_000_000;

/// Validates every record against the document length it will meet when applied.
///
/// Records are applied in file order, so the simulated length shrinks/grows after each
/// one. Replace All deliberately journals its spans high-to-low (non-monotonic offsets),
/// so ordering is not rejected; the invariant that matters is that no range is clamped
/// at EOF. Validation happens before the first edit, so a bad journal changes nothing.
pub fn validate_journal(
    records: &[JournalRecord],
    base_len: u64,
) -> Result<(), JournalReplayError> {
    if records.len() > MAX_REPLAY_RECORDS {
        return Err(JournalReplayError::TooManyRecords {
            count: records.len(),
        });
    }
    let mut len = base_len;
    for (record, r) in records.iter().enumerate() {
        let end = r
            .offset
            .checked_add(r.old_len)
            .ok_or(JournalReplayError::Overflow { record })?;
        if end > len {
            return Err(JournalReplayError::OutOfRange {
                record,
                offset: r.offset,
                old_len: r.old_len,
                base_len: len,
            });
        }
        let new_len = u64::try_from(r.new_bytes.len())
            .map_err(|_| JournalReplayError::Overflow { record })?;
        len = len
            .checked_sub(r.old_len)
            .and_then(|remaining| remaining.checked_add(new_len))
            .ok_or(JournalReplayError::Overflow { record })?;
    }
    Ok(())
}

/// A leftover journal parsed at startup (D-11): the file identity of the base document
/// plus every fully-written edit record found before any truncation or corruption.
#[derive(Clone, Debug)]
pub struct RecoveredSession {
    /// Path of the journal file this session was parsed from.
    pub journal_path: PathBuf,
    /// Base file the edits apply to; `None` for an "Untitled" document.
    pub base_path: Option<PathBuf>,
    /// Base file length when editing started (identity check at recovery time).
    pub file_len: u64,
    /// Base file mtime when editing started (identity check at recovery time).
    pub mtime: Option<SystemTime>,
    /// Edit records, in journal order. A truncated/corrupt tail is dropped, so these
    /// are always exactly the records that were fully written.
    pub records: Vec<JournalRecord>,
}

impl RecoveredSession {
    /// True when at least one edit was recorded (worth offering in the recovery banner).
    pub fn has_edits(&self) -> bool {
        !self.records.is_empty()
    }
}

/// An open append-only recovery journal for one document (D-09, D-10).
///
/// Created with [`RecoveryJournal::open`], fed via [`RecoveryJournal::record`] on every
/// edit. Dropping the journal deletes its file (clean exit => no recovery prompt);
/// a crash never runs `Drop`, so the journal survives for [`scan_journals`]. Call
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
        // Two documents opened by one process in the same millisecond would
        // otherwise collide on the name and lose the second journal.
        let mut opened = None;
        for attempt in 0..100u32 {
            let name = if attempt == 0 {
                format!("journal-{}-{millis}.{JOURNAL_EXT}", std::process::id())
            } else {
                format!(
                    "journal-{}-{millis}-{attempt}.{JOURNAL_EXT}",
                    std::process::id()
                )
            };
            let candidate = dir.join(name);
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(file) => {
                    opened = Some((candidate, file));
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        let (path, file) = opened.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                "could not allocate a journal file name",
            )
        })?;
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

/// Parses the owning process id out of a journal file name
/// (`journal-<pid>-<millis>.whimjrnl`); `None` for any other name.
pub fn journal_owner_pid(journal: &Path) -> Option<u32> {
    let mut parts = journal.file_stem()?.to_str()?.split('-');
    if parts.next()? != "journal" {
        return None;
    }
    let pid = parts.next()?.parse().ok()?;
    // Strict three-part form: never attribute a pid to an unrelated file name.
    parts.next()?;
    Some(pid)
}

/// True when a process with `pid` is currently running. Conservative: when the
/// platform check is inconclusive, the pid is treated as alive, so a running
/// instance's live journal is never offered for recovery or discard (WR-2).
pub fn pid_is_alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{
            CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, STILL_ACTIVE,
        };
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: query-limited access only inspects the process; the handle is
        // closed on every path below.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return match std::io::Error::last_os_error().raw_os_error() {
                // Exists, but we may not query it: still alive.
                Some(e) if e == ERROR_ACCESS_DENIED as i32 => true,
                Some(e) if e == ERROR_INVALID_PARAMETER as i32 => false,
                // Inconclusive: treat as alive (never touch another instance's journal).
                _ => true,
            };
        }
        // OpenProcess also succeeds for an exited process whose kernel object
        // still has references, so consult its exit code: STILL_ACTIVE means
        // the process is running.
        let mut code = 0u32;
        // SAFETY: `handle` is the valid handle returned by OpenProcess and
        // `code` is a valid out-param for the duration of the call.
        let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
        // SAFETY: `handle` is the valid handle returned by OpenProcess.
        unsafe { CloseHandle(handle) };
        // Query failure is inconclusive (treat as alive); STILL_ACTIVE means
        // the process is running, any other exit code means it has exited.
        ok == 0 || code == STILL_ACTIVE as u32
    }
    #[cfg(unix)]
    {
        let Ok(pid_i) = i32::try_from(pid) else {
            return true;
        };
        // SAFETY: `kill(pid, 0)` performs error checking only; no signal is delivered.
        let rc = unsafe { libc::kill(pid_i, 0) };
        if rc == 0 {
            return true;
        }
        // ESRCH => no such process; anything else (e.g. EPERM) => conservatively alive.
        std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }
}

/// True when the journal file appears to belong to a *running* Whim instance
/// (WR-2): the pid embedded in its file name is alive and is not this process.
/// Such a journal is being actively appended to by its owner and must never be
/// offered for recovery (which would steal another document's edits) or
/// discard (which would delete its crash protection).
pub fn journal_from_live_process(journal: &Path) -> bool {
    match journal_owner_pid(journal) {
        Some(pid) => pid != std::process::id() && pid_is_alive(pid),
        None => false,
    }
}

/// Discovers leftover journals in `dir` at startup (D-11).
///
/// Every `*.{JOURNAL_EXT}` file is parsed: a valid header yields a [`RecoveredSession`]
/// with all fully-written records; a truncated or corrupt tail (partial record, garbage
/// after the last record) is silently ignored without panicking. Files with an
/// unreadable or invalid header are skipped. A missing or unreadable directory yields an
/// empty list. Results are sorted by file name (creation order) for a deterministic
/// recovery banner.
pub fn scan_journals(dir: &Path) -> Vec<RecoveredSession> {
    let mut out = Vec::new();
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return out,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some(JOURNAL_EXT) {
            continue;
        }
        if let Some(session) = parse_journal_file(&path) {
            out.push(session);
        }
    }
    out.sort_by(|a, b| a.journal_path.file_name().cmp(&b.journal_path.file_name()));
    out
}

/// Parses one journal file, returning `None` for a missing/invalid header and stopping
/// (but keeping earlier records) at the first incomplete or corrupt record (D-11).
fn parse_journal_file(path: &Path) -> Option<RecoveredSession> {
    let file = File::open(path).ok()?;
    parse_journal_reader(&mut io::BufReader::new(file), path)
}

/// Parses a journal image from memory. Used by the fuzz target and hostile-fixture
/// tests; discovery still goes through [`scan_journals`].
pub fn parse_journal_bytes(bytes: &[u8]) -> Option<RecoveredSession> {
    parse_journal_reader(&mut io::Cursor::new(bytes), Path::new("<memory>.whimjrnl"))
}

fn parse_journal_reader(r: &mut impl Read, path: &Path) -> Option<RecoveredSession> {
    let mut magic = [0u8; 8];
    r.read_exact(&mut magic).ok()?;
    if &magic != MAGIC {
        return None;
    }
    let mut v = [0u8; 4];
    r.read_exact(&mut v).ok()?;
    if u32::from_le_bytes(v) != VERSION {
        return None;
    }
    let base_path = match read_u64(r)? {
        NO_PATH => None,
        len => {
            let len = usize::try_from(len).ok()?;
            // A header path can never exceed the whole journal cap.
            if len as u64 > JOURNAL_CAP {
                return None;
            }
            let mut buf = vec![0u8; len];
            r.read_exact(&mut buf).ok()?;
            Some(PathBuf::from(String::from_utf8(buf).ok()?))
        }
    };
    let file_len = read_u64(r)?;
    let mut flag = [0u8; 1];
    r.read_exact(&mut flag).ok()?;
    let mtime = match flag[0] {
        0 => None,
        1 => {
            let secs = read_u64(r)?;
            let nanos = read_u32(r)?;
            decode_mtime(i64::from_le_bytes(secs.to_le_bytes()), nanos)
        }
        _ => return None,
    };

    // Records: keep every fully-written one; a partial/corrupt tail ends the scan (D-11).
    let mut records = Vec::new();
    while let Some(rec) = read_record(r) {
        records.push(rec);
    }

    Some(RecoveredSession {
        journal_path: path.to_path_buf(),
        base_path,
        file_len,
        mtime,
        records,
    })
}

fn read_record(r: &mut impl Read) -> Option<JournalRecord> {
    let offset = read_u64(r)?;
    let old_len = read_u64(r)?;
    let new_len = read_u64(r)?;
    // A record payload can never legitimately exceed the journal cap; anything larger
    // means a corrupt tail, which we treat as truncation (never allocate on garbage).
    if new_len > JOURNAL_CAP {
        return None;
    }
    let mut new_bytes = vec![0u8; new_len as usize];
    r.read_exact(&mut new_bytes).ok()?;
    Some(JournalRecord {
        offset,
        old_len,
        new_bytes,
    })
}

fn read_u64(r: &mut impl Read) -> Option<u64> {
    let mut buf = [0u8; 8];
    r.read_exact(&mut buf).ok()?;
    Some(u64::from_le_bytes(buf))
}

fn read_u32(r: &mut impl Read) -> Option<u32> {
    let mut buf = [0u8; 4];
    r.read_exact(&mut buf).ok()?;
    Some(u32::from_le_bytes(buf))
}

fn encode_mtime(t: Option<SystemTime>) -> Option<(i64, u32)> {
    t.map(|t| match t.duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => (-(e.duration().as_secs() as i64), 0),
    })
}

fn decode_mtime(secs: i64, nanos: u32) -> Option<SystemTime> {
    if secs >= 0 {
        UNIX_EPOCH.checked_add(std::time::Duration::new(secs as u64, nanos))
    } else {
        // `-secs` overflows for i64::MIN, and the nightly fuzz target found a
        // record that carries it. `unsigned_abs` cannot overflow.
        UNIX_EPOCH.checked_sub(std::time::Duration::new(secs.unsigned_abs(), 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn base_file(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, b"original content").unwrap();
        p
    }

    fn identity_of(path: &Path) -> (u64, Option<SystemTime>) {
        let meta = fs::metadata(path).unwrap();
        (meta.len(), meta.modified().ok())
    }

    /// The nightly fuzz target crashed on this on 2026-12-12: a record can
    /// carry i64::MIN as a modification time.
    #[test]
    fn a_fuzzed_mtime_never_panics() {
        assert!(
            decode_mtime(i64::MIN, 0).is_none(),
            "a time far before the epoch is out of range"
        );
        // A far future time may or may not fit the platform clock (Linux keeps
        // more seconds than macOS), so either answer is fine and a panic is not.
        if let Some(time) = decode_mtime(i64::MAX, 0) {
            assert!(
                time.duration_since(UNIX_EPOCH).is_ok(),
                "a future time stays in the future"
            );
        }
        assert!(
            decode_mtime(-1, 0).is_some(),
            "one second before the epoch is a time"
        );
        assert!(
            decode_mtime(0, 999_999_999).is_some(),
            "the epoch is a time"
        );
    }

    #[test]
    fn cap_constant_is_64_mib() {
        assert_eq!(JOURNAL_CAP, 64 * 1024 * 1024);
    }

    #[test]
    fn record_roundtrips_through_scan() {
        let dir = TempDir::new();
        let base = base_file(dir.path(), "notes.txt");
        let (file_len, mtime) = identity_of(&base);

        let journal = RecoveryJournal::open(dir.path(), Some(&base), file_len, mtime).unwrap();
        let p = journal.path().to_path_buf();
        {
            let mut j = journal;
            assert!(j.record(9, 7, b"edits").unwrap());
            assert!(j.record(0, 0, b"prefix-").unwrap());
            assert!(j.record(5, 3, b"").unwrap()); // pure delete
            assert!(!j.is_capped());
            j.keep();
        }

        let sessions = scan_journals(dir.path());
        assert_eq!(sessions.len(), 1);
        let s = &sessions[0];
        assert_eq!(s.journal_path, p);
        assert_eq!(s.base_path.as_deref(), Some(base.as_path()));
        assert_eq!(s.file_len, file_len);
        assert_eq!(s.mtime, mtime);
        assert_eq!(
            s.records,
            vec![
                JournalRecord {
                    offset: 9,
                    old_len: 7,
                    new_bytes: b"edits".to_vec(),
                },
                JournalRecord {
                    offset: 0,
                    old_len: 0,
                    new_bytes: b"prefix-".to_vec(),
                },
                JournalRecord {
                    offset: 5,
                    old_len: 3,
                    new_bytes: Vec::new(),
                },
            ]
        );
        assert!(s.has_edits());
    }

    #[test]
    fn untitled_journal_roundtrips_without_base_path() {
        let dir = TempDir::new();
        let mut j = RecoveryJournal::open(dir.path(), None, 0, None).unwrap();
        j.record(0, 0, b"typed text").unwrap();
        let p = j.path().to_path_buf();
        j.keep();

        let sessions = scan_journals(dir.path());
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].base_path, None);
        assert_eq!(sessions[0].file_len, 0);
        assert_eq!(sessions[0].mtime, None);
        assert_eq!(
            sessions[0].records,
            vec![JournalRecord {
                offset: 0,
                old_len: 0,
                new_bytes: b"typed text".to_vec(),
            }]
        );
        assert!(p.exists());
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
        drop(probe); // removes the probe journal file so discovery sees only the real one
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
        j.keep();

        let size = fs::metadata(&p).unwrap().len();
        assert!(size <= cap, "journal must never exceed the cap, got {size}");

        // What was written before the cap still parses.
        let sessions = scan_journals(dir.path());
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].records.len(), 1);
        assert_eq!(sessions[0].records[0].new_bytes, b"abcd");
    }

    #[test]
    fn truncated_tail_is_ignored_without_panicking() {
        let dir = TempDir::new();
        let mut j = RecoveryJournal::open(dir.path(), None, 0, None).unwrap();
        let p = j.path().to_path_buf();
        j.record(0, 0, b"first").unwrap();
        j.record(5, 0, b"second").unwrap();
        j.record(11, 0, b"third-record-will-be-truncated").unwrap();
        j.keep();
        let full = fs::read(&p).unwrap();

        // Chop mid-payload of the last record: the first two records must survive.
        let cut = full.len() - 10;
        fs::write(&p, &full[..cut]).unwrap();
        let sessions = scan_journals(dir.path());
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].records.len(), 2);
        assert_eq!(sessions[0].records[0].new_bytes, b"first");
        assert_eq!(sessions[0].records[1].new_bytes, b"second");

        // Garbage appended after a complete journal is ignored (no records lost).
        fs::write(&p, [&full[..], b"\x01\x02 garbage\xFF".as_slice()].concat()).unwrap();
        let sessions = scan_journals(dir.path());
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].records.len(), 3);

        // A record whose payload length is absurd (corrupt tail) ends the scan without
        // allocating: only the earlier records survive.
        let mut evil = full.clone();
        evil.extend_from_slice(&0u64.to_le_bytes()); // offset
        evil.extend_from_slice(&0u64.to_le_bytes()); // old_len
        evil.extend_from_slice(&u64::MAX.to_le_bytes()); // new_len: garbage
        fs::write(&p, &evil).unwrap();
        let sessions = scan_journals(dir.path());
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].records.len(), 3);

        // Truncating the header itself skips the whole file.
        fs::write(&p, &full[..5]).unwrap();
        assert!(scan_journals(dir.path()).is_empty());
    }

    #[test]
    fn corrupt_files_are_skipped_by_discovery() {
        let dir = TempDir::new();
        fs::write(dir.path().join("garbage.whimjrnl"), b"not a journal at all").unwrap();
        fs::write(dir.path().join("empty.whimjrnl"), b"").unwrap();
        // Wrong extension: ignored entirely.
        fs::write(dir.path().join("notes.txt"), b"plain file").unwrap();
        // Valid journal alongside the garbage still parses.
        let mut j = RecoveryJournal::open(dir.path(), None, 0, None).unwrap();
        j.record(0, 0, b"x").unwrap();
        j.keep();

        let sessions = scan_journals(dir.path());
        assert_eq!(sessions.len(), 1);
        assert!(sessions[0].base_path.is_none());
    }

    #[test]
    fn scan_handles_missing_and_empty_dirs() {
        assert!(scan_journals(Path::new("does-not-exist-04-02")).is_empty());
        let dir = TempDir::new();
        assert!(scan_journals(dir.path()).is_empty());
    }

    #[test]
    fn journals_opened_in_the_same_millisecond_get_distinct_files() {
        let dir = TempDir::new();
        let first = RecoveryJournal::open(dir.path(), None, 0, None).unwrap();
        let second = RecoveryJournal::open(dir.path(), None, 0, None).unwrap();
        assert_ne!(first.path, second.path);
        assert!(first.path.exists());
        assert!(second.path.exists());
    }

    #[test]
    fn owner_pid_parses_journal_names() {
        assert_eq!(
            journal_owner_pid(Path::new("journal-4242-1700000000000.whimjrnl")),
            Some(4242)
        );
        assert_eq!(journal_owner_pid(Path::new("journal-x-1.whimjrnl")), None);
        assert_eq!(journal_owner_pid(Path::new("notes.whimjrnl")), None);
        assert_eq!(journal_owner_pid(Path::new("journal-99.whimjrnl")), None);
    }

    #[test]
    fn pid_liveness_matches_process_lifecycle() {
        // The current process is trivially alive.
        assert!(pid_is_alive(std::process::id()));

        // A spawned-and-reaped child is dead (pid reuse within this window is
        // vanishingly unlikely and would only make the check conservative).
        #[cfg(windows)]
        let mut cmd = {
            use std::os::windows::process::CommandExt;
            let mut c = std::process::Command::new("cmd");
            c.args(["/C", "exit 0"]).creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            c
        };
        #[cfg(unix)]
        let mut cmd = {
            // `/bin/true` is Linux-only (macOS keeps `true` in /usr/bin); `/bin/sh` is on both.
            let mut c = std::process::Command::new("/bin/sh");
            c.args(["-c", "exit 0"]);
            c
        };
        let mut child = cmd.spawn().expect("spawn liveness probe");
        let pid = child.id();
        let _ = child.wait();
        assert!(!pid_is_alive(pid), "exited process must not appear alive");
    }

    #[test]
    fn journal_of_current_process_is_not_foreign_live() {
        let dir = TempDir::new();
        let j = RecoveryJournal::open(dir.path(), None, 0, None).unwrap();
        // The journal name embeds this process's pid, which is alive — but it
        // is *our* journal, so it must never be filtered as a foreign instance.
        assert_eq!(journal_owner_pid(j.path()), Some(std::process::id()));
        assert!(!journal_from_live_process(j.path()));
        // An unparseable name is not attributed to a live process.
        assert!(!journal_from_live_process(Path::new("weird.whimjrnl")));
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
        let dec = decode_mtime(enc.0, enc.1).unwrap();
        let delta = dec.duration_since(now).unwrap_or_else(|e| e.duration());
        assert!(delta.as_secs() < 2, "roundtrip drift too large: {delta:?}");
        assert_eq!(encode_mtime(None), None);
        assert_eq!(decode_mtime(0, 0), Some(UNIX_EPOCH));
    }

    #[test]
    fn header_layout_matches_the_documented_format() {
        let dir = TempDir::new();
        let base = base_file(dir.path(), "notes.txt");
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

    fn rec(offset: u64, old_len: u64, new_bytes: &[u8]) -> JournalRecord {
        JournalRecord {
            offset,
            old_len,
            new_bytes: new_bytes.to_vec(),
        }
    }

    #[test]
    fn replay_validation_rejects_overflow_and_out_of_range() {
        assert_eq!(
            validate_journal(&[rec(u64::MAX, 1, b"x")], 0),
            Err(JournalReplayError::Overflow { record: 0 })
        );
        assert_eq!(
            validate_journal(&[rec(3, 2, b"x")], 4),
            Err(JournalReplayError::OutOfRange {
                record: 0,
                offset: 3,
                old_len: 2,
                base_len: 4,
            })
        );
        // A later record is checked against the length left by the earlier one.
        assert_eq!(
            validate_journal(&[rec(0, 0, b"abc"), rec(3, 1, b"x")], 0),
            Err(JournalReplayError::OutOfRange {
                record: 1,
                offset: 3,
                old_len: 1,
                base_len: 3,
            })
        );
    }

    #[test]
    fn replay_validation_accepts_replace_all_and_undo_overlap() {
        // Replace All journals spans high-to-low; undo inverses intentionally overlap
        // the records they neutralize. Neither is an error when each range fits.
        let replace_all = [rec(4, 3, b"bar"), rec(0, 3, b"bar")];
        validate_journal(&replace_all, 7).expect("high-to-low replace plan");
        let undo = [rec(0, 0, b"A"), rec(0, 1, b"a")];
        validate_journal(&undo, 5).expect("undo inverse may overlap");
        validate_journal(&[], 0).expect("empty journal");
    }

    #[test]
    fn parse_journal_bytes_never_allocates_on_an_absurd_record() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&VERSION.to_le_bytes());
        bytes.extend_from_slice(&NO_PATH.to_le_bytes());
        bytes.extend_from_slice(&0u64.to_le_bytes());
        bytes.push(0);
        bytes.extend_from_slice(&0u64.to_le_bytes());
        bytes.extend_from_slice(&0u64.to_le_bytes());
        bytes.extend_from_slice(&u64::MAX.to_le_bytes());
        let parsed = parse_journal_bytes(&bytes).expect("header is valid");
        assert!(parsed.records.is_empty(), "corrupt tail is dropped");
        assert!(parse_journal_bytes(b"not a journal").is_none());
    }
}
