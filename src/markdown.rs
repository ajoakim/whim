//! Safe, bounded Markdown rendering (VIEW-01/02, Phase 7).
//!
//! The parser builds a small display model once per document version; the view layer paints
//! that model with egui. The document reads only a fixed byte prefix, raw HTML is displayed as
//! inert text, images are reduced to alt text (no network or filesystem access), and only
//! http(s)/mailto links are clickable. Mermaid fenced blocks render natively through
//! `egui-mermaid` (no webview or JavaScript); unsupported diagrams fall back to their source.

use crate::config::{
    DEFAULT_MARKDOWN_BODY_SIZE, DEFAULT_MARKDOWN_CONTENT_WIDTH, DEFAULT_MARKDOWN_MARGIN_H,
    DEFAULT_MARKDOWN_MARGIN_V,
};
use crate::search::CompiledQuery;
use crate::theme;
use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{self, RichText, Ui};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;

/// Fixed prefix of a Markdown document that is rendered. The rest stays on disk.
pub const RENDER_CAP: usize = 1024 * 1024;

/// Hard bounds on the display model. The byte cap bounds input; these bound the number of
/// egui widgets a hostile or pathological document can create from that input.
pub const MAX_BLOCKS: usize = 4_000;
pub const MAX_SPANS: usize = 20_000;
pub const MAX_TABLE_CELLS: usize = 8_000;
const MAX_SPAN_BYTES: usize = 32 * 1024;
const MAX_CODE_BYTES: usize = 128 * 1024;
const MAX_LINK_BYTES: usize = 8 * 1024;
/// Mermaid source is parsed before painting; keep diagrams bounded even when the
/// enclosing code block is much larger.
const MAX_MERMAID_BYTES: usize = 32 * 1024;
const MERMAID_MAX_VIEWPORT_HEIGHT: f32 = 520.0;
const MERMAID_MIN_VIEWPORT_HEIGHT: f32 = 140.0;
const MERMAID_MIN_ZOOM: f32 = 0.5;
const MERMAID_MAX_ZOOM: f32 = 8.0;
/// The smallest effective diagram scale shown by default. Wider diagrams open
/// panned at this scale instead of shrinking their labels below it.
const MERMAID_MIN_READABLE: f32 = 0.8;
/// Keep at least this much usable text width even in a very narrow window.
const MIN_CONTENT_WIDTH: f32 = 120.0;

/// How rendered Markdown looks: the padding around it, the body text size, an
/// optional widest text column, and the code block colors of each appearance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarkdownStyle {
    pub horizontal: u32,
    pub vertical: u32,
    /// Body text size in points; headings are a multiple of it.
    pub body_size: u32,
    /// Widest text column in logical pixels; 0 fills the window.
    pub content_width: u32,
    /// Code block colors used while the interface is light.
    pub code_light: theme::CodeTheme,
    /// Code block colors used while the interface is dark.
    pub code_dark: theme::CodeTheme,
}

impl Default for MarkdownStyle {
    fn default() -> Self {
        Self {
            horizontal: DEFAULT_MARKDOWN_MARGIN_H,
            vertical: DEFAULT_MARKDOWN_MARGIN_V,
            body_size: DEFAULT_MARKDOWN_BODY_SIZE,
            content_width: DEFAULT_MARKDOWN_CONTENT_WIDTH,
            code_light: theme::CodeTheme::default(),
            code_dark: theme::CodeTheme::default(),
        }
    }
}

impl MarkdownStyle {
    /// The body size as the point value egui wants.
    fn body(self) -> f32 {
        self.body_size as f32
    }

    /// The code colors that match the appearance on screen.
    fn code(self) -> theme::CodeTheme {
        match theme::mode() {
            theme::ThemeMode::Light => self.code_light,
            _ => self.code_dark,
        }
    }
}

/// Size of one heading level, scaled from the body size. The shipped body size
/// gives the same 26/22/19/17/15 step the preview always had.
fn heading_size(level: u8, body: f32) -> f32 {
    let factor = match level {
        1 => 26.0 / 14.0,
        2 => 22.0 / 14.0,
        3 => 19.0 / 14.0,
        4 => 17.0 / 14.0,
        _ => 15.0 / 14.0,
    };
    (body * factor).round()
}

/// Size of fenced code text, scaled from the body size. The shipped body size
/// gives the 13 pt monospace the preview always had.
fn code_size(body: f32) -> f32 {
    (body * 13.0 / 14.0).round()
}

/// Height of one table row, scaled from the body size so the text still fits.
fn table_row_height(body: f32) -> f32 {
    (body * 26.0 / 14.0).round()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub strike: bool,
    pub html: bool,
    pub link: Option<Arc<str>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableAlignment {
    None,
    Left,
    Center,
    Right,
}

impl From<Alignment> for TableAlignment {
    fn from(alignment: Alignment) -> Self {
        match alignment {
            Alignment::None => Self::None,
            Alignment::Left => Self::Left,
            Alignment::Center => Self::Center,
            Alignment::Right => Self::Right,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlockKind {
    Heading {
        level: u8,
        spans: Vec<Span>,
    },
    Paragraph(Vec<Span>),
    ListItem {
        depth: usize,
        marker: String,
        spans: Vec<Span>,
    },
    Code {
        lang: Option<String>,
        text: String,
    },
    Rule,
    Table {
        head: Vec<Vec<Span>>,
        rows: Vec<Vec<Vec<Span>>>,
        align: Vec<TableAlignment>,
        /// Byte range of the complete pipe table in the parsed prefix. `None` when the
        /// table was cut off by the render cap or a model budget and cannot be edited safely.
        source: Option<Range<usize>>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub kind: BlockKind,
    pub quote: usize,
    /// List nesting to indent continuation content (paragraphs, code, tables) under its item.
    pub indent: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkdownDoc {
    pub blocks: Vec<Block>,
    pub truncated: bool,
    /// Words in the parsed source, for the status bar.
    pub words: u64,
}

/// A source-backed rewrite requested by the table controls. `markdown` uses `\n`
/// line endings and replaces exactly `source` in the rendered Markdown prefix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableAction {
    pub source: Range<usize>,
    pub markdown: String,
}

/// Serializes a table back to GitHub-flavored Markdown. This is used after a
/// structural edit or a cell edit; untouched inline styling is preserved.
pub fn table_markdown(
    head: &[Vec<Span>],
    rows: &[Vec<Vec<Span>>],
    align: &[TableAlignment],
) -> String {
    let columns = head
        .len()
        .max(align.len())
        .max(rows.iter().map(Vec::len).max().unwrap_or(0))
        .max(1);
    let mut out = String::new();
    push_table_row(&mut out, head, columns);
    out.push('|');
    for column in 0..columns {
        out.push_str(
            match align.get(column).copied().unwrap_or(TableAlignment::None) {
                TableAlignment::None => " --- |",
                TableAlignment::Left => ":--- |",
                TableAlignment::Center => ":---: |",
                TableAlignment::Right => " ---: |",
            },
        );
    }
    out.push('\n');
    for row in rows {
        push_table_row(&mut out, row, columns);
    }
    out
}

fn push_table_row(out: &mut String, cells: &[Vec<Span>], columns: usize) {
    out.push('|');
    for column in 0..columns {
        out.push(' ');
        if let Some(spans) = cells.get(column) {
            for span in spans {
                out.push_str(&span_markdown(span));
            }
        }
        out.push_str(" |");
    }
    out.push('\n');
}

fn span_markdown(span: &Span) -> String {
    if span.text.is_empty() {
        return String::new();
    }
    let mut text = if span.html {
        span.text.replace('|', "&#124;").replace(['\r', '\n'], " ")
    } else if span.code {
        code_span(&escape_code_text(&span.text))
    } else {
        escape_table_text(&span.text)
    };
    if span.bold {
        text = format!("**{text}**");
    }
    if span.italic {
        text = format!("*{text}*");
    }
    if span.strike {
        text = format!("~~{text}~~");
    }
    if let Some(url) = &span.link {
        let destination = link_destination(url);
        text = format!("[{text}]({destination})");
    }
    text
}

fn link_destination(url: &str) -> String {
    let mut destination = url.replace('|', "%7C").replace(['\r', '\n'], "");
    if destination
        .chars()
        .any(|ch| ch.is_whitespace() || matches!(ch, '(' | ')' | '<' | '>'))
    {
        destination = format!("<{}>", destination.replace('<', "%3C").replace('>', "%3E"));
    }
    destination
}

fn escape_table_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '|' => out.push_str("\\|"),
            '*' => out.push_str("\\*"),
            '_' => out.push_str("\\_"),
            '`' => out.push_str("\\`"),
            '[' => out.push_str("\\["),
            ']' => out.push_str("\\]"),
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '~' => out.push_str("\\~"),
            '\r' | '\n' => out.push(' '),
            _ => out.push(ch),
        }
    }
    out
}

fn escape_code_text(text: &str) -> String {
    text.replace('|', "\\|").replace(['\r', '\n'], " ")
}

fn code_span(text: &str) -> String {
    let mut longest = 0usize;
    let mut run = 0usize;
    for ch in text.chars() {
        if ch == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let ticks = "`".repeat(longest + 1);
    let needs_pad = text.starts_with('`') || text.ends_with('`');
    if needs_pad {
        format!("{ticks} {text} {ticks}")
    } else {
        format!("{ticks}{text}{ticks}")
    }
}

/// Only these schemes may become clickable. Relative/anchor/file/data/javascript links are
/// displayed as text so an untrusted document cannot launch a local target.
pub fn safe_link(url: &str) -> bool {
    let text = url.trim();
    if text.len() > MAX_LINK_BYTES || text.chars().any(char::is_control) {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("https://") {
        r
    } else if let Some(r) = lower.strip_prefix("http://") {
        r
    } else if let Some(r) = lower.strip_prefix("mailto:") {
        r
    } else {
        return false;
    };
    !rest.is_empty()
}

/// Words in a Markdown source. A lone Markdown marker (`#`, `-`, `|`, `>`) is
/// not a word, so it is not counted.
fn word_count(markdown: &str) -> u64 {
    markdown
        .split_whitespace()
        .filter(|word| word.chars().any(char::is_alphanumeric))
        .count() as u64
}

pub fn parse(markdown: &str, truncated: bool) -> MarkdownDoc {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    let mut b = Builder::new();
    for (event, range) in Parser::new_ext(markdown, options).into_offset_iter() {
        if b.limit_hit {
            break;
        }
        b.event(event, range);
    }
    b.finish(truncated, word_count(markdown))
}

enum Pending {
    Paragraph,
    Heading(u8),
    ListItem { depth: usize, marker: String },
}

struct CodeState {
    lang: Option<String>,
    text: String,
}

struct TableState {
    head: Vec<Vec<Span>>,
    rows: Vec<Vec<Vec<Span>>>,
    current_row: Vec<Vec<Span>>,
    cells: usize,
    align: Vec<TableAlignment>,
    source: Range<usize>,
    complete: bool,
    truncated: bool,
}

struct ListState {
    next: u64,
    ordered: bool,
}

struct Builder {
    blocks: Vec<Block>,
    inline: Vec<Span>,
    pending: Option<Pending>,
    quote: usize,
    lists: Vec<ListState>,
    code: Option<CodeState>,
    table: Option<TableState>,
    emphasis: usize,
    strong: usize,
    strike: usize,
    links: Vec<Option<Arc<str>>>,
    image_alt: Option<String>,
    item_depths: Vec<usize>,
    spans: usize,
    limit_hit: bool,
}

impl Builder {
    fn new() -> Self {
        Self {
            blocks: Vec::new(),
            inline: Vec::new(),
            pending: None,
            quote: 0,
            lists: Vec::new(),
            code: None,
            table: None,
            emphasis: 0,
            strong: 0,
            strike: 0,
            links: Vec::new(),
            image_alt: None,
            item_depths: Vec::new(),
            spans: 0,
            limit_hit: false,
        }
    }

    fn finish(mut self, truncated: bool, words: u64) -> MarkdownDoc {
        self.flush();
        if let Some(code) = self.code.take()
            && !code.text.is_empty()
        {
            self.push_block(BlockKind::Code {
                lang: code.lang,
                text: code.text,
            });
        }
        if let Some(mut table) = self.table.take() {
            if table.head.is_empty() && !table.current_row.is_empty() {
                table.head = std::mem::take(&mut table.current_row);
            }
            if !table.head.is_empty() || !table.rows.is_empty() {
                self.push_block(BlockKind::Table {
                    head: table.head,
                    rows: table.rows,
                    align: table.align,
                    source: (table.complete && !table.truncated && !self.limit_hit)
                        .then_some(table.source),
                });
            }
        }
        MarkdownDoc {
            blocks: self.blocks,
            truncated: truncated || self.limit_hit,
            words,
        }
    }

    fn current_link(&self) -> Option<Arc<str>> {
        self.links.last().cloned().flatten()
    }

    fn push_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let link = self.current_link();
        let span = Span {
            text: text.to_owned(),
            bold: self.strong > 0,
            italic: self.emphasis > 0,
            code: false,
            strike: self.strike > 0,
            html: false,
            link,
        };
        self.push_span(span);
    }

    fn push_code(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let span = Span {
            text: text.to_owned(),
            bold: self.strong > 0,
            italic: self.emphasis > 0,
            code: true,
            strike: self.strike > 0,
            html: false,
            link: self.current_link(),
        };
        self.push_span(span);
    }

    fn push_html(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let span = Span {
            text: text.to_owned(),
            bold: false,
            italic: false,
            code: false,
            strike: false,
            html: true,
            link: None,
        };
        self.push_span(span);
    }

    fn push_span(&mut self, mut span: Span) {
        if let Some(alt) = &mut self.image_alt {
            if alt.len() < MAX_SPAN_BYTES {
                alt.push_str(&span.text);
            } else {
                self.limit_hit = true;
            }
            return;
        }
        if span.text.len() > MAX_SPAN_BYTES {
            let text = std::mem::take(&mut span.text);
            let mut start = 0;
            while start < text.len() {
                let mut end = (start + MAX_SPAN_BYTES).min(text.len());
                while end > start && !text.is_char_boundary(end) {
                    end -= 1;
                }
                let mut chunk = span.clone();
                chunk.text = text[start..end].to_owned();
                self.push_span_chunk(chunk);
                start = end;
            }
            return;
        }
        self.push_span_chunk(span);
    }

    fn push_span_chunk(&mut self, span: Span) {
        if let Some(last) = self.inline.last_mut()
            && last.bold == span.bold
            && last.italic == span.italic
            && last.code == span.code
            && last.strike == span.strike
            && last.html == span.html
            && last.link == span.link
            && last.text.len() + span.text.len() <= MAX_SPAN_BYTES
        {
            last.text.push_str(&span.text);
            return;
        }
        if self.spans >= MAX_SPANS {
            self.limit_hit = true;
            return;
        }
        self.spans += 1;
        self.inline.push(span);
    }

    fn push_code_text(&mut self, text: &str) {
        let Some(code) = &mut self.code else {
            return;
        };
        let start = code.text.len();
        let mut take = text.len().min(MAX_CODE_BYTES.saturating_sub(start));
        while take > 0 && !text.is_char_boundary(take) {
            take -= 1;
        }
        code.text.push_str(&text[..take]);
        if take < text.len() {
            self.limit_hit = true;
        }
    }

    fn push_block(&mut self, kind: BlockKind) {
        if self.blocks.len() >= MAX_BLOCKS {
            self.limit_hit = true;
            return;
        }
        let indent = if matches!(kind, BlockKind::ListItem { .. }) {
            0
        } else {
            self.item_depths.last().map_or(0, |depth| depth + 1)
        };
        self.blocks.push(Block {
            kind,
            quote: self.quote,
            indent,
        });
    }

    fn ensure_inline_target(&mut self) {
        if self.pending.is_none() && self.code.is_none() && self.table.is_none() {
            self.pending = Some(Pending::Paragraph);
        }
    }

    fn flush(&mut self) {
        let Some(pending) = self.pending.take() else {
            self.inline.clear();
            return;
        };
        let spans = std::mem::take(&mut self.inline);
        match pending {
            Pending::Paragraph => {
                if !spans.is_empty() {
                    self.push_block(BlockKind::Paragraph(spans));
                }
            }
            Pending::Heading(level) => {
                if !spans.is_empty() {
                    self.push_block(BlockKind::Heading { level, spans });
                }
            }
            Pending::ListItem { depth, marker } => {
                self.push_block(BlockKind::ListItem {
                    depth,
                    marker,
                    spans,
                });
            }
        }
    }

    fn event(&mut self, event: Event<'_>, range: Range<usize>) {
        match event {
            Event::Start(tag) => self.start(tag, &range),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => {
                if self.image_alt.is_some() {
                    if let Some(alt) = &mut self.image_alt {
                        alt.push_str(text.as_ref());
                    }
                    return;
                }
                if self.code.is_some() {
                    self.push_code_text(text.as_ref());
                    return;
                }
                if self.table.is_some() {
                    self.push_text(text.as_ref());
                    return;
                }
                self.ensure_inline_target();
                self.push_text(text.as_ref());
            }
            Event::Code(text) => {
                if self.image_alt.is_some() {
                    if let Some(alt) = &mut self.image_alt {
                        alt.push_str(text.as_ref());
                    }
                    return;
                }
                self.ensure_inline_target();
                self.push_code(text.as_ref());
            }
            Event::Html(text) | Event::InlineHtml(text) => {
                if self.code.is_some() {
                    self.push_code_text(text.as_ref());
                } else {
                    self.ensure_inline_target();
                    self.push_html(text.as_ref());
                }
            }
            Event::SoftBreak => {
                if self.code.is_some() {
                    self.push_code_text(" ");
                } else {
                    self.ensure_inline_target();
                    self.push_text(" ");
                }
            }
            Event::HardBreak => {
                if self.code.is_some() {
                    self.push_code_text("\n");
                } else {
                    self.ensure_inline_target();
                    self.push_text("\n");
                }
            }
            Event::Rule => {
                self.flush();
                self.push_block(BlockKind::Rule);
            }
            Event::TaskListMarker(checked) => {
                self.ensure_inline_target();
                self.push_text(if checked { "[x] " } else { "[ ] " });
            }
            Event::FootnoteReference(name) => {
                self.ensure_inline_target();
                self.push_text(&format!("[^{name}]"));
            }
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag<'_>, range: &Range<usize>) {
        match tag {
            Tag::Paragraph => {
                if self.pending.is_none() {
                    self.pending = Some(Pending::Paragraph);
                }
            }
            Tag::Heading { level, .. } => {
                self.flush();
                self.pending = Some(Pending::Heading(level as u8));
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.quote = self.quote.saturating_add(1);
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split_whitespace()
                        .next()
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    CodeBlockKind::Indented => None,
                };
                self.code = Some(CodeState {
                    lang,
                    text: String::new(),
                });
            }
            Tag::List(start) => {
                self.flush();
                self.lists.push(ListState {
                    next: start.unwrap_or(1),
                    ordered: start.is_some(),
                });
            }
            Tag::Item => {
                self.flush();
                let Some(list) = self.lists.last_mut() else {
                    return;
                };
                let marker = if list.ordered {
                    let marker = format!("{}.", list.next);
                    list.next = list.next.saturating_add(1);
                    marker
                } else {
                    "\u{2022}".to_owned()
                };
                let depth = self.lists.len().saturating_sub(1);
                self.pending = Some(Pending::ListItem { depth, marker });
                self.item_depths.push(depth);
            }
            Tag::Emphasis => self.emphasis = self.emphasis.saturating_add(1),
            Tag::Strong => self.strong = self.strong.saturating_add(1),
            Tag::Strikethrough => self.strike = self.strike.saturating_add(1),
            Tag::Link { dest_url, .. } => {
                let url = dest_url.as_ref();
                self.links.push(if url.len() <= MAX_LINK_BYTES {
                    Some(Arc::from(url))
                } else {
                    None
                });
            }
            Tag::Image { .. } => self.image_alt = Some(String::new()),
            Tag::Table(alignments) => {
                self.flush();
                self.table = Some(TableState {
                    head: Vec::new(),
                    rows: Vec::new(),
                    current_row: Vec::new(),
                    cells: 0,
                    align: alignments
                        .iter()
                        .copied()
                        .map(TableAlignment::from)
                        .collect(),
                    source: range.clone(),
                    complete: false,
                    truncated: false,
                });
            }
            Tag::TableHead => {
                if let Some(table) = &mut self.table {
                    table.current_row.clear();
                }
            }
            Tag::TableRow => {
                if let Some(table) = &mut self.table {
                    table.current_row.clear();
                }
            }
            Tag::TableCell if self.table.is_some() => self.inline.clear(),
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                if matches!(
                    self.pending,
                    Some(Pending::Paragraph | Pending::ListItem { .. })
                ) {
                    self.flush();
                }
            }
            TagEnd::Heading(_) => self.flush(),
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.quote = self.quote.saturating_sub(1);
            }
            TagEnd::CodeBlock => {
                if let Some(code) = self.code.take() {
                    self.push_block(BlockKind::Code {
                        lang: code.lang,
                        text: code.text,
                    });
                }
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
            }
            TagEnd::Item => {
                self.flush();
                self.item_depths.pop();
            }
            TagEnd::Emphasis => self.emphasis = self.emphasis.saturating_sub(1),
            TagEnd::Strong => self.strong = self.strong.saturating_sub(1),
            TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
            TagEnd::Link => {
                self.links.pop();
            }
            TagEnd::Image => {
                let mut alt = self.image_alt.take().unwrap_or_default();
                if alt.len() > MAX_SPAN_BYTES {
                    let mut end = MAX_SPAN_BYTES;
                    while end > 0 && !alt.is_char_boundary(end) {
                        end -= 1;
                    }
                    alt.truncate(end);
                    self.limit_hit = true;
                }
                let text = if alt.trim().is_empty() {
                    "[Image]".to_owned()
                } else {
                    format!("[Image: {alt}]")
                };
                self.ensure_inline_target();
                self.push_span(Span {
                    text,
                    bold: false,
                    italic: false,
                    code: true,
                    strike: false,
                    html: false,
                    link: None,
                });
            }
            TagEnd::Table => {
                if let Some(mut table) = self.table.take() {
                    table.complete = true;
                    self.push_block(BlockKind::Table {
                        head: table.head,
                        rows: table.rows,
                        align: table.align,
                        source: (!table.truncated && !self.limit_hit).then_some(table.source),
                    });
                }
            }
            TagEnd::TableHead => {
                if let Some(table) = &mut self.table {
                    let row = std::mem::take(&mut table.current_row);
                    table.head = row;
                }
            }
            TagEnd::TableRow => {
                if let Some(table) = &mut self.table {
                    let row = std::mem::take(&mut table.current_row);
                    table.rows.push(row);
                }
            }
            TagEnd::TableCell => {
                if let Some(table) = &mut self.table {
                    let cell = std::mem::take(&mut self.inline);
                    if table.cells >= MAX_TABLE_CELLS {
                        table.truncated = true;
                        self.limit_hit = true;
                    } else {
                        table.current_row.push(cell);
                        table.cells += 1;
                    }
                }
            }
            _ => {}
        }
    }
}

pub fn show(ui: &mut Ui, doc: &MarkdownDoc, tab_id: u64, margins: MarkdownStyle) {
    let mut states = TableUiStates::default();
    let _ = show_with_table_editing(ui, doc, tab_id, &mut states, 0, margins, false, None);
}

/// Renders the document and returns a source rewrite requested by a table control.
/// A caret in the preview: the block, the span inside that block, and the byte
/// inside that span.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct PreviewCaret {
    block: usize,
    span: usize,
    byte: usize,
}

