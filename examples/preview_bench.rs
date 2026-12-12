//! Times the Markdown preview on a synthetic large document.
//!
//! The document holds about as many blocks and fences as a 400 KB Markdown file,
//! so a regression in the first frame or in a window resize shows up as a number.
//!
//! ```sh
//! cargo run --release --example preview_bench
//! cargo run --release --example preview_bench -- --max-first-ms 200 --max-resize-ms 20
//! ```
//!
//! Exits 1 when a budget is missed.

use eframe::egui;
use std::process::ExitCode;
use std::time::{Duration, Instant};
use whim::markdown::{self, MarkdownDoc, MarkdownStyle, TableUiStates};

const FIRST_FRAME_BUDGET_MS: f64 = 250.0;
const RESIZE_FRAME_BUDGET_MS: f64 = 20.0;
const SETTLE_FRAMES: usize = 400;
const STEADY_FRAMES: usize = 10;

/// About 400 KB: headings, wrapping prose, 280 fenced code blocks, tables and
/// lists, so the layout has the mix a real document has.
fn synthetic_document() -> String {
    let mut source = String::with_capacity(420_000);
    for section in 0..340 {
        source.push_str(&format!("## Section {section}\n\n"));
        source.push_str(
            "The preview wraps this paragraph at the column width. It is long enough to take \
             three or four lines, and it carries `inline code`, **bold text** and a \
             [link](https://example.com) so the painter does real work.\n\n",
        );
        source.push_str(&format!(
            "- first item of section {section}\n- second item with `code`\n- third item\n\n"
        ));
        if section % 8 == 0 {
            source.push_str("```rust\n");
            for line in 0..24 {
                source.push_str(&format!(
                    "fn item_{section}_{line}() -> u32 {{ {} }}\n",
                    line * 3
                ));
            }
            source.push_str("```\n\n");
        }
        if section % 16 == 0 {
            source.push_str("| name | value |\n|---|---|\n| one | 1 |\n| two | 2 |\n\n");
        }
        if section % 12 == 0 {
            source.push_str("> A quoted line that also wraps at the column width.\n\n");
        }
    }
    source
}

fn call(
    ctx: &egui::Context,
    doc: &MarkdownDoc,
    states: &mut TableUiStates,
    size: egui::Vec2,
    clock: &mut f64,
) -> (f64, Duration) {
    *clock += 1.0 / 60.0;
    draw(ctx, doc, states, size, *clock)
}

fn draw(
    ctx: &egui::Context,
    doc: &MarkdownDoc,
    states: &mut TableUiStates,
    size: egui::Vec2,
    time: f64,
) -> (f64, Duration) {
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
        time: Some(time),
        ..Default::default()
    };
    let started = Instant::now();
    let output = ctx.run_ui(raw, |ui| {
        let _ = markdown::show_with_table_editing(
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
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    let repaint = output
        .viewport_output
        .values()
        .next()
        .map_or(Duration::ZERO, |viewport| viewport.repaint_delay);
    output.drop_without_applying_deltas();
    (ms, repaint)
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    values.get(values.len() / 2).copied().unwrap_or(0.0)
}

fn main() -> ExitCode {
    let mut max_first = FIRST_FRAME_BUDGET_MS;
    let mut max_resize = RESIZE_FRAME_BUDGET_MS;
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .and_then(|text| text.parse::<f64>().ok())
                .unwrap_or_default()
        };
        match flag.as_str() {
            "--max-first-ms" => max_first = value(),
            "--max-resize-ms" => max_resize = value(),
            "--help" | "-h" => {
                println!(
                    "usage: preview_bench [--max-first-ms F] [--max-resize-ms F]\n\
                     First frame budget {FIRST_FRAME_BUDGET_MS} ms, resize frame budget \
                     {RESIZE_FRAME_BUDGET_MS} ms."
                );
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("unknown argument: {other}");
                return ExitCode::from(2);
            }
        }
    }

    let source = synthetic_document();
    let doc = markdown::parse(&source, false);
    let ctx = egui::Context::default();
    let mut states = TableUiStates::default();
    let wide = egui::vec2(1000.0, 800.0);
    let narrow = egui::vec2(760.0, 800.0);
    let mut clock = 0.0;

    // The first frame lays out the whole document, so it is the slow one.
    let (first_ms, _) = call(&ctx, &doc, &mut states, wide, &mut clock);
    let steady: Vec<f64> = (0..STEADY_FRAMES)
        .map(|_| call(&ctx, &doc, &mut states, wide, &mut clock).0)
        .collect();

    // A width change re-measures the heights a few blocks per frame. Time each
    // frame of that pass, and count how long the pass takes to finish.
    let mut frames = Vec::new();
    let mut settled = 0;
    for _ in 0..SETTLE_FRAMES {
        let (ms, repaint) = call(&ctx, &doc, &mut states, narrow, &mut clock);
        frames.push(ms);
        settled += 1;
        if repaint > Duration::from_millis(16) {
            break;
        }
    }

    println!(
        "document: {} KB, {} blocks",
        source.len() / 1024,
        doc.blocks.len()
    );
    println!("first frame:    {first_ms:8.1} ms   (budget {max_first:.0})");
    println!(
        "steady frame:   {:8.2} ms   (median of {STEADY_FRAMES}, {} blocks in view)",
        median(steady.clone()),
        blocks_in_view(&doc, wide)
    );
    println!(
        "resize frame:   {:8.2} ms avg, {:8.2} ms max over {settled} frames (budget {max_resize:.0})",
        frames.iter().sum::<f64>() / frames.len().max(1) as f64,
        frames.iter().copied().fold(0.0, f64::max)
    );

    let mut failed = false;
    if first_ms > max_first {
        eprintln!("preview_bench: first frame {first_ms:.1} ms is over {max_first:.0} ms");
        failed = true;
    }
    if let Some(&worst) = frames
        .iter()
        .max_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
        && worst > max_resize
    {
        eprintln!("preview_bench: a resize frame took {worst:.2} ms, over {max_resize:.0} ms");
        failed = true;
    }
    if failed {
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

/// A rough count of the blocks the first screen shows, for the printout only.
fn blocks_in_view(doc: &MarkdownDoc, size: egui::Vec2) -> usize {
    let paragraph = 5.0 * 18.0 + 6.0;
    ((size.y / paragraph).ceil() as usize + 2).min(doc.blocks.len())
}
