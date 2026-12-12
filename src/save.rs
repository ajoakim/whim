//! Safe save engine (SAVE-01, SAVE-02, SAVE-04, SAVE-05, SAVE-08, D-01..D-05).
//!
//! Rewriting saves stream a [`PieceSnapshot`] in [`SAVE_CHUNK`] (4 MiB) chunks into a
//! sibling temp file (`.whim-tmp-<pid>-<n>`), `sync_all()` it, close every handle, and
//! atomically replace the destination ([`atomic_replace`]). Same-length in-place
//! overwrites patch the destination directly via [`patch_in_place`], needing zero extra
//! disk space. Free disk space is pre-checked with the native platform API
//! ([`free_space_bytes`]) before any rewrite, and every failure surfaces as a clear,
//! actionable message (never a panic, never a silent failure).

use crate::encoding::{ConvertStream, ConvertTransform};
use crate::filesource::FileIdentity;
use crate::piecetable::PieceSnapshot;
use crate::source::{SourceError, TextSource};
use std::fs::{self, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Streaming granularity for rewrite saves (D-01).
pub const SAVE_CHUNK: usize = 4 * 1024 * 1024;
/// Bytes of free space kept in reserve beyond `needed_bytes` before a rewrite save
/// (D-02): the check refuses when `free < needed + FREE_SPACE_MARGIN`.
pub const FREE_SPACE_MARGIN: u64 = 16 * 1024 * 1024;

const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Available disk space for the volume containing `dir`, in bytes.
///
/// Uses `GetDiskFreeSpaceExW` on Windows (bytes available to the calling user) and
/// `statvfs` on Unix (`f_bavail * f_frsize`). Errors only when the volume cannot be
/// queried (e.g. the directory does not exist); callers may treat an error as
/// "unknown" and let the OS surface a real write failure.
#[cfg(windows)]
pub fn free_space_bytes(dir: &Path) -> std::io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let name: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0u64;
    let mut total = 0u64;
    let mut total_free = 0u64;
    // SAFETY: `name` is a NUL-terminated wide buffer that lives through the call; the
    // out-pointers are valid for the duration of the call.
    let ok = unsafe { GetDiskFreeSpaceExW(name.as_ptr(), &mut free, &mut total, &mut total_free) };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(free)
    }
}

/// Available disk space for the volume containing `dir`, in bytes.
///
/// Uses `statvfs` (`f_bavail * f_frsize`, i.e. space available to unprivileged users).
#[cfg(unix)]
pub fn free_space_bytes(dir: &Path) -> std::io::Result<u64> {
    use std::os::unix::ffi::OsStrExt;

    let c_path = std::ffi::CString::new(dir.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::other("path contains a NUL byte"))?;
    let mut st: std::mem::MaybeUninit<libc::statvfs> = std::mem::MaybeUninit::uninit();
    // SAFETY: `c_path` is a valid NUL-terminated C string and `st` is valid for writes
    // for the duration of the call; on success `statvfs` fully initializes `st`.
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), st.as_mut_ptr()) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let st = unsafe { st.assume_init() };
    // `f_bavail`/`f_frsize` are `u64` on 64-bit unix and `u32` on 32-bit unix, so widen to
    // `u128` first: that keeps the product from overflowing and avoids a conversion that is
    // redundant (and therefore a clippy error) on the 64-bit targets.
    let bytes = u128::from(st.f_bavail) * u128::from(st.f_frsize);
    Ok(u64::try_from(bytes).unwrap_or(u64::MAX))
}

/// Formats a byte count as a short human-readable string ("1.5 GiB", "800.0 MiB", ...).
fn human_bytes(n: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    if n >= GIB {
        format!("{:.1} GiB", n as f64 / GIB as f64)
    } else {
        format!("{:.1} MiB", n as f64 / MIB as f64)
    }
}

/// What the save worker should do with a [`PieceSnapshot`] (SAVE-02, D-01, D-05).
#[derive(Clone, Debug)]
pub enum SavePlan {
    /// Same-length in-place patching of the file at `path` (D-05): write each
    /// `(offset, bytes)` run at its file offset, then `sync_all()`. Zero extra space.
    /// `expected` is the `(len, modified)` identity the patches were computed
    /// against; a mismatch — including an external *same-length* modification
    /// (WR-4) — means the file changed underneath and the save is refused.
    InPlace {
        path: PathBuf,
        expected: FileIdentity,
        patches: Vec<(u64, Vec<u8>)>,
    },
    /// Atomic streaming rewrite (D-01): stream the snapshot into a sibling temp file,
    /// `sync_all()`, then atomically replace `path`. `needed_bytes` drives the free
    /// space pre-check (D-02). When `transform` is `Some`, each snapshot chunk is
    /// piped through the codec/EOL conversion stream before it is written (ENC-02,
    /// ENC-03) — the conversion never loads the whole file.
    Rewrite {
        path: PathBuf,
        needed_bytes: u64,
        transform: Option<ConvertTransform>,
    },
}

impl SavePlan {
    /// Picks the plan for saving a snapshot of length `snapshot_len` to `path`.
    ///
    /// `patches` is [`PieceTable::same_length_patches`](crate::piecetable::PieceTable::same_length_patches):
    /// in-place patching is only chosen when the edits are pure same-length overwrites
    /// AND the destination is the buffer's own original file (`orig_path == Some(path)`).
    /// `identity` is the doc's `(len, modified)` file identity used to refuse in-place
    /// patching over an externally modified file (WR-4); `None` falls back to a
    /// length-only check. Everything else — including Save As to a different path — is
    /// an atomic rewrite.
    pub fn decide(
        path: &Path,
        orig_path: Option<&Path>,
        snapshot_len: u64,
        patches: Option<Vec<(u64, Vec<u8>)>>,
        identity: Option<FileIdentity>,
    ) -> Self {
        match patches {
            Some(patches) if orig_path == Some(path) => Self::InPlace {
                path: path.to_path_buf(),
                expected: identity.unwrap_or(FileIdentity {
                    len: snapshot_len,
                    modified: None,
                }),
                patches,
            },
            _ => Self::Rewrite {
                path: path.to_path_buf(),
                needed_bytes: snapshot_len,
                transform: None,
            },
        }
    }
}