/// One tab's preview selection: the word a plain click picked, whose
/// occurrences are tinted, or the range a press-drag-release covered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct PreviewSelectionState {
    /// Where the press landed, so a drag starts from the pointer and not from
    /// the whole word the press selected.
    press: Option<PreviewCaret>,
    /// The dragged range, once the pointer has moved off the press position.
    range: Option<(PreviewCaret, PreviewCaret)>,
    /// The clicked word, tinted wherever it occurs.
    occurrence: Option<String>,
}

/// What the preview tints behind its text: the open Find query, the clicked
/// word and the dragged range.
#[derive(Clone, Copy, Default)]
struct PreviewMarks<'a> {
    query: Option<&'a CompiledQuery>,
    selected: Option<&'a str>,
    range: Option<(PreviewCaret, PreviewCaret)>,
}

impl PreviewMarks<'_> {
    /// The bytes of one span that the dragged range covers, if any.
    fn span_range(&self, block: usize, span: usize, len: usize) -> Option<Range<usize>> {
        let (start, end) = self.range?;
        let (start, end) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        if block < start.block || block > end.block {
            return None;
        }
        let from = if block == start.block && span == start.span {
            start.byte
        } else {
            0
        };
        let to = if block == end.block && span == end.span {
            end.byte
        } else {
            len
        };
        let (from, to) = (from.min(len), to.min(len));
        (from < to).then_some(from..to)
    }
}

/// What is tinted behind one run of text. The number is the priority when two
/// marks start at the same byte: the lowest wins, so a dragged range sits over a
/// Find hit, and a Find hit over an occurrence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum RunKind {
    Selected = 0,
    Search = 1,
    Occurrence = 2,
    Plain = 3,
}

/// Where one tab's preview keeps its selection.
fn selection_id(tab_id: u64) -> egui::Id {
    egui::Id::unique(("md_preview_selection", tab_id))
}

/// The clicked word the preview is tinting for `tab_id`. The app's tests drive whole
/// frames and cannot name the private selection state, so they read it through here.
#[cfg(test)]
pub(crate) fn preview_occurrence(ctx: &egui::Context, tab_id: u64) -> Option<String> {
    ctx.data(|data| data.get_temp::<PreviewSelectionState>(selection_id(tab_id)))
        .and_then(|state| state.occurrence)
}

/// Pixels to scroll per frame while a drag is held near or past the preview's
/// top or bottom edge. Positive scrolls toward later content.
fn auto_scroll_step(pointer_y: f32, viewport: egui::Rect) -> f32 {
    const EDGE: f32 = 20.0;
    const MAX: f32 = 30.0;
    // Both terms are zero inside the middle of the viewport; outside it the
    // overshoot keeps adding speed, so far past the edge scrolls at full tilt.
    let above = (viewport.top() + EDGE - pointer_y).max(0.0);
    let below = (pointer_y - (viewport.bottom() - EDGE)).max(0.0);
    (((below - above) / EDGE) * 8.0).clamp(-MAX, MAX)
}

/// One painted body span: enough to turn a pointer position back into a caret
/// once the whole preview has been laid out.
#[derive(Clone)]
struct SpanHit {
    block: usize,
    span: usize,
    rect: egui::Rect,
    galley: std::sync::Arc<egui::Galley>,
}

impl SpanHit {
    /// The caret nearest `pos`, even when `pos` sits outside this span. A drag
    /// held past the viewport edge relies on that: the clamped pointer falls in
    /// the gap between paragraphs as often as on a line.
    fn caret(&self, pos: egui::Pos2) -> PreviewCaret {
        let local = pos.clamp(self.rect.min, self.rect.max) - self.rect.min;
        let char_index = self.galley.cursor_from_pos(local).index.0;
        PreviewCaret {
            block: self.block,
            span: self.span,
            byte: byte_of_char(&self.galley.job.text, char_index),
        }
    }

    fn distance_to(&self, pos: egui::Pos2) -> f32 {
        let clamped = pos.clamp(self.rect.min, self.rect.max);
        (clamped - pos).length_sq()
    }
}

/// The point a held drag hit-tests against. Near or past an edge it scrolls the
/// preview and clamps to the edge, so the selection keeps growing over the text
/// that scrolls under the pointer instead of stopping at the last visible line.
fn drag_pointer(ui: &Ui, selection: egui::Id) -> Option<egui::Pos2> {
    let pointer = ui.input(|input| input.pointer.interact_pos())?;
    let dragging = ui.input(|input| input.pointer.primary_down())
        && ui
            .data(|data| data.get_temp::<PreviewSelectionState>(selection))
            .is_some_and(|state| state.press.is_some());
    if !dragging {
        return Some(pointer);
    }
    let viewport = ui.clip_rect();
    let step = auto_scroll_step(pointer.y, viewport);
    if step != 0.0 {
        // `scroll_with_delta` counts the opposite way; no animation, or each
        // frame's step would be swallowed by the previous one's easing.
        ui.scroll_with_delta_animation(
            egui::vec2(0.0, -step),
            egui::style::ScrollAnimation::none(),
        );
        ui.ctx().request_repaint();
    }
    Some(egui::pos2(
        pointer
            .x
            .clamp(viewport.left() + 1.0, viewport.right() - 1.0),
        pointer
            .y
            .clamp(viewport.top() + 4.0, viewport.bottom() - 4.0),
    ))
}

/// Callers that can write the Markdown buffer apply the action after painting; the next
/// frame reparses the table from the edited buffer.
///
/// `search` is the open Find query: its matches are tinted the way the source
/// view tints them, in body text, table cells and fenced code blocks. Clicking a
/// word in the body selects it for this tab and tints every occurrence of it;
/// pressing and dragging across spans selects the covered text instead, painted
/// with the source view's selection colour, and scrolling the preview when the
/// drag is held past an edge. An Escape that neither the app nor a table editor
/// takes clears the selection.
#[allow(clippy::too_many_arguments)]
pub fn show_with_table_editing(
    ui: &mut Ui,
    doc: &MarkdownDoc,
    tab_id: u64,
    states: &mut TableUiStates,
    revision: u64,
    style: MarkdownStyle,
    allow_table_editing: bool,
    search: Option<&CompiledQuery>,
) -> Option<TableAction> {
    let selection = selection_id(tab_id);
    let state = ui
        .data(|data| data.get_temp::<PreviewSelectionState>(selection))
        .unwrap_or_default();
    let marks = PreviewMarks {
        query: search,
        selected: state.occurrence.as_deref(),
        range: state.range,
    };
    let hits = egui::Id::unique(("md_preview_hits", tab_id));
    ui.data_mut(|data| data.insert_temp(hits, Vec::<SpanHit>::new()));
    ui.data_mut(|data| data.insert_temp(highlight_budget_id(), HIGHLIGHT_CHARS_PER_FRAME));
    let mut pointer = None;
    let vertical = style.vertical as f32;
    ui.add_space(vertical);
    let header_margin = column_margin(ui.available_width(), style);
    ui.horizontal(|ui| {
        ui.add_space(header_margin);
        ui.label(
            RichText::new(if allow_table_editing {
                "Rendered Markdown \u{00b7} text is read-only; tables have controls"
            } else {
                "Rendered Markdown \u{00b7} read-only"
            })
            .size(11.0)
            .color(theme::muted()),
        );
    });
    ui.add_space(2.0);
    let action = egui::ScrollArea::vertical()
        .id_salt(("markdown_scroll", tab_id))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            pointer = drag_pointer(ui, selection);
            let available = ui.available_width();
            let horizontal = column_margin(available, style);
            let table_action = ui
                .horizontal(|ui| {
                ui.add_space(horizontal);
                ui.vertical(|ui| {
                    ui.set_width((available - 2.0 * horizontal).max(0.0));
                    if doc.truncated {
                        ui.label(
                            RichText::new(
                                "Preview truncated (large file or very complex Markdown). Switch to Source to view the whole file.",
                            )
                            .size(12.0)
                            .color(theme::destructive()),
                        );
                        ui.add_space(8.0);
                    }
                    if doc.blocks.is_empty() {
                        ui.label(RichText::new("This Markdown file is empty.").color(theme::muted()));
                        return None;
                    }
                    let mut paint = BlockPaint {
                        tab_id,
                        states,
                        revision,
                        allow_table_editing,
                        marks,
                        hits,
                        style,
                    };
                    // Only the blocks in view are painted. Each block's height
                    // is measured once; a later frame adds that height as space
                    // for a block it skips, so the scroll bar and every block
                    // below keep their place.
                    let heights_id = block_heights_id(tab_id);
                    let width = ui.available_width();
                    let blocks = doc.blocks.len();
                    let mut cache = ui
                        .data(|data| data.get_temp::<BlockHeights>(heights_id))
                        .filter(|cache| cache.reusable(revision, style, blocks));
                    let mut changed = cache.is_none();
                    if let Some(cache) = cache.as_mut()
                        && (cache.width - width).abs() >= 0.5
                    {
                        // The window was resized. Keep the heights as a first
                        // guess so every block stays roughly in place, and
                        // measure them again a few at a time: laying out the
                        // whole document in one frame stalls the resize.
                        cache.width = width;
                        cache.measured.fill(false);
                        cache.cursor = 0;
                        changed = true;
                    }
                    let mut heights = cache
                        .as_ref()
                        .map(|cache| cache.heights.clone())
                        .unwrap_or_else(|| vec![0.0; blocks]);
                    let mut measured = cache
                        .as_ref()
                        .map(|cache| cache.measured.clone())
                        .unwrap_or_else(|| vec![false; blocks]);
                    let mut cursor = cache.as_ref().map(|cache| cache.cursor).unwrap_or(0);
                    let known = heights.iter().any(|height| *height > 0.0);
                    let clip = ui.clip_rect();
                    let mut action = None;
                    for (index, block) in doc.blocks.iter().enumerate() {
                        // One table rewrite per frame: later tables are read-only.
                        if action.is_some() {
                            paint.allow_table_editing = false;
                        }
                        let top = ui.cursor().top();
                        let height = heights[index];
                        let off_screen = known
                            && height > 0.0
                            && (top + height <= clip.top() || top >= clip.bottom());
                        if off_screen {
                            ui.add_space(height);
                        } else {
                            let next = render_block(ui, block, index, &mut paint);
                            if action.is_none() {
                                action = next;
                            }
                            let drawn = ui.cursor().top() - top;
                            if drawn > 0.0 && (height - drawn).abs() > 1.0 {
                                heights[index] = drawn;
                                changed = true;
                            }
                            if !measured[index] {
                                measured[index] = true;
                                changed = true;
                            }
                        }
                        ui.add_space(6.0);
                    }
                    // Fill in the heights that the resize has not reached yet,
                    // a few per frame, so no frame lays out the whole document.
                    if refill_heights(
                        ui,
                        doc,
                        &mut heights,
                        &mut measured,
                        &mut cursor,
                        tab_id,
                        revision,
                        marks,
                        style,
                    ) {
                        changed = true;
                        // Keep filling them in on the next frames, even idle.
                        ui.ctx().request_repaint();
                    }
                    if changed {
                        ui.data_mut(|data| {
                            data.insert_temp(
                                heights_id,
                                BlockHeights {
                                    revision,
                                    width,
                                    style,
                                    blocks,
                                    heights,
                                    measured,
                                    cursor,
                                },
                            );
                        });
                    }
                    action
                })
                .inner
            })
            .inner;
            ui.add_space(vertical);
            table_action
        })
        .inner;
    let painted = ui
        .data(|data| data.get_temp::<Vec<SpanHit>>(hits))
        .unwrap_or_default();
    clear_selection_on_escape(ui, selection);
    apply_preview_selection(ui, &painted, selection, pointer);
    action
}

/// Escape clears the preview selection, but only a press no closer consumer took:
/// the app claims the key when it dismisses a panel, and the table editors above
/// claim it when they cancel an edit, so one keystroke dismisses one thing. This
/// runs after the content is painted for the same reason, and claims nothing when
/// there is no selection to clear.
fn clear_selection_on_escape(ui: &Ui, selection: egui::Id) {
    let state = ui
        .data(|data| data.get_temp::<PreviewSelectionState>(selection))
        .unwrap_or_default();
    if state == PreviewSelectionState::default() {
        return;
    }
    if ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        ui.data_mut(|data| data.insert_temp(selection, PreviewSelectionState::default()));
    }
}

/// Turns the pointer into a preview selection: a press selects the word under
/// it, and a held drag extends the range to the span nearest the pointer.
fn apply_preview_selection(
    ui: &Ui,
    hits: &[SpanHit],
    selection: egui::Id,
    pointer: Option<egui::Pos2>,
) {
    let Some(pos) = pointer else {
        return;
    };
    let (pressed, down) = ui.input(|input| {
        (
            input.pointer.primary_pressed(),
            input.pointer.primary_down(),
        )
    });
    if pressed {
        let Some(hit) = hits.iter().find(|hit| hit.rect.contains(pos)) else {
            return;
        };
        let caret = hit.caret(pos);
        let occurrence = word_at(&hit.galley.job.text, caret.byte);
        ui.data_mut(|data| {
            data.insert_temp(
                selection,
                PreviewSelectionState {
                    press: Some(caret),
                    range: None,
                    occurrence,
                },
            );
        });
    } else if down {
        let press = ui
            .data(|data| data.get_temp::<PreviewSelectionState>(selection))
            .and_then(|state| state.press);
        let Some(press) = press else {
            return;
        };
        let Some(hit) = hits
            .iter()
            .min_by(|left, right| left.distance_to(pos).total_cmp(&right.distance_to(pos)))
        else {
            return;
        };
        let caret = hit.caret(pos);
        if caret == press {
            return;
        }
        ui.data_mut(|data| {
            data.insert_temp(
                selection,
                PreviewSelectionState {
                    press: Some(press),
                    range: Some((press, caret)),
                    occurrence: None,
                },
            );
        });
    }
}

/// The requested side margin, reduced only when the window is too narrow to
/// preserve a usable text column.
fn effective_horizontal_margin(available: f32, requested: u32) -> f32 {
    let maximum = ((available - MIN_CONTENT_WIDTH) / 2.0).max(0.0);
    (requested as f32).min(maximum)
}

/// The side margin for the text column. A content width limit only adds
/// margin, so the column stays centered and never grows past the limit.
fn column_margin(available: f32, style: MarkdownStyle) -> f32 {
    let margin = effective_horizontal_margin(available, style.horizontal);
    if style.content_width == 0 {
        return margin;
    }
    let centered = ((available - style.content_width as f32) / 2.0).max(0.0);
    margin.max(centered)
}

/// Measured height of every block of the document on screen. A later frame
/// uses it to skip the blocks that are off screen. The key covers the document,
/// its style and its block count. A new width keeps the heights as a first
/// guess and measures them again in the background.
#[derive(Clone)]
struct BlockHeights {
    revision: u64,
    width: f32,
    style: MarkdownStyle,
    blocks: usize,
    heights: Vec<f32>,
    /// Blocks whose height is measured at `width`.
    measured: Vec<bool>,
    /// Where the background pass continues.
    cursor: usize,
}

impl BlockHeights {
    fn reusable(&self, revision: u64, style: MarkdownStyle, blocks: usize) -> bool {
        self.revision == revision && self.blocks == blocks && self.style == style
    }
}

fn block_heights_id(tab_id: u64) -> egui::Id {
    egui::Id::unique(("md_block_heights", tab_id))
}

/// Blocks the background pass measures in one frame. A block costs about 0.04 ms
/// to lay out, so this keeps a resize frame under about 3 ms.
const REFILL_BLOCKS_PER_FRAME: usize = 64;

/// Tables and diagrams the background pass measures in one frame. One of them
/// can cost as much as many paragraphs.
const SLOW_BLOCKS_PER_FRAME: usize = 2;

/// Code characters one preview frame may highlight.
///
/// The first frame of a 409 KB document holds 283 fences, and colouring every
/// one of them before the page appears costs about 0.2 s. A fence over the
/// budget paints in the plain text colour now and takes its colour on a later
/// frame. The font and the layout stay the same, so nothing moves.
const HIGHLIGHT_CHARS_PER_FRAME: usize = 20_000;

/// Where a preview pass keeps what is left of its highlight budget.
fn highlight_budget_id() -> egui::Id {
    egui::Id::unique("md_highlight_budget")
}

/// A table or a diagram costs about as much to lay out as many paragraphs, so
/// the background pass measures only a couple of them per frame. Their heights
/// do change with the width, so they must be measured again after a resize.
fn slow_to_lay_out(block: &Block) -> bool {
    match &block.kind {
        BlockKind::Table { .. } => true,
        BlockKind::Code { lang, .. } => lang
            .as_deref()
            .is_some_and(|language| language.eq_ignore_ascii_case("mermaid")),
        _ => false,
    }
}

