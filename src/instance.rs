//! Single-instance forwarding (Phase 8).
//!
//! A second launch sends a bounded list of paths to the running process instead
//! of opening a second window. The endpoint is per-user:
//!
//! * Windows: a named pipe whose DACL grants only the current user and SYSTEM,
//!   with a client-token SID check before any path is accepted.
//! * Unix: `$XDG_RUNTIME_DIR/whim-<uid>.sock` (or a private directory under the
//!   temp dir when XDG is unavailable), mode 0600, with a peer-UID check.
//!
//! The protocol is deliberately tiny: `WHIM1`, a little-endian `u32` count,
//! then one length-prefixed UTF-8 path per entry. There is no command
//! execution, no shell parsing, and every field is capped before allocation.
//! Bench launches bypass the whole module so CI can run many instances.

use eframe::egui::Context;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, OnceLock};

const MAGIC: &[u8; 5] = b"WHIM1";
const MAX_PATHS: usize = 32;
const MAX_PATH_BYTES: usize = 32 * 1024;
const MAX_FRAME_BYTES: usize = 1024 * 1024;

/// What the current process should do after claiming the endpoint.
pub enum Startup {
    /// A running instance accepted the paths (or the empty wake-up frame).
    Forwarded,
    /// This process owns the endpoint; paths arrive on the receiver.
    Primary(Incoming),
}

/// The receiving end of forwarding, owned by the primary instance.
///
/// Batches are drained on the UI thread. A second launch can arrive while the
/// window is idle, so the server thread also wakes the UI: without that repaint
/// the forwarded tab would wait for the next click or keystroke (OPEN-05).
pub struct Incoming {
    rx: Receiver<Vec<PathBuf>>,
    ui: Arc<OnceLock<Context>>,
    /// The primary window's Win32 handle, recorded from the first UI frame so
    /// the accept thread can restore a minimized window before it asks for a
    /// frame: a minimized window is never asked to repaint, so without this
    /// the queued batch would wait for the user to restore it.
    #[cfg(windows)]
    window: Arc<std::sync::atomic::AtomicIsize>,
}

impl Incoming {
    /// Connects the receiver to the UI so a forwarded batch forces a frame.
    /// Called from the UI thread once the egui context exists.
    pub fn attach_ui(&self, ctx: &Context) {
        let _ = self.ui.set(ctx.clone());
    }

    /// Records the live window handle for the accept thread.
    #[cfg(windows)]
    pub(crate) fn attach_window(&self, window: isize) {
        self.window
            .store(window, std::sync::atomic::Ordering::Relaxed);
    }

    /// Next forwarded batch, if one is already queued.
    pub fn try_recv(&self) -> Result<Vec<PathBuf>, TryRecvError> {
        self.rx.try_recv()
    }

    #[cfg(all(test, windows))]
    fn recv_timeout(
        &self,
        timeout: std::time::Duration,
    ) -> Result<Vec<PathBuf>, mpsc::RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }
}

/// A forwarded batch only becomes visible when the event loop draws again.
fn wake_ui(ui: &OnceLock<Context>) {
    if let Some(ctx) = ui.get() {
        ctx.request_repaint();
    }
}

impl std::fmt::Debug for Startup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Forwarded => f.write_str("Forwarded"),
            Self::Primary(_) => f.write_str("Primary(..)"),
        }
    }
}

/// Claims the per-user endpoint or forwards to the process that owns it.
///
/// `paths` are made absolute before transmission so a second launch from a
/// different working directory still opens the intended file.
pub fn acquire(paths: &[PathBuf]) -> io::Result<Startup> {
    let paths = prepare_paths(paths)?;
    platform::acquire(&paths)
}

fn prepare_paths(paths: &[PathBuf]) -> io::Result<Vec<PathBuf>> {
    if paths.len() > MAX_PATHS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("at most {MAX_PATHS} paths can be forwarded at once"),
        ));
    }
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        if path.as_os_str().is_empty() {
            continue;
        }
        let absolute = std::path::absolute(path)?;
        let text = absolute.to_str().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "path is not valid Unicode and cannot be forwarded",
            )
        })?;
        if text.len() > MAX_PATH_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path is too long to forward",
            ));
        }
        if text.contains('\0') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path contains a NUL byte",
            ));
        }
        out.push(absolute);
    }
    Ok(out)
}

