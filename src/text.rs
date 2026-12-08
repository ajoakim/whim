//! Segment decoding with an exact display-char -> segment-byte map (CORE-06,
//! EDIT-10, ENC-06).
//!
//! Decoding is codec-aware ([`decode_segment_with`]): UTF-8 uses
//! `slice::utf8_chunks` (never `from_utf8_lossy`) so invalid sequences and
//! control characters map cleanly to `·` while preserving exact byte offsets;
//! UTF-16 walks code units (surrogate pairs combine, lone halves render as
//! `·`); 8-bit legacy codecs decode per character with exact byte widths. The
//! piece table keeps the original bytes bit-for-bit, so display decoding never
//! mutates content — invalid bytes are *shown*, not dropped or rewritten.

use crate::encoding::Encoding;
use std::ops::Range;

pub const NON_PRINTABLE: char = '\u{00B7}';
pub const TAB_CELLS: usize = 4;

pub struct Decoded {
    pub text: String,
    /// `byte_of_char[i]` is the segment-relative byte offset of display char `i`;
    /// one extra sentinel entry at the end equals the content end (before stripped EOL).
    pub byte_of_char: Vec<u32>,
    /// Display-char index ranges rendered in `theme::muted_dim()` (controls and invalid bytes).
    pub dim: Vec<Range<usize>>,
}

impl Decoded {
    pub fn char_count(&self) -> usize {
        self.byte_of_char.len().saturating_sub(1)
    }

    pub fn byte_for_char(&self, idx: usize) -> u32 {
        let last = self.byte_of_char.len().saturating_sub(1);
        self.byte_of_char[idx.min(last)]
    }
}

/// Accumulates display text plus the char->byte map, one entry per display
/// char (tabs expand to [`TAB_CELLS`] spaces sharing one byte offset).
struct Builder {
    text: String,
    byte_of_char: Vec<u32>,
    dim: Vec<Range<usize>>,
}

impl Builder {
    fn new(cap: usize) -> Self {
        Self {
            text: String::with_capacity(cap),
            byte_of_char: Vec::with_capacity(cap + 1),
            dim: Vec::new(),
        }
    }

    /// Pushes one decoded char: tabs expand, controls render dim `·`.
    fn char(&mut self, c: char, b: u32) {
        if c == '\t' {
            for _ in 0..TAB_CELLS {
                self.text.push(' ');
                self.byte_of_char.push(b);
            }
        } else if c.is_control() {
            let ci = self.byte_of_char.len();
            self.text.push(NON_PRINTABLE);
            self.byte_of_char.push(b);
            push_dim(&mut self.dim, ci);
        } else {
            self.text.push(c);
            self.byte_of_char.push(b);
        }
    }

    /// Pushes one visible `·` for an invalid byte run or unpaired surrogate.
    fn glyph(&mut self, b: u32) {
        let ci = self.byte_of_char.len();
        self.text.push(NON_PRINTABLE);
        self.byte_of_char.push(b);
        push_dim(&mut self.dim, ci);
    }

    fn finish(mut self, end: u32) -> Decoded {
        self.byte_of_char.push(end);
        Decoded {
            text: self.text,
            byte_of_char: self.byte_of_char,
            dim: self.dim,
        }
    }
}