/// Measures the next blocks whose height is unknown at the current width and
/// returns true when it changed a height. The blocks are laid out in a hidden
/// child ui, so only their heights leave the pass; nothing of it is drawn.
#[allow(clippy::too_many_arguments)]
fn refill_heights(
    ui: &mut Ui,
    doc: &MarkdownDoc,
    heights: &mut [f32],
    measured: &mut [bool],
    cursor: &mut usize,
    tab_id: u64,
    revision: u64,
    marks: PreviewMarks<'_>,
    style: MarkdownStyle,
) -> bool {
    if *cursor >= doc.blocks.len() && measured.iter().all(|done| *done) {
        return false;
    }
    let width = ui.available_width();
    let mut scratch = ui.new_child(egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(
        egui::Pos2::ZERO,
        egui::vec2(width, 100_000.0),
    )));
    scratch.set_clip_rect(egui::Rect::NOTHING);
    let mut states = TableUiStates::default();
    let hits = egui::Id::unique(("md_measure_hits", tab_id));
    scratch.data_mut(|data| data.insert_temp(hits, Vec::<SpanHit>::new()));
    let mut paint = BlockPaint {
        tab_id,
        states: &mut states,
        revision,
        allow_table_editing: false,
        marks,
        hits,
        style,
    };
    // Rounding up heights does not need colours, and the blocks in view have
    // the first claim on the frame's highlight budget.
    let saved = ui.data(|data| data.get_temp::<usize>(highlight_budget_id()));
    ui.data_mut(|data| data.insert_temp(highlight_budget_id(), 0usize));
    let mut changed = false;
    let mut done = 0;
    let mut slow = 0;
    while *cursor < doc.blocks.len() && done < REFILL_BLOCKS_PER_FRAME {
        let index = *cursor;
        if !measured[index] && slow >= SLOW_BLOCKS_PER_FRAME && slow_to_lay_out(&doc.blocks[index])
        {
            // Leave the rest of the pass for a later frame rather than spend this
            // one on a table or a diagram.
            break;
        }
        *cursor += 1;
        if measured[index] {
            continue;
        }
        let block = &doc.blocks[index];
        if slow_to_lay_out(block) {
            slow += 1;
        }
        let top = scratch.cursor().top();
        render_block(&mut scratch, block, index, &mut paint);
        let height = scratch.cursor().top() - top;
        if height > 0.0 {
            heights[index] = height;
            measured[index] = true;
            changed = true;
        }
        done += 1;
    }
    match saved {
        Some(saved) => {
            ui.data_mut(|data| {
                data.insert_temp(highlight_budget_id(), saved);
            });
        }
        None => {
            ui.data_mut(|data| {
                data.remove_temp::<usize>(highlight_budget_id());
            });
        }
    }
    changed
}

/// `highlight_block_cached`, but one frame pays for a bounded amount of new code
/// text. `None` means "paint it plain for now": a repaint is asked for, so the
/// colour arrives on a later frame.
#[cfg(feature = "syntax")]
fn highlight_within_budget(
    ui: &Ui,
    lang: Option<&str>,
    text: &str,
    style: MarkdownStyle,
) -> Option<std::sync::Arc<Vec<crate::syntax::StyledSpan>>> {
    let id = highlight_budget_id();
    let allowed = match ui.data(|data| data.get_temp::<usize>(id)) {
        Some(0) => false,
        Some(left) if left < text.len() => {
            // `0usize`: a bare `0` would store an i32 under the same key and
            // leave the usize the budget is read from untouched.
            ui.data_mut(|data| data.insert_temp(id, 0usize));
            false
        }
        Some(left) => {
            ui.data_mut(|data| data.insert_temp(id, left - text.len()));
            true
        }
        // No frame budget is set: a direct paint, or a test.
        None => true,
    };
    if !allowed {
        ui.ctx().request_repaint();
        return None;
    }
    crate::syntax::highlight_block_cached(lang, text, style.code())
}

/// What every block of one rendered document shares. Grouping it keeps the
/// block painters to a few arguments.
struct BlockPaint<'a> {
    tab_id: u64,
    states: &'a mut TableUiStates,
    revision: u64,
    allow_table_editing: bool,
    marks: PreviewMarks<'a>,
    hits: egui::Id,
    style: MarkdownStyle,
}

fn render_block(
    ui: &mut Ui,
    block: &Block,
    index: usize,
    paint: &mut BlockPaint<'_>,
) -> Option<TableAction> {
    if block.indent > 0 {
        ui.horizontal(|ui| {
            ui.add_space(block.indent as f32 * 18.0);
            ui.vertical(|ui| render_block_quoted(ui, block, index, paint))
        })
        .inner
        .inner
    } else {
        render_block_quoted(ui, block, index, paint)
    }
}

fn render_block_quoted(
    ui: &mut Ui,
    block: &Block,
    index: usize,
    paint: &mut BlockPaint<'_>,
) -> Option<TableAction> {
    if block.quote > 0 {
        ui.horizontal(|ui| {
            ui.add_space(block.quote as f32 * 14.0);
            ui.label(RichText::new("\u{2502}").monospace().color(theme::muted()));
            ui.vertical(|ui| render_block_body(ui, block, index, paint))
        })
        .inner
        .inner
    } else {
        render_block_body(ui, block, index, paint)
    }
}

fn render_block_body(
    ui: &mut Ui,
    block: &Block,
    index: usize,
    paint: &mut BlockPaint<'_>,
) -> Option<TableAction> {
    let style = paint.style;
    let (marks, hits) = (paint.marks, paint.hits);
    let body = style.body();
    match &block.kind {
        BlockKind::Heading { level, spans } => {
            render_spans(
                ui,
                spans,
                heading_size(*level, body),
                true,
                index,
                marks,
                hits,
            );
            ui.add_space((body * 0.3).round());
            None
        }
        BlockKind::Paragraph(spans) => {
            render_spans(ui, spans, body, false, index, marks, hits);
            None
        }
        BlockKind::ListItem {
            depth,
            marker,
            spans,
        } => {
            ui.horizontal(|ui| {
                ui.add_space(*depth as f32 * 18.0);
                ui.label(RichText::new(marker).color(theme::accent()));
                ui.add_space(6.0);
                ui.vertical(|ui| render_spans(ui, spans, body, false, index, marks, hits));
            });
            None
        }
        BlockKind::Code { lang, text } => {
            if lang
                .as_deref()
                .is_some_and(|language| language.eq_ignore_ascii_case("mermaid"))
            {
                render_mermaid(ui, text, index, paint.tab_id, marks, style);
            } else {
                render_code_block(ui, lang.as_deref(), text, index, marks, style);
            }
            None
        }
        BlockKind::Rule => {
            ui.separator();
            None
        }
        BlockKind::Table {
            head,
            rows,
            align,
            source,
        } => render_table(
            ui,
            TableData {
                head,
                rows,
                align,
                source: source.as_ref(),
            },
            index,
            paint,
        ),
    }
}

fn render_code_block(
    ui: &mut Ui,
    lang: Option<&str>,
    text: &str,
    index: usize,
    marks: PreviewMarks<'_>,
    style: MarkdownStyle,
) {
    let size = code_size(style.body());
    ui.add_space(2.0);
    egui::Frame::NONE
        .fill(theme::secondary())
        .inner_margin(8)
        .show(ui, |ui| {
            if let Some(lang) = lang {
                ui.label(
                    RichText::new(lang)
                        .size((size * 0.85).round())
                        .color(theme::muted()),
                );
            }
            egui::ScrollArea::horizontal()
                .id_salt(("md_code", index))
                .show(ui, |ui| {
                    render_code_text(ui, lang, text, marks, style);
                });
        });
}

/// Appends `text[start..end]` in `color`, split at the Find runs so matches get
/// a tint behind them. Used by fenced code blocks, where one layout job is
/// built from syntax spans instead of rich-text labels.
#[cfg(feature = "syntax")]
fn append_tinted(
    job: &mut LayoutJob,
    text: &str,
    start: usize,
    end: usize,
    color: egui::Color32,
    hits: &[(Range<usize>, RunKind)],
    size: f32,
) {
    let font = egui::FontId::monospace(size);
    let mut at = start;
    for (range, kind) in hits {
        if range.end <= at || range.start >= end {
            continue;
        }
        let lo = at.max(range.start);
        let hi = end.min(range.end);
        if lo > at {
            job.append(
                &text[at..lo],
                0.0,
                TextFormat {
                    font_id: font.clone(),
                    color,
                    ..Default::default()
                },
            );
        }
        let mut format = TextFormat {
            font_id: font.clone(),
            color,
            ..Default::default()
        };
        format.background = run_fill(*kind);
        job.append(&text[lo..hi], 0.0, format);
        at = hi;
    }
    if at < end {
        job.append(
            &text[at..end],
            0.0,
            TextFormat {
                font_id: font,
                color,
                ..Default::default()
            },
        );
    }
}

fn render_code_text(
    ui: &mut Ui,
    lang: Option<&str>,
    text: &str,
    marks: PreviewMarks<'_>,
    style: MarkdownStyle,
) {
    let size = code_size(style.body());
    let trimmed = text.trim_end_matches('\n');
    let hits = mark_runs(marks, trimmed, None);
    #[cfg(not(feature = "syntax"))]
    let _ = lang;
    #[cfg(feature = "syntax")]
    if let Some(spans) = highlight_within_budget(ui, lang, text, style) {
        use eframe::egui::text::TextWrapping;

        let mut job = LayoutJob {
            wrap: TextWrapping::no_max_width(),
            ..Default::default()
        };
        let mut cursor = 0usize;
        for span in spans.iter() {
            let start = span.start.min(trimmed.len());
            let end = span.end.min(trimmed.len());
            if start > cursor {
                append_tinted(&mut job, trimmed, cursor, start, theme::text(), &hits, size);
            }
            if end > start {
                append_tinted(&mut job, trimmed, start, end, span.color, &hits, size);
            }
            cursor = cursor.max(end);
        }
        if cursor < trimmed.len() {
            append_tinted(
                &mut job,
                trimmed,
                cursor,
                trimmed.len(),
                theme::text(),
                &hits,
                size,
            );
        }
        ui.add(egui::Label::new(job));
        return;
    }
    let mut job = LayoutJob::default();
    for (range, kind) in &hits {
        job.append(
            &trimmed[range.clone()],
            0.0,
            TextFormat {
                font_id: egui::FontId::monospace(size),
                color: theme::text(),
                background: run_fill(*kind),
                ..Default::default()
            },
        );
    }
    ui.add(egui::Label::new(job));
}

/// Renders a Mermaid fenced block with the pure-Rust `egui-mermaid` renderer. Supported diagram
/// types are drawn natively and never load a webview, script, image or URL. Unsupported or
/// invalid source falls back to the original code block with an explanatory notice. Panics are
/// caught in unwinding builds; release builds use `panic = "abort"`, where a renderer panic is
/// fatal, so the vendored parser and painter remain the last line of defence there.
#[derive(Clone, Debug)]
struct MermaidViewState {
    source_hash: u64,
    natural: egui::Vec2,
    kind: String,
    error: Option<String>,
    zoom: f32,
    pan: egui::Vec2,
    auto_scaled: bool,
    manual_view: bool,
    last_width: f32,
}

impl Default for MermaidViewState {
    fn default() -> Self {
        Self {
            source_hash: 0,
            natural: egui::Vec2::ZERO,
            kind: String::new(),
            error: None,
            zoom: 1.0,
            pan: egui::Vec2::ZERO,
            auto_scaled: false,
            manual_view: false,
            last_width: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct MermaidGeometry {
    viewport: egui::Vec2,
    display_scale: f32,
    content: egui::Vec2,
    base: egui::Vec2,
    offset: egui::Vec2,
    max_pan: egui::Vec2,
}

fn mermaid_hash(source: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    source.hash(&mut hasher);
    hasher.finish()
}

fn mermaid_natural_size(diagram: &egui_mermaid::layout::Diagram) -> Option<egui::Vec2> {
    egui_mermaid::natural_size(diagram).map(|(width, height)| egui::Vec2::new(width, height))
}

fn mermaid_kind(diagram: &egui_mermaid::layout::Diagram) -> &'static str {
    use egui_mermaid::layout::Diagram;
    match diagram {
        Diagram::Flow(_) => "flowchart",
        Diagram::Sequence(_) => "sequence",
        Diagram::Pie(_) => "pie",
        Diagram::Gantt(_) => "gantt",
        Diagram::Journey(_) => "journey",
        Diagram::Git(_) => "git",
        _ => "diagram",
    }
}

fn mermaid_view_state(ui: &egui::Ui, source: &str, state_id: egui::Id) -> MermaidViewState {
    let source_hash = mermaid_hash(source);
    if let Some(state) = ui.data(|data| data.get_temp::<MermaidViewState>(state_id))
        && state.source_hash == source_hash
    {
        return state;
    }

    let mut state = MermaidViewState {
        source_hash,
        ..MermaidViewState::default()
    };
    let parsed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        egui_mermaid::parse(ui, source)
    }));
    match parsed {
        Ok(egui_mermaid::layout::Diagram::Unsupported(kind)) => {
            state.kind = kind;
            state.error = Some(
                "This Mermaid diagram type is not supported by the built-in renderer.".to_owned(),
            );
        }
        Ok(diagram) => {
            state.kind = mermaid_kind(&diagram).to_owned();
            if let Some(natural) = mermaid_natural_size(&diagram) {
                state.natural = natural;
            } else {
                state.error = Some("The Mermaid diagram has no drawable size.".to_owned());
            }
        }
        Err(_) => {
            state.error = Some("The Mermaid renderer failed safely; showing source.".to_owned());
        }
    }
    state
}

/// Fits a diagram to the available width and keeps the zoom/pan math in one
/// place. The renderer paints at the final display scale so text stays crisp
/// instead of magnifying a previously rasterized layer.
fn mermaid_geometry(
    natural: egui::Vec2,
    width: f32,
    max_height: f32,
    zoom: f32,
    pan: egui::Vec2,
) -> MermaidGeometry {
    let fit = mermaid_fit_scale(natural, width);
    let zoom = zoom.clamp(MERMAID_MIN_ZOOM, MERMAID_MAX_ZOOM);
    let display_scale = (fit * zoom).max(0.01);
    let content = natural * display_scale;
    let min_height = MERMAID_MIN_VIEWPORT_HEIGHT.min(max_height);
    let max_height = max_height.max(min_height);
    let viewport_height = (natural.y * fit).clamp(min_height, max_height);
    let viewport = egui::Vec2::new(width, viewport_height);
    let base = egui::Vec2::new(
        if content.x <= width {
            (width - content.x) * 0.5
        } else {
            0.0
        },
        if content.y <= viewport_height {
            (viewport_height - content.y) * 0.5
        } else {
            0.0
        },
    );
    let max_pan = egui::Vec2::new(
        (content.x - width).max(0.0),
        (content.y - viewport_height).max(0.0),
    );
    let offset = base + egui::Vec2::new(pan.x.clamp(-max_pan.x, 0.0), pan.y.clamp(-max_pan.y, 0.0));
    MermaidGeometry {
        viewport,
        display_scale,
        content,
        base,
        offset,
        max_pan,
    }
}

fn mermaid_fit_scale(natural: egui::Vec2, width: f32) -> f32 {
    (width.max(1.0) / natural.x.max(1.0)).clamp(0.001, 1.0)
}

fn mermaid_initial_zoom(natural: egui::Vec2, width: f32) -> f32 {
    let fit = mermaid_fit_scale(natural, width);
    if fit < MERMAID_MIN_READABLE {
        (MERMAID_MIN_READABLE / fit).clamp(1.0, MERMAID_MAX_ZOOM)
    } else {
        1.0
    }
}

fn render_mermaid(
    ui: &mut Ui,
    text: &str,
    index: usize,
    tab_id: u64,
    marks: PreviewMarks<'_>,
    style: MarkdownStyle,
) {
    let too_large = text.len() > MAX_MERMAID_BYTES;
    let source = if too_large {
        prefix_on_char_boundary(text, MAX_MERMAID_BYTES)
    } else {
        text
    };
    let sanitized = strip_mermaid_actions(source);
    let source = sanitized.trim();
    let too_large = too_large || source.is_empty();

    ui.add_space(2.0);
    // Each diagram gets its own egui ID namespace: egui-mermaid uses fixed internal IDs.
    ui.push_id(("md_mermaid", tab_id, index), |ui| {
        let state_id = egui::Id::unique(("mermaid_view", tab_id, index));
        let mut state = if too_large {
            MermaidViewState::default()
        } else {
            mermaid_view_state(ui, source, state_id)
        };
        egui::Frame::NONE
            .fill(theme::secondary())
            .inner_margin(8)
            .show(ui, |ui| {
                let width = ui.available_width().max(1.0);
                if !state.auto_scaled && !too_large && state.error.is_none() {
                    state.zoom = mermaid_initial_zoom(state.natural, width);
                    state.pan = egui::Vec2::ZERO;
                    state.auto_scaled = true;
                    state.last_width = width;
                } else if (state.last_width - width).abs() > 0.5 {
                    if !state.manual_view {
                        state.zoom = mermaid_initial_zoom(state.natural, width);
                        state.pan = egui::Vec2::ZERO;
                    }
                    state.last_width = width;
                }
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("MERMAID")
                            .size(10.0)
                            .strong()
                            .color(theme::muted()),
                    );
                    if !state.kind.is_empty() {
                        ui.label(
                            RichText::new(&state.kind)
                                .size(10.0)
                                .color(theme::muted_dim()),
                        );
                    }
                    let hint = mermaid_geometry(
                        state.natural,
                        width,
                        MERMAID_MAX_VIEWPORT_HEIGHT,
                        state.zoom,
                        state.pan,
                    );
                    if hint.max_pan.x > 0.0 || hint.max_pan.y > 0.0 {
                        ui.label(
                            RichText::new("drag / scroll to pan")
                                .size(9.0)
                                .color(theme::muted_dim()),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button("Copy")
                            .on_hover_text("Copy the Mermaid source")
                            .clicked()
                        {
                            ui.ctx().copy_text(text.to_owned());
                        }
                        if state.error.is_none() && !too_large {
                            if ui
                                .small_button("Fit")
                                .on_hover_text("Reset zoom and pan")
                                .clicked()
                            {
                                state.zoom = 1.0;
                                state.pan = egui::Vec2::ZERO;
                                state.auto_scaled = true;
                                state.manual_view = false;
                                state.last_width = width;
                            }
                            if ui
                                .small_button("+")
                                .on_hover_text("Zoom in (Ctrl+scroll over the diagram)")
                                .clicked()
                            {
                                state.zoom = (state.zoom * 1.2).min(MERMAID_MAX_ZOOM);
                                state.manual_view = true;
                            }
                            if ui.small_button("-").on_hover_text("Zoom out").clicked() {
                                state.zoom = (state.zoom / 1.2).max(MERMAID_MIN_ZOOM);
                                state.manual_view = true;
                            }
                            let geometry = mermaid_geometry(
                                state.natural,
                                width,
                                MERMAID_MAX_VIEWPORT_HEIGHT,
                                state.zoom,
                                state.pan,
                            );
                            let effective_scale = geometry.display_scale;
                            ui.label(
                                RichText::new(format!("{:.0}%", effective_scale * 100.0))
                                    .size(10.0)
                                    .color(theme::muted_dim()),
                            );
                        }
                    });
                });
                if too_large {
                    render_mermaid_fallback(
                        ui,
                        index,
                        "Diagram is empty or exceeds the 32 KiB render limit; showing source.",
                        text,
                        marks,
                        style,
                    );
                    ui.data_mut(|data| data.insert_temp(state_id, state.clone()));
                    return;
                }
                if let Some(error) = state.error.clone() {
                    render_mermaid_fallback(ui, index, &error, text, marks, style);
                    ui.data_mut(|data| data.insert_temp(state_id, state.clone()));
                    return;
                }

                ui.add_space(2.0);
                let mut geometry = mermaid_geometry(
                    state.natural,
                    width,
                    MERMAID_MAX_VIEWPORT_HEIGHT,
                    state.zoom,
                    state.pan,
                );
                let (viewport_rect, _) =
                    ui.allocate_exact_size(geometry.viewport, egui::Sense::hover());
                let parent_layer = ui.layer_id();
                let canvas_layer =
                    egui::LayerId::new(parent_layer.order, ui.scope_id().with("mermaid_canvas"));
                ui.ctx().set_sublayer(parent_layer, canvas_layer);
                // egui-mermaid uses scroll areas internally, which would capture drags. A
                // transparent layer above the canvas owns pan and zoom input instead. Keep it
                // out of the way while the fitted diagram has nothing to pan, so normal mouse
                // wheel scrolling still moves the Markdown page.
                let has_overflow = geometry.max_pan.x > 0.0 || geometry.max_pan.y > 0.0;
                let response = if has_overflow {
                    let input_layer =
                        egui::LayerId::new(parent_layer.order, ui.scope_id().with("mermaid_input"));
                    ui.ctx().set_sublayer(canvas_layer, input_layer);
                    let input_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .layer_id(input_layer)
                            .max_rect(viewport_rect)
                            .sense(egui::Sense::click_and_drag()),
                    );
                    input_ui
                        .interact(
                            viewport_rect,
                            input_ui.scope_id().with("pan"),
                            egui::Sense::click_and_drag(),
                        )
                        .on_hover_text(
                            "Drag or scroll to pan · Ctrl+scroll to zoom · double-click to fit",
                        )
                } else {
                    ui.interact(
                        viewport_rect,
                        ui.scope_id().with("mermaid_hover"),
                        egui::Sense::hover(),
                    )
                };
                let pointer_zoom = ui.ctx().input(|input| input.zoom_delta());
                let scroll_delta = ui.ctx().input(|input| input.smooth_scroll_delta);
                let pan_delta = if geometry.max_pan.y <= 0.0 && geometry.max_pan.x > 0.0 {
                    egui::vec2(scroll_delta.y, 0.0)
                } else {
                    scroll_delta
                };
                if has_overflow
                    && response.hovered()
                    && (pointer_zoom - 1.0).abs() <= 0.0001
                    && pan_delta.length_sq() > 0.0
                {
                    state.pan += pan_delta;
                    state.manual_view = true;
                    ui.ctx().input_mut(|input| {
                        input.smooth_scroll_delta = egui::Vec2::ZERO;
                    });
                }
                if response.hovered() && (pointer_zoom - 1.0).abs() > 0.0001 {
                    let pointer = ui
                        .ctx()
                        .input(|input| input.pointer.hover_pos())
                        .unwrap_or_else(|| viewport_rect.center());
                    let anchor = pointer - viewport_rect.min;
                    let old_local = (anchor - geometry.base - state.pan) / geometry.display_scale;
                    state.zoom =
                        (state.zoom * pointer_zoom).clamp(MERMAID_MIN_ZOOM, MERMAID_MAX_ZOOM);
                    state.manual_view = true;
                    let next = mermaid_geometry(
                        state.natural,
                        width,
                        MERMAID_MAX_VIEWPORT_HEIGHT,
                        state.zoom,
                        egui::Vec2::ZERO,
                    );
                    state.pan = anchor - next.base - old_local * next.display_scale;
                    ui.ctx().input_mut(|input| {
                        input.smooth_scroll_delta = egui::Vec2::ZERO;
                    });
                }
                if response.dragged_by(egui::PointerButton::Primary) {
                    state.pan += response.drag_delta();
                    state.manual_view = true;
                }
                if response.double_clicked() {
                    state.zoom = 1.0;
                    state.pan = egui::Vec2::ZERO;
                    state.auto_scaled = true;
                    state.manual_view = false;
                    state.last_width = width;
                }
                geometry = mermaid_geometry(
                    state.natural,
                    width,
                    MERMAID_MAX_VIEWPORT_HEIGHT,
                    state.zoom,
                    state.pan,
                );
                state.pan = geometry.offset - geometry.base;
                if response.hovered() {
                    ui.ctx().set_cursor_icon(if response.dragged() {
                        egui::CursorIcon::Grabbing
                    } else if geometry.max_pan.x > 0.0 || geometry.max_pan.y > 0.0 {
                        egui::CursorIcon::Grab
                    } else {
                        egui::CursorIcon::Default
                    });
                }

                ui.painter()
                    .rect_filled(viewport_rect, 4.0, theme::dominant());
                let to_global = egui::emath::TSTransform::from_translation(
                    viewport_rect.min.to_vec2() + geometry.offset,
                );
                ui.ctx().set_transform_layer(canvas_layer, to_global);
                let mut child =
                    ui.new_child(egui::UiBuilder::new().layer_id(canvas_layer).max_rect(
                        egui::Rect::from_min_size(egui::Pos2::ZERO, geometry.content),
                    ));
                child.set_clip_rect(to_global.inverse() * viewport_rect);
                let rendered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    egui_mermaid::diagram_scaled(&mut child, source, geometry.display_scale)
                }));
                match rendered {
                    Ok(Ok(_)) => {}
                    Ok(Err(kind)) => {
                        paint_mermaid_error(ui, viewport_rect, "Diagram could not be rendered");
                        render_mermaid_fallback(
                            ui,
                            index,
                            &format!("Mermaid diagram not rendered: {kind}"),
                            text,
                            marks,
                            style,
                        );
                    }
                    Err(_) => {
                        paint_mermaid_error(ui, viewport_rect, "Diagram could not be rendered");
                        render_mermaid_fallback(
                            ui,
                            index,
                            "Mermaid renderer failed safely; showing source.",
                            text,
                            marks,
                            style,
                        );
                    }
                }
                ui.data_mut(|data| data.insert_temp(state_id, state.clone()));
            });
    });
}

