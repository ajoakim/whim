//! Bounded CSV/TSV and Parquet table previews.
//!
//! Neither parser loads a whole file. CSV/TSV input is a caller-supplied fixed byte prefix
//! (decoded by the document), and Parquet is read through the format's own file reader while
//! only the first bounded row prefix is materialised. Both formats share one display model so
//! the UI and the read-only guarantees stay identical.

use crate::theme;
#[cfg(feature = "parquet")]
use bytes::Bytes;
use eframe::egui::{self, RichText, Ui};
#[cfg(feature = "parquet")]
use parquet::basic::Repetition;
#[cfg(feature = "parquet")]
use parquet::file::reader::{ChunkReader, FileReader, Length};
#[cfg(feature = "parquet")]
use parquet::schema::types::{Type, TypePtr};
use std::borrow::Cow;
#[cfg(feature = "parquet")]
use std::fs::File;
#[cfg(feature = "parquet")]
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;

/// Maximum data rows displayed for either format.
pub const MAX_ROWS: usize = 300;
/// Maximum columns displayed. Hostile files cannot create an unbounded widget grid.
pub const MAX_COLUMNS: usize = 32;
/// Maximum bytes retained per cell in the display model.
pub const MAX_CELL_BYTES: usize = 512;
/// Maximum bytes of a CSV/TSV file parsed for the preview.
pub const CSV_PREFIX_BYTES: usize = 2 * 1024 * 1024;
/// Most rows the grid keeps after the user loads more pages of a text table.
pub const MAX_LOADED_ROWS: usize = 5_000;
/// Total cell text budget for a Parquet preview.
#[cfg(feature = "parquet")]
pub const MAX_TABLE_BYTES: usize = 4 * 1024 * 1024;
/// Parquet files with more leaf columns than this are refused instead of decoded.
#[cfg(feature = "parquet")]
const MAX_PARQUET_LEAVES: usize = MAX_COLUMNS;
/// Values decoded ahead by the row API; smaller batches keep large strings bounded.
#[cfg(feature = "parquet")]
const PARQUET_BATCH: usize = 128;
/// Hard cap on one random read from the document snapshot (footer/page byte fetch).
#[cfg(feature = "parquet")]
const MAX_SOURCE_CHUNK: usize = 16 * 1024 * 1024;
/// Long cells are shortened in the grid; the full bounded value is in the hover text.
const MAX_DISPLAY_CHARS: usize = 80;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableKind {
    Csv,
    Tsv,
    Parquet,
}

impl TableKind {
    pub fn from_name(name: &str) -> Option<Self> {
        let extension = Path::new(name)
            .extension()
            .and_then(|extension| extension.to_str())?
            .to_ascii_lowercase();
        match extension.as_str() {
            "csv" => Some(Self::Csv),
            "tsv" | "tab" => Some(Self::Tsv),
            "parquet" | "pq" => Some(Self::Parquet),
            _ => None,
        }
    }

    pub fn read_only_label(self) -> &'static str {
        match self {
            Self::Csv => "CSV preview \u{00b7} read-only",
            Self::Tsv => "TSV preview \u{00b7} read-only",
            Self::Parquet => "Parquet preview \u{00b7} read-only",
        }
    }
}

/// The bounded table model shared by CSV, TSV and Parquet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableDoc {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    /// Known row count from Parquet metadata; CSV row counts are deliberately not scanned.
    pub total_rows: Option<u64>,
    pub truncated: bool,
    pub note: Option<String>,
    pub error: Option<String>,
    /// Byte offset of the next unparsed page in a CSV/TSV file, or `None` when
    /// the whole file is shown or the format does not page.
    pub next_offset: Option<u64>,
}

impl TableDoc {
    fn error(message: impl Into<String>) -> Self {
        Self {
            error: Some(message.into()),
            ..Self::default()
        }
    }
}

/// Picks a delimiter for a text table. Explicit TSV names always use a tab; for CSV we inspect
/// the first line outside quotes and choose the most frequent common delimiter.
pub fn delimiter_for(name: &str, text: &str) -> u8 {
    if TableKind::from_name(name) == Some(TableKind::Tsv) {
        return b'\t';
    }
    let mut counts = [0usize; 4];
    let mut in_quotes = false;
    for ch in text.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            '\n' | '\r' if !in_quotes => break,
            ',' if !in_quotes => counts[0] += 1,
            '\t' if !in_quotes => counts[1] += 1,
            ';' if !in_quotes => counts[2] += 1,
            '|' if !in_quotes => counts[3] += 1,
            _ => {}
        }
    }
    let delimiters = *b",\t;|";
    counts
        .iter()
        .enumerate()
        .max_by_key(|(index, count)| (**count, usize::MAX - *index))
        .filter(|(_, count)| **count > 0)
        .map_or(b',', |(index, _)| delimiters[index])
}

/// What one character means for the field text, according to the CSV quoting
/// rule. It is the same answer for the parser and for the paging scanners.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuoteStep {
    /// Ordinary field text, or a character inside a quoted field.
    Text,
    /// A quote that opens a quoted field; it is not field text.
    Opened,
    /// A quote that closes the quoted field; it is not field text.
    Closed,
    /// The first of two quotes inside a quoted field. The caller skips the
    /// second one and keeps a single quote as text.
    Escaped,
}

/// The one place the CSV quoting rule lives.
///
/// A quote opens a quoted field only at the start of a field. Inside a quoted
/// field, two quotes in a row are one quote and a single quote closes it. A
/// delimiter, a line ending or a record end starts a new field. The parser steps
/// this machine for every character, and the paging scanners do the same, so the
/// rule cannot drift between them.
#[derive(Clone, Copy, Debug)]
struct Quotes {
    in_quotes: bool,
    at_field_start: bool,
}

impl Quotes {
    fn new() -> Self {
        Self {
            in_quotes: false,
            at_field_start: true,
        }
    }

