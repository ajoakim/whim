# GPUI-CE vs egui: startup, frame pacing and footprint

This is an isolated comparison, not a Whim dependency or a migration proposal.
It answers one narrow question: for a virtualized text view, how do egui 0.37 and
GPUI compare on this Windows machine for startup, scroll-frame cost, peak
memory and binary size?

## Which GPUI

The official `gpui` crate on crates.io is 0.2.2 and its published README still
documents macOS/Linux only. This benchmark therefore uses **GPUI Community
Edition 0.3.0** (`gpui-ce`, imported as `gpui`, with `gpui_ce_platform`), which
explicitly supports Windows through Win32 + Direct3D 11. It is a community fork
of the same framework, not the stale official snapshot. Results are labelled
`gpui-ce-d3d11` and should not be quoted as "official gpui 0.2.2".

egui uses `eframe 0.37` with the glow/OpenGL backend, matching Whim's current
backend.

## Workload

- One million logical log rows.
- 1000x720 window, 18 px row height, 12 px monospace.
- Only visible rows are built each frame.
- egui paints visible rows through cached `Painter::galley` entries, the same
  strategy Whim's text view uses.
- GPUI uses `uniform_list`, its native virtualized list, with the same row
  height and text.
- Both windows are undecorated and have a 1000x720 content area; both load
  Consolas 12 px on Windows.
- The window scrolls eight rows per frame for 180 frames after the first
  painted frame. No synthetic input is injected. A run fails if the first
  visible row never moves.

## Measurements

Each child process records its own values, so the runner does not sample from
outside:

- `first_frame_ms`: process `main` entry to the first painted frame. The egui
  side marks the second UI pass; GPUI marks `on_next_frame` after the first
  frame is painted. Both clocks start before framework initialization.
- `frame_p50_ms`, `frame_p95_ms`: intervals between driven frames with vsync
  enabled, so both are capped by the display refresh rate.
- `dropped_frames`: intervals over 25 ms.
- `cpu_ms_per_frame`: total process CPU (user + kernel) during the measured
  window divided by scroll frames. This excludes GPU execution and vsync idle
  time, and is the most useful CPU-cost comparison here.
- `peak_working_set_mib`: Windows `PeakWorkingSetSize` high-water mark.
- `settled_working_set_mib`: `WorkingSetSize` after the run plus a 500 ms settle.
- `commit_mib`: Windows commit charge (`PagefileUsage`), not private bytes.
- executable size: stripped release binaries.

## Measured result

The 2026-12-07 Windows run is in [RESULTS.md](RESULTS.md). That file is the
canonical table and caveats; read it before generalizing the numbers.

## Run it

```powershell
cd bench/gpui-vs-egui
cargo build --release --bins
cargo run --release --bin compare -- --runs 7 --warmup 1
```

The harness prints medians, min/max ranges and the child metrics needed to
verify the run. It takes roughly one minute after the release build. Run on an
otherwise idle machine, with the same display refresh rate, and do not compare
absolute numbers across different GPUs or OSes.

## Caveats

- Both backends use different renderers (OpenGL vs Direct3D 11); this measures
  the frameworks as configured, not an isolated renderer difference.
- GPUI-CE's `uniform_list` and egui's painter are idiomatic but not
  byte-for-byte equivalent widget trees. The visible text and row count are
  matched; layout/bookkeeping differs.
- CPU time is process-wide, including the window/event loop, but excludes GPU
  work. A GPU-bound workload can look cheap here.
- GPUI-CE's platform crate enables the framework's default features, including
  image decoders this benchmark does not use. Its 15.5 MiB binary is a
  configured-stack number, not a minimal-GPUI floor; egui uses minimal features.
- Peak working set includes driver allocations that Windows accounts to the
  process; it is not a measure of only UI-owned heap.
- Vsync caps frame pacing for both. Use `cpu_ms_per_frame` and startup, not p95
  alone, to compare throughput.
- Egui marks its first frame at the start of its second UI pass, while GPUI-CE
  marks after its first paint, so the startup clocks are about one vsync
  boundary apart; this does not account for the measured difference.
- This is a synthetic in-memory document. It does not measure Whim's positional
  file reads, line indexing, Markdown, or texture uploads for real documents.
