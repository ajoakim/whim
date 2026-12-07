//! Shared workload and process metrics for the GPUI-CE vs egui comparison.
//!
//! Both binaries render the same synthetic log: one million logical rows in a
//! 1000x720 window, 18px high, monospace. Only the visible rows are built each
//! frame. Each process reports its own first-frame time, frame intervals, CPU
//! time and peak/settled memory, so the runner does not have to sample from
//! outside. The clock is passed in from `main` so framework/window startup is
//! included, not just view construction.

use std::io::Write;
use std::sync::OnceLock;
use std::time::Instant;

/// Logical rows in the document. Neither framework may materialize them all.
pub const ROWS: usize = 1_000_000;
/// Window content size, in logical pixels.
pub const WINDOW_WIDTH: f32 = 1000.0;
pub const WINDOW_HEIGHT: f32 = 720.0;
/// Fixed row height and font size, shared by both renderers.
pub const ROW_HEIGHT: f32 = 18.0;
pub const FONT_SIZE: f32 = 12.0;
/// Number of scroll frames measured after the first painted frame.
pub const SCROLL_FRAMES: u32 = 180;
/// Rows advanced per frame. Eight rows at 60Hz is about 8,640 rows/second.
pub const ROWS_PER_FRAME: usize = 8;

/// A row of text with no per-frame allocation. The document repeats 1,024
/// distinct log lines; row identity still exercises the million-row index.
pub fn line_text(row: usize) -> &'static str {
    static LINES: OnceLock<Vec<String>> = OnceLock::new();
    let lines = LINES.get_or_init(|| {
        (0..1024)
            .map(|i| {
                let level = match i % 5 {
                    0 => "ERROR",
                    1 => "WARN",
                    2 => "INFO",
                    3 => "DEBUG",
                    _ => "TRACE",
                };
                format!(
                    "{i:08} 2026-12-07T06:{:02}:{:02}.{:03}Z {level:5} worker-{:02} \
                     request_id={:016x} latency={}ms msg=\"synthetic benchmark row with a \
                     reasonably long body so text layout is not trivial\"",
                    (i / 60) % 60,
                    i % 60,
                    (i * 37) % 1000,
                    i % 32,
                    (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15),
                    (i * 13) % 500,
                )
            })
            .collect()
    });
    &lines[row % lines.len()]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tick {
    /// Waiting for the first painted frame.
    Waiting,
    /// A scroll frame was sampled.
    Scroll,
    /// All requested scroll frames are done.
    Finish,
}

pub struct RunState {
    pub t0: Instant,
    pub first_frame_ms: Option<f64>,
    last_frame: Option<Instant>,
    intervals_ms: Vec<f64>,
    pub scroll_frames: u32,
    pub top_row: usize,
    cpu_start_ms: Option<f64>,
    /// True once the virtualized list was observed showing a nonzero first row.
    pub scroll_moved: bool,
}

impl RunState {
    pub fn new(started_at: Instant) -> Self {
        Self {
            t0: started_at,
            first_frame_ms: None,
            last_frame: None,
            intervals_ms: Vec::with_capacity(SCROLL_FRAMES as usize),
            scroll_frames: 0,
            top_row: 0,
            cpu_start_ms: process_cpu_ms(),
            scroll_moved: false,
        }
    }

    /// Called immediately after the first frame has been painted. Startup is
    /// main-entry-to-this-point, not first-render-callback.
    pub fn mark_first_frame(&mut self) {
        if self.first_frame_ms.is_none() {
            self.first_frame_ms = Some(self.t0.elapsed().as_secs_f64() * 1000.0);
            self.last_frame = Some(Instant::now());
        }
    }

    /// Sample one frame and advance the scroll position.
    pub fn tick(&mut self) -> Tick {
        if self.first_frame_ms.is_none() {
            return Tick::Waiting;
        }
        // Finish before sampling another interval, so exactly SCROLL_FRAMES
        // intervals are included in the percentile and the divisor.
        if self.scroll_frames >= SCROLL_FRAMES {
            return Tick::Finish;
        }
        let now = Instant::now();
        if let Some(last) = self.last_frame.replace(now) {
            self.intervals_ms.push((now - last).as_secs_f64() * 1000.0);
        }
        self.scroll_frames += 1;
        self.top_row = if self.top_row + ROWS_PER_FRAME >= ROWS {
            0
        } else {
            self.top_row + ROWS_PER_FRAME
        };
        Tick::Scroll
    }

    /// Record the first row the framework actually put on screen. A broken
    /// scroll request must not produce a perfect frame-pacing result.
    pub fn note_visible_start(&mut self, row: usize) {
        if row > 0 {
            self.scroll_moved = true;
        }
    }

    pub fn visible_rows(&self) -> usize {
        ((WINDOW_HEIGHT / ROW_HEIGHT).ceil() as usize).saturating_add(1)
    }