    /// True while a quoted field is open: a delimiter or line ending inside it is
    /// field text, not a boundary.
    fn quoted(self) -> bool {
        self.in_quotes
    }

    /// Steps over one character. `peek` is the character after it, which decides
    /// whether a quote inside a quoted field is escaped.
    fn step(&mut self, ch: char, peek: Option<char>) -> QuoteStep {
        if self.in_quotes {
            if ch == '"' {
                if peek == Some('"') {
                    return QuoteStep::Escaped;
                }
                self.in_quotes = false;
                self.at_field_start = false;
                return QuoteStep::Closed;
            }
            return QuoteStep::Text;
        }
        if ch == '"' && self.at_field_start {
            self.in_quotes = true;
            return QuoteStep::Opened;
        }
        self.at_field_start = false;
        QuoteStep::Text
    }

    /// A delimiter, a line ending or a record end starts a new field.
    fn next_field(&mut self) {
        self.in_quotes = false;
        self.at_field_start = true;
    }
}

/// Parses a fixed prefix of CSV/TSV text. The parser is intentionally lenient: malformed
/// quoting never aborts the preview, it only marks the result truncated. `input_truncated`
/// records that the caller supplied less than the whole file.
pub fn parse_csv(input: &str, delimiter: u8, input_truncated: bool) -> TableDoc {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut truncated = input_truncated;
    let mut records: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut quotes = Quotes::new();
    let mut quoted_record = false;
    let mut columns_capped = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        let inside = quotes.quoted();
        match quotes.step(ch, chars.peek().copied()) {
            QuoteStep::Escaped => {
                chars.next();
                push_cell_char(&mut field, '"', &mut truncated);
                continue;
            }
            QuoteStep::Opened => {
                quoted_record = true;
                continue;
            }
            QuoteStep::Closed => continue,
            QuoteStep::Text => {}
        }
        if inside {
            push_cell_char(&mut field, ch, &mut truncated);
            continue;
        }

        if ch as u32 == u32::from(delimiter) {
            quotes.next_field();
            push_csv_field(&mut row, &mut field, &mut truncated, &mut columns_capped);
            continue;
        }

        if ch == '\r' || ch == '\n' {
            if ch == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            quotes.next_field();
            if !(row.is_empty() && field.is_empty() && !quoted_record) {
                push_csv_field(&mut row, &mut field, &mut truncated, &mut columns_capped);
                records.push(std::mem::take(&mut row));
                if records.len() > MAX_ROWS + 1 {
                    truncated = true;
                    break;
                }
            } else {
                row.clear();
                field.clear();
            }
            quoted_record = false;
            continue;
        }

        push_cell_char(&mut field, ch, &mut truncated);
    }

    if quotes.quoted() {
        // An unterminated quote consumes the rest of the prefix; show what we have.
        truncated = true;
    }
    if !(row.is_empty() && field.is_empty() && !quoted_record) {
        push_csv_field(&mut row, &mut field, &mut truncated, &mut columns_capped);
        records.push(row);
        if records.len() > MAX_ROWS + 1 {
            truncated = true;
        }
    }
    if columns_capped {
        truncated = true;
    }

    let mut headers = records.first().cloned().unwrap_or_default();
    let mut data = if records.len() > 1 {
        records.split_off(1)
    } else {
        Vec::new()
    };
    let width = data
        .iter()
        .map(Vec::len)
        .chain(std::iter::once(headers.len()))
        .max()
        .unwrap_or(0)
        .min(MAX_COLUMNS);
    headers.truncate(width);
    while headers.len() < width {
        headers.push(format!("Column {}", headers.len() + 1));
    }
    for row in &mut data {
        row.truncate(width);
        while row.len() < width {
            row.push(String::new());
        }
    }
    if data.len() > MAX_ROWS {
        data.truncate(MAX_ROWS);
        truncated = true;
    }

    TableDoc {
        headers,
        rows: data,
        total_rows: None,
        truncated,
        note: None,
        error: None,
        next_offset: None,
    }
}

/// The byte end of each complete record in `input`, up to `limit` records.
///
/// This is the one walk over the text for paging. It steps the same [`Quotes`]
/// machine as [`parse_csv`], so a page is cut where the parser would end a
/// record. A `\n` inside a quoted field does not end a record; a `\r` starts a
/// new field but is not counted as a record end, which matches the parser's
/// `\r\n` handling.
fn record_ends(input: &str, limit: Option<usize>) -> Vec<usize> {
    let mut ends = Vec::new();
    let mut quotes = Quotes::new();
    let mut chars = input.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        let peek = chars.peek().map(|(_, next)| *next);
        match quotes.step(ch, peek) {
            QuoteStep::Escaped => {
                chars.next();
            }
            QuoteStep::Opened | QuoteStep::Closed => {}
            QuoteStep::Text if !quotes.quoted() => match ch {
                '\n' => {
                    ends.push(index + 1);
                    quotes.next_field();
                    if limit.is_some_and(|limit| ends.len() >= limit) {
                        break;
                    }
                }
                '\r' => quotes.next_field(),
                _ => {}
            },
            QuoteStep::Text => {}
        }
    }
    ends
}

/// Byte index just past the last record that ends inside `input`. A page is cut
/// there, so the next page starts on a record and no row is split in two.
pub fn complete_records_len(input: &str) -> usize {
    record_ends(input, None).last().copied().unwrap_or(0)
}

/// Byte index just past the `count`-th complete record in `input`, or 0 when the
/// text holds fewer than `count` records. A page is cut here, so the rows beyond
/// the cap stay for the next page instead of being skipped.
pub fn records_end_after(input: &str, count: usize) -> usize {
    match count {
        0 => 0,
        count => record_ends(input, Some(count))
            .get(count - 1)
            .copied()
            .unwrap_or(0),
    }
}

