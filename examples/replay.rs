//! Replay an encoding report without the GUI.
//!
//! Opens a file through the real open pipeline, prints the detected codec and
//! the first bytes, then re-interprets the same bytes with `--from`/`--to`
//! labels and prints the first lines again. This turns "the first line stays
//! old" into evidence: which codec was detected, which codec the rows were
//! decoded with, and what the bytes give under each label.
//!
//! Usage:
//!   cargo run --example replay -- FILE [--from LABEL] [--to LABEL]
//!        [--hex N] [--lines N]
//!
//! ASCII-only output on purpose, so it pastes into a report unchanged.

use whim::doc::Doc;
use whim::encoding::{self, Encoding};
use whim::open::{self, OpenOptions};
use whim::table::{self, TableKind};

const USAGE: &str =
    "usage: cargo run --example replay -- FILE [--from LABEL] [--to LABEL] [--hex N] [--lines N]";

struct Options {
    file: Option<std::path::PathBuf>,
    from: Option<Encoding>,
    to: Option<Encoding>,
    hex: usize,
    lines: usize,
}

fn main() {
    if let Err(message) = run() {
        eprintln!("replay: {message}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let options = parse_options()?;
    let path = options.file.clone().ok_or_else(|| USAGE.to_owned())?;
    let opened = open::open_blocking_with(&path, OpenOptions::default())
        .map_err(|error| error.short_message())?;

    println!("file:      {}", path.display());
    println!("size:      {} bytes", opened.len);
    println!(
        "detected:  {} ({:?}), bom: {}, eol: {}, binary: {}",
        opened.encoding.label(),
        opened.encoding_source,
        opened.has_bom,
        opened.eol.label(),
        opened.binary
    );
    print_hex(&opened.head, options.hex);
    print_lines(
        &opened.head,
        opened.encoding,
        options.lines,
        "detected codec",
    );

    let name = opened.name.clone();
    let head = opened.head.clone();
    let length = opened.len;
    let kind = TableKind::from_name(&name);

    let mut doc = Doc::new(opened, 1, Box::new(|| {}));

    if let Some(from) = options.from {
        doc.reinterpret(from)
            .map_err(|error| format!("could not re-interpret as {}: {error}", from.label()))?;
        print_doc_state(&doc, "--from");
        print_lines(&head, from, options.lines, "--from");
        print_row(&head, from, kind, length, "--from");
    }

    if let Some(to) = options.to {
        doc.reinterpret(to)
            .map_err(|error| format!("could not re-interpret as {}: {error}", to.label()))?;
        print_doc_state(&doc, "--to");
        print_lines(&head, to, options.lines, "--to");
        print_row(&head, to, kind, length, "--to");
    }

    println!(
        "note: line text comes from the first {} bytes only",
        head.len()
    );
    Ok(())
}

fn parse_options() -> Result<Options, String> {
    use lexopt::prelude::*;
    let mut options = Options {
        file: None,
        from: None,
        to: None,
        hex: 32,
        lines: 3,
    };
    let mut parser = lexopt::Parser::from_env();
    while let Some(arg) = parser.next().map_err(|error| error.to_string())? {
        match arg {
            Long("from") => options.from = Some(encoding_arg(&mut parser, "--from")?),
            Long("to") => options.to = Some(encoding_arg(&mut parser, "--to")?),
            Long("hex") => options.hex = count_arg(&mut parser, "--hex")?,
            Long("lines") => options.lines = count_arg(&mut parser, "--lines")?,
            Short('h') | Long("help") => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            Value(value) => options.file = Some(std::path::PathBuf::from(value)),
            other => return Err(format!("unexpected argument {other:?}\n{USAGE}")),
        }
    }
    if options.lines == 0 {
        return Err("--lines must be at least 1".to_owned());
    }
    Ok(options)
}

fn encoding_arg(parser: &mut lexopt::Parser, flag: &str) -> Result<Encoding, String> {
    use lexopt::prelude::*;
    let value = parser
        .value()
        .map_err(|error| error.to_string())?
        .string()
        .map_err(|error| error.to_string())?;
    Encoding::from_label(&value)
        .ok_or_else(|| format!("unknown encoding label for {flag}: {value}"))
}

fn count_arg(parser: &mut lexopt::Parser, flag: &str) -> Result<usize, String> {
    use lexopt::prelude::*;
    parser
        .value()
        .map_err(|error| error.to_string())?
        .string()
        .map_err(|error| error.to_string())?
        .parse()
        .map_err(|_| format!("{flag} needs a whole number"))
}

fn print_hex(head: &[u8], count: usize) {
    let bytes = &head[..head.len().min(count)];
    let mut hex = String::new();
    for byte in bytes {
        hex.push_str(&format!("{byte:02X} "));
    }
    println!("first {count} bytes:");
    println!("  hex:   {}", hex.trim_end());
    println!("  ascii: {}", ascii(bytes));
}

fn ascii(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| {
            if (0x20..0x7F).contains(byte) {
                char::from(*byte)
            } else {
                '.'
            }
        })
        .collect()
}

fn print_doc_state(doc: &Doc, step: &str) {
    println!(
        "{step}:     codec {}, bom {}, eol {}",
        doc.encoding.label(),
        doc.has_bom,
        doc.eol.label()
    );
}

fn print_lines(head: &[u8], enc: Encoding, count: usize, step: &str) {
    // The BOM is reported on the detection line above; do not print it as text.
    let text = encoding::decode_bytes(head, enc);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    println!("{step}: first {count} lines decoded as {}:", enc.label());
    for (index, line) in text.split('\n').take(count).enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        println!("  {:>3}: {}", index + 1, visible(line));
    }
}

fn visible(line: &str) -> String {
    line.chars()
        .map(|c| match c {
            '\t' => "\\t".to_owned(),
            '\r' => "\\r".to_owned(),
            c if c.is_control() => format!("\\u{{{:04X}}}", c as u32),
            c => c.to_string(),
        })
        .collect()
}

fn print_row(head: &[u8], enc: Encoding, kind: Option<TableKind>, len: u64, step: &str) {
    let Some(kind) = kind.filter(|kind| *kind != TableKind::Parquet) else {
        return;
    };
    let text = encoding::decode_bytes(head, enc);
    let delimiter = table::delimiter_for("", &text);
    let truncated = (head.len() as u64) < len;
    let doc = table::parse_csv(&text, delimiter, truncated);
    println!("{step}: table first row ({kind:?}):");
    println!("  headers: {:?}", doc.headers);
    println!("  first:   {:?}", doc.rows.first());
}
