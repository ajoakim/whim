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
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use syntect::easy::HighlightLines;
use syntect::highlighting::{HighlightState, Theme, ThemeSet};
use syntect::parsing::{
    ParseState, SyntaxDefinition, SyntaxReference, SyntaxSet, SyntaxSetBuilder,
};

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

fn theme_for(mode: theme::ThemeMode, code: theme::CodeTheme) -> &'static Theme {
    static WHIM_DARK: OnceLock<Theme> = OnceLock::new();
    static WHIM_LIGHT: OnceLock<Theme> = OnceLock::new();
    static SOLARIZED_DARK: OnceLock<Theme> = OnceLock::new();
    static SOLARIZED_LIGHT: OnceLock<Theme> = OnceLock::new();
    static OCEAN_DARK: OnceLock<Theme> = OnceLock::new();
    static OCEAN_LIGHT: OnceLock<Theme> = OnceLock::new();
    match (mode.resolve(None), code) {
        (theme::ThemeMode::Light, theme::CodeTheme::Whim) => {
            WHIM_LIGHT.get_or_init(|| load_theme("InspiredGitHub", "base16-ocean.light"))
        }
        (theme::ThemeMode::Light, theme::CodeTheme::Solarized) => {
            SOLARIZED_LIGHT.get_or_init(|| load_theme("Solarized (light)", "InspiredGitHub"))
        }
        (theme::ThemeMode::Light, theme::CodeTheme::Ocean) => {
            OCEAN_LIGHT.get_or_init(|| load_theme("base16-ocean.light", "InspiredGitHub"))
        }
        (_, theme::CodeTheme::Solarized) => {
            SOLARIZED_DARK.get_or_init(|| load_theme("Solarized (dark)", "base16-ocean.dark"))
        }
        (_, theme::CodeTheme::Ocean) => {
            OCEAN_DARK.get_or_init(|| load_theme("base16-ocean.dark", "Solarized (dark)"))
        }
        _ => WHIM_DARK.get_or_init(|| load_theme("base16-ocean.dark", "Solarized (dark)")),
    }
}

