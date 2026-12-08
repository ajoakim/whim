//! Clipboard reads for menu Paste and hex Ctrl+V.
//!
//! Windows and Linux read on a worker: another application can hold the platform
//! clipboard open for an unbounded time, and that must never happen inside a
//! frame. The worker reports back through a channel, and the UI thread never
//! joins it.
//!
//! macOS is different. `NSPasteboard` is main-thread-only in practice: AppKit
//! mutates its pasteboard bookkeeping on the main thread whenever the clipboard
//! changes, and off-main reads have crashed shipping apps (Tauri, UTM,
//! ClipCascade). `objc2-app-kit` does not mark it `MainThreadOnly`, so nothing
//! stops the call at compile time — the read therefore runs inline on the
//! caller's (UI) thread there and only the hand-off type is shared with the
//! other platforms.
//!
//! One read is allowed in flight at a time, so a result cannot be stale: the app
//! drops the job (and its receiver) before any later read starts, which makes the
//! worker's `send` fail and skips its repaint request.

use std::sync::mpsc::{self, Receiver};

pub enum ReadMsg {
    /// The clipboard held text (it may still be empty).
    Text(String),
    /// The platform refused the read, or the clipboard holds no text.
    NoText,
}

pub struct ReadJob {
    pub rx: Receiver<ReadMsg>,
}

/// Reads the platform clipboard. Blocking, and on macOS it must run on the main
/// thread, so only [`spawn_read`] calls it.
fn read_blocking() -> ReadMsg {
    match arboard::Clipboard::new().and_then(|mut clipboard| clipboard.get_text()) {
        Ok(text) => ReadMsg::Text(text),
        Err(_) => ReadMsg::NoText,
    }
}

/// Starts one clipboard read and wakes the UI when it reports back.
///
/// The result is always delivered through the [`ReadJob`], so the app applies it
/// in its drain on a later frame on every platform.
#[cfg(not(target_os = "macos"))]
pub fn spawn_read(notify: Box<dyn Fn() + Send>) -> ReadJob {
    let (tx, rx) = mpsc::channel();
    // Detached on purpose: a blocked platform clipboard call must never be
    // joined on the UI thread.
    let _ = std::thread::Builder::new()
        .name("whim-clipboard-read".to_owned())
        .spawn(move || {
            if tx.send(read_blocking()).is_ok() {
                notify();
            }
        });
    ReadJob { rx }
}

/// macOS: `NSPasteboard` must be touched on the main thread, so the read happens
/// here, inline on the caller's UI thread, and the job arrives already complete.
#[cfg(target_os = "macos")]
pub fn spawn_read(notify: Box<dyn Fn() + Send>) -> ReadJob {
    let (tx, rx) = mpsc::channel();
    let _ = tx.send(read_blocking());
    // The result is already queued; wake the UI so the drain applies it promptly.
    notify();
    ReadJob { rx }
}
