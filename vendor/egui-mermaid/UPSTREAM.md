# Upstream and local patch

This directory is a local Whim fork of [`egui-mermaid`](https://github.com/ahcm/egui-mermaid).
It is **not** published; `Cargo.toml` sets `publish = false`.

## Base

| Item | Value |
|---|---|
| Upstream repository | <https://github.com/ahcm/egui-mermaid> |
| Base release | `0.1.2` |
| Upstream tag | `egui-mermaid-0.1.2` |
| Upstream commit | `3d66fca1c907241e2835d58911c900676ab8cec3` |
| crates.io package | <https://crates.io/crates/egui-mermaid/0.1.2> |
| crates.io SHA-256 | `afeb5afbcd83adf49c5aae31e165e4a22f879a4c19ff9289efa9dd716a0ea813` |
| Vendored entry points | `src/lib.rs`, `src/layout.rs`, `Cargo.toml` |
| Pinned egui | `0.37` |

The upstream tag is `egui-mermaid-0.1.2`; there is no `v0.1.2` tag. Upstream has
newer releases (0.1.7 at the time of this record), which are **not** the base of
this fork.

## Local changes

The fork keeps four deliberate behavior changes. Keep this list in sync with the
source comments and the conformance suite.

1. **Theme-neutral diagram colours.** `Canvas::fill`, `Canvas::edge` and the
   painted labels derive their colours from `ui.visuals()` (dark/light) instead
   of a fixed page palette, so diagrams sit inside Whim's theme.
2. **Orthogonal flowchart edge routing.** Flowchart edges leave and enter node
   faces, bend only between ranks, and long edges pass through dummy positions
   instead of cutting across intervening nodes. The layered layout and its
   crossing tests live in `src/layout.rs`.
3. **`natural_size`.** The public `egui_mermaid::natural_size(&Diagram)` helper
   returns one drawable size for every supported family, or `None` for an
   unsupported/empty diagram. Whim uses it to fit a diagram before painting.
4. **Scaled painting.** `egui_mermaid::diagram_scaled(ui, source, scale)` paints
   at an explicit zoom without rasterizing first, so labels are laid out at the
   zoomed size. `diagram` remains the fit-to-width entry point.

Packaging differences are not behavior changes: this copy disables the upstream
default `markdown` feature (Whim enables it explicitly when needed), does not
publish, and carries Whim's local test/conformance files.

## Rebase recipe

Use a scratch checkout; do not rebase the working tree in place.

1. Fetch the upstream tag and create a detached worktree:

   ```sh
   git clone https://github.com/ahcm/egui-mermaid /tmp/egui-mermaid-upstream
   cd /tmp/egui-mermaid-upstream
   git fetch --tags
   git worktree add /tmp/egui-mermaid-0.1.2 egui-mermaid-0.1.2
   ```

2. Copy the new upstream `Cargo.toml`, `src/lib.rs` and `src/layout.rs` into a
   scratch copy of this directory. Preserve `publish = false`, the local
   `[features]` defaults, and the test files.

3. Re-apply the four local changes above. The vendored source is the patch
   series of record; a reviewable diff can be generated with:

   ```sh
   git diff --no-index -- /tmp/egui-mermaid-0.1.2/src vendor/egui-mermaid/src
   ```

   Resolve each hunk deliberately. In particular, keep the public signatures
   `natural_size(&Diagram) -> Option<(f32, f32)>` and
   `diagram_scaled(ui, source, scale)` stable for the app.

4. Run the crate gates from the workspace root:

   ```sh
   cargo test -p egui-mermaid --locked
   cargo test -p egui-mermaid --locked --all-features
   cargo clippy -p egui-mermaid --all-targets --locked -- -D warnings
   cargo clippy -p egui-mermaid --all-targets --locked --all-features -- -D warnings
   cargo test -p egui-mermaid --test conformance --locked
   ```

5. Update the base row above (tag, commit, release date), then rebuild the app
   and run the real Markdown/Mermaid fixtures. Do not land the rebase with a red
   `vendor-mermaid` job or a changed fallback for unsupported diagrams.

## Decision: keep the fork

For v1, Whim keeps this fork rather than depending directly on the upstream
crate. The four changes are small, app-specific, and covered by crate-local
conformance tests; upstreaming them would add coordination and release latency
to a feature the app depends on now.

- **Upstream PR status:** none opened for these four changes as of 2026-12-07.
- **Next review trigger:** an egui upgrade (0.38/0.39) or an upstream release
  that includes equivalent behavior.
- **Drop the fork only when:** upstream accepts all four changes (or equivalent
  APIs) and the app can use the published crate without local patches. Until
  then, the isolated `vendor-mermaid` CI job and `tests/conformance.rs` are the
  maintenance gate.
