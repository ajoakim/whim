//! User preferences persisted between sessions (ENC-02).
//!
//! Stored as JSON at `<config>/whim/config.json` (Windows `%APPDATA%`, macOS
//! `~/Library/Application Support`, Linux `$XDG_CONFIG_HOME` or `~/.config`).
//! Config is best-effort: a missing or unreadable file yields defaults, and
//! save errors are returned so the UI can report them without failing. Writes
//! go through a temp file and an atomic rename, and unknown keys are skipped, so
//! neither a crash mid-write nor a config written by a newer Whim can silently
//! reset every preference. The JSON shape is tiny (an optional encoding label,
//! the appearance mode, the interface scale, the session toggle, the new-document
//! defaults and two Markdown margin numbers), so it is parsed and written by
//! hand — no serde dependency, keeping the binary footprint lean.

use crate::encoding::Encoding;
use crate::source::EolKind;
use crate::theme::ThemeMode;
use std::path::Path;
use std::path::PathBuf;

/// Default left/right padding for rendered Markdown, in logical pixels.
pub const DEFAULT_MARKDOWN_MARGIN_H: u32 = 32;
/// Default top/bottom padding for rendered Markdown, in logical pixels.
pub const DEFAULT_MARKDOWN_MARGIN_V: u32 = 24;
/// Upper bound keeps a hostile config from squeezing the preview away entirely.
pub const MAX_MARKDOWN_MARGIN: u32 = 120;
/// Recent files are a convenience, not a history log.
pub const MAX_RECENT_PATHS: usize = 12;
/// Interface scale is a percentage of the native pixels-per-point. The bounds
/// keep the settings slider useful without letting a config file make the
/// window unusable.
pub const DEFAULT_UI_SCALE: u32 = 100;
pub const MIN_UI_SCALE: u32 = 80;
pub const MAX_UI_SCALE: u32 = 150;
/// Session restore is bounded so a hostile config cannot cause thousands of opens.
pub const MAX_SESSION_TABS: usize = 20;

/// One file-backed tab remembered across a clean exit. Paths only: never content.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SessionTab {
    pub path: String,
    pub scroll: u64,
    pub caret: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// Label of the encoding to prefer when detection has no signal
    /// (see [`Encoding::from_label`]); `None` means "fall back to Latin-1".
    pub default_encoding: Option<String>,
    /// Built-in appearance, persisted by its stable label.
    pub theme: ThemeMode,
    /// Interface scale as a percentage (see [`MIN_UI_SCALE`]).
    pub ui_scale: u32,
    /// Wrap long lines in the text view.
    pub word_wrap: bool,
    /// Show the line-number gutter in the text view.
    pub line_numbers: bool,
    /// Color source files with the bundled syntax grammars.
    pub syntax_highlight: bool,
    /// Restore the previous session's file-backed tabs on startup.
    pub restore_session: bool,
    /// Line endings used by a new Untitled document.
    pub new_eol: EolKind,
    /// How many recent paths to keep; 0 turns the recent list off.
    pub recent_limit: u32,
    /// Left/right padding around rendered Markdown, in logical pixels.
    pub markdown_margin_h: u32,
    /// Top/bottom padding around rendered Markdown, in logical pixels.
    pub markdown_margin_v: u32,
    /// Most-recently-opened files, newest first.
    pub recent_paths: Vec<String>,
    /// Last clean session's file-backed tabs, in tab order.
    pub session_tabs: Vec<SessionTab>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            default_encoding: None,
            theme: ThemeMode::Dark,
            ui_scale: DEFAULT_UI_SCALE,
            word_wrap: true,
            line_numbers: true,
            syntax_highlight: true,
            restore_session: true,
            new_eol: EolKind::Lf,
            recent_limit: MAX_RECENT_PATHS as u32,
            markdown_margin_h: DEFAULT_MARKDOWN_MARGIN_H,
            markdown_margin_v: DEFAULT_MARKDOWN_MARGIN_V,
            recent_paths: Vec::new(),
            session_tabs: Vec::new(),
        }
    }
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

