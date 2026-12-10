//! `measure`: spawn whim N times, report startup median/max, settled idle footprint and idle CPU.
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sysinfo::{Pid, ProcessesToUpdate, System};

const MIB: f64 = 1_048_576.0;
/// Idle sampling starts this many seconds after launch (startup transient is gone by then).
const SETTLE_START_SECS: u64 = 20;
/// Spacing of the settled-window samples. Several samples fit in a short window, so one
/// slow sample cannot empty it.
const SAMPLE_INTERVAL_MS: u64 = 250;

/// Why a run's settled window cannot be trusted; `None` means it is valid.
/// An empty window or an early child exit must never read as a passing gate.
pub fn window_problem(win_fp: &[f64], child_exited: bool) -> Option<&'static str> {
    if child_exited {
        Some("whim exited during the idle window")
    } else if win_fp.is_empty() {
        Some("no samples were taken in the settled idle window")
    } else {
        None
    }
}

/// Minimum of the settled-window samples (the gate metric); 0 when empty.
pub fn window_min(v: &[f64]) -> f64 {
    v.iter().cloned().reduce(f64::min).unwrap_or(0.0)
}

/// Sample times, in milliseconds after launch, for the settled window `[start_ms, end_ms]`.
/// The times sit on an absolute clock and the first one is the window start. A slow sample
/// or a late wake-up therefore cannot skip the window: the first sample stays in it.
pub fn window_schedule(start_ms: u64, end_ms: u64, interval_ms: u64) -> Vec<u64> {
    let interval_ms = interval_ms.max(1);
    let mut v = Vec::new();
    let mut at = start_ms;
    while at <= end_ms {
        v.push(at);
        at = at.saturating_add(interval_ms);
    }
    v
}

#[derive(Default, Clone, Debug)]
pub struct Budgets {
    pub max_startup_ms: Option<f64>,
    pub max_rss_mb: Option<f64>,
    pub max_idle_cpu: Option<f64>,
    pub max_first_page_ms: Option<f64>,
    pub max_goto_ms: Option<f64>,
    pub min_search_mps: Option<f64>,
    pub max_scroll_p95_ms: Option<f64>,
}

#[derive(Default, Clone, Debug)]
pub struct Results {
    pub startup_median_ms: f64,
    pub idle_footprint_mb: f64,
    pub idle_cpu_pct: f64,
    pub first_page_ms: Option<f64>,
    pub goto_ms: Option<f64>,
    pub search_mps: Option<f64>,
    pub scroll_p95_ms: Option<f64>,
}

