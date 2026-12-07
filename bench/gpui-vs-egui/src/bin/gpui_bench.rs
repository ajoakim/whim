//! GPUI-CE half of the GPUI-CE vs egui comparison.
//!
//! This uses GPUI's own virtualized `uniform_list`, which builds only the rows
//! in the viewport plus its small buffer, matching the egui painter's visible
//! row count. The window scrolls by requesting the next strict top row each
//! frame rather than injecting input.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    App, Bounds, Context, IntoElement, Render, ScrollStrategy, UniformListScrollHandle, Window,
    WindowBounds, WindowOptions, div, point, prelude::*, px, rgb, size, uniform_list,
};
use gpui_vs_egui::{FONT_SIZE, ROW_HEIGHT, RunState, Tick, WINDOW_HEIGHT, WINDOW_WIDTH, line_text};

struct BenchView {
    state: Rc<RefCell<RunState>>,
    scroll: UniformListScrollHandle,
    first_frame_scheduled: bool,
}

impl BenchView {
    fn new(started_at: Instant) -> Self {
        Self {
            state: Rc::new(RefCell::new(RunState::new(started_at))),
            scroll: UniformListScrollHandle::new(),
            first_frame_scheduled: false,
        }
    }
}

impl Render for BenchView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.first_frame_scheduled {
            self.first_frame_scheduled = true;
            let state = self.state.clone();
            // on_next_frame runs after the first frame has actually been painted.
            window.on_next_frame(move |_, _| state.borrow_mut().mark_first_frame());
        }

        let tick = self.state.borrow_mut().tick();
        if tick == Tick::Finish {
            self.state.borrow().finish("gpui-ce-d3d11");
        }
        let top_row = self.state.borrow().top_row;
        self.scroll
            .scroll_to_item_strict(top_row, ScrollStrategy::Top);

        let state = self.state.clone();
        let list = uniform_list(
            "benchmark-rows",
            gpui_vs_egui::ROWS,
            cx.processor(move |_view, range: std::ops::Range<usize>, _window, _cx| {
                state.borrow_mut().note_visible_start(range.start);
                range
                    .map(|row| {
                        div()
                            .h(px(ROW_HEIGHT))
                            .w_full()
                            .flex()
                            .items_center()
                            .px_2()
                            .overflow_hidden()
                            .font_family("Consolas")
                            .text_size(px(FONT_SIZE))
                            .text_color(rgb(0xd0d4d8))
                            .child(line_text(row))
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full();

        // Keep the event loop producing frames for the measured scroll run.
        window.request_animation_frame();

        div().size_full().bg(rgb(0x101418)).child(list)
    }
}

fn main() {
    println!("bench_renderer=GPUI-CE Windows backend (Direct3D 11)");
    let started_at = Instant::now();
    let bounds = Bounds {
        origin: point(px(80.0), px(80.0)),
        size: size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT)),
    };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        // Match egui's undecorated viewport so both content areas are 1000x720.
        titlebar: None,
        ..Default::default()
    };
    gpui_platform::application().run(move |cx: &mut App| {
        cx.open_window(options, |_window, cx| {
            cx.new(|_cx| BenchView::new(started_at))
        })
        .expect("open GPUI benchmark window");
        cx.activate(true);
    });
}