/// Sibling file a save is written to before it is renamed over the config.
fn temp_path_in(dir: &Path) -> PathBuf {
    dir.join("config.json.tmp")
}

impl Config {
    /// Loads the config from `dir`; any failure yields defaults.
    pub fn load_from(dir: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(config_path_in(dir)) else {
            return Self::default();
        };
        Self::parse(&raw).unwrap_or_default()
    }

    /// Writes the config to `dir`, creating the directory if needed.
    ///
    /// The JSON is written to a sibling temp file and renamed over
    /// `config.json`, like a document save replaces its target. A crash mid-write
    /// therefore leaves the previous preferences in place instead of a truncated
    /// file, which would fail to parse and reset every setting on next launch.
    pub fn save_to(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let temp = temp_path_in(dir);
        if let Err(error) = std::fs::write(&temp, self.to_json()) {
            let _ = std::fs::remove_file(&temp);
            return Err(error);
        }
        if let Err(error) = crate::save::atomic_replace(&temp, &config_path_in(dir)) {
            let _ = std::fs::remove_file(&temp);
            return Err(error);
        }
        Ok(())
    }

    /// Serializes to the on-disk JSON shape.
    pub fn to_json(&self) -> String {
        let default_encoding = match self.default_encoding.as_deref() {
            Some(label) => json_escape(label),
            None => "null".to_owned(),
        };
        let recent = self
            .recent_paths
            .iter()
            .map(|p| json_escape(p))
            .collect::<Vec<_>>()
            .join(", ");
        let session = self
            .session_tabs
            .iter()
            .map(|entry| {
                format!(
                    "{{\"path\": {}, \"scroll\": {}, \"caret\": {}}}",
                    json_escape(&entry.path),
                    entry.scroll,
                    entry.caret
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "{{\n  \"default_encoding\": {default_encoding},\n  \"theme\": \"{}\",\n  \"ui_scale\": {},\n  \"word_wrap\": {},\n  \"line_numbers\": {},\n  \"syntax_highlight\": {},\n  \"restore_session\": {},\n  \"new_eol\": \"{}\",\n  \"recent_limit\": {},\n  \"markdown_margin_h\": {},\n  \"markdown_margin_v\": {},\n  \"recent_paths\": [{}],\n  \"session_tabs\": [{}]\n}}\n",
            self.theme.label(),
            self.ui_scale,
            self.word_wrap,
            self.line_numbers,
            self.syntax_highlight,
            self.restore_session,
            eol_label(self.new_eol),
            self.recent_limit,
            self.markdown_margin_h,
            self.markdown_margin_v,
            recent,
            session
        )
    }

    /// Parses the on-disk JSON shape; `None` when the text is not our shape.
    ///
    /// Older files contain only `default_encoding`; missing fields use the
    /// defaults, so upgrading does not reset unrelated preferences. Fields may
    /// appear in any order and are read strictly by name. Unknown keys are
    /// skipped rather than rejecting the file, so a config written by a newer
    /// Whim keeps the preferences this version does understand.
    pub fn parse(text: &str) -> Option<Self> {
        let mut rest = text.trim().strip_prefix('{')?.trim_start();
        let mut config = Self::default();
        loop {
            if let Some(after) = rest.strip_prefix('}') {
                return after.trim().is_empty().then_some(config);
            }
            let (key, after) = parse_json_string(rest)?;
            rest = after.trim_start().strip_prefix(':')?.trim_start();
            match key.as_str() {
                "default_encoding" => {
                    if let Some(after) = rest.strip_prefix("null") {
                        config.default_encoding = None;
                        rest = after;
                    } else {
                        let (label, after) = parse_json_string(rest)?;
                        config.default_encoding = Some(label);
                        rest = after;
                    }
                }
                "theme" => {
                    let (label, after) = parse_json_string(rest)?;
                    // Unknown labels fall back rather than rejecting the whole
                    // config: a downgrade should not lose margins and recents.
                    config.theme = ThemeMode::from_label(&label).unwrap_or_default();
                    rest = after;
                }
                "ui_scale" => {
                    let (value, after) = parse_u32(rest)?;
                    config.ui_scale = value.clamp(MIN_UI_SCALE, MAX_UI_SCALE);
                    rest = after;
                }
                "word_wrap" => {
                    let (value, after) = parse_bool(rest)?;
                    config.word_wrap = value;
                    rest = after;
                }
                "line_numbers" => {
                    let (value, after) = parse_bool(rest)?;
                    config.line_numbers = value;
                    rest = after;
                }
                "syntax_highlight" => {
                    let (value, after) = parse_bool(rest)?;
                    config.syntax_highlight = value;
                    rest = after;
                }
                "restore_session" => {
                    let (value, after) = parse_bool(rest)?;
                    config.restore_session = value;
                    rest = after;
                }
                "new_eol" => {
                    let (label, after) = parse_json_string(rest)?;
                    config.new_eol = eol_from_label(&label).unwrap_or(EolKind::Lf);
                    rest = after;
                }
                "recent_limit" => {
                    let (value, after) = parse_u32(rest)?;
                    config.recent_limit = value.min(MAX_RECENT_PATHS as u32);
                    rest = after;
                }
                "markdown_margin_h" => {
                    let (value, after) = parse_u32(rest)?;
                    config.markdown_margin_h = value.min(MAX_MARKDOWN_MARGIN);
                    rest = after;
                }
                "markdown_margin_v" => {
                    let (value, after) = parse_u32(rest)?;
                    config.markdown_margin_v = value.min(MAX_MARKDOWN_MARGIN);
                    rest = after;
                }
                "recent_paths" => {
                    let (mut values, after) = parse_string_array(rest)?;
                    values.truncate(MAX_RECENT_PATHS);
                    config.recent_paths = values;
                    rest = after;
                }
                "session_tabs" => {
                    let (mut values, after) = parse_session_array(rest)?;
                    values.truncate(MAX_SESSION_TABS);
                    config.session_tabs = values;
                    rest = after;
                }
                _ => rest = skip_json_value(rest)?,
            }
            rest = rest.trim_start();
            if let Some(after) = rest.strip_prefix(',') {
                rest = after.trim_start();
            } else if !rest.starts_with('}') {
                return None;
            }
        }
    }

    /// The persisted default encoding mapped through [`Encoding::from_label`].
    pub fn default_encoding(&self) -> Option<Encoding> {
        self.default_encoding
            .as_deref()
            .and_then(Encoding::from_label)
    }

    /// Records a successfully opened file, newest first and bounded.
    pub fn remember_recent(&mut self, path: &Path) {
        let Some(text) = path.to_str() else {
            return;
        };
        self.recent_paths.retain(|p| p != text);
        self.recent_paths.insert(0, text.to_owned());
        // The limit is a preference, not just a cap: 0 keeps no history.
        self.recent_paths.truncate(self.recent_limit as usize);
    }

    /// Replaces the bounded last-session tab list.
    pub fn set_session_tabs(&mut self, mut tabs: Vec<SessionTab>) {
        tabs.truncate(MAX_SESSION_TABS);
        self.session_tabs = tabs;
    }

    /// Drops entries whose files disappeared. Paths are never used for content.
    pub fn prune_missing(&mut self) {
        self.recent_paths
            .retain(|p| !p.is_empty() && Path::new(p).is_file());
        self.session_tabs
            .retain(|entry| !entry.path.is_empty() && Path::new(&entry.path).is_file());
        self.recent_paths.truncate(self.recent_limit as usize);
        self.session_tabs.truncate(MAX_SESSION_TABS);
    }
}

/// Parses a quoted JSON string and returns the remaining input.
fn parse_json_string(text: &str) -> Option<(String, &str)> {
    let val = text.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = val.char_indices();
    while let Some((index, c)) = chars.next() {
        match c {
            '"' => return Some((out, &val[index + 1..])),
            '\\' => {
                let (_, escaped) = chars.next()?;
                out.push(match escaped {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    other => other,
                });
            }
            other => out.push(other),
        }
    }
    None
}

/// How deep an unknown value may nest before the config is rejected.
///
/// `skip_json_value` recurses once per array or object, and the config is read
/// before the window exists: a pathological file must fail the parse (defaults)
/// rather than overflow the stack and kill Whim before it can show anything.
const MAX_JSON_DEPTH: usize = 32;

/// Skips one JSON value and returns the remaining input.
///
/// Used for keys this version does not know: a newer Whim (or a hand-edited
/// file) can add fields without the older build discarding the whole config.
fn skip_json_value(text: &str) -> Option<&str> {
    skip_json_value_at(text, 0)
}

/// [`skip_json_value`] with the recursion depth carried along.
fn skip_json_value_at(text: &str, depth: usize) -> Option<&str> {
    if depth > MAX_JSON_DEPTH {
        return None;
    }
    let rest = text.trim_start();
    if rest.starts_with('"') {
        return parse_json_string(rest).map(|(_, after)| after);
    }
    if let Some(mut rest) = rest.strip_prefix('[') {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix(']') {
            return Some(after);
        }
        loop {
            rest = skip_json_value_at(rest, depth + 1)?.trim_start();
            if let Some(after) = rest.strip_prefix(']') {
                return Some(after);
            }
            rest = rest.strip_prefix(',')?.trim_start();
        }
    }
    if let Some(mut rest) = rest.strip_prefix('{') {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix('}') {
            return Some(after);
        }
        loop {
            let (_, after) = parse_json_string(rest)?;
            rest = after.trim_start().strip_prefix(':')?;
            rest = skip_json_value_at(rest, depth + 1)?.trim_start();
            if let Some(after) = rest.strip_prefix('}') {
                return Some(after);
            }
            rest = rest.strip_prefix(',')?.trim_start();
        }
    }
    // A number or one of the bare literals, ending at the next delimiter.
    if !(rest.starts_with(|c: char| c == '-' || c.is_ascii_digit())
        || rest.starts_with("true")
        || rest.starts_with("false")
        || rest.starts_with("null"))
    {
        return None;
    }
    let end = rest
        .find(|c: char| c == ',' || c == '}' || c == ']' || c.is_whitespace())
        .unwrap_or(rest.len());
    Some(&rest[end..])
}

/// Parses a non-negative decimal integer and returns the remaining input.
fn parse_u32(text: &str) -> Option<(u32, &str)> {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    if end == 0 {
        return None;
    }
    let value = text[..end].parse().ok()?;
    Some((value, &text[end..]))
}

/// Stable config label for a new-document line ending.
fn eol_label(eol: EolKind) -> &'static str {
    match eol {
        EolKind::Crlf => "crlf",
        EolKind::Cr => "cr",
        _ => "lf",
    }
}

/// Parses a persisted line-ending label; unknown values fall back to LF.
fn eol_from_label(label: &str) -> Option<EolKind> {
    match label.trim().to_ascii_lowercase().as_str() {
        "lf" => Some(EolKind::Lf),
        "crlf" => Some(EolKind::Crlf),
        "cr" => Some(EolKind::Cr),
        _ => None,
    }
}

/// Parses `true` or `false` and returns the remaining input.
fn parse_bool(text: &str) -> Option<(bool, &str)> {
    if let Some(after) = text.strip_prefix("true") {
        Some((true, after))
    } else if let Some(after) = text.strip_prefix("false") {
        Some((false, after))
    } else {
        None
    }
}

/// Parses a non-negative decimal integer (64-bit) and returns the remainder.
fn parse_u64(text: &str) -> Option<(u64, &str)> {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    if end == 0 {
        return None;
    }
    let value = text[..end].parse().ok()?;
    Some((value, &text[end..]))
}

/// Parses a JSON array of strings. Used by recent paths.
fn parse_string_array(mut rest: &str) -> Option<(Vec<String>, &str)> {
    rest = rest.trim_start().strip_prefix('[')?.trim_start();
    let mut out = Vec::new();
    loop {
        if let Some(after) = rest.strip_prefix(']') {
            return Some((out, after));
        }
        if !out.is_empty() {
            rest = rest.trim_start().strip_prefix(',')?.trim_start();
        }
        let (value, after) = parse_json_string(rest)?;
        out.push(value);
        rest = after.trim_start();
    }
}

/// Parses the bounded session array. Fields may appear in any order.
fn parse_session_array(mut rest: &str) -> Option<(Vec<SessionTab>, &str)> {
    rest = rest.trim_start().strip_prefix('[')?.trim_start();
    let mut out = Vec::new();
    loop {
        if let Some(after) = rest.strip_prefix(']') {
            return Some((out, after));
        }
        if !out.is_empty() {
            rest = rest.trim_start().strip_prefix(',')?.trim_start();
        }
        rest = rest.strip_prefix('{')?.trim_start();
        let mut entry = SessionTab::default();
        loop {
            if let Some(after) = rest.strip_prefix('}') {
                rest = after;
                break;
            }
            let (key, after) = parse_json_string(rest)?;
            rest = after.trim_start().strip_prefix(':')?.trim_start();
            match key.as_str() {
                "path" => {
                    let (value, after) = parse_json_string(rest)?;
                    entry.path = value;
                    rest = after;
                }
                "scroll" => {
                    let (value, after) = parse_u64(rest)?;
                    entry.scroll = value;
                    rest = after;
                }
                "caret" => {
                    let (value, after) = parse_u64(rest)?;
                    entry.caret = value;
                    rest = after;
                }
                _ => rest = skip_json_value(rest)?,
            }
            rest = rest.trim_start();
            if let Some(after) = rest.strip_prefix(',') {
                rest = after.trim_start();
            } else if !rest.starts_with('}') {
                return None;
            }
        }
        out.push(entry);
        rest = rest.trim_start();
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
    let mut config = config_dir().map_or_else(Config::default, |d| Config::load_from(&d));
    config.prune_missing();
    config
}

impl Config {
    /// Saves to the OS config dir. Returns an error so the UI can report a
    /// read-only or unavailable preferences directory.
    pub fn save(&self) -> std::io::Result<()> {
        match config_dir() {
            Some(dir) => self.save_to(&dir),
            None => Ok(()),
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
            theme: ThemeMode::Light,
            markdown_margin_h: 44,
            markdown_margin_v: 18,
            ..Config::default()
        };
        cfg.save_to(dir.path()).expect("save test config");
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
            ..Config::default()
        };
        let text = cfg.to_json();
        let parsed = Config::parse(&text).unwrap();
        assert_eq!(parsed, cfg);
        assert_eq!(parsed.default_encoding(), Some(Encoding::ShiftJis));

        // An unrecognized label parses but maps to no Encoding.
        let weird = Config {
            default_encoding: Some("Klingon".to_owned()),
            ..Config::default()
        };
        let parsed = Config::parse(&weird.to_json()).unwrap();
        assert_eq!(parsed.default_encoding(), None);
    }

    #[test]
    fn older_single_field_config_still_loads() {
        let parsed = Config::parse("{\n  \"default_encoding\": null\n}\n").unwrap();
        assert_eq!(parsed, Config::default());
        assert_eq!(parsed.theme, ThemeMode::Dark);

        let parsed = Config::parse("{\"default_encoding\":\"UTF-8\"}").expect("old shape parses");
        assert_eq!(parsed.default_encoding(), Some(Encoding::Utf8));
        assert_eq!(parsed.markdown_margin_h, DEFAULT_MARKDOWN_MARGIN_H);
        assert_eq!(parsed.markdown_margin_v, DEFAULT_MARKDOWN_MARGIN_V);
    }

    #[test]
    fn theme_roundtrips_and_unknown_labels_fall_back() {
        for theme in [ThemeMode::Dark, ThemeMode::Light] {
            let cfg = Config {
                theme,
                ..Config::default()
            };
            assert_eq!(Config::parse(&cfg.to_json()).unwrap().theme, theme);
        }
        let parsed = Config::parse("{\"default_encoding\":null,\"theme\":\"solarized\"}").unwrap();
        assert_eq!(parsed.theme, ThemeMode::Dark);
        assert_eq!(parsed.markdown_margin_h, DEFAULT_MARKDOWN_MARGIN_H);
    }

    #[test]
    fn ui_scale_and_session_toggle_roundtrip_and_clamp() {
        let cfg = Config {
            ui_scale: 125,
            restore_session: false,
            ..Config::default()
        };
        assert_eq!(Config::parse(&cfg.to_json()).unwrap(), cfg);

        let high = Config::parse("{\"ui_scale\":999,\"restore_session\":true}").unwrap();
        assert_eq!(high.ui_scale, MAX_UI_SCALE);
        assert!(high.restore_session);

        let low = Config::parse("{\"ui_scale\":1}").unwrap();
        assert_eq!(low.ui_scale, MIN_UI_SCALE);

        // A config written before these keys existed keeps their defaults.
        let old = Config::parse("{\"default_encoding\":null,\"theme\":\"light\"}").unwrap();
        assert_eq!(old.ui_scale, DEFAULT_UI_SCALE);
        assert!(old.restore_session);

        assert!(Config::parse("{\"restore_session\":7}").is_none());
    }

    #[test]
    fn editor_toggles_roundtrip_and_keep_old_defaults() {
        let cfg = Config {
            word_wrap: false,
            line_numbers: false,
            syntax_highlight: false,
            ..Config::default()
        };
        assert_eq!(Config::parse(&cfg.to_json()).unwrap(), cfg);

        let old = Config::parse("{\"theme\":\"light\"}").unwrap();
        assert!(old.word_wrap, "an older config keeps wrapping on");
        assert!(old.line_numbers);
        assert!(old.syntax_highlight);

        assert!(Config::parse("{\"word_wrap\":7}").is_none());
    }

    #[test]
    fn new_document_defaults_roundtrip_and_fall_back() {
        let cfg = Config {
            new_eol: EolKind::Crlf,
            recent_limit: 3,
            ..Config::default()
        };
        assert_eq!(Config::parse(&cfg.to_json()).unwrap(), cfg);

        let defaults = Config::parse("{}").unwrap();
        assert_eq!(defaults.new_eol, EolKind::Lf);
        assert_eq!(defaults.recent_limit, MAX_RECENT_PATHS as u32);

        let clamped = Config::parse("{\"recent_limit\":99,\"new_eol\":\"crlf\"}").unwrap();
        assert_eq!(clamped.recent_limit, MAX_RECENT_PATHS as u32);
        assert_eq!(clamped.new_eol, EolKind::Crlf);

        // An unknown label falls back instead of rejecting the whole config.
        let unknown = Config::parse("{\"new_eol\":\"klingon\"}").unwrap();
        assert_eq!(unknown.new_eol, EolKind::Lf);
    }

    #[test]
    fn recent_history_honours_the_configured_limit() {
        let mut cfg = Config {
            recent_limit: 2,
            ..Config::default()
        };
        for name in ["a", "b", "c"] {
            cfg.remember_recent(Path::new(name));
        }
        assert_eq!(cfg.recent_paths, vec!["c", "b"]);

        cfg.recent_limit = 0;
        cfg.remember_recent(Path::new("d"));
        assert!(cfg.recent_paths.is_empty(), "0 turns the list off");
    }

    #[test]
    fn markdown_margins_roundtrip_and_clamp() {
        let cfg = Config {
            default_encoding: None,
            markdown_margin_h: 50,
            markdown_margin_v: 70,
            ..Config::default()
        };
        assert_eq!(Config::parse(&cfg.to_json()).unwrap(), cfg);

        let clamped = Config::parse(&format!(
            "{{\"default_encoding\":null,\"markdown_margin_h\":{},\"markdown_margin_v\":999}}",
            MAX_MARKDOWN_MARGIN + 1
        ))
        .unwrap();
        assert_eq!(clamped.markdown_margin_h, MAX_MARKDOWN_MARGIN);
        assert_eq!(clamped.markdown_margin_v, MAX_MARKDOWN_MARGIN);

        let reordered = Config::parse(
            "{\"markdown_margin_v\": 18, \"default_encoding\": \"UTF-8\", \"markdown_margin_h\": 44}",
        )
        .unwrap();
        assert_eq!(reordered.default_encoding(), Some(Encoding::Utf8));
        assert_eq!(reordered.markdown_margin_h, 44);
        assert_eq!(reordered.markdown_margin_v, 18);
    }

    #[test]
    fn recent_and_session_roundtrip_are_bounded() {
        let dir = TempDir::new();
        let a = dir.file("a.txt", b"a");
        let b = dir.file("b.txt", b"b");
        let mut cfg = Config::default();
        cfg.remember_recent(&a);
        cfg.remember_recent(&b);
        cfg.remember_recent(&a);
        assert_eq!(cfg.recent_paths[0], a.to_str().unwrap());
        assert_eq!(cfg.recent_paths.len(), 2);
        cfg.set_session_tabs(vec![SessionTab {
            path: b.to_str().unwrap().to_owned(),
            scroll: 12,
            caret: 7,
        }]);
        let parsed = Config::parse(&cfg.to_json()).unwrap();
        assert_eq!(parsed.recent_paths, cfg.recent_paths);
        assert_eq!(parsed.session_tabs, cfg.session_tabs);

        let many = (0..MAX_SESSION_TABS + 5)
            .map(|i| SessionTab {
                path: format!("p{i}"),
                scroll: i as u64,
                caret: 0,
            })
            .collect();
        cfg.set_session_tabs(many);
        assert_eq!(cfg.session_tabs.len(), MAX_SESSION_TABS);
        assert_eq!(cfg.session_tabs[MAX_SESSION_TABS - 1].scroll, 19);
    }

    #[test]
    fn prune_missing_drops_vanished_files() {
        let dir = TempDir::new();
        let a = dir.file("a.txt", b"a");
        let mut cfg = Config::default();
        cfg.remember_recent(&a);
        cfg.recent_paths.push("definitely/missing".to_owned());
        cfg.session_tabs.push(SessionTab {
            path: a.to_str().unwrap().to_owned(),
            ..SessionTab::default()
        });
        cfg.session_tabs.push(SessionTab {
            path: "definitely/missing".to_owned(),
            ..SessionTab::default()
        });
        cfg.prune_missing();
        assert_eq!(cfg.recent_paths.len(), 1);
        assert_eq!(cfg.session_tabs.len(), 1);
    }

    #[test]
    fn unknown_keys_are_skipped_instead_of_resetting_preferences() {
        let parsed = Config::parse(
            "{\"future_flag\":true,\"theme\":\"light\",\
             \"future_list\":[1,\"two\",{\"nested\":null},[]],\
             \"future_object\":{\"a\":-2.5},\"markdown_margin_h\":44}",
        )
        .expect("a newer config still parses");
        assert_eq!(parsed.theme, ThemeMode::Light);
        assert_eq!(parsed.markdown_margin_h, 44);
        assert_eq!(parsed.markdown_margin_v, DEFAULT_MARKDOWN_MARGIN_V);

        // Unknown keys inside a session entry are skipped too.
        let parsed = Config::parse(
            "{\"session_tabs\":[{\"path\":\"a.txt\",\"scroll\":3,\"caret\":1,\
              \"preview\":0.5,\"tags\":[\"x\"]}]}",
        )
        .expect("session entries tolerate new fields");
        assert_eq!(parsed.session_tabs.len(), 1);
        assert_eq!(parsed.session_tabs[0].path, "a.txt");
        assert_eq!(parsed.session_tabs[0].scroll, 3);

        // Skipping values must not turn broken JSON into a valid config.
        assert!(Config::parse("{\"future\":}").is_none());
        assert!(Config::parse("{\"future\":[1,}").is_none());
        assert!(Config::parse("{\"future\":nope}").is_none());
    }

    #[test]
    fn deeply_nested_unknown_values_are_rejected_not_fatal() {
        // A corrupted or hostile config must fail the parse instead of
        // overflowing the stack while the app is still starting.
        let depth = 100_000;
        let arrays = format!("{{\"future\":{}{}}}", "[".repeat(depth), "]".repeat(depth));
        assert!(Config::parse(&arrays).is_none(), "deep arrays are rejected");

        let objects = format!(
            "{{\"future\":{}{}}}",
            "{\"a\":".repeat(depth),
            "}".repeat(depth)
        );
        assert!(
            Config::parse(&objects).is_none(),
            "deep objects are rejected"
        );

        // Ordinary nesting still works and the known keys around it survive.
        let shallow = Config::parse("{\"future\":[[{\"a\":[1,2]}],true],\"theme\":\"light\"}")
            .expect("shallow unknown value parses");
        assert_eq!(shallow.theme, ThemeMode::Light);
    }

    #[test]
    fn saving_replaces_the_config_atomically() {
        let dir = TempDir::new();
        let first = Config {
            theme: ThemeMode::Light,
            ..Config::default()
        };
        first.save_to(dir.path()).expect("first save");

        let second = Config {
            theme: ThemeMode::Dark,
            ui_scale: 125,
            ..Config::default()
        };
        second.save_to(dir.path()).expect("overwrite");
        assert_eq!(Config::load_from(dir.path()), second);

        let names: Vec<String> = std::fs::read_dir(dir.path())
            .expect("read dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(
            names,
            vec!["config.json".to_owned()],
            "the temp file is renamed over the config, never left behind"
        );
    }

    #[test]
    fn a_leftover_temp_file_does_not_replace_the_saved_config() {
        let dir = TempDir::new();
        let cfg = Config {
            theme: ThemeMode::Light,
            markdown_margin_h: 50,
            ..Config::default()
        };
        cfg.save_to(dir.path()).expect("save");

        // A crash mid-write leaves a partial temp file next to a good config.
        std::fs::write(dir.path().join("config.json.tmp"), "{\"theme\":").expect("partial temp");
        assert_eq!(
            Config::load_from(dir.path()),
            cfg,
            "the config, not the in-flight temp, is what is read"
        );

        cfg.save_to(dir.path()).expect("save again");
        assert_eq!(Config::load_from(dir.path()), cfg);
        assert!(!dir.path().join("config.json.tmp").exists());
    }

    #[test]
    fn a_failed_replace_removes_the_temp_file() {
        let dir = TempDir::new();
        // A directory where the config belongs makes the replace fail.
        std::fs::create_dir(dir.path().join("config.json")).expect("blocking dir");
        assert!(
            Config::default().save_to(dir.path()).is_err(),
            "the failure is reported to the caller"
        );
        assert!(
            !dir.path().join("config.json.tmp").exists(),
            "no temp file is left behind"
        );
    }

    #[test]
    fn garbage_is_ignored() {
        assert!(Config::parse("not json").is_none());
        assert!(Config::parse("").is_none());
        assert!(Config::parse("{\"default_encoding\":\"unterminated}").is_none());
        assert!(Config::parse("{\"default_encoding\":null,\"markdown_margin_h\":oops}").is_none());
    }
}