/// Parses a page that starts at a record boundary: the first record is a row,
/// not a header. The width rules match [`parse_csv`], so the rows fit the grid
/// the first page built.
pub fn parse_csv_page(input: &str, delimiter: u8) -> TableDoc {
    let mut doc = parse_csv(input, delimiter, false);
    if !doc.headers.is_empty() {
        let mut rows = vec![std::mem::take(&mut doc.headers)];
        rows.append(&mut doc.rows);
        doc.rows = rows;
    }
    doc
}

fn push_cell_char(field: &mut String, ch: char, truncated: &mut bool) {
    if field.len() + ch.len_utf8() <= MAX_CELL_BYTES {
        field.push(ch);
    } else {
        *truncated = true;
    }
}

fn push_csv_field(
    row: &mut Vec<String>,
    field: &mut String,
    truncated: &mut bool,
    columns_capped: &mut bool,
) {
    if row.len() < MAX_COLUMNS {
        row.push(std::mem::take(field));
    } else {
        *truncated = true;
        *columns_capped = true;
        field.clear();
    }
}

/// Reads a bounded row prefix from a Parquet file. The file is opened read-only and decoded by
/// the Parquet reader; no whole-file buffer is created. Repeated/nested-list schemas are refused
/// because the format's row API cannot represent them reliably, and would also defeat the cell
/// bound. Other nested (group/struct) fields are displayed as their compact text form.
#[cfg(feature = "parquet")]
pub fn parse_parquet(path: &Path) -> TableDoc {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) => return TableDoc::error(format!("could not open Parquet file: {error}")),
    };
    parse_parquet_reader(file)
}

/// Parses a Parquet image from the current document snapshot, so unsaved Hex edits are
/// reflected in the preview without writing the file first.
#[cfg(feature = "parquet")]
pub fn parse_parquet_source(source: Arc<dyn crate::source::TextSource>) -> TableDoc {
    parse_parquet_reader(SourceChunkReader { source })
}

/// Build without the `parquet` feature: keep the table UI and tell the user why this
/// file cannot be previewed instead of compiling a second table model.
#[cfg(not(feature = "parquet"))]
const PARQUET_DISABLED: &str = "Parquet support is not enabled in this build.";

#[cfg(not(feature = "parquet"))]
pub fn parse_parquet(_path: &Path) -> TableDoc {
    TableDoc::error(PARQUET_DISABLED)
}

#[cfg(not(feature = "parquet"))]
pub fn parse_parquet_source(_source: Arc<dyn crate::source::TextSource>) -> TableDoc {
    TableDoc::error(PARQUET_DISABLED)
}

#[cfg(feature = "parquet")]
fn validate_parquet_envelope<R: ChunkReader>(source: &R) -> Result<(), String> {
    let len = source.len();
    if len < 12 {
        return Err("Parquet file is too short to contain a footer.".to_owned());
    }
    let head = source
        .get_bytes(0, 4)
        .map_err(|error| format!("could not read Parquet header: {error}"))?;
    if &head[..] != b"PAR1" {
        return Err("Not a Parquet file (missing PAR1 header).".to_owned());
    }
    let tail = source
        .get_bytes(len - 8, 8)
        .map_err(|error| format!("could not read Parquet footer: {error}"))?;
    if &tail[4..] != b"PAR1" {
        return Err("Parquet footer is truncated or corrupt (missing PAR1 trailer).".to_owned());
    }
    let metadata_len = u64::from(u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]));
    let footer_start = len
        .checked_sub(8)
        .and_then(|end| end.checked_sub(metadata_len))
        .ok_or_else(|| "Parquet footer length points before the start of the file.".to_owned())?;
    if footer_start < 4 {
        return Err("Parquet footer overlaps the file header.".to_owned());
    }
    if metadata_len > MAX_SOURCE_CHUNK as u64 {
        return Err(format!(
            "Parquet metadata is {metadata_len} bytes; preview limit is {MAX_SOURCE_CHUNK}"
        ));
    }
    Ok(())
}

#[cfg(feature = "parquet")]
fn parse_parquet_reader<R>(source: R) -> TableDoc
where
    R: ChunkReader + 'static,
{
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| parse_parquet_inner(source))) {
        Ok(doc) => doc,
        Err(_) => TableDoc::error(
            "The Parquet renderer failed safely; use Hex view to inspect the raw bytes.",
        ),
    }
}

