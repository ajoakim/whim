//! Viewport syntax highlighting (VIEW-03/04/05, SRCH-06 support).
//!
//! This module is compiled only with the optional `syntax` feature. It loads
//! syntect's bundled syntaxes and one theme lazily, highlights one line at a
//! time, and keeps the `ParseState`/`HighlightState` across consecutive lines so
//! multi-line strings and comments work while scrolling. A checkpoint is copied
//! every [`CHECKPOINT_LINES`] lines; callers can inspect the count in tests, and
//! the state is deliberately never serialized or written to disk.
//!
//! The highlighter is viewport-oriented: [`Highlighter::spans_for_line`] takes
//! one decoded display line, and [`highlight_block`] caps a Markdown fence at
//! [`MAX_BLOCK_LINES`] / [`MAX_BLOCK_BYTES`]. No API here reads a file or asks
//! syntect to parse more than the text it was handed.

use crate::theme;
use eframe::egui::Color32;
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use syntect::easy::HighlightLines;
use syntect::highlighting::{HighlightState, Theme, ThemeSet};
use syntect::parsing::{ParseState, SyntaxReference, SyntaxSet};

/// Files above this size are not highlighted in the source view. The threshold
/// is intentionally far above normal source files but far below the multi-GB
/// logs Whim is built for.
pub const MAX_HIGHLIGHT_BYTES: u64 = 16 * 1024 * 1024;
/// A single display line above this many characters is painted plain; a syntax
/// pass over a 2 GB single-line file would defeat the viewport model.
pub const MAX_LINE_CHARS: usize = 20_000;
/// Copy the parser state this often so a future incremental editor can resume
/// near a viewport instead of from the start of the file.
pub const CHECKPOINT_LINES: u64 = 256;
/// A Markdown fence is highlighted as one static block, so cap both dimensions.
pub const MAX_BLOCK_LINES: usize = 2_000;
pub const MAX_BLOCK_BYTES: usize = 256 * 1024;

/// True when a source file is small enough for viewport highlighting. The
/// caller still only parses visible lines; this is the whole-file off-switch.
pub fn file_size_allowed(len: u64) -> bool {
    len <= MAX_HIGHLIGHT_BYTES
}

/// One colored byte range in the text handed to the highlighter. Ranges are
/// UTF-8 byte offsets, matching syntect's `(Style, &str)` chunks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StyledSpan {
    pub start: usize,
    pub end: usize,
    pub color: Color32,
}

impl StyledSpan {
    pub fn new(start: usize, end: usize, color: Color32) -> Self {
        Self { start, end, color }
    }
}

fn syntaxes() -> &'static SyntaxSet {
    static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();
    SYNTAXES.get_or_init(SyntaxSet::load_defaults_newlines)
}

/// Loads one bundled theme, falling back to a related bundled theme and then
/// to the first available theme. Whim never loads user theme files.
fn load_theme(preferred: &str, fallback: &str) -> Theme {
    let themes = ThemeSet::load_defaults();
    themes
        .themes
        .get(preferred)
        .or_else(|| themes.themes.get(fallback))
        .or_else(|| themes.themes.values().next())
        .cloned()
        .unwrap_or_default()
}

fn theme_for(mode: theme::ThemeMode) -> &'static Theme {
    static DARK: OnceLock<Theme> = OnceLock::new();
    static LIGHT: OnceLock<Theme> = OnceLock::new();
    match mode {
        theme::ThemeMode::Dark => {
            DARK.get_or_init(|| load_theme("base16-ocean.dark", "Solarized (dark)"))
        }
        theme::ThemeMode::Light => {
            LIGHT.get_or_init(|| load_theme("InspiredGitHub", "base16-ocean.light"))
        }
    }
}

fn theme() -> &'static Theme {
    theme_for(theme::mode())
}

/// Theme foregrounds are chosen by syntect for general use; a few (for
/// example InspiredGitHub's teal constants) fall below 4.5:1 on a light code
/// block. Darken just those colors, preserving the hue, so light-mode source
/// and fenced code remain readable. Dark mode keeps syntect's exact colors.
fn readable_on_light(mut color: Color32) -> Color32 {
    let background = theme::palette_for(theme::ThemeMode::Light).secondary;
    let mut factor = 1.0f32;
    while theme::contrast_ratio(color, background) < 4.5 && factor > 0.08 {
        factor -= 0.07;
        color = Color32::from_rgb(
            (f32::from(color.r()) * factor).round() as u8,
            (f32::from(color.g()) * factor).round() as u8,
            (f32::from(color.b()) * factor).round() as u8,
        );
    }
    color
}

fn color_of(style: syntect::highlighting::Style, mode: theme::ThemeMode) -> Color32 {
    let color = Color32::from_rgb(style.foreground.r, style.foreground.g, style.foreground.b);
    match mode {
        theme::ThemeMode::Dark => color,
        theme::ThemeMode::Light => readable_on_light(color),
    }
}

