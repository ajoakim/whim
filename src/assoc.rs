//! Opt-in default-application registration (Phase 8).
//!
//! This never runs at startup and never changes a file association silently: the
//! user chooses **File > Set as Default App...**. Windows registers a per-user
//! ProgId/capabilities entry under `HKCU`; Linux writes a user `.desktop` entry.
//! macOS document types live in the `.app` bundle and are intentionally left to
//! the bundle/Apple Events follow-up (the Phase 8 plan allows Windows/Linux first).

use std::path::Path;

/// Registers Whim as a candidate handler and returns a user-facing summary.
pub fn register_default_app() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| format!("could not locate Whim: {e}"))?;
    platform::register(&exe)
}

#[cfg(windows)]
mod platform {
    use super::*;
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    pub fn register(exe: &Path) -> Result<String, String> {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let (classes, _) = hkcu
            .create_subkey("Software\\Classes")
            .map_err(|e| format!("could not open HKCU\\Software\\Classes: {e}"))?;
        let (prog, _) = classes
            .create_subkey("Whim.Document")
            .map_err(|e| format!("could not register Whim.Document: {e}"))?;
        let (icon, _) = prog
            .create_subkey("DefaultIcon")
            .map_err(|e| format!("could not create the document icon entry: {e}"))?;
        icon.set_value("", &format!("\"{}\",0", exe.display()))
            .map_err(|e| format!("could not set the document icon: {e}"))?;
        let (open, _) = prog
            .create_subkey("shell\\open\\command")
            .map_err(|e| format!("could not create the open command: {e}"))?;
        open.set_value("", &format!("\"{}\" \"%1\"", exe.display()))
            .map_err(|e| format!("could not set the open command: {e}"))?;

        let app_name = exe
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("whim.exe");
        let (app, _) = classes
            .create_subkey(format!("Applications\\{app_name}"))
            .map_err(|e| format!("could not register the application entry: {e}"))?;
        let (app_open, _) = app
            .create_subkey("shell\\open\\command")
            .map_err(|e| format!("could not create the application open command: {e}"))?;
        app_open
            .set_value("", &format!("\"{}\" \"%1\"", exe.display()))
            .map_err(|e| format!("could not set the application open command: {e}"))?;
        let (supported, _) = app
            .create_subkey("SupportedTypes")
            .map_err(|e| format!("could not register supported types: {e}"))?;
        for ext in [".txt", ".md", ".json", ".log", ".csv", ".tsv"] {
            supported
                .set_value(ext, &"")
                .map_err(|e| format!("could not register {ext}: {e}"))?;
        }

        // RegisteredApplications + Capabilities is what populates the Windows
        // "Open with" / Default Apps list without taking over every extension.
        let (registered, _) = hkcu
            .create_subkey("Software\\RegisteredApplications")
            .map_err(|e| format!("could not open RegisteredApplications: {e}"))?;
        registered
            .set_value("Whim", &"Software\\Whim\\Capabilities")
            .map_err(|e| format!("could not register Whim capabilities: {e}"))?;
        let (caps, _) = hkcu
            .create_subkey("Software\\Whim\\Capabilities")
            .map_err(|e| format!("could not create Whim capabilities: {e}"))?;
        caps.set_value("ApplicationName", &"Whim")
            .map_err(|e| format!("could not describe Whim capabilities: {e}"))?;
        caps.set_value("ApplicationDescription", &"A fast editor for any file size")
            .map_err(|e| format!("could not describe Whim capabilities: {e}"))?;
        let (assoc, _) = caps
            .create_subkey("FileAssociations")
            .map_err(|e| format!("could not create file associations: {e}"))?;
        for ext in [".txt", ".md", ".json", ".log", ".csv", ".tsv"] {
            assoc
                .set_value(ext, &"Whim.Document")
                .map_err(|e| format!("could not associate {ext}: {e}"))?;
        }

        // Open the Settings page so the user can confirm the choice; Windows 10+
        // does not allow a program to become the default silently.
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", "ms-settings:defaultapps"])
            .spawn();
        Ok("Registered Whim with Windows. Choose Whim in Default Apps if Windows asks.".to_owned())
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod platform {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    pub fn register(exe: &Path) -> Result<String, String> {
        let home = std::env::var_os("HOME").ok_or_else(|| "HOME is not set".to_owned())?;
        let dir = PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("applications");
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
        let exe_text = exe
            .to_str()
            .ok_or_else(|| "Whim's path is not valid Unicode".to_owned())?;
        let icon = exe
            .parent()
            .map(|p| p.join("assets/icons/whim-256.png"))
            .filter(|p| p.is_file())
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "whim".to_owned());
        let entry = format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Version=1.5\n\
             Name=Whim\n\
             GenericName=Text Editor\n\
             Comment=Open and edit files of any size\n\
             Exec=\"{exe_text}\" %F\n\
             Icon={icon}\n\
             Terminal=false\n\
             Categories=Utility;TextEditor;\n\
             MimeType=text/plain;text/markdown;application/json;text/x-log;text/csv;text/tab-separated-values;\n\
             StartupNotify=true\n\
             StartupWMClass=whim\n"
        );
        let path = dir.join("whim.desktop");
        std::fs::write(&path, entry)
            .map_err(|e| format!("could not write {}: {e}", path.display()))?;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644));
        // Best effort; absence of update-desktop-database is harmless.
        let _ = std::process::Command::new("update-desktop-database")
            .arg(&dir)
            .status();
        Ok(format!(
            "Registered {}. Choose Whim in your file manager's Open With list.",
            path.display()
        ))
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;

    pub fn register(_exe: &Path) -> Result<String, String> {
        Err(
            "macOS document types are provided by the Whim.app bundle; use Open With or wait for the Apple Events follow-up."
                .to_owned(),
        )
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn registration_is_opt_in_only() {
        // The module exposes no startup call: this test documents that importing
        // it cannot mutate the registry or the home directory. The real call is
        // only reachable from the menu action in app.rs.
        let _ = super::register_default_app;
    }
}