/// Messages the save worker sends to the UI (D-04).
#[derive(Debug)]
pub enum SaveMsg {
    Progress {
        generation: u64,
        done: u64,
        total: u64,
    },
    Done {
        generation: u64,
        path: PathBuf,
    },
    Failed {
        generation: u64,
        error: String,
    },
    Cancelled {
        generation: u64,
    },
}

impl SaveMsg {
    pub fn generation(&self) -> u64 {
        match *self {
            Self::Progress { generation, .. }
            | Self::Done { generation, .. }
            | Self::Failed { generation, .. }
            | Self::Cancelled { generation } => generation,
        }
    }
}

/// Handle for a running (or finished) save worker. Dropping it cancels the save; the
/// worker then deletes its temp file and leaves the destination untouched (D-04).
pub struct SaveJob {
    pub generation: u64,
    pub cancel: Arc<AtomicBool>,
    pub rx: Receiver<SaveMsg>,
    pub started: Instant,
    handle: Option<JoinHandle<()>>,
}

impl SaveJob {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_finished(&self) -> bool {
        self.handle.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for SaveJob {
    fn drop(&mut self) {
        // Cancel only; never block the UI thread by joining.
        self.cancel();
    }
}

/// Starts the cancellable save worker (D-04): executes `plan` from a background thread,
/// streaming `snapshot`, and reports [`SaveMsg`]s on `job.rx` with progress throttled to
/// 100 ms. `notify` wakes the UI when a message is sent.
pub fn spawn_save(
    generation: u64,
    plan: SavePlan,
    snapshot: PieceSnapshot,
    notify: Box<dyn Fn() + Send>,
) -> SaveJob {
    spawn_save_with_fault(generation, plan, snapshot, notify, None)
}

/// Failure injected by the test-only save fault hook. Production callers always pass
/// `None`; no environment variable or public API can enable it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
enum SaveFault {
    DiskFull,
    PermissionDenied,
    DestinationOpen,
    /// Fails after the first chunk is already in the temp file.
    MidStream,
    /// Fails after the first patch is already written into the destination.
    PatchWrite,
}

fn spawn_save_with_fault(
    generation: u64,
    plan: SavePlan,
    snapshot: PieceSnapshot,
    notify: Box<dyn Fn() + Send>,
    fault: Option<SaveFault>,
) -> SaveJob {
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_w = Arc::clone(&cancel);
    let (tx, rx) = mpsc::channel();
    let started = Instant::now();

    let handle = std::thread::spawn(move || {
        let send = |msg: SaveMsg| {
            let ok = tx.send(msg).is_ok();
            if ok {
                notify();
            }
            ok
        };
        match plan {
            SavePlan::InPlace {
                path,
                expected,
                patches,
            } => {
                if cancel_w.load(Ordering::Relaxed) {
                    send(SaveMsg::Cancelled { generation });
                    return;
                }
                match patch_in_place_with_fault(&path, expected, &patches, fault) {
                    Ok(()) => {
                        send(SaveMsg::Done { generation, path });
                    }
                    Err(e) => {
                        send(SaveMsg::Failed {
                            generation,
                            error: describe_io("save file", &e),
                        });
                    }
                }
            }
            SavePlan::Rewrite {
                path,
                needed_bytes,
                transform,
            } => {
                rewrite_save(
                    generation,
                    path,
                    needed_bytes,
                    snapshot,
                    &cancel_w,
                    &send,
                    RewriteOptions { transform, fault },
                );
            }
        }
    });

    SaveJob {
        generation,
        cancel,
        rx,
        started,
        handle: Some(handle),
    }
}

/// Internal outcome of the temp-file streaming phase.
enum SaveFail {
    Cancelled,
    Failed(String),
}

struct RewriteOptions {
    transform: Option<ConvertTransform>,
    fault: Option<SaveFault>,
}

fn rewrite_save(
    generation: u64,
    path: PathBuf,
    needed_bytes: u64,
    snapshot: PieceSnapshot,
    cancel: &AtomicBool,
    send: &dyn Fn(SaveMsg) -> bool,
    options: RewriteOptions,
) {
    let RewriteOptions { transform, fault } = options;
    let dir = parent_dir(&path);

    // Free-space pre-check (D-02). An unqueryable volume is not fatal: the OS surfaces
    // a real write failure (ENOSPC / ERROR_DISK_FULL) during the stream instead.
    if let Ok(free) = free_space_bytes(&dir)
        && free < needed_bytes.saturating_add(FREE_SPACE_MARGIN)
    {
        send(SaveMsg::Failed {
            generation,
            error: format!(
                "not enough disk space: {} free on {}, need at least {}",
                human_bytes(free),
                dir.display(),
                human_bytes(needed_bytes.saturating_add(FREE_SPACE_MARGIN)),
            ),
        });
        return;
    }

    // Sibling temp file `.whim-tmp-<pid>-<n>` in the destination directory (D-01).
    let tmp = temp_path_for(&path);
    let mut file = match OpenOptions::new().write(true).create_new(true).open(&tmp) {
        Ok(f) => f,
        Err(e) => {
            send(SaveMsg::Failed {
                generation,
                error: describe_io("create the temporary save file", &e),
            });
            return;
        }
    };

    // Stream the snapshot in SAVE_CHUNK chunks; unedited bytes pass through
    // verbatim (SAVE-04: line endings, BOM, encoding and invalid UTF-8 are
    // preserved). With a conversion transform, each chunk is decoded,
    // EOL-normalized and re-encoded by a state-carrying `ConvertStream`
    // before it is written — only one chunk plus its output is ever in memory
    // (ENC-02, ENC-03).
    let total = snapshot.len();
    let mut stream = transform.map(|t| ConvertStream::new(&t));
    let mut outcome: Result<(), SaveFail> = Ok(());
    if fault == Some(SaveFault::DiskFull) {
        outcome = Err(SaveFail::Failed(
            "cannot write the temporary save file: not enough disk space".to_owned(),
        ));
    }
    if outcome.is_ok() && (total > 0 || stream.is_some()) {
        let chunk_len = usize::try_from(total.min(SAVE_CHUNK as u64)).unwrap_or(SAVE_CHUNK);
        let mut buf = vec![0u8; chunk_len];
        let mut out_buf: Vec<u8> = Vec::new();
        let mut done = 0u64;
        let mut last_sent = Instant::now();
        while done < total {
            if cancel.load(Ordering::Relaxed) {
                outcome = Err(SaveFail::Cancelled);
                break;
            }
            let step = (total - done).min(buf.len() as u64) as usize;
            if let Err(e) = snapshot.read_range(done, &mut buf[..step]) {
                outcome = Err(SaveFail::Failed(describe_source_error(
                    "read the document data",
                    &e,
                )));
                break;
            }
            out_buf.clear();
            match stream.as_mut() {
                Some(s) => s.push(&buf[..step], &mut out_buf),
                None => out_buf.extend_from_slice(&buf[..step]),
            }
            if let Err(e) = file.write_all(&out_buf) {
                outcome = Err(SaveFail::Failed(describe_io(
                    "write the temporary save file",
                    &e,
                )));
                break;
            }
            done += step as u64;
            // Test-only: a disk that stops accepting data with part of the file
            // already staged. The destination is never touched by this path.
            if fault == Some(SaveFault::MidStream) && done > 0 && done < total {
                outcome = Err(SaveFail::Failed(
                    "cannot write the temporary save file: the disk stopped accepting data"
                        .to_owned(),
                ));
                break;
            }
            if done < total && last_sent.elapsed() >= PROGRESS_INTERVAL {
                if !send(SaveMsg::Progress {
                    generation,
                    done,
                    total,
                }) {
                    // UI dropped the job (window closed); treat as cancelled.
                    outcome = Err(SaveFail::Cancelled);
                    break;
                }
                last_sent = Instant::now();
            }
        }
        // Flush the conversion stream (pending codec state + target BOM), then
        // the file itself.
        if outcome.is_ok()
            && let Some(s) = stream.as_mut()
        {
            out_buf.clear();
            s.finish(&mut out_buf);
            if let Err(e) = file.write_all(&out_buf) {
                outcome = Err(SaveFail::Failed(describe_io(
                    "write the temporary save file",
                    &e,
                )));
            }
        }
        if outcome.is_ok() && fault == Some(SaveFault::PermissionDenied) {
            outcome = Err(SaveFail::Failed(
                "cannot flush the saved data to disk: permission denied".to_owned(),
            ));
        } else if outcome.is_ok()
            && let Err(e) = file.sync_all()
        {
            outcome = Err(SaveFail::Failed(describe_io(
                "flush the saved data to disk",
                &e,
            )));
        }
    }

    // Close the temp handle, then release our snapshot reference — it may hold an open
    // handle on the destination file via the original source, and Windows replacement
    // must happen with every handle closed (D-01).
    drop(file);
    drop(snapshot);

    match outcome {
        Err(SaveFail::Cancelled) => {
            let _ = fs::remove_file(&tmp);
            send(SaveMsg::Cancelled { generation });
        }
        Err(SaveFail::Failed(msg)) => {
            let _ = fs::remove_file(&tmp);
            send(SaveMsg::Failed {
                generation,
                error: msg,
            });
        }
        Ok(()) => {
            if fault == Some(SaveFault::DestinationOpen) {
                let _ = fs::remove_file(&tmp);
                send(SaveMsg::Failed {
                    generation,
                    error: "cannot replace the saved file: it is open in another program"
                        .to_owned(),
                });
                return;
            }
            if let Err(e) = atomic_replace(&tmp, &path) {
                let _ = fs::remove_file(&tmp);
                send(SaveMsg::Failed {
                    generation,
                    error: describe_io("replace the saved file", &e),
                });
                return;
            }
            send(SaveMsg::Done { generation, path });
        }
    }
}

/// Atomically replaces `dest` with `temp` (D-01).
///
/// On Windows this is `MoveFileExW(..., MOVEFILE_REPLACE_EXISTING)`, falling back to
/// `std::fs::rename` (which retries via `SetFileInformationByHandle`) when the destination
/// still has an open handle — the `PieceSnapshot`/`Doc` hold the `FileSource` open until
/// the save finishes, so the plain replace can return `ERROR_ACCESS_DENIED`. On POSIX it is
/// `rename(2)`. Both are atomic within one directory, so a crash mid-save can never leave
/// the destination half-written. The worker drops its own snapshot reference before calling
/// so at most the caller's handle remains open.
#[cfg(windows)]
pub fn atomic_replace(temp: &Path, dest: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MoveFileExW};

