# Results: GPUI-CE vs egui on Windows

Measured 2026-12-07 on:

- Windows 11 Pro
- AMD Ryzen 9 5950X (16 cores)
- Intel Arc B580, 59 Hz display
- Rust 1.99.0, release profile, `panic = "abort"`, fat LTO, stripped
- GPUI Community Edition 0.3.0 (`gpui-ce`, Direct3D 11)
- egui/eframe 0.37.0 (glow/OpenGL)

Command:

```powershell
cd bench/gpui-vs-egui
cargo build --release --bins
cargo run --release --bin compare -- --runs 7 --warmup 1
```

The runner launches a fresh process for every sample. The table is the median of
seven measured runs after one warm-up. `first_ms` is **process `main` entry** to
the first painted frame, including framework and window initialization;
`p95_ms` is the driven scroll-frame interval with vsync on; `cpu/frame` is total
process CPU (user + kernel) divided by exactly 180 scroll frames. Peak is the
Windows `PeakWorkingSetSize` high-water mark; settled is `WorkingSetSize` after
the run plus a 500 ms settle; commit is Windows `PagefileUsage`. Both suites
render the same 1M-row log in an undecorated 1000x720 content area, 18 px rows,
8 new rows per frame, with Consolas 12 px. Scroll movement is asserted from the
first visible row; a run that did not move fails.

| Provider | Backend | First ms | Frame p50 | Frame p95 | Dropped | CPU/frame | Peak MiB | Settled MiB | Commit MiB | Exe MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| egui 0.37 | glow / OpenGL | 290.7 | 31.4 | 46.1 | 179/180 | 35.2 ms | 127.7 | 97.1 | 101.5 | 5.6 |
| GPUI-CE 0.3 | D3D11 | 168.6 | 16.7 | 16.9 | 0/180 | 3.8 ms | 87.5 | 83.6 | 76.3 | 15.5 |

Measured seven-run ranges:

| Provider | First ms | Frame p50 | Frame p95 | CPU/frame | Settled MiB |
|---|---|---|---|---:|---:|---:|
| egui | 285–332 | 31.29–31.66 | 45.60–46.66 | 33.85–36.72 | 94.8–127.6 |
| GPUI-CE | 159–287 | 16.66–16.68 | 16.83–16.92 | 3.65–4.17 | 83.5–84.2 |

Notes:

- Egui could not hold the 60 Hz frame budget for this workload: it rendered at
  about 31.4 ms per frame (roughly 32 fps), and 179 of 180 measured frames missed
  25 ms. GPUI-CE held 16.7 ms (60 fps) with no missed frames.
- GPUI-CE's first-frame range has one 287 ms outlier; its median is 169 ms.
  Egui's first-frame range is consistently 285–332 ms.
- egui's settled memory was bimodal (about 95 MiB or 127 MiB) depending on whether
  the driver released pages during the 500 ms settle; the peak was stable at
  127.7 MiB. GPUI-CE stayed at 83.5–84.2 MiB settled.
- The `exe` number is the stripped release binary. GPUI-CE's platform crate
  enables the framework's default features (including image decoders that this
  benchmark does not use), so 15.5 MiB is a configured-stack number, not a
  minimal-GPUI floor. Egui uses a deliberately minimal eframe feature set.
- Both sides load Consolas on Windows. If the system font is absent, egui falls
  back to its bundled monospace; the GPUI side has its normal font fallback.
- The first-frame clock is captured at the top of each `main`, before
  `eframe::run_native` or `gpui_platform::application()`.
- Egui marks its first frame at the start of its second UI pass, while GPUI-CE
  marks after its first paint, so those timestamps are about one vsync boundary
  apart; that cannot explain a 122 ms difference.

## Interpretation

For this virtualized text workload, GPUI-CE was materially snappier:

- about **1.7x faster to first painted frame** (169 ms vs 291 ms median);
- **2.7x lower frame p95** (16.9 ms vs 46.1 ms) and 60 fps instead of ~32 fps;
- **9.2x lower CPU per frame** (3.8 ms vs 35.2 ms);
- **1.5x lower peak memory** (87.5 MB vs 127.7 MB) and lower settled/commit
  memory at the median;
- but a **2.8x larger stripped binary** (15.5 MiB vs 5.6 MiB).

That does **not** mean Whim should switch. The cost side is significant:

- 9.9 MiB more binary on an already size-constrained app.
- A pre-1.0 framework with a much larger dependency/build surface; the official
  `gpui` crate is an old 0.2.2 snapshot, so this uses the community-edition fork.
- The benchmark is a synthetic in-memory text view. It excludes Whim's file
  reads, line indexing, Markdown/table rendering, dialogs, IME and accessibility.
- The two renderers (OpenGL vs D3D11) differ; this is a framework-as-configured
  comparison, not an isolated renderer benchmark.

The useful follow-up is not a wholesale migration. It is either:

1. keep egui and attack the 31 ms frame cost in the text path (the benchmark
   already uses cached galleys and Consolas, so the remaining cost is
   tessellation/paint and event-loop overhead), or
2. build a narrow GPUI-CE spike for the text view only, with a Go/No-Go gate on
   binary size, startup, memory, IME and accessibility before committing.

The benchmark itself lives in this directory and is intentionally outside the
Whim workspace, so GPUI does not enter the product dependency graph.