#[cfg(feature = "parquet")]
fn parse_parquet_inner<R>(source: R) -> TableDoc
where
    R: ChunkReader + 'static,
{
    if let Err(error) = validate_parquet_envelope(&source) {
        return TableDoc::error(error);
    }
    let reader = match parquet::file::reader::SerializedFileReader::new(source) {
        Ok(reader) => reader,
        Err(error) => return TableDoc::error(format!("could not read Parquet metadata: {error}")),
    };
    let file_metadata = reader.metadata().file_metadata();
    let total_rows = u64::try_from(file_metadata.num_rows()).ok();
    let schema = file_metadata.schema_descr();
    let root = schema.root_schema();
    let root_fields = root.get_fields();
    if root_fields.is_empty() {
        return TableDoc::error("This Parquet file has no columns.");
    }

    // Build a projection of useful root columns before decoding any data. This keeps wide
    // files from creating thousands of column readers. Repeated/list columns are skipped
    // rather than passed to the row API, which cannot represent them reliably.
    let mut selected: Vec<TypePtr> = Vec::new();
    let mut omitted_repeated = 0usize;
    for field in root_fields {
        if has_repeated_leaf(field) {
            omitted_repeated += 1;
            continue;
        }
        if selected.len() < MAX_COLUMNS {
            selected.push(Arc::clone(field));
        }
    }
    if selected.is_empty() {
        return TableDoc::error(
            "This Parquet file has no non-repeated columns that the table preview can show.",
        );
    }
    let projected_leaves: usize = selected.iter().map(|field| leaf_count(field)).sum();
    if projected_leaves > MAX_PARQUET_LEAVES {
        return TableDoc::error(format!(
            "Parquet preview supports at most {MAX_PARQUET_LEAVES} projected leaf columns (this selection has {projected_leaves})."
        ));
    }
    let projected = match Type::group_type_builder(root.name())
        .with_fields(selected.clone())
        .build()
    {
        Ok(projected) => projected,
        Err(error) => {
            return TableDoc::error(format!("could not project Parquet columns: {error}"));
        }
    };
    let mut headers: Vec<String> = selected
        .iter()
        .map(|field| field.name().to_owned())
        .collect();
    let columns_omitted = root_fields.len() > selected.len() || omitted_repeated > 0;

    let mut rows = Vec::new();
    let mut truncated = total_rows.is_some_and(|total| total > MAX_ROWS as u64) || columns_omitted;
    let mut note = if columns_omitted {
        let mut parts = Vec::new();
        if root_fields.len() > selected.len() {
            parts.push(format!(
                "showing {} usable of {} columns",
                selected.len(),
                root_fields.len()
            ));
        }
        if omitted_repeated > 0 {
            parts.push(format!(
                "omitted {omitted_repeated} repeated/list column(s)"
            ));
        }
        Some(format!("Parquet preview is {}.", parts.join("; ")))
    } else {
        None
    };
    let mut bytes = 0usize;
    let row_iter = match reader.get_row_iter(Some(projected)) {
        Ok(iter) => iter.with_batch_size(PARQUET_BATCH),
        Err(error) => return TableDoc::error(format!("could not read Parquet rows: {error}")),
    };
    for item in row_iter {
        if rows.len() >= MAX_ROWS {
            truncated = true;
            break;
        }
        let row = match item {
            Ok(row) => row,
            Err(error) => {
                note = Some(match note {
                    Some(existing) => format!(
                        "{existing} Parquet preview stopped after {} row(s): {error}",
                        rows.len()
                    ),
                    None => format!(
                        "Parquet preview stopped after {} row(s): {error}",
                        rows.len()
                    ),
                });
                truncated = true;
                break;
            }
        };
        let columns = row.into_columns();
        if columns.len() > headers.len() {
            headers = columns
                .iter()
                .map(|(name, _)| name.clone())
                .take(MAX_COLUMNS)
                .collect();
        }
        let mut values = Vec::with_capacity(columns.len().min(MAX_COLUMNS));
        for (_, field) in columns {
            if values.len() >= MAX_COLUMNS {
                truncated = true;
                break;
            }
            let value = format_parquet_field(field);
            if value.len() >= MAX_CELL_BYTES {
                truncated = true;
            }
            bytes = bytes.saturating_add(value.len());
            values.push(value);
        }
        while values.len() < headers.len() {
            values.push(String::new());
        }
        if bytes > MAX_TABLE_BYTES {
            truncated = true;
            note = Some(match note {
                Some(existing) => {
                    format!("{existing} Parquet preview stopped at its bounded text budget.")
                }
                None => "Parquet preview stopped at its bounded text budget.".to_owned(),
            });
            break;
        }
        rows.push(values);
    }

    TableDoc {
        headers,
        rows,
        total_rows,
        truncated,
        note,
        error: None,
        next_offset: None,
    }
}

#[cfg(feature = "parquet")]
struct SourceChunkReader {
    source: Arc<dyn crate::source::TextSource>,
}

#[cfg(feature = "parquet")]
struct SourceReader {
    source: Arc<dyn crate::source::TextSource>,
    pos: u64,
}

#[cfg(feature = "parquet")]
impl Length for SourceChunkReader {
    fn len(&self) -> u64 {
        self.source.len()
    }
}

#[cfg(feature = "parquet")]
impl ChunkReader for SourceChunkReader {
    type T = SourceReader;

    fn get_read(&self, start: u64) -> parquet::errors::Result<Self::T> {
        if start > self.source.len() {
            return Err(parquet::errors::ParquetError::General(
                "Parquet read starts past the end of the document".to_owned(),
            ));
        }
        Ok(SourceReader {
            source: Arc::clone(&self.source),
            pos: start,
        })
    }

    fn get_bytes(&self, start: u64, length: usize) -> parquet::errors::Result<Bytes> {
        if length > MAX_SOURCE_CHUNK {
            return Err(parquet::errors::ParquetError::General(format!(
                "Parquet requested a {length}-byte chunk; preview limit is {MAX_SOURCE_CHUNK}"
            )));
        }
        let mut bytes = vec![0u8; length];
        self.source
            .read_range(start, &mut bytes)
            .map_err(|error| parquet::errors::ParquetError::General(error.to_string()))?;
        Ok(Bytes::from(bytes))
    }
}

#[cfg(feature = "parquet")]
impl Read for SourceReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let len = self.source.len();
        if self.pos >= len {
            return Ok(0);
        }
        let count = usize::try_from((len - self.pos).min(buf.len() as u64)).unwrap_or(buf.len());
        self.source
            .read_range(self.pos, &mut buf[..count])
            .map_err(|error| io::Error::other(error.to_string()))?;
        self.pos += count as u64;
        Ok(count)
    }
}

#[cfg(feature = "parquet")]
fn has_repeated_leaf(field: &Type) -> bool {
    if field.get_basic_info().repetition() == Repetition::REPEATED {
        return true;
    }
    if field.is_primitive() {
        return false;
    }
    field
        .get_fields()
        .iter()
        .any(|child| has_repeated_leaf(child))
}

#[cfg(feature = "parquet")]
fn leaf_count(field: &Type) -> usize {
    if field.is_primitive() {
        1
    } else {
        field
            .get_fields()
            .iter()
            .map(|child| leaf_count(child))
            .sum()
    }
}

#[cfg(feature = "parquet")]
fn format_parquet_field(field: parquet::record::Field) -> String {
    match field {
        parquet::record::Field::Str(value) => cap_cell(value),
        parquet::record::Field::Null => "null".to_owned(),
        field => cap_cell(format!("{field}")),
    }
}

