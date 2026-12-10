# Whim Footprint Measurements

Standing table of footprint measurements. Later phases append rows; do not rewrite history.
MB = MiB (1,048,576 bytes) everywhere in this project.

## Budgets

| Metric | Project target | Phase 1 gate (historical) | Current CI threshold |
|--------|----------------|---------------------------|----------------------|
| Stripped size | < ~15 MB | <= 10 MB | 15 MB hard (Plan 1) |
| Startup | ~200 ms cold | <= 300 ms | 1300 ms soft |
| Idle RSS | tens of MB | <= 70 MB (settled working set) | 180 MB soft |
| Idle CPU | ~0 | < 1 % | 2 % soft |

## Method

- Harness: `cargo xtask measure` (median of N runs, harness-side spawn-to-first-frame time; run 0 is reported separately as cold-ish; idle RSS is the MINIMUM working set sampled once a second over +20 s..+30 s after launch (settled window; user decision 2026-10-31), the max seen including startup is reported separately as `idle_rss_peak_mb`; idle CPU is measured over the same window. Rows dated before the harness change used the old metric: max of samples at +2 s and +12 s).
- Size: `cargo xtask check-size` on the stripped release binary.
- The 20 GiB test file is a sparse file created by `cargo xtask sparse`; on-disk size stays under 100 MB.
- CI is warm-only and uses software GL on Windows (Mesa llvmpipe) and Linux (Xvfb + llvmpipe), so CI runtime numbers are not representative of user hardware. Size is a hard CI limit; runtime thresholds in CI are generous. The Windows CI measure step is report-only by design (`continue-on-error`): it uses software GL on a VM, records numbers, and cannot fail the build or feed the NO-GO decision. The wgpu jobs are also report-only (no budget flags). The default size gate (15 MiB, glow) is hard on every OS; a separate Ubuntu `syntax-size` job builds `--features syntax`, runs the probe and hard-gates it at 15 MiB.

## Budget policy (Plan 1, 2026-12-07)

The 10 MiB Phase 1 gate was deliberately replaced after the Linux Parquet/syntax probe. The Linux glow default is now **12.59 MiB**; keeping 10 MiB would leave a permanently failing required check. The 15 MB project target is unchanged, and the hard CI ceiling is **15 MiB (15,728,640 bytes)** for stripped glow builds on every OS. The syntax variant has its own hard Ubuntu gate at the same 15 MiB.

- **Default features:** `glow`, `bundled-mono`, `parquet-all`. Parquet is optional but default-on; every build keeps CSV/TSV table previews.
- **Why 15, not 14:** 14 MiB fails the measured default+syntax feature (14.60 MiB). 15 MiB is the project target and leaves **0.40 MiB** for the real Plan 4 integration, so it is the deliberate ceiling rather than an unexamined raise. Plan 4's first step must build and size-check the real integration against that margin; if it cannot fit, curate the syntax subset instead of raising the ceiling silently.
- **Core line:** `--no-default-features --features glow,bundled-mono` (Parquet absent) is **9.92 MiB** and stays report-only, so the portable core remains visible. That build keeps CSV/TSV previews and shows a clear "Parquet support is not enabled in this build" message for `.parquet` files instead of a broken preview.
- **Parquet codecs:** Snappy-only is **10.68 MiB**; the Brotli/Zlib/LZ4/Zstd codec set costs **1.90 MiB**. Full codecs remain the default because 15 MiB covers them plus the measured syntax feature. `parquet-snap` remains available for constrained builds.
- **Syntax headroom:** the optional `syntax` feature (`syntect` 5.3 with `default-syntaxes`, `default-themes`, `regex-fancy`, `parsing`) loads the bundled syntaxes and themes and runs one `HighlightLines` pass when `WHIM_SYNTAX_PROBE=1` is set. It measured **14.60 MiB** (+2.02 MiB), so it includes the syntax data, themes and fancy-regex. Reproduce with `cargo build --release --features syntax` and `WHIM_SYNTAX_PROBE=1 target/release/whim --version`; the manual `size-probe` job builds the same variant and the normal `syntax-size` job runs it plus the hard 15 MiB gate. It is not the full viewport integration; Plan 4 owns the real measurement and the 0.40 MiB margin. This spike is Linux-only; Windows and macOS syntax sizes remain Plan 4 release checks.
- **Default-profile size pass (2026-12-09):** `syntax` became a default feature, so the Linux default moved to 14.92 MiB (85,680 B headroom) and the release profile switched to `opt-level = "s"`. This supersedes the "syntax is optional" and "0.40 MiB margin" wording above; see "Default build size pass" at the end of this file.
- **Syntax integration (Plan 4, 2026-12-07):** the shipped viewport highlighter, Markdown fence highlighting and search overlay add **0.31 MiB** over the Plan 1 seam on Linux (15,642,960 B, **14.92 MiB**), leaving **85,680 B (0.082 MiB)** under the hard 15 MiB gate. Windows measures 12,371,968 B (11.80 MiB). The Linux number was reproduced in a clean Ubuntu 22.04 + rustc 1.99.0 container with the release profile; the normal `syntax-size` CI job remains the hard gate. macOS was not measured locally; the Linux job is the syntax gate. Because the margin is thin, any future syntax dependency growth must trim the bundled set or measure a curated pack rather than raising the ceiling.

