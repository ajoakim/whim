# Release runbook

Use this list for every release. It is the same order that produced
`v0.1.0-rc.3`.

## 1. Prepare the code

1. `git status` must be clean and `main` level with `origin/main`.
2. Run `cargo fmt --all --check`.
3. Run `cargo clippy --all-targets -- -D warnings`.
4. Run `cargo test --workspace --locked`.
5. Run `cargo xtask check-size --max-mb 15`. The Linux build has little
   headroom, so run the Linux gate in CI before you tag.

## 2. Write the version

1. Set `version` in `Cargo.toml`.
2. Set the same version on the `whim` entry in `Cargo.lock`. `cargo build
   --locked` fails if the two do not match.
3. Add `docs/release-notes/<tag>.md`. The file name must equal the tag exactly,
   for example `docs/release-notes/v0.1.0.md` for tag `v0.1.0`. The release job
   fails without it.
4. In `README.md`, update the status block, the Distribution row, the Releases
   table and the macOS note.

## 3. Commit and tag

1. `git add -A` and commit with `release: <tag>`.
2. `git push origin main`.
3. Make an annotated tag: `git tag -a <tag> -m "Whim <tag>"`.
4. `git push origin <tag>`. This starts `.github/workflows/release.yml`.

## 4. Check the draft

1. Wait for the six build jobs and the `draft release` job to pass.
2. `gh release view <tag> --json isDraft,assets`. Expect `isDraft: true` and
   seven files: six packages and `SHA256SUMS`.
3. Check the notes on the draft page match `docs/release-notes/<tag>.md`.

## 5. Publish

1. `gh release edit <tag> --draft=false`.
2. `gh release list`. The new release must show as `Latest`.
3. If an older candidate is still listed as a draft or a pre-release, decide
   whether to keep it. `gh release delete <old-tag> --yes` removes a draft and
   keeps its tag.

## 6. After the release

1. Confirm CI passed on the same commit: `gh run list --workflow ci.yml`.
2. Note any new numbers in `docs/measurements.md`.

## What GitHub now enforces

Two repository rulesets are active:

- `release-tags`: a tag that matches `v*` cannot be deleted or moved.
- `main-protection`: `main` cannot be deleted or force-pushed. Direct pushes
  still work, so the runbook above stays simple.

If a release has to be withdrawn, delete the release first, then ask an owner to
change the ruleset.