fn paint_mermaid_error(ui: &Ui, rect: egui::Rect, message: &str) {
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        message,
        egui::FontId::proportional(12.0),
        theme::destructive(),
    );
}

fn render_mermaid_fallback(
    ui: &mut Ui,
    index: usize,
    message: &str,
    text: &str,
    marks: PreviewMarks<'_>,
    style: MarkdownStyle,
) {
    ui.label(
        RichText::new(message)
            .size(12.0)
            .color(theme::destructive()),
    );
    egui::CollapsingHeader::new("Show source")
        .id_salt(("md_mermaid_fallback", index))
        .show(ui, |ui| {
            egui::ScrollArea::horizontal()
                .id_salt(("md_mermaid_fallback_code", index))
                .show(ui, |ui| render_code_text(ui, None, text, marks, style));
        });
}

/// `click` directives can request navigation or callbacks in Mermaid. Whim has no interactive
/// links inside diagrams, so remove those lines before handing untrusted source to the parser.
fn strip_mermaid_actions(source: &str) -> Cow<'_, str> {
    let has_actions = source.lines().any(|line| {
        let trimmed = line.trim_start();
        trimmed.starts_with("click ") || trimmed.starts_with("click\t")
    });
    if !has_actions {
        return Cow::Borrowed(source);
    }
    Cow::Owned(
        source
            .lines()
            .filter(|line| {
                let trimmed = line.trim_start();
                !trimmed.starts_with("click ") && !trimmed.starts_with("click\t")
            })
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

fn prefix_on_char_boundary(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TableCell {
    /// `0` is the header, `1..` are data rows.
    row: usize,
    col: usize,
}

#[derive(Clone, Debug, Default)]
struct TableUiState {
    selected: Option<TableCell>,
    editing: Option<TableCell>,
    editor: String,
    original: String,
    focus_requested: bool,
    revision: u64,
    /// A cell commit and a new edit can happen in one frame. Keep that new
    /// editor alive across the source revision produced by the commit.
    preserve_editing_after_revision: bool,
}

/// Per-table selection/editor state, owned by the tab rather than egui so a
/// pending cell edit can be committed before save, close, or a view toggle.
#[derive(Clone, Debug, Default)]
pub struct TableUiStates {
    tables: HashMap<usize, TableUiState>,
}

impl TableUiStates {
    fn state_mut(&mut self, index: usize) -> &mut TableUiState {
        self.tables.entry(index).or_default()
    }

    pub fn has_pending_edit(&self) -> bool {
        self.tables.values().any(|state| state.editing.is_some())
    }

    /// Marks a cell edit as successfully written to the document. The editor is
    /// only cleared here, after the source rewrite has been applied.
    pub fn finish_edit(&mut self, index: usize) {
        if let Some(state) = self.tables.get_mut(&index) {
            state.editing = None;
            state.editor.clear();
            state.original.clear();
            state.focus_requested = false;
        }
    }

    #[cfg(test)]
    pub(crate) fn pending_editor_for_test(&self, index: usize) -> Option<(&str, &str)> {
        self.tables
            .get(&index)
            .filter(|state| state.editing.is_some())
            .map(|state| (state.editor.as_str(), state.original.as_str()))
    }

    /// Drop all table UI state, e.g. when a different file is loaded into a tab.
    pub fn clear(&mut self) {
        self.tables.clear();
    }

    #[cfg(test)]
    pub(crate) fn set_pending_for_test(
        &mut self,
        index: usize,
        revision: u64,
        text: &str,
        original: &str,
    ) {
        let state = self.state_mut(index);
        let cell = TableCell { row: 1, col: 0 };
        state.selected = Some(cell);
        state.editing = Some(cell);
        state.editor = text.to_owned();
        state.original = original.to_owned();
        state.revision = revision;
    }
}

pub struct PendingTableEdit {
    pub index: usize,
    pub action: TableAction,
}

/// Builds rewrites for every active cell editor without waiting for Enter or
/// focus loss. The tab calls this before save, reload, close and view changes so
/// typed text cannot be lost, including editors in tables scrolled out of view.
/// Editors stay live until [`TableUiStates::finish_edit`] confirms the rewrite
/// was applied, so a failed source edit can be retried or cancelled.
pub fn pending_table_edits(
    states: &mut TableUiStates,
    doc: &MarkdownDoc,
    revision: u64,
) -> Vec<PendingTableEdit> {
    let mut edits = Vec::new();
    for (index, state) in &mut states.tables {
        let Some(cell) = state.editing else {
            continue;
        };
        if state.revision != revision {
            state.editing = None;
            state.editor.clear();
            state.original.clear();
            state.focus_requested = false;
            continue;
        }
        let text = state.editor.clone();
        let original = state.original.clone();
        if text == original {
            state.editing = None;
            state.editor.clear();
            state.original.clear();
            state.focus_requested = false;
            continue;
        }
        let Some(block) = doc.blocks.get(*index) else {
            continue;
        };
        let BlockKind::Table {
            head,
            rows,
            align,
            source: Some(source),
            ..
        } = &block.kind
        else {
            continue;
        };
        let columns = table_columns(head, rows, align);
        let mut padded = padded_table(head, rows, align, columns);
        let replacement = plain_cell(&text);
        if cell.row == 0 {
            let Some(target) = padded.0.get_mut(cell.col) else {
                continue;
            };
            *target = replacement;
        } else {
            let Some(target) = padded
                .1
                .get_mut(cell.row - 1)
                .and_then(|row| row.get_mut(cell.col))
            else {
                continue;
            };
            *target = replacement;
        }
        edits.push(PendingTableEdit {
            index: *index,
            action: TableAction {
                source: source.clone(),
                markdown: table_markdown(&padded.0, &padded.1, &padded.2),
            },
        });
    }
    edits
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TableOp {
    InsertRow(usize),
    DeleteRow(usize),
    InsertColumn(usize),
    DeleteColumn(usize),
}

fn table_columns(head: &[Vec<Span>], rows: &[Vec<Vec<Span>>], align: &[TableAlignment]) -> usize {
    head.len()
        .max(align.len())
        .max(rows.iter().map(Vec::len).max().unwrap_or(0))
        .max(1)
}

fn table_spans<'a>(
    head: &'a [Vec<Span>],
    rows: &'a [Vec<Vec<Span>>],
    cell: TableCell,
) -> &'a [Span] {
    if cell.row == 0 {
        head.get(cell.col).map(Vec::as_slice).unwrap_or(&[])
    } else {
        rows.get(cell.row - 1)
            .and_then(|row| row.get(cell.col))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

fn plain_cell_text(spans: &[Span]) -> String {
    spans.iter().map(|span| span.text.as_str()).collect()
}

fn plain_cell(text: &str) -> Vec<Span> {
    if text.is_empty() {
        return Vec::new();
    }
    vec![Span {
        text: text.to_owned(),
        bold: false,
        italic: false,
        code: false,
        strike: false,
        html: false,
        link: None,
    }]
}

type TableHead = Vec<Vec<Span>>;
type TableRows = Vec<Vec<Vec<Span>>>;
type PaddedTable = (TableHead, TableRows, Vec<TableAlignment>);

fn padded_table(
    head: &[Vec<Span>],
    rows: &[Vec<Vec<Span>>],
    align: &[TableAlignment],
    columns: usize,
) -> PaddedTable {
    let new_head = (0..columns)
        .map(|column| head.get(column).cloned().unwrap_or_default())
        .collect();
    let new_rows = rows
        .iter()
        .map(|row| {
            (0..columns)
                .map(|column| row.get(column).cloned().unwrap_or_default())
                .collect()
        })
        .collect();
    let new_align = (0..columns)
        .map(|column| align.get(column).copied().unwrap_or(TableAlignment::None))
        .collect();
    (new_head, new_rows, new_align)
}

#[derive(Clone, Copy)]
struct TableData<'a> {
    head: &'a [Vec<Span>],
    rows: &'a [Vec<Vec<Span>>],
    align: &'a [TableAlignment],
    source: Option<&'a Range<usize>>,
}

struct TableCellContext<'a> {
    editable: bool,
    index: usize,
    tab_id: u64,
    align: &'a [TableAlignment],
    marks: PreviewMarks<'a>,
    committed: &'a mut Option<(TableCell, String)>,
    /// Body text size, scaled into the cells and rows of this table.
    size: f32,
}

fn render_table(
    ui: &mut Ui,
    table_data: TableData<'_>,
    index: usize,
    paint: &mut BlockPaint<'_>,
) -> Option<TableAction> {
    use egui_extras::{Column, TableBuilder};

    let TableData {
        head,
        rows,
        align,
        source,
    } = table_data;
    let columns = table_columns(head, rows, align);
    let (tab_id, revision, marks) = (paint.tab_id, paint.revision, paint.marks);
    let editable = paint.allow_table_editing && source.is_some();
    let text_size = paint.style.body();
    let row_height = table_row_height(text_size);
    let state = paint.states.state_mut(index);
    if state.revision != revision {
        let preserve_editing = state.preserve_editing_after_revision;
        state.revision = revision;
        state.preserve_editing_after_revision = false;
        if !preserve_editing {
            state.editing = None;
            state.editor.clear();
            state.original.clear();
            state.focus_requested = false;
        }
    }
    if state
        .selected
        .is_some_and(|cell| cell.row > rows.len() || cell.col >= columns)
    {
        state.selected = None;
    }
    if state
        .editing
        .is_some_and(|cell| cell.row > rows.len() || cell.col >= columns)
    {
        state.editing = None;
    }

    let mut requested: Option<TableOp> = None;
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Table").size(11.0).color(theme::muted()))
            .on_hover_text(
                "Drag column edges to resize. Widths are view-only; Markdown has no width syntax.",
            );
        if editable {
            let selected = state.selected;
            let insert_row =
                selected.map_or(rows.len(), |cell| if cell.row == 0 { 0 } else { cell.row });
            let insert_col = selected.map_or(columns, |cell| (cell.col + 1).min(columns));
            let can_delete_row = selected.is_some_and(|cell| cell.row > 0);
            let can_delete_col = selected.is_some() && columns > 1;
            if ui
                .small_button("+ Row")
                .on_hover_text("Insert a row below the selected row")
                .clicked()
            {
                requested = Some(TableOp::InsertRow(insert_row));
            }
            if ui
                .add_enabled(can_delete_row, egui::Button::new("\u{2212} Row").small())
                .on_hover_text("Delete the selected row")
                .clicked()
            {
                requested = selected.map(|cell| TableOp::DeleteRow(cell.row - 1));
            }
            if ui
                .small_button("+ Column")
                .on_hover_text("Insert a column to the right of the selected column")
                .clicked()
            {
                requested = Some(TableOp::InsertColumn(insert_col));
            }
            if ui
                .add_enabled(can_delete_col, egui::Button::new("\u{2212} Column").small())
                .on_hover_text("Delete the selected column")
                .clicked()
            {
                requested = selected.map(|cell| TableOp::DeleteColumn(cell.col));
            }
            if ui
                .add_enabled(
                    selected.is_some() && state.editing.is_none(),
                    egui::Button::new("Edit").small(),
                )
                .on_hover_text("Edit the selected cell (useful for cells with links)")
                .clicked()
                && let Some(cell) = selected
            {
                state.selected = Some(cell);
                state.editing = Some(cell);
                state.editor = plain_cell_text(table_spans(head, rows, cell));
                state.original = state.editor.clone();
                state.focus_requested = false;
            }
            ui.separator();
            if let Some(cell) = selected {
                let where_ = if cell.row == 0 {
                    "Header".to_owned()
                } else {
                    format!("Row {} \u{00b7} Col {}", cell.row, cell.col + 1)
                };
                ui.label(RichText::new(where_).size(11.0).color(theme::muted()));
            } else {
                ui.label(
                    RichText::new(
                        "Select a cell, then Edit \u{00b7} double-click a plain cell \u{00b7} drag column edges to resize",
                    )
                    .size(11.0)
                    .color(theme::muted()),
                );
            }
        } else if source.is_none() {
            ui.label(
                RichText::new("(table is truncated)")
                    .size(11.0)
                    .color(theme::muted()),
            );
        } else {
            ui.label(
                RichText::new("(read-only here)")
                    .size(11.0)
                    .color(theme::muted()),
            )
            .on_hover_text("Tables inside quotes or list items can be edited from Source view.");
        }
    });

    let mut committed: Option<(TableCell, String)> = None;
    let width = (ui.available_width() / columns as f32).clamp(80.0, 220.0);
    let table_width = ui
        .available_width()
        .max((width + ui.spacing().item_spacing.x) * columns as f32);
    egui::ScrollArea::horizontal()
        .id_salt(("md_table_scroll", tab_id, index))
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.set_width(table_width);
            let mut builder = TableBuilder::new(ui)
                .id_salt(("md_table_table", tab_id, index))
                .striped(true)
                .resizable(editable)
                .sense(egui::Sense::click())
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .vscroll(false)
                .min_scrolled_height(0.0)
                .max_scroll_height(f32::INFINITY);
            for _ in 0..columns {
                builder = builder.column(
                    Column::initial(width)
                        .at_least(56.0)
                        .clip(true)
                        .resizable(editable),
                );
            }
            let table = builder.header((text_size * 2.0).round(), |mut header| {
                header.set_selected(state.selected.is_some_and(|cell| cell.row == 0));
                for column in 0..columns {
                    let cell = TableCell {
                        row: 0,
                        col: column,
                    };
                    let mut overlay = None;
                    let mut context = TableCellContext {
                        editable,
                        index,
                        tab_id,
                        align,
                        marks,
                        committed: &mut committed,
                        size: text_size,
                    };
                    let (_, cell_response) = header.col(|ui| {
                        overlay = render_table_cell(
                            ui,
                            state,
                            cell,
                            table_spans(head, rows, cell),
                            true,
                            &mut context,
                        );
                    });
                    handle_table_cell_response(
                        overlay.unwrap_or(cell_response),
                        cell,
                        table_spans(head, rows, cell),
                        state,
                        editable,
                    );
                }
            });
            table.body(|body| {
                body.rows(row_height, rows.len(), |mut row| {
                    let data_index = row.index();
                    let row_cell = data_index + 1;
                    row.set_selected(state.selected.is_some_and(|cell| cell.row == row_cell));
                    for column in 0..columns {
                        let cell = TableCell {
                            row: row_cell,
                            col: column,
                        };
                        let mut overlay = None;
                        let mut context = TableCellContext {
                            editable,
                            index,
                            tab_id,
                            align,
                            marks,
                            committed: &mut committed,
                            size: text_size,
                        };
                        let (_, cell_response) = row.col(|ui| {
                            overlay = render_table_cell(
                                ui,
                                state,
                                cell,
                                table_spans(head, rows, cell),
                                false,
                                &mut context,
                            );
                        });
                        handle_table_cell_response(
                            overlay.unwrap_or(cell_response),
                            cell,
                            table_spans(head, rows, cell),
                            state,
                            editable,
                        );
                    }
                });
            });
        });

    let source = source?;
    if requested.is_none() && committed.is_none() {
        return None;
    }
    let (mut new_head, mut new_rows, mut new_align) = padded_table(head, rows, align, columns);
    let committed_cell = committed.as_ref().map(|(cell, _)| *cell);
    if let Some((cell, text)) = committed {
        let replacement = plain_cell(&text);
        if cell.row == 0 {
            if let Some(target) = new_head.get_mut(cell.col) {
                *target = replacement;
            }
        } else if let Some(target) = new_rows
            .get_mut(cell.row - 1)
            .and_then(|row| row.get_mut(cell.col))
        {
            *target = replacement;
        }
        if state
            .editing
            .is_some_and(|editing| Some(editing) != committed_cell)
        {
            state.preserve_editing_after_revision = true;
        }
    }
    if let Some(op) = requested
        && let Some(next) = apply_table_op(
            &mut new_head,
            &mut new_rows,
            &mut new_align,
            op,
            state.selected,
        )
    {
        state.selected = Some(next);
    }
    if requested.is_some() {
        state.editing = None;
        state.editor.clear();
        state.original.clear();
        state.focus_requested = false;
    }
    Some(TableAction {
        source: source.clone(),
        markdown: table_markdown(&new_head, &new_rows, &new_align),
    })
}