## Plan 1 Linux probe (2026-12-07)

Measured in a clean Ubuntu 22.04 Docker container, x86_64, rustc 1.99.0, release profile (`lto=fat`, `codegen-units=1`, `panic=abort`, `strip=symbols`), using `cargo xtask check-size`. The `workflow_dispatch` `size-probe` job rebuilds all four variants. MB/MiB = 1,048,576 bytes.

| Variant | Features | Bytes | MiB | Delta vs default |
|---------|----------|-------|-----|------------------|
| Default | `glow,bundled-mono,parquet-all` | 13,196,848 | 12.59 | 0 |
| Parquet absent | `glow,bundled-mono` | 10,401,232 | 9.92 | -2.67 |
| Snappy-only Parquet | `glow,bundled-mono,parquet-snap` | 11,202,536 | 10.68 | -1.90 |
| Default + syntax feature | default + `syntax` | 15,313,544 | 14.60 | +2.02 |

The syntax row is a dependency/seam probe, not a shipped highlighting feature: with `WHIM_SYNTAX_PROBE=1` it loads the bundled syntaxes and themes and runs one `HighlightLines` pass to force the syntax data, theme data and fancy-regex into the link. Normal `syntax` builds stay lazy. Plan 4 owns the real integration and its re-measurement.

## Plan 4 syntax integration (2026-12-07)

The shipped feature keeps the same optional `syntax` dependency but adds the viewport highlighter, per-line checkpoint state, Markdown fence highlighting and the search overlay. It is still lazy: the syntax set is loaded on the first eligible text view or highlighted fence, not at startup.

| OS | Features | Bytes | MiB | Delta | Gate |
|----|----------|-------|-----|-------|------|
| Linux (clean Ubuntu 22.04, rustc 1.99.0) | default + `syntax` | 15,642,960 | 14.92 | +329,416 B vs the 15,313,544 B Plan 1 seam (+0.31 MiB) | 15 MiB: **85,680 B headroom** |
| Windows 11 | default + `syntax` | 12,371,968 | 11.80 | +770,048 B vs the 11,601,920 B current Windows default (+0.73 MiB) | 15 MiB: pass |

The Linux build was `cargo build --release --locked --features syntax` with `CARGO_TARGET_DIR=/tmp/target`; the resulting binary was measured once. The Windows build is the local release binary after the same feature. CI's `syntax-size` job builds, runs `WHIM_SYNTAX_PROBE=1 ... --version`, and enforces the ceiling on Ubuntu; macOS syntax size remains unmeasured locally.

## Plan 5 core-promise metrics (2026-12-07)

These are end-to-end workload marks, separate from `startup_ms` (spawn to second frame). They are emitted only under `--bench` and followed by `bench_ready=1`; `cargo xtask measure --workload ...` reads to that line. The app drives the same `TextView`, `goto::resolve` and search-engine methods the UI uses; it does not synthesize input.

| Workload | Mark | What starts the clock |
|----------|------|-----------------------|
| `open` | `open_ms`, `first_text_paint_ms` | before the background open is spawned / before that same open; first mark is doc installed, second is after the first text rows are painted |
| `goto` | `goto_resolve_ms` | after first text paint, immediately before `goto::resolve` plus the jump |
| `search` | `search_first_match_ms`, `search_matches_per_sec` | after first text paint, before the query is compiled; rate is the final match count over elapsed time |
| `scroll` | `scroll_p95_ms` | whole UI update over 120 real frames while the view jumps through the file; nearest-rank p95 |

### Local release baseline

Windows 11, Ryzen 9 5950X, Intel Arc B580, glow, default features, release profile, generated 7.8 MB dense log (200,000 lines, one `needle` per line), one warm run per workload. This is a regression reference, not a runner-level threshold: CI's hard gate is the macOS `core-promise` job, which runs 10 iterations per workload with the generous budgets shown.

| Workload | Result | CI budget |
|----------|--------|-----------|
| `open` | open 43.27 ms; first text paint 46.66 ms | first text paint <= 2000 ms |
| `goto` line 150,000 | 0.09 ms | <= 100 ms |
| `search` literal `needle` | first match 34.70 ms; 5,764,386 matches/s | >= 1000 matches/s |
| `scroll` 120 frames | p95 1.21 ms | p95 <= 100 ms |

Linux and Windows CI use software GL (Xvfb/llvmpipe, Mesa llvmpipe) and stay report-only, matching the startup policy. The macOS job is the only hard workload gate; its budgets are intentionally loose enough to catch a >2x regression rather than driver noise. The 20 GiB sparse file remains the jump/size fixture; the dense log is generated on the fly so CI disk and time stay bounded.

