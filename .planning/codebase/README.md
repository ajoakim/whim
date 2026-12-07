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
| `CONCERNS.md` | Current blocker, tech debt, bugs, security, performance, risks |

**Current blocker (2026-12-06):** the working tree does not compile — `src/lib.rs` declares `pub mod search;` but `src/search.rs` is missing (half-applied, uncommitted Phase 6 work). See `CONCERNS.md` → Known Bugs.