/// Restores and raises the primary window when a forwarded batch arrives.
///
/// A minimized window is never asked to repaint, so the UI would not drain the
/// queue until the user restored it; restoring here produces the frame that
/// follows. `window` comes from [`Incoming::attach_window`], and a stale handle
/// only makes these calls fail.
///
/// The input-queue retry runs on a detached helper: attaching synchronizes with
/// the foreground thread, so a hung foreground app would otherwise stall
/// whichever thread raised the window.
#[cfg(windows)]
pub(crate) fn raise_window(window: isize) {
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId, IsIconic, SW_RESTORE, SetForegroundWindow,
        ShowWindow,
    };
    let hwnd = window as *mut core::ffi::c_void;
    // SAFETY: `hwnd` is the primary's top-level window, and these calls only
    // change that window's activation state.
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        if SetForegroundWindow(hwnd) != 0 {
            return;
        }
    }
    std::thread::spawn(move || {
        let hwnd = window as *mut core::ffi::c_void;
        // SAFETY: a stale handle only makes these calls fail.
        unsafe {
            let mut fg_pid = 0u32;
            let fg_thread = GetWindowThreadProcessId(GetForegroundWindow(), &mut fg_pid);
            let our_thread = GetCurrentThreadId();
            if fg_thread == 0 || fg_thread == our_thread {
                return;
            }
            if AttachThreadInput(our_thread, fg_thread, 1) == 0 {
                return;
            }
            SetForegroundWindow(hwnd);
            AttachThreadInput(our_thread, fg_thread, 0);
        }
    });
}

fn write_frame<W: Write + ?Sized>(w: &mut W, paths: &[PathBuf]) -> io::Result<()> {
    if paths.len() > MAX_PATHS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "too many paths",
        ));
    }
    let mut body = Vec::new();
    body.extend_from_slice(&(paths.len() as u32).to_le_bytes());
    for path in paths {
        let text = path
            .to_str()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "non-Unicode path"))?;
        let bytes = text.as_bytes();
        if bytes.len() > MAX_PATH_BYTES {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "path too long"));
        }
        body.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        body.extend_from_slice(bytes);
    }
    if body.len() + MAGIC.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "frame too large",
        ));
    }
    w.write_all(MAGIC)?;
    w.write_all(&body)?;
    w.flush()
}

fn read_frame<R: Read + ?Sized>(r: &mut R) -> io::Result<Vec<PathBuf>> {
    let mut magic = [0u8; MAGIC.len()];
    r.read_exact(&mut magic)?;
    if &magic != MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a Whim forwarding frame",
        ));
    }
    let count = read_u32(r)? as usize;
    if count > MAX_PATHS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame contains too many paths",
        ));
    }
    let mut paths = Vec::with_capacity(count);
    let mut used = MAGIC.len() + 4;
    for _ in 0..count {
        let len = read_u32(r)? as usize;
        if len > MAX_PATH_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "path field too long",
            ));
        }
        used = used.saturating_add(4 + len);
        if used > MAX_FRAME_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "frame too large",
            ));
        }
        let mut bytes = vec![0u8; len];
        r.read_exact(&mut bytes)?;
        let text = String::from_utf8(bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "path is not UTF-8"))?;
        if text.contains('\0') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "path contains a NUL byte",
            ));
        }
        paths.push(PathBuf::from(text));
    }
    Ok(paths)
}

