//! Startup clock and the bench stdout contract parsed by `cargo xtask measure`.
//!
//! `startup_ms` is spawn-to-second-frame: it says the window appeared, not that a
//! file did. The workload marks below are measured after a document is installed
//! and painted, so first paint, go-to resolution, search and scroll are not
//! conflated with window startup.

use eframe::egui;
use std::io::Write;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// One of the end-to-end workloads driven after the first frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Workload {
    Open,
    Goto,
    Search,
    Scroll,
}

impl Workload {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "open" => Some(Self::Open),
            "goto" => Some(Self::Goto),
            "search" => Some(Self::Search),
            "scroll" => Some(Self::Scroll),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Goto => "goto",
            Self::Search => "search",
            Self::Scroll => "scroll",
        }
    }
}

/// Validated workload arguments passed from the CLI into the app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BenchOptions {
    pub workload: Option<Workload>,
    /// 1-based line for `--bench-workload=goto`.
    pub goto_line: u64,
    /// Literal query for `--bench-workload=search`.
    pub query: String,
    /// Number of frames to sample for `--bench-workload=scroll`.
    pub scroll_frames: u32,
}

impl Default for BenchOptions {
    fn default() -> Self {
        Self {
            workload: None,
            goto_line: 1,
            query: String::new(),
            scroll_frames: 120,
        }
    }
}

/// Measured values for one workload. Each field is emitted only when measured.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BenchMarks {
    pub open_ms: Option<f64>,
    pub first_text_paint_ms: Option<f64>,
    pub goto_resolve_ms: Option<f64>,
    pub search_first_match_ms: Option<f64>,
    pub search_matches_per_sec: Option<f64>,
    pub scroll_p95_ms: Option<f64>,
}

impl BenchMarks {
    /// Stable `key=value` lines, followed by `bench_ready=1`. The parser is
    /// deliberately line-oriented; no value may contain a newline.
    pub fn lines(&self, workload: Workload) -> String {
        let mut out = format!("bench_workload={}\n", workload.name());
        if let Some(ms) = self.open_ms {
            out.push_str(&format!("open_ms={ms:.2}\n"));
        }
        if let Some(ms) = self.first_text_paint_ms {
            out.push_str(&format!("first_text_paint_ms={ms:.2}\n"));
        }
        if let Some(ms) = self.goto_resolve_ms {
            out.push_str(&format!("goto_resolve_ms={ms:.2}\n"));
        }
        if let Some(ms) = self.search_first_match_ms {
            out.push_str(&format!("search_first_match_ms={ms:.2}\n"));
        }
        if let Some(mps) = self.search_matches_per_sec {
            out.push_str(&format!("search_matches_per_sec={mps:.2}\n"));
        }
        if let Some(ms) = self.scroll_p95_ms {
            out.push_str(&format!("scroll_p95_ms={ms:.2}\n"));
        }
        out.push_str("bench_ready=1\n");
        out
    }
}

/// Writes one complete workload record and flushes it so the parent harness
/// sees `bench_ready` without waiting for process exit.
pub fn emit(marks: &BenchMarks, workload: Workload) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(marks.lines(workload).as_bytes());
    let _ = out.flush();
}

/// Nearest-rank p95 of a bounded frame sample. Empty input has no value.
pub fn p95(samples: &[f64]) -> Option<f64> {
    if samples.is_empty() {
        return None;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let rank = ((sorted.len() as f64) * 0.95).ceil() as usize;
    sorted
        .get(rank.saturating_sub(1).min(sorted.len() - 1))
        .copied()
}

pub struct StartupClock {
    t0: Instant,
    bench: bool,
    frames: u32,
    startup_ms: Option<u64>,
}

impl StartupClock {
    pub fn new(t0: Instant, bench: bool) -> Self {
        Self {
            t0,
            bench,
            frames: 0,
            startup_ms: None,
        }
    }

    /// Call at the top of every `App::ui`. Requests exactly one repaint (frame 1).
    pub fn on_frame(&mut self, ctx: &egui::Context) {
        self.frames = self.frames.saturating_add(1);
        match self.frames {
            1 => ctx.request_repaint(),
            2 => {
                let ms = self.t0.elapsed().as_millis() as u64;
                self.startup_ms = Some(ms);
                let us = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_micros())
                    .unwrap_or(0);
                if self.bench {
                    let mut out = std::io::stdout().lock();
                    let _ = out.write_all(format_lines(crate::backend::BACKEND, ms, us).as_bytes());
                    let _ = out.flush();
                }
            }
            _ => {}
        }
    }

    pub fn startup_ms(&self) -> Option<u64> {
        self.startup_ms
    }
}

pub fn format_lines(backend: &str, startup_ms: u64, first_frame_unix_us: u128) -> String {
    format!(
        "backend={backend}\nstartup_ms={startup_ms}\nfirst_frame_unix_us={first_frame_unix_us}\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_format() {
        assert_eq!(
            format_lines("glow", 142, 1761955200123456),
            "backend=glow\nstartup_ms=142\nfirst_frame_unix_us=1761955200123456\n"
        );
    }

    #[test]
    fn workload_parse_round_trips() {
        for w in [
            Workload::Open,
            Workload::Goto,
            Workload::Search,
            Workload::Scroll,
        ] {
            assert_eq!(Workload::parse(w.name()), Some(w));
        }
        assert_eq!(Workload::parse("bogus"), None);
    }

    #[test]
    fn marks_emit_only_measured_values_and_ready_last() {
        let marks = BenchMarks {
            open_ms: Some(12.345),
            first_text_paint_ms: Some(13.0),
            ..BenchMarks::default()
        };
        let text = marks.lines(Workload::Open);
        assert_eq!(
            text,
            "bench_workload=open\nopen_ms=12.35\nfirst_text_paint_ms=13.00\nbench_ready=1\n"
        );
        assert!(text.ends_with("bench_ready=1\n"));
        assert!(!text.contains("goto_resolve_ms"));
    }

    #[test]
    fn p95_uses_nearest_rank_and_empty_is_none() {
        assert_eq!(p95(&[]), None);
        assert_eq!(p95(&[5.0]), Some(5.0));
        let samples: Vec<f64> = (1..=100).map(f64::from).collect();
        assert_eq!(p95(&samples), Some(95.0));
    }
}
