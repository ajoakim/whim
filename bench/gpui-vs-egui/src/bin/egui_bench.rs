//! egui half of the GPUI-CE vs egui comparison.
//!
//! The painter path matches how Whim draws its text view: visible rows are
//! painted directly, not built as retained widgets.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use eframe::egui;
use eframe::glow::HasContext as _;
use gpui_vs_egui::{FONT_SIZE, ROW_HEIGHT, RunState, Tick, WINDOW_HEIGHT, WINDOW_WIDTH, line_text};

/// Mirrors `src/view/textview.rs`: visible rows are painted from cached galleys,
/// with layout paid only when a row is first seen.
const GALLEY_CACHE: usize = 1024;

struct BenchApp {
    state: RunState,
    frames: u32,
    galleys: HashMap<usize, Arc<egui::Galley>>,
}

impl BenchApp {
    fn new(started_at: Instant) -> Self {
        Self {
            state: RunState::new(started_at),
            frames: 0,
            galleys: HashMap::with_capacity(GALLEY_CACHE),
        }
    }

    fn draw(&mut self, ui: &mut egui::Ui) {
        let rect = ui.max_rect();
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, egui::Color32::from_rgb(16, 20, 24));
        let font = egui::FontId::monospace(FONT_SIZE);
        let color = egui::Color32::from_rgb(208, 212, 216);
        let rows = self.state.visible_rows();
        self.state.note_visible_start(self.state.top_row);
        for offset in 0..rows {
            let row = (self.state.top_row + offset) % gpui_vs_egui::ROWS;
            let y = rect.top() + offset as f32 * ROW_HEIGHT + 2.0;
            let key = row % GALLEY_CACHE;
            let galley = if let Some(galley) = self.galleys.get(&key) {
                galley.clone()
            } else {
                let galley = painter.layout_no_wrap(line_text(row).to_owned(), font.clone(), color);
                self.galleys.insert(key, galley.clone());
                galley
            };
            painter.galley(egui::pos2(rect.left() + 8.0, y), galley, color);
        }
    }
}

/// Load the same Windows face GPUI uses (Consolas) instead of egui's bundled
/// Hack, removing font choice as an explanation for layout cost. The fallback
/// keeps the benchmark runnable on hosts without the font.
#[cfg(windows)]
fn use_consolas(ctx: &egui::Context) {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".to_owned());
    let path = std::path::Path::new(&windir).join("Fonts/consola.ttf");
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "Consolas".to_owned(),
        Arc::new(egui::FontData::from_owned(bytes)),
    );
    fonts
        .families
        .entry(egui::FontFamily::Monospace)
        .or_default()
        .insert(0, "Consolas".to_owned());
    ctx.set_fonts(fonts);
}

#[cfg(not(windows))]
fn use_consolas(_ctx: &egui::Context) {}

impl eframe::App for BenchApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.frames += 1;
        match self.frames {
            1 => ui.ctx().request_repaint(),
            2 => {
                self.state.mark_first_frame();
                ui.ctx().request_repaint();
            }
            _ => {
                if self.state.tick() == Tick::Finish {
                    self.state.finish("egui-glow");
                }
                ui.ctx().request_repaint();
            }
        }
        self.draw(ui);
    }
}

fn main() -> eframe::Result<()> {
    let started_at = Instant::now();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([WINDOW_WIDTH, WINDOW_HEIGHT])
            .with_decorations(false)
            .with_title("egui text benchmark"),
        glow_options: eframe::egui_glow::GlowConfiguration {
            vsync: true,
            ..Default::default()
        },
        ..Default::default()
    };
    eframe::run_native(
        "egui text benchmark",
        options,
        Box::new(move |cc| {
            use_consolas(&cc.egui_ctx);
            if let Some(gl) = cc.gl.as_ref() {
                // SAFETY: the context is current during app creation.
                let renderer = unsafe { gl.get_parameter_string(eframe::glow::RENDERER) };
                println!("bench_renderer={renderer}");
            }
            Ok(Box::new(BenchApp::new(started_at)))
        }),
    )
}
