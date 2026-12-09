//! Visible-viewport decorations: occurrences of the selected text and the
//! bracket pair at the caret.
//!
//! Both are computed from the segments the text view already decoded, so they
//! never read the file themselves: a 20 GiB log costs the same as a 2 KiB note.
//! All ranges are absolute file offsets. A pair whose partner lies outside the
//! visible viewport is simply not highlighted (the scan is bounded by what the
//! view has already decoded, never a whole-file search). Occurrences and bracket
//! pairs may cross a hard-split boundary: the segment cap cut one long line and
//! put no newline between the two halves.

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
    /// itself), with matches that cross a hard-split segment boundary included.
    pub occurrences: Vec<Range<u64>>,
    /// The bracket under or just behind the caret plus its partner, when both
    /// are inside the visible viewport.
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
        for pair in segments.windows(2) {
            if out.occurrences.len() >= MAX_OCCURRENCES {
                break;
            }
            if hard_split(&pair[0], &pair[1]) {
                occurrences_across_split(&pair[0], &pair[1], &needle, &mut out.occurrences);
            }
        }
        // Segment scans append in order, but the split matches arrive after
        // them; the painter binary-searches, so restore range order.
        out.occurrences.sort_by_key(|r| r.start);
    }
    if let Some((open, close)) = matching_brackets(segments, caret) {
        out.brackets = vec![open, close];
    }
    out
}