fn apply_table_op(
    head: &mut Vec<Vec<Span>>,
    rows: &mut Vec<Vec<Vec<Span>>>,
    align: &mut Vec<TableAlignment>,
    op: TableOp,
    current: Option<TableCell>,
) -> Option<TableCell> {
    let columns = head.len().max(1);
    let current_col = current.map_or(0, |cell| cell.col).min(columns - 1);
    let current_row = current.map_or(0, |cell| cell.row).min(rows.len());
    match op {
        TableOp::InsertRow(at) => {
            let at = at.min(rows.len());
            rows.insert(at, vec![Vec::new(); columns]);
            Some(TableCell {
                row: at + 1,
                col: current_col,
            })
        }
        TableOp::DeleteRow(at) => {
            if at >= rows.len() {
                return None;
            }
            rows.remove(at);
            Some(TableCell {
                row: if rows.is_empty() {
                    0
                } else {
                    at.min(rows.len() - 1) + 1
                },
                col: current_col,
            })
        }
        TableOp::InsertColumn(at) => {
            let at = at.min(columns);
            head.insert(at, Vec::new());
            for row in rows.iter_mut() {
                row.insert(at, Vec::new());
            }
            let alignment = align
                .get(at.saturating_sub(1))
                .copied()
                .unwrap_or(TableAlignment::None);
            align.insert(at, alignment);
            Some(TableCell {
                row: current_row,
                col: at,
            })
        }
        TableOp::DeleteColumn(at) => {
            if columns <= 1 || at >= columns {
                return None;
            }
            head.remove(at);
            for row in rows.iter_mut() {
                if at < row.len() {
                    row.remove(at);
                }
            }
            if at < align.len() {
                align.remove(at);
            }
            Some(TableCell {
                row: current_row,
                col: at.min(columns - 2),
            })
        }
    }
}

fn handle_table_cell_response(
    response: egui::Response,
    cell: TableCell,
    spans: &[Span],
    state: &mut TableUiState,
    editable: bool,
) {
    let full = plain_cell_text(spans);
    let response = if full.chars().count() > 24 {
        response.on_hover_text(full)
    } else {
        response
    };
    if !editable || state.editing == Some(cell) {
        return;
    }
    if response.double_clicked() {
        state.selected = Some(cell);
        state.editing = Some(cell);
        state.editor = plain_cell_text(spans);
        state.original = state.editor.clone();
        state.focus_requested = false;
    } else if response.clicked() {
        state.selected = Some(cell);
    }
}

fn render_table_cell(
    ui: &mut Ui,
    state: &mut TableUiState,
    cell: TableCell,
    spans: &[Span],
    header: bool,
    context: &mut TableCellContext<'_>,
) -> Option<egui::Response> {
    if context.editable && state.editing == Some(cell) {
        let editor_id = ui.make_persistent_id((
            "md_table_editor",
            context.tab_id,
            context.index,
            cell.row,
            cell.col,
        ));
        let response = ui.add(
            egui::TextEdit::singleline(&mut state.editor)
                .id(editor_id)
                .frame(egui::Frame::NONE)
                .desired_width(f32::INFINITY),
        );
        if !state.focus_requested {
            response.request_focus();
            state.focus_requested = true;
        }
        // The editor is the closest consumer, so it takes the Escape it acts on
        // and the preview selection survives this press.
        let escape =
            ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let enter = ui.input(|input| input.key_pressed(egui::Key::Enter));
        if escape {
            state.editing = None;
            state.editor.clear();
            state.original.clear();
            state.focus_requested = false;
        } else if state.focus_requested
            && (response.lost_focus() || (response.has_focus() && enter))
        {
            let text = std::mem::take(&mut state.editor);
            let original = std::mem::take(&mut state.original);
            state.editing = None;
            state.focus_requested = false;
            if text != original {
                *context.committed = Some((cell, text));
            }
        }
        return None;
    }
    if state.selected == Some(cell) {
        ui.painter()
            .rect_filled(ui.max_rect(), 2.0, theme::accent().gamma_multiply(0.14));
    }
    let (marks, size) = (context.marks, context.size);
    match context
        .align
        .get(cell.col)
        .copied()
        .unwrap_or(TableAlignment::None)
    {
        TableAlignment::Right => {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                render_table_spans(ui, spans, header, true, marks, size);
            });
        }
        TableAlignment::Center => {
            ui.with_layout(
                egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
                |ui| render_table_spans(ui, spans, header, false, marks, size),
            );
        }
        TableAlignment::None | TableAlignment::Left => {
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                render_table_spans(ui, spans, header, false, marks, size);
            });
        }
    }
    if context.editable && !spans.iter().any(|span| span.link.is_some()) {
        // Stop short of the right edge so the column-resize grip added by
        // egui_extras stays draggable; the rest of the cell accepts select/edit.
        let mut rect = ui.max_rect();
        rect.max.x = (rect.max.x - 8.0).max(rect.min.x + 1.0);
        Some(ui.interact(
            rect,
            ui.make_persistent_id((
                "md_table_cell",
                context.tab_id,
                context.index,
                cell.row,
                cell.col,
            )),
            egui::Sense::click(),
        ))
    } else {
        None
    }
}

/// Draws one cell's spans. A right-aligned cell lays out from the right edge,
/// so `reversed` feeds the spans in reverse to keep the reading order correct.
fn render_table_spans(
    ui: &mut Ui,
    spans: &[Span],
    header: bool,
    reversed: bool,
    marks: PreviewMarks<'_>,
    size: f32,
) {
    ui.spacing_mut().item_spacing.x = 0.0;
    if spans.iter().all(|span| span.text.is_empty()) {
        ui.label(RichText::new(" ").size(size));
        return;
    }
    if reversed {
        for span in spans.iter().rev() {
            render_table_span(ui, span, header, marks, size);
        }
    } else {
        for span in spans {
            render_table_span(ui, span, header, marks, size);
        }
    }
}

fn render_table_span(ui: &mut Ui, span: &Span, header: bool, marks: PreviewMarks<'_>, size: f32) {
    if span.text.is_empty() {
        return;
    }
    let job = span_job(ui, span, size, header, marks, None);
    span_label(ui, span, job, true);
}

#[allow(clippy::too_many_arguments)]
fn render_spans(
    ui: &mut Ui,
    spans: &[Span],
    size: f32,
    strong: bool,
    block: usize,
    marks: PreviewMarks<'_>,
    hits: egui::Id,
) {
    ui.horizontal_wrapped(|ui| {
        render_spans_inline(ui, spans, size, strong, block, marks, hits);
    });
}

/// Splits `text` into consecutive runs, each labelled with what is tinted
/// behind it: Find hits first, then occurrences of the word selected in the
/// preview (the same exact-match rule the source view uses).
///
/// Spans are scanned one at a time, so a match that straddles a style boundary
/// (half bold, half plain) is not found. A zero-width match (e.g. `^`) steps one
/// character, which keeps the scan finite.
fn mark_runs(
    marks: PreviewMarks<'_>,
    text: &str,
    selected: Option<Range<usize>>,
) -> Vec<(Range<usize>, RunKind)> {
    let mut hits: Vec<(usize, usize, RunKind)> = Vec::new();
    if let Some(range) = selected.filter(|range| range.start < range.end) {
        hits.push((range.start, range.end, RunKind::Selected));
    }
    if let Some(query) = marks.query {
        let mut cursor = 0;
        while let Some((start, end)) = query.find_at(text, cursor) {
            if start < cursor {
                break;
            }
            if end <= start {
                let Some(next) = text[start..].chars().next() else {
                    break;
                };
                cursor = start + next.len_utf8();
                continue;
            }
            hits.push((start, end, RunKind::Search));
            cursor = end;
        }
    }
    if let Some(needle) = marks.selected.filter(|needle| !needle.is_empty()) {
        for start in memchr::memmem::find_iter(text.as_bytes(), needle.as_bytes()) {
            hits.push((start, start + needle.len(), RunKind::Occurrence));
        }
    }
    if hits.is_empty() {
        return vec![(0..text.len(), RunKind::Plain)];
    }
    // Lower kinds sort first at one offset and win where the marks overlap, so
    // the runs still tile the text exactly once.
    hits.sort_by_key(|(start, _, kind)| (*start, *kind as u8));
    let mut runs = Vec::new();
    let mut cursor = 0;
    for (start, end, kind) in hits {
        if start < cursor || end > text.len() || end <= start {
            continue;
        }
        if start > cursor {
            runs.push((cursor..start, RunKind::Plain));
        }
        runs.push((start..end, kind));
        cursor = end;
    }
    if cursor < text.len() {
        runs.push((cursor..text.len(), RunKind::Plain));
    }
    if runs.is_empty() {
        runs.push((0..text.len(), RunKind::Plain));
    }
    runs
}

/// The fill painted behind a run: none, a Find match, or an occurrence of the
/// selected word.
fn run_fill(kind: RunKind) -> egui::Color32 {
    match kind {
        RunKind::Plain => egui::Color32::TRANSPARENT,
        RunKind::Selected => theme::selection(),
        RunKind::Search => theme::search_inactive_fill(),
        RunKind::Occurrence => theme::occurrence_fill(),
    }
}

/// The span style as a [`TextFormat`], plus the tint for the run. Every span is
/// laid out as one wrapped job through this, highlighted or not: painting a
/// highlighted span as one label per run would offer a line break between the
/// runs and could cut a matched word in half at a line end.
fn span_format(ui: &Ui, span: &Span, size: f32, strong: bool, kind: RunKind) -> TextFormat {
    let visuals = &ui.style().visuals;
    let mut color = if strong || span.bold {
        visuals.strong_text_color()
    } else {
        visuals.text_color()
    };
    let mut background = if span.code {
        theme::secondary()
    } else {
        egui::Color32::TRANSPARENT
    };
    if span.html {
        color = theme::muted();
    }
    if let Some(url) = &span.link {
        color = if safe_link(url) {
            theme::accent()
        } else {
            theme::muted()
        };
    }
    let fill = run_fill(kind);
    if fill != egui::Color32::TRANSPARENT {
        background = fill;
    }
    TextFormat {
        font_id: egui::FontId::new(
            size,
            if span.code || span.html {
                egui::FontFamily::Monospace
            } else {
                egui::FontFamily::Proportional
            },
        ),
        color,
        italics: span.italic,
        strikethrough: if span.strike {
            egui::Stroke::new(1.0, color)
        } else {
            egui::Stroke::NONE
        },
        background,
        ..Default::default()
    }
}

/// One wrapped, styled layout for a span, tinted according to `marks`.
fn span_job(
    ui: &Ui,
    span: &Span,
    size: f32,
    strong: bool,
    marks: PreviewMarks<'_>,
    selected: Option<Range<usize>>,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    for (range, kind) in mark_runs(marks, &span.text, selected) {
        if range.is_empty() {
            continue;
        }
        job.append(
            &span.text[range],
            0.0,
            span_format(ui, span, size, strong, kind),
        );
    }
    job
}

/// Adds one span as a label, keeping the link behaviour of the span, and hands
/// back the response so the preview can turn a click into a selection.
fn span_label(
    ui: &mut Ui,
    span: &Span,
    text: impl Into<egui::WidgetText>,
    truncate: bool,
) -> egui::Response {
    let blocked = span.link.as_deref().is_some_and(|url| !safe_link(url));
    let widget = |text: egui::WidgetText| {
        let label = egui::Label::new(text).sense(egui::Sense::click());
        if truncate {
            label.truncate()
        } else {
            label.wrap()
        }
    };
    if let Some(url) = span.link.as_deref().filter(|url| safe_link(url)) {
        let response = ui.add(widget(text.into()));
        if response.clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url.to_string()));
        }
        return response.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    if blocked {
        return ui
            .add(widget(text.into()))
            .on_hover_text("Blocked unsafe link");
    }
    ui.add(widget(text.into()))
}

/// The word (letters, digits, `_` and `-`) around `byte`, if there is one.
fn word_at(text: &str, byte: usize) -> Option<String> {
    let mut byte = (0..=byte.min(text.len()))
        .rev()
        .find(|byte| text.is_char_boundary(*byte))
        .unwrap_or(0);
    if byte == text.len() && byte > 0 {
        // A click past the last character still means the word it follows.
        byte = text[..byte]
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index);
    }
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    let clicked = text[byte..].chars().next()?;
    if !is_word(clicked) {
        return None;
    }
    let start = text[..byte]
        .char_indices()
        .rev()
        .find(|(_, c)| !is_word(*c))
        .map_or(0, |(index, c)| index + c.len_utf8());
    let end = text[byte..]
        .char_indices()
        .find(|(_, c)| !is_word(*c))
        .map_or(text.len(), |(index, _)| byte + index);
    let word = text.get(start..end)?;
    word.chars()
        .any(|c| c.is_alphanumeric())
        .then(|| word.to_owned())
}

/// Byte offset of a character index in `text`.
fn byte_of_char(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map_or(text.len(), |(byte, _)| byte)
}

