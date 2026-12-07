# Phase 5 Summary: Encoding, Tabs & File-Change Safety

**Status:** automated complete 2026-12-05; **manual GUI UAT pending**.

## Delivered

- Encoding detection BOM → strict UTF-8 → `chardetng` → Latin-1, with status-bar labels and EOL detection (LF/CRLF/CR/Mixed).
- Codec-aware decoding and editing for UTF-8, UTF-16 LE/BE and legacy Shift-JIS/GBK/Big5/EUC; invalid bytes render visibly and round-trip unchanged.
- Streaming Convert & Save for encoding and EOL changes, with progress/cancel. A saved-default encoding preference is written, but the open pipeline does not read it yet (see Known gaps).
- Multi-file tabs with dirty indicators, Ctrl+T/Ctrl+W, native Save/Don't Save/Cancel close prompts, and recovery opening into tabs.
- Metadata-only external-change polling, the Reload/Keep editing/Ignore banner, save-conflict interception, and crash-free truncated/deleted-file handling.

## Verification

`05-VERIFICATION.md` records 245 unit tests + 16 cross-module integration tests passing, clippy/fmt clean, size **6.40 MB** (6,711,808 B, pre-Parquet), startup median **241.9 ms**, idle CPU **0.00 %**, and settled idle footprint **70.4/72.3 MB** — 0.6–3.3 % over the 70 MB budget and documented as toolkit/driver drift.

Manual GUI checks (status-bar dropdowns, native dialogs, 50-tab stress, huge-file responsiveness, save-conflict flows) are recorded as `[~] SKIP` because the verifier could not drive a desktop session. Phase 5 is not fully signed off until a human runs that checklist.

## Requirements

ENC-01, ENC-03, ENC-04, ENC-05, ENC-06, OPEN-01, SAVE-06 and SAVE-07 are delivered and evidenced. **ENC-02 is partial:** Convert & Save ships, but in-place Re-interpret is not implemented; the requirement stays open and is recorded as a known gap.