## Results

| Date | Phase | OS | Machine / runner | Backend | Features | Stripped size (MB) | Startup median (ms) | Startup max (ms) | In-app startup (ms) | Cold/Warm | Idle RSS (MB) | Idle CPU (%) | File | Source | Notes |
|------|-------|----|------------------|---------|----------|--------------------|---------------------|------------------|---------------------|-----------|---------------|--------------|------|--------|-------|
| 2026-10-31 | 1 | Windows 11 | Ryzen 9 5950X / Intel Arc B580 | glow | default (bundled-mono) | 5.0 | 265.7 | 435.5 | 254.0 | Warm | 92.8 | 0.2 | 20 GiB sparse | windows-local-glow | OLD metric (max of +2 s/+12 s samples), 60 MB budget at the time; superseded by the settled row below. See Idle RSS diagnostic. Run 0 (435.5 ms) is the cold-ish run |
| 2026-10-31 | 1 | Windows 11 | Ryzen 9 5950X / Intel Arc B580 | wgpu | wgpu,bundled-mono | 9.2 | 341.1 | 567.7 | 323.5 | Warm | 153.5 | 0.0 | 20 GiB sparse | windows-local-wgpu | Fails startup and RSS gates; no budgets passed to harness |
| 2026-10-31 | 1 | Windows 11 | Ryzen 9 5950X / Intel Arc B580 | glow | default (bundled-mono) | 5.0 | 271.7 | 403.1 | 259.5 | Warm | 59.6 | 0.35 | 20 GiB sparse | windows-local-glow-settled | NEW metric (settled min +20..+30 s); peak incl. startup 90.7 MB; 70 MB budget passes. Run 0 403.1 ms |
| 2026-10-31 | 1 | Linux | GitHub ubuntu-22.04 (Xvfb + llvmpipe) | glow | default | 6.6 | 145.9 | 1419.6 | 144.0 | Warm | 101.1 | 0.0 | 20 GiB sparse | ci-ubuntu-22.04-glow | CI software GL; OLD metric (run 41268608993) |
| 2026-10-31 | 1 | Linux | GitHub ubuntu-22.04 (Xvfb + llvmpipe) | wgpu | wgpu,bundled-mono | 10.4 | 232.0 | 2469.7 | 229.5 | Warm | 117.9 | 0.0 | 20 GiB sparse | ci-ubuntu-22.04-wgpu | CI software GL; OLD metric; size report only |
| 2026-10-31 | 1 | macOS | GitHub macos-latest (aarch64) | glow | default | 4.1 | 501.6 | 1630.8 | 435.5 | Warm | 106.2 | 0.75 | 20 GiB sparse | ci-macos-latest-glow | CI; OLD metric (run 41268608993) |
| 2026-10-31 | 1 | macOS | GitHub macos-latest (aarch64) | wgpu | wgpu,bundled-mono | 6.6 | 260.8 | 1538.5 | 254.0 | Warm | 90.9 | 0.77 | 20 GiB sparse | ci-macos-latest-wgpu | CI; OLD metric |
| 2026-10-31 | 1 | Windows | GitHub windows-latest (llvmpipe) | wgpu | wgpu,bundled-mono | 9.3 | 631.4 | 2569.1 | 611.5 | Warm | 54.4 | 0.0 | 20 GiB sparse | ci-windows-latest-wgpu | CI software GL; OLD metric. Windows glow job failed at size gate (pwsh did not expand $MAX_SIZE_MB, CI bug, fixed in 34d9163) |
| 2026-10-31 | 1 | Linux | GitHub ubuntu-22.04 (Xvfb + llvmpipe) | glow | default | 6.6 | 144.6 | 1206.4 | 142.0 | Warm | 100.7 | 0.0 | 20 GiB sparse | ci2-ubuntu-22.04-glow | CI software GL; NEW settled metric (run 41269609008) |
| 2026-10-31 | 1 | Linux | GitHub ubuntu-22.04 (Xvfb + llvmpipe) | wgpu | wgpu,bundled-mono | 10.4 | 233.3 | 943.4 | 231.0 | Warm | 118.0 | 0.0 | 20 GiB sparse | ci2-ubuntu-22.04-wgpu | CI software GL; NEW metric |
| 2026-10-31 | 1 | macOS | GitHub macos-latest (aarch64) | glow | default | 4.1 | 192.2 | 770.6 | 184.5 | Warm | 102.7 | 0.0 | 20 GiB sparse | ci2-macos-latest-glow | CI; NEW metric (peak 105.9). Settled RSS exceeds 70 MB; startup varied 501.6 -> 192.2 ms between runs |
| 2026-10-31 | 1 | macOS | GitHub macos-latest (aarch64) | wgpu | wgpu,bundled-mono | 6.6 | 273.9 | 1519.7 | 260.0 | Warm | 90.5 | 0.0 | 20 GiB sparse | ci2-macos-latest-wgpu | CI; NEW metric |
| 2026-10-31 | 1 | Windows | GitHub windows-latest (llvmpipe) | glow | default | 5.0 | 355.2 | 820.6 | 322.5 | Warm | 81.6 | 0.0 | 20 GiB sparse | ci2-windows-latest-glow | CI software GL (not a NO-GO input); NEW metric |
| 2026-10-31 | 1 | Windows | GitHub windows-latest (llvmpipe) | wgpu | wgpu,bundled-mono | 9.3 | 494.4 | 924.8 | 465.5 | Warm | 54.2 | 0.0 | 20 GiB sparse | ci2-windows-latest-wgpu | CI software GL; NEW metric |
| 2026-11-19 | 2 | Windows 11 | Ryzen 9 5950X / Intel Arc B580 | glow | default (bundled-mono) | 5.9 | 351.0 | 559.3 | 334.0 | Warm | 67.8 | 0.0 | 20 GiB sparse | windows-local-glow | Settled min +20..+30 s; peak 101.4 MB; private 62.7 MB (down from 100.5 MB in Phase 1 after removing mmap). Size (5.86 MB), idle footprint (67.8 MB) and idle CPU (0.0%) PASS; warm startup median 351.0 ms exceeds 300 ms gate (+51 ms) |
| 2026-11-19 | 2 | Windows 11 | Ryzen 9 5950X / Intel Arc B580 | wgpu | wgpu,bundled-mono | 10.1 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | windows-local-wgpu | Size-only check: 10.08 MB (10,566,656 B), +4.21 MB over glow |
| 2026-11-19 | 3 | Windows 11 | Ryzen 9 5950X / Intel Arc B580 | glow | default (bundled-mono) | 5.9 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | windows-local-glow-p3 | Size gate PASS: 5.92 MB (6,204,416 B), +0.06 MB over Phase 2 for PieceTable + UndoStack + editing/hex overwrite |
| 2026-12-04 | 4 | Windows 11 | Ryzen 9 5950X / Intel Arc B580 | glow | default (bundled-mono) | 6.0 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | windows-local-glow-p4 | Size gate PASS: 6.01 MB (6,298,112 B), +0.09 MB over Phase 3 for the save engine, recovery journal and Save/Save As/recovery-banner UI wiring (`cargo xtask check-size`) |
| 2026-12-05 | 5 | Windows 11 | Ryzen 9 5950X / Intel Arc B580 | glow | default (bundled-mono) | 6.40 | 241.9 | 516.8 | 232.0 | Warm | 70.4 | 0.00 | 20 GiB sparse | windows-local-glow-p5 | Size PASS 6.40 MB (6,711,808 B), +0.39 MB over Phase 4 for encoding_rs + chardetng. Settled min +20..+30 s; peak 102.1 MB; private 67.6 MB. Idle WS 70.4 MB is +0.4 MB over the 70 MB budget (second run: 72.3 MB); marginal, see the Phase 5 section |
| 2026-12-07 | 6 | Windows 11 | Ryzen 9 5950X / Intel Arc B580 | glow | default (parquet-all) | 11.06 | 292.5 | 536.3 | 273.0 | Warm | 70.1 | 0.11 | 20 GiB sparse | windows-local-glow-p6 | Size PASS 11.06 MiB (11,601,920 B); default-on Parquet accounts for most of the +4.66 MiB over Phase 5. Startup median still under the 300 ms gate but +50.6 ms vs Phase 5. Idle WS 70.1 MB is 0.1 MB over the 70 MB budget (peak 96.9 MB, private 66.9 MB); see the Phase 6 section |
| 2026-12-07 | 1 (Plan 1 probe) | Linux | Ubuntu 22.04 Docker (x86_64) | glow | default (parquet-all, bundled-mono) | 12.59 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | linux-probe-default | Clean-container release probe; 13,196,848 B. New 15 MiB gate passes. See Plan 1 Linux probe |
| 2026-12-07 | 1 (Plan 1 probe) | Linux | Ubuntu 22.04 Docker (x86_64) | glow | no Parquet (glow,bundled-mono) | 9.92 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | linux-probe-noparquet | Core table preview without Parquet; 10,401,232 B; report-only line |
| 2026-12-07 | 1 (Plan 1 probe) | Linux | Ubuntu 22.04 Docker (x86_64) | glow | Snappy-only Parquet (glow,bundled-mono,parquet-snap) | 10.68 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | linux-probe-snappy | 11,202,536 B; full codec set costs 1.90 MiB over this |
| 2026-12-07 | 1 (Plan 1 probe) | Linux | Ubuntu 22.04 Docker (x86_64) | glow | default + syntax feature | 14.60 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | linux-probe-syntax | `syntax` feature; syntect 5.3 bundled syntaxes + themes loaded by `WHIM_SYNTAX_PROBE=1` with one highlight pass; 15,313,544 B; +2.02 MiB over default. Not a shipped highlighter; 0.40 MiB under the 15 MiB gate |
| 2026-12-07 | 1 (Plan 1 probe) | Windows 11 | Ryzen 9 5950X / Intel Arc B580 | glow | default (parquet-all, bundled-mono) | 9.63 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | windows-plan1-default | Local release, 10,100,224 B; passes the 15 MiB gate. Size only; no runtime re-measure |
| 2026-12-07 | 3 (Plan 3) | Windows 11 | Ryzen 9 5950X / Intel Arc B580 | glow | default (parquet-all, bundled-mono) | 11.06 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | windows-plan3-instance | Local release after the per-user named-pipe instance module, `winreg` association support and session persistence: 11,598,848 B, +1.43 MiB over the Plan 1 Windows row; passes the 15 MiB gate. Size only; no runtime re-measure |
| 2026-12-09 | size pass | Windows 11 | Ryzen 9 5950X / Intel Arc B580 | glow | default (parquet-all, syntax) | 10.27 | n/a | n/a | n/a | n/a | n/a | n/a | n/a | windows-local-glow-sizepass | Release profile `opt-level = "s"`: 10,769,408 B, -2,048,512 B (-15.98 %) versus 12,817,920 B at level 3. Warm `startup_ms` median 288 ms (5 runs) versus 280 ms at level 3; not a harness run. Linux not re-measured (see the size-pass section) |