pub fn median(v: &mut [f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

pub fn parse_bench_line(line: &str) -> Option<(&str, &str)> {
    line.trim().split_once('=')
}

/// Microsecond stamps to milliseconds.
pub fn startup_total_ms(first_frame_unix_us: u128, spawn_unix_us: u128) -> f64 {
    first_frame_unix_us.saturating_sub(spawn_unix_us) as f64 / 1000.0
}

pub fn evaluate(r: &Results, b: &Budgets) -> Vec<String> {
    let mut v = Vec::new();
    if let Some(m) = b.max_startup_ms
        && r.startup_median_ms > m
    {
        v.push(format!(
            "median startup {:.1} ms > max {m} ms",
            r.startup_median_ms
        ));
    }
    if let Some(m) = b.max_rss_mb
        && r.idle_footprint_mb > m
    {
        v.push(format!(
            "idle footprint ({FOOTPRINT_METRIC}) {:.1} MB > max {m} MB",
            r.idle_footprint_mb
        ));
    }
    if let Some(m) = b.max_idle_cpu
        && r.idle_cpu_pct > m
    {
        v.push(format!("idle CPU {:.2} % > max {m} %", r.idle_cpu_pct));
    }
    if let Some(m) = b.max_first_page_ms {
        match r.first_page_ms {
            Some(ms) if ms > m => v.push(format!("first text paint {ms:.1} ms > max {m} ms")),
            None => {
                v.push("first text paint budget requested but no measurement was emitted".into())
            }
            _ => {}
        }
    }
    if let Some(m) = b.max_goto_ms {
        match r.goto_ms {
            Some(ms) if ms > m => v.push(format!("go-to resolve {ms:.1} ms > max {m} ms")),
            None => v.push("go-to budget requested but no measurement was emitted".into()),
            _ => {}
        }
    }
    if let Some(m) = b.min_search_mps {
        match r.search_mps {
            Some(mps) if mps < m => {
                v.push(format!("search {mps:.1} matches/s < min {m} matches/s"))
            }
            None => v.push("search budget requested but no measurement was emitted".into()),
            _ => {}
        }
    }
    if let Some(m) = b.max_scroll_p95_ms {
        match r.scroll_p95_ms {
            Some(ms) if ms > m => v.push(format!("scroll frame p95 {ms:.1} ms > max {m} ms")),
            None => v.push("scroll budget requested but no measurement was emitted".into()),
            _ => {}
        }
    }
    v
}

struct Opts {
    bin: Option<PathBuf>,
    file: Option<PathBuf>,
    runs: u32,
    idle_secs: u64,
    timeout_secs: u64,
    budgets: Budgets,
    label: String,
    extra: Vec<String>,
    workload: Option<String>,
    goto_line: Option<u64>,
    query: Option<String>,
    scroll_frames: Option<u32>,
}

const HELP: &str = "cargo xtask measure [--bin PATH] [--file PATH] [--runs N=10] [--idle-secs S=10] [--timeout-secs T=60]
    [--workload open|goto|search|scroll] [--goto-line N] [--query TEXT] [--scroll-frames N]
    [--max-startup-ms F] [--max-rss-mb F] [--max-idle-cpu F]
    [--max-first-page-ms F] [--max-goto-ms F] [--min-search-mps F] [--max-scroll-p95-ms F]
    [--label S=local] [--extra-arg ARG]...
  Exit codes: 0 pass, 1 budget exceeded, 2 launch failure / usage error.";

fn parse(args: &mut lexopt::Parser) -> Result<Option<Opts>, lexopt::Error> {
    use lexopt::prelude::*;
    let mut o = Opts {
        bin: None,
        file: None,
        runs: 10,
        idle_secs: 10,
        timeout_secs: 60,
        budgets: Budgets::default(),
        label: "local".into(),
        extra: Vec::new(),
        workload: None,
        goto_line: None,
        query: None,
        scroll_frames: None,
    };
    while let Some(a) = args.next()? {
        match a {
            Long("bin") => o.bin = Some(args.value()?.into()),
            Long("file") => o.file = Some(args.value()?.into()),
            Long("runs") => o.runs = args.value()?.parse()?,
            Long("idle-secs") => o.idle_secs = args.value()?.parse()?,
            Long("timeout-secs") => o.timeout_secs = args.value()?.parse()?,
            Long("max-startup-ms") => o.budgets.max_startup_ms = Some(args.value()?.parse()?),
            Long("max-rss-mb") => o.budgets.max_rss_mb = Some(args.value()?.parse()?),
            Long("max-idle-cpu") => o.budgets.max_idle_cpu = Some(args.value()?.parse()?),
            Long("max-first-page-ms") => o.budgets.max_first_page_ms = Some(args.value()?.parse()?),
            Long("max-goto-ms") => o.budgets.max_goto_ms = Some(args.value()?.parse()?),
            Long("min-search-mps") => o.budgets.min_search_mps = Some(args.value()?.parse()?),
            Long("max-scroll-p95-ms") => o.budgets.max_scroll_p95_ms = Some(args.value()?.parse()?),
            Long("workload") => {
                let value = args.value()?.string()?;
                if !matches!(value.as_str(), "open" | "goto" | "search" | "scroll") {
                    return Err("--workload must be one of open, goto, search, scroll".into());
                }
                o.workload = Some(value);
            }
            Long("goto-line") => o.goto_line = Some(args.value()?.parse()?),
            Long("query") => o.query = Some(args.value()?.string()?),
            Long("scroll-frames") => o.scroll_frames = Some(args.value()?.parse()?),
            Long("label") => o.label = args.value()?.string()?,
            Long("extra-arg") => o.extra.push(args.value()?.string()?),
            Long("help") | Short('h') => return Ok(None),
            other => return Err(other.unexpected()),
        }
    }
    if !crate::valid_label(&o.label) {
        return Err("--label must match [A-Za-z0-9._-]+".into());
    }
    if o.runs == 0 {
        return Err("--runs must be at least 1".into());
    }
    if o.workload.is_some() {
        if o.file.is_none() {
            return Err("--workload requires --file (a dense log or fixture)".into());
        }
        if o.goto_line == Some(0) {
            return Err("--goto-line must be at least 1".into());
        }
        if o.scroll_frames == Some(0) {
            return Err("--scroll-frames must be at least 1".into());
        }
    } else if o.goto_line.is_some() || o.query.is_some() || o.scroll_frames.is_some() {
        return Err("--goto-line/--query/--scroll-frames require --workload".into());
    }
    Ok(Some(o))
}

fn now_us() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros())
        .unwrap_or(0)
}

#[derive(Default)]
struct Sample {
    total_ms: f64,
    inapp_ms: Option<f64>,
    backend: Option<String>,
    open_ms: Option<f64>,
    first_page_ms: Option<f64>,
    goto_ms: Option<f64>,
    search_first_ms: Option<f64>,
    search_mps: Option<f64>,
    scroll_p95_ms: Option<f64>,
}

/// Builds the app-side benchmark flags from the harness selection. Keeping this
/// pure makes the empty-argument path and workload forwarding testable.
fn bench_app_args(o: &Opts) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(workload) = &o.workload {
        args.push("--bench-workload".to_owned());
        args.push(workload.clone());
        if let Some(line) = o.goto_line {
            args.push("--bench-goto-line".to_owned());
            args.push(line.to_string());
        }
        if let Some(query) = &o.query {
            args.push("--bench-query".to_owned());
            args.push(query.clone());
        }
        if let Some(frames) = o.scroll_frames {
            args.push("--bench-scroll-frames".to_owned());
            args.push(frames.to_string());
        }
    }
    args
}

/// Owns the child; kills and reaps it on every exit path (early return, `?`, panic).
struct ChildGuard(Child);

impl std::ops::Deref for ChildGuard {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.0
    }
}

impl std::ops::DerefMut for ChildGuard {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Spawn one run; Err(msg) on launch failure. The child is returned still alive, guarded.
fn launch(o: &Opts, bin: &PathBuf, file: &PathBuf) -> Result<(ChildGuard, Sample), String> {
    // Keep the child alive past the settled window, not only past the launch timeout.
    let exit_after = (SETTLE_START_SECS + o.idle_secs + o.timeout_secs + 5).to_string();
    let spawn_us = now_us();
    let mut child = ChildGuard(
        Command::new(bin)
            .arg(file)
            .args(["--bench", "--bench-exit-after", &exit_after])
            .args(bench_app_args(o))
            .args(&o.extra)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("could not spawn {}: {e}", bin.display()))?,
    );
    let (tx, rx) = mpsc::channel::<String>();
    let stdout = child.stdout.take().expect("piped stdout");
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut stderr = child.stderr.take().expect("piped stderr");
    let err_buf = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let err_buf2 = err_buf.clone();
    std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        if let Ok(mut g) = err_buf2.lock() {
            *g = s;
        }
    });

    let deadline = Instant::now() + Duration::from_secs(o.timeout_secs);
    let require_ready = o.workload.is_some();
    let mut saw_first_frame = false;
    let mut s = Sample::default();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(line) => {
                if let Some((k, v)) = parse_bench_line(&line) {
                    match k {
                        "backend" => s.backend = Some(v.to_string()),
                        "startup_ms" => s.inapp_ms = v.parse().ok(),
                        "open_ms" => s.open_ms = v.parse().ok(),
                        "first_text_paint_ms" => s.first_page_ms = v.parse().ok(),
                        "goto_resolve_ms" => s.goto_ms = v.parse().ok(),
                        "search_first_match_ms" => s.search_first_ms = v.parse().ok(),
                        "search_matches_per_sec" => s.search_mps = v.parse().ok(),
                        "scroll_p95_ms" => s.scroll_p95_ms = v.parse().ok(),
                        // Contract line: `first_frame_unix_us=<u128>`
                        "first_frame_unix_us" => {
                            let ff: u128 = v
                                .parse()
                                .map_err(|_| format!("bad first_frame_unix_us: {v}"))?;
                            s.total_ms = startup_total_ms(ff, spawn_us);
                            saw_first_frame = true;
                            if !require_ready {
                                return Ok((child, s));
                            }
                        }
                        "bench_ready" => {
                            if !saw_first_frame {
                                return Err("bench_ready arrived before the first frame".into());
                            }
                            return Ok((child, s));
                        }
                        _ => {}
                    }
                }
            }
            Err(e) => {
                // Kill first so the stderr reader sees EOF; the guard reaps on return.
                let _ = child.kill();
                let _ = child.wait();
                std::thread::sleep(Duration::from_millis(100));
                let stderr_txt = err_buf.lock().map(|g| g.clone()).unwrap_or_default();
                let why = match e {
                    RecvTimeoutError::Timeout => "timed out",
                    RecvTimeoutError::Disconnected => "child exited early",
                };
                let missing = if require_ready {
                    " (did not emit bench_ready; check --workload and the fixture)"
                } else {
                    ""
                };
                return Err(format!("{why}{missing}\n{stderr_txt}"));
            }
        }
    }
}