fn plain(text: &str, mode: theme::ThemeMode) -> Vec<StyledSpan> {
    if text.is_empty() {
        Vec::new()
    } else {
        vec![StyledSpan::new(
            0,
            text.len(),
            theme::palette_for(mode).text,
        )]
    }
}

/// Canonical extension/token used by syntect for a path. Returns `None` for
/// extensionless files and known binary/rendered formats that should stay plain.
pub fn language_for_path(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let lang = match ext.as_str() {
        "rs" => "rs",
        "toml" => "toml",
        "json" | "jsonc" => "json",
        "js" | "mjs" | "cjs" => "js",
        "jsx" => "jsx",
        "ts" | "mts" | "cts" => "ts",
        "tsx" => "tsx",
        "py" | "pyw" => "py",
        "md" | "markdown" | "mdown" => "md",
        "c" => "c",
        "h" => "h",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => "cpp",
        "css" => "css",
        "scss" => "scss",
        "html" | "htm" => "html",
        "xml" | "svg" => "xml",
        "yml" | "yaml" => "yaml",
        "sh" | "bash" | "zsh" => "sh",
        "go" => "go",
        "java" => "java",
        "rb" => "rb",
        "php" => "php",
        "sql" => "sql",
        "ini" | "cfg" | "conf" => "ini",
        "cs" => "cs",
        "kt" | "kts" => "kt",
        "swift" => "swift",
        "lua" => "lua",
        "r" => "r",
        "pl" => "pl",
        "dockerfile" => "dockerfile",
        _ => return None,
    };
    Some(lang)
}

fn syntax_for_language(language: &str) -> Option<&'static SyntaxReference> {
    let set = syntaxes();
    let token = language.trim().trim_matches('{').trim_matches('}');
    if token.is_empty() {
        return None;
    }
    // Fence labels are author-written: accept the extension, a token, or a
    // human name ("Rust", "JavaScript") without ever loading user syntax files.
    set.find_syntax_by_token(token)
        .or_else(|| set.find_syntax_by_extension(token))
        .or_else(|| set.find_syntax_by_name(token))
}

/// One parser instance for a language. Consecutive `spans_for_line` calls share
/// state; a jump starts a fresh state rather than pretending stale state applies.
pub struct Highlighter {
    syntax: &'static SyntaxReference,
    theme: &'static Theme,
    mode: theme::ThemeMode,
    next_line: u64,
    state: Option<(HighlightState, ParseState)>,
    checkpoints: BTreeMap<u64, (HighlightState, ParseState)>,
    cache: BTreeMap<u64, (u64, Vec<StyledSpan>)>,
}

impl Highlighter {
    pub fn for_language(language: &str) -> Option<Self> {
        Self::for_language_in(language, theme::mode())
    }

    /// Builds a highlighter for an explicit appearance. Tests use this to
    /// inspect light-mode spans without changing the process theme.
    pub fn for_language_in(language: &str, mode: theme::ThemeMode) -> Option<Self> {
        let syntax = syntax_for_language(language)?;
        Some(Self {
            syntax,
            theme: theme_for(mode),
            mode,
            next_line: 0,
            state: None,
            checkpoints: BTreeMap::new(),
            cache: BTreeMap::new(),
        })
    }

    pub fn for_path(path: &Path) -> Option<Self> {
        Self::for_language(language_for_path(path)?)
    }