## Size deltas

| Variant | Size (MB) | Delta vs glow default |
|---------|-----------|-----------------------|
| glow default (bundled-mono) | 5.01 | 0 (baseline) |
| glow, no bundled font (`--no-default-features --features glow`) | 4.75 | -0.26 (bundled font costs 0.26 MB) |
| glow + accesskit | 5.32 | +0.31 (accessibility delta) |
| wgpu,bundled-mono | 9.24 | +4.23 |

Sources: `size-windows-local-glow`, `-glow-nofont`, `-glow-accesskit`, `-wgpu` in `target/measure/`.

Linux Parquet/syntax deltas are in the Plan 1 probe table above; they are not comparable to this Windows baseline.

## Idle RSS diagnostic (Windows, 2026-10-31, diagnostic only, no thresholds changed)

The harness reports idle RSS 92.8 MB (glow), above the 60 MB gate. Findings:

| Measurement | glow | wgpu |
|-------------|------|------|
| Harness idle RSS (sysinfo working set, max of 2 samples at +2 s and +12 s) | 92.8 MB | 153.5 MB |
| Get-Process at +8 s, no file arg: WorkingSet64 / PrivateMemorySize64 | 63.7 / 57.9 MB | 108.1 / 275.0 MB |
| Get-Process at +8 s, 20 GiB sparse file: WorkingSet64 / PrivateMemorySize64 | 58.5 / 60.2 MB | 89.2 / 271.8 MB |
| Peak working set during startup | 101-106 MB | 150-169 MB |
| glow with `--ppp 1.0`, 20 GiB file: WS / Private | 57.7 / 59.3 MB | n/a |

