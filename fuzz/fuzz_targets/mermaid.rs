#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(source) = std::str::from_utf8(data) else {
        return;
    };
    let measure = |text: &str| (text.len() as f32 * 8.0, 16.0);
    let _ = egui_mermaid::layout::parse(source, &measure);
});
