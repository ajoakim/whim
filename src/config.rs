//! User preferences persisted between sessions (ENC-02).
//!
//! Stored as JSON at `<config>/whim/config.json` (Windows `%APPDATA%`, macOS
//! `~/Library/Application Support`, Linux `$XDG_CONFIG_HOME` or `~/.config`).
//! Config is best-effort: a missing or unreadable file yields defaults, and
//! save errors are returned so the UI can report them without failing. Writes
//! go through a temp file and an atomic rename, and unknown keys are skipped, so
//! neither a crash mid-write nor a config written by a newer Whim can silently
//! reset every preference. The JSON shape is small (an optional encoding label,
//! the appearance mode (dark, light or auto), the interface scale and editor font size, the session
//! toggle, the new-document defaults, the Markdown margins and text style, recent paths,
//! last-session tabs and per-file encoding choices), so it is parsed and written
//! by hand — no serde dependency, keeping the binary footprint lean.

use crate::encoding::Encoding;
use crate::source::EolKind;
use crate::theme::{CodeTheme, ThemeMode};
use std::path::Path;
use std::path::PathBuf;

/// Default left/right padding for rendered Markdown, in logical pixels.
pub const DEFAULT_MARKDOWN_MARGIN_H: u32 = 32;
/// Default top/bottom padding for rendered Markdown, in logical pixels.
pub const DEFAULT_MARKDOWN_MARGIN_V: u32 = 24;
/// Upper bound keeps a hostile config from squeezing the preview away entirely.
pub const MAX_MARKDOWN_MARGIN: u32 = 120;
/// Default body text size for rendered Markdown, in points. Headings scale from it.
pub const DEFAULT_MARKDOWN_BODY_SIZE: u32 = 14;
/// Bounds keep a hostile config from producing unreadable or oversized text.
pub const MIN_MARKDOWN_BODY_SIZE: u32 = 10;
pub const MAX_MARKDOWN_BODY_SIZE: u32 = 26;
/// Default widest text column for rendered Markdown, in logical pixels.
/// 0 means the text fills the window, which is how Whim drew it before.
pub const DEFAULT_MARKDOWN_CONTENT_WIDTH: u32 = 0;
/// A very wide window should not stretch a line across the whole screen, but
/// the cap still leaves room for a 4K window at 100%.
pub const MAX_MARKDOWN_CONTENT_WIDTH: u32 = 1600;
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
/// Editor font size is a point size. The bounds keep a hostile config usable.
pub const DEFAULT_EDITOR_FONT_SIZE: u32 = 13;
pub const MIN_EDITOR_FONT_SIZE: u32 = 8;
pub const MAX_EDITOR_FONT_SIZE: u32 = 32;
/// Per-file encoding choices are a convenience, so they are bounded and pruned.
pub const MAX_ENCODING_OVERRIDES: usize = 64;

/// One file-backed tab remembered across a clean exit. Paths only: never content.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SessionTab {
    pub path: String,
    pub scroll: u64,
    pub caret: u64,
}