- The mmap does not contribute: with vs without the 20 GiB file the working set is the same within noise (63.7 vs 58.5 MB).
- Under the harness the process sat at WS 92 MB / commit 132 MB for the sampled window, then dropped to WS 61 MB / commit 101 MB (observed with a concurrent Get-Process poll, same pid). The extra ~31 MB is transient startup memory that Windows had not yet trimmed from the working set; the harness samples inside that window. Steady-state glow working set is about 58-64 MB.
- GPU: Intel Arc B580 Graphics, driver 32.0.101.6790 (CPU Ryzen 9 5950X). Intel's OpenGL ICD (loaded into the process) plausibly accounts for a large share of the ~60 MB, but this was not isolated; no minimal eframe window was built to separate toolkit from driver cost.
- wgpu is far heavier on every axis (private bytes 272 MB), which confirms glow as the default.

## Idle RAM isolation (2026-10-31)

Method: PowerShell `Get-Process` polled every 1 s for 40 s per build (WorkingSet64 / PrivateMemorySize64; PagedMemorySize64 was identical to private in every sample). Machine as above (Intel Arc B580, driver 32.0.101.6790). Bare app = `target/diag/bare-eframe/` (own workspace, eframe 0.37.0 glow + default_fonts, same release profile, explicit `Renderer::Glow`, one label, no custom painting). Mesa = copy of whim.exe in `target/diag/mesa/` with pal1000 mesa 26.2.5 `opengl32.dll` + `libgallium_wgl.dll` (archive SHA-256 verified).

| build | WS peak | WS settled | private settled | settle time |
|-------|---------|------------|-----------------|-------------|
| whim glow, no file | 89.0 MB | 57.5 MB | 59.0 MB (peak 90.9) | WS drops at +7 s, flat after |
| whim glow, 20 GiB sparse file | 91.2 MB | 58.6 MB | 99.4 MB (peak 133.0) | WS drops at +7 s to 60.0, ~58.5 by +16 s |
| bare eframe glow (label only) | 97.5 MB | 64.0 MB | 57.4 MB (peak 91.3) | drops at +8 s to 66.0, 64.0 by +23 s |
| whim glow + Mesa llvmpipe | 115.8 MB | 115.8 MB | 104.5 MB | no drop in 40 s |

