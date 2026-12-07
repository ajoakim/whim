//! Integration test target: cross-module flows that need the public `whim` library
//! surface (encoding detection + codecs + per-document open/save + file-change
//! safety). The module file lives in `tests/integration/` so the target keeps a
//! readable split as more cross-module suites are added.

#[path = "integration/encoding_tabs_safety.rs"]
mod encoding_tabs_safety;

#[path = "integration/search_replace_tail.rs"]
mod search_replace_tail;