fn u32_of(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Decodes a segment's raw bytes into display text + char-to-byte map as UTF-8.
///
/// Strips one trailing `\n` (and a preceding `\r`), or a lone trailing `\r` when
/// `next_is_newline` is true (CRLF split across a hard break).
pub fn decode_segment(bytes: &[u8], next_is_newline: bool) -> Decoded {
    decode_segment_with(bytes, next_is_newline, Encoding::Utf8)
}

/// Decodes a segment's raw bytes with the document's codec (ENC-06).
///
/// Invalid bytes render as the visible [`NON_PRINTABLE`] glyph with a dim
/// range; the input bytes are never modified, so saving round-trips them
/// bit-for-bit. Same EOL-stripping rules as [`decode_segment`].
pub fn decode_segment_with(bytes: &[u8], next_is_newline: bool, enc: Encoding) -> Decoded {
    match enc {
        Encoding::Utf8 => decode_utf8_segment(bytes, next_is_newline),
        Encoding::Utf16Le => decode_utf16_segment(bytes, next_is_newline, true),
        Encoding::Utf16Be => decode_utf16_segment(bytes, next_is_newline, false),
        _ => decode_8bit_segment(bytes, next_is_newline, enc),
    }
}

/// Strips the trailing EOL bytes shared by the 8-bit and UTF-8 paths.
fn strip_eol(bytes: &[u8], next_is_newline: bool) -> &[u8] {
    if let Some(rest) = bytes.strip_suffix(b"\n") {
        rest.strip_suffix(b"\r").unwrap_or(rest)
    } else if next_is_newline {
        bytes.strip_suffix(b"\r").unwrap_or(bytes)
    } else {
        bytes
    }
}

fn decode_utf8_segment(bytes: &[u8], next_is_newline: bool) -> Decoded {
    let trimmed = strip_eol(bytes, next_is_newline);

    let mut b = Builder::new(trimmed.len());
    let mut byte_off = 0usize;

    for chunk in trimmed.utf8_chunks() {
        for c in chunk.valid().chars() {
            b.char(c, u32_of(byte_off));
            byte_off += c.len_utf8();
        }
        let inv = chunk.invalid();
        if !inv.is_empty() {
            b.glyph(u32_of(byte_off));
            byte_off += inv.len();
        }
    }

    b.finish(u32_of(trimmed.len()))
}

/// Reads one UTF-16 code unit at byte offset `i` (`le` selects the byte order).
fn utf16_unit(b: &[u8], i: usize, le: bool) -> u16 {
    if le {
        u16::from_le_bytes([b[i], b[i + 1]])
    } else {
        u16::from_be_bytes([b[i], b[i + 1]])
    }
}

fn decode_utf16_segment(bytes: &[u8], next_is_newline: bool, le: bool) -> Decoded {
    // Strip one trailing EOL code unit: LF always, or CR when the next
    // segment opens with a newline; a trailing CRLF pair strips both units,
    // mirroring the 8-bit path.
    let mut trimmed = bytes;
    if trimmed.len() >= 2 && utf16_unit(trimmed, trimmed.len() - 2, le) == 0x000A {
        trimmed = &trimmed[..trimmed.len() - 2];
        if trimmed.len() >= 2 && utf16_unit(trimmed, trimmed.len() - 2, le) == 0x000D {
            trimmed = &trimmed[..trimmed.len() - 2];
        }
    } else if next_is_newline
        && trimmed.len() >= 2
        && utf16_unit(trimmed, trimmed.len() - 2, le) == 0x000D
    {
        trimmed = &trimmed[..trimmed.len() - 2];
    }

    let mut b = Builder::new(trimmed.len());
    let mut i = 0usize;
    while i + 1 < trimmed.len() {
        let start = i;
        let unit = utf16_unit(trimmed, start, le);
        i += 2;
        match unit {
            0xD800..=0xDBFF => {
                // High surrogate: combine with a following low surrogate pair.
                if i + 1 < trimmed.len() {
                    let next = utf16_unit(trimmed, i, le);
                    if (0xDC00..=0xDFFF).contains(&next) {
                        i += 2;
                        let combined = 0x10000
                            + ((u32::from(unit) - 0xD800) << 10)
                            + (u32::from(next) - 0xDC00);
                        if let Some(c) = char::from_u32(combined) {
                            b.char(c, u32_of(start));
                            continue;
                        }
                    }
                }
                // Lone high surrogate: visible replacement glyph (ENC-06).
                b.glyph(u32_of(start));
            }
            0xDC00..=0xDFFF => {
                // Lone low surrogate.
                b.glyph(u32_of(start));
            }
            u => {
                // Non-surrogate units are always valid chars. U+FEFF (a BOM at
                // the head of the first segment) renders like the UTF-8 path's.
                match char::from_u32(u32::from(u)) {
                    Some(c) => b.char(c, u32_of(start)),
                    None => b.glyph(u32_of(start)),
                }
            }
        }
    }
    if i < trimmed.len() {
        // Odd trailing byte: the unpaired half of a truncated code unit.
        b.glyph(u32_of(i));
    }

    b.finish(u32_of(trimmed.len()))
}

/// Longest possible character in any 8-bit codec Whim displays (EUC-JP's
/// JIS X 0212 plane); probes never need to go deeper.
const MAX_8BIT_CHAR_BYTES: usize = 4;

fn decode_8bit_segment(bytes: &[u8], next_is_newline: bool, enc: Encoding) -> Decoded {
    let trimmed = strip_eol(bytes, next_is_newline);
    let codec = enc.encoding_rs();

    let mut b = Builder::new(trimmed.len());
    let mut pos = 0usize;
    while pos < trimmed.len() {
        if trimmed[pos].is_ascii() {
            // Fast path: ASCII (including controls, which `Builder::char`
            // dims) is always one byte in every 8-bit codec.
            // SAFETY-free: < 0x80 is a valid char in all these codecs.
            b.char(char::from(trimmed[pos]), u32_of(pos));
            pos += 1;
            continue;
        }
        // Multi-byte candidate: the shortest length that decodes to exactly
        // one char without errors. These codecs are stateless and their lead
        // bytes never double as valid single-byte chars, so the first hit is
        // the codec's own interpretation.
        let mut hit = None;
        for len in 1..=MAX_8BIT_CHAR_BYTES.min(trimmed.len() - pos) {
            let (cow, had_errors) = codec.decode_without_bom_handling(&trimmed[pos..pos + len]);
            if !had_errors && cow.chars().count() == 1 {
                hit = Some((cow.into_owned(), len));
                break;
            }
        }
        match hit {
            Some((s, len)) => {
                if let Some(c) = s.chars().next() {
                    b.char(c, u32_of(pos));
                } else {
                    b.glyph(u32_of(pos));
                }
                pos += len;
            }
            // Rejected byte: one visible glyph per byte, so the dim range
            // covers every invalid byte and hit-testing stays monotone.
            None => {
                b.glyph(u32_of(pos));
                pos += 1;
            }
        }
    }

    b.finish(u32_of(trimmed.len()))
}

fn push_dim(dim: &mut Vec<Range<usize>>, idx: usize) {
    if let Some(last) = dim.last_mut()
        && last.end == idx
    {
        last.end = idx + 1;
        return;
    }
    dim.push(idx..idx + 1);
}

/// Inverse lookup: display-char index containing segment-relative byte `rel`.
///
/// Offsets inside a tab's expansion map to its first space; offsets at or past the
/// content end return `d.char_count()`.
pub fn char_for_byte(d: &Decoded, rel: u32) -> usize {
    let count = d.char_count();
    if count == 0 {
        return 0;
    }
    if rel >= d.byte_of_char[count] {
        return count;
    }
    // First index where byte_of_char[i] > rel, then step back to the first char sharing
    // the previous byte offset (handles multi-space tabs).
    let upper = d.byte_of_char[..count].partition_point(|&b| b <= rel);
    let mut idx = upper.saturating_sub(1);
    let target_b = d.byte_of_char[idx];
    while idx > 0 && d.byte_of_char[idx - 1] == target_b {
        idx -= 1;
    }
    idx
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{XorShift, fixtures};

    #[test]
    fn ascii() {
        let d = decode_segment(b"ab\n", false);
        assert_eq!(d.text, "ab");
        assert_eq!(d.byte_of_char, vec![0, 1, 2]);
        assert!(d.dim.is_empty());
        assert_eq!(d.char_count(), 2);
        assert_eq!(d.byte_for_char(99), 2);
    }

    #[test]
    fn crlf() {
        let d = decode_segment(b"ab\r\n", false);
        assert_eq!(d.text, "ab");
        assert_eq!(d.byte_of_char, vec![0, 1, 2]);

        let split = decode_segment(b"ab\r", true);
        assert_eq!(split.text, "ab");
        assert_eq!(split.byte_of_char, vec![0, 1, 2]);

        let keep = decode_segment(b"ab\r", false);
        assert_eq!(keep.text, "ab\u{00B7}");
    }

    #[test]
    fn tab() {
        let d = decode_segment(b"a\tb", false);
        assert_eq!(d.text, "a    b");
        assert_eq!(d.byte_of_char, vec![0, 1, 1, 1, 1, 2, 3]);
        assert_eq!(char_for_byte(&d, 1), 1);
    }

    #[test]
    fn controls() {
        let d = decode_segment(b"\x01x\x7F", false);
        assert_eq!(d.text, "\u{00B7}x\u{00B7}");
        assert_eq!(d.dim, vec![0..1, 2..3]);
    }

    #[test]
    fn invalid() {
        let d = decode_segment(b"ok \xFF\xFE z", false);
        assert_eq!(d.text, "ok \u{00B7}\u{00B7} z");
        assert_eq!(d.byte_of_char[3], 3);
        assert_eq!(d.byte_of_char[4], 4);
        assert_eq!(d.dim, vec![3..5]);
    }

    #[test]
    fn multibyte() {
        let d = decode_segment("é日".as_bytes(), false);
        assert_eq!(d.text, "é日");
        assert_eq!(d.byte_of_char, vec![0, 2, 5]);
        assert_eq!(char_for_byte(&d, 0), 0);
        assert_eq!(char_for_byte(&d, 1), 0);
        assert_eq!(char_for_byte(&d, 2), 1);
        assert_eq!(char_for_byte(&d, 4), 1);
        assert_eq!(char_for_byte(&d, 5), 2);
    }

    #[test]
    fn map_monotone() {
        let mut rng = XorShift::new(321);
        for _ in 0..200 {
            let len = rng.below(512) as usize;
            let bytes = fixtures::random_text(&mut rng, len, 0);
            let d = decode_segment(&bytes, false);
            assert_eq!(d.byte_of_char.len(), d.text.chars().count() + 1);
            for w in d.byte_of_char.windows(2) {
                assert!(w[0] <= w[1]);
            }
        }
    }

    // ---- 05-01: codec-aware decoding (ENC-06) ----

    fn le(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
    }

    fn be(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(|u| u.to_be_bytes()).collect()
    }

    #[test]
    fn utf16_basic_and_eol_strip() {
        // Mid-segment LF is a control char: visible dim glyph, bytes kept.
        let d = decode_segment_with(&le("A\n日"), false, Encoding::Utf16Le);
        assert_eq!(d.text, "A\u{00B7}日");
        assert_eq!(d.byte_of_char, vec![0, 2, 4, 6]);
        assert_eq!(d.dim, vec![1..2]);

        // A trailing LF code unit is stripped (sentinel == trimmed length).
        let d = decode_segment_with(&le("ab\n"), false, Encoding::Utf16Le);
        assert_eq!(d.text, "ab");
        assert_eq!(d.byte_of_char, vec![0, 2, 4]);
        assert_eq!(*d.byte_of_char.last().unwrap(), 4);

        // CRLF pair strips both units.
        let d = decode_segment_with(&le("ab\r\n"), false, Encoding::Utf16Le);
        assert_eq!(d.text, "ab");
        assert_eq!(d.byte_of_char, vec![0, 2, 4]);

        // Lone trailing CR is kept unless next_is_newline.
        let split = decode_segment_with(&le("ab\r"), true, Encoding::Utf16Le);
        assert_eq!(split.text, "ab");
        let keep = decode_segment_with(&le("ab\r"), false, Encoding::Utf16Le);
        assert_eq!(keep.text, "ab\u{00B7}");

        // BE mirrors LE.
        let d = decode_segment_with(&be("A\n日"), false, Encoding::Utf16Be);
        assert_eq!(d.text, "A\u{00B7}日");
        assert_eq!(d.byte_of_char, vec![0, 2, 4, 6]);
    }

    #[test]
    fn utf16_astral_pair() {
        // U+1F600 is a surrogate pair: one display char over 4 bytes.
        let s = "a\u{1F600}b";
        let d = decode_segment_with(&le(s), false, Encoding::Utf16Le);
        assert_eq!(d.text, s);
        assert_eq!(d.byte_of_char, vec![0, 2, 6, 8]);
        let d2 = decode_segment_with(&be(s), false, Encoding::Utf16Be);
        assert_eq!(d2.text, s);
        assert_eq!(d2.byte_of_char, vec![0, 2, 6, 8]);
    }

    #[test]
    fn utf16_lone_surrogate_is_visible() {
        // A lone high surrogate renders as the dim `·` glyph, bytes preserved.
        let mut bytes = le("x");
        let lone_high: u16 = 0xD83D;
        bytes.extend_from_slice(&lone_high.to_le_bytes());
        bytes.extend_from_slice(&le("y"));
        let d = decode_segment_with(&bytes, false, Encoding::Utf16Le);
        assert_eq!(d.text, "x\u{00B7}y");
        assert_eq!(d.dim, vec![1..2]);
        assert_eq!(d.byte_of_char, vec![0, 2, 4, 6]);

        // Odd trailing byte (truncated code unit) also renders visibly.
        let odd = vec![0x41, 0x00, 0x42]; // "A\0" + dangling 0x42
        let d = decode_segment_with(&odd, false, Encoding::Utf16Le);
        assert_eq!(d.text, "A\u{00B7}");
        assert!(!d.dim.is_empty());
    }

    #[test]
    fn shiftjis_segment_round_trip() {
        let text = "日本語abc";
        let bytes = Encoding::ShiftJis.encoding_rs().encode(text).0.into_owned();
        let d = decode_segment_with(&bytes, false, Encoding::ShiftJis);
        assert_eq!(d.text, text);
        // Shift-JIS BMP chars are 2 bytes each: the map steps by 2 per char.
        assert_eq!(d.byte_of_char, vec![0, 2, 4, 6, 7, 8, 9]);
        assert_eq!(char_for_byte(&d, 3), 1);
        assert_eq!(char_for_byte(&d, 6), 3);
    }

    #[test]
    fn latin1_invalid_byte_renders_visible() {
        // windows-1252 maps every byte, but 0x81 is a C1 control: it must
        // render as the dim `·` glyph and keep its byte offset (ENC-06).
        let d = decode_segment_with(b"ok \x81 z", false, Encoding::Latin1);
        assert_eq!(d.text, "ok \u{00B7} z");
        assert_eq!(d.dim, vec![3..4]);
        assert_eq!(d.byte_of_char[3], 3);
        assert_eq!(d.byte_of_char[4], 4);

        // A byte rejected by a multi-byte codec (0xFF is invalid in Shift-JIS)
        // renders visibly too, one glyph per byte.
        let d = decode_segment_with(b"a\xFF\xFFb", false, Encoding::ShiftJis);
        assert_eq!(d.text, "a\u{00B7}\u{00B7}b");
        assert_eq!(d.dim, vec![1..3]);
    }

    #[test]
    fn map_invariants_per_codec() {
        // Property: for random byte segments, char_count == byte_of_char.len()-1
        // and byte_of_char is monotone, for every codec.
        let mut rng = XorShift::new(777);
        for enc in Encoding::ALL {
            for _ in 0..100 {
                let len = rng.below(256) as usize;
                let bytes = fixtures::random_text(&mut rng, len, 0);
                let d = decode_segment_with(&bytes, false, enc);
                assert_eq!(
                    d.byte_of_char.len(),
                    d.text.chars().count() + 1,
                    "codec {enc:?}"
                );
                for w in d.byte_of_char.windows(2) {
                    assert!(w[0] <= w[1], "codec {enc:?}");
                }
                // Every dim range points at a NON_PRINTABLE glyph.
                for r in &d.dim {
                    assert_eq!(d.text.chars().nth(r.start), Some(NON_PRINTABLE));
                }
            }
        }
    }
}