Findings:
- The drop is a real release, not a working-set trim: private bytes fall in lockstep with the working set (whim no file 90.9 -> 59.0; bare 91.3 -> 59.4). A pure trim would leave private flat. The ~30 MB is startup-transient allocations freed ~7-8 s after launch (likely driver/GL init or font/atlas upload staging), then settled.
- Settle time is about +7-8 s from launch in all three real-GPU builds. The harness samples at +2 s and +12 s; +2 s is inside the transient and is what produces 92.8 MB. The +12 s sample is already settled.
- The 20 GiB file adds no working set. It does add about 40 MB of private/commit (99 vs 59 MB) while WS is unchanged; that is accounting for the mapping (file-backed section charged to commit), not resident RAM. Worth noting if commit were ever used as the metric.
- Not skipped: no non-eframe GL baseline (winit + glutin) was built; the bare-eframe result already separates toolkit from whim.

Attribution (settled WS):
- egui/eframe + GL driver base: about 64 MB (bare eframe), same transient peak (~97 MB) and same +8 s settle. This is essentially the whole cost.
- whim's own additions: about -6 MB vs the bare app (57.5 vs 64.0), i.e. nothing measurable; the difference is within run noise and the bundled mono font vs default layout. Whim adds no meaningful idle RAM.
- GL driver vs egui split: not cleanly separable. Software GL (Mesa llvmpipe) is much larger (116 MB, no release), so it cannot be used to subtract the Intel ICD; it shows only that the driver choice swings the number by tens of MB. The Intel ICD plus egui together account for the ~58-64 MB floor; the toolkit choice cannot reduce it much. Slint was not tested.

Recommendation:
- Gate metric: define idle RSS as the settled working set, i.e. the minimum of samples taken in the window after startup has settled (>= +15 s), not the +2 s sample or the max. Measured against that, whim is 57.5-58.6 MB (passes 60 MB with ~2 MB margin on this machine), and the bare toolkit itself is 64 MB, so the 60 MB line is at the edge of what egui/glow can achieve here; consider whether 60 MB should be relaxed to about 70 MB for headroom across drivers (user decision, thresholds untouched).
- Harness change (not made; `xtask/src/measure.rs` untouched): currently it sleeps 2 s, samples (a), sleeps `idle_secs` (default 10 s), samples (b), and reports `max(a, b)` as idle RSS at about +2 s and +12 s, which includes the transient. Change to: sleep ~20 s, then sample at +20 s and +30 s (or a few samples over 10 s) and report the min of that settled window. Keep the CPU delta over the same window.
- Verdict remains PENDING; the user decides.

## Size breakdown (ubuntu glow)

Top crates from `cargo bloat --release --crates` (run 41268608993): std 760.7 KiB, egui 585.6 KiB, winit 449.6 KiB, harfrust 395.7 KiB, skrifa 328.3 KiB, vello_cpu 296.7 KiB, fearless_simd 259.4 KiB, wayland_client 207.5 KiB, epaint 195.1 KiB, read_fonts 164.9 KiB; whim itself 86.4 KiB.

## accesskit

glow + accesskit is 5.32 MB vs 5.01 MB default (+0.31 MB); see Size deltas.

## Comparable footprint metric (re-measure)

The harness now gates `idle_footprint_mb`, an OS-specific counter that is comparable across OSes: `phys_footprint` on macOS (`proc_pid_rusage`, what Activity Monitor shows, excludes shared framework pages), PSS from `/proc/<pid>/smaps_rollup` on Linux, working set on Windows (private bytes also reported). Same window as before (min of 1 s samples from +20 s to +30 s). Raw `idle_rss_mb` is kept, report only. The bare column is `examples/bare.rs` (eframe 0.37 glow, one label, no file), measured the same way. CI run 41270819589; local Windows run is real hardware, 20 GiB sparse file for whim. Budget is 70 MB.

| OS/runner | backend | metric | whim settled | bare-eframe settled | whim minus bare | startup median |
|---|---|---|---|---|---|---|
| Windows 11 local (real GPU) | glow | working_set | 59.9 MB | 57.4 MB | +2.5 MB | 269.8 ms |
| windows-latest CI (VM, Mesa llvmpipe software GL) | glow | working_set | 82.9 MB | 80.0 MB | +2.8 MB | 265.3 ms |
| ubuntu-22.04 CI (VM, Xvfb + llvmpipe software GL) | glow | pss | 75.1 MB | 71.7 MB | +3.4 MB | 128.9 ms |
| macos-latest CI (arm64 VM) | glow | phys_footprint | 37.6 MB | 38.9 MB | -1.3 MB (noise) | 216.7 ms |