    pub fn language(&self) -> &'static str {
        self.syntax.name.as_str()
    }

    /// Number of copied parser checkpoints. Exposed for the checkpoint test and
    /// future incremental-edit support; it is not user-facing state.
    pub fn checkpoint_count(&self) -> usize {
        self.checkpoints.len()
    }

    fn new_lines(&self) -> HighlightLines<'static> {
        match &self.state {
            Some((highlight, parse)) => {
                HighlightLines::from_state(self.theme, highlight.clone(), parse.clone())
            }
            None => HighlightLines::new(self.syntax, self.theme),
        }
    }

    /// Highlight one decoded display line. Byte offsets in the returned spans
    /// refer to `text`; the line number must be the document line (zero-based).
    pub fn spans_for_line(&mut self, line_no: u64, text: &str) -> Vec<StyledSpan> {
        if text.is_empty() {
            return Vec::new();
        }
        if text.chars().count() > MAX_LINE_CHARS {
            return plain(text, self.mode);
        }

        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        let text_hash = hasher.finish();
        if let Some((hash, spans)) = self.cache.get(&line_no)
            && *hash == text_hash
        {
            return spans.clone();
        }

        // A non-consecutive line cannot be safely resumed: the text between the
        // old state and this line is not available. Start a fresh state, which
        // still colors the line's local syntax, and let the next lines resume.
        if self.next_line != line_no {
            self.state = None;
        }

        let mut highlighter = self.new_lines();
        let ranges = match highlighter.highlight_line(text, syntaxes()) {
            Ok(ranges) => ranges,
            Err(_) => {
                self.state = None;
                return plain(text, self.mode);
            }
        };

        let mut spans = Vec::with_capacity(ranges.len());
        let mut offset = 0usize;
        for (style, chunk) in ranges {
            let end = offset.saturating_add(chunk.len()).min(text.len());
            if end > offset {
                spans.push(StyledSpan::new(offset, end, color_of(style, self.mode)));
            }
            offset = end;
        }
        if spans.is_empty() {
            spans = plain(text, self.mode);
        }

        let state = highlighter.state();
        self.next_line = line_no.saturating_add(1);
        self.state = Some(state.clone());
        if line_no.is_multiple_of(CHECKPOINT_LINES) {
            self.checkpoints.insert(line_no, state);
            // Bound the side buffer even for a very long editing session.
            const MAX_CHECKPOINTS: usize = 256;
            while self.checkpoints.len() > MAX_CHECKPOINTS {
                if let Some(first) = self.checkpoints.keys().next().copied() {
                    self.checkpoints.remove(&first);
                } else {
                    break;
                }
            }
        }
        if self.cache.len() > 512
            && let Some(first) = self.cache.keys().next().copied()
        {
            self.cache.remove(&first);
        }
        self.cache.insert(line_no, (text_hash, spans.clone()));
        spans
    }
}

/// Highlight a complete Markdown fence. Returns `None` when the language is
/// unknown or the block exceeds the static-highlight caps; callers then render
/// the existing plain monospace text.
fn highlight_block_uncached(language: Option<&str>, text: &str) -> Option<Vec<StyledSpan>> {
    let language = language?;
    if text.len() > MAX_BLOCK_BYTES || text.lines().count() > MAX_BLOCK_LINES {
        return None;
    }
    let mut highlighter = Highlighter::for_language(language)?;
    let mut out = Vec::new();
    let mut offset = 0usize;
    for (line_no, line) in text.split_inclusive('\n').enumerate() {
        let spans = highlighter.spans_for_line(line_no as u64, line);
        out.extend(spans.into_iter().map(|span| StyledSpan {
            start: span.start + offset,
            end: span.end + offset,
            color: span.color,
        }));
        offset += line.len();
    }
    // `split_inclusive` omits a final empty line; that line has nothing to color.
    Some(out)
}

/// Cached entry point used by the Markdown painter. Re-rendering a fence on
/// every frame must not re-run syntect; the cache is bounded to 64 blocks.
pub fn highlight_block_cached(language: Option<&str>, text: &str) -> Option<Arc<Vec<StyledSpan>>> {
    static CACHE: OnceLock<Mutex<BTreeMap<u64, Arc<Vec<StyledSpan>>>>> = OnceLock::new();
    let language = language?;
    let mut hasher = DefaultHasher::new();
    // Syntax colors come from a mode-specific theme, so the same fence must
    // cache separately for dark and light.
    theme::mode().label().hash(&mut hasher);
    language.hash(&mut hasher);
    text.hash(&mut hasher);
    let key = hasher.finish();
    let cache = CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
    if let Ok(cache) = cache.lock()
        && let Some(hit) = cache.get(&key)
    {
        return Some(Arc::clone(hit));
    }
    let spans = Arc::new(highlight_block_uncached(Some(language), text)?);
    if let Ok(mut cache) = cache.lock() {
        const MAX_CACHED_BLOCKS: usize = 64;
        if cache.len() >= MAX_CACHED_BLOCKS {
            cache.clear();
        }
        cache.insert(key, Arc::clone(&spans));
    }
    Some(spans)
}

/// Non-cached block entry point retained for unit tests and callers that own
/// their own cache.
pub fn highlight_block(language: Option<&str>, text: &str) -> Option<Vec<StyledSpan>> {
    highlight_block_uncached(language, text)
}

