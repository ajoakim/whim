# Backlog for the final v0.1.0 release

Ranked list from the readiness review on 2026-12-13. Work down the list, one
item at a time. Each item says why it matters and how to close it.

Status values: `open`, `done`, `needs a person`, `needs a decision`.

| # | Item | Status |
|---|------|--------|
| 1 | Human sign-off of the edit and search flows, plus a kill/relaunch drill | needs a person |
| 2 | Start every shipped file once, inside the release job | done |
| 3 | Protect `main` and the `v*` tags, and write a release runbook | done |
| 4 | Settle the startup and RAM numbers before the final tag | needs a decision |
| 5 | Make the idle-CPU gate reliable | done |
| 6 | macOS "Open with", or say clearly that it is missing | needs a decision |
| 7 | Let the user undo the file association | open |
| 8 | Freeze the settings and session format | open |
| 9 | Ship third-party notices, and the licence files in the macOS bundle | done |
| 10 | Make the downloads verifiable | open |
| 11 | Add a bug-report issue template | done |
| 12 | Run the 20 GB promise end to end in CI, on demand | open |
| 13 | Retire the old candidates and close the open scope | open |

## 1. Human sign-off and a recovery drill

- **Why:** Phases 4–6 pass automated tests, but every interactive check is `SKIP`.
  No real kill/relaunch test and no disk-full or permission-loss save test exists.
- **Close it with:** a person works through `docs/uat-checklist.md` on Windows,
  Linux and macOS. Then kill the app during an edit and relaunch it. Then fill a
  disk or remove write permission before a save.
- **Not done by an agent:** needs a person at a keyboard.

## 2. Start every shipped file once, inside the release job

- **Why:** the release job built six packages and started none of them.
- **Done:** `.github/workflows/release.yml` now has a smoke step. Linux x64
  unpacks the archive and opens a file under Xvfb. macOS unpacks the app and runs
  `--version`, and opens a file on the arm64 runner. Windows unpacks the zip and
  runs `--version`, and checks the version in the output. Linux arm64 is
  cross-built, so its archive is only checked for contents and name.

## 3. Protect `main` and the `v*` tags, and write a release runbook

- **Why:** `main` is not protected, and there are no tag rules or rulesets. A
  moved tag or a force-push would break the record of a published release. The
  rc.2 steps had to be rebuilt from an old commit.
- **Done:** two repository rulesets are active. `release-tags` stops a delete or
  a move of any `v*` tag. `main-protection` stops a delete or a force-push of
  `main`, and direct pushes still work. `docs/release.md` holds the runbook from
  version bump to published release.

## 4. Settle the startup and RAM numbers before the final tag

- **Why:** startup median is 292.5 ms against a 300 ms gate, and `PROJECT.md`
  still promises "~200 ms cold startup". Idle RAM is 70.1 MB against the 70 MB
  budget.
- **Close it with:** either a decision that 300 ms is the shipped target (and the
  docs say so), or work that brings startup down. Then one fresh local measure
  and a note in `docs/measurements.md`.
- **Needs a decision** before any code change.

## 5. Make the idle-CPU gate reliable

- **Why:** the rc.3 push run failed only `gate (macos-latest, glow)` with idle
  CPU 19.38 % against a 2 % budget. A re-run gave 0.35 %.
- **Done:** the Linux and macOS measure steps in `.github/workflows/ci.yml` now
  try the measure twice. A real regression fails both tries.

## 6. macOS "Open with", or say clearly that it is missing

- **Why:** on macOS Whim cannot become the default editor without an Apple
  Events hook. "First-class on all three platforms" is a stated constraint.
- **Close it with:** an Apple Events path, or one clear line in the final notes
  and the README. The hook is large work; the decision is cheap.
- **Needs a decision** first.

## 7. Let the user undo the file association

- **Why:** `src/assoc.rs` writes registry keys under `HKCU\Software\Classes` and
  has no remove or unregister function. A tester cannot cleanly undo it.
- **Close it with:** a menu item that deletes the same keys, a test on Windows,
  and a line in the notes. Linux needs the same check for the `.desktop` entry.

## 8. Freeze the settings and session format

- **Why:** `config.json` has no schema version. A later rename of a field would
  silently drop a user's settings or session.
- **Close it with:** a version field, a read path that keeps old files, and a
  test that loads a 0.1.0-era file.

## 9. Ship third-party notices, and the licence files in the macOS bundle

- **Why:** Windows and Linux packages copy `LICENSE-APACHE` and `LICENSE-MIT`.
  The macOS `.app` copies neither. No package carries notices for the bundled
  font, the syntax data or the vendored `egui-mermaid`.
- **Done:** `THIRD-PARTY-NOTICES.md` lists the bundled font and every direct
  crate with its licence. `xtask bundle-macos` now writes both licence files,
  the notices and the font licence into `Whim.app/Contents/Resources`, and a
  test checks all four. The Windows and Linux packages copy the notices and
  `OFL.txt`. The draft job fails when a package lacks `LICENSE-MIT`,
  `THIRD-PARTY-NOTICES.md` or `OFL.txt`.

## 10. Make the downloads verifiable

- **Why:** `SHA256SUMS` sits on the same page as the files, so a tampered page
  and file would agree.
- **Close it with:** GitHub build provenance for the six assets, or a signed
  checksum file with the public key in the repo.

## 11. Add a bug-report issue template

- **Why:** reports should carry the version, the OS, the file size and the view.
- **Done:** `.github/ISSUE_TEMPLATE/bug_report.yml` asks for those four, plus the
  steps, the expected result and the actual result.

## 12. Run the 20 GB promise end to end in CI, on demand

- **Why:** the 20 GiB file is a local sparse test. Nothing in CI opens one
  through the shipped path.
- **Close it with:** a `workflow_dispatch` job on `ubuntu-22.04` that makes a
  sparse 20 GiB file, opens it under Xvfb with `cargo xtask measure`, and records
  startup and first-page times.

## 13. Retire the old candidates and close the open scope

- **Why:** `v0.1.0-rc.1` is still a public pre-release, and the `v0.1.0-rc.2` tag
  now has no release page. `OPEN-06` (recents menu) and `VIEW-06` (custom syntax
  files) are still open.
- **Close it with:** delete or mark the old candidate, and name the open scope as
  after-1.0 in the notes and `STATE.md`.