#[cfg(feature = "parquet")]
fn cap_cell(value: String) -> String {
    if value.len() <= MAX_CELL_BYTES {
        return value;
    }
    let mut end = MAX_CELL_BYTES - '\u{2026}'.len_utf8();
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    let mut truncated = value;
    truncated.truncate(end);
    truncated.push('\u{2026}');
    truncated
}

fn display_cell(value: &str) -> Cow<'_, str> {
    if value.len() <= MAX_DISPLAY_CHARS
        && !value
            .chars()
            .any(|ch| ch == '\r' || ch == '\n' || ch == '\t' || ch.is_control())
    {
        return Cow::Borrowed(value);
    }
    let mut out = String::new();
    for (chars, ch) in value.chars().enumerate() {
        if chars >= MAX_DISPLAY_CHARS {
            out.push('\u{2026}');
            break;
        }
        out.push(match ch {
            '\r' | '\n' | '\t' => ' ',
            ch if ch.is_control() => '\u{fffd}',
            ch => ch,
        });
    }
    Cow::Owned(out)
}

/// Paints a bounded loading state while the Parquet worker prepares the table.
pub fn show_loading(ui: &mut Ui, kind: TableKind) {
    ui.add_space(12.0);
    ui.horizontal(|ui| {
        ui.add_space(12.0);
        ui.label(
            RichText::new(kind.read_only_label())
                .size(11.0)
                .color(theme::muted()),
        );
    });
    ui.vertical_centered(|ui| {
        ui.add_space(60.0);
        ui.add(egui::Spinner::new());
        ui.label(
            RichText::new("Reading Parquet preview\u{2026}")
                .size(13.0)
                .color(theme::muted()),
        );
    });
}

/// Paints the shared table view. The caller owns the read-only decision; this function never
/// exposes editing controls. Returns true when the user asked for the next page.
pub fn show(ui: &mut Ui, doc: &TableDoc, tab_id: u64, kind: TableKind) -> bool {
    let mut load_more = false;
    let margin = 12.0;
    ui.add_space(margin);
    ui.horizontal(|ui| {
        ui.add_space(margin);
        ui.label(
            RichText::new(kind.read_only_label())
                .size(11.0)
                .color(theme::muted()),
        );
    });
    ui.add_space(2.0);
    egui::ScrollArea::both()
        .id_salt(("table_preview", tab_id))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add_space(margin);
                ui.vertical(|ui| {
                    if let Some(error) = &doc.error {
                        ui.label(RichText::new(error).size(13.0).color(theme::destructive()))
                            .on_hover_text(error);
                        return;
                    }
                    if doc.next_offset.is_some() {
                        ui.horizontal(|ui| {
                            if ui
                                .button("Load more rows")
                                .on_hover_text("Read the next block of the file")
                                .clicked()
                            {
                                load_more = true;
                            }
                            ui.label(
                                RichText::new("More rows are on disk.")
                                    .size(11.0)
                                    .color(theme::muted()),
                            );
                        });
                        ui.add_space(4.0);
                    } else if doc.truncated {
                        let action = if kind == TableKind::Parquet {
                            "Use Hex view for the raw bytes."
                        } else {
                            "Switch to Source for the whole file."
                        };
                        ui.label(
                            RichText::new(format!(
                                "Preview truncated at the bounded row/column limit. {action}"
                            ))
                            .size(12.0)
                            .color(theme::destructive()),
                        );
                    }
                    if let Some(note) = &doc.note {
                        ui.label(RichText::new(note).size(12.0).color(theme::muted()));
                    }
                    let shown_rows = doc.rows.len();
                    let total = doc
                        .total_rows
                        .map(|total| format!(" of {total}"))
                        .unwrap_or_default();
                    let summary = format!(
                        "{} rows shown{} \u{00b7} {} columns",
                        shown_rows,
                        total,
                        doc.headers.len()
                    );
                    ui.label(RichText::new(summary).size(11.0).color(theme::muted()));
                    ui.add_space(8.0);
                    if doc.headers.is_empty() {
                        ui.label(RichText::new("No rows to preview.").color(theme::muted()));
                        return;
                    }
                    egui::Grid::new(("table_grid", tab_id))
                        .striped(true)
                        .spacing([16.0, 5.0])
                        .min_col_width(42.0)
                        .show(ui, |ui| {
                            ui.label(RichText::new("#").size(11.0).strong().color(theme::muted()));
                            for header in &doc.headers {
                                let text = display_cell(header);
                                ui.label(
                                    RichText::new(text).size(12.0).strong().color(theme::text()),
                                )
                                .on_hover_text(header);
                            }
                            ui.end_row();
                            for (index, row) in doc.rows.iter().enumerate() {
                                ui.label(
                                    RichText::new((index + 1).to_string())
                                        .size(11.0)
                                        .monospace()
                                        .color(theme::muted()),
                                );
                                for cell in row {
                                    let text = display_cell(cell);
                                    ui.label(
                                        RichText::new(text)
                                            .size(12.0)
                                            .monospace()
                                            .color(theme::text()),
                                    )
                                    .on_hover_text(cell);
                                }
                                ui.end_row();
                            }
                        });
                });
            });
        });
    load_more
}

