# Phase 6: Search, Replace & Tail — Discussion Log

**Date:** 2026-12-05
**Mode:** Autonomous (`gsd-autonomous`, no interactive pause)
**Directive:** The user explicitly asked to run the autonomous build without pausing. Preference questions were therefore resolved to defaults consistent with the existing product (minimal UI, per-tab state, huge-file safety) and are recorded here for review.

## Decided autonomously (reversible technical)

| Area | Question | Decision | Why it is cheap to undo |
|------|----------|----------|-------------------------|
| Engine | Which matcher | `regex::bytes` + `memchr::memmem` literal fast path | Internal module; swap behind one API |
| Chunking | Chunk/overlap size | 1–8 MiB, overlap ≤ 64 KiB | Tuning constant |
| Encoding | Raw bytes vs decoded text | Search decoded UTF-8 with offset map | Engine boundary; can add raw-byte mode later |
| Results | Storage model | Virtualized `Vec<Match>` with cap | UI detail |
| Replace | Undo granularity | One transaction per Replace All | Undo API already supports transactions |
| Tail | Poll interval | 250 ms | Constant |
| State | Scope | Per tab, not persisted | State placement |

## Preference questions resolved to product defaults

| Area | Question | Chosen default | Alternative(s) considered |
|------|----------|----------------|---------------------------|
| Search UI | Where do find/replace and results live? | Bottom panel, collapsible, `Ctrl+F`/`Ctrl+H`; no modal dialog | Floating dialog (Notepad++ style); top inline bar only |
| Results cap | What happens with millions of matches? | Store 50,000 rows, keep counting, show “50,000+ — refine” | Unlimited list (memory risk); hard stop at cap |
| Tail | Editing while tailing? | Read-only follow mode; editing/save/replace disabled with a notice | Allow editing while following |
| Tail | Auto-scroll rule | Follow only when already at bottom; scrolling up pauses and shows a Follow chip | Always snap to bottom |
| Scope | Single file or multi-file search? | Active document only; each tab keeps its own search state | Folder-wide / all-tabs search |
| Regex | Dialect | Rust `regex` (no backrefs/look-around), with a clear error | `fancy-regex` (extra dependency) |

## Open items handed to the planner

- Confirm `PieceTable` has a batch/transaction API suitable for one-undo Replace All; if not, add one in the replace plan.
- Confirm the streaming `encoding_rs` decoder can produce a byte-offset map without buffering the whole file.
- Decide whether the results panel lives under the editor as a bottom `Panel` and how it interacts with the existing banner `Panel::top` and status bar.
- Tail mode must coordinate with Phase 5 external-change handling: truncation stops tail instead of triggering a reload banner loop.

## User overrides

None. Edit `06-CONTEXT.md` before planning to change any decision.