/// The feature seam's reproducible probe. `main` calls this only when
/// `WHIM_SYNTAX_PROBE=1`; normal `syntax` builds stay lazy.
pub fn size_probe() -> Result<(), String> {
    let syntax = syntaxes()
        .find_syntax_by_extension("rs")
        .ok_or_else(|| "Rust syntax not found".to_owned())?;
    let mut highlighter = HighlightLines::new(syntax, theme());
    let _ = highlighter
        .highlight_line("fn main() { println!(\"hi\"); }\n", syntaxes())
        .map_err(|error| error.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colors(spans: &[StyledSpan]) -> Vec<Color32> {
        let mut out = Vec::new();
        for span in spans {
            if !out.contains(&span.color) {
                out.push(span.color);
            }
        }
        out
    }

    #[test]
    fn maps_common_extensions_and_rejects_unknown() {
        assert_eq!(language_for_path(Path::new("main.rs")), Some("rs"));
        assert_eq!(language_for_path(Path::new("Cargo.toml")), Some("toml"));
        assert_eq!(language_for_path(Path::new("app.JSON")), Some("json"));
        assert_eq!(language_for_path(Path::new("README")), None);
        assert_eq!(language_for_path(Path::new("photo.png")), None);
    }

    #[test]
    fn rust_has_multiple_colored_spans() {
        let mut h = Highlighter::for_language("rs").expect("rust syntax");
        let spans = h.spans_for_line(0, "fn main() { let value = 1; }\n");
        assert!(!spans.is_empty());
        assert_eq!(
            spans.iter().map(|s| s.end).max(),
            Some("fn main() { let value = 1; }\n".len())
        );
        assert!(
            colors(&spans).len() >= 2,
            "expected more than one color: {:?}",
            colors(&spans)
        );
    }

    #[test]
    fn checkpoints_are_copied_and_state_resumes() {
        let mut h = Highlighter::for_language("rs").expect("rust syntax");
        for line in 0..(CHECKPOINT_LINES * 2 + 2) {
            let _ = h.spans_for_line(line, "let value = 1;\n");
        }
        assert!(h.checkpoint_count() >= 2);
        // A continuation line still reaches the highlighter after a sequential run.
        let spans = h.spans_for_line(CHECKPOINT_LINES * 2 + 2, "/* still in a comment */\n");
        assert!(!spans.is_empty());
    }

    #[test]
    fn long_line_and_unknown_language_stay_plain() {
        let mut h = Highlighter::for_language("rs").expect("rust syntax");
        let long = "x".repeat(MAX_LINE_CHARS + 1);
        let spans = h.spans_for_line(0, &long);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].color, theme::text());
        assert!(Highlighter::for_language("definitely-not-a-language").is_none());
        assert!(Highlighter::for_language("mermaid").is_none());
    }

    #[test]
    fn light_syntax_weak_colors_are_darkened_to_contrast() {
        let background = theme::palette_for(theme::ThemeMode::Light).secondary;
        for weak in [
            Color32::from_rgb(0x00, 0x86, 0xB3), // InspiredGitHub constants
            Color32::from_rgb(0x6A, 0x73, 0x7D), // comments
        ] {
            assert!(
                theme::contrast_ratio(weak, background) < 4.5,
                "fixture should start below the threshold: {weak:?}"
            );
            let readable = readable_on_light(weak);
            assert!(
                theme::contrast_ratio(readable, background) >= 4.5,
                "readable color {readable:?}"
            );
        }
    }

    #[test]
    fn light_highlighter_spans_meet_contrast() {
        let mut h =
            Highlighter::for_language_in("rs", theme::ThemeMode::Light).expect("rust syntax");
        let spans = h.spans_for_line(0, "fn main() { let value = 123; // comment\n");
        assert!(!spans.is_empty());
        let background = theme::palette_for(theme::ThemeMode::Light).secondary;
        for span in &spans {
            assert!(
                theme::contrast_ratio(span.color, background) >= 4.5,
                "light span below contrast: {span:?}"
            );
        }
    }

    #[test]
    fn dark_and_light_syntax_themes_are_distinct() {
        let dark = theme_for(theme::ThemeMode::Dark);
        let light = theme_for(theme::ThemeMode::Light);
        assert_ne!(
            dark.settings.foreground, light.settings.foreground,
            "light mode must not reuse the dark syntax foreground"
        );
    }

    #[test]
    fn fence_highlight_offsets_cover_the_block() {
        let text = "fn main() {\n    println!(\"hi\");\n}\n";
        let spans = highlight_block(Some("rust"), text).expect("rust fence");
        assert!(!spans.is_empty());
        assert_eq!(spans.last().map(|s| s.end), Some(text.len()));
        assert!(highlight_block(Some("mermaid"), "graph TD\n A-->B\n").is_none());
        assert!(highlight_block(None, text).is_none());
    }

    #[test]
    fn oversized_fence_is_skipped() {
        let text = "x\n".repeat(MAX_BLOCK_LINES + 1);
        assert!(highlight_block(Some("rust"), &text).is_none());
    }

    #[test]
    fn huge_file_gate_and_block_cache() {
        assert!(file_size_allowed(MAX_HIGHLIGHT_BYTES));
        assert!(!file_size_allowed(MAX_HIGHLIGHT_BYTES + 1));
        let text = "fn main() {}\n";
        let a = highlight_block_cached(Some("rust"), text).expect("cached block");
        let b = highlight_block_cached(Some("rust"), text).expect("cached block");
        assert_eq!(a, b);
        assert!(highlight_block_cached(None, text).is_none());
    }
}