fn theme() -> &'static Theme {
    theme_for(theme::mode(), theme::CodeTheme::default())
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
    match mode.resolve(None) {
        theme::ThemeMode::Light => readable_on_light(color),
        _ => color,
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

/// One supported file type: display name, extensions, and the syntax
/// candidates to try, best first. The first candidate is the canonical token
/// that [`language_for_path`] returns.
///
/// The bundled grammars do not cover every language, so a candidate list may
/// end in a close relative (TypeScript falls back to JavaScript, for example).
/// A file type with no usable grammar, or only a far relative, is left out: a
/// wrong grammar is worse than plain text. Such a file still opens; it is just
/// painted plain.
const LANGUAGES: &[(&str, &[&str], &[&str])] = &[
    ("Rust", &["rs"], &["rs", "Rust"]),
    ("C", &["c"], &["c", "C"]),
    ("C Header", &["h"], &["C", "c", "h"]),
    (
        "C++",
        &["cpp", "cc", "cxx", "c++", "hpp", "hh", "hxx", "ipp"],
        &["cpp", "C++"],
    ),
    ("C#", &["cs", "csx"], &["cs", "C#"]),
    ("Java", &["java"], &["java", "Java"]),
    ("Kotlin", &["kt", "kts"], &["Kotlin", "kt", "java"]),
    ("Scala", &["scala", "sc", "sbt"], &["scala", "Scala"]),
    (
        "Groovy",
        &["groovy", "gvy", "gradle"],
        &["groovy", "Groovy"],
    ),
    ("Go", &["go"], &["go", "Go"]),
    ("Objective-C", &["m", "mm"], &["m", "Objective-C"]),
    ("Python", &["py", "pyw", "pyi"], &["py", "Python"]),
    ("Ruby", &["rb", "rake", "gemspec", "ru"], &["rb", "Ruby"]),
    (
        "PHP",
        &["php", "php3", "php4", "php5", "phtml"],
        &["php", "PHP"],
    ),
    ("Perl", &["pl", "pm"], &["pl", "Perl"]),
    ("Lua", &["lua"], &["lua", "Lua"]),
    ("R", &["r"], &["r", "R"]),
    ("Haskell", &["hs", "lhs"], &["hs", "Haskell"]),
    ("OCaml", &["ml", "mli"], &["ml", "OCaml"]),
    ("F#", &["fs", "fsi", "fsx"], &["F#", "fs", "ml"]),
    (
        "Clojure",
        &["clj", "cljs", "cljc", "edn"],
        &["clj", "Clojure"],
    ),
    ("Lisp", &["lisp", "lsp", "el", "cl"], &["lisp", "Lisp"]),
    ("Scheme", &["scm", "ss"], &["Scheme", "scm", "lisp"]),
    ("Erlang", &["erl", "hrl"], &["erl", "Erlang"]),
    ("JavaScript", &["js", "mjs", "cjs"], &["js", "JavaScript"]),
    ("JSX", &["jsx"], &["jsx", "JSX", "js"]),
    (
        "TypeScript",
        &["ts", "mts", "cts"],
        &["TypeScript", "ts", "js"],
    ),
    ("TSX", &["tsx"], &["TSX", "tsx", "jsx", "js"]),
    ("Vue", &["vue"], &["vue", "html"]),
    ("Svelte", &["svelte"], &["svelte", "html"]),
    ("HTML", &["html", "htm", "xhtml"], &["html", "HTML"]),
    ("CSS", &["css"], &["css", "CSS"]),
    ("Stylus", &["styl"], &["Stylus", "styl", "css"]),
    (
        "XML",
        &[
            "xml", "xsd", "xsl", "xslt", "plist", "svg", "rss", "atom", "csproj", "vcxproj",
            "props", "targets", "resx", "xaml",
        ],
        &["xml", "XML"],
    ),
    (
        "JSON",
        &["json", "jsonc", "json5", "ipynb", "map", "webmanifest"],
        &["json", "JSON"],
    ),
    ("YAML", &["yaml", "yml"], &["yaml", "YAML"]),
    (
        "Markdown",
        &["md", "markdown", "mdown", "mkd"],
        &["md", "Markdown"],
    ),
    (
        "reStructuredText",
        &["rst"],
        &["reStructuredText", "rst", "md"],
    ),
    (
        "LaTeX",
        &["tex", "latex", "sty", "cls", "bib"],
        &["tex", "LaTeX"],
    ),
    ("SQL", &["sql", "ddl", "dml"], &["sql", "SQL"]),
    ("MDX SQL", &["mdx"], &["MDX", "mdx", "sql"]),
    (
        "Essbase Calc",
        &["csc", "esscalc", "calc"],
        &["Essbase Calc", "essbase", "csc"],
    ),
    (
        "Shell",
        &["sh", "bash", "zsh", "ksh", "bashrc", "profile", "zshrc"],
        &["sh", "Shell-Unix-Generic"],
    ),
    ("Batch", &["bat", "cmd"], &["bat", "Batch File"]),
    ("Makefile", &["mk", "mak", "make"], &["make", "Makefile"]),
    ("CMake", &["cmake"], &["CMake", "cmake", "make"]),
    (
        "Protocol Buffers",
        &["proto"],
        &["Protocol Buffer", "proto", "cpp"],
    ),
    ("Diff", &["diff", "patch"], &["diff", "Diff"]),
    (
        "Plain Text",
        &["txt", "text", "log", "dat"],
        &["txt", "Plain Text"],
    ),
    (
        "CoffeeScript",
        &["coffee", "litcoffee"],
        &["coffee", "CoffeeScript", "js"],
    ),
    ("PureScript", &["purs"], &["PureScript", "purs", "hs"]),
    ("Elm", &["elm"], &["Elm", "elm", "hs"]),
    ("Racket", &["rkt"], &["Racket", "rkt", "lisp"]),
    ("Pascal", &["pas", "pp", "dpr"], &["Pascal", "pas"]),
    (
        "AppleScript",
        &["applescript", "scpt"],
        &["AppleScript", "applescript"],
    ),
    ("Tcl", &["tcl", "tk"], &["Tcl", "tcl"]),
    ("MATLAB", &["matlab"], &["MATLAB", "matlab"]),
    ("ActionScript", &["as"], &["ActionScript", "as"]),
    ("Haxe", &["hx", "hxml"], &["Haxe", "hx", "as"]),
    ("Crystal", &["cr"], &["Crystal", "cr", "rb"]),
    (
        "GLSL",
        &["glsl", "frag", "vert", "geom", "comp", "shader"],
        &["GLSL", "glsl", "c"],
    ),
    ("HLSL", &["hlsl", "fx", "fxh"], &["HLSL", "hlsl", "cpp"]),
    ("CUDA", &["cu", "cuh"], &["CUDA", "cu", "cpp"]),
    ("Arduino", &["ino", "pde"], &["Arduino", "ino", "cpp"]),
    (
        "Handlebars",
        &["hbs", "handlebars"],
        &["Handlebars", "hbs", "html"],
    ),
    ("ERB", &["erb", "ejs"], &["HTML (Rails)", "erb", "html"]),
    ("Twig", &["twig"], &["Twig", "twig", "html"]),
    (
        "Jinja",
        &["jinja", "jinja2", "j2"],
        &["Jinja2", "jinja", "html"],
    ),
    ("Astro", &["astro"], &["Astro", "astro", "html"]),
    ("Liquid", &["liquid"], &["Liquid", "liquid", "html"]),
    ("Textile", &["textile"], &["Textile", "textile"]),
    ("Graphviz", &["dot", "gv"], &["Graphviz", "dot"]),
    ("Org", &["org"], &["Org", "org", "md"]),
    (
        "AsciiDoc",
        &["adoc", "asciidoc"],
        &["AsciiDoc", "adoc", "md"],
    ),
    ("CSV", &["csv", "tsv"], &["CSV", "csv", "txt"]),
    ("Raku", &["raku", "p6", "pm6"], &["Raku", "raku", "pl"]),
    ("D", &["d"], &["D", "d", "c"]),
    ("QML", &["qml"], &["QML", "qml", "js"]),
    ("Smarty", &["tpl"], &["Smarty", "tpl", "html"]),
    ("Mustache", &["mustache"], &["Mustache", "mustache", "html"]),
    ("Razor", &["cshtml", "razor"], &["Razor", "cshtml", "html"]),
    ("Pug", &["pug", "jade"], &["Pug", "pug", "html"]),
    ("Haml", &["haml"], &["Haml", "haml", "html"]),
    ("Slim", &["slim"], &["Slim", "slim", "html"]),
    ("Crontab", &["crontab"], &["Crontab", "crontab", "sh"]),
];

/// Canonical syntax token for a path, or `None` when the file type is not in
/// [`LANGUAGES`]. Extensionless names such as `Dockerfile` are matched too.
pub fn language_for_path(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    let by_name = match name.as_str() {
        "dockerfile" | "containerfile" => Some("dockerfile"),
        "makefile" | "gnumakefile" => Some("makefile"),
        "cmakelists.txt" => Some("cmake"),
        "gemfile" | "rakefile" | "podfile" | "vagrantfile" => Some("rb"),
        ".gitignore" | ".gitattributes" | ".gitmodules" | ".editorconfig" | ".env" => Some("ini"),
        ".bashrc" | ".bash_profile" | ".profile" | ".zshrc" | ".zprofile" => Some("sh"),
        _ => None,
    };
    if by_name.is_some() {
        return by_name;
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    LANGUAGES
        .iter()
        .find(|(_, extensions, _)| extensions.contains(&ext.as_str()))
        .and_then(|(_, _, candidates)| candidates.first().copied())
}

/// Display name of the grammar a path is painted with, or `None` when the file
/// has no grammar and is painted plain. The status hint uses this, so it never
/// names a language that has no colours.
pub fn language_name_for_path(path: &Path) -> Option<&'static str> {
    let label = language_for_path(path)?;
    resolve_language(label).map(|(_, syntax)| syntax.name.as_str())
}

/// The two grammars Whim ships itself, because the bundled set has no Essbase
/// Calc or MDX SQL syntax. They live in a separate set so the default pack is
/// untouched.
fn custom_syntaxes() -> &'static SyntaxSet {
    static CUSTOM: OnceLock<SyntaxSet> = OnceLock::new();
    CUSTOM.get_or_init(|| {
        let mut builder = SyntaxSetBuilder::new();
        builder.add_plain_text_syntax();
        for (source, name) in [
            (
                include_str!("../assets/syntax/essbase-calc.sublime-syntax"),
                "Essbase Calc",
            ),
            (include_str!("../assets/syntax/mdx.sublime-syntax"), "MDX"),
        ] {
            if let Ok(syntax) = SyntaxDefinition::load_from_str(source, true, Some(name)) {
                builder.add(syntax);
            }
        }
        builder.build()
    })
}