#[allow(clippy::too_many_arguments)]
fn render_spans_inline(
    ui: &mut Ui,
    spans: &[Span],
    size: f32,
    strong: bool,
    block: usize,
    marks: PreviewMarks<'_>,
    hits: egui::Id,
) {
    ui.spacing_mut().item_spacing.x = 0.0;
    for (span_index, span) in spans.iter().enumerate() {
        if span.text.is_empty() {
            continue;
        }
        // A span's text is laid out as one job, so the drag tint and the Find
        // tint never split a word across two labels.
        let selected = marks.span_range(block, span_index, span.text.len());
        let mut job = span_job(ui, span, size, strong, marks, selected);
        job.wrap.max_width = ui.available_width();
        let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
        let response = span_label(ui, span, galley.clone(), false);
        // Links keep their click, so a press on one never starts a selection.
        if span.link.is_some() {
            continue;
        }
        ui.data_mut(|data| {
            data.get_temp_mut_or_default::<Vec<SpanHit>>(hits)
                .push(SpanHit {
                    block,
                    span: span_index,
                    rect: response.rect,
                    galley,
                });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans_text(blocks: &[Block]) -> String {
        let mut out = String::new();
        for block in blocks {
            match &block.kind {
                BlockKind::Heading { spans, .. } | BlockKind::Paragraph(spans) => {
                    for span in spans {
                        out.push_str(&span.text);
                    }
                }
                BlockKind::ListItem { spans, .. } => {
                    for span in spans {
                        out.push_str(&span.text);
                    }
                }
                BlockKind::Code { text, .. } => out.push_str(text),
                BlockKind::Table { head, rows, .. } => {
                    let head_row = (!head.is_empty()).then_some(head);
                    for row in head_row.into_iter().chain(rows.iter()) {
                        for cell in row {
                            for span in cell {
                                out.push_str(&span.text);
                            }
                        }
                    }
                }
                BlockKind::Rule => {}
            }
        }
        out
    }

    #[test]
    fn mermaid_fence_is_kept_as_a_typed_code_block() {
        let doc = parse("```mermaid\ngraph TD\n  A --> B\n```", false);
        assert!(doc.blocks.iter().any(|block| matches!(
            &block.kind,
            BlockKind::Code { lang: Some(lang), text }
                if lang == "mermaid" && text.contains("A --> B")
        )));
    }

    #[test]
    fn mermaid_wide_diagrams_open_at_a_readable_scale() {
        assert_eq!(mermaid_initial_zoom(egui::vec2(500.0, 100.0), 720.0), 1.0);
        let wide = mermaid_initial_zoom(egui::vec2(2000.0, 100.0), 720.0);
        assert!((wide - 2.222_222).abs() < 0.0001);
    }

    #[test]
    fn mermaid_geometry_fits_wide_and_tall_diagrams() {
        let wide = mermaid_geometry(
            egui::vec2(1000.0, 500.0),
            500.0,
            520.0,
            1.0,
            egui::Vec2::ZERO,
        );
        assert!((wide.display_scale - 0.5).abs() < 0.0001);
        assert_eq!(wide.viewport, egui::vec2(500.0, 250.0));
        assert_eq!(wide.offset, egui::Vec2::ZERO);
        assert_eq!(wide.max_pan, egui::Vec2::ZERO);

        let small = mermaid_geometry(
            egui::vec2(200.0, 100.0),
            800.0,
            520.0,
            1.0,
            egui::Vec2::ZERO,
        );
        assert_eq!(small.display_scale, 1.0);
        assert_eq!(small.viewport, egui::vec2(800.0, 140.0));
        assert_eq!(small.offset, egui::vec2(300.0, 20.0));

        let tall = mermaid_geometry(
            egui::vec2(100.0, 1000.0),
            800.0,
            520.0,
            1.0,
            egui::vec2(0.0, -100.0),
        );
        assert_eq!(tall.viewport, egui::vec2(800.0, 520.0));
        assert_eq!(tall.max_pan, egui::vec2(0.0, 480.0));
        assert_eq!(tall.offset, egui::vec2(350.0, -100.0));
    }

    #[test]
    fn mermaid_wheel_pans_a_tall_diagram() {
        let doc = parse(
            "```mermaid\ngraph TD\n  A --> B\n  B --> C\n  C --> D\n  D --> E\n  E --> F\n  F --> G\n  G --> H\n  H --> I\n  I --> J\n  J --> K\n  K --> L\n```",
            false,
        );
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        let id = egui::Id::unique(("mermaid_view", 1, 0));
        let mut canvas = None;
        for _ in 0..2 {
            let mut frame = ctx.run_ui(input.clone(), |ui| {
                show(ui, &doc, 1, MarkdownStyle::default());
            });
            frame.textures_delta.clear();
            canvas = frame
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Rect(rect)
                        if rect.fill == theme::dominant()
                            && rect.rect.width() > 200.0
                            && rect.rect.height() >= MERMAID_MIN_VIEWPORT_HEIGHT =>
                    {
                        Some(rect.rect)
                    }
                    _ => None,
                });
        }
        let canvas = canvas.expect("diagram canvas");
        let mut wheel = input.clone();
        wheel.events = vec![
            egui::Event::PointerMoved(canvas.center()),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -120.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: egui::Modifiers::default(),
            },
        ];
        let mut frame = ctx.run_ui(wheel, |ui| {
            show(ui, &doc, 1, MarkdownStyle::default());
        });
        frame.textures_delta.clear();
        let state = ctx
            .data(|data| data.get_temp::<MermaidViewState>(id))
            .expect("mermaid view state");
        assert!(
            state.pan.y.abs() > 1.0,
            "wheel over a tall diagram should pan it, pan={:?}",
            state.pan
        );
    }

    #[test]
    fn mermaid_view_state_is_cached_across_frames() {
        let doc = parse("```mermaid\ngraph TD\n  Start --> Finish\n```", false);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        for _ in 0..2 {
            let mut frame = ctx.run_ui(input.clone(), |ui| {
                show(ui, &doc, 1, MarkdownStyle::default());
            });
            frame.textures_delta.clear();
        }
        let state = ctx
            .data(|data| {
                data.get_temp::<MermaidViewState>(egui::Id::unique(("mermaid_view", 1, 0)))
            })
            .expect("mermaid view state");
        assert!(state.natural.x > 0.0 && state.natural.y > 0.0);
        assert_eq!(state.zoom, 1.0);
        assert_eq!(state.pan, egui::Vec2::ZERO);
    }

    #[test]
    fn mermaid_drag_pans_a_zoomed_diagram() {
        let doc = parse(
            "```mermaid\ngraph LR\n  A[Start with an extremely long descriptive label] --> B[Second extremely long descriptive label]\n  B --> C[Third extremely long descriptive label]\n  C --> D[Fourth extremely long descriptive label]\n```",
            false,
        );
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        let id = egui::Id::unique(("mermaid_view", 1, 0));
        let mut canvas = None;
        for _ in 0..2 {
            let mut frame = ctx.run_ui(input.clone(), |ui| {
                show(ui, &doc, 1, MarkdownStyle::default());
            });
            frame.textures_delta.clear();
            canvas = frame
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Rect(rect)
                        if rect.fill == theme::dominant()
                            && rect.rect.width() > 200.0
                            && rect.rect.height() >= MERMAID_MIN_VIEWPORT_HEIGHT =>
                    {
                        Some(rect.rect)
                    }
                    _ => None,
                });
        }
        let canvas = canvas.expect("diagram canvas");
        let mut state = ctx
            .data(|data| data.get_temp::<MermaidViewState>(id))
            .expect("mermaid view state");
        state.zoom = 4.0;
        ctx.data_mut(|data| data.insert_temp(id, state));
        let mut frame = ctx.run_ui(input.clone(), |ui| {
            show(ui, &doc, 1, MarkdownStyle::default());
        });
        frame.textures_delta.clear();

        let mut pressed = input.clone();
        pressed.events = vec![
            egui::Event::PointerMoved(canvas.center()),
            egui::Event::PointerButton {
                pos: canvas.center(),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::default(),
            },
            egui::Event::PointerMoved(canvas.center() - egui::vec2(80.0, 0.0)),
        ];
        let mut frame = ctx.run_ui(pressed, |ui| {
            show(ui, &doc, 1, MarkdownStyle::default());
        });
        frame.textures_delta.clear();

        let mut dragged = input.clone();
        dragged.events = vec![egui::Event::PointerMoved(
            canvas.center() - egui::vec2(160.0, 0.0),
        )];
        let mut frame = ctx.run_ui(dragged, |ui| {
            show(ui, &doc, 1, MarkdownStyle::default());
        });
        frame.textures_delta.clear();
        let state = ctx
            .data(|data| data.get_temp::<MermaidViewState>(id))
            .expect("mermaid view state");
        let geometry = mermaid_geometry(
            state.natural,
            720.0,
            MERMAID_MAX_VIEWPORT_HEIGHT,
            state.zoom,
            state.pan,
        );
        assert!(
            state.pan.x < -1.0,
            "dragging the canvas should pan it, pan={:?} zoom={} natural={:?} max_pan={:?} canvas={:?}",
            state.pan,
            state.zoom,
            state.natural,
            geometry.max_pan,
            canvas
        );
    }

    #[test]
    fn mermaid_click_directives_are_removed() {
        let source = "graph TD\n  A --> B\n  click A \"https://example.com\"\n";
        let sanitized = strip_mermaid_actions(source);
        assert!(sanitized.contains("A --> B"));
        assert!(!sanitized.contains("click A"));
    }

    fn render_markdown_frames(
        doc: &MarkdownDoc,
        width: f32,
        height: f32,
        frames: usize,
    ) -> Vec<egui::FullOutput> {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, height),
            )),
            ..Default::default()
        };
        (0..frames)
            .map(|_| {
                let mut output = ctx.run_ui(input.clone(), |ui| {
                    show(ui, doc, 1, MarkdownStyle::default());
                });
                output.textures_delta.clear();
                output
            })
            .collect()
    }

    fn assert_shapes_are_finite(frame: &egui::FullOutput) {
        assert!(
            !frame.shapes.is_empty(),
            "a rendered document paints no shapes"
        );
        assert!(
            frame.shapes.len() < 20_000,
            "Markdown rendering created an unbounded number of widgets"
        );
        for clipped in &frame.shapes {
            let rect = clipped.shape.visual_bounding_rect();
            // `Rect::NOTHING` is the deliberately empty shape (egui uses infinities as
            // sentinels); it paints nothing and is not geometry from the renderer.
            if rect == egui::Rect::NOTHING {
                continue;
            }
            assert!(
                rect.min.x.is_finite()
                    && rect.min.y.is_finite()
                    && rect.max.x.is_finite()
                    && rect.max.y.is_finite(),
                "non-finite shape bounds: {rect:?}"
            );
            assert!(
                rect.width() >= 0.0 && rect.height() >= 0.0,
                "inverted shape bounds: {rect:?}"
            );
        }
    }

    /// Every Mermaid family the vendored renderer claims is exercised through the real
    /// Markdown view, not only through the crate's layout API. These are structural
    /// assertions over the painted shapes; no PNG snapshots are kept because the
    /// headless egui harness does not provide a byte-stable software rasterizer here.
    #[test]
    fn mermaid_render_matrix_covers_every_supported_kind() {
        let fixtures = [
            (
                "flowchart",
                "flowchart TD\n  A[Start] --> B{Choice}\n  B -->|yes| C[Done]\n  B -->|no| A\n",
            ),
            (
                "state",
                "stateDiagram-v2\n  [*] --> Still\n  Still --> Moving : push\n  Moving --> [*]\n",
            ),
            (
                "class",
                "classDiagram\n  class Animal {\n    +String name\n    +eat()\n  }\n  Animal <|-- Duck\n",
            ),
            (
                "er",
                "erDiagram\n  CUSTOMER ||--o{ ORDER : places\n  ORDER {\n    int id PK\n  }\n",
            ),
            (
                "mindmap",
                "mindmap\n  root((Plan))\n    Build\n      Kernels\n    Test\n",
            ),
            (
                "sequence",
                "sequenceDiagram\n  participant A as Alice\n  actor B as Bob\n  A->>B: Hello\n  B-->>A: Hi\n  loop Every minute\n    A->>A: think\n  end\n  Note over A,B: both\n",
            ),
            (
                "pie",
                "pie title Pets\n  \"Dogs\" : 386\n  \"Cats\" : 85.5\n",
            ),
            (
                "gantt",
                "gantt\n  title Release\n  dateFormat YYYY-MM-DD\n  section Build\n  Design :done, a1, 2026-01-01, 10d\n  Code :active, a2, after a1, 2w\n",
            ),
            (
                "journey",
                "journey\n  title My day\n  section Morning\n    Make tea: 5: Me\n    Commute: 2: Me, Cat\n  section Evening\n    Read: 4: Me\n",
            ),
            (
                "git",
                "gitGraph\n  commit\n  commit id: \"A\"\n  branch develop\n  checkout develop\n  commit\n  checkout main\n  merge develop\n",
            ),
        ];
        for (_kind, source) in fixtures {
            let doc = parse(&format!("```mermaid\n{source}```\n"), false);
            let frames = render_markdown_frames(&doc, 900.0, 700.0, 2);
            let frame = frames.last().expect("two rendered frames");
            assert_shapes_are_finite(frame);
        }
    }

    #[test]
    fn render_unsupported_mermaid_paints_an_inert_fallback() {
        let doc = parse(
            "```mermaid\nquadrantChart\n  title Reach\n  x-axis Low --> High\n```",
            false,
        );
        let frames = render_markdown_frames(&doc, 800.0, 600.0, 2);
        let frame = frames.last().expect("two rendered frames");
        assert_shapes_are_finite(frame);
        let mut texts = Vec::new();
        for clipped in &frame.shapes {
            collect_text(&clipped.shape, &mut texts);
        }
        assert!(
            texts
                .iter()
                .any(|(text, ..)| text.contains("not supported")),
            "unsupported diagrams should explain the fallback: {texts:?}"
        );
    }

    #[test]
    fn mermaid_render_smoke_is_bounded() {
        let doc = parse(
            "```mermaid\ngraph TD\n  Start --> Finish\n```\n\n```mermaid\nnot-a-real-diagram\n```",
            false,
        );
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        for _ in 0..2 {
            let mut frame = ctx.run_ui(input.clone(), |ui| {
                show(ui, &doc, 1, MarkdownStyle::default());
            });
            frame.textures_delta.clear();
        }
    }

    #[test]
    fn render_oversized_mermaid_falls_back_to_source_without_panicking() {
        let body = "A --> B\n".repeat(MAX_MERMAID_BYTES / 4);
        let doc = parse(&format!("```mermaid\ngraph TD\n{body}```"), false);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        let mut last = None;
        for _ in 0..2 {
            let mut frame = ctx.run_ui(input.clone(), |ui| {
                show(ui, &doc, 1, MarkdownStyle::default());
            });
            frame.textures_delta.clear();
            last = Some(frame);
        }
        let frame = last.expect("rendered frames");
        let mut texts = Vec::new();
        for clipped in &frame.shapes {
            collect_text(&clipped.shape, &mut texts);
        }
        assert!(
            texts.iter().any(|(text, ..)| text.contains("32 KiB")),
            "the oversized diagram should show its fallback notice: {texts:?}"
        );
    }

    #[test]
    fn headings_inline_and_code_blocks() {
        let doc = parse(
            "# Title\n\nA **bold** and *italic* and `code`.\n\n```rust\nfn main() {}\n```",
            false,
        );
        assert!(matches!(
            doc.blocks[0].kind,
            BlockKind::Heading { level: 1, .. }
        ));
        let text = spans_text(&doc.blocks);
        assert!(text.contains("A bold and italic and code."));
        assert!(doc
            .blocks
            .iter()
            .any(|b| matches!(&b.kind, BlockKind::Code { lang: Some(lang), text } if lang == "rust" && text.contains("fn main"))));
    }

    #[test]
    fn table_source_and_alignment_are_captured() {
        let source = "before\n\n| A | B |\n|:--|--:|\n| 1 | 2 |\n\nafter\n";
        let doc = parse(source, false);
        let (range, align) = doc
            .blocks
            .iter()
            .find_map(|block| match &block.kind {
                BlockKind::Table { source, align, .. } => {
                    source.clone().map(|range| (range, align))
                }
                _ => None,
            })
            .expect("table range");
        assert_eq!(
            align.as_slice(),
            &[TableAlignment::Left, TableAlignment::Right]
        );
        let text = &source[range];
        assert!(text.starts_with("| A | B |"));
        assert!(text.contains("| 1 | 2 |"));
        assert!(!text.contains("after"));
    }

    fn test_span(text: &str) -> Span {
        Span {
            text: text.to_owned(),
            bold: false,
            italic: false,
            code: false,
            strike: false,
            html: false,
            link: None,
        }
    }

    #[test]
    fn table_markdown_round_trips_styles_and_escapes() {
        let mut header = test_span("H|1");
        header.bold = true;
        let head = vec![vec![header], vec![test_span("H2")]];
        let mut code = test_span("a`b");
        code.code = true;
        let mut link = test_span("link");
        link.link = Some(Arc::from("https://example.test/a|b"));
        let rows = vec![vec![vec![code], vec![link]]];
        let markdown = table_markdown(&head, &rows, &[TableAlignment::Left, TableAlignment::Right]);
        let doc = parse(&markdown, false);
        let (new_head, new_rows, new_align) = doc
            .blocks
            .iter()
            .find_map(|block| match &block.kind {
                BlockKind::Table {
                    head, rows, align, ..
                } => Some((head, rows, align)),
                _ => None,
            })
            .expect("generated table parses");
        assert_eq!(new_head.len(), 2);
        assert_eq!(new_rows.len(), 1);
        assert_eq!(new_align, &[TableAlignment::Left, TableAlignment::Right]);
        assert_eq!(
            spans_text(&[Block {
                kind: BlockKind::Table {
                    head: new_head.clone(),
                    rows: new_rows.clone(),
                    align: new_align.clone(),
                    source: None,
                },
                quote: 0,
                indent: 0,
            }]),
            "H|1H2a`blink"
        );
        assert!(new_rows[0][1][0].link.is_some());
    }

    #[test]
    fn table_operations_preserve_shape_and_selection() {
        let cell = |text: &str| vec![test_span(text)];
        let mut head = vec![cell("A"), cell("B")];
        let mut rows = vec![vec![cell("1"), cell("2")]];
        let mut align = vec![TableAlignment::None, TableAlignment::Right];
        let next = apply_table_op(
            &mut head,
            &mut rows,
            &mut align,
            TableOp::InsertColumn(1),
            Some(TableCell { row: 1, col: 0 }),
        );
        assert_eq!(next, Some(TableCell { row: 1, col: 1 }));
        assert_eq!(head.len(), 3);
        assert_eq!(rows[0].len(), 3);
        assert_eq!(
            align,
            [
                TableAlignment::None,
                TableAlignment::None,
                TableAlignment::Right
            ]
        );

        let next = apply_table_op(
            &mut head,
            &mut rows,
            &mut align,
            TableOp::InsertRow(1),
            Some(TableCell { row: 1, col: 2 }),
        );
        assert_eq!(next, Some(TableCell { row: 2, col: 2 }));
        assert_eq!(rows.len(), 2);

        let next = apply_table_op(
            &mut head,
            &mut rows,
            &mut align,
            TableOp::DeleteRow(0),
            Some(TableCell { row: 2, col: 2 }),
        );
        assert_eq!(next, Some(TableCell { row: 1, col: 2 }));
        assert_eq!(rows.len(), 1);

        let next = apply_table_op(
            &mut head,
            &mut rows,
            &mut align,
            TableOp::DeleteColumn(1),
            Some(TableCell { row: 1, col: 2 }),
        );
        assert_eq!(next, Some(TableCell { row: 1, col: 1 }));
        assert_eq!(head.len(), 2);
        assert_eq!(align, [TableAlignment::None, TableAlignment::Right]);
    }

    #[test]
    fn list_and_table_are_structured() {
        let doc = parse("- one\n- two\n\n| A | B |\n|---|---|\n| 1 | 2 |\n", false);
        assert_eq!(
            doc.blocks
                .iter()
                .filter(|b| matches!(b.kind, BlockKind::ListItem { .. }))
                .count(),
            2
        );
        assert!(doc.blocks.iter().any(|b| matches!(
            &b.kind,
            BlockKind::Table { head, rows, .. } if head.len() == 2 && rows.len() == 1
        )));
    }

    #[test]
    fn list_continuations_keep_their_indent() {
        let doc = parse("- first\n\n  continuation\n", false);
        assert!(
            doc.blocks.iter().any(|b| {
                matches!(b.kind, BlockKind::ListItem { depth: 0, .. }) && b.indent == 0
            })
        );
        assert!(
            doc.blocks
                .iter()
                .any(|b| { matches!(b.kind, BlockKind::Paragraph(_)) && b.indent == 1 })
        );
    }

    #[test]
    fn model_budgets_stop_pathological_documents() {
        let many_blocks = "a\n\n".repeat(MAX_BLOCKS + 10);
        let doc = parse(&many_blocks, false);
        assert!(doc.truncated);
        assert_eq!(doc.blocks.len(), MAX_BLOCKS);

        let many_spans = "*a* ".repeat(MAX_SPANS);
        let doc = parse(&many_spans, false);
        assert!(doc.truncated);
        let spans = doc
            .blocks
            .iter()
            .map(|block| match &block.kind {
                BlockKind::Paragraph(spans) => spans.len(),
                _ => 0,
            })
            .sum::<usize>();
        assert!(spans <= MAX_SPANS + 1);

        let columns = MAX_TABLE_CELLS + 5;
        let mut table = String::from("|");
        for _ in 0..columns {
            table.push_str("a|");
        }
        table.push('\n');
        table.push('|');
        for _ in 0..columns {
            table.push_str("-|");
        }
        table.push('\n');
        let doc = parse(&table, false);
        assert!(doc.truncated, "oversized tables are cut by the cell budget");
        let (head, source) = doc
            .blocks
            .iter()
            .find_map(|block| match &block.kind {
                BlockKind::Table { head, source, .. } => Some((head, source)),
                _ => None,
            })
            .expect("the partial table is kept");
        assert!(!head.is_empty());
        assert!(head.len() <= MAX_TABLE_CELLS);
        assert!(source.is_none(), "a cut-off table must stay read-only");
    }

    #[test]
    fn huge_paragraphs_are_split_into_bounded_spans() {
        let text = "a".repeat(MAX_SPAN_BYTES * 2 + 5);
        let doc = parse(&text, false);
        let spans = match &doc.blocks.first().unwrap().kind {
            BlockKind::Paragraph(spans) => spans,
            other => panic!("expected paragraph, got {other:?}"),
        };
        assert!(spans.len() > 1);
        assert!(spans.iter().all(|span| span.text.len() <= MAX_SPAN_BYTES));
        assert_eq!(
            spans.iter().map(|span| span.text.len()).sum::<usize>(),
            text.len()
        );
    }

    #[test]
    fn huge_code_blocks_are_bounded() {
        let text = format!("```\n{}\n```", "x".repeat(MAX_CODE_BYTES + 10));
        let doc = parse(&text, false);
        assert!(doc.truncated);
        let code = doc
            .blocks
            .iter()
            .find_map(|block| match &block.kind {
                BlockKind::Code { text, .. } => Some(text),
                _ => None,
            })
            .expect("the partial code block is kept");
        assert_eq!(code.len(), MAX_CODE_BYTES);
        assert!(code.bytes().all(|byte| byte == b'x'));
    }

    #[test]
    fn html_is_inert_and_images_do_not_load() {
        let doc = parse(
            "<script>alert(1)</script>\n\n<img src=\"https://example.com/y.png\">\n\n![alt text](https://example.com/x.png)",
            false,
        );
        let html = doc.blocks.iter().flat_map(|b| match &b.kind {
            BlockKind::Paragraph(spans) => spans.iter(),
            _ => [].iter(),
        });
        assert!(
            html.into_iter()
                .any(|s| s.html && s.text.contains("script"))
        );
        let text = spans_text(&doc.blocks);
        assert!(text.contains("alt text"));
        assert!(text.contains("<img src="), "raw image tag stays inert text");
        assert!(
            text.contains("example.com/y.png"),
            "raw HTML is shown as text"
        );
        assert!(
            !text.contains("example.com/x.png"),
            "Markdown image URLs are not kept"
        );
    }

    #[test]
    fn only_safe_link_schemes_are_clickable() {
        assert!(safe_link("https://example.com"));
        assert!(safe_link("HTTPS://example.com"));
        assert!(safe_link("http://example.com"));
        assert!(safe_link("mailto:user@example.com"));
        assert!(!safe_link("javascript:alert(1)"));
        assert!(!safe_link("file:///C:/secret.txt"));
        assert!(!safe_link("data:text/html,x"));
        assert!(!safe_link("https://example.com/\nnext"));
        let long_url = format!("https://example.com/{}", "x".repeat(MAX_LINK_BYTES));
        assert!(!safe_link(&long_url));
        let doc = parse(
            "[bad](javascript:alert(1)) [entity](javascript&#x3A;alert(1)) [good](https://example.com)",
            false,
        );
        let links: Vec<_> = doc
            .blocks
            .iter()
            .flat_map(|b| match &b.kind {
                BlockKind::Paragraph(spans) => spans.iter(),
                _ => [].iter(),
            })
            .filter_map(|s| s.link.as_deref())
            .collect();
        assert_eq!(
            links,
            [
                "javascript:alert(1)",
                "javascript:alert(1)",
                "https://example.com"
            ]
        );
        assert!(!safe_link(links[0]));
        assert!(!safe_link(links[1]));
        assert!(safe_link(links[2]));

        let doc = parse(&format!("[long]({long_url})"), false);
        assert!(
            matches!(&doc.blocks[0].kind, BlockKind::Paragraph(spans) if spans[0].link.is_none())
        );
    }

    #[test]
    fn link_destinations_are_shared_between_inline_spans() {
        let doc = parse(
            "[**a** and **b**](https://example.com/a/really/long/destination)",
            false,
        );
        let links: Vec<_> = doc
            .blocks
            .iter()
            .flat_map(|block| match &block.kind {
                BlockKind::Paragraph(spans) => spans.iter(),
                _ => [].iter(),
            })
            .filter_map(|span| span.link.clone())
            .collect();
        assert!(links.len() >= 2);
        assert!(links.iter().all(|link| Arc::ptr_eq(link, &links[0])));
    }

    #[test]
    fn empty_and_truncated() {
        let doc = parse("", true);
        assert!(doc.blocks.is_empty());
        assert!(doc.truncated);
    }

    #[test]
    fn headings_scale_with_the_body_size() {
        assert_eq!(heading_size(1, 14.0), 26.0);
        assert_eq!(heading_size(2, 14.0), 22.0);
        assert_eq!(heading_size(3, 14.0), 19.0);
        assert_eq!(heading_size(4, 14.0), 17.0);
        assert_eq!(heading_size(5, 14.0), 15.0);
        assert_eq!(heading_size(6, 14.0), 15.0);
        // A bigger body makes bigger headings, and the order never changes.
        let sizes: Vec<f32> = (1..=6).map(|level| heading_size(level, 20.0)).collect();
        assert!(sizes.windows(2).all(|pair| pair[0] >= pair[1]));
        assert!(sizes[0] > 26.0, "headings grow with the body");
    }

    #[test]
    fn code_and_tables_scale_with_the_body_size() {
        assert_eq!(code_size(14.0), 13.0);
        assert_eq!(table_row_height(14.0), 26.0);
        assert!(code_size(26.0) > 20.0, "code text grows with the body");
        assert!(
            code_size(26.0) < 26.0,
            "code stays smaller than the body text"
        );
        assert!(
            table_row_height(26.0) > 40.0,
            "rows grow with the text so it still fits"
        );
        assert!(table_row_height(20.0) > table_row_height(14.0));
    }

    #[test]
    fn a_content_width_limit_centers_a_narrower_column() {
        let style = MarkdownStyle {
            horizontal: 32,
            content_width: 600,
            ..MarkdownStyle::default()
        };
        assert_eq!(column_margin(1400.0, style), 400.0);
        assert_eq!(
            column_margin(620.0, style),
            32.0,
            "the margin setting still wins on a medium window"
        );
        assert_eq!(
            column_margin(500.0, style),
            32.0,
            "a narrow window keeps the margins and drops the limit"
        );
        assert_eq!(
            column_margin(
                1400.0,
                MarkdownStyle {
                    content_width: 0,
                    ..style
                }
            ),
            32.0,
            "0 fills the window"
        );
    }

    #[test]
    fn egui_smoke_renders_every_block_kind() {
        let text = "# Heading\n\n> quoted **text**\n\n- one\n  - nested\n\n1. ordered\n\n```rust\nfn main() {}\n```\n\n| A | B |\n|---|---|\n| 1 | [link](https://example.com) |\n\n---\n\n![alt](https://example.com/x.png)\n\n<script>alert(1)</script>\n";
        let doc = parse(text, true);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        for _ in 0..2 {
            let mut full = ctx.run_ui(input.clone(), |ui| {
                show(
                    ui,
                    &doc,
                    1,
                    MarkdownStyle {
                        horizontal: 48,
                        vertical: 16,
                        ..MarkdownStyle::default()
                    },
                )
            });
            full.textures_delta.clear();
        }
    }

    #[test]
    fn editable_table_paints_selection_and_structure_controls() {
        let doc = parse("| A | B |\n| --- | --- |\n| 1 | 2 |\n", false);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 600.0),
            )),
            ..Default::default()
        };
        let mut texts = Vec::new();
        let mut states = TableUiStates::default();
        for _ in 0..2 {
            let mut frame = ctx.run_ui(input.clone(), |ui| {
                let _ = show_with_table_editing(
                    ui,
                    &doc,
                    1,
                    &mut states,
                    0,
                    MarkdownStyle {
                        horizontal: 32,
                        vertical: 12,
                        ..MarkdownStyle::default()
                    },
                    true,
                    None,
                );
            });
            frame.textures_delta.clear();
            texts.clear();
            for clipped in &frame.shapes {
                collect_text(&clipped.shape, &mut texts);
            }
        }
        let strings: Vec<&str> = texts.iter().map(|(text, ..)| text.as_str()).collect();
        assert!(strings.contains(&"Table"), "{strings:?}");
        assert!(strings.contains(&"+ Row"), "{strings:?}");
        assert!(strings.contains(&"+ Column"), "{strings:?}");
        for cell in ["A", "B", "1", "2"] {
            assert!(
                strings.contains(&cell),
                "missing cell {cell:?}: {strings:?}"
            );
        }
        assert!(
            strings
                .iter()
                .any(|text| text.contains("double-click a plain cell")),
            "{strings:?}"
        );
    }

    #[test]
    fn pending_cell_edit_commits_without_enter() {
        let doc = parse("| A | B |\n| --- | --- |\n| 1 | 2 |\n", false);
        let mut states = TableUiStates::default();
        let state = states.state_mut(0);
        state.selected = Some(TableCell { row: 1, col: 0 });
        state.editing = Some(TableCell { row: 1, col: 0 });
        state.editor = "19".to_owned();
        state.original = "1".to_owned();
        state.revision = 0;
        let edits = pending_table_edits(&mut states, &doc, 0);
        let action = edits
            .first()
            .expect("pending cell edit produces a rewrite")
            .action
            .clone();
        assert!(
            action.markdown.contains("| 19 | 2 |"),
            "{}",
            action.markdown
        );
        assert!(states.has_pending_edit());
        states.finish_edit(0);
        assert!(!states.has_pending_edit());

        let state = states.state_mut(0);
        state.editing = Some(TableCell { row: 1, col: 1 });
        state.editor = "stale".to_owned();
        state.original = "2".to_owned();
        state.revision = 0;
        let edits = pending_table_edits(&mut states, &doc, 1);
        assert!(edits.is_empty());
        assert!(!states.has_pending_edit());
    }

    #[test]
    fn pending_edits_in_multiple_tables_are_all_committed() {
        let doc = parse("| A |\n| --- |\n| 1 |\n\n| C |\n| --- |\n| 3 |\n", false);
        let mut states = TableUiStates::default();
        for (index, text, original) in [(0, "11", "1"), (1, "33", "3")] {
            let state = states.state_mut(index);
            let cell = TableCell { row: 1, col: 0 };
            state.selected = Some(cell);
            state.editing = Some(cell);
            state.editor = text.to_owned();
            state.original = original.to_owned();
            state.revision = 0;
        }
        let edits = pending_table_edits(&mut states, &doc, 0);
        assert_eq!(edits.len(), 2);
        assert!(edits.iter().any(|e| e.action.markdown.contains("| 11 |")));
        assert!(edits.iter().any(|e| e.action.markdown.contains("| 33 |")));
        assert!(states.has_pending_edit());
        states.finish_edit(0);
        states.finish_edit(1);
        assert!(!states.has_pending_edit());
    }

    #[test]
    fn dragging_a_column_edge_resizes_the_column() {
        let doc = parse("| A | B |\n| --- | --- |\n| 1 | 2 |\n", false);
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 600.0));
        let mut states = TableUiStates::default();
        let mut boundary = None;
        let mut before = None;
        let mut after = None;
        for frame_index in 0..6 {
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(frame_index as f64 * 0.1),
                ..Default::default()
            };
            if let Some((x, y)) = boundary {
                let pos = egui::pos2(x, y);
                raw.events.push(egui::Event::PointerMoved(pos));
                if frame_index == 1 {
                    raw.events.push(egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::default(),
                    });
                } else if frame_index == 2 {
                    raw.events
                        .push(egui::Event::PointerMoved(egui::pos2(x + 60.0, y)));
                } else if frame_index == 3 {
                    raw.events.push(egui::Event::PointerButton {
                        pos: egui::pos2(x + 60.0, y),
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::default(),
                    });
                }
            }
            let mut frame = ctx.run_ui(raw, |ui| {
                let _ = show_with_table_editing(
                    ui,
                    &doc,
                    1,
                    &mut states,
                    0,
                    MarkdownStyle {
                        horizontal: 32,
                        vertical: 12,
                        ..MarkdownStyle::default()
                    },
                    true,
                    None,
                );
            });
            frame.textures_delta.clear();
            let mut texts = Vec::new();
            for clipped in &frame.shapes {
                collect_text(&clipped.shape, &mut texts);
            }
            if let Some((_, x, _, y)) = texts.iter().find(|(text, ..)| text == "B") {
                if frame_index == 0 {
                    before = Some(*x);
                    boundary = Some((x - 3.0, y + 7.0));
                } else if frame_index == 5 {
                    after = Some(*x);
                }
            }
        }
        let before = before.expect("B header before resize");
        let after = after.expect("B header after resize");
        assert!(
            after > before + 20.0,
            "column B should move right after dragging the A/B edge: {before} -> {after}"
        );
    }

    #[test]
    fn clicking_add_row_returns_a_source_rewrite() {
        let doc = parse("| A | B |\n| --- | --- |\n| 1 | 2 |\n", false);
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 600.0));
        let mut target = None;
        let mut action = None;
        let mut states = TableUiStates::default();
        for frame_index in 0..4 {
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            if let Some(pos) = target {
                raw.events.push(egui::Event::PointerMoved(pos));
                if frame_index == 1 {
                    raw.events.push(egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::default(),
                    });
                } else if frame_index == 2 {
                    raw.events.push(egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::default(),
                    });
                }
            }
            let mut frame = ctx.run_ui(raw, |ui| {
                if let Some(next) = show_with_table_editing(
                    ui,
                    &doc,
                    1,
                    &mut states,
                    0,
                    MarkdownStyle {
                        horizontal: 32,
                        vertical: 12,
                        ..MarkdownStyle::default()
                    },
                    true,
                    None,
                ) {
                    action = Some(next);
                }
            });
            frame.textures_delta.clear();
            if frame_index == 0 {
                let mut texts = Vec::new();
                for clipped in &frame.shapes {
                    collect_text(&clipped.shape, &mut texts);
                }
                target = texts
                    .iter()
                    .find(|(text, ..)| text == "+ Row")
                    .map(|(_, x, width, y)| egui::pos2(x + width / 2.0, y + 7.0));
            }
        }
        let action = action.expect("the add-row action is produced");
        assert_eq!(action.markdown.lines().count(), 4, "{}", action.markdown);
        assert!(action.markdown.contains("|  |  |"), "{}", action.markdown);
        assert!(action.source.start <= action.source.end);
        let reparsed = parse(&action.markdown, false);
        let rows = reparsed
            .blocks
            .iter()
            .find_map(|block| match &block.kind {
                BlockKind::Table { rows, .. } => Some(rows),
                _ => None,
            })
            .expect("rewritten table parses");
        assert_eq!(rows.len(), 2, "{}", action.markdown);
    }

    #[test]
    fn double_click_cell_edit_commits_on_enter() {
        let doc = parse("| A | B |\n| --- | --- |\n| 1 | 2 |\n", false);
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 600.0));
        let mut target = None;
        let mut action = None;
        let mut states = TableUiStates::default();
        for frame_index in 0..9 {
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(frame_index as f64 * 0.1),
                ..Default::default()
            };
            if let Some(pos) = target {
                raw.events.push(egui::Event::PointerMoved(pos));
                if matches!(frame_index, 1..=4) {
                    raw.events.push(egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: matches!(frame_index, 1 | 3),
                        modifiers: egui::Modifiers::default(),
                    });
                }
            }
            if frame_index == 6 {
                raw.events.push(egui::Event::Text("9".to_owned()));
            }
            if frame_index == 7 {
                raw.events.push(egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::default(),
                });
            }
            let mut frame = ctx.run_ui(raw, |ui| {
                if let Some(next) = show_with_table_editing(
                    ui,
                    &doc,
                    1,
                    &mut states,
                    0,
                    MarkdownStyle {
                        horizontal: 32,
                        vertical: 12,
                        ..MarkdownStyle::default()
                    },
                    true,
                    None,
                ) {
                    action = Some(next);
                }
            });
            frame.textures_delta.clear();
            if frame_index == 0 {
                let mut texts = Vec::new();
                for clipped in &frame.shapes {
                    collect_text(&clipped.shape, &mut texts);
                }
                target = texts
                    .iter()
                    .find(|(text, ..)| text == "1")
                    .map(|(_, x, width, y)| egui::pos2(x + width / 2.0, y + 7.0));
            }
        }
        let action = action.expect("editing a cell returns a source rewrite");
        assert!(
            action.markdown.contains("| 19 | 2 |"),
            "{}",
            action.markdown
        );
    }

    #[test]
    fn margins_shrink_safely_in_narrow_windows() {
        assert_eq!(effective_horizontal_margin(800.0, 32), 32.0);
        assert_eq!(effective_horizontal_margin(800.0, 120), 120.0);
        assert_eq!(effective_horizontal_margin(200.0, 32), 32.0);
        assert_eq!(effective_horizontal_margin(160.0, 32), 20.0);
        assert_eq!(effective_horizontal_margin(100.0, 32), 0.0);
    }

    fn collect_text(shape: &egui::Shape, out: &mut Vec<(String, f32, f32, f32)>) {
        match shape {
            egui::Shape::Text(text) => out.push((
                text.galley.text().to_owned(),
                text.pos.x,
                text.galley.size().x,
                text.pos.y,
            )),
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect_text(shape, out);
                }
            }
            _ => {}
        }
    }

    fn query_marks(query: &CompiledQuery) -> PreviewMarks<'_> {
        PreviewMarks {
            query: Some(query),
            selected: None,
            range: None,
        }
    }

    #[test]
    fn mark_runs_split_a_span_at_query_matches() {
        let options = crate::search::SearchOptions::default();
        let query = CompiledQuery::new("alpha", options).expect("query compiles");
        assert_eq!(
            mark_runs(query_marks(&query), "alpha beta alpha", None),
            vec![
                (0..5, RunKind::Search),
                (5..11, RunKind::Plain),
                (11..16, RunKind::Search),
            ]
        );
        assert_eq!(
            mark_runs(PreviewMarks::default(), "alpha", None),
            vec![(0..5, RunKind::Plain)]
        );

        // Case-insensitive matching follows the Find options.
        let ci = CompiledQuery::new(
            "alpha",
            crate::search::SearchOptions {
                case_sensitive: false,
                ..options
            },
        )
        .expect("query compiles");
        assert_eq!(
            mark_runs(query_marks(&ci), "Alpha", None),
            vec![(0..5, RunKind::Search)]
        );

        // A regex query tints the matched text, not the whole span.
        let re = CompiledQuery::new(
            r"a\w+",
            crate::search::SearchOptions {
                regex: true,
                ..options
            },
        )
        .expect("query compiles");
        assert_eq!(
            mark_runs(query_marks(&re), "ab cd", None),
            vec![(0..2, RunKind::Search), (2..5, RunKind::Plain)]
        );

        // A zero-width pattern keeps every character and still terminates.
        let anchor = CompiledQuery::new(
            "^",
            crate::search::SearchOptions {
                regex: true,
                ..options
            },
        )
        .expect("query compiles");
        let runs = mark_runs(query_marks(&anchor), "ab", None);
        assert!(
            runs.iter().all(|(_, kind)| *kind == RunKind::Plain),
            "{runs:?}"
        );
        assert_eq!(
            runs.iter()
                .map(|(range, _)| &"ab"[range.clone()])
                .collect::<String>(),
            "ab"
        );
    }

    #[test]
    fn mark_runs_tint_every_occurrence_of_the_selected_word() {
        let marks = PreviewMarks {
            query: None,
            selected: Some("beta"),
            range: None,
        };
        assert_eq!(
            mark_runs(marks, "beta alpha beta", None),
            vec![
                (0..4, RunKind::Occurrence),
                (4..11, RunKind::Plain),
                (11..15, RunKind::Occurrence),
            ]
        );

        // A Find match wins where the two overlap, so runs still tile the text.
        let query = CompiledQuery::new("alpha", crate::search::SearchOptions::default())
            .expect("query compiles");
        let both = PreviewMarks {
            query: Some(&query),
            selected: Some("alpha"),
            range: None,
        };
        assert_eq!(
            mark_runs(both, "alpha", None),
            vec![(0..5, RunKind::Search)]
        );

        // A dragged range covers everything under it, Find matches included.
        let query = CompiledQuery::new("beta", crate::search::SearchOptions::default())
            .expect("query compiles");
        let dragged = PreviewMarks {
            query: Some(&query),
            selected: Some("beta"),
            range: None,
        };
        assert_eq!(
            mark_runs(dragged, "beta beta", Some(0..6)),
            vec![(0..6, RunKind::Selected), (6..9, RunKind::Plain)]
        );
    }

    #[test]
    fn word_at_picks_the_word_under_a_click() {
        assert_eq!(word_at("alpha beta", 0).as_deref(), Some("alpha"));
        assert_eq!(word_at("alpha beta", 7).as_deref(), Some("beta"));
        assert_eq!(word_at("alpha beta", 5), None, "the gap between words");
        assert_eq!(word_at("tab\there", 3), None, "punctuation is not a word");
        assert_eq!(word_at("caf\u{e9} noir", 4).as_deref(), Some("caf\u{e9}"));
        assert_eq!(word_at("end", 99).as_deref(), Some("end"));
    }

    /// Text of every galley section painted with `fill`.
    fn tinted_sections(shape: &egui::Shape, fill: egui::Color32, out: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => {
                for section in &text.galley.job.sections {
                    if section.format.background == fill {
                        let range = section.byte_range.clone();
                        out.push(
                            text.galley.job.text[usize::from(range.start)..usize::from(range.end)]
                                .to_owned(),
                        );
                    }
                }
            }
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    tinted_sections(shape, fill, out);
                }
            }
            _ => {}
        }
    }

    fn render_with_search(doc: &MarkdownDoc, search: Option<&CompiledQuery>) -> egui::FullOutput {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 700.0),
            )),
            ..Default::default()
        };
        let mut states = TableUiStates::default();
        let mut frame = None;
        for _ in 0..2 {
            let mut out = ctx.run_ui(input.clone(), |ui| {
                let _ = show_with_table_editing(
                    ui,
                    doc,
                    1,
                    &mut states,
                    0,
                    MarkdownStyle::default(),
                    false,
                    search,
                );
            });
            out.textures_delta.clear();
            frame = Some(out);
        }
        frame.expect("rendered frame")
    }

    #[test]
    fn search_keeps_a_matched_span_in_one_wrapped_run() {
        let doc = parse("alpha beta alpha\n", false);
        let query =
            CompiledQuery::new("alpha", crate::search::SearchOptions::default()).expect("query");
        let frame = render_with_search(&doc, Some(&query));

        let mut texts = Vec::new();
        for clipped in &frame.shapes {
            collect_text(&clipped.shape, &mut texts);
        }
        // One layout job for the whole span: separate labels per run would give
        // egui a break opportunity between them, cutting the word at a line end.
        assert!(
            texts.iter().any(|(text, ..)| text == "alpha beta alpha"),
            "the matched paragraph stays a single run: {texts:?}"
        );

        let mut tinted = Vec::new();
        for clipped in &frame.shapes {
            tinted_sections(&clipped.shape, theme::search_inactive_fill(), &mut tinted);
        }
        assert_eq!(
            tinted
                .iter()
                .filter(|text| text.as_str() == "alpha")
                .count(),
            2,
            "both matches are tinted: {tinted:?}"
        );
    }

    #[test]
    fn find_tints_body_text_table_cells_and_code_blocks() {
        let doc = parse(
            "# alpha heading\n\nalpha paragraph\n\n| a | b |\n|---|---|\n| alpha | x |\n\n```\nlet alpha = 1;\n```\n",
            false,
        );
        let query =
            CompiledQuery::new("alpha", crate::search::SearchOptions::default()).expect("query");
        let frame = render_with_search(&doc, Some(&query));

        let mut tinted = Vec::new();
        for clipped in &frame.shapes {
            tinted_sections(&clipped.shape, theme::search_inactive_fill(), &mut tinted);
        }
        assert_eq!(
            tinted
                .iter()
                .filter(|text| text.as_str() == "alpha")
                .count(),
            4,
            "heading, paragraph, table cell and code line are all tinted: {tinted:?}"
        );
    }

    #[test]
    fn clicking_a_word_selects_it_and_tints_its_occurrences() {
        let doc = parse("alpha beta alpha\n\nbeta\n", false);
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 600.0));
        let mut states = TableUiStates::default();
        let mut target = None;
        let mut tinted = Vec::new();
        for frame_index in 0..6 {
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(frame_index as f64 * 0.1),
                ..Default::default()
            };
            if let Some(pos) = target {
                raw.events.push(egui::Event::PointerMoved(pos));
                raw.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: frame_index == 2,
                    modifiers: egui::Modifiers::default(),
                });
                if frame_index == 3 {
                    raw.events.push(egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::default(),
                    });
                }
            }
            let mut frame = ctx.run_ui(raw, |ui| {
                let _ = show_with_table_editing(
                    ui,
                    &doc,
                    1,
                    &mut states,
                    0,
                    MarkdownStyle::default(),
                    false,
                    None,
                );
            });
            frame.textures_delta.clear();
            if frame_index == 1 {
                let mut texts = Vec::new();
                for clipped in &frame.shapes {
                    collect_text(&clipped.shape, &mut texts);
                }
                target = texts
                    .iter()
                    .find(|(text, ..)| text == "alpha beta alpha")
                    .map(|(_, x, _, y)| egui::pos2(x + 45.0, y + 7.0));
            }
            tinted.clear();
            if frame_index >= 4 {
                for clipped in &frame.shapes {
                    tinted_sections(&clipped.shape, theme::occurrence_fill(), &mut tinted);
                }
            }
        }

        let state = ctx
            .data(|data| data.get_temp::<PreviewSelectionState>(selection_id(1)))
            .unwrap_or_default();
        assert_eq!(state.occurrence.as_deref(), Some("beta"));
        assert_eq!(state.range, None, "a plain click selects no range");
        assert_eq!(
            tinted.iter().filter(|text| text.as_str() == "beta").count(),
            2,
            "the selected word is tinted everywhere it appears: {tinted:?}"
        );
    }

    #[test]
    fn dragging_across_spans_selects_the_covered_text() {
        let doc = parse("alpha **beta** gamma\n", false);
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 600.0));
        let mut states = TableUiStates::default();
        let mut press = None;
        let mut drag = None;
        let mut selected = Vec::new();
        for frame_index in 0..6 {
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(frame_index as f64 * 0.1),
                ..Default::default()
            };
            if frame_index == 1 {
                let pos = press.expect("press position");
                raw.events.push(egui::Event::PointerMoved(pos));
                raw.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::default(),
                });
            }
            if frame_index == 2 {
                raw.events
                    .push(egui::Event::PointerMoved(drag.expect("drag position")));
            }
            if frame_index == 3 {
                raw.events.push(egui::Event::PointerButton {
                    pos: drag.expect("drag position"),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::default(),
                });
            }
            let mut frame = ctx.run_ui(raw, |ui| {
                let _ = show_with_table_editing(
                    ui,
                    &doc,
                    1,
                    &mut states,
                    0,
                    MarkdownStyle::default(),
                    false,
                    None,
                );
            });
            frame.textures_delta.clear();
            if frame_index == 0 {
                let mut texts = Vec::new();
                for clipped in &frame.shapes {
                    collect_text(&clipped.shape, &mut texts);
                }
                press = texts
                    .iter()
                    .find(|(text, ..)| text == "alpha ")
                    .map(|(_, x, _, y)| egui::pos2(x + 2.0, y + 7.0));
                drag = texts
                    .iter()
                    .find(|(text, ..)| text == "beta")
                    .map(|(_, x, width, y)| egui::pos2(x + width - 1.0, y + 7.0));
            }
            selected.clear();
            if frame_index == 5 {
                for clipped in &frame.shapes {
                    tinted_sections(&clipped.shape, theme::selection(), &mut selected);
                }
            }
        }

        let text = selected.join("");
        assert!(
            text.starts_with("alpha "),
            "selection starts at the press: {text:?}"
        );
        assert!(
            text.len() > "alpha ".len(),
            "the drag reaches into the next span: {text:?}"
        );
        let state = ctx
            .data(|data| data.get_temp::<PreviewSelectionState>(selection_id(1)))
            .unwrap_or_default();
        assert!(state.range.is_some(), "the drag leaves a range: {state:?}");
        assert_eq!(state.occurrence, None, "a drag drops the clicked word");
    }

    #[test]
    fn auto_scroll_speeds_up_toward_and_past_the_edge() {
        let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        assert_eq!(
            auto_scroll_step(300.0, viewport),
            0.0,
            "the middle is still"
        );
        assert_eq!(
            auto_scroll_step(580.0, viewport),
            0.0,
            "the band starts at the edge"
        );
        assert!(
            auto_scroll_step(595.0, viewport) > 0.0,
            "near the bottom scrolls down"
        );
        assert!(
            auto_scroll_step(700.0, viewport) > auto_scroll_step(605.0, viewport),
            "the further past the edge, the faster"
        );
        assert!(
            auto_scroll_step(5.0, viewport) < 0.0,
            "near the top scrolls up"
        );
        assert_eq!(auto_scroll_step(5000.0, viewport), 30.0, "capped below");
        assert_eq!(auto_scroll_step(-5000.0, viewport), -30.0, "capped above");
    }

    #[test]
    fn dragging_past_the_bottom_scrolls_and_keeps_extending() {
        let mut body = String::new();
        for index in 0..40 {
            body.push_str(&format!("para {index}\n\n"));
        }
        let doc = parse(&body, false);
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 600.0));
        let mut states = TableUiStates::default();
        let mut press = None;
        let mut range = None;
        for frame_index in 0..14 {
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(frame_index as f64 * 0.1),
                ..Default::default()
            };
            if frame_index == 1 {
                let pos = press.expect("press position");
                raw.events.push(egui::Event::PointerMoved(pos));
                raw.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::default(),
                });
            }
            if frame_index >= 2 {
                // Held well below the preview while the button stays down.
                raw.events
                    .push(egui::Event::PointerMoved(egui::pos2(400.0, 700.0)));
            }
            let mut frame = ctx.run_ui(raw, |ui| {
                let _ = show_with_table_editing(
                    ui,
                    &doc,
                    1,
                    &mut states,
                    0,
                    MarkdownStyle::default(),
                    false,
                    None,
                );
            });
            frame.textures_delta.clear();
            if frame_index == 0 {
                let mut texts = Vec::new();
                for clipped in &frame.shapes {
                    collect_text(&clipped.shape, &mut texts);
                }
                press = texts
                    .iter()
                    .find(|(text, ..)| text == "para 0")
                    .map(|(_, x, _, y)| egui::pos2(x + 2.0, y + 7.0));
            }
            range = ctx
                .data(|data| data.get_temp::<PreviewSelectionState>(selection_id(1)))
                .unwrap_or_default()
                .range;
        }

        let (start, end) = range.expect("the drag leaves a range");
        assert_eq!(start.block, 0, "the range starts where the press did");
        assert!(
            end.block > 3,
            "scrolling keeps feeding the drag new text: {end:?}"
        );
    }

    #[test]
    fn escape_clears_the_preview_selection() {
        let doc = parse("alpha beta alpha\n", false);
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 600.0));
        let mut states = TableUiStates::default();
        let mut target = None;
        let mut tinted = Vec::new();
        for frame_index in 0..6 {
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(frame_index as f64 * 0.1),
                ..Default::default()
            };
            if let Some(pos) = target {
                raw.events.push(egui::Event::PointerMoved(pos));
                raw.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: frame_index == 2,
                    modifiers: egui::Modifiers::default(),
                });
                if frame_index == 3 {
                    raw.events.push(egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::default(),
                    });
                }
            }
            if frame_index == 4 {
                raw.events.push(egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::default(),
                });
            }
            let mut frame = ctx.run_ui(raw, |ui| {
                let _ = show_with_table_editing(
                    ui,
                    &doc,
                    1,
                    &mut states,
                    0,
                    MarkdownStyle::default(),
                    false,
                    None,
                );
            });
            frame.textures_delta.clear();
            if frame_index == 1 {
                let mut texts = Vec::new();
                for clipped in &frame.shapes {
                    collect_text(&clipped.shape, &mut texts);
                }
                target = texts
                    .iter()
                    .find(|(text, ..)| text == "alpha beta alpha")
                    .map(|(_, x, _, y)| egui::pos2(x + 45.0, y + 7.0));
            }
            tinted.clear();
            if frame_index == 5 {
                for clipped in &frame.shapes {
                    tinted_sections(&clipped.shape, theme::occurrence_fill(), &mut tinted);
                }
            }
        }

        let state = ctx
            .data(|data| data.get_temp::<PreviewSelectionState>(selection_id(1)))
            .unwrap_or_default();
        assert_eq!(state, PreviewSelectionState::default(), "Escape clears it");
        assert!(tinted.is_empty(), "nothing stays tinted: {tinted:?}");
    }

    #[test]
    fn a_claimed_escape_leaves_the_preview_selection_alone() {
        let doc = parse("alpha beta alpha\n", false);
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 600.0));
        let mut states = TableUiStates::default();
        let mut target = None;
        for frame_index in 0..6 {
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(frame_index as f64 * 0.1),
                ..Default::default()
            };
            if let Some(pos) = target {
                raw.events.push(egui::Event::PointerMoved(pos));
                raw.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: frame_index == 2,
                    modifiers: egui::Modifiers::default(),
                });
                if frame_index == 3 {
                    raw.events.push(egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::default(),
                    });
                }
            }
            if frame_index == 4 {
                raw.events.push(egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::default(),
                });
            }
            let mut frame = ctx.run_ui(raw, |ui| {
                // The app dismisses a panel first and takes the key with it.
                let _ = ui
                    .input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
                let _ = show_with_table_editing(
                    ui,
                    &doc,
                    1,
                    &mut states,
                    0,
                    MarkdownStyle::default(),
                    false,
                    None,
                );
            });
            frame.textures_delta.clear();
            if frame_index == 1 {
                let mut texts = Vec::new();
                for clipped in &frame.shapes {
                    collect_text(&clipped.shape, &mut texts);
                }
                target = texts
                    .iter()
                    .find(|(text, ..)| text == "alpha beta alpha")
                    .map(|(_, x, _, y)| egui::pos2(x + 45.0, y + 7.0));
            }
        }

        let state = ctx
            .data(|data| data.get_temp::<PreviewSelectionState>(selection_id(1)))
            .unwrap_or_default();
        assert_eq!(
            state.occurrence.as_deref(),
            Some("beta"),
            "an Escape the app already used must not clear the selection"
        );
    }

    #[test]
    fn an_escape_with_nothing_to_clear_is_left_for_later_consumers() {
        let doc = parse("alpha beta alpha\n", false);
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 600.0));
        let mut states = TableUiStates::default();
        let mut seen = None;
        for frame_index in 0..4 {
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(frame_index as f64 * 0.1),
                ..Default::default()
            };
            if frame_index == 2 {
                raw.events.push(egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::default(),
                });
            }
            let mut frame = ctx.run_ui(raw, |ui| {
                let _ = show_with_table_editing(
                    ui,
                    &doc,
                    1,
                    &mut states,
                    0,
                    MarkdownStyle::default(),
                    false,
                    None,
                );
                if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                    seen = Some(frame_index);
                }
            });
            frame.textures_delta.clear();
        }

        assert_eq!(
            seen,
            Some(2),
            "with no selection the preview claims nothing, so a table editor or a modal still gets the key"
        );
    }

    #[test]
    fn rendered_text_stays_inside_the_configured_margins() {
        let long_line = "word ".repeat(200);
        let doc = parse(&format!("# Heading\n\nBody text\n\n{long_line}"), false);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        let mut full = None;
        for _ in 0..2 {
            let mut frame = ctx.run_ui(input.clone(), |ui| {
                show(
                    ui,
                    &doc,
                    1,
                    MarkdownStyle {
                        horizontal: 64,
                        vertical: 24,
                        ..MarkdownStyle::default()
                    },
                );
            });
            frame.textures_delta.clear();
            full = Some(frame);
        }
        let mut texts = Vec::new();
        for clipped in &full.expect("rendered frame").shapes {
            collect_text(&clipped.shape, &mut texts);
        }
        let (_, body_x, body_width, _) = texts
            .iter()
            .find(|(text, _, _, _)| text.contains("Body text"))
            .expect("body text is painted");
        assert!(*body_x >= 60.0, "body starts inside the left margin");
        assert!(
            *body_x + *body_width <= 740.0,
            "body ends inside the right margin"
        );
        assert!(
            texts.iter().all(|(_, x, _, _)| *x >= 60.0),
            "every text run starts inside the left margin"
        );
        assert!(
            texts.iter().all(|(_, x, width, _)| *x + *width <= 740.0),
            "wrapped text ends inside the right margin"
        );
        assert!(
            texts.iter().all(|(_, _, _, y)| *y >= 20.0),
            "every text run starts below the top margin"
        );
    }

    /// The paragraphs on screen with the y of their text, in paint order.
    fn painted_paragraphs(frame: &egui::FullOutput) -> Vec<(usize, f32)> {
        let mut texts = Vec::new();
        for clipped in &frame.shapes {
            collect_text(&clipped.shape, &mut texts);
        }
        texts
            .iter()
            .filter_map(|(text, _, _, y)| {
                let number = text
                    .strip_prefix("Paragraph ")?
                    .split(' ')
                    .next()?
                    .parse::<usize>()
                    .ok()?;
                Some((number, *y))
            })
            .collect()
    }

    #[test]
    fn preview_keeps_block_places_after_scrolling() {
        let mut source = String::new();
        for index in 0..300 {
            source.push_str(&format!("Paragraph {index} of the test document.\n\n"));
        }
        let doc = parse(&source, false);
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 400.0));
        let mut states = TableUiStates::default();
        let mut at_top = Vec::new();
        let mut at_bottom = Vec::new();
        let mut root_id = None;
        for frame_index in 0..40 {
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(frame_index as f64 * 0.05),
                ..Default::default()
            };
            // Wheel down over the preview after the height cache is filled.
            if frame_index >= 2 {
                raw.events
                    .push(egui::Event::PointerMoved(egui::pos2(300.0, 300.0)));
                raw.events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -400.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: egui::Modifiers::default(),
                });
            }
            let mut frame = ctx.run_ui(raw, |ui| {
                root_id = root_id.or(Some(ui.scope_id()));
                let _ = show_with_table_editing(
                    ui,
                    &doc,
                    1,
                    &mut states,
                    0,
                    MarkdownStyle::default(),
                    false,
                    None,
                );
            });
            frame.textures_delta.clear();
            let painted = painted_paragraphs(&frame);
            if frame_index == 1 {
                at_top = painted.clone();
            }
            at_bottom = painted;
        }
        assert!(
            at_top.iter().any(|(number, _)| *number == 0),
            "the first paragraph is painted before scrolling"
        );
        assert!(
            at_bottom.iter().any(|(number, _)| *number == 299),
            "scrolling reaches the last paragraph: {:?}",
            at_bottom
                .iter()
                .map(|(number, _)| *number)
                .collect::<Vec<_>>()
        );
        assert!(
            !at_bottom.iter().any(|(number, _)| *number == 0),
            "the first paragraph has left the viewport"
        );
        // The cached heights must put every painted block in its place. The
        // gap between two visible blocks cannot prove that, because the blocks
        // between them in the file are skipped; compare absolute positions
        // against the scroll offset instead.
        let heights = ctx
            .data(|data| data.get_temp::<BlockHeights>(block_heights_id(1)))
            .expect("height cache")
            .heights;
        let height_before =
            |block: usize| -> f32 { heights[..block].iter().sum::<f32>() + 6.0 * block as f32 };
        // With no scroll the first block sits at the top of the content.
        let content_top = at_top
            .iter()
            .find(|(number, _)| *number == 0)
            .map(|(_, y)| *y)
            .expect("the first paragraph has a position");
        assert!(
            at_bottom.len() > 1,
            "several paragraphs are painted after scrolling"
        );
        // The scroll offset the view actually used. An error in the space held
        // for a skipped block shifts the content but not this value, so the
        // check below catches it.
        // The id the preview's ScrollArea stores its state under: the root ui
        // plus the salt it was built with.
        let scroll_id = root_id
            .expect("root ui")
            .with(egui::IdSalt::new(("markdown_scroll", 1u64)));
        let offset = egui::containers::scroll_area::State::load(&ctx, scroll_id)
            .expect("scroll state")
            .clamped_offset()
            .y;
        assert!(offset > 100.0, "the view scrolled down by {offset} px");
        for (number, y) in &at_bottom {
            let expected = content_top + height_before(*number) - offset;
            assert!(
                (y - expected).abs() < 1.0,
                "paragraph {number} moved: expected y {expected}, got {y}"
            );
        }
        assert!(
            at_bottom.windows(2).all(|pair| pair[0].0 < pair[1].0),
            "paint order follows the document"
        );
    }

    #[test]
    fn the_word_count_covers_the_parsed_source() {
        let doc = parse(
            "# Title here\n\none two three four\n\n- alpha beta\n",
            false,
        );
        assert_eq!(doc.words, 8, "markers are not words");
        assert_eq!(parse("| a | b |\n", false).words, 2);
        assert_eq!(parse("", false).words, 0);
    }

    #[cfg(feature = "syntax")]
    #[test]
    fn a_frame_highlights_only_its_budget_of_code() {
        // Two fences, each over half the budget: the first one is coloured, the
        // second waits for a later frame, and the frame spends what it has.
        let code = "let value = 1;\n".repeat(1_000);
        assert!(code.len() < HIGHLIGHT_CHARS_PER_FRAME);
        assert!(code.len() * 2 > HIGHLIGHT_CHARS_PER_FRAME);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(600.0, 400.0),
            )),
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| {
            ui.data_mut(|data| data.insert_temp(highlight_budget_id(), HIGHLIGHT_CHARS_PER_FRAME));
            let first = highlight_within_budget(ui, Some("rust"), &code, MarkdownStyle::default());
            let second = highlight_within_budget(ui, Some("rust"), &code, MarkdownStyle::default());
            let left = ui.data(|data| data.get_temp::<usize>(highlight_budget_id()));
            assert!(first.is_some(), "the first fence is coloured");
            assert!(second.is_none(), "the second waits for a later frame");
            assert_eq!(left, Some(0), "the frame spends its whole budget");
        });
        output.drop_without_applying_deltas();
    }

    #[test]
    fn preview_paints_only_the_blocks_in_view() {
        let mut source = String::new();
        for index in 0..200 {
            source.push_str(&format!("Paragraph {index} of the test document.\n\n"));
        }
        let doc = parse(&source, false);
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 400.0));
        let mut states = TableUiStates::default();
        let mut painted: Vec<Vec<usize>> = Vec::new();
        for frame_index in 0..3 {
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(frame_index as f64 * 0.1),
                ..Default::default()
            };
            let mut frame = ctx.run_ui(raw, |ui| {
                let _ = show_with_table_editing(
                    ui,
                    &doc,
                    1,
                    &mut states,
                    0,
                    MarkdownStyle::default(),
                    false,
                    None,
                );
            });
            frame.textures_delta.clear();
            let mut texts = Vec::new();
            for clipped in &frame.shapes {
                collect_text(&clipped.shape, &mut texts);
            }
            painted.push(
                texts
                    .iter()
                    .filter_map(|(text, ..)| {
                        text.strip_prefix("Paragraph ")
                            .and_then(|rest| rest.split(' ').next())
                            .and_then(|number| number.parse::<usize>().ok())
                    })
                    .collect(),
            );
        }
        let heights = ctx
            .data(|data| data.get_temp::<BlockHeights>(block_heights_id(1)))
            .expect("height cache");
        assert_eq!(heights.heights.len(), 200, "one height per block");
        assert!(
            heights.heights.iter().all(|height| *height > 0.0),
            "every block is measured on the first frame"
        );
        assert!(painted[1].contains(&0), "a block in view is still painted");
        assert!(
            !painted[1].contains(&199),
            "a block far below the viewport is skipped"
        );
    }

    #[test]
    fn a_resize_measures_the_tables_again() {
        // Tables are left in place by a resize until the background pass reaches
        // them, and that pass takes only a couple per frame. Every height must
        // still be filled in, or the document would keep a stale layout.
        let mut source = String::new();
        for index in 0..20 {
            source.push_str(&format!("A paragraph before table {index}.\n\n"));
            source.push_str("| name | value |\n|---|---|\n| one | 1 |\n| two | 2 |\n\n");
            source.push_str(&format!("A paragraph after table {index}.\n\n"));
        }
        let doc = parse(&source, false);
        let ctx = egui::Context::default();
        let mut states = TableUiStates::default();
        fn draw(ctx: &egui::Context, doc: &MarkdownDoc, states: &mut TableUiStates, width: f32) {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 400.0),
                )),
                ..Default::default()
            };
            let mut frame = ctx.run_ui(raw, |ui| {
                let _ = show_with_table_editing(
                    ui,
                    doc,
                    1,
                    states,
                    0,
                    MarkdownStyle::default(),
                    false,
                    None,
                );
            });
            frame.textures_delta.clear();
        }
        let cache = |ctx: &egui::Context| {
            ctx.data(|data| data.get_temp::<BlockHeights>(block_heights_id(1)))
                .expect("height cache")
        };
        for _ in 0..3 {
            draw(&ctx, &doc, &mut states, 600.0);
        }
        assert!(
            cache(&ctx).measured.iter().all(|done| *done),
            "the first frames measure the whole document"
        );

        draw(&ctx, &doc, &mut states, 480.0);
        let mut frames = 0;
        while cache(&ctx).measured.iter().any(|done| !done) {
            draw(&ctx, &doc, &mut states, 480.0);
            frames += 1;
            assert!(frames < 200, "the table heights fill in");
        }
        let heights = cache(&ctx).heights;
        assert_eq!(heights.len(), 60, "paragraph, table, paragraph for each");
        assert!(
            (0..20).all(|index| heights[index * 3 + 1] > 0.0),
            "every table keeps a height"
        );
    }

    #[test]
    fn resizing_refills_the_heights_a_few_blocks_per_frame() {
        let mut source = String::new();
        for index in 0..200 {
            source.push_str(&format!(
                "Paragraph {index} explains one more part of the document, with enough words to wrap onto several lines in a narrow window, so that a resize changes the height of nearly every block in this test file.\n\n"
            ));
        }
        let doc = parse(&source, false);
        let ctx = egui::Context::default();
        let mut states = TableUiStates::default();
        fn draw(
            ctx: &egui::Context,
            doc: &MarkdownDoc,
            states: &mut TableUiStates,
            width: f32,
        ) -> egui::FullOutput {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 400.0),
                )),
                ..Default::default()
            };
            let mut frame = ctx.run_ui(raw, |ui| {
                let _ = show_with_table_editing(
                    ui,
                    doc,
                    1,
                    states,
                    0,
                    MarkdownStyle::default(),
                    false,
                    None,
                );
            });
            frame.textures_delta.clear();
            frame
        }
        let cache = |ctx: &egui::Context| {
            ctx.data(|data| data.get_temp::<BlockHeights>(block_heights_id(1)))
                .expect("height cache")
        };
        for _ in 0..2 {
            draw(&ctx, &doc, &mut states, 600.0);
        }
        let wide = cache(&ctx);
        assert!(
            wide.measured.iter().all(|done| *done),
            "the first frames measure the whole document"
        );
        let before = wide.heights;

        // A narrower window keeps the heights but must not lay out the whole
        // document again in one frame: only the blocks in view are painted.
        let frame = draw(&ctx, &doc, &mut states, 480.0);
        let painted = painted_paragraphs(&frame);
        assert!(
            painted.len() < 60,
            "a resize frame paints only the blocks in view, got {}",
            painted.len()
        );
        assert!(
            cache(&ctx).measured.iter().any(|done| !done),
            "the other heights are filled in later"
        );

        let mut frames = 0;
        while cache(&ctx).measured.iter().any(|done| !done) {
            draw(&ctx, &doc, &mut states, 480.0);
            frames += 1;
            assert!(frames < 200, "the heights fill in within a few frames");
        }
        let after = cache(&ctx).heights;
        assert_eq!(after.len(), 200);
        assert!(
            after
                .iter()
                .zip(&before)
                .any(|(new, old)| (new - old).abs() > 1.0),
            "the narrower window changes the wrapped heights"
        );
        assert!(
            frames < 20,
            "the whole document fills in within 20 frames, took {frames}"
        );
    }
}