#[cfg(all(test, feature = "parquet"))]
pub(crate) fn write_test_parquet_fixture(path: &Path) {
    use parquet::data_type::{ByteArray, ByteArrayType, Int32Type};
    use parquet::file::writer::SerializedFileWriter;
    use parquet::schema::parser::parse_message_type;
    use std::sync::Arc;

    let schema = Arc::new(
        parse_message_type(
            "message schema {
                REQUIRED INT32 id;
                REQUIRED BYTE_ARRAY name (UTF8);
            }",
        )
        .unwrap(),
    );
    let file = File::create(path).unwrap();
    let mut writer = SerializedFileWriter::new(file, schema, Default::default()).unwrap();
    let mut row_group = writer.next_row_group().unwrap();

    let mut id = row_group.next_column().unwrap().unwrap();
    id.typed::<Int32Type>()
        .write_batch(&[1, 2, 3], None, None)
        .unwrap();
    id.close().unwrap();

    let mut name = row_group.next_column().unwrap().unwrap();
    name.typed::<ByteArrayType>()
        .write_batch(
            &[
                ByteArray::from("alpha"),
                ByteArray::from("beta"),
                ByteArray::from("gamma"),
            ],
            None,
            None,
        )
        .unwrap();
    name.close().unwrap();
    row_group.close().unwrap();
    writer.close().unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_starts_on_a_record_and_keeps_its_first_row() {
        let input = "a,b\n\"x\ny\",2\n3,4\n\"tail";
        let cut = complete_records_len(input);
        assert_eq!(
            &input[cut..],
            "\"tail",
            "the cut lands after the last whole record"
        );
        let page = parse_csv_page(&input[..cut], b',');
        assert!(page.headers.is_empty(), "a page has no header of its own");
        assert_eq!(page.rows.len(), 3);
        assert_eq!(page.rows[0], ["a", "b"]);
        assert_eq!(
            page.rows[1],
            ["x\ny", "2"],
            "a quoted newline stays in the cell"
        );
        assert_eq!(complete_records_len("no newline here"), 0);
        assert_eq!(records_end_after("a\nb\nc\n", 2), 4);
        assert_eq!(
            records_end_after("a\nb\n", 5),
            0,
            "fewer records than asked"
        );
    }

    #[test]
    fn the_page_cut_agrees_with_the_parser_on_quotes() {
        // A delimiter and a doubled quote inside a quoted field: the cut must
        // land after the same records the parser builds fields for.
        let input = "a,b\n\"x,\"\"y\",2\n3,4\n";
        assert_eq!(complete_records_len(input), input.len());
        let doc = parse_csv(input, b',', false);
        assert_eq!(doc.rows.len(), 2);
        assert_eq!(doc.rows[0], ["x,\"y", "2"]);
    }

    #[test]
    fn csv_quotes_crlf_and_newlines() {
        let doc = parse_csv(
            "name,note\r\nalice,\"hello, world\"\r\nbob,\"line1\nline2\"\r\n",
            b',',
            false,
        );
        assert_eq!(doc.headers, ["name", "note"]);
        assert_eq!(doc.rows.len(), 2);
        assert_eq!(doc.rows[0], ["alice", "hello, world"]);
        assert_eq!(doc.rows[1], ["bob", "line1\nline2"]);
        assert!(!doc.truncated);
    }

    #[test]
    fn csv_handles_escaped_quotes_bom_and_ragged_rows() {
        let doc = parse_csv("\u{feff}a,b\n\"x\"\"y\",2\n3\n", b',', false);
        assert_eq!(doc.headers, ["a", "b"]);
        assert_eq!(doc.rows[0], ["x\"y", "2"]);
        assert_eq!(doc.rows[1], ["3", ""]);
        assert!(!doc.truncated);
    }

    #[test]
    fn csv_skips_blank_records_and_caps_cells() {
        let long = "x".repeat(MAX_CELL_BYTES + 50);
        let doc = parse_csv(&format!("a,b\n\n1,{long}\n"), b',', false);
        assert_eq!(doc.rows.len(), 1);
        assert_eq!(doc.rows[0][0], "1");
        assert!(doc.rows[0][1].len() <= MAX_CELL_BYTES);
        assert!(doc.truncated);
    }

    #[test]
    fn csv_caps_rows_and_columns() {
        let mut text = String::new();
        for row in 0..=MAX_ROWS + 5 {
            text.push_str(&format!("{row},b\n"));
        }
        let doc = parse_csv(&text, b',', false);
        assert_eq!(doc.headers, ["0", "b"]);
        assert_eq!(doc.rows.len(), MAX_ROWS);
        assert!(doc.truncated);

        let mut wide = String::new();
        for index in 0..MAX_COLUMNS + 5 {
            if index > 0 {
                wide.push(',');
            }
            wide.push('h');
        }
        wide.push('\n');
        let doc = parse_csv(&wide, b',', false);
        assert_eq!(doc.headers.len(), MAX_COLUMNS);
        assert!(doc.truncated);
    }

    #[test]
    fn delimiter_detection_prefers_common_separator() {
        assert_eq!(delimiter_for("x.csv", "a;b;c\nd;e;f\n"), b';');
        assert_eq!(delimiter_for("x.csv", "a,b\tc\n1,2\t3\n"), b',');
        assert_eq!(delimiter_for("x.tsv", "a,b\tc\n"), b'\t');
        assert_eq!(delimiter_for("x.csv", "single\n"), b',');
    }

    fn collect_table_text(shape: &egui::Shape, out: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => out.push(text.galley.text().to_owned()),
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect_table_text(shape, out);
                }
            }
            _ => {}
        }
    }

    fn render_table_frames(doc: &TableDoc, kind: TableKind) -> egui::FullOutput {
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
                show(ui, doc, 44, kind);
            });
            frame.textures_delta.clear();
            assert!(
                frame.shapes.len() < 20_000,
                "table preview created an unbounded number of widgets"
            );
            last = Some(frame);
        }
        last.expect("two rendered frames")
    }

    #[test]
    fn csv_and_tsv_render_quoted_newlines_and_wide_cells() {
        let csv = parse_csv(
            "name,note\n\"alice\",\"hello, world\"\n\"bob\",\"line1\nline2\"\n",
            b',',
            false,
        );
        let tsv = parse_csv(
            "name\tnote\n\"alice\"\t\"hello\tworld\"\n\"wide\"\t\"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\"\n",
            b'\t',
            false,
        );
        for (doc, kind) in [(csv, TableKind::Csv), (tsv, TableKind::Tsv)] {
            let frame = render_table_frames(&doc, kind);
            assert!(!frame.shapes.is_empty());
            let mut texts = Vec::new();
            for clipped in &frame.shapes {
                collect_table_text(&clipped.shape, &mut texts);
            }
            assert!(
                texts.iter().any(|text| text == "name"),
                "table headers should be painted: {texts:?}"
            );
        }
    }

    #[test]
    fn render_empty_and_malformed_tables_without_panicking() {
        let empty = parse_csv("", b',', false);
        let frame = render_table_frames(&empty, TableKind::Csv);
        assert!(!frame.shapes.is_empty());

        let malformed = parse_csv("a,b\n\"unterminated", b',', true);
        let frame = render_table_frames(&malformed, TableKind::Csv);
        assert!(!frame.shapes.is_empty());
    }

    #[cfg(feature = "parquet")]
    #[test]
    fn render_parquet_wide_long_and_truncated_fixtures() {
        let dir = crate::testutil::TempDir::new();
        let wide_path = dir.file("wide.parquet", b"");
        write_wide_parquet(&wide_path, MAX_COLUMNS + 8);
        let wide = parse_parquet(&wide_path);
        assert!(wide.error.is_none(), "{:?}", wide.error);
        let frame = render_table_frames(&wide, TableKind::Parquet);
        let mut texts = Vec::new();
        for clipped in &frame.shapes {
            collect_table_text(&clipped.shape, &mut texts);
        }
        assert!(texts.iter().any(|text| text == "c0"), "{texts:?}");
        assert!(
            texts.iter().any(|text| text.contains("32")),
            "the capped-column note should be visible: {texts:?}"
        );

        let long_path = dir.file("long.parquet", b"");
        write_long_value_parquet(&long_path);
        let long = parse_parquet(&long_path);
        assert!(long.error.is_none(), "{:?}", long.error);
        let frame = render_table_frames(&long, TableKind::Parquet);
        assert!(!frame.shapes.is_empty());

        let bad_path = dir.file("bad.parquet", b"not parquet!");
        let bad = parse_parquet(&bad_path);
        assert!(bad.error.is_some());
        let frame = render_table_frames(&bad, TableKind::Parquet);
        let mut texts = Vec::new();
        for clipped in &frame.shapes {
            collect_table_text(&clipped.shape, &mut texts);
        }
        assert!(
            texts.iter().any(|text| text.contains("PAR1")),
            "a corrupt file must render its error, not a blank table: {texts:?}"
        );
    }

    #[cfg(feature = "parquet")]
    #[test]
    fn render_parquet_in_the_headless_table_view() {
        let dir = crate::testutil::TempDir::new();
        let path = dir.file("sample.parquet", b"");
        write_test_parquet(&path);
        let doc = parse_parquet(&path);
        assert!(doc.error.is_none(), "{:?}", doc.error);
        let frame = render_table_frames(&doc, TableKind::Parquet);
        assert!(!frame.shapes.is_empty());
        let mut texts = Vec::new();
        for clipped in &frame.shapes {
            collect_table_text(&clipped.shape, &mut texts);
        }
        for expected in ["Parquet preview", "id", "alpha"] {
            assert!(
                texts.iter().any(|text| text.contains(expected)),
                "missing {expected:?}: {texts:?}"
            );
        }
    }

    #[test]
    fn table_renders_without_edit_controls() {
        let doc = parse_csv("name,value\nalpha,1\nbeta,2\n", b',', false);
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
                show(ui, &doc, 44, TableKind::Csv);
            });
            frame.textures_delta.clear();
        }
    }

    #[cfg(feature = "parquet")]
    fn write_wide_parquet(path: &Path, columns: usize) {
        use parquet::data_type::Int32Type;
        use parquet::file::writer::SerializedFileWriter;
        use parquet::schema::parser::parse_message_type;
        use std::sync::Arc;

        let mut message = String::from("message schema {");
        for index in 0..columns {
            message.push_str(&format!(" REQUIRED INT32 c{index};"));
        }
        message.push('}');
        let schema = Arc::new(parse_message_type(&message).unwrap());
        let file = File::create(path).unwrap();
        let mut writer = SerializedFileWriter::new(file, schema, Default::default()).unwrap();
        let mut row_group = writer.next_row_group().unwrap();
        for index in 0..columns {
            let mut column = row_group.next_column().unwrap().unwrap();
            column
                .typed::<Int32Type>()
                .write_batch(&[index as i32], None, None)
                .unwrap();
            column.close().unwrap();
        }
        row_group.close().unwrap();
        writer.close().unwrap();
    }

    #[cfg(feature = "parquet")]
    fn write_repeated_parquet(path: &Path) {
        use parquet::data_type::Int32Type;
        use parquet::file::writer::SerializedFileWriter;
        use parquet::schema::parser::parse_message_type;
        use std::sync::Arc;

        let schema = Arc::new(
            parse_message_type(
                "message schema {
                    REQUIRED INT32 id;
                    REPEATED INT32 tags;
                }",
            )
            .unwrap(),
        );
        let file = File::create(path).unwrap();
        let mut writer = SerializedFileWriter::new(file, schema, Default::default()).unwrap();
        let mut row_group = writer.next_row_group().unwrap();
        let mut id = row_group.next_column().unwrap().unwrap();
        id.typed::<Int32Type>()
            .write_batch(&[7], None, None)
            .unwrap();
        id.close().unwrap();
        let mut tags = row_group.next_column().unwrap().unwrap();
        tags.typed::<Int32Type>()
            .write_batch(&[10, 20], Some(&[1, 1]), Some(&[0, 1]))
            .unwrap();
        tags.close().unwrap();
        row_group.close().unwrap();
        writer.close().unwrap();
    }

    #[cfg(feature = "parquet")]
    fn write_long_value_parquet(path: &Path) {
        use parquet::data_type::{ByteArray, ByteArrayType};
        use parquet::file::writer::SerializedFileWriter;
        use parquet::schema::parser::parse_message_type;
        use std::sync::Arc;

        let schema = Arc::new(
            parse_message_type("message schema { REQUIRED BYTE_ARRAY value (UTF8); }").unwrap(),
        );
        let file = File::create(path).unwrap();
        let mut writer = SerializedFileWriter::new(file, schema, Default::default()).unwrap();
        let mut row_group = writer.next_row_group().unwrap();
        let mut value = row_group.next_column().unwrap().unwrap();
        let long = ByteArray::from("x".repeat(MAX_CELL_BYTES + 40).into_bytes());
        value
            .typed::<ByteArrayType>()
            .write_batch(&[long], None, None)
            .unwrap();
        value.close().unwrap();
        row_group.close().unwrap();
        writer.close().unwrap();
    }

    #[cfg(feature = "parquet")]
    fn write_test_parquet(path: &Path) {
        super::write_test_parquet_fixture(path);
    }

    #[cfg(not(feature = "parquet"))]
    #[test]
    fn parquet_preview_explains_when_the_feature_is_disabled() {
        let dir = crate::testutil::TempDir::new();
        let path = dir.file("sample.parquet", b"");
        let doc = parse_parquet(&path);
        assert!(
            doc.error
                .as_deref()
                .is_some_and(|error| error.contains("not enabled"))
        );
    }

    #[cfg(feature = "parquet")]
    #[test]
    fn parquet_reads_a_bounded_row_prefix() {
        let dir = crate::testutil::TempDir::new();
        let path = dir.file("sample.parquet", b"");
        write_test_parquet(&path);
        let doc = parse_parquet(&path);
        assert!(doc.error.is_none(), "{:?}", doc.error);
        assert_eq!(doc.headers, ["id", "name"]);
        assert_eq!(doc.rows.len(), 3);
        assert_eq!(doc.rows[0], ["1", "alpha"]);
        assert_eq!(doc.rows[2], ["3", "gamma"]);
        assert_eq!(doc.total_rows, Some(3));
        assert!(!doc.truncated);
    }

    #[cfg(feature = "parquet")]
    #[test]
    fn parquet_projects_a_wide_file_to_the_column_cap() {
        let dir = crate::testutil::TempDir::new();
        let path = dir.file("wide.parquet", b"");
        write_wide_parquet(&path, MAX_COLUMNS + 8);
        let doc = parse_parquet(&path);
        assert!(doc.error.is_none(), "{:?}", doc.error);
        assert_eq!(doc.headers.len(), MAX_COLUMNS);
        assert_eq!(doc.headers[0], "c0");
        assert_eq!(doc.headers[MAX_COLUMNS - 1], "c31");
        assert!(doc.truncated);
        assert!(doc.note.as_deref().is_some_and(|note| note.contains("32")));
    }

    #[cfg(feature = "parquet")]
    #[test]
    fn parquet_skips_repeated_columns_with_a_notice() {
        let dir = crate::testutil::TempDir::new();
        let path = dir.file("repeated.parquet", b"");
        write_repeated_parquet(&path);
        let doc = parse_parquet(&path);
        assert!(doc.error.is_none(), "{:?}", doc.error);
        assert_eq!(doc.headers, ["id"]);
        assert_eq!(doc.rows[0], ["7"]);
        assert!(doc.truncated);
        assert!(
            doc.note
                .as_deref()
                .is_some_and(|note| note.contains("repeated"))
        );
    }

    #[cfg(feature = "parquet")]
    #[test]
    fn parquet_rejects_truncated_and_corrupt_footers_before_allocating() {
        let dir = crate::testutil::TempDir::new();
        let path = dir.file("bad.parquet", b"not parquet!");
        let doc = parse_parquet(&path);
        assert!(doc.error.as_deref().is_some_and(|e| e.contains("PAR1")));

        let path = dir.file("short.parquet", b"PAR1");
        assert!(parse_parquet(&path).error.is_some());

        // Header + an impossible metadata length + trailer: rejected without
        // asking the Parquet reader to allocate a footer-sized buffer.
        let mut evil = b"PAR1".to_vec();
        evil.extend_from_slice(&u32::MAX.to_le_bytes());
        evil.extend_from_slice(b"PAR1");
        let path = dir.file("evil.parquet", &evil);
        let doc = parse_parquet(&path);
        assert!(doc.error.as_deref().is_some_and(|e| e.contains("footer")));
    }

    #[cfg(feature = "parquet")]
    #[test]
    fn parquet_caps_oversized_string_cells() {
        let dir = crate::testutil::TempDir::new();
        let path = dir.file("long.parquet", b"");
        write_long_value_parquet(&path);
        let doc = parse_parquet(&path);
        assert!(doc.error.is_none(), "{:?}", doc.error);
        assert_eq!(doc.rows[0][0].len(), MAX_CELL_BYTES);
        assert!(doc.rows[0][0].ends_with('\u{2026}'));
        assert!(doc.truncated);
    }

    #[cfg(feature = "parquet")]
    #[test]
    fn parquet_snapshot_reader_rejects_oversized_chunk_requests() {
        let reader = SourceChunkReader {
            source: Arc::new(crate::source::MemSource::new(vec![0; 8])),
        };
        assert!(reader.get_bytes(0, MAX_SOURCE_CHUNK + 1).is_err());
        assert_eq!(reader.len(), 8);
    }

    #[cfg(feature = "parquet")]
    #[test]
    fn parquet_reads_from_a_document_snapshot() {
        let dir = crate::testutil::TempDir::new();
        let path = dir.file("snapshot.parquet", b"");
        write_test_parquet(&path);
        let bytes = std::fs::read(&path).unwrap();
        let source = Arc::new(crate::source::MemSource::new(bytes));
        let doc = parse_parquet_source(source);
        assert!(doc.error.is_none(), "{:?}", doc.error);
        assert_eq!(doc.rows.len(), 3);
        assert_eq!(doc.rows[0], ["1", "alpha"]);
    }

    #[cfg(feature = "parquet")]
    #[test]
    fn parquet_invalid_file_is_an_error_not_a_panic() {
        let dir = crate::testutil::TempDir::new();
        let path = dir.file("broken.parquet", b"not a parquet file");
        let doc = parse_parquet(&path);
        assert!(doc.error.is_some());
        assert!(doc.rows.is_empty());
    }
}
