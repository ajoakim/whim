# Phase 8 Summary: OS Integration, Preferences & Release

**Status:** not started.

## Planned scope

- **Release artifacts first (Plan 3 thin slice):** tag-triggered Windows x64 zip and Linux x64 tar.gz (binary, `.desktop`, icons, licenses), plus the existing macOS `.app` zip and SHA-256 sums; clean-machine launch checks.
- **Single instance / forwarding:** user-scoped named pipe on Windows and `$XDG_RUNTIME_DIR` socket on Unix with peer checks; second launch forwards validated paths into the running window and exits.
- **Default-app behavior:** Windows `HKCU\Software\Classes` ProgId, Linux `.desktop` MimeType/Exec, macOS `CFBundleDocumentTypes` + Apple Events (riskiest, split from artifact work).
- **Recents/session:** bounded recent paths and last-session tabs/scroll/caret; explicit user action and no content storage.
- **Preferences:** light/dark/OS theme, editor font and size, zoom.
- **Final footprint audit:** Windows/Linux portable binaries under ~15 MiB, macOS unsigned `.app`; preserve the no-network/no-telemetry posture.

## Requirements

OPEN-04, OPEN-05, OPEN-06, OPEN-07, UI-02, UI-03 and PERF-03 remain pending. OPEN-03 (CLI `whim <file>`) is implemented and evidenced, but no Windows/Linux release artifact exists. There is no implementation work or verification evidence for this phase yet.