/// One memory/CPU observation of the child.
struct Snap {
    /// Raw resident set (report only): RSS on macOS/Linux, working set on Windows.
    rss: f64,
    /// Gated, OS-specific footprint (see `FOOTPRINT_METRIC`).
    footprint: f64,
    /// Private bytes where cheaply available (Linux Private_Clean+Private_Dirty, Windows PrivateUsage).
    private: Option<f64>,
    virt: f64,
    cpu_ms: u64,
}

/// Which OS counter `idle_footprint_mb` is. macOS: `phys_footprint` is what Activity Monitor
/// shows and excludes shared framework pages that RSS counts. Linux: PSS divides shared pages
/// among sharers. Windows: working set (private bytes reported alongside).
pub const FOOTPRINT_METRIC: &str = if cfg!(target_os = "macos") {
    "phys_footprint"
} else if cfg!(target_os = "linux") {
    "pss"
} else {
    "working_set"
};

/// Parse `Pss:`, `Private_Clean:`, `Private_Dirty:` (kB) from smaps_rollup text.
/// Returns (pss_bytes, private_bytes).
pub fn parse_smaps_rollup(text: &str) -> Option<(u64, u64)> {
    let (mut pss, mut pc, mut pd) = (None, 0u64, 0u64);
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let kb = || {
            v.split_whitespace()
                .next()
                .and_then(|n| n.parse::<u64>().ok())
        };
        match k {
            "Pss" => pss = kb(),
            "Private_Clean" => pc = kb().unwrap_or(0),
            "Private_Dirty" => pd = kb().unwrap_or(0),
            _ => {}
        }
    }
    pss.map(|p| (p * 1024, (pc + pd) * 1024))
}

#[cfg(target_os = "linux")]
fn os_footprint(pid: u32) -> Option<(f64, Option<f64>)> {
    let t = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok()?;
    let (pss, private) = parse_smaps_rollup(&t)?;
    Some((pss as f64 / MIB, Some(private as f64 / MIB)))
}

#[cfg(target_os = "macos")]
fn os_footprint(pid: u32) -> Option<(f64, Option<f64>)> {
    // SAFETY: rusage_info_v4 is plain-old-data; proc_pid_rusage fills it for RUSAGE_INFO_V4.
    // The libc prototype takes `*mut rusage_info_t` (pointer to a `*mut c_void`), the
    // documented usage is to pass the address of the struct cast to that type.
    unsafe {
        let mut info: libc::rusage_info_v4 = std::mem::zeroed();
        let rc = libc::proc_pid_rusage(
            pid as libc::c_int,
            libc::RUSAGE_INFO_V4,
            &mut info as *mut libc::rusage_info_v4 as *mut libc::rusage_info_t,
        );
        if rc != 0 {
            return None;
        }
        Some((info.ri_phys_footprint as f64 / MIB, None))
    }
}

#[cfg(windows)]
fn os_footprint(pid: u32) -> Option<(f64, Option<f64>)> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    // SAFETY: handle is checked for null and closed; the counters struct is POD with cb set.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut c: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let ok = GetProcessMemoryInfo(h, &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb);
        CloseHandle(h);
        if ok == 0 {
            return None;
        }
        // Gated value stays the working set; private bytes are extra.
        Some((
            c.WorkingSetSize as f64 / MIB,
            Some(c.PrivateUsage as f64 / MIB),
        ))
    }
}

fn snapshot(sys: &mut System, pid: Pid) -> Option<Snap> {
    sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    let p = sys.process(pid)?;
    let rss = p.memory() as f64 / MIB;
    let (footprint, private) = os_footprint(pid.as_u32()).unwrap_or((rss, None));
    Some(Snap {
        rss,
        footprint,
        private,
        virt: p.virtual_memory() as f64 / MIB,
        cpu_ms: p.accumulated_cpu_time(),
    })
}

