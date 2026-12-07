//! Runs each benchmark binary several times, parses the child's `key=value`
//! record, and prints medians plus the stripped executable size.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[derive(Default, Clone)]
struct Sample {
    metrics: BTreeMap<String, f64>,
    backend: String,
    renderer: String,
}

fn exe(name: &str) -> PathBuf {
    let mut path = std::env::current_exe().expect("current exe");
    path.pop();
    path.push(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    path
}

fn parse(stdout: &str) -> Option<Sample> {
    let mut sample = Sample::default();
    let mut ready = false;
    for line in stdout.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key == "bench_ready" && value.trim() == "1" {
            ready = true;
        } else if key == "bench_backend" {
            sample.backend = value.trim().to_owned();
        } else if key == "bench_renderer" {
            sample.renderer = value.trim().to_owned();
        } else if let Ok(number) = value.trim().parse::<f64>() {
            sample.metrics.insert(key.to_owned(), number);
        }
    }
    ready.then_some(sample)
}

fn run_once(path: &PathBuf) -> Result<Sample, String> {
    let output = Command::new(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("spawn {}: {e}", path.display()))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        return Err(format!(
            "{} exited {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            path.display(),
            output.status.code()
        ));
    }
    let sample = parse(&stdout).ok_or_else(|| {
        format!(
            "{} emitted no bench_ready\nstdout:\n{stdout}\nstderr:\n{stderr}",
            path.display()
        )
    })?;
    if sample.metrics.get("scroll_verified").copied() != Some(1.0) {
        return Err(format!(
            "{} did not verify scroll movement\nstdout:\n{stdout}",
            path.display()
        ));
    }
    Ok(sample)
}

fn median(values: &[f64]) -> f64 {
    if values.is_empty() {
        return f64::NAN;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let mid = sorted.len() / 2;
    if sorted.len().is_multiple_of(2) {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    } else {
        sorted[mid]
    }
}

fn size_mb(path: &PathBuf) -> f64 {
    std::fs::metadata(path)
        .map(|m| m.len() as f64 / (1024.0 * 1024.0))
        .unwrap_or(f64::NAN)
}

fn main() {
    let mut runs = 7usize;
    let mut warmup = 1usize;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--runs" => {
                runs = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .filter(|v| *v > 0)
                    .expect("--runs needs a positive integer");
            }
            "--warmup" => {
                warmup = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .expect("--warmup needs an integer");
            }
            "-h" | "--help" => {
                println!("usage: compare [--runs N] [--warmup N]");
                return;
            }
            other => panic!("unknown argument: {other}"),
        }
    }

    let providers = [("egui", exe("egui_bench")), ("gpui-ce", exe("gpui_bench"))];
    let mut results: Vec<(String, Sample, usize, f64)> = Vec::new();

    for (label, path) in providers {
        if !path.exists() {
            println!(
                "missing {}; run `cargo build --release --bins` first",
                path.display()
            );
            std::process::exit(2);
        }
        for i in 0..warmup {
            println!("{label}: warmup {}/{}", i + 1, warmup);
            if let Err(e) = run_once(&path) {
                println!("{label}: {e}");
                std::process::exit(1);
            }
        }
        let mut samples = Vec::new();
        for i in 0..runs {
            println!("{label}: measured run {}/{}", i + 1, runs);
            match run_once(&path) {
                Ok(sample) => samples.push(sample),
                Err(e) => {
                    println!("{label}: {e}");
                    std::process::exit(1);
                }
            }
        }
        let backend = samples
            .first()
            .map(|s| s.backend.clone())
            .unwrap_or_default();
        let renderer = samples
            .first()
            .map(|s| s.renderer.clone())
            .unwrap_or_default();
        let mut merged = Sample {
            backend,
            renderer,
            ..Sample::default()
        };
        for key in [
            "first_frame_ms",
            "frame_p50_ms",
            "frame_p95_ms",
            "dropped_frames",
            "cpu_ms_per_frame",
            "peak_working_set_mib",
            "settled_working_set_mib",
            "commit_mib",
            "total_ms",
        ] {
            let values: Vec<f64> = samples
                .iter()
                .filter_map(|s| s.metrics.get(key).copied())
                .collect();
            if !values.is_empty() {
                merged.metrics.insert(key.to_owned(), median(&values));
                let min = values.iter().copied().fold(f64::INFINITY, f64::min);
                let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                merged.metrics.insert(format!("{key}_min"), min);
                merged.metrics.insert(format!("{key}_max"), max);
            }
        }
        results.push((label.to_owned(), merged, samples.len(), size_mb(&path)));
    }

    println!();
    println!(
        "{:<10} {:<20} {:>9} {:>9} {:>11} {:>10} {:>10} {:>10} {:>9}",
        "provider",
        "backend",
        "first_ms",
        "p95_ms",
        "cpu/frame",
        "peak_MiB",
        "settled_MiB",
        "commit_MiB",
        "exe_MiB"
    );
    for (label, sample, _n, size) in &results {
        let m = &sample.metrics;
        println!(
            "{:<10} {:<20} {:>9.2} {:>9.2} {:>11.3} {:>10.1} {:>10.1} {:>10.1} {:>9.1}",
            label,
            sample.backend,
            m.get("first_frame_ms").copied().unwrap_or(f64::NAN),
            m.get("frame_p95_ms").copied().unwrap_or(f64::NAN),
            m.get("cpu_ms_per_frame").copied().unwrap_or(f64::NAN),
            m.get("peak_working_set_mib").copied().unwrap_or(f64::NAN),
            m.get("settled_working_set_mib")
                .copied()
                .unwrap_or(f64::NAN),
            m.get("commit_mib").copied().unwrap_or(f64::NAN),
            size
        );
    }
    println!();
    for (label, sample, n, _) in &results {
        println!(
            "{label}: {n} measured runs; renderer={}; first={:.0}-{:.0}ms; p50={:.2}-{:.2}ms; p95={:.2}-{:.2}ms; cpu/frame={:.2}-{:.2}ms; settled={:.1}-{:.1}MiB; dropped={}",
            sample.renderer,
            sample
                .metrics
                .get("first_frame_ms_min")
                .copied()
                .unwrap_or(f64::NAN),
            sample
                .metrics
                .get("first_frame_ms_max")
                .copied()
                .unwrap_or(f64::NAN),
            sample
                .metrics
                .get("frame_p50_ms_min")
                .copied()
                .unwrap_or(f64::NAN),
            sample
                .metrics
                .get("frame_p50_ms_max")
                .copied()
                .unwrap_or(f64::NAN),
            sample
                .metrics
                .get("frame_p95_ms_min")
                .copied()
                .unwrap_or(f64::NAN),
            sample
                .metrics
                .get("frame_p95_ms_max")
                .copied()
                .unwrap_or(f64::NAN),
            sample
                .metrics
                .get("cpu_ms_per_frame_min")
                .copied()
                .unwrap_or(f64::NAN),
            sample
                .metrics
                .get("cpu_ms_per_frame_max")
                .copied()
                .unwrap_or(f64::NAN),
            sample
                .metrics
                .get("settled_working_set_mib_min")
                .copied()
                .unwrap_or(f64::NAN),
            sample
                .metrics
                .get("settled_working_set_mib_max")
                .copied()
                .unwrap_or(f64::NAN),
            sample
                .metrics
                .get("dropped_frames")
                .copied()
                .unwrap_or(f64::NAN),
        );
    }
}