    let from: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
    let to: Vec<u16> = dest.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: both buffers are NUL-terminated wide strings that live through the call.
    let ok = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_REPLACE_EXISTING) };
    if ok != 0 {
        return Ok(());
    }
    // Destination may still be open (FileSource handle): defer to std's robust replace,
    // which retries through SetFileInformationByHandle and honors the read-only attribute.
    fs::rename(temp, dest)
}

/// Atomically replaces `dest` with `temp` via `rename(2)` (D-01).
#[cfg(unix)]
pub fn atomic_replace(temp: &Path, dest: &Path) -> io::Result<()> {
    fs::rename(temp, dest)
}

/// Patches same-length in-place overwrites into the file at `path` (SAVE-02, D-05).
///
/// Opens the destination, then verifies its `(len, modified)` identity still
/// matches `expected` — the identity the patches were computed against — through
/// the open handle, so an external modification *of the same length* (WR-4) is
/// refused instead of silently patched over. Then seeks to each patch offset,
/// writes the bytes, and `sync_all()`s. A read-only file, a missing file, or an
/// identity mismatch yields a clear error (SAVE-08); the destination is never
/// left partially patched on an open/identity error.
pub fn patch_in_place(
    path: &Path,
    expected: FileIdentity,
    patches: &[(u64, Vec<u8>)],
) -> io::Result<()> {
    patch_in_place_with_fault(path, expected, patches, None)
}

