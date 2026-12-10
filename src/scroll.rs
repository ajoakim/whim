//! Stateless paragraph (segment) boundary rule with exact inverse stepping (D-04, CORE-03, CORE-06).
//!
//! Boundaries are `{0, len} ∪ {end of a line terminator} ∪ {adj(p) : p % CAP == 0, 0 < p < len,
//! no terminator ends in (p - CAP, p]}`, where `adj(p)` never splits a character: it
//! advances past at most 3 UTF-8 continuation bytes (`0x80..=0xBF`) for UTF-8 and every
//! 8-bit legacy codec, or rounds up to the next code unit for UTF-16.
//!
//! UTF-16 ends a line with the code unit U+000A (`0A 00` little-endian, `00 0A`
//! big-endian). A bare `0x0A` byte is not a line end there: it only counts when its
//! partner byte is `0x00` at the right parity, so CJK units such as U+4E0A (LE
//! `0A 4E`) and misaligned bytes never split a line. Because the rule depends only on
//! absolute offsets and a bounded window (`<= 3 * CAP + 8` bytes), forward and
//! backward steps are exact inverses and multi-GB single lines scroll in O(CAP)
//! bytes per step.

use crate::encoding::Encoding;
use crate::source::{SourceError, TextSource, read_clamped};

pub const CAP: u64 = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub start: u64,
    pub end: u64,
    pub newline_end: bool,
    pub hard_continuation: bool,
}

fn is_utf8_cont(b: u8) -> bool {
    (b & 0xC0) == 0x80
}

/// `Some(little_endian)` for the two UTF-16 codecs, `None` for every 8-bit codec.
fn utf16(enc: Encoding) -> Option<bool> {
    match enc {
        Encoding::Utf16Le => Some(true),
        Encoding::Utf16Be => Some(false),
        _ => None,
    }
}

/// Byte width of one line terminator under `enc`.
fn lf_width(enc: Encoding) -> u64 {
    if utf16(enc).is_some() { 2 } else { 1 }
}

/// Window-relative index of the global offset `g` (must be inside the window).
fn rel(win_start: u64, g: u64) -> Option<usize> {
    usize::try_from(g.checked_sub(win_start)?).ok()
}

/// End offset of the line terminator whose `0x0A` byte sits at offset `g`, when
/// `win` holds its partner byte too. `None` when no terminator starts there: in
/// UTF-16 a bare `0x0A` byte inside a code unit (U+4E0A is LE `0A 4E`) is not a
/// line end.
fn lf_end(win: &[u8], win_start: u64, g: u64, enc: Encoding) -> Option<u64> {
    let i = rel(win_start, g)?;
    if win.get(i) != Some(&b'\n') {
        return None;
    }
    match utf16(enc) {
        None => Some(g + 1),
        Some(true) if g.is_multiple_of(2) && win.get(i + 1) == Some(&0) => Some(g + 2),
        // BE: the `0x0A` byte is the high byte, so the `0x00` precedes it.
        Some(false) if !g.is_multiple_of(2) && i >= 1 && win[i - 1] == 0 => Some(g + 1),
        Some(_) => None,
    }
}

/// End offset (relative to the file start) of the first line terminator that starts
/// at or after `from` and ends at or before `limit`.
fn next_lf_end(win: &[u8], win_start: u64, from: u64, limit: u64, enc: Encoding) -> Option<u64> {
    let start = rel(win_start, from)?;
    let end = rel(win_start, limit).unwrap_or(win.len()).min(win.len());
    if start >= end {
        return None;
    }
    memchr::memchr_iter(b'\n', &win[start..end])
        .filter_map(|k| lf_end(win, win_start, from + k as u64, enc))
        .find(|after| *after <= limit)
}

/// End offset of the last line terminator that ends at or before `before`.
fn prev_lf_end(win: &[u8], win_start: u64, before: u64, enc: Encoding) -> Option<u64> {
    let end = rel(win_start, before).unwrap_or(win.len()).min(win.len());
    memchr::memrchr_iter(b'\n', &win[..end])
        .filter_map(|k| lf_end(win, win_start, win_start + k as u64, enc))
        .find(|after| *after <= before)
}