    /// Print one machine-readable record and terminate the benchmark process.
    pub fn finish(&self, backend: &str) -> ! {
        let intervals = &self.intervals_ms;
        let p50 = percentile(intervals, 0.50);
        let p95 = percentile(intervals, 0.95);
        let dropped = intervals.iter().filter(|ms| **ms > 25.0).count();
        let cpu_end = process_cpu_ms();
        let cpu_ms = match (self.cpu_start_ms, cpu_end) {
            (Some(a), Some(b)) => Some(b - a),
            _ => None,
        };
        let total_ms = self.t0.elapsed().as_secs_f64() * 1000.0;
        // Let the process settle briefly after the driven run before sampling
        // the resident/commit footprint. Peak working set remains the startup
        // high-water mark.
        std::thread::sleep(std::time::Duration::from_millis(500));
        let (peak_mb, settled_mb, commit_mb) = process_memory_mb();
        let first_frame = self
            .first_frame_ms
            .unwrap_or_else(|| self.t0.elapsed().as_secs_f64() * 1000.0);
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "bench_backend={backend}");
        let _ = writeln!(out, "first_frame_ms={first_frame:.2}");
        let _ = writeln!(out, "scroll_frames={}", self.scroll_frames);
        let _ = writeln!(out, "frame_p50_ms={p50:.2}");
        let _ = writeln!(out, "frame_p95_ms={p95:.2}");
        let _ = writeln!(out, "dropped_frames={dropped}");
        let _ = writeln!(out, "scroll_verified={}", u8::from(self.scroll_moved));
        if let Some(cpu) = cpu_ms {
            let _ = writeln!(out, "cpu_ms={cpu:.2}");
            let _ = writeln!(
                out,
                "cpu_ms_per_frame={:.3}",
                cpu / (self.scroll_frames.max(1) as f64)
            );
        }
        if let Some(peak) = peak_mb {
            let _ = writeln!(out, "peak_working_set_mib={peak:.1}");
        }
        if let Some(settled) = settled_mb {
            let _ = writeln!(out, "settled_working_set_mib={settled:.1}");
        }
        if let Some(commit) = commit_mb {
            let _ = writeln!(out, "commit_mib={commit:.1}");
        }
        let _ = writeln!(out, "total_ms={:.2}", total_ms);
        let _ = writeln!(out, "bench_ready=1");
        let _ = out.flush();
        std::process::exit(if self.scroll_moved { 0 } else { 3 });
    }
}

pub fn percentile(samples: &[f64], q: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let rank = ((sorted.len() as f64 * q).ceil() as usize).saturating_sub(1);
    sorted[rank.min(sorted.len() - 1)]
}

#[cfg(windows)]
fn process_cpu_ms() -> Option<f64> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    unsafe {
        let mut creation: FILETIME = std::mem::zeroed();
        let mut exit: FILETIME = std::mem::zeroed();
        let mut kernel: FILETIME = std::mem::zeroed();
        let mut user: FILETIME = std::mem::zeroed();
        if GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        ) == 0
        {
            return None;
        }
        let to_u64 = |ft: FILETIME| ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64;
        Some((to_u64(kernel) + to_u64(user)) as f64 / 10_000.0)
    }
}

#[cfg(windows)]
fn process_memory_mb() -> (Option<f64>, Option<f64>, Option<f64>) {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        let mut counters: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        let ok = GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        );
        if ok == 0 {
            return (None, None, None);
        }
        const MB: f64 = 1024.0 * 1024.0;
        (
            Some(counters.PeakWorkingSetSize as f64 / MB),
            Some(counters.WorkingSetSize as f64 / MB),
            Some(counters.PagefileUsage as f64 / MB),
        )
    }
}

#[cfg(unix)]
fn process_cpu_ms() -> Option<f64> {
    unsafe {
        let mut ts: libc::timespec = std::mem::zeroed();
        if libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts) != 0 {
            return None;
        }
        Some(ts.tv_sec as f64 * 1000.0 + ts.tv_nsec as f64 / 1_000_000.0)
    }
}

#[cfg(unix)]
fn process_memory_mb() -> (Option<f64>, Option<f64>, Option<f64>) {
    use std::fs;
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let mut peak = None;
    let mut rss = None;
    for line in status.lines() {
        if let Some(v) = line.strip_prefix("VmHWM:") {
            peak = v
                .trim()
                .trim_end_matches(" kB")
                .parse::<f64>()
                .ok()
                .map(|kb| kb / 1024.0);
        } else if let Some(v) = line.strip_prefix("VmRSS:") {
            rss = v
                .trim()
                .trim_end_matches(" kB")
                .parse::<f64>()
                .ok()
                .map(|kb| kb / 1024.0);
        }
    }
    (peak, rss, None)
}

#[cfg(not(any(windows, unix)))]
fn process_cpu_ms() -> Option<f64> {
    None
}

#[cfg(not(any(windows, unix)))]
fn process_memory_mb() -> (Option<f64>, Option<f64>, Option<f64>) {
    (None, None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_uses_nearest_rank() {
        let values: Vec<f64> = (1..=100).map(f64::from).collect();
        assert_eq!(percentile(&values, 0.50), 50.0);
        assert_eq!(percentile(&values, 0.95), 95.0);
        assert_eq!(percentile(&[], 0.95), 0.0);
    }

    #[test]
    fn line_text_is_stable_and_nonempty() {
        assert_eq!(line_text(3), line_text(1027));
        assert!(line_text(0).contains("ERROR"));
        assert!(line_text(0).len() > 80);
    }
}
