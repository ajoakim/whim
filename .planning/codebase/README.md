# Codebase Analysis

**Generated:** 2026-12-06 by the GSD codebase mapper.

**Scope:** a bare `/gsd` was interpreted as a full-repository mapping across all four focus areas: tech, arch, quality and concerns (this repository has no existing `.planning/codebase/` docs).

| Document | Answers |
|----------|---------|
| `STACK.md` | Languages, runtime, dependencies, build config, platform requirements |
| `INTEGRATIONS.md` | External services, storage, CI/CD, OS-level integration |
| `ARCHITECTURE.md` | Layers, data flows, state, abstractions, entry points, error handling |
| `STRUCTURE.md` | Directory layout, key file locations, where to add code |
| `CONVENTIONS.md` | Naming, style, imports, errors, comments, module design |
| `TESTING.md` | Framework, test layout, patterns, CI matrix, gaps |
| `CONCERNS.md` | Current risks, tech debt, bugs, security, performance |

**Current status (2026-12-07):** the workspace builds and tests pass. `src/search.rs` and `src/replace.rs` are committed; the Phase 6 search/replace engines are not yet wired into the UI, and tail mode is pending. See `CONCERNS.md` for current gaps.
