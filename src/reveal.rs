//! Show a file in the platform file manager (tab right-click → Open File
//! Location).
//!
//! The path comes from an open document, never from user text, and every
//! platform call is an argument vector: no shell is involved, so a path with
//! spaces, quotes or `&` is passed through verbatim.

use std::path::{Path, PathBuf};

/// The folder to show for `path`: its parent, or the path itself when it has no
/// parent (`/`, a drive root, or a bare file name).
pub fn containing_folder(path: &Path) -> PathBuf {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| path.to_path_buf())
}

/// Selects `path` in the platform file manager. The call is best-effort: some
/// file managers only open the folder, which is still the useful result.
pub fn reveal(path: &Path) -> Result<(), String> {
    platform::reveal(path)
}

/// Reaps the launcher without blocking the UI thread. Without this, Unix keeps
/// a zombie for every reveal until Whim exits.
fn reap(mut child: std::process::Child) {
    let _ = std::thread::Builder::new()
        .name("whim-reveal".to_owned())
        .spawn(move || {
            let _ = child.wait();
        });
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::OsString;
    use std::process::Command;

    pub fn reveal(path: &Path) -> Result<(), String> {
        // `/select,<path>` must be one argument, and an OsString keeps a
        // non-Unicode path intact.
        let mut select = OsString::from("/select,");
        select.push(path.as_os_str());
        let child = Command::new("explorer.exe")
            .arg(select)
            .spawn()
            .map_err(|error| format!("could not open File Explorer: {error}"))?;
        reap(child);
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::process::Command;

    pub fn reveal(path: &Path) -> Result<(), String> {
        let child = Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn()
            .map_err(|error| format!("could not open Finder: {error}"))?;
        reap(child);
        Ok(())
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod platform {
    use super::*;
    use std::process::Command;

    pub fn reveal(path: &Path) -> Result<(), String> {
        // Most Linux file managers have no portable "select this file";
        // opening the containing folder is the standard fallback.
        let child = Command::new("xdg-open")
            .arg(containing_folder(path))
            .spawn()
            .map_err(|error| format!("could not open the file manager: {error}"))?;
        reap(child);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn containing_folder_uses_the_parent_and_falls_back_to_the_path() {
        assert_eq!(
            containing_folder(Path::new("dir/sub/file.txt")),
            PathBuf::from("dir/sub")
        );
        assert_eq!(
            containing_folder(Path::new("file.txt")),
            PathBuf::from("file.txt"),
            "a bare name has no useful parent"
        );
    }
}
