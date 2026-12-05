//! Safe save engine (SAVE-01, SAVE-02, D-01..D-05).
//!
//! Rewriting saves stream a [`PieceSnapshot`] in 4 MiB chunks into a sibling temp file,
//! `sync_all()` it, close every handle, and atomically replace the destination. Same-length
//! in-place overwrites patch the destination directly via [`patch_in_place`], needing zero
//! extra disk space. Free disk space is pre-checked with the native platform API before any
//! rewrite, and every failure surfaces as a clear, actionable message (never a panic).

use std::path::Path;

/// Bytes of free space kept in reserve beyond `needed_bytes` before a rewrite save
/// (D-02): the check refuses when `free < needed + FREE_SPACE_MARGIN`.
pub const FREE_SPACE_MARGIN: u64 = 16 * 1024 * 1024;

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

    let mut name: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0u64;
    let mut total = 0u64;
    let mut total_free = 0u64;
    // SAFETY: `name` is a NUL-terminated wide buffer that lives through the call; the
    // out-pointers are valid for the duration of the call.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            name.as_ptr(),
            &mut free,
            &mut total,
            &mut total_free,
        )
    };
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
    Ok(u64::try_from(st.f_bavail).unwrap_or(0) * u64::try_from(st.f_frsize).unwrap_or(0))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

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
}