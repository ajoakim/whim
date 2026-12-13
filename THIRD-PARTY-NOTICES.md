# Third-party notices

Whim itself is licensed under **MIT OR Apache-2.0**. The full texts are in
`LICENSE-MIT` and `LICENSE-APACHE`.

## Bundled font

**JetBrains Mono**, Regular weight.

- Copyright 2020 The JetBrains Mono Project Authors
  (https://github.com/JetBrains/JetBrainsMono).
- Licensed under the **SIL Open Font License, Version 1.1**. The full text is in
  `OFL.txt`, and it ships next to the font in every package.

## Rust crates

Whim uses these crates directly. The versions are pinned in `Cargo.lock`, and
every crate keeps its own licence text in its source package.

| Crate | Licence |
|-------|---------|
| arboard | MIT OR Apache-2.0 |
| bytes | MIT |
| chardetng | Apache-2.0 OR MIT |
| eframe | MIT OR Apache-2.0 |
| egui-mermaid (vendored in `vendor/egui-mermaid`) | MIT OR Apache-2.0 |
| egui_extras | MIT OR Apache-2.0 |
| egui_system_font_provider | MIT OR Apache-2.0 |
| encoding_rs | (Apache-2.0 OR MIT) AND BSD-3-Clause |
| lexopt | MIT |
| libc | MIT OR Apache-2.0 |
| memchr | Unlicense OR MIT |
| parquet | Apache-2.0 |
| pulldown-cmark | MIT |
| raw-window-handle | MIT OR Apache-2.0 OR Zlib |
| regex | MIT OR Apache-2.0 |
| rfd | MIT |
| syntect | MIT |
| windows-sys | MIT OR Apache-2.0 |
| winreg | MIT |
| winresource | MIT |

Transitive dependencies are listed with their versions in `Cargo.lock`. That
file names every crate the binary is built from.

## Syntax definitions and themes

Syntax highlighting uses `syntect` with its default syntax set. That set
collects syntax definitions from the Sublime Text and TextMate communities, and
each definition keeps the licence of the project it came from.