/// A codec the user picked for one path with "Re-interpret as".
/// Stored as the stable encoding label so the file stays readable by hand.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct EncodingOverride {
    pub path: String,
    pub encoding: String,
    /// Size and first bytes of the file when the choice was made (see
    /// [`Config::encoding_override_for_stamp`]). `None` in entries written by an
    /// older build, so a rename is remembered only from then on.
    pub stamp: Option<String>,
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
    /// Point size of the editor text (see [`MIN_EDITOR_FONT_SIZE`]).
    pub editor_font_size: u32,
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
    /// Body text size in rendered Markdown, in points (see
    /// [`MIN_MARKDOWN_BODY_SIZE`]). Headings scale from it.
    pub markdown_body_size: u32,
    /// Widest text column in rendered Markdown, in logical pixels; 0 fills the
    /// window.
    pub markdown_content_width: u32,
    /// Code block colors for a light interface.
    pub markdown_code_light: CodeTheme,
    /// Code block colors for a dark interface.
    pub markdown_code_dark: CodeTheme,
    /// Most-recently-opened files, newest first.
    pub recent_paths: Vec<String>,
    /// Last clean session's file-backed tabs, in tab order.
    pub session_tabs: Vec<SessionTab>,
    /// Codecs chosen per path, newest first (see [`MAX_ENCODING_OVERRIDES`]).
    pub encoding_overrides: Vec<EncodingOverride>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            default_encoding: None,
            theme: ThemeMode::Auto,
            ui_scale: DEFAULT_UI_SCALE,
            editor_font_size: DEFAULT_EDITOR_FONT_SIZE,
            word_wrap: true,
            line_numbers: true,
            syntax_highlight: true,
            restore_session: true,
            new_eol: EolKind::Lf,
            recent_limit: MAX_RECENT_PATHS as u32,
            markdown_margin_h: DEFAULT_MARKDOWN_MARGIN_H,
            markdown_margin_v: DEFAULT_MARKDOWN_MARGIN_V,
            markdown_body_size: DEFAULT_MARKDOWN_BODY_SIZE,
            markdown_content_width: DEFAULT_MARKDOWN_CONTENT_WIDTH,
            markdown_code_light: CodeTheme::default(),
            markdown_code_dark: CodeTheme::default(),
            recent_paths: Vec::new(),
            session_tabs: Vec::new(),
            encoding_overrides: Vec::new(),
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
        let overrides = self
            .encoding_overrides
            .iter()
            .map(|entry| match &entry.stamp {
                Some(stamp) => format!(
                    "{{\"path\": {}, \"encoding\": {}, \"stamp\": {}}}",
                    json_escape(&entry.path),
                    json_escape(&entry.encoding),
                    json_escape(stamp)
                ),
                None => format!(
                    "{{\"path\": {}, \"encoding\": {}}}",
                    json_escape(&entry.path),
                    json_escape(&entry.encoding)
                ),
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "{{\n  \"default_encoding\": {default_encoding},\n  \"theme\": \"{}\",\n  \"ui_scale\": {},\n  \"editor_font_size\": {},\n  \"word_wrap\": {},\n  \"line_numbers\": {},\n  \"syntax_highlight\": {},\n  \"restore_session\": {},\n  \"new_eol\": \"{}\",\n  \"recent_limit\": {},\n  \"markdown_margin_h\": {},\n  \"markdown_margin_v\": {},\n  \"markdown_body_size\": {body},\n  \"markdown_content_width\": {width},\n  \"markdown_code_light\": \"{}\",\n  \"markdown_code_dark\": \"{}\",\n  \"recent_paths\": [{}],\n  \"session_tabs\": [{}],\n  \"encoding_overrides\": [{}]\n}}\n",
            self.theme.label(),
            self.ui_scale,
            self.editor_font_size,
            self.word_wrap,
            self.line_numbers,
            self.syntax_highlight,
            self.restore_session,
            eol_label(self.new_eol),
            self.recent_limit,
            self.markdown_margin_h,
            self.markdown_margin_v,
            self.markdown_code_light.label(),
            self.markdown_code_dark.label(),
            recent,
            session,
            overrides,
            body = self.markdown_body_size,
            width = self.markdown_content_width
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
                "editor_font_size" => {
                    let (value, after) = parse_u32(rest)?;
                    config.editor_font_size =
                        value.clamp(MIN_EDITOR_FONT_SIZE, MAX_EDITOR_FONT_SIZE);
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
                "markdown_body_size" => {
                    let (value, after) = parse_u32(rest)?;
                    config.markdown_body_size =
                        value.clamp(MIN_MARKDOWN_BODY_SIZE, MAX_MARKDOWN_BODY_SIZE);
                    rest = after;
                }
                "markdown_content_width" => {
                    let (value, after) = parse_u32(rest)?;
                    config.markdown_content_width = value.min(MAX_MARKDOWN_CONTENT_WIDTH);
                    rest = after;
                }
                "markdown_code_light" => {
                    let (label, after) = parse_json_string(rest)?;
                    config.markdown_code_light = CodeTheme::from_label(&label).unwrap_or_default();
                    rest = after;
                }
                "markdown_code_dark" => {
                    let (label, after) = parse_json_string(rest)?;
                    config.markdown_code_dark = CodeTheme::from_label(&label).unwrap_or_default();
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
                "encoding_overrides" => {
                    let (mut values, after) = parse_encoding_overrides(rest)?;
                    // An empty path cannot be matched to a file, so drop it here
                    // instead of letting it take a bounded slot.
                    values.retain(|entry| !entry.path.is_empty());
                    values.truncate(MAX_ENCODING_OVERRIDES);
                    config.encoding_overrides = values;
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

    /// The codec the user chose for `path`, if one is remembered.
    /// An unknown stored label maps to `None`, like an unset entry.
    pub fn encoding_override(&self, path: &Path) -> Option<Encoding> {
        let text = path.to_str()?;
        self.encoding_overrides
            .iter()
            .find(|entry| entry.path == text)
            .and_then(|entry| Encoding::from_label(&entry.encoding))
    }

    /// The codec chosen for a file that now lives under another name, matched by
    /// its size and first bytes. A renamed or copied file keeps its codec.
    pub fn encoding_override_for_stamp(&self, stamp: &str) -> Option<Encoding> {
        self.encoding_overrides
            .iter()
            .find(|entry| entry.stamp.as_deref() == Some(stamp))
            .and_then(|entry| Encoding::from_label(&entry.encoding))
    }

    /// Remembers the codec chosen for `path`, or forgets it when `encoding` is
    /// `None`. The entry moves to the front and the list stays bounded.
    pub fn set_encoding_override(&mut self, path: &Path, encoding: Option<Encoding>) {
        self.set_encoding_override_stamped(path, encoding, None);
    }

    /// [`set_encoding_override`](Self::set_encoding_override), plus a content
    /// stamp so the choice survives a rename.
    pub fn set_encoding_override_stamped(
        &mut self,
        path: &Path,
        encoding: Option<Encoding>,
        stamp: Option<String>,
    ) {
        let Some(text) = path.to_str() else {
            return;
        };
        self.encoding_overrides.retain(|entry| entry.path != text);
        let Some(encoding) = encoding else {
            return;
        };
        self.encoding_overrides.insert(
            0,
            EncodingOverride {
                path: text.to_owned(),
                encoding: encoding.label().to_owned(),
                stamp,
            },
        );
        self.encoding_overrides.truncate(MAX_ENCODING_OVERRIDES);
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
        self.encoding_overrides
            .retain(|entry| !entry.path.is_empty() && Path::new(&entry.path).is_file());
        self.encoding_overrides.truncate(MAX_ENCODING_OVERRIDES);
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

/// Parses the bounded per-file encoding array. Fields may appear in any order
/// and unknown keys are skipped, so a newer Whim's extra fields are tolerated.
fn parse_encoding_overrides(mut rest: &str) -> Option<(Vec<EncodingOverride>, &str)> {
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
        let mut entry = EncodingOverride::default();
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
                "encoding" => {
                    let (value, after) = parse_json_string(rest)?;
                    entry.encoding = value;
                    rest = after;
                }
                "stamp" => {
                    let (value, after) = parse_json_string(rest)?;
                    entry.stamp = Some(value);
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
        assert_eq!(
            parsed.theme,
            ThemeMode::Auto,
            "a config from before themes existed matches the OS"
        );

        let parsed = Config::parse("{\"default_encoding\":\"UTF-8\"}").expect("old shape parses");
        assert_eq!(parsed.default_encoding(), Some(Encoding::Utf8));
        assert_eq!(parsed.markdown_margin_h, DEFAULT_MARKDOWN_MARGIN_H);
        assert_eq!(parsed.markdown_margin_v, DEFAULT_MARKDOWN_MARGIN_V);
    }

    #[test]
    fn theme_roundtrips_and_unknown_labels_fall_back() {
        assert_eq!(
            Config::default().theme,
            ThemeMode::Auto,
            "a new install matches the OS"
        );
        for theme in [ThemeMode::Dark, ThemeMode::Light, ThemeMode::Auto] {
            let cfg = Config {
                theme,
                ..Config::default()
            };
            assert_eq!(Config::parse(&cfg.to_json()).unwrap().theme, theme);
        }
        // A saved explicit choice is kept exactly as it is.
        assert_eq!(
            Config::parse("{\"theme\":\"dark\"}").unwrap().theme,
            ThemeMode::Dark
        );
        assert_eq!(
            Config::parse("{\"theme\":\"light\"}").unwrap().theme,
            ThemeMode::Light
        );
        let parsed = Config::parse("{\"default_encoding\":null,\"theme\":\"solarized\"}").unwrap();
        assert_eq!(
            parsed.theme,
            ThemeMode::Auto,
            "an unknown label uses the default"
        );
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
    fn markdown_style_roundtrips_and_clamps() {
        let cfg = Config {
            markdown_body_size: 18,
            markdown_content_width: 720,
            markdown_code_light: CodeTheme::Solarized,
            markdown_code_dark: CodeTheme::Ocean,
            ..Config::default()
        };
        assert_eq!(Config::parse(&cfg.to_json()).unwrap(), cfg);

        let clamped =
            Config::parse("{\"markdown_body_size\":99,\"markdown_content_width\":99999}").unwrap();
        assert_eq!(clamped.markdown_body_size, MAX_MARKDOWN_BODY_SIZE);
        assert_eq!(clamped.markdown_content_width, MAX_MARKDOWN_CONTENT_WIDTH);
        let small = Config::parse("{\"markdown_body_size\":1}").unwrap();
        assert_eq!(small.markdown_body_size, MIN_MARKDOWN_BODY_SIZE);

        // An unknown code theme label falls back instead of rejecting the file.
        let unknown =
            Config::parse("{\"markdown_code_light\":\"klingon\",\"markdown_code_dark\":\"ocean\"}")
                .unwrap();
        assert_eq!(unknown.markdown_code_light, CodeTheme::Whim);
        assert_eq!(unknown.markdown_code_dark, CodeTheme::Ocean);

        // A config written before these keys existed keeps the shipped look.
        let old = Config::parse("{\"theme\":\"light\"}").unwrap();
        assert_eq!(old.markdown_body_size, DEFAULT_MARKDOWN_BODY_SIZE);
        assert_eq!(
            old.markdown_content_width, DEFAULT_MARKDOWN_CONTENT_WIDTH,
            "the text still fills the window on an old config"
        );
        assert_eq!(old.markdown_code_light, CodeTheme::Whim);
        assert_eq!(old.markdown_code_dark, CodeTheme::Whim);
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
    fn an_encoding_choice_survives_a_rename() {
        let mut cfg = Config::default();
        let path = Path::new("notes.csv");
        cfg.set_encoding_override_stamped(path, Some(Encoding::Utf16Le), Some("40:1a2b".into()));
        let json = cfg.to_json();
        assert!(json.contains("\"stamp\": \"40:1a2b\""), "{json}");
        let back = Config::parse(&json).expect("parse");
        assert_eq!(back.encoding_override(path), Some(Encoding::Utf16Le));
        assert_eq!(
            back.encoding_override_for_stamp("40:1a2b"),
            Some(Encoding::Utf16Le),
            "the same bytes under another name keep the choice"
        );
        assert_eq!(back.encoding_override_for_stamp("40:ffff"), None);

        // An entry written before stamps existed still loads and matches by path.
        let old = Config::parse(
            "{\"encoding_overrides\": [{\"path\": \"a.csv\", \"encoding\": \"UTF-16 LE\"}]}",
        )
        .expect("parse old entry");
        assert!(old.encoding_overrides[0].stamp.is_none());
        assert_eq!(
            old.encoding_override(Path::new("a.csv")),
            Some(Encoding::Utf16Le)
        );
    }

    #[test]
    fn garbage_is_ignored() {
        assert!(Config::parse("not json").is_none());
        assert!(Config::parse("").is_none());
        assert!(Config::parse("{\"default_encoding\":\"unterminated}").is_none());
        assert!(Config::parse("{\"default_encoding\":null,\"markdown_margin_h\":oops}").is_none());
    }

    #[test]
    fn editor_font_size_roundtrips_and_clamps() {
        let cfg = Config {
            editor_font_size: 20,
            ..Config::default()
        };
        assert_eq!(Config::parse(&cfg.to_json()).unwrap(), cfg);
        assert_eq!(Config::default().editor_font_size, DEFAULT_EDITOR_FONT_SIZE);

        let high = Config::parse("{\"editor_font_size\":999}").unwrap();
        assert_eq!(high.editor_font_size, MAX_EDITOR_FONT_SIZE);
        let low = Config::parse("{\"editor_font_size\":1}").unwrap();
        assert_eq!(low.editor_font_size, MIN_EDITOR_FONT_SIZE);
        assert!(Config::parse("{\"editor_font_size\":7.5}").is_none());

        // A config written before the key existed keeps the shipped size.
        let old = Config::parse("{\"theme\":\"light\"}").unwrap();
        assert_eq!(old.editor_font_size, DEFAULT_EDITOR_FONT_SIZE);
    }

    #[test]
    fn encoding_override_roundtrips_and_finds_by_path() {
        let dir = TempDir::new();
        let a = dir.file("a.csv", b"a");
        let mut cfg = Config::default();
        cfg.set_encoding_override(&a, Some(Encoding::Utf16Le));
        assert_eq!(cfg.encoding_override(&a), Some(Encoding::Utf16Le));
        assert_eq!(
            cfg.encoding_override(Path::new("missing.csv")),
            None,
            "an unremembered path has no override"
        );

        cfg.save_to(dir.path()).expect("save test config");
        let loaded = Config::load_from(dir.path());
        assert_eq!(loaded.encoding_override(&a), Some(Encoding::Utf16Le));
        assert_eq!(loaded.encoding_overrides[0].encoding, "UTF-16 LE");
    }

    #[test]
    fn setting_an_override_moves_it_to_the_front_and_none_removes_it() {
        let dir = TempDir::new();
        let a = dir.file("a.csv", b"a");
        let b = dir.file("b.csv", b"b");
        let mut cfg = Config::default();
        cfg.set_encoding_override(&a, Some(Encoding::Utf16Le));
        cfg.set_encoding_override(&b, Some(Encoding::ShiftJis));
        assert_eq!(cfg.encoding_overrides[0].path, b.to_str().unwrap());
        assert_eq!(cfg.encoding_overrides[1].path, a.to_str().unwrap());

        // Setting the same path again replaces the entry, newest first.
        cfg.set_encoding_override(&a, Some(Encoding::Utf8));
        assert_eq!(cfg.encoding_overrides.len(), 2);
        assert_eq!(cfg.encoding_override(&a), Some(Encoding::Utf8));

        cfg.set_encoding_override(&a, None);
        assert_eq!(cfg.encoding_override(&a), None);
        assert_eq!(cfg.encoding_overrides.len(), 1);
    }

    #[test]
    fn encoding_overrides_are_bounded_and_pruned() {
        let dir = TempDir::new();
        let mut cfg = Config::default();
        let paths: Vec<PathBuf> = (0..MAX_ENCODING_OVERRIDES + 5)
            .map(|i| dir.file(&format!("f{i}.txt"), b"x"))
            .collect();
        for path in &paths {
            cfg.set_encoding_override(path, Some(Encoding::Utf8));
        }
        assert_eq!(cfg.encoding_overrides.len(), MAX_ENCODING_OVERRIDES);
        assert_eq!(
            cfg.encoding_overrides[0].path,
            paths[MAX_ENCODING_OVERRIDES + 4].to_str().unwrap()
        );
        assert_eq!(
            cfg.encoding_override(&paths[0]),
            None,
            "the oldest entry fell off the end"
        );

        cfg.encoding_overrides.push(EncodingOverride {
            path: "definitely/missing.csv".to_owned(),
            encoding: "UTF-8".to_owned(),
            stamp: None,
        });
        cfg.prune_missing();
        assert!(
            cfg.encoding_overrides
                .iter()
                .all(|entry| Path::new(&entry.path).is_file()),
            "a vanished file no longer holds a slot"
        );
    }

    #[test]
    fn encoding_overrides_tolerate_old_and_hostile_shapes() {
        // An old config has no such key: the list starts empty.
        let old = Config::parse("{\"theme\":\"light\"}").unwrap();
        assert!(old.encoding_overrides.is_empty());

        // Unknown keys inside an entry are skipped, order does not matter.
        let parsed = Config::parse(
            "{\"encoding_overrides\":[{\"encoding\":\"Shift-JIS\",\"future\":true,\"path\":\"a.txt\"}]}",
        )
        .expect("newer entry fields parse");
        assert_eq!(parsed.encoding_overrides.len(), 1);
        assert_eq!(parsed.encoding_overrides[0].path, "a.txt");
        assert_eq!(
            parsed.encoding_override(Path::new("a.txt")),
            Some(Encoding::ShiftJis)
        );

        // An empty path is dropped; an unknown label simply matches nothing.
        let parsed = Config::parse(
            "{\"encoding_overrides\":[{\"path\":\"\",\"encoding\":\"UTF-8\"},\
              {\"path\":\"b.txt\",\"encoding\":\"Klingon\"}]}",
        )
        .expect("odd entries parse");
        assert_eq!(parsed.encoding_overrides.len(), 1);
        assert_eq!(parsed.encoding_override(Path::new("b.txt")), None);

        // Broken JSON still rejects the whole config instead of guessing.
        assert!(Config::parse("{\"encoding_overrides\":[{\"path\":}]}").is_none());
        assert!(Config::parse("{\"encoding_overrides\":[1]}").is_none());
        assert!(Config::parse("{\"encoding_overrides\":\"a.txt\"}").is_none());
    }
}