/// The selected text as displayed, if the selection lies inside the visible
/// viewport and is short enough to be a token. Selections may cross a hard-split
/// segment boundary, but not a line break.
fn selection_needle(segments: &[SegmentView<'_>], selection: &Range<u64>) -> Option<String> {
    if selection.start >= selection.end || selection.end - selection.start > MAX_QUERY_BYTES {
        return None;
    }
    let first = segments
        .iter()
        .position(|seg| selection.start >= seg.start && selection.start < seg.end)?;
    let mut needle = String::new();
    let mut cursor = selection.start;
    let mut prev: Option<&SegmentView<'_>> = None;
    for seg in &segments[first..] {
        if cursor >= selection.end {
            break;
        }
        if let Some(prev) = prev
            && !hard_split(prev, seg)
        {
            return None;
        }
        let decoded = seg.decoded;
        let content = u64::from(*decoded.byte_of_char.last()?);
        let rel_s = (cursor - seg.start).min(content);
        let rel_e = (selection.end.min(seg.end) - seg.start).min(content);
        let c_start = text::char_for_byte(decoded, u32::try_from(rel_s).ok()?);
        let c_end = text::char_for_byte(decoded, u32::try_from(rel_e).ok()?);
        let text = decoded.text.as_str();
        needle.push_str(
            &text[display_byte_of_char(text, c_start)..display_byte_of_char(text, c_end)],
        );
        cursor = selection.end.min(seg.end);
        prev = Some(seg);
    }
    if cursor < selection.end {
        // The selection continues past the decoded viewport.
        return None;
    }
    // A whitespace-only selection would tint every gap in the viewport.
    if needle.trim().is_empty() {
        return None;
    }
    Some(needle)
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

#[derive(Clone, Copy)]
struct BracketMark {
    start: u64,
    end: u64,
    open: u8,
    close: u8,
    opens_forward: bool,
    /// Segment and decoded display-byte position, used to keep scanning from
    /// exactly this glyph without rebuilding a viewport-wide bracket list.
    segment: usize,
    pos: usize,
}

/// True when `next` continues `prev` on the same logical line: the segment cap
/// cut one long line, so there is no newline between them.
fn hard_split(prev: &SegmentView<'_>, next: &SegmentView<'_>) -> bool {
    let Some(&content) = prev.decoded.byte_of_char.last() else {
        return false;
    };
    prev.end == next.start
        && prev.decoded.char_count() > 0
        && prev.end.saturating_sub(prev.start) == u64::from(content)
}

/// Largest char boundary in `text` at or below `at`.
fn floor_char_boundary(text: &str, mut at: usize) -> usize {
    if at >= text.len() {
        return text.len();
    }
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Absolute source offset of the display byte `pos` inside `seg`.
fn source_offset(seg: &SegmentView<'_>, pos: usize) -> u64 {
    let text = seg.decoded.text.as_str();
    let char_index = text[..pos].chars().count();
    seg.start + u64::from(seg.decoded.byte_for_char(char_index))
}

/// Finds matches of `needle` that straddle a hard-split boundary, which the
/// per-segment scans cannot see.
fn occurrences_across_split(
    prev: &SegmentView<'_>,
    next: &SegmentView<'_>,
    needle: &str,
    out: &mut Vec<Range<u64>>,
) {
    let room = MAX_OCCURRENCES.saturating_sub(out.len());
    if room == 0 || needle.len() < 2 {
        return;
    }
    let prev_text = prev.decoded.text.as_str();
    let next_text = next.decoded.text.as_str();
    // A crossing match starts within `needle.len() - 1` bytes of the previous
    // end and ends at most that far into the next segment, so only those two
    // slices are searched.
    let tail_from =
        floor_char_boundary(prev_text, prev_text.len().saturating_sub(needle.len() - 1));
    let head_to = floor_char_boundary(next_text, next_text.len().min(needle.len() - 1));
    if tail_from >= prev_text.len() || head_to == 0 {
        return;
    }
    let tail = &prev_text[tail_from..];
    let head = &next_text[..head_to];
    let mut joined = String::with_capacity(tail.len() + head.len());
    joined.push_str(tail);
    joined.push_str(head);
    let tail_len = tail.len();
    for start in memchr::memmem::find_iter(joined.as_bytes(), needle.as_bytes()).take(room) {
        let end = start + needle.len();
        if start >= tail_len || end <= tail_len {
            continue;
        }
        out.push(source_offset(prev, tail_from + start)..source_offset(next, end - tail_len));
    }
}

fn segment_index_at(segments: &[SegmentView<'_>], caret: u64) -> Option<usize> {
    // `end` is past the segment's newline, so a caret there is already on the
    // next line; only the final segment can own a caret at its end.
    segments
        .iter()
        .position(|seg| caret >= seg.start && caret < seg.end)
        .or_else(|| {
            segments
                .len()
                .checked_sub(1)
                .filter(|&index| caret == segments[index].end)
        })
}

/// Finds the bracket under the caret (or immediately before it) and its
/// partner. The scan crosses line breaks and hard-split segment boundaries,
/// but stays inside the viewport's already-decoded segments.
fn matching_brackets(segments: &[SegmentView<'_>], caret: u64) -> Option<(Range<u64>, Range<u64>)> {
    let index = segment_index_at(segments, caret)?;
    let seg = &segments[index];
    let decoded = seg.decoded;
    let content = u64::from(*decoded.byte_of_char.last()?);
    let rel = caret.saturating_sub(seg.start).min(content);
    let caret_char = text::char_for_byte(decoded, u32::try_from(rel).ok()?);
    let chars = decoded.char_count();

    let current = if caret_char < chars {
        bracket_mark_at(segments, index, caret_char)
    } else {
        None
    };
    let behind = if caret_char > 0 {
        bracket_mark_at(segments, index, caret_char - 1)
    } else {
        None
    };
    // A hard-split line continuation has no newline at the boundary, so the
    // glyph immediately before the caret is the previous segment's last char.
    let across_split = if caret == seg.start
        && index > 0
        && let prev = &segments[index - 1]
        && hard_split(prev, seg)
    {
        bracket_mark_at(segments, index - 1, prev.decoded.char_count() - 1)
    } else {
        None
    };

    for candidate in [current, behind, across_split].into_iter().flatten() {
        let partner = if candidate.opens_forward {
            scan_forward(segments, candidate)
        } else {
            scan_backward(segments, candidate)
        };
        let Some(partner) = partner else {
            continue;
        };
        let (open, close) = if candidate.start < partner.start {
            (candidate, partner)
        } else {
            (partner, candidate)
        };
        return Some((open.start..open.end, close.start..close.end));
    }
    None
}

/// The bracket glyph at decoded display-char index `index`, mapped back to its
/// absolute source range.
fn bracket_mark_at(
    segments: &[SegmentView<'_>],
    segment: usize,
    index: usize,
) -> Option<BracketMark> {
    let decoded = segments.get(segment)?.decoded;
    let pos = display_byte_of_char(decoded.text.as_str(), index);
    bracket_mark_at_byte(segments, segment, pos)
}

fn bracket_mark_at_byte(
    segments: &[SegmentView<'_>],
    segment: usize,
    pos: usize,
) -> Option<BracketMark> {
    let decoded = segments.get(segment)?.decoded;
    let text = decoded.text.as_str();
    let byte = *text.as_bytes().get(pos)?;
    let (open, close, opens_forward) = bracket_pair(byte)?;
    // `pos` is a decoded display byte (tabs are expanded), not a source byte;
    // count the display chars before it to index the char->source map.
    let char_index = text[..pos].chars().count();
    Some(BracketMark {
        start: segments[segment].start + u64::from(decoded.byte_for_char(char_index)),
        end: segments[segment].start + u64::from(decoded.byte_for_char(char_index + 1)),
        open,
        close,
        opens_forward,
        segment,
        pos,
    })
}

/// Scans later visible brackets for the partner of an opening `target`. Nesting
/// of other bracket kinds is tracked too, so `([)]` still pairs the outer glyphs
/// instead of stopping at `)` inside `[]`.
fn scan_forward(segments: &[SegmentView<'_>], target: BracketMark) -> Option<BracketMark> {
    let mut stack = vec![target.open];
    for segment in target.segment..segments.len() {
        let text = segments[segment].decoded.text.as_str();
        let start = if segment == target.segment {
            target.pos + 1
        } else {
            0
        };
        for pos in start..text.len() {
            let Some(&byte) = text.as_bytes().get(pos) else {
                continue;
            };
            let Some((open, _, opens_forward)) = bracket_pair(byte) else {
                continue;
            };
            if opens_forward {
                stack.push(open);
            } else if stack.last() == Some(&open) {
                stack.pop();
                if stack.is_empty() {
                    return bracket_mark_at_byte(segments, segment, pos);
                }
            }
        }
    }
    None
}

/// Scans earlier visible brackets for the partner of a closing `target`.
fn scan_backward(segments: &[SegmentView<'_>], target: BracketMark) -> Option<BracketMark> {
    let mut stack = vec![target.close];
    for segment in (0..=target.segment).rev() {
        let text = segments[segment].decoded.text.as_str();
        let end = if segment == target.segment {
            target.pos
        } else {
            text.len()
        };
        for pos in (0..end).rev() {
            let Some(&byte) = text.as_bytes().get(pos) else {
                continue;
            };
            let Some((_, close, opens_forward)) = bracket_pair(byte) else {
                continue;
            };
            if !opens_forward {
                stack.push(close);
            } else if stack.last() == Some(&close) {
                stack.pop();
                if stack.is_empty() {
                    return bracket_mark_at_byte(segments, segment, pos);
                }
            }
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

fn display_byte_of_char(text: &str, idx: usize) -> usize {
    text.char_indices()
        .nth(idx)
        .map(|(b, _)| b)
        .unwrap_or(text.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::Encoding;
    use crate::text::{decode_segment, decode_segment_with};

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
    fn occurrences_across_a_hard_split_boundary_are_marked() {
        // The segment cap cuts "alpha" between "alp" and "ha"; there is no
        // newline, so both halves are one logical line.
        let first = decode_segment(b"xx alp", false);
        let second = decode_segment(b"ha yy alpha", false);
        let segs = [
            SegmentView {
                start: 0,
                end: 6,
                decoded: &first,
            },
            SegmentView {
                start: 6,
                end: 17,
                decoded: &second,
            },
        ];
        // The whole word in the second segment is the selection.
        let d = decorations(&segs, 12..17, 12);
        assert_eq!(d.occurrences, vec![3..8, 12..17]);
    }

    #[test]
    fn selection_across_a_hard_split_boundary_is_marked() {
        let first = decode_segment(b"xx alp", false);
        let second = decode_segment(b"ha yy", false);
        let segs = [
            SegmentView {
                start: 0,
                end: 6,
                decoded: &first,
            },
            SegmentView {
                start: 6,
                end: 11,
                decoded: &second,
            },
        ];
        // The selection itself is cut by the cap, but it still names "alpha".
        let d = decorations(&segs, 3..8, 8);
        assert_eq!(d.occurrences, vec![3..8]);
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
    fn bracket_pairs_span_visible_segments() {
        let first = decode_segment(b"foo {\n", false);
        let second = decode_segment(b"  (bar)\n", false);
        let third = decode_segment(b"}\n", false);
        let segs = [
            SegmentView {
                start: 0,
                end: 6,
                decoded: &first,
            },
            SegmentView {
                start: 6,
                end: 14,
                decoded: &second,
            },
            SegmentView {
                start: 14,
                end: 16,
                decoded: &third,
            },
        ];

        // `{` is at 4 on the first line and `}` at 14 on the last line.
        assert_eq!(decorations(&segs, 4..4, 4).brackets, vec![4..5, 14..15]);
        assert_eq!(decorations(&segs, 14..14, 14).brackets, vec![4..5, 14..15]);
        // The inner parens live on one line and still pair normally.
        assert_eq!(decorations(&segs, 8..8, 8).brackets, vec![8..9, 12..13]);
        assert_eq!(decorations(&segs, 12..12, 12).brackets, vec![8..9, 12..13]);
    }

    #[test]
    fn bracket_ranges_account_for_expanded_tabs_across_segments() {
        let first = decode_segment(b"\t{\n", false);
        let second = decode_segment(b"\t}\n", false);
        let segs = [
            SegmentView {
                start: 0,
                end: 3,
                decoded: &first,
            },
            SegmentView {
                start: 3,
                end: 6,
                decoded: &second,
            },
        ];
        // Each tab expands to four display spaces, but the bracket sources are
        // still the single bytes at 1 and 4.
        assert_eq!(decorations(&segs, 0..0, 1).brackets, vec![1..2, 4..5]);
    }

    #[test]
    fn bracket_ranges_use_utf16_source_widths_across_segments() {
        let first = decode_segment_with(b"{\0\n\0", false, Encoding::Utf16Le);
        let second = decode_segment_with(b"}\0\n\0", false, Encoding::Utf16Le);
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
        assert_eq!(decorations(&segs, 0..0, 0).brackets, vec![0..2, 4..6]);
    }

    #[test]
    fn bracket_pair_crosses_a_hard_split_segment_boundary() {
        // A long line is split at 10k bytes; there is no newline between these
        // two segments, so a caret at the start of the second must see `(`.
        let first = decode_segment(b"foo(", false);
        let second = decode_segment(b"bar)", false);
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
        assert_eq!(decorations(&segs, 4..4, 4).brackets, vec![3..4, 7..8]);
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