pub fn run(mut args: lexopt::Parser) -> ExitCode {
    let o = match parse(&mut args) {
        Ok(Some(o)) => o,
        Ok(None) => {
            println!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("error: {e}\n{HELP}");
            return ExitCode::from(2);
        }
    };
    let bin = o.bin.clone().unwrap_or_else(crate::default_bin);

    // Removes the temp sparse file on every exit path (return or panic).
    let mut _temp_guard: Option<TempFile> = None;
    let file = match &o.file {
        Some(f) => f.clone(),
        None => {
            // Per-process name; create_new inside `sparse::create` refuses pre-existing paths.
            let p = std::env::temp_dir().join(format!(
                "whim-measure-{}-20g.sparse.bin",
                std::process::id()
            ));
            // A stale file from a recycled pid is ours to replace; remove_file does not
            // follow symlinks, and create_new then refuses anything that reappears.
            let _ = std::fs::remove_file(&p);
            let guard = TempFile(p.clone());
            if let Err(e) = crate::sparse::create(&p, 20u64 << 30, false) {
                eprintln!("error: could not create sparse file: {e}");
                return ExitCode::from(2);
            }
            _temp_guard = Some(guard);
            p
        }
    };
    let file_len = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);

    run_inner(&o, &bin, &file, file_len)
}