/// True when a line terminator ends inside `(from, to]`.
fn has_break_end(win: &[u8], win_start: u64, from: u64, to: u64, enc: Encoding) -> bool {
    let start = rel(win_start, from).unwrap_or(win.len());
    let end = rel(win_start, to).unwrap_or(win.len()).min(win.len());
    if start >= end {
        return false;
    }
    memchr::memchr_iter(b'\n', &win[start..end]).any(|k| {
        lf_end(win, win_start, from + k as u64, enc)
            .is_some_and(|after| after > from && after <= to)
    })
}

/// Smallest offset `>= p` that does not split a character, capped at `len`.
fn align(win: &[u8], win_start: u64, p: u64, len: u64, enc: Encoding) -> u64 {
    match utf16(enc) {
        Some(_) => {
            if p.is_multiple_of(2) {
                p
            } else {
                (p + 1).min(len)
            }
        }
        None => {
            let Some(i) = rel(win_start, p) else {
                return p.min(len);
            };
            let mut k = 0u64;
            while k < 3 && p + k < len {
                match win.get(i + k as usize) {
                    Some(&b) if is_utf8_cont(b) => k += 1,
                    _ => break,
                }
            }
            (p + k).min(len)
        }
    }
}

pub(crate) fn next_boundary_cap(
    src: &dyn TextSource,
    s: u64,
    cap: u64,
    enc: Encoding,
) -> Result<u64, SourceError> {
    let len = src.len();
    if s >= len {
        return Ok(len);
    }

    // We need:
    // - backward context down to (first aligned q > s) - cap, which is >= s.saturating_sub(cap)
    // - forward context up to s + 2 * cap + 8 (enough for any hard break, a UTF-16
    //   partner byte and 3 continuation bytes).
    let win_start = s.saturating_sub(cap);
    let win_end = s.saturating_add(2 * cap + 8).min(len);
    let win_len = usize::try_from(win_end - win_start).map_err(|_| SourceError::Changed)?;
    let win = read_clamped(src, win_start, win_len)?;

    // Nearest line terminator at or after s.
    let nl_bound = next_lf_end(&win, win_start, s, win_end, enc).unwrap_or(win_end);

    // Check aligned hard-break candidates q > s with q < len and q <= nl_bound.
    // The first multiple of cap strictly greater than s is ((s / cap) + 1) * cap.
    let mut q = (s / cap + 1).saturating_mul(cap);
    while q < len && q <= nl_bound {
        // Test if no terminator ends in (q - cap, q].
        if !has_break_end(&win, win_start, q.saturating_sub(cap), q, enc) {
            let a = align(&win, win_start, q, len, enc);
            if a > s {
                return Ok(a.min(nl_bound));
            }
        }
        q = match q.checked_add(cap) {
            Some(next) => next,
            None => break,
        };
    }

    Ok(nl_bound)
}

pub(crate) fn segment_start_cap(
    src: &dyn TextSource,
    a: u64,
    cap: u64,
    enc: Encoding,
) -> Result<u64, SourceError> {
    let len = src.len();
    let a = a.min(len);
    if a == 0 {
        return Ok(0);
    }
    if a == len {
        return Ok(len);
    }

    // Look back up to 3 * cap bytes so we cover [p - cap, p) for up to two multiples below a,
    // plus 8 bytes past a for a UTF-16 partner when p == a.
    let win_start = a.saturating_sub(3 * cap);
    let win_end = a.saturating_add(8).min(len);
    let win_len = usize::try_from(win_end - win_start).map_err(|_| SourceError::Changed)?;
    let win = read_clamped(src, win_start, win_len)?;

    // Last terminator ending at or before a; win_start when the window holds none.
    let n1 = prev_lf_end(&win, win_start, a, enc).unwrap_or(win_start);

    // Candidates p = k * cap <= a. If p - cap >= n1, check that no terminator ends
    // in (p - cap, p] and that the aligned start stays at or below a.
    let mut p = (a / cap) * cap;
    while p > 0 && p >= n1.saturating_add(cap) {
        if p < len && !has_break_end(&win, win_start, p.saturating_sub(cap), p, enc) {
            let adj = align(&win, win_start, p, len, enc);
            if adj <= a {
                return Ok(adj);
            }
        }
        p = p.saturating_sub(cap);
    }

    // No hard break qualifies; return the last terminator end in the window.
    // When none was found, win_start == 0 (if win_start > 0, there were >= 3*cap
    // bytes with no terminator, so at least one aligned multiple must have qualified).
    Ok(n1)
}