/// Looks a label up in one set by token, extension or display name.
fn direct_lookup(set: &'static SyntaxSet, label: &str) -> Option<&'static SyntaxReference> {
    let token = label.trim().trim_matches('{').trim_matches('}');
    if token.is_empty() {
        return None;
    }
    set.find_syntax_by_token(token)
        .or_else(|| set.find_syntax_by_extension(token))
        .or_else(|| set.find_syntax_by_name(token))
}

/// Resolves a file extension, fence label or display name to a grammar and the
/// set that owns it. Fence labels are author-written, so a human name such as
/// "Rust" or "JavaScript" works too, and unknown labels stay plain.
fn resolve_language(language: &str) -> Option<(&'static SyntaxSet, &'static SyntaxReference)> {
    let label = language.trim().trim_matches('{').trim_matches('}');
    if label.is_empty() {
        return None;
    }
    // The table goes first: the bundled set gives the "h" extension to
    // Objective-C, but a .h file is a C header here. Labels outside the table,
    // such as a Markdown fence name, still fall back to a plain set lookup.
    let lower = label.to_ascii_lowercase();
    if let Some((_, _, candidates)) = LANGUAGES.iter().find(|(name, extensions, _)| {
        name.eq_ignore_ascii_case(label) || extensions.contains(&lower.as_str())
    }) {
        for candidate in *candidates {
            if let Some(syntax) = direct_lookup(syntaxes(), candidate) {
                return Some((syntaxes(), syntax));
            }
            if let Some(syntax) = direct_lookup(custom_syntaxes(), candidate) {
                return Some((custom_syntaxes(), syntax));
            }
        }
    }
    if let Some(syntax) = direct_lookup(syntaxes(), label) {
        return Some((syntaxes(), syntax));
    }
    direct_lookup(custom_syntaxes(), label).map(|syntax| (custom_syntaxes(), syntax))
}

/// One parser instance for a language. Consecutive `spans_for_line` calls share
/// state; a jump starts a fresh state rather than pretending stale state applies.
pub struct Highlighter {
    syntax: &'static SyntaxReference,
    /// The set that owns `syntax`; custom grammars live in their own set.
    set: &'static SyntaxSet,
    theme: &'static Theme,
    mode: theme::ThemeMode,
    next_line: u64,
    state: Option<(HighlightState, ParseState)>,
    checkpoints: BTreeMap<u64, (HighlightState, ParseState)>,
    cache: BTreeMap<u64, (u64, Vec<StyledSpan>)>,
}

impl Highlighter {
    pub fn for_language(language: &str) -> Option<Self> {
        Self::for_language_with(language, theme::mode(), theme::CodeTheme::default())
    }

    /// Builds a highlighter for an explicit appearance and code colors. Tests
    /// use this to inspect light-mode spans without changing the process theme.
    pub fn for_language_with(
        language: &str,
        mode: theme::ThemeMode,
        code: theme::CodeTheme,
    ) -> Option<Self> {
        let (set, syntax) = resolve_language(language)?;
        Some(Self {
            syntax,
            set,
            theme: theme_for(mode, code),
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
        let ranges = match highlighter.highlight_line(text, self.set) {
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
fn highlight_block_uncached(
    language: Option<&str>,
    text: &str,
    code: theme::CodeTheme,
) -> Option<Vec<StyledSpan>> {
    let language = language?;
    if text.len() > MAX_BLOCK_BYTES || text.lines().count() > MAX_BLOCK_LINES {
        return None;
    }
    let mut highlighter = Highlighter::for_language_with(language, theme::mode(), code)?;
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

/// Fences kept highlighted. A book-length Markdown file has a few hundred, so
/// the bound holds one whole document; it is not a viewport cache.
const MAX_CACHED_BLOCKS: usize = 1_024;
/// Hard bound on the colored spans kept, about 3 MB, so a document with very
/// large fences cannot grow the cache without limit.
const MAX_CACHED_SPANS: usize = 1 << 17;

/// Highlighted fences, oldest out first. Painting a fence again on the next
/// frame must not run syntect. Emptying the whole cache when it fills would do
/// exactly that for the rest of the document: with more fences than the bound,
/// every frame would re-highlight every fence after the first eviction.
struct BlockCache {
    entries: HashMap<u64, Arc<Vec<StyledSpan>>>,
    /// Insertion order of the keys still in `entries`.
    order: VecDeque<u64>,
    /// Total spans held, the memory bound that `MAX_CACHED_BLOCKS` alone misses.
    spans: usize,
}

impl BlockCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            spans: 0,
        }
    }

    fn get(&self, key: u64) -> Option<Arc<Vec<StyledSpan>>> {
        self.entries.get(&key).map(Arc::clone)
    }

    fn insert(&mut self, key: u64, spans: Arc<Vec<StyledSpan>>) {
        if self.entries.contains_key(&key) {
            return;
        }
        while let Some(&oldest) = self.order.front()
            && (self.entries.len() >= MAX_CACHED_BLOCKS
                || self.spans.saturating_add(spans.len()) > MAX_CACHED_SPANS)
        {
            self.order.pop_front();
            if let Some(dropped) = self.entries.remove(&oldest) {
                self.spans -= dropped.len();
            }
        }
        self.spans += spans.len();
        self.order.push_back(key);
        self.entries.insert(key, spans);
    }
}

/// Cached entry point used by the Markdown painter.
pub fn highlight_block_cached(
    language: Option<&str>,
    text: &str,
    code: theme::CodeTheme,
) -> Option<Arc<Vec<StyledSpan>>> {
    static CACHE: OnceLock<Mutex<BlockCache>> = OnceLock::new();
    let language = language?;
    let mut hasher = DefaultHasher::new();
    // Syntax colors come from a mode- and theme-specific palette, so the same
    // fence must cache separately for each pair.
    theme::mode().label().hash(&mut hasher);
    code.label().hash(&mut hasher);
    language.hash(&mut hasher);
    text.hash(&mut hasher);
    let key = hasher.finish();
    let cache = CACHE.get_or_init(|| Mutex::new(BlockCache::new()));
    if let Ok(cache) = cache.lock()
        && let Some(hit) = cache.get(key)
    {
        return Some(hit);
    }
    let spans = Arc::new(highlight_block_uncached(Some(language), text, code)?);
    if let Ok(mut cache) = cache.lock() {
        cache.insert(key, Arc::clone(&spans));
    }
    Some(spans)
}

/// Non-cached block entry point retained for unit tests and callers that own
/// their own cache.
pub fn highlight_block(language: Option<&str>, text: &str) -> Option<Vec<StyledSpan>> {
    highlight_block_uncached(language, text, theme::CodeTheme::default())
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
        assert_eq!(language_for_path(Path::new("Cargo.toml")), None);
        assert_eq!(language_for_path(Path::new("app.JSON")), Some("json"));
        assert_eq!(
            language_for_path(Path::new("calc.csc")),
            Some("Essbase Calc")
        );
        assert_eq!(language_for_path(Path::new("query.mdx")), Some("MDX"));
        assert_eq!(
            language_for_path(Path::new("Dockerfile")),
            Some("dockerfile")
        );
        assert_eq!(language_for_path(Path::new("README")), None);
        assert_eq!(language_for_path(Path::new("photo.png")), None);
    }

    #[test]
    fn language_name_follows_the_grammar() {
        // The hint names the grammar that paints the file, not the label.
        assert_eq!(language_name_for_path(Path::new("sample.h")), Some("C"));
        assert_eq!(
            language_name_for_path(Path::new("app.ts")),
            Some("JavaScript")
        );
        assert_eq!(
            language_name_for_path(Path::new("calc.csc")),
            Some("Essbase Calc")
        );

        // No grammar, no claim: these files paint plain.
        assert_eq!(language_name_for_path(Path::new("Cargo.toml")), None);
        assert_eq!(language_name_for_path(Path::new("setup.ini")), None);
        assert_eq!(language_name_for_path(Path::new("Dockerfile")), None);
        assert_eq!(language_name_for_path(Path::new(".gitignore")), None);
    }

    #[test]
    fn c_headers_use_the_c_grammar() {
        // The bundled set gives the "h" extension to Objective-C, so the table
        // entry has to win. Pin both the label and the grammar it resolves to.
        assert_eq!(language_for_path(Path::new("sample.h")), Some("C"));
        let header = Highlighter::for_path(Path::new("sample.h")).expect("c header grammar");
        assert_eq!(header.language(), "C");

        // The neighbours keep their own grammars.
        let source = Highlighter::for_path(Path::new("sample.c")).expect("c grammar");
        assert_eq!(source.language(), "C");
        let objc = Highlighter::for_path(Path::new("sample.m")).expect("objc grammar");
        assert_eq!(objc.language(), "Objective-C");
    }

    #[test]
    fn language_table_has_unique_lowercase_extensions() {
        let mut seen = std::collections::HashSet::new();
        for (name, extensions, candidates) in LANGUAGES {
            assert!(!extensions.is_empty(), "{name} has no extension");
            assert!(!candidates.is_empty(), "{name} has no candidate");
            for ext in *extensions {
                assert_eq!(*ext, ext.to_ascii_lowercase(), "{name}: {ext}");
                assert!(seen.insert(*ext), "duplicate extension {ext} in {name}");
            }
        }
    }

    #[test]
    fn essbase_and_mdx_have_their_own_grammars() {
        let mut calc = Highlighter::for_language("Essbase Calc").expect("essbase grammar");
        let spans = calc.spans_for_line(0, "FIX (Jan, Feb) \"Sales\" = @SUM(Actual);\n");
        assert!(
            colors(&spans).len() >= 2,
            "essbase spans: {:?}",
            colors(&spans)
        );

        let mut mdx = Highlighter::for_language("MDX").expect("mdx grammar");
        let spans = mdx.spans_for_line(0, "SELECT {[Measures].[Sales]} ON COLUMNS FROM [Cube]\n");
        assert!(colors(&spans).len() >= 2, "mdx spans: {:?}", colors(&spans));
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
        assert!(Highlighter::for_language("klingon").is_none());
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
        let mut h = Highlighter::for_language_with(
            "rs",
            theme::ThemeMode::Light,
            theme::CodeTheme::default(),
        )
        .expect("rust syntax");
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
        let dark = theme_for(theme::ThemeMode::Dark, theme::CodeTheme::default());
        let light = theme_for(theme::ThemeMode::Light, theme::CodeTheme::default());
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
        assert!(highlight_block(Some("klingon"), "graph TD\n A-->B\n").is_none());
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
        let code = theme::CodeTheme::default();
        let a = highlight_block_cached(Some("rust"), text, code).expect("cached block");
        let b = highlight_block_cached(Some("rust"), text, code).expect("cached block");
        assert_eq!(a, b);
        assert!(highlight_block_cached(None, text, code).is_none());
        // A different code theme must not reuse the cached colors.
        let other = highlight_block_cached(Some("rust"), text, theme::CodeTheme::Solarized)
            .expect("other theme");
        assert!(
            !Arc::ptr_eq(&a, &other),
            "the cache key includes the code theme"
        );
    }

    #[test]
    fn cache_keeps_a_whole_document_of_fences() {
        let code = theme::CodeTheme::default();
        let fence = |index: usize| format!("fn fence_{index}() {{ let value = {index}; }}\n");
        let first = highlight_block_cached(Some("rust"), &fence(0), code).expect("first fence");
        // A book-length document has a few hundred fences. The oldest one must
        // still be cached after all of them were painted once, or the next
        // frame highlights the whole document again.
        for index in 1..300 {
            highlight_block_cached(Some("rust"), &fence(index), code).expect("fence");
        }
        let again = highlight_block_cached(Some("rust"), &fence(0), code).expect("cached fence");
        assert!(
            Arc::ptr_eq(&first, &again),
            "the first fence stays cached after 300 others"
        );
    }
}