/// [`patch_in_place`] with the test-only fault hook. `SaveFault::PatchWrite` fails
/// after the first patch reaches the file, which is the only way a same-length
/// overwrite can stop halfway: every patch is written straight into the target.
fn patch_in_place_with_fault(
    path: &Path,
    expected: FileIdentity,
    patches: &[(u64, Vec<u8>)],
    fault: Option<SaveFault>,
) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).open(path)?;
    // Check identity through the open handle to narrow the TOCTOU window.
    let meta = file.metadata()?;
    let changed = meta.len() != expected.len
        || expected
            .modified
            .is_some_and(|m| meta.modified().ok() != Some(m));
    if changed {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "file changed on disk since it was opened",
        ));
    }
    let mut written = 0usize;
    for (offset, bytes) in patches {
        if bytes.is_empty() {
            continue;
        }
        file.seek(SeekFrom::Start(*offset))?;
        file.write_all(bytes)?;
        written += 1;
        if written == 1 && fault == Some(SaveFault::PatchWrite) {
            return Err(io::Error::other("injected fault after the first patch"));
        }
    }
    file.sync_all()
}

/// Maps an [`io::Error`] to a clear, actionable status-bar message (SAVE-08, D-07).
fn describe_io(context: &str, e: &io::Error) -> String {
    use io::ErrorKind::*;
    match e.kind() {
        PermissionDenied => {
            format!("cannot {context}: permission denied (the file may be read-only)")
        }
        StorageFull => format!("cannot {context}: not enough disk space"),
        NotFound => format!("cannot {context}: the file or folder no longer exists"),
        _ => format!("cannot {context}: {e}"),
    }
}

fn describe_source_error(context: &str, e: &SourceError) -> String {
    match e {
        SourceError::Changed => format!("cannot {context}: the file changed on disk"),
        SourceError::Io(e) => describe_io(context, e),
    }
}

/// Parent directory of `path`, or `.` for a bare file name.
fn parent_dir(path: &Path) -> PathBuf {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .to_path_buf()
}