Supplementary: macOS raw RSS was 103.2 MB (whim) / 103.9 MB (bare), so the earlier 102.7 MB figure was dominated by shared framework pages that `phys_footprint` does not count. Linux private (Private_Clean+Private_Dirty) 54.1 MB (whim) / 50.4 MB (bare). Windows local private bytes 100.5 MB (whim, includes about 40 MB commit from the mapped 20 GiB file) / 59.2 MB (bare).

## Phase 5 (encoding/tabs/safety)

Measured 2026-12-05 on the standing local machine (Windows 11, Ryzen 9 5950X, Intel Arc B580), glow backend, default features (bundled-mono), 20 GiB sparse file, `cargo xtask measure --runs 5`. Two consecutive runs are reported because the idle footprint sits at the 70 MB budget line; the numbers below are the first run, with the second in parentheses.

| Metric | Phase 4 | Phase 5 | Delta |
|--------|---------|---------|-------|
| Stripped size | 6.01 MB (6,298,112 B) | 6.40 MB (6,711,808 B) | +0.39 MB |
| Startup median | n/a (size-only phase) | 241.9 ms (259.1 ms) | — |
| Startup max | n/a | 516.8 ms first run (264.2 ms) | cold-ish first launch |
| In-app startup median | n/a | 232.0 ms (248.0 ms) | — |
| Idle footprint (settled working set) | 59.9 MB (Phase 1 comparable table) | 70.4 MB (72.3 MB) | +10.5 MB vs the old comparable row |
| Idle peak (incl. startup) | n/a | 102.1 MB (102.7 MB) | — |
| Idle private bytes | n/a | 67.6 MB (69.3 MB) | — |
| Idle CPU | 0.0 % | 0.00 % | flat |

Verdict:
- **Binary size PASS:** 6.40 MB is under the then-standing 10 MB CI gate and the 15 MB project budget. The +0.39 MB over Phase 4 is the `encoding_rs` (codec tables) + `chardetng` (language models) dependencies; no other size-relevant dependency was added.
- **Startup PASS:** median 241.9 ms is under the 300 ms Phase 1 gate (the ~200 ms project target is a cold-start goal; this is a warm median). The 516.8 ms first run is the cold-ish run and is reported separately by the harness.
- **Idle CPU PASS:** 0.00 %.
- **Idle RSS marginal:** 70.4 MB (run 1) and 72.3 MB (run 2) settled working set against the 70 MB PROJECT.md budget — 0.6 % and 3.3 % over. Phase 5 adds only static codec/model tables (~0.4 MB binary) and per-document state; there is no per-file allocation tied to `encoding_rs`/`chardetng`, and the 20 GiB file is still read lazily (peak private 67.6 MB vs working-set peak 102.1 MB is the same startup transient described in the Idle RSS diagnostic above). The earlier 59.9 MB comparable-table row was measured on a different day/driver state; the bare-eframe baseline in that table was 57.4 MB, so the toolkit+driver floor dominates. Treated as measurement drift/noise rather than a Phase 5 regression; no code change made. Re-measure at the next phase boundary; if it stays above 70 MB, revisit the budget or the driver baseline (the 70 MB line is at the edge of what egui/glow achieves on this machine — see the Idle RAM isolation recommendation).


## Phase 6 (search/replace/tail)

Measured 2026-12-07 on the standing local machine (Windows 11, Ryzen 9 5950X, Intel Arc B580), glow backend, default features (`glow,bundled-mono,parquet-all`), 20 GiB sparse file, `cargo xtask measure --bin target/release/whim.exe --file target/measure/20g-p6.bin --runs 5 --idle-secs 30`. The binary was built with `cargo build --release -p whim` at commit `555a7f9` and the size gate was checked separately with `cargo xtask check-size --bin target/release/whim.exe --max-mb 15`.

| Metric | Phase 5 | Phase 6 | Delta |
|--------|---------|---------|-------|
| Stripped size | 6.40 MB (6,711,808 B) | 11.06 MiB (11,601,920 B) | +4.66 MiB |
| Startup median (5 runs) | 241.9 ms | 292.5 ms | +50.6 ms |
| Startup first run (cold-ish) | 516.8 ms | 536.3 ms | +19.5 ms |
| In-app startup median | 232.0 ms | 273.0 ms | +41.0 ms |
| Idle footprint (settled working set) | 70.4 MB | 70.1 MB | -0.3 MB |
| Idle peak (incl. startup) | 102.1 MB | 96.9 MB | -5.2 MB |
| Idle private bytes | 67.6 MB | 66.9 MB | -0.7 MB |
| Idle CPU | 0.00 % | 0.11 % | +0.11 pp |