/// Deletes the file on drop.
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn run_inner(o: &Opts, bin: &PathBuf, file: &PathBuf, file_len: u64) -> ExitCode {
    let mut totals = Vec::new();
    let mut inapp = Vec::new();
    let mut open_ms = Vec::new();
    let mut first_page_ms = Vec::new();
    let mut goto_ms = Vec::new();
    let mut search_first_ms = Vec::new();
    let mut search_mps = Vec::new();
    let mut scroll_p95_ms = Vec::new();
    let mut backend = String::from("unknown");
    let (mut idle_rss, mut idle_virt, mut idle_cpu) = (0.0f64, 0.0f64, 0.0f64);
    let (mut idle_fp, mut idle_fp_peak) = (0.0f64, 0.0f64);
    let mut idle_private: Option<f64> = None;
    let mut idle_rss_peak = 0.0f64;

    for i in 0..o.runs {
        let (mut child, s) = match launch(o, bin, file) {
            Ok(v) => v,
            Err(msg) => {
                eprintln!("{msg}");
                eprintln!("error: whim did not present a first frame (launch/GL failure)");
                return ExitCode::from(2);
            }
        };
        totals.push(s.total_ms);
        if let Some(m) = s.inapp_ms {
            inapp.push(m);
        }
        if let Some(m) = s.open_ms {
            open_ms.push(m);
        }
        if let Some(m) = s.first_page_ms {
            first_page_ms.push(m);
        }
        if let Some(m) = s.goto_ms {
            goto_ms.push(m);
        }
        if let Some(m) = s.search_first_ms {
            search_first_ms.push(m);
        }
        if let Some(m) = s.search_mps {
            search_mps.push(m);
        }
        if let Some(m) = s.scroll_p95_ms {
            scroll_p95_ms.push(m);
        }
        if let Some(b) = s.backend {
            backend = b;
        }
        if i + 1 == o.runs {
            let pid = Pid::from_u32(child.id());
            let Ok(mut sys) = System::new() else {
                eprintln!("error: sysinfo could not initialise");
                return ExitCode::from(2);
            };
            // Settled window: wait until +SETTLE_START_SECS after launch, then sample on
            // an absolute clock (see `window_schedule`). The gate metric is the MIN
            // footprint of the window; the max over all samples (incl. startup) is
            // reported only.
            let launched = Instant::now() - Duration::from_secs_f64(s.total_ms / 1000.0);
            let mut all_rss: Vec<f64> = Vec::new();
            let mut all_fp: Vec<f64> = Vec::new();
            let mut win_rss: Vec<f64> = Vec::new();
            let mut win_fp: Vec<f64> = Vec::new();
            let mut win_priv: Vec<f64> = Vec::new();
            let mut virt: Vec<f64> = Vec::new();
            let mut cpu_first: Option<u64> = None;
            let mut cpu_last: Option<(u64, Instant)> = None;
            let mut cpu_t0 = Instant::now();
            let mut child_exited = false;
            let start_ms = SETTLE_START_SECS * 1000;
            let end_ms = start_ms + o.idle_secs.max(1) * 1000;
            // One early sample so the reported peak includes the startup transient.
            std::thread::sleep(Duration::from_secs(2));
            if let Some(m) = snapshot(&mut sys, pid) {
                all_rss.push(m.rss);
                all_fp.push(m.footprint);
            }
            for at_ms in window_schedule(start_ms, end_ms, SAMPLE_INTERVAL_MS) {
                let at = Duration::from_millis(at_ms);
                let el = launched.elapsed();
                if el < at {
                    std::thread::sleep(at - el);
                }
                if matches!(child.try_wait(), Ok(Some(_))) {
                    child_exited = true;
                    break;
                }
                match snapshot(&mut sys, pid) {
                    Some(m) => {
                        all_rss.push(m.rss);
                        all_fp.push(m.footprint);
                        win_rss.push(m.rss);
                        win_fp.push(m.footprint);
                        if let Some(p) = m.private {
                            win_priv.push(p);
                        }
                        virt.push(m.virt);
                        if cpu_first.is_none() {
                            cpu_first = Some(m.cpu_ms);
                            cpu_t0 = Instant::now();
                        }
                        cpu_last = Some((m.cpu_ms, Instant::now()));
                    }
                    None => {
                        child_exited = matches!(child.try_wait(), Ok(Some(_)));
                        eprintln!("warning: could not sample process");
                        break;
                    }
                }
            }
            if matches!(child.try_wait(), Ok(Some(_))) {
                child_exited = true;
            }
            if let Some(why) = window_problem(&win_fp, child_exited) {
                eprintln!("error: {why}; refusing to report a passing result");
                return ExitCode::from(2);
            }
            idle_rss = window_min(&win_rss);
            idle_fp = window_min(&win_fp);
            idle_private = (!win_priv.is_empty()).then(|| window_min(&win_priv));
            idle_rss_peak = all_rss.iter().cloned().fold(0.0, f64::max);
            idle_fp_peak = all_fp.iter().cloned().fold(0.0, f64::max);
            idle_virt = virt.iter().cloned().fold(0.0, f64::max);
            if let (Some(f), Some((l, t))) = (cpu_first, cpu_last) {
                let secs = t.duration_since(cpu_t0).as_secs_f64().max(1.0);
                idle_cpu = l.saturating_sub(f) as f64 / (secs * 1000.0) * 100.0;
            }
        }
        drop(child);
    }

    let first_run = totals[0];
    let mut sorted = totals.clone();
    let startup_median = median(&mut sorted);
    let startup_max = totals.iter().cloned().fold(0.0, f64::max);
    let inapp_median = median(&mut inapp.clone());

    let metric_median = |v: &[f64]| {
        let mut v = v.to_vec();
        (!v.is_empty()).then(|| median(&mut v))
    };
    let results = Results {
        startup_median_ms: startup_median,
        idle_footprint_mb: idle_fp,
        idle_cpu_pct: idle_cpu,
        first_page_ms: metric_median(&first_page_ms),
        goto_ms: metric_median(&goto_ms),
        search_mps: metric_median(&search_mps),
        scroll_p95_ms: metric_median(&scroll_p95_ms),
    };
    let mut violations = evaluate(&results, &o.budgets);
    match o.workload.as_deref() {
        Some("open") if results.first_page_ms.is_none() => {
            violations.push("open workload emitted no first_text_paint_ms".into())
        }
        Some("goto") if results.goto_ms.is_none() => {
            violations.push("goto workload emitted no goto_resolve_ms".into())
        }
        Some("search") if results.search_mps.is_none() => {
            violations.push("search workload emitted no search_matches_per_sec".into())
        }
        Some("scroll") if results.scroll_p95_ms.is_none() => {
            violations.push("scroll workload emitted no scroll_p95_ms".into())
        }
        _ => {}
    }
    let pass = violations.is_empty();

    println!("backend={backend}");
    println!("runs={}", o.runs);
    println!("first_run_ms={first_run:.1}");
    println!("startup_median_ms={startup_median:.1}");
    println!("startup_max_ms={startup_max:.1}");
    println!("inapp_startup_median_ms={inapp_median:.1}");
    println!("idle_footprint_metric={FOOTPRINT_METRIC}");
    println!("idle_footprint_mb={idle_fp:.1}");
    println!("idle_footprint_peak_mb={idle_fp_peak:.1}");
    if let Some(p) = idle_private {
        println!("idle_private_mb={p:.1}");
    }
    println!("idle_rss_mb={idle_rss:.1}");
    println!("idle_rss_peak_mb={idle_rss_peak:.1}");
    println!("idle_virtual_mb={idle_virt:.1}");
    println!("idle_cpu_pct={idle_cpu:.2}");
    if let Some(workload) = &o.workload {
        println!("bench_workload={workload}");
    }
    if let Some(v) = results.first_page_ms {
        println!("first_text_paint_median_ms={v:.2}");
    }
    if let Some(v) = results.goto_ms {
        println!("goto_resolve_median_ms={v:.2}");
    }
    if let Some(v) = metric_median(&open_ms) {
        println!("open_median_ms={v:.2}");
    }
    if let Some(v) = metric_median(&search_first_ms) {
        println!("search_first_match_median_ms={v:.2}");
    }
    if let Some(v) = results.search_mps {
        println!("search_matches_per_sec_median={v:.2}");
    }
    if let Some(v) = metric_median(&scroll_p95_ms) {
        println!("scroll_p95_median_ms={v:.2}");
    }

    let j = serde_json::json!({
        "label": o.label, "os": std::env::consts::OS, "arch": std::env::consts::ARCH,
        "backend": backend, "runs": o.runs, "file": file.display().to_string(), "file_len": file_len,
        "startup_total_ms": totals, "startup_median_ms": startup_median, "startup_max_ms": startup_max,
        "first_run_ms": first_run, "inapp_startup_median_ms": inapp_median,
        "idle_secs": o.idle_secs, "idle_footprint_mb": idle_fp, "idle_footprint_metric": FOOTPRINT_METRIC,
        "idle_footprint_peak_mb": idle_fp_peak, "idle_private_mb": idle_private, "idle_rss_mb": idle_rss, "idle_rss_peak_mb": idle_rss_peak, "idle_virtual_mb": idle_virt,
        "idle_cpu_pct": idle_cpu,
        "workload": o.workload, "open_median_ms": metric_median(&open_ms),
        "first_text_paint_median_ms": results.first_page_ms,
        "goto_resolve_median_ms": results.goto_ms,
        "search_first_match_median_ms": metric_median(&search_first_ms),
        "search_matches_per_sec_median": results.search_mps,
        "scroll_p95_median_ms": metric_median(&scroll_p95_ms),
        "budgets": {
            "max_startup_ms": o.budgets.max_startup_ms,
            "max_rss_mb": o.budgets.max_rss_mb,
            "max_idle_cpu": o.budgets.max_idle_cpu,
            "max_first_page_ms": o.budgets.max_first_page_ms,
            "max_goto_ms": o.budgets.max_goto_ms,
            "min_search_mps": o.budgets.min_search_mps,
            "max_scroll_p95_ms": o.budgets.max_scroll_p95_ms,
        },
        "violations": violations, "pass": pass,
    });
    let path = crate::measure_dir().join(format!("measure-{}.json", o.label));
    if let Err(e) = std::fs::write(&path, serde_json::to_string_pretty(&j).unwrap()) {
        eprintln!("warning: could not write {}: {e}", path.display());
    }
    for v in &violations {
        println!("BUDGET FAIL: {v}");
    }
    if pass {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_odd_even() {
        assert_eq!(median(&mut [5.0, 1.0, 3.0]), 3.0);
        assert_eq!(median(&mut [4.0, 1.0, 3.0, 2.0]), 2.5);
    }

    #[test]
    fn bench_line_parsing() {
        assert_eq!(
            parse_bench_line("startup_ms=142"),
            Some(("startup_ms", "142"))
        );
        assert_eq!(parse_bench_line("garbage"), None);
    }

    #[test]
    fn budgets_evaluate() {
        let b = Budgets {
            max_startup_ms: Some(300.0),
            max_rss_mb: Some(70.0),
            max_idle_cpu: Some(1.0),
            ..Budgets::default()
        };
        let ok = Results {
            startup_median_ms: 250.0,
            idle_footprint_mb: 50.0,
            idle_cpu_pct: 0.5,
            ..Results::default()
        };
        assert!(evaluate(&ok, &b).is_empty());
        assert_eq!(
            evaluate(
                &Results {
                    startup_median_ms: 350.0,
                    ..ok.clone()
                },
                &b
            )
            .len(),
            1
        );
        assert_eq!(
            evaluate(
                &Results {
                    idle_footprint_mb: 80.0,
                    ..ok.clone()
                },
                &b
            )
            .len(),
            1
        );
        assert_eq!(
            evaluate(
                &Results {
                    idle_cpu_pct: 1.5,
                    ..ok.clone()
                },
                &b
            )
            .len(),
            1
        );
        let huge = Results {
            startup_median_ms: 1e9,
            idle_footprint_mb: 1e9,
            idle_cpu_pct: 1e9,
            ..Results::default()
        };
        assert!(evaluate(&huge, &Budgets::default()).is_empty());
    }

    #[test]
    fn workload_budgets_fail_on_exceeded_or_missing_measurements() {
        let b = Budgets {
            max_first_page_ms: Some(100.0),
            max_goto_ms: Some(50.0),
            min_search_mps: Some(1000.0),
            max_scroll_p95_ms: Some(30.0),
            ..Budgets::default()
        };
        let pass = Results {
            first_page_ms: Some(90.0),
            goto_ms: Some(40.0),
            search_mps: Some(1200.0),
            scroll_p95_ms: Some(20.0),
            ..Results::default()
        };
        assert!(evaluate(&pass, &b).is_empty());
        let over = Results {
            first_page_ms: Some(101.0),
            goto_ms: Some(51.0),
            search_mps: Some(999.0),
            scroll_p95_ms: Some(31.0),
            ..Results::default()
        };
        assert_eq!(evaluate(&over, &b).len(), 4);
        let missing = Results::default();
        assert_eq!(evaluate(&missing, &b).len(), 4);
    }

    #[test]
    fn bench_args_forward_only_selected_workload() {
        let mut o = Opts {
            workload: Some("goto".into()),
            goto_line: Some(42),
            ..Opts {
                bin: None,
                file: Some(PathBuf::from("log.txt")),
                runs: 1,
                idle_secs: 1,
                timeout_secs: 5,
                budgets: Budgets::default(),
                label: "test".into(),
                extra: Vec::new(),
                workload: None,
                goto_line: None,
                query: None,
                scroll_frames: None,
            }
        };
        assert_eq!(
            bench_app_args(&o),
            vec!["--bench-workload", "goto", "--bench-goto-line", "42"]
        );
        o.workload = None;
        assert!(bench_app_args(&o).is_empty());
    }

    #[test]
    fn window_min_is_minimum() {
        assert_eq!(window_min(&[60.0, 58.0, 59.5]), 58.0);
        assert_eq!(window_min(&[]), 0.0);
    }

    #[test]
    fn window_schedule_never_skips_a_short_window() {
        assert_eq!(
            window_schedule(20_000, 21_000, SAMPLE_INTERVAL_MS),
            vec![20_000, 20_250, 20_500, 20_750, 21_000]
        );
        // An interval longer than the window still yields the window start.
        assert_eq!(window_schedule(20_000, 21_000, 5_000), vec![20_000]);
        // A zero interval must not loop forever.
        assert_eq!(window_schedule(20_000, 21_000, 0).len(), 1_001);
    }

    #[test]
    fn empty_window_or_early_exit_is_invalid() {
        assert!(window_problem(&[], false).is_some());
        assert!(window_problem(&[50.0], true).is_some());
        assert!(window_problem(&[50.0], false).is_none());
    }

    #[test]
    fn smaps_rollup_parse() {
        let t = "55d0-7ffd [rollup]\nRss:   100 kB\nPss:   60 kB\nPss_Anon: 5 kB\nPrivate_Clean: 10 kB\nPrivate_Dirty: 30 kB\n";
        assert_eq!(parse_smaps_rollup(t), Some((60 * 1024, 40 * 1024)));
        assert_eq!(parse_smaps_rollup("Rss: 1 kB\n"), None);
    }

    #[test]
    fn startup_from_stamps() {
        assert_eq!(
            startup_total_ms(1_700_000_250_000, 1_700_000_000_000),
            250.0
        );
    }
}