fn read_u32<R: Read + ?Sized>(r: &mut R) -> io::Result<u32> {
    let mut buf = [0u8; 4];
    r.read_exact(&mut buf)?;
    Ok(u32::from_le_bytes(buf))
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::time::Duration;

    const ACK: &[u8; 2] = b"OK";

    pub fn acquire(paths: &[PathBuf]) -> io::Result<Startup> {
        if try_send(paths)? {
            return Ok(Startup::Forwarded);
        }
        let listener = match bind_listener() {
            Ok(listener) => listener,
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                // Another process won the bind race; forward instead of opening
                // a second window.
                if try_send(paths)? {
                    return Ok(Startup::Forwarded);
                }
                return Err(error);
            }
            Err(error) => return Err(error),
        };
        let (tx, rx) = mpsc::channel();
        let ui = Arc::new(OnceLock::new());
        let ui_thread = Arc::clone(&ui);
        std::thread::Builder::new()
            .name("whim-instance".into())
            .spawn(move || accept_loop(listener, tx, ui_thread))?;
        Ok(Startup::Primary(Incoming { rx, ui }))
    }

    fn socket_path() -> PathBuf {
        let uid = unsafe { libc::getuid() };
        if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
            return PathBuf::from(dir).join(format!("whim-{uid}.sock"));
        }
        std::env::temp_dir()
            .join(format!("whim-{uid}"))
            .join("whim.sock")
    }

    fn bind_listener() -> io::Result<UnixListener> {
        let path = socket_path();
        if let Some(parent) = path.parent() {
            let fallback_dir = std::env::var_os("XDG_RUNTIME_DIR")
                .filter(|d| !d.is_empty())
                .is_none();
            if fallback_dir {
                if parent.exists() {
                    let meta = std::fs::symlink_metadata(parent)?;
                    if !meta.is_dir() || meta.file_type().is_symlink() {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "refusing a non-directory runtime path",
                        ));
                    }
                    if meta.uid() != unsafe { libc::getuid() } {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "runtime directory is owned by another user",
                        ));
                    }
                    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
                } else {
                    std::fs::DirBuilder::new()
                        .recursive(true)
                        .mode(0o700)
                        .create(parent)?;
                }
            }
        }
        if path.exists() {
            // A live server accepts a probe connection; a stale socket does not.
            match UnixStream::connect(&path) {
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        "another Whim instance owns the socket",
                    ));
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                    ) =>
                {
                    let meta = std::fs::symlink_metadata(&path)?;
                    if meta.file_type().is_symlink() || meta.uid() != unsafe { libc::getuid() } {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "refusing to remove a socket we do not own",
                        ));
                    }
                    let _ = std::fs::remove_file(&path);
                }
                Err(error) => return Err(error),
            }
        }
        let listener = UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        Ok(listener)
    }

    fn try_send(paths: &[PathBuf]) -> io::Result<bool> {
        let path = socket_path();
        let mut stream = match UnixStream::connect(&path) {
            Ok(stream) => stream,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        write_frame(&mut stream, paths)?;
        let mut ack = [0u8; 2];
        stream.read_exact(&mut ack)?;
        if &ack != ACK {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "running instance rejected the forward",
            ));
        }
        Ok(true)
    }

    fn peer_uid(stream: &UnixStream) -> Option<u32> {
        let fd = stream.as_raw_fd();
        #[cfg(target_os = "linux")]
        {
            let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
            let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
            let rc = unsafe {
                libc::getsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_PEERCRED,
                    &mut cred as *mut _ as *mut libc::c_void,
                    &mut len,
                )
            };
            (rc == 0).then_some(cred.uid)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let mut uid: libc::uid_t = 0;
            let mut gid: libc::gid_t = 0;
            let rc = unsafe { libc::getpeereid(fd, &mut uid, &mut gid) };
            (rc == 0).then_some(uid)
        }
    }

    fn accept_loop(
        listener: UnixListener,
        tx: mpsc::Sender<Vec<PathBuf>>,
        ui: Arc<OnceLock<Context>>,
    ) {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                continue;
            };
            let expected = unsafe { libc::getuid() };
            if peer_uid(&stream) != Some(expected) {
                let _ = stream.write_all(b"NO");
                continue;
            }
            let result = read_frame(&mut stream);
            match result {
                Ok(paths) => {
                    if !paths.is_empty() {
                        if tx.send(paths).is_err() {
                            let _ = stream.write_all(b"NO");
                            return;
                        }
                        wake_ui(&ui);
                    }
                    let _ = stream.write_all(ACK);
                }
                Err(_) => {
                    let _ = stream.write_all(b"NO");
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn test_roundtrip() {
        // A private listener at a temporary path exercises the framing and the
        // peer-UID check without touching the real per-user endpoint.
        let dir = crate::testutil::TempDir::new();
        let path = dir.path().join("test.sock");
        let listener = UnixListener::bind(&path).expect("bind test socket");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            assert_eq!(peer_uid(&stream), Some(unsafe { libc::getuid() }));
            let paths = read_frame(&mut stream).expect("frame");
            stream.write_all(ACK).unwrap();
            tx.send(paths).unwrap();
        });
        let mut client = UnixStream::connect(&path).expect("connect");
        write_frame(&mut client, &[PathBuf::from("/tmp/a b")]).unwrap();
        let mut ack = [0u8; 2];
        client.read_exact(&mut ack).unwrap();
        assert_eq!(&ack, ACK);
        assert_eq!(rx.recv().unwrap(), vec![PathBuf::from("/tmp/a b")]);
        handle.join().unwrap();
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, ReadFile, WriteFile};
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
        GetNamedPipeServerProcessId,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

    const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    const PIPE_TYPE_BYTE: u32 = 0;
    const PIPE_READMODE_BYTE: u32 = 0;
    const PIPE_WAIT: u32 = 0;
    const PIPE_UNLIMITED_INSTANCES: u32 = 255;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const OPEN_EXISTING: u32 = 3;
    const ERROR_PIPE_BUSY: u32 = 231;
    const ERROR_PIPE_CONNECTED: u32 = 535;
    const ACK: &[u8; 2] = b"OK";

    #[repr(C)]
    struct SecurityAttributes {
        n_length: u32,
        security_descriptor: *mut c_void,
        inherit_handle: i32,
    }

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn sid_for_token(token: HANDLE) -> Option<String> {
        let mut needed = 0u32;
        unsafe {
            GetTokenInformation(token, TokenUser, null_mut(), 0, &mut needed);
        }
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr() as *mut c_void,
                needed,
                &mut needed,
            )
        };
        if ok == 0 {
            return None;
        }
        let user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
        let mut text: *mut u16 = null_mut();
        if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut text) } == 0 {
            return None;
        }
        let mut len = 0usize;
        while unsafe { *text.add(len) } != 0 {
            len += 1;
        }
        let out = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
        unsafe {
            LocalFree(text as *mut c_void);
        }
        Some(out)
    }

    fn current_user_sid() -> Option<String> {
        let mut token: HANDLE = null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return None;
        }
        let sid = sid_for_token(token);
        unsafe {
            CloseHandle(token);
        }
        sid
    }

    fn pipe_name() -> Option<String> {
        #[cfg(test)]
        {
            Some(format!(r"\\.\pipe\whim-test-{}", std::process::id()))
        }
        #[cfg(not(test))]
        {
            let sid = current_user_sid()?;
            // FNV-1a keeps the pipe name short and stable for this user.
            let mut hash = 0xcbf2_9ce4_8422_2325u64;
            for b in sid.as_bytes() {
                hash ^= u64::from(*b);
                hash = hash.wrapping_mul(0x100_0000_01b3);
            }
            Some(format!(r"\\.\pipe\whim-{hash:016x}"))
        }
    }

    fn security_attributes(sid: &str) -> Option<(SecurityAttributes, *mut c_void)> {
        let sddl = format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)");
        let mut sd: *mut c_void = null_mut();
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide(&sddl).as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            )
        };
        if ok == 0 || sd.is_null() {
            return None;
        }
        Some((
            SecurityAttributes {
                n_length: std::mem::size_of::<SecurityAttributes>() as u32,
                security_descriptor: sd,
                inherit_handle: 0,
            },
            sd,
        ))
    }

    struct Pipe(HANDLE);

    /// A pipe handle is owned by exactly one server thread. The raw pointer type
    /// is not automatically `Send`, but moving sole ownership is sound.
    struct SendPipe(HANDLE);
    unsafe impl Send for SendPipe {}

    impl Drop for Pipe {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    impl Read for Pipe {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let mut got = 0u32;
            let ok = unsafe {
                ReadFile(
                    self.0,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    &mut got,
                    null_mut(),
                )
            };
            if ok == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(got as usize)
            }
        }
    }

    impl Write for Pipe {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut wrote = 0u32;
            let ok = unsafe {
                WriteFile(
                    self.0,
                    buf.as_ptr(),
                    buf.len() as u32,
                    &mut wrote,
                    null_mut(),
                )
            };
            if ok == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(wrote as usize)
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    pub fn acquire(paths: &[PathBuf]) -> io::Result<Startup> {
        if try_send(paths)? {
            return Ok(Startup::Forwarded);
        }
        let Some(name) = pipe_name() else {
            return Err(io::Error::other("could not determine the current user SID"));
        };
        let listener = SendPipe(create_listener(&name)?);
        let (tx, rx) = mpsc::channel();
        let ui = Arc::new(OnceLock::new());
        let ui_thread = Arc::clone(&ui);
        let window = Arc::new(std::sync::atomic::AtomicIsize::new(0));
        let window_thread = Arc::clone(&window);
        std::thread::Builder::new()
            .name("whim-instance".into())
            .spawn(move || accept_loop(listener, name, tx, ui_thread, window_thread))?;
        Ok(Startup::Primary(Incoming { rx, ui, window }))
    }

    fn create_listener(name: &str) -> io::Result<HANDLE> {
        let sid = current_user_sid().ok_or_else(|| io::Error::other("no user SID"))?;
        let (sa, sd) = security_attributes(&sid)
            .ok_or_else(|| io::Error::other("could not build pipe security descriptor"))?;
        let handle = unsafe {
            CreateNamedPipeW(
                wide(name).as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
                0,
                &sa as *const SecurityAttributes as *const _,
            )
        };
        unsafe {
            LocalFree(sd);
        }
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(handle)
    }

    /// Hands the running instance the right to take the foreground. Windows
    /// only grants that to a process the user just interacted with, so a launch
    /// from Explorer can pass its right on; a denied call just leaves the
    /// window where it is. The grant is single-use and lands before the frame.
    fn allow_server_foreground(pipe: HANDLE) {
        let mut pid = 0u32;
        // SAFETY: `pipe` is the live client handle to the running instance.
        unsafe {
            if GetNamedPipeServerProcessId(pipe, &mut pid) != 0 && pid != 0 {
                AllowSetForegroundWindow(pid);
            }
        }
    }

    fn try_send(paths: &[PathBuf]) -> io::Result<bool> {
        let Some(name) = pipe_name() else {
            return Ok(false);
        };
        let mut pipe = open_client(&name)?;
        match pipe {
            Some(ref mut stream) => {
                allow_server_foreground(stream.0);
                write_frame(stream, paths)?;
                let mut ack = [0u8; 2];
                stream.read_exact(&mut ack)?;
                if &ack != ACK {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "running instance rejected the forward",
                    ));
                }
                Ok(true)
            }
            None => Ok(false),
        }
    }

    fn open_client(name: &str) -> io::Result<Option<Pipe>> {
        for attempt in 0..2 {
            let handle = unsafe {
                CreateFileW(
                    wide(name).as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    null(),
                    OPEN_EXISTING,
                    0,
                    null_mut(),
                )
            };
            if handle != INVALID_HANDLE_VALUE {
                return Ok(Some(Pipe(handle)));
            }
            let error = unsafe { GetLastError() };
            if error == ERROR_PIPE_BUSY && attempt == 0 {
                // The one server instance is currently handling a client.
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            if error == 2 || error == ERROR_PIPE_BUSY {
                return Ok(None);
            }
            return Err(io::Error::last_os_error());
        }
        Ok(None)
    }

    fn client_sid(pid: u32) -> Option<String> {
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return None;
        }
        let mut token: HANDLE = null_mut();
        let ok = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) };
        unsafe {
            CloseHandle(process);
        }
        if ok == 0 {
            return None;
        }
        let sid = sid_for_token(token);
        unsafe {
            CloseHandle(token);
        }
        sid
    }

    fn accept_loop(
        listener: SendPipe,
        _name: String,
        tx: mpsc::Sender<Vec<PathBuf>>,
        ui: Arc<OnceLock<Context>>,
        window: Arc<std::sync::atomic::AtomicIsize>,
    ) {
        let expected = current_user_sid();
        let mut pipe = Pipe(listener.0);
        loop {
            let connected = unsafe { ConnectNamedPipe(pipe.0, null_mut()) };
            if connected == 0 {
                let error = unsafe { GetLastError() };
                if error != ERROR_PIPE_CONNECTED {
                    break;
                }
            }
            let mut pid = 0u32;
            let valid = unsafe { GetNamedPipeClientProcessId(pipe.0, &mut pid) } != 0
                && expected
                    .as_deref()
                    .zip(client_sid(pid).as_deref())
                    .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b));
            if !valid {
                let _ = pipe.write_all(b"NO");
            } else {
                match read_frame(&mut pipe) {
                    Ok(paths) => {
                        if paths.is_empty() {
                            // A no-path launch only proves the instance is alive.
                            let _ = pipe.write_all(ACK);
                        } else if tx.send(paths).is_ok() {
                            let _ = pipe.write_all(ACK);
                            let window = window.load(std::sync::atomic::Ordering::Relaxed);
                            if window != 0 {
                                raise_window(window);
                            }
                            wake_ui(&ui);
                        } else {
                            let _ = pipe.write_all(b"NO");
                        }
                    }
                    Err(_) => {
                        let _ = pipe.write_all(b"NO");
                    }
                }
            }
            unsafe {
                DisconnectNamedPipe(pipe.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(n: usize) -> Vec<PathBuf> {
        (0..n)
            .map(|i| PathBuf::from(format!("/tmp/f{i}")))
            .collect()
    }

    #[test]
    fn frame_roundtrip_and_empty_wakeup() {
        let mut buf = Vec::new();
        let expected = paths(3);
        write_frame(&mut buf, &expected).unwrap();
        assert_eq!(read_frame(&mut buf.as_slice()).unwrap(), expected);

        let mut empty = Vec::new();
        write_frame(&mut empty, &[]).unwrap();
        assert!(read_frame(&mut empty.as_slice()).unwrap().is_empty());
    }

    #[test]
    fn frame_rejects_oversized_fields_before_allocation() {
        let mut bad = Vec::new();
        bad.extend_from_slice(MAGIC);
        bad.extend_from_slice(&1u32.to_le_bytes());
        bad.extend_from_slice(&((MAX_PATH_BYTES + 1) as u32).to_le_bytes());
        assert!(read_frame(&mut bad.as_slice()).is_err());

        let mut too_many = Vec::new();
        too_many.extend_from_slice(MAGIC);
        too_many.extend_from_slice(&((MAX_PATHS + 1) as u32).to_le_bytes());
        assert!(read_frame(&mut too_many.as_slice()).is_err());
    }

    #[test]
    fn frame_rejects_bad_magic_and_truncation() {
        assert!(read_frame(&mut b"NOPE!".as_slice()).is_err());
        let mut truncated = Vec::new();
        write_frame(&mut truncated, &paths(2)).unwrap();
        truncated.pop();
        assert!(read_frame(&mut truncated.as_slice()).is_err());
    }

    #[test]
    fn prepare_paths_is_absolute_and_bounded() {
        let dir = crate::testutil::TempDir::new();
        let p = dir.file("a.txt", b"x");
        let out = prepare_paths(std::slice::from_ref(&p)).unwrap();
        assert!(out[0].is_absolute());

        assert!(prepare_paths(&paths(MAX_PATHS + 1)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn unix_peer_roundtrip() {
        platform::test_roundtrip();
    }

    #[cfg(windows)]
    #[test]
    fn windows_forward_roundtrip() {
        let dir = crate::testutil::TempDir::new();
        let path = dir.file("forwarded.txt", b"hello");
        let incoming = match acquire(std::slice::from_ref(&path)).expect("primary") {
            Startup::Primary(incoming) => incoming,
            Startup::Forwarded => panic!("a fresh pipe name should not be forwarded"),
        };
        assert!(matches!(
            acquire(std::slice::from_ref(&path)).expect("forward"),
            Startup::Forwarded
        ));
        let received = incoming
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("forwarded path");
        assert_eq!(received, vec![std::path::absolute(&path).unwrap()]);
    }
}