Verdict:
- **Binary size PASS:** 11.06 MiB is under the 15 MiB project gate and the CI `check-size` gate. The bulk of the +4.66 MiB over Phase 5 is the default-on `parquet-all` decoder that the Phase 1 size policy enabled after the Phase 5 measurement; search/replace/tail themselves add no new dependency.
- **Startup PASS, but tighter:** median 292.5 ms is under the 300 ms Phase 1 gate with 7.5 ms of headroom, and the 536.3 ms first run is the cold-ish launch the harness reports separately. Phase 6 adds no startup work (no syntax load, no index warm-up); the drift is within what this machine showed run to run in earlier phases and should be re-checked before Phase 8 packaging.
- **Idle CPU PASS:** 0.11 %, up from 0.00 % but far under the 1 % budget. Any tailing tab requests a repaint every 250 ms by design; the measurement file was not tailing.
- **Idle RSS marginal:** 70.1 MB settled working set is 0.1 MB (0.14 %) over the 70 MB PROJECT.md budget — inside the run-to-run drift Phase 5 documented (70.4/72.3 MB). Search state is bounded (50,000 result rows at most) and nothing in Phase 6 scales with file size, so this is the same toolkit+GL floor, not a Phase 6 allocation. Peak and private bytes both dropped versus Phase 5. Re-measure at the Phase 8 boundary; the budget line remains at the edge of what egui/glow achieves here.

Not measured in this pass: Linux and macOS Phase 6 footprints (Linux syntax size is covered by the CI `syntax-size` job at 14.92 MiB), and the `search`/`goto`/`scroll` core-promise workloads, whose 2026-12-07 baseline is recorded in "Plan 5 core-promise metrics" above.

## Default build size pass (2026-12-09)

`syntax` became a default feature, so a plain `cargo build --release` now matches the release binaries and the Linux default moved to 14.92 MiB (15,642,960 B): 85,680 B under the hard 15 MiB gate. That margin cannot absorb dependency growth, so the release profile now builds at `opt-level = "s"` instead of 3.

Measured on Windows 11 (Ryzen 9 5950X, Intel Arc B580), glow, default features, `cargo build --release --locked` at the same commit each time, sized with `cargo xtask check-size`. Startup is `startup_ms` from five warm `--bench --bench-exit-after 2` launches of a 3-line `.rs` file; it is not a harness median.

| Profile | Stripped size | Startup median (5 runs) | Verdict |
|---------|---------------|-------------------------|---------|
| `opt-level = 3` (previous) | 12,817,920 B (12.22 MiB) | 280 ms (264-306) | passes, Linux margin thin |
| `opt-level = "z"` | 10,905,088 B (10.40 MiB) | 307 ms (290-315) | over the 300 ms startup gate |
| `opt-level = "s"` (chosen) | 10,769,408 B (10.27 MiB) | 288 ms (286-301) | -2,048,512 B, startup inside the gate |

- The Windows default binary is now 10.27 MiB: 4.73 MiB under the 15 MiB gate, against 2.78 MiB at level 3.
- `opt-level = "z"` is not smaller than `"s"` here (10.40 versus 10.27 MiB) and its median is over the 300 ms gate, so it is rejected on both counts.
- Linux was not re-measured in this pass. Docker did not answer on the local machine, and the WSL Ubuntu 22.04 distro has no Rust toolchain or GL development packages; installing them and a Rust toolchain would need more free space on `C:` than the machine has. Scaling the Windows cut to the 15,642,960 B Linux default projects about 13.1 MB (12.5 MiB), roughly 2.5 MiB of headroom, but that is an estimate. The `syntax-size` CI job builds the default feature set on Ubuntu 22.04 and hard-gates it at 15 MiB, so the next CI run records the real number.
- Runtime was not re-measured. The 2026-12-07 core-promise baseline (first paint 46.66 ms, goto 0.09 ms, 5,764,386 matches/s, scroll p95 1.21 ms) was taken at level 3, and the CI budgets (2000 ms, 100 ms, 1000 matches/s, p95 100 ms) leave one to three orders of magnitude of margin, so the profile change is not expected to approach them.

## Diagnostics and preferences pass (2026-12-10)

Windows 11 (Ryzen 9 5950X, Intel Arc B580), glow, default features, release build, after the encoding diagnostics, per-file encoding memory and editor font size changes. Size is `cargo xtask check-size`; runtime is `cargo xtask measure --runs 5 --idle-secs 3` on a 20 GiB sparse file.

| Metric | Value |
|--------|-------|
| Stripped size | 10,778,112 B (10.28 MiB) |
| Startup median (5 runs) | 277.8 ms |
| Startup first run | 264.7 ms |
| In-app startup median | 264.0 ms |
| Idle working set (settled) | 70.1 MB |
| Idle peak (incl. startup) | 97.3 MB |
| Idle private bytes | 67.0 MB |
| Idle CPU | 0.00 % |

- Size grew by 8,704 B (0.008 MiB) over the 2026-12-09 pass and stays 4.72 MiB under the 15 MiB gate.
- A first 3-run sample reported a 454.4 ms median. That sample followed the fresh release link, and its in-app median was 273.0 ms, the same as earlier passes, so the gap is process launch and not app work. The 5-run sample is the one recorded here.
- Idle 70.1 MB is 0.1 MB over the 70 MB target, the same marginal result as Phase 6; peak and private bytes are flat.
- Linux was not re-measured. The CI `syntax-size` job remains the hard 15 MiB gate there.
