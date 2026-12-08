//! Visible-viewport decorations: occurrences of the selected text and the
//! bracket pair at the caret.
//!
//! Both are computed from the segments the text view already decoded, so they
//! never read the file themselves: a 20 GiB log costs the same as a 2 KiB note.
//! All ranges are absolute file offsets. A pair whose partner lies outside the
//! visible segment is simply not highlighted (the scan is bounded, never a
//! whole-file search).

use crate::text::{self, Decoded};
use std::ops::Range;

/// Longer selections are not highlighted: they are rarely a token, and every
/// byte of the viewport would become a match.
pub const MAX_QUERY_BYTES: u64 = 256;

/// Upper bound on occurrence marks handed to the painter.
pub const MAX_OCCURRENCES: usize = 500;

const BRACKETS: [(u8, u8); 3] = [(b'(', b')'), (b'[', b']'), (b'{', b'}')];

/// One decoded segment of the visible viewport, in file order.
pub struct SegmentView<'a> {
    pub start: u64,
    pub end: u64,
    pub decoded: &'a Decoded,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Decorations {
    /// Every visible occurrence of the selected text (including the selection
    /// itself).
    pub occurrences: Vec<Range<u64>>,
    /// The bracket under or just behind the caret plus its partner, when both
    /// are inside the same visible segment.
    pub brackets: Vec<Range<u64>>,
}