/// True when a line terminator ends exactly at byte `at`.
fn ends_with_break(src: &dyn TextSource, at: u64, enc: Encoding) -> Result<bool, SourceError> {
    let w = lf_width(enc);
    if at < w {
        return Ok(false);
    }
    let mut buf = [0u8; 2];
    let n = w as usize;
    src.read_range(at - w, &mut buf[..n])?;
    Ok(match utf16(enc) {
        None => buf[0] == b'\n',
        Some(true) => buf[0] == b'\n' && buf[1] == 0,
        Some(false) => buf[0] == 0 && buf[1] == b'\n',
    })
}

/// Start of the segment that follows the one starting at `s`.
pub fn next_boundary(src: &dyn TextSource, s: u64, enc: Encoding) -> Result<u64, SourceError> {
    next_boundary_cap(src, s, CAP, enc)
}

/// Start of the segment that holds byte `a`; `a` itself when `a` is a boundary.
pub fn segment_start(src: &dyn TextSource, a: u64, enc: Encoding) -> Result<u64, SourceError> {
    segment_start_cap(src, a, CAP, enc)
}

pub fn prev_segment_start(
    src: &dyn TextSource,
    start: u64,
    enc: Encoding,
) -> Result<Option<u64>, SourceError> {
    if start == 0 {
        return Ok(None);
    }
    Ok(Some(segment_start(src, start - 1, enc)?))
}

fn segment_at_cap(
    src: &dyn TextSource,
    start: u64,
    cap: u64,
    enc: Encoding,
) -> Result<Segment, SourceError> {
    let end = next_boundary_cap(src, start, cap, enc)?;
    let newline_end = end > start && ends_with_break(src, end, enc)?;
    let hard_continuation = start != 0 && !ends_with_break(src, start, enc)?;
    Ok(Segment {
        start,
        end,
        newline_end,
        hard_continuation,
    })
}

pub fn segment_at(src: &dyn TextSource, start: u64, enc: Encoding) -> Result<Segment, SourceError> {
    segment_at_cap(src, start, CAP, enc)
}