/// Sibling temp path `.whim-tmp-<pid>-<n>` in the destination directory (D-01).
fn temp_path_for(dest: &Path) -> PathBuf {
    let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    parent_dir(dest).join(format!(".whim-tmp-{}-{n}", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filesource::FileSource;
    use crate::piecetable::PieceTable;
    use crate::source::TextSource;
    use crate::testutil::TempDir;
    use std::sync::mpsc::RecvTimeoutError;

    /// Receives messages until a terminal one arrives, failing on timeout/disconnect.
    fn wait_for(job: &SaveJob) -> SaveMsg {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                panic!("save worker timed out");
            }
            match job
                .rx
                .recv_timeout(remaining.min(Duration::from_millis(500)))
            {
                Ok(
                    msg @ (SaveMsg::Done { .. }
                    | SaveMsg::Failed { .. }
                    | SaveMsg::Cancelled { .. }),
                ) => {
                    return msg;
                }
                Ok(SaveMsg::Progress { .. }) => continue,
                Err(RecvTimeoutError::Disconnected) => panic!("save worker disconnected"),
                Err(RecvTimeoutError::Timeout) => continue,
            }
        }
    }

    fn tmp_files_left(dir: &Path) -> Vec<PathBuf> {
        fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(".whim-tmp-"))
            })
            .collect()
    }

    struct SlowSource(u64);

    impl TextSource for SlowSource {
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
            std::thread::sleep(Duration::from_millis(20));
            buf.fill(b's');
            Ok(())
        }
    }

    #[test]
    fn plan_decide_picks_in_place_only_for_same_path_overwrites() {
        let path = Path::new("data/file.bin");
        let other = Path::new("other/file.bin");
        let patches = Some(vec![(1, b"A".to_vec())]);
        let id = FileIdentity {
            len: 7,
            modified: None,
        };

        match SavePlan::decide(path, Some(path), 10, patches.clone(), Some(id)) {
            SavePlan::InPlace {
                expected,
                patches: p,
                ..
            } => {
                assert_eq!(expected, id);
                assert_eq!(p, vec![(1, b"A".to_vec())]);
            }
            _ => panic!("expected InPlace for same-path same-length overwrites"),
        }
        // Without an identity, InPlace falls back to a length-only check.
        match SavePlan::decide(path, Some(path), 10, patches.clone(), None) {
            SavePlan::InPlace { expected, .. } => {
                assert_eq!(
                    expected,
                    FileIdentity {
                        len: 10,
                        modified: None
                    }
                );
            }
            _ => panic!(),
        }
        // Save As to a different path is always a rewrite.
        assert!(matches!(
            SavePlan::decide(path, Some(other), 10, patches.clone(), Some(id)),
            SavePlan::Rewrite { .. }
        ));
        // No original source ("Untitled") or no patches: rewrite.
        assert!(matches!(
            SavePlan::decide(path, None, 10, patches.clone(), Some(id)),
            SavePlan::Rewrite { .. }
        ));
        assert!(matches!(
            SavePlan::decide(path, Some(path), 10, None, Some(id)),
            SavePlan::Rewrite { .. }
        ));
        match SavePlan::decide(path, None, 42, None, None) {
            SavePlan::Rewrite {
                needed_bytes,
                transform,
                ..
            } => {
                assert_eq!(needed_bytes, 42);
                assert_eq!(transform, None, "decide() never converts");
            }
            _ => panic!(),
        }
    }

    #[test]
    fn atomic_replace_swaps_content() {
        let dir = TempDir::new();
        let dest = dir.file("dest.txt", b"old content");
        let tmp = dir.file("tmp.txt", b"new content");

        atomic_replace(&tmp, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new content");
        assert!(!tmp.exists(), "temp file must be gone after replace");

        // Replacing a non-existent destination creates it.
        let fresh = dir.path().join("fresh.txt");
        let tmp2 = dir.file("tmp2.txt", b"x");
        atomic_replace(&tmp2, &fresh).unwrap();
        assert_eq!(fs::read(&fresh).unwrap(), b"x");
    }

    #[test]
    fn patch_in_place_writes_runs_and_validates_identity() {
        let dir = TempDir::new();
        let path = dir.file("p.bin", b"abcdef");
        let six = FileIdentity {
            len: 6,
            modified: None,
        };

        patch_in_place(&path, six, &[(1, b"XY".to_vec()), (4, b"Z".to_vec())]).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"aXYdZf");

        // Length mismatch refuses the write and leaves the file untouched.
        let err = patch_in_place(
            &path,
            FileIdentity {
                len: 5,
                modified: None,
            },
            &[(0, b"Q".to_vec())],
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(fs::read(&path).unwrap(), b"aXYdZf");

        // Missing file -> NotFound.
        let err = patch_in_place(&dir.path().join("nope.bin"), six, &[]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn patch_in_place_refuses_external_same_length_modification() {
        // WR-4: an external tool rewrites the file with different bytes of the
        // same length; the (len, mtime) identity captured before that must
        // refuse the in-place patch instead of mixing stale and new content.
        let dir = TempDir::new();
        let path = dir.file("ext.bin", b"abcdef");
        let before = fs::metadata(&path).unwrap();
        let identity = FileIdentity {
            len: before.len(),
            modified: before.modified().ok(),
        };
        assert!(identity.modified.is_some(), "test FS must report mtime");

        // Sleep past the timestamp granularity, then modify with same length.
        std::thread::sleep(Duration::from_millis(30));
        fs::write(&path, b"123456").unwrap();

        let err = patch_in_place(&path, identity, &[(0, b"Z".to_vec())]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(
            fs::read(&path).unwrap(),
            b"123456",
            "external content must not be patched over"
        );

        // The current identity patches fine.
        let now = fs::metadata(&path).unwrap();
        patch_in_place(
            &path,
            FileIdentity {
                len: now.len(),
                modified: now.modified().ok(),
            },
            &[(0, b"Z".to_vec())],
        )
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"Z23456");
    }

    #[cfg(windows)]
    #[test]
    fn patch_in_place_readonly_file_errors_clearly() {
        let dir = TempDir::new();
        let path = dir.file("ro.bin", b"abcdef");
        set_readonly(&path, true);

        let err = patch_in_place(
            &path,
            FileIdentity {
                len: 6,
                modified: None,
            },
            &[(0, b"Z".to_vec())],
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(
            describe_io("save file", &err),
            "cannot save file: permission denied (the file may be read-only)"
        );

        // Restore so the TempDir can be removed.
        set_readonly(&path, false);
    }

    /// Sets or clears the Windows read-only attribute on `path`.
    #[cfg(windows)]
    fn set_readonly(path: &Path, readonly: bool) {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY, SetFileAttributesW,
        };
        let w: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let attrs = if readonly {
            FILE_ATTRIBUTE_NORMAL | FILE_ATTRIBUTE_READONLY
        } else {
            FILE_ATTRIBUTE_NORMAL
        };
        // SAFETY: `w` is a NUL-terminated wide path that lives through the call.
        assert_ne!(unsafe { SetFileAttributesW(w.as_ptr(), attrs) }, 0);
    }

    #[cfg(unix)]
    #[test]
    fn patch_in_place_readonly_file_errors_clearly() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let path = dir.file("ro.bin", b"abcdef");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();

        let err = patch_in_place(
            &path,
            FileIdentity {
                len: 6,
                modified: None,
            },
            &[(0, b"Z".to_vec())],
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    }

    #[test]
    fn rewrite_roundtrip_preserves_unedited_bytes_bit_for_bit() {
        // SAVE-04: CRLF line endings, a BOM and invalid UTF-8 all pass through verbatim.
        let dir = TempDir::new();
        let original = b"\xFF\xFEhello \r\nworld \xFF\xFE end\r\nlast line no newline".to_vec();
        let path = dir.file("data.bin", &original);

        let src = Arc::new(FileSource::open(&path).unwrap());
        let mut pt = PieceTable::from_source(Arc::clone(&src) as Arc<dyn TextSource>);
        pt.insert(6, b"big ");
        let expected: Vec<u8> = {
            let mut e = original.clone();
            e.splice(6..6, b"big ".iter().copied());
            e
        };

        let snap = pt.snapshot();
        // Force a rewrite even though this could be eligible, to exercise the stream path.
        let plan = SavePlan::decide(&path, Some(&path), snap.len(), None, None);
        assert!(matches!(plan, SavePlan::Rewrite { .. }));

        let job = spawn_save(9, plan, snap, Box::new(|| {}));
        match wait_for(&job) {
            SaveMsg::Done {
                generation,
                path: p,
            } => {
                assert_eq!(generation, 9);
                assert_eq!(p, path);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(fs::read(&path).unwrap(), expected);
        let left = tmp_files_left(dir.path());
        assert!(left.is_empty(), "no temp files may leak: {left:?}");
    }

    #[test]
    fn in_place_patch_roundtrip() {
        let dir = TempDir::new();
        let path = dir.file("hex.bin", b"abcdef");

        let src = Arc::new(FileSource::open(&path).unwrap());
        let mut pt = PieceTable::from_source(Arc::clone(&src) as Arc<dyn TextSource>);
        pt.overwrite_byte(2, b'Z').unwrap();
        let patches = pt.same_length_patches().unwrap();
        assert_eq!(patches, vec![(2, b"Z".to_vec())]);

        let plan = SavePlan::decide(
            &path,
            Some(&path),
            pt.len(),
            Some(patches),
            Some(src.identity()),
        );
        assert!(matches!(plan, SavePlan::InPlace { .. }));

        let job = spawn_save(10, plan, pt.snapshot(), Box::new(|| {}));
        assert!(matches!(wait_for(&job), SaveMsg::Done { .. }));
        assert_eq!(fs::read(&path).unwrap(), b"abZdef");
        assert!(tmp_files_left(dir.path()).is_empty());
    }

    #[test]
    fn rewrite_reports_progress() {
        let dir = TempDir::new();
        let path = dir.file("slow.bin", b"");
        // 64 MiB at 20 ms per 4 MiB chunk ~= 320 ms, so the 100 ms throttle must fire.
        let pt =
            PieceTable::from_source(Arc::new(SlowSource(64 * 1024 * 1024)) as Arc<dyn TextSource>);
        let plan = SavePlan::Rewrite {
            path: path.clone(),
            needed_bytes: pt.len(),
            transform: None,
        };
        let job = spawn_save(11, plan, pt.snapshot(), Box::new(|| {}));

        let mut progress = 0u32;
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let msg = job.rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(msg.generation(), 11);
            match msg {
                SaveMsg::Progress { done, total, .. } => {
                    assert!(done < total);
                    progress += 1;
                }
                SaveMsg::Done { .. } => break,
                other => panic!("unexpected {other:?}"),
            }
            assert!(Instant::now() < deadline);
        }
        assert!(progress >= 1, "expected throttled progress messages");
        assert_eq!(fs::read(&path).unwrap(), vec![b's'; 64 * 1024 * 1024]);
        assert!(tmp_files_left(dir.path()).is_empty());
    }

    #[test]
    fn rewrite_cancel_cleans_temp_and_leaves_original_untouched() {
        let dir = TempDir::new();
        let path = dir.file("orig.bin", b"untouched original");
        // 16 MiB at 20 ms per chunk ~= 80 ms; cancel at ~10 ms lands mid-stream.
        let pt =
            PieceTable::from_source(Arc::new(SlowSource(16 * 1024 * 1024)) as Arc<dyn TextSource>);
        let plan = SavePlan::Rewrite {
            path: path.clone(),
            needed_bytes: pt.len(),
            transform: None,
        };
        let job = spawn_save(12, plan, pt.snapshot(), Box::new(|| {}));
        std::thread::sleep(Duration::from_millis(10));
        job.cancel();

        assert!(matches!(wait_for(&job), SaveMsg::Cancelled { .. }));
        assert_eq!(fs::read(&path).unwrap(), b"untouched original");
        assert!(
            tmp_files_left(dir.path()).is_empty(),
            "cancel must delete the temp file"
        );
    }

    #[test]
    fn rewrite_to_missing_dir_fails_clearly() {
        let dir = TempDir::new();
        let missing = dir.path().join("no-such-dir").join("f.bin");
        let mut pt = PieceTable::new_empty();
        pt.insert(0, b"data");
        let plan = SavePlan::Rewrite {
            path: missing.clone(),
            needed_bytes: pt.len(),
            transform: None,
        };
        let job = spawn_save(13, plan, pt.snapshot(), Box::new(|| {}));
        match wait_for(&job) {
            SaveMsg::Failed { error, .. } => {
                assert!(error.contains("no longer exists"), "got: {error}");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(!missing.exists());
    }

    #[test]
    fn in_place_readonly_destination_fails_clearly() {
        let dir = TempDir::new();
        let path = dir.file("ro.bin", b"abcdef");
        #[cfg(windows)]
        set_readonly(&path, true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
        }

        let plan = SavePlan::InPlace {
            path: path.clone(),
            expected: FileIdentity {
                len: 6,
                modified: None,
            },
            patches: vec![(0, b"Z".to_vec())],
        };
        let job = spawn_save(
            14,
            plan,
            PieceTable::new_empty().snapshot(),
            Box::new(|| {}),
        );
        match wait_for(&job) {
            SaveMsg::Failed { error, .. } => {
                assert!(error.contains("permission denied"), "got: {error}");
            }
            other => panic!("unexpected {other:?}"),
        }

        #[cfg(windows)]
        set_readonly(&path, false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        }
    }

    #[test]
    fn free_space_reports_positive_on_real_volume() {
        let dir = TempDir::new();
        let free = free_space_bytes(dir.path()).expect("free space query");
        assert!(free > 0, "expected positive free space, got {free}");
    }

    #[test]
    fn free_space_errors_on_missing_dir() {
        let dir = TempDir::new();
        let missing = dir.path().join("no-such-dir");
        assert!(free_space_bytes(&missing).is_err());
    }

    #[test]
    fn human_bytes_formats() {
        assert_eq!(human_bytes(0), "0.0 MiB");
        assert_eq!(human_bytes(512 * 1024), "0.5 MiB");
        assert_eq!(human_bytes(1024 * 1024), "1.0 MiB");
        assert_eq!(human_bytes(3 * 1024 * 1024 * 1024), "3.0 GiB");
    }

    // ---- 05-01: streaming Convert & Save (ENC-02, ENC-03) ----

    use crate::encoding::Encoding;
    use crate::source::EolKind;

    /// Builds a `SavePlan::Rewrite` with the given conversion transform.
    fn rewrite_plan(path: &Path, needed: u64, transform: Option<ConvertTransform>) -> SavePlan {
        SavePlan::Rewrite {
            path: path.to_path_buf(),
            needed_bytes: needed,
            transform,
        }
    }

    #[test]
    fn convert_utf8_to_utf16_le_writes_bom_and_round_trips() {
        let dir = TempDir::new();
        let path = dir.file("conv.txt", b"hello\nworld\n");
        let src = Arc::new(FileSource::open(&path).unwrap());
        let pt = PieceTable::from_source(Arc::clone(&src) as Arc<dyn TextSource>);

        let transform = Some(ConvertTransform {
            from: Encoding::Utf8,
            to: Encoding::Utf16Le,
            eol: None,
            from_has_bom: false,
            to_has_bom: true,
        });
        let job = spawn_save(
            20,
            rewrite_plan(&path, pt.len(), transform),
            pt.snapshot(),
            Box::new(|| {}),
        );
        assert!(matches!(wait_for(&job), SaveMsg::Done { .. }));

        let out = fs::read(&path).unwrap();
        assert_eq!(&out[..2], &[0xFF, 0xFE], "UTF-16LE BOM written first");
        // Re-openable as UTF-16LE: decode the body back to the original text.
        let body = &out[2..];
        let (decoded, _enc, had_err) = Encoding::Utf16Le.encoding_rs().decode(body);
        assert!(!had_err);
        assert_eq!(decoded, "hello\nworld\n");
        assert!(tmp_files_left(dir.path()).is_empty());
    }

    #[test]
    fn convert_eol_lf_to_crlf_grows_by_line_count() {
        let dir = TempDir::new();
        // 3 LF terminators -> CRLF adds exactly 3 bytes.
        let path = dir.file("eol.txt", b"a\nb\nc\n");
        let src = Arc::new(FileSource::open(&path).unwrap());
        let pt = PieceTable::from_source(Arc::clone(&src) as Arc<dyn TextSource>);

        let transform = Some(ConvertTransform {
            from: Encoding::Utf8,
            to: Encoding::Utf8,
            eol: Some(EolKind::Crlf),
            from_has_bom: false,
            to_has_bom: false,
        });
        let job = spawn_save(
            21,
            rewrite_plan(&path, pt.len(), transform),
            pt.snapshot(),
            Box::new(|| {}),
        );
        assert!(matches!(wait_for(&job), SaveMsg::Done { .. }));
        assert_eq!(fs::read(&path).unwrap(), b"a\r\nb\r\nc\r\n");
    }

    #[test]
    fn convert_carries_decoder_state_across_chunk_boundary() {
        // A 3-byte UTF-8 char (日 = E6 97 A5) straddling the SAVE_CHUNK
        // boundary: chunk 1 ends mid-char, so the decoder must carry state
        // into chunk 2. UTF-8 -> UTF-16LE must still round-trip exactly.
        let boundary = SAVE_CHUNK; // first chunk is [0, SAVE_CHUNK)
        let mut data = vec![b'x'; boundary - 1];
        data.extend_from_slice("日".as_bytes()); // E6 97 A5 at [boundary-1 .. boundary+2]
        data.extend_from_slice(vec![b'y'; 1024].as_slice());
        assert_eq!(data[boundary - 1], 0xE6);
        assert_eq!(data[boundary], 0x97);
        assert_eq!(data[boundary + 1], 0xA5);

        let dir = TempDir::new();
        let path = dir.file("big.txt", &data);
        let src = Arc::new(FileSource::open(&path).unwrap());
        let pt = PieceTable::from_source(Arc::clone(&src) as Arc<dyn TextSource>);

        let transform = Some(ConvertTransform {
            from: Encoding::Utf8,
            to: Encoding::Utf16Le,
            eol: None,
            from_has_bom: false,
            to_has_bom: false,
        });
        let job = spawn_save(
            22,
            rewrite_plan(&path, pt.len(), transform),
            pt.snapshot(),
            Box::new(|| {}),
        );
        assert!(matches!(wait_for(&job), SaveMsg::Done { .. }));

        let out = fs::read(&path).unwrap();
        // No BOM: every source char maps to exactly one UTF-16 code unit (2 bytes).
        let expected_units = data.iter().filter(|&&b| (b & 0xC0) != 0x80).count();
        assert_eq!(out.len(), expected_units * 2);
        let (decoded, _enc, had_err) = Encoding::Utf16Le.encoding_rs().decode(&out);
        assert!(!had_err, "decoder state must survive the chunk boundary");
        // The straddling char decoded to exactly one 日, not a replacement run.
        assert!(decoded.contains('日'));
        assert!(!decoded.contains('\u{FFFD}'));
        assert_eq!(decoded.chars().count(), expected_units);
    }

    #[test]
    fn convert_cancel_leaves_destination_untouched() {
        let dir = TempDir::new();
        let path = dir.file("orig.txt", b"original content\n");
        let before = fs::read(&path).unwrap();
        // 16 MiB slow source so the cancel lands mid-stream.
        let pt =
            PieceTable::from_source(Arc::new(SlowSource(16 * 1024 * 1024)) as Arc<dyn TextSource>);
        let transform = Some(ConvertTransform {
            from: Encoding::Utf8,
            to: Encoding::Utf16Le,
            eol: None,
            from_has_bom: false,
            to_has_bom: true,
        });
        let job = spawn_save(
            23,
            rewrite_plan(&path, pt.len(), transform),
            pt.snapshot(),
            Box::new(|| {}),
        );
        std::thread::sleep(Duration::from_millis(10));
        job.cancel();

        assert!(matches!(wait_for(&job), SaveMsg::Cancelled { .. }));
        assert_eq!(fs::read(&path).unwrap(), before, "destination untouched");
        assert!(
            tmp_files_left(dir.path()).is_empty(),
            "cancel must delete the temp file"
        );
    }

    #[test]
    fn injected_staging_faults_preserve_destination_and_clean_temp() {
        for (fault, needle) in [
            (SaveFault::DiskFull, "not enough disk space"),
            (SaveFault::PermissionDenied, "permission denied"),
            (SaveFault::DestinationOpen, "open in another program"),
        ] {
            let dir = TempDir::new();
            let path = dir.file("fault.bin", b"old content");
            let mut pt = PieceTable::new_empty();
            pt.insert(0, b"new content");
            let job = spawn_save_with_fault(
                30,
                rewrite_plan(&path, pt.len(), None),
                pt.snapshot(),
                Box::new(|| {}),
                Some(fault),
            );
            match wait_for(&job) {
                SaveMsg::Failed { error, .. } => {
                    assert!(error.contains(needle), "{fault:?} gave: {error}")
                }
                other => panic!("{fault:?} unexpectedly succeeded: {other:?}"),
            }
            assert_eq!(
                fs::read(&path).unwrap(),
                b"old content",
                "{fault:?} must leave the destination untouched"
            );
            assert!(
                tmp_files_left(dir.path()).is_empty(),
                "{fault:?} must remove its temp file"
            );
        }
    }

    #[test]
    fn a_mid_stream_failure_leaves_the_original_and_removes_the_temp() {
        let dir = TempDir::new();
        let path = dir.file("half.bin", b"the original bytes");
        // Two chunks, so the fault lands with the first one already staged.
        let len = SAVE_CHUNK + 1024;
        let mut pt = PieceTable::new_empty();
        pt.insert(0, &vec![b'n'; len]);
        let job = spawn_save_with_fault(
            31,
            rewrite_plan(&path, pt.len(), None),
            pt.snapshot(),
            Box::new(|| {}),
            Some(SaveFault::MidStream),
        );
        match wait_for(&job) {
            SaveMsg::Failed { error, .. } => {
                assert!(error.contains("stopped accepting data"), "got: {error}")
            }
            other => panic!("an interrupted save must report a failure: {other:?}"),
        }
        assert_eq!(
            fs::read(&path).unwrap(),
            b"the original bytes",
            "an interrupted save must not touch the destination"
        );
        assert!(
            tmp_files_left(dir.path()).is_empty(),
            "an interrupted save must remove its half-written temp file"
        );
    }

    #[test]
    fn an_interrupted_in_place_patch_reports_and_keeps_the_file_readable() {
        let dir = TempDir::new();
        let path = dir.file("patch.bin", b"abcdef");
        let plan = SavePlan::InPlace {
            path: path.clone(),
            expected: FileIdentity {
                len: 6,
                modified: None,
            },
            patches: vec![(0, b"Z".to_vec()), (2, b"Y".to_vec())],
        };
        let job = spawn_save_with_fault(
            32,
            plan,
            PieceTable::new_empty().snapshot(),
            Box::new(|| {}),
            Some(SaveFault::PatchWrite),
        );
        match wait_for(&job) {
            SaveMsg::Failed { error, .. } => {
                assert!(error.contains("injected fault"), "got: {error}")
            }
            other => panic!("an interrupted patch must report a failure: {other:?}"),
        }
        let after = fs::read(&path).unwrap();
        assert_eq!(
            after.len(),
            6,
            "an interrupted patch never truncates or extends the file"
        );
        assert_eq!(&after[..1], b"Z", "the first patch did reach the file");
        assert_eq!(
            &after[2..],
            b"cdef",
            "later patches are not applied after the failure"
        );
    }

    #[test]
    fn convert_identity_transform_is_rejected_by_caller_convention() {
        // ConvertTransform::is_identity is the guard Doc::start_convert uses;
        // a same-codec, same-EOL, same-BOM transform changes nothing.
        let id = ConvertTransform {
            from: Encoding::Utf8,
            to: Encoding::Utf8,
            eol: None,
            from_has_bom: false,
            to_has_bom: false,
        };
        assert!(id.is_identity());
    }
}
