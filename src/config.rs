//! User preferences persisted between sessions (ENC-02).
//!
//! Stored as JSON at `<config>/whim/config.json` (Windows `%APPDATA%`, macOS
//! `~/Library/Application Support`, Linux `$XDG_CONFIG_HOME` or `~/.config`).
//! Config is strictly best-effort: a missing, unreadable or unwritable file
//! yields defaults and never errors the UI. The JSON shape is tiny and fixed
//! (one optional string field), so it is parsed and written by hand — no
//! serde dependency, keeping the binary footprint lean.

use crate::encoding::Encoding;
use std::path::Path;
use std::path::PathBuf;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// Label of the encoding to prefer when detection has no signal
    /// (see [`Encoding::from_label`]); `None` means "fall back to Latin-1".
    pub default_encoding: Option<String>,
}

/// OS config directory for Whim (sibling of the recovery dir convention):
/// - Windows: `%APPDATA%\whim`
/// - macOS: `~/Library/Application Support\whim`
/// - Linux/other Unix: `$XDG_CONFIG_HOME/whim` (default `~/.config`)
///
/// Uses only std env vars (zero new crates). Returns `None` when the platform
/// base directory cannot be determined.
pub fn config_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA").map(|v| PathBuf::from(v).join("whim"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(|h| {
            PathBuf::from(h)
                .join("Library")
                .join("Application Support")
                .join("whim")
        })
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("whim"))
    }
}

/// Path of the config file inside `dir`.
pub fn config_path_in(dir: &Path) -> PathBuf {
    dir.join("config.json")
}

impl Config {
    /// Loads the config from `dir`; any failure yields defaults.
    pub fn load_from(dir: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(config_path_in(dir)) else {
            return Self::default();
        };
        Self::parse(&raw).unwrap_or_default()
    }

    /// Writes the config to `dir`, creating the directory best-effort.
    /// Errors are ignored: preferences are a convenience, never a hard state.
    pub fn save_to(&self, dir: &Path) {
        let _ = std::fs::create_dir_all(dir);
        let _ = std::fs::write(config_path_in(dir), self.to_json());
    }

    /// Serializes to the on-disk JSON shape.
    pub fn to_json(&self) -> String {
        match self.default_encoding.as_deref() {
            Some(label) => format!("{{\n  \"default_encoding\": {}\n}}\n", json_escape(label)),
            None => "{\n  \"default_encoding\": null\n}\n".to_owned(),
        }
    }

    /// Parses the on-disk JSON shape; `None` when the text is not our shape.
    pub fn parse(text: &str) -> Option<Self> {
        // Single-field object; tolerate surrounding whitespace and ignore any
        // other (future) keys by requiring only that `default_encoding` is
        // followed by a string or null and that the object then closes.
        let mut rest = text.trim().strip_prefix('{')?.trim_start();
        rest = rest.strip_prefix("\"default_encoding\"")?.trim_start();
        rest = rest.strip_prefix(':')?.trim_start();
        let default_encoding = if let Some(val) = rest.strip_prefix("null") {
            rest = val;
            None
        } else {
            let val = rest.strip_prefix('"')?;
            let mut label = String::new();
            let mut chars = val.chars();
            loop {
                match chars.next()? {
                    '"' => break,
                    '\\' => {
                        let e = chars.next()?;
                        label.push(match e {
                            'n' => '\n',
                            't' => '\t',
                            'r' => '\r',
                            other => other,
                        });
                    }
                    other => label.push(other),
                }
            }
            rest = chars.as_str();
            Some(label)
        };
        let rest = rest.trim_start().strip_prefix('}')?;
        if rest.trim().is_empty() {
            Some(Self { default_encoding })
        } else {
            None
        }
    }

    /// The persisted default encoding mapped through [`Encoding::from_label`].
    pub fn default_encoding(&self) -> Option<Encoding> {
        self.default_encoding
            .as_deref()
            .and_then(Encoding::from_label)
    }
}

/// Minimal JSON string escaping for config labels (always simple in practice).
fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Loads the config from the OS config dir (defaults on any failure).
pub fn load() -> Config {
    config_dir().map_or_else(Config::default, |d| Config::load_from(&d))
}

impl Config {
    /// Saves to the OS config dir (best-effort; silently ignored on failure).
    pub fn save(&self) {
        if let Some(dir) = config_dir() {
            self.save_to(&dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    #[test]
    fn roundtrip_through_dir() {
        let dir = TempDir::new();
        let cfg = Config {
            default_encoding: Some("UTF-16 LE".to_owned()),
        };
        cfg.save_to(dir.path());
        let loaded = Config::load_from(dir.path());
        assert_eq!(loaded, cfg);
        assert_eq!(loaded.default_encoding(), Some(Encoding::Utf16Le));
    }

    #[test]
    fn missing_file_yields_default() {
        let dir = TempDir::new();
        let loaded = Config::load_from(dir.path());
        assert_eq!(loaded, Config::default());
        assert_eq!(loaded.default_encoding(), None);
    }

    #[test]
    fn json_roundtrip_and_unknown_label() {
        let cfg = Config {
            default_encoding: Some("Shift-JIS".to_owned()),
        };
        let text = cfg.to_json();
        let parsed = Config::parse(&text).unwrap();
        assert_eq!(parsed, cfg);
        assert_eq!(parsed.default_encoding(), Some(Encoding::ShiftJis));

        // An unrecognized label parses but maps to no Encoding.
        let weird = Config {
            default_encoding: Some("Klingon".to_owned()),
        };
        let parsed = Config::parse(&weird.to_json()).unwrap();
        assert_eq!(parsed.default_encoding(), None);
    }

    #[test]
    fn garbage_is_ignored() {
        assert!(Config::parse("not json").is_none());
        assert!(Config::parse("").is_none());
    }
}