/// Computes both decoration sets for the current selection and caret.
pub fn decorations(segments: &[SegmentView<'_>], selection: Range<u64>, caret: u64) -> Decorations {
    let mut out = Decorations::default();
    if let Some(needle) = selection_needle(segments, &selection) {
        for seg in segments {
            if out.occurrences.len() >= MAX_OCCURRENCES {
                break;
            }
            occurrences_in(seg, &needle, &mut out.occurrences);
        }
    }
    if let Some((open, close)) =
        segment_at(segments, caret).and_then(|seg| matching_brackets(seg, caret))
    {
        out.brackets = vec![open, close];
    }
    out
}

/// The selected text as displayed, if the selection lies inside one visible
/// segment and is short enough to be a token.
fn selection_needle(segments: &[SegmentView<'_>], selection: &Range<u64>) -> Option<String> {
    if selection.start >= selection.end || selection.end - selection.start > MAX_QUERY_BYTES {
        return None;
    }
    let seg = segments
        .iter()
        .find(|seg| selection.start >= seg.start && selection.end <= seg.end)?;
    let decoded = seg.decoded;
    let content = u64::from(*decoded.byte_of_char.last()?);
    let rel_s = (selection.start - seg.start).min(content);
    let rel_e = (selection.end - seg.start).min(content);
    let c_start = text::char_for_byte(decoded, u32::try_from(rel_s).ok()?);
    let c_end = text::char_for_byte(decoded, u32::try_from(rel_e).ok()?);
    if c_end <= c_start {
        return None;
    }
    let text = decoded.text.as_str();
    let needle = &text[display_byte_of_char(text, c_start)..display_byte_of_char(text, c_end)];
    // A whitespace-only selection would tint every gap in the viewport.
    if needle.trim().is_empty() {
        return None;
    }
    Some(needle.to_owned())
}

fn occurrences_in(seg: &SegmentView<'_>, needle: &str, out: &mut Vec<Range<u64>>) {
    let room = MAX_OCCURRENCES.saturating_sub(out.len());
    if room == 0 || needle.is_empty() {
        return;
    }
    let text = seg.decoded.text.as_str();
    let hits: Vec<(usize, usize)> = memchr::memmem::find_iter(text.as_bytes(), needle.as_bytes())
        .take(room)
        .map(|s| (s, s + needle.len()))
        .collect();
    out.extend(display_to_source(seg, text, &hits));
}

/// Maps display-text byte ranges to absolute file offsets, walking the text
/// once no matter how many ranges there are.
fn display_to_source(
    seg: &SegmentView<'_>,
    text: &str,
    ranges: &[(usize, usize)],
) -> Vec<Range<u64>> {
    let mut out = Vec::with_capacity(ranges.len());
    let mut bytes = text
        .char_indices()
        .map(|(b, _)| b)
        .chain(std::iter::once(text.len()));
    let mut next_byte = bytes.next().unwrap_or(0);
    let mut chars = 0usize;
    for &(start, end) in ranges {
        while next_byte < start {
            chars += 1;
            next_byte = bytes.next().unwrap_or(text.len());
        }
        let c_start = chars;
        while next_byte < end {
            chars += 1;
            next_byte = bytes.next().unwrap_or(text.len());
        }
        let c_end = chars;
        out.push(
            seg.start + u64::from(seg.decoded.byte_for_char(c_start))
                ..seg.start + u64::from(seg.decoded.byte_for_char(c_end)),
        );
    }
    out
}

fn segment_at<'a>(segments: &'a [SegmentView<'a>], caret: u64) -> Option<&'a SegmentView<'a>> {
    // `end` is past the segment's newline, so a caret there is already on the
    // next line; only the final segment can own a caret at its end.
    segments
        .iter()
        .find(|seg| caret >= seg.start && caret < seg.end)
        .or_else(|| segments.last().filter(|seg| caret == seg.end))
}

/// Finds the bracket under the caret (or immediately before it) and its
/// partner, scanning at most one decoded segment.
fn matching_brackets(seg: &SegmentView<'_>, caret: u64) -> Option<(Range<u64>, Range<u64>)> {
    let decoded = seg.decoded;
    let text = decoded.text.as_str();
    let content = u64::from(*decoded.byte_of_char.last()?);
    let rel = caret.saturating_sub(seg.start).min(content);
    let caret_char = text::char_for_byte(decoded, u32::try_from(rel).ok()?);
    let chars = decoded.char_count();

    let mut probes = [None, None];
    if caret_char < chars {
        probes[0] = Some(display_byte_of_char(text, caret_char));
    }
    if caret_char > 0 {
        probes[1] = Some(display_byte_of_char(text, caret_char - 1));
    }

    let bytes = text.as_bytes();
    for pos in probes.into_iter().flatten() {
        let Some(&byte) = bytes.get(pos) else {
            continue;
        };
        let Some((open, close, opens_forward)) = bracket_pair(byte) else {
            continue;
        };

        // Nesting of other bracket kinds is tracked too, so `([)]` still pairs
        // the outer glyphs instead of stopping at `)` inside `[]`.
        let partner = if opens_forward {
            let mut stack = vec![open];
            let mut found = None;
            for (i, &b) in bytes[pos + 1..].iter().enumerate() {
                if let Some((o, _, is_open)) = bracket_pair(b) {
                    if is_open {
                        stack.push(o);
                    } else if stack.last() == Some(&o) {
                        stack.pop();
                        if stack.is_empty() {
                            found = Some(pos + 1 + i);
                            break;
                        }
                    }
                }
            }
            found
        } else {
            let mut stack = vec![close];
            let mut found = None;
            for i in (0..pos).rev() {
                if let Some((_, c, is_open)) = bracket_pair(bytes[i]) {
                    if !is_open {
                        stack.push(c);
                    } else if stack.last() == Some(&c) {
                        stack.pop();
                        if stack.is_empty() {
                            found = Some(i);
                            break;
                        }
                    }
                }
            }
            found
        };

        if let Some(partner) = partner {
            return Some((
                source_range(seg, text, pos.min(partner)),
                source_range(seg, text, pos.max(partner)),
            ));
        }
    }
    None
}

/// `(open, close, opens_forward)` for an ASCII bracket glyph.
fn bracket_pair(byte: u8) -> Option<(u8, u8, bool)> {
    BRACKETS.iter().find_map(|&(open, close)| {
        if byte == open {
            Some((open, close, true))
        } else if byte == close {
            Some((open, close, false))
        } else {
            None
        }
    })
}

/// Absolute offset range of the single ASCII glyph at display byte `at`.
fn source_range(seg: &SegmentView<'_>, text: &str, at: usize) -> Range<u64> {
    let c = text[..at].chars().count();
    let decoded = seg.decoded;
    seg.start + u64::from(decoded.byte_for_char(c))
        ..seg.start + u64::from(decoded.byte_for_char(c + 1))
}

fn display_byte_of_char(text: &str, idx: usize) -> usize {
    text.char_indices()
        .nth(idx)
        .map(|(b, _)| b)
        .unwrap_or(text.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::decode_segment;

    fn decorations_for(bytes: &[u8], selection: Range<u64>, caret: u64) -> Decorations {
        let decoded = decode_segment(bytes, false);
        let seg = SegmentView {
            start: 0,
            end: bytes.len() as u64,
            decoded: &decoded,
        };
        decorations(&[seg], selection, caret)
    }

    #[test]
    fn occurrences_of_the_selected_word() {
        let d = decorations_for(b"foo bar foo baz foo", 0..3, 3);
        assert_eq!(d.occurrences, vec![0..3, 8..11, 16..19]);
        assert!(d.brackets.is_empty());
    }

    #[test]
    fn occurrences_map_utf8_and_tabs_back_to_source_offsets() {
        let text = "héllo héllo";
        let bytes = text.as_bytes();
        // "héllo" is 6 bytes; the second occurrence starts at byte 7.
        let d = decorations_for(bytes, 0..6, 0);
        assert_eq!(d.occurrences, vec![0..6, 7..13]);

        // A tab selection expands on screen but maps back to its source bytes.
        let d = decorations_for(b"a\tb a\tb", 0..3, 0);
        assert_eq!(d.occurrences, vec![0..3, 4..7]);
    }

    #[test]
    fn whitespace_and_long_selections_are_not_highlighted() {
        assert!(
            decorations_for(b"a   b   c", 1..4, 1)
                .occurrences
                .is_empty()
        );
        let long = vec![b'x'; (MAX_QUERY_BYTES + 1) as usize];
        assert!(
            decorations_for(&long, 0..MAX_QUERY_BYTES + 1, 0)
                .occurrences
                .is_empty()
        );
    }

    #[test]
    fn selection_spanning_segments_is_not_highlighted() {
        let first = decode_segment(b"foo\n", false);
        let second = decode_segment(b"bar\n", false);
        let segs = [
            SegmentView {
                start: 0,
                end: 4,
                decoded: &first,
            },
            SegmentView {
                start: 4,
                end: 8,
                decoded: &second,
            },
        ];
        assert!(decorations(&segs, 0..6, 1).occurrences.is_empty());
    }

    #[test]
    fn bracket_pair_under_and_behind_the_caret() {
        // f ( a [ b ] { c } )
        let data = b"f(a[b]{c})";
        assert_eq!(decorations_for(data, 1..1, 1).brackets, vec![1..2, 9..10]);
        // Just after '(': the char before the caret wins.
        assert_eq!(decorations_for(data, 2..2, 2).brackets, vec![1..2, 9..10]);
        // On a nested closing bracket, the scan runs backwards.
        assert_eq!(decorations_for(data, 5..5, 5).brackets, vec![3..4, 5..6]);
        assert_eq!(decorations_for(data, 8..8, 8).brackets, vec![6..7, 8..9]);
    }

    #[test]
    fn no_brackets_when_unbalanced_or_absent() {
        assert!(decorations_for(b"(a", 0..0, 0).brackets.is_empty());
        assert!(decorations_for(b"ab", 1..1, 1).brackets.is_empty());
        assert!(decorations_for(b"a)", 1..1, 1).brackets.is_empty());
    }

    #[test]
    fn caret_at_a_segment_boundary_uses_the_next_line() {
        let first = decode_segment(b"a(b)\n", false);
        let second = decode_segment(b"c\n", false);
        let segs = [
            SegmentView {
                start: 0,
                end: 5,
                decoded: &first,
            },
            SegmentView {
                start: 5,
                end: 7,
                decoded: &second,
            },
        ];
        // Offset 5 is the start of "c", not the ')' on the previous line.
        assert!(decorations(&segs, 5..5, 5).brackets.is_empty());
    }

    #[test]
    fn bracket_scan_ignores_other_bracket_kinds() {
        // The ')' inside the square brackets must not close the paren scan.
        assert_eq!(
            decorations_for(b"([)] )", 0..0, 0).brackets,
            vec![0..1, 5..6]
        );
    }

    #[test]
    fn selection_needle_is_clamped_to_the_segment_content() {
        let decoded = decode_segment(b"alpha\n", false);
        let seg = SegmentView {
            start: 0,
            end: 6,
            decoded: &decoded,
        };
        // Triple-click style selection including the newline.
        let d = decorations(&[seg], 0..6, 5);
        assert_eq!(d.occurrences, vec![0..5]);
    }
}