pub fn last_segment_start(src: &dyn TextSource, enc: Encoding) -> Result<u64, SourceError> {
    let len = src.len();
    if len == 0 {
        Ok(0)
    } else {
        segment_start(src, len - 1, enc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::MemSource;
    use crate::testutil::{XorShift, fixtures};

    fn boundaries(src: &dyn TextSource, cap: u64, enc: Encoding) -> Vec<u64> {
        let len = src.len();
        let mut out = vec![0];
        let mut cur = 0;
        while cur < len {
            let next = next_boundary_cap(src, cur, cap, enc).unwrap();
            assert!(next > cur, "must advance: cur={cur} next={next}");
            assert!(next <= len);
            out.push(next);
            cur = next;
        }
        out
    }

    fn verify_inverse(data: &[u8], cap: u64, enc: Encoding, exhaustive: bool) {
        let src = MemSource::new(data.to_vec());
        let len = data.len() as u64;
        let b = boundaries(&src, cap, enc);

        for &pos in &b {
            assert_eq!(
                segment_start_cap(&src, pos, cap, enc).unwrap(),
                pos,
                "boundary {pos} not fixed point (len={len}, cap={cap}, {enc:?})"
            );
            if pos < len {
                match utf16(enc) {
                    Some(_) => assert!(
                        pos.is_multiple_of(2),
                        "boundary {pos} split a UTF-16 code unit"
                    ),
                    None => assert!(
                        !is_utf8_cont(data[pos as usize]),
                        "boundary {pos} landed on a UTF-8 continuation byte"
                    ),
                }
            }
        }
        for w in b.windows(2) {
            assert!(
                w[1] - w[0] < 2 * cap + 8,
                "segment too long: {}..{} (cap={cap})",
                w[0],
                w[1]
            );
        }
        for i in 1..b.len() {
            let prev = segment_start_cap(&src, b[i] - 1, cap, enc).unwrap();
            assert_eq!(prev, b[i - 1], "prev of B[{i}]={} ({enc:?})", b[i]);
        }
        if exhaustive {
            for x in 0..len {
                let expected = *b.iter().rfind(|&&v| v <= x).unwrap();
                assert_eq!(
                    segment_start_cap(&src, x, cap, enc).unwrap(),
                    expected,
                    "segment_start({x}) mismatch ({enc:?})"
                );
            }
        }
    }

    #[test]
    fn inverse_small_cap() {
        let mut rng = XorShift::new(777);
        let rates = [0u32, 1, 20];
        for i in 0..300 {
            let len = if i == 0 { 0 } else { rng.below(4_000) as usize };
            let data = fixtures::random_text(&mut rng, len, rates[i % rates.len()]);
            verify_inverse(&data, 16, Encoding::Utf8, i < 40);
        }
    }

    #[test]
    fn inverse_real_cap() {
        let mut rng = XorShift::new(888);
        for i in 0..20 {
            let len = 30_000 + rng.below(90_000) as usize;
            let rate = if i == 0 { 0 } else { (i % 5) as u32 };
            let data = fixtures::random_text(&mut rng, len, rate);
            verify_inverse(&data, CAP, Encoding::Utf8, false);
        }
        // 3-byte CJK chars straddling multiples of CAP.
        let cjk: Vec<u8> = "日".repeat(12_000).into_bytes();
        verify_inverse(&cjk, CAP, Encoding::Utf8, false);
    }

    fn utf16_bytes(le: bool, text: &str) -> Vec<u8> {
        text.encode_utf16()
            .flat_map(|u| if le { u.to_le_bytes() } else { u.to_be_bytes() })
            .collect()
    }

    #[test]
    fn utf16le_boundaries_only_break_on_real_newlines() {
        // U+4E0A is LE `0A 4E`: its low byte must never split the line.
        let text = "id,name\r\n1,上上上,x\r\n2,漢字,y\r\n3,z,w\r\n";
        let data = utf16_bytes(true, text);
        let src = MemSource::new(data.clone());
        let b = boundaries(&src, CAP, Encoding::Utf16Le);
        assert_eq!(b.len(), 5, "one segment per line: {b:?}");
        let lines = ["id,name\r\n", "1,上上上,x\r\n", "2,漢字,y\r\n", "3,z,w\r\n"];
        for (i, line) in lines.iter().enumerate() {
            let seg = segment_at(&src, b[i], Encoding::Utf16Le).unwrap();
            let bytes = &data[seg.start as usize..seg.end as usize];
            let decoded: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| u16::from_le_bytes(*p))
                .collect();
            assert_eq!(String::from_utf16(&decoded).unwrap(), *line);
            assert!(seg.newline_end);
        }
    }

    #[test]
    fn utf16be_boundaries_only_break_on_real_newlines() {
        let text = "id,name\r\n1,上上上,x\r\n2,漢字,y\r\n";
        let data = utf16_bytes(false, text);
        let src = MemSource::new(data.clone());
        let b = boundaries(&src, CAP, Encoding::Utf16Be);
        assert_eq!(b.len(), 4, "one segment per line: {b:?}");
        let seg = segment_at(&src, b[1], Encoding::Utf16Be).unwrap();
        let bytes = &data[seg.start as usize..seg.end as usize];
        let decoded: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| u16::from_be_bytes(*p))
            .collect();
        assert_eq!(String::from_utf16(&decoded).unwrap(), "1,上上上,x\r\n");
    }

    #[test]
    fn utf16_aligned_cap_splits_keep_the_inverse() {
        // No newline at all, so every boundary comes from the cap rule.
        let text = "上".repeat(200);
        for le in [true, false] {
            let enc = if le {
                Encoding::Utf16Le
            } else {
                Encoding::Utf16Be
            };
            verify_inverse(&utf16_bytes(le, &text), 16, enc, true);
        }
        // Real lines mixed with long cap-split lines.
        let mut text = String::from("short\r\n");
        text.push_str(&"漢".repeat(40));
        text.push_str("\r\ntail\r\n");
        for le in [true, false] {
            let enc = if le {
                Encoding::Utf16Le
            } else {
                Encoding::Utf16Be
            };
            verify_inverse(&utf16_bytes(le, &text), 16, enc, true);
        }
    }

    #[test]
    fn utf16_segment_flags() {
        let data = utf16_bytes(true, "abc\r\ndef");
        let src = MemSource::new(data);
        let s0 = segment_at(&src, 0, Encoding::Utf16Le).unwrap();
        assert_eq!(
            s0,
            Segment {
                start: 0,
                end: 10,
                newline_end: true,
                hard_continuation: false,
            }
        );
        let s1 = segment_at(&src, 10, Encoding::Utf16Le).unwrap();
        assert_eq!(
            s1,
            Segment {
                start: 10,
                end: 16,
                newline_end: false,
                hard_continuation: false,
            }
        );
    }

    #[test]
    fn segment_bounds() {
        let cap = 32u64;
        // Line <= cap bytes is never broken.
        let short = format!("{}\n{}", "a".repeat(30), "b".repeat(10));
        let src = MemSource::new(short.into_bytes());
        assert_eq!(boundaries(&src, cap, Encoding::Utf8), vec![0, 31, 41]);

        // Line > 2*cap bytes is always broken.
        let long = fixtures::long_line(200);
        let src = MemSource::new(long);
        let b = boundaries(&src, cap, Encoding::Utf8);
        assert!(b.len() > 3);
        for w in b.windows(2) {
            assert!(w[1] - w[0] < 2 * cap + 8);
        }
    }

    #[test]
    fn crlf_boundary() {
        // Place \r\n straddling a multiple of cap=16: bytes 0..15 = 'a', 15 = '\r', 16 = '\n'.
        let mut data = vec![b'a'; 15];
        data.push(b'\r');
        data.push(b'\n');
        data.extend_from_slice(b"next");
        verify_inverse(&data, 16, Encoding::Utf8, true);
        let src = MemSource::new(data);
        let b = boundaries(&src, 16, Encoding::Utf8);
        assert!(b.contains(&17), "boundary after LF must exist: {b:?}");
    }

    #[test]
    fn long_line_is_o1() {
        let data = vec![b'x'; 50 * 1024 * 1024];
        let src = MemSource::new(data);
        src.reset_counter();

        let mut pos = 0u64;
        for _ in 0..1_000 {
            pos = next_boundary(&src, pos, Encoding::Utf8).unwrap();
        }
        for _ in 0..1_000 {
            pos = prev_segment_start(&src, pos, Encoding::Utf8)
                .unwrap()
                .unwrap();
        }
        assert_eq!(pos, 0);
        assert!(
            src.bytes_read() / 2_000 <= 3 * CAP + 16,
            "avg bytes/step = {}",
            src.bytes_read() / 2_000
        );
    }

    #[test]
    fn last_segment() {
        let empty = MemSource::new(Vec::new());
        assert_eq!(last_segment_start(&empty, Encoding::Utf8).unwrap(), 0);

        let src = MemSource::new(b"aa\nbb\ncc".to_vec());
        let b = boundaries(&src, CAP, Encoding::Utf8);
        assert_eq!(
            last_segment_start(&src, Encoding::Utf8).unwrap(),
            b[b.len() - 2]
        );
    }

    #[test]
    fn segment_flags() {
        let src = MemSource::new(b"abc\ndef".to_vec());
        let s0 = segment_at(&src, 0, Encoding::Utf8).unwrap();
        assert_eq!(
            s0,
            Segment {
                start: 0,
                end: 4,
                newline_end: true,
                hard_continuation: false,
            }
        );
        let s1 = segment_at(&src, 4, Encoding::Utf8).unwrap();
        assert_eq!(
            s1,
            Segment {
                start: 4,
                end: 7,
                newline_end: false,
                hard_continuation: false,
            }
        );

        let long = MemSource::new(fixtures::long_line(25_000));
        let first = segment_at(&long, 0, Encoding::Utf8).unwrap();
        assert!(!first.newline_end);
        assert!(!first.hard_continuation);
        let cont = segment_at(&long, first.end, Encoding::Utf8).unwrap();
        assert!(cont.hard_continuation);
    }
}
