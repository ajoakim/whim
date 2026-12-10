//! Encoding abstraction over `encoding_rs` (ENC-01, ENC-02, ENC-04, ENC-05).
//!
//! [`Encoding`] names the codecs Whim displays and converts between; detection
//! (BOM -> NUL-pattern UTF-16 -> strict UTF-8 -> `chardetng`) and the chunked
//! decode/convert helpers live in this module so every view and worker shares
//! one codec definition.
//!
//! Conversion streams ([`ConvertStream`]) carry decoder/encoder state across
//! chunk boundaries, so converting a multi-gigabyte file never loads it: the
//! save worker pushes one chunk at a time and only the chunk plus the output
//! buffer are ever in memory.

use crate::source::EolKind;

/// A codec Whim can display, edit and convert between.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Encoding {
    /// UTF-8 (with or without BOM).
    #[default]
    Utf8,
    /// UTF-16, little-endian code units.
    Utf16Le,
    /// UTF-16, big-endian code units.
    Utf16Be,
    /// Windows-1252 / "Latin-1" family: never fails to decode, so it is the
    /// safe fallback for undetectable legacy bytes.
    Latin1,
    /// Shift-JIS (CP932).
    ShiftJis,
    /// GBK (CP936).
    Gbk,
    /// Big5 (CP950).
    Big5,
    /// EUC-JP.
    EucJp,
    /// EUC-KR (CP949).
    EucKr,
    /// EUC-TW (CNS 11643).
    EucTw,
}

impl Encoding {
    /// All encodings offered by the status-bar dropdown (UI-SPEC order).
    pub const ALL: [Encoding; 10] = [
        Self::Utf8,
        Self::Utf16Le,
        Self::Utf16Be,
        Self::Latin1,
        Self::ShiftJis,
        Self::Gbk,
        Self::Big5,
        Self::EucJp,
        Self::EucKr,
        Self::EucTw,
    ];

    /// Status-bar / menu label (contractual per 05-UI-SPEC).
    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
            Self::Latin1 => "Latin-1",
            Self::ShiftJis => "Shift-JIS",
            Self::Gbk => "GBK",
            Self::Big5 => "Big5",
            Self::EucJp => "EUC-JP",
            Self::EucKr => "EUC-KR",
            Self::EucTw => "EUC-TW",
        }
    }

    /// Inverse of [`Encoding::label`].
    pub fn from_label(label: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.label() == label)
    }

    /// The `encoding_rs` codec implementing this variant.
    ///
    /// "Latin-1" maps to windows-1252: its printable range covers ISO-8859-1
    /// and the few extra C1 replacements are what every mainstream editor
    /// (Notepad++, VS Code) shows for legacy western files.
    pub fn encoding_rs(self) -> &'static encoding_rs::Encoding {
        match self {
            Self::Utf8 => encoding_rs::UTF_8,
            Self::Utf16Le => encoding_rs::UTF_16LE,
            Self::Utf16Be => encoding_rs::UTF_16BE,
            Self::Latin1 => encoding_rs::WINDOWS_1252,
            Self::ShiftJis => encoding_rs::SHIFT_JIS,
            Self::Gbk => encoding_rs::GBK,
            Self::Big5 => encoding_rs::BIG5,
            Self::EucJp => encoding_rs::EUC_JP,
            Self::EucKr => encoding_rs::EUC_KR,
            // encoding_rs does not bundle EUC-TW (CNS 11643). Big5 is the
            // closest 8-bit traditional-Chinese codec with the same trail-byte
            // structure (>= 0x40), so byte-level newline scans stay exact.
            Self::EucTw => encoding_rs::BIG5,
        }
    }

    /// True for the 16-bit codecs (newline scanning must be code-unit aligned).
    pub fn is_utf16(self) -> bool {
        matches!(self, Self::Utf16Le | Self::Utf16Be)
    }

    /// True for 8-bit legacy codecs whose trail bytes can never be `0x0A`
    /// (Shift-JIS trail 0x40-0xFC, GBK/Big5 trail >= 0x40, EUC trail >= 0xA1),
    /// so byte-level `\n` scans are exact for line starts (ENC-05).
    pub fn is_8bit(self) -> bool {
        !self.is_utf16() && self != Self::Utf8
    }

    /// Encodes text without a BOM in this codec. UTF-16 is written code-unit by
    /// code-unit because `encoding_rs` exposes decoders, not encoders, for it.
    /// Legacy encoders use their normal replacement behavior for unmappable
    /// characters; [`encode_text_checked`](Self::encode_text_checked) reports
    /// that case for callers that must refuse it.
    pub fn encode_text(self, text: &str) -> Vec<u8> {
        self.encode_text_checked(text).0
    }

    /// Like [`encode_text`](Self::encode_text), but reports whether a legacy
    /// encoder had to replace unrepresentable characters. UTF-8 and UTF-16 are
    /// always lossless.
    pub fn encode_text_checked(self, text: &str) -> (Vec<u8>, bool) {
        match self {
            Self::Utf8 => (text.as_bytes().to_vec(), false),
            Self::Utf16Le => (
                text.encode_utf16()
                    .flat_map(|unit| unit.to_le_bytes())
                    .collect(),
                false,
            ),
            Self::Utf16Be => (
                text.encode_utf16()
                    .flat_map(|unit| unit.to_be_bytes())
                    .collect(),
                false,
            ),
            _ => {
                let (bytes, _used, had_errors) = self.encoding_rs().encode(text);
                (bytes.into_owned(), had_errors)
            }
        }
    }
}

/// The codec a background job was started under.
///
/// This is the one stale-result rule: every worker that turns bytes into text
/// records the stamp of the document it read, and its handler installs the
/// result only while `Doc::accepts` says the document still shows that codec. A
/// re-interpret keeps the bytes, the buffer version and the job generation, so
/// the stamp is the only thing that can tell an old result from a new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodecStamp(Encoding);

impl CodecStamp {
    pub fn of(encoding: Encoding) -> Self {
        Self(encoding)
    }

    pub fn encoding(self) -> Encoding {
        self.0
    }

    /// True when a document that now shows `now` may install the result.
    pub fn is_current(self, now: Encoding) -> bool {
        self.0 == now
    }
}

/// A worker result that carries the codec stamp of the job that made it.
///
/// This is the compile-time half of the one stale-result rule. The value is
/// private, so a handler cannot read it without naming the codec that is
/// current now: [`Stamped::into_value_if`] returns the value only while that
/// codec still matches, and `None` when a re-interpret happened in between.
/// Background workers build it from the codec they were started with, so a new
/// worker cannot hand a bare result to the document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamped<T> {
    stamp: CodecStamp,
    value: T,
}

impl<T> Stamped<T> {
    /// Wraps a result with the codec its worker ran under. Crate-only: the
    /// worker functions are the only place a result and its stamp are joined.
    pub(crate) fn new(encoding: Encoding, value: T) -> Self {
        Self {
            stamp: CodecStamp::of(encoding),
            value,
        }
    }

    /// The codec the result was made with. Safe to read: it reveals no content.
    pub fn stamp(&self) -> CodecStamp {
        self.stamp
    }

    /// The result, only while the document still shows `now`.
    ///
    /// A re-interpret keeps the bytes, the buffer version and the job
    /// generation, so this check is the only thing that can tell an old result
    /// from a new one.
    pub fn into_value_if(self, now: Encoding) -> Option<T> {
        self.stamp.is_current(now).then_some(self.value)
    }
}

/// How confident [`detect`] is in its answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EncodingSource {
    /// A byte-order mark was present (certain).
    Bom,
    /// The head validated as (near-complete) UTF-8.
    Utf8Validated,
    /// `chardetng` found statistical signal for a legacy codec.
    Detected,
    /// No signal: fell back to the safe default (Latin-1) or the user's
    /// configured default encoding.
    #[default]
    Default,
    /// The user chose this codec without rewriting the file bytes.
    Manual,
}

/// Detects the encoding of `head` (the first ~64 KiB of a file):
///
/// 1. BOM first: UTF-8 `EF BB BF`, UTF-16 LE `FF FE` (not `FF FE BF`), UTF-16 BE `FE FF`.
/// 2. BOM-less UTF-16 from the NUL pattern (see [`detect_utf16_by_nul_pattern`]).
/// 3. Strict UTF-8 validation (an incomplete *trailing* sequence still counts as UTF-8).
/// 4. `chardetng` over the head, mapped onto [`Encoding`].
/// 5. No signal: Latin-1, which never fails to decode.
///
/// Returns `(encoding, source, has_bom)`.
pub fn detect(head: &[u8]) -> (Encoding, EncodingSource, bool) {
    detect_with_default(head, None)
}

/// Like [`detect`], but applies `fallback` only when detection has no signal
/// (no BOM and no chardetng result). A configured default never overrides a
/// confident detection.
pub fn detect_with_default(
    head: &[u8],
    fallback: Option<Encoding>,
) -> (Encoding, EncodingSource, bool) {
    // 1. BOMs.
    if let [0xEF, 0xBB, 0xBF, ..] = head {
        return (Encoding::Utf8, EncodingSource::Bom, true);
    }
    if let [0xFF, 0xFE, 0xBF, ..] = head {
        // UTF-8 BOM wins over the UTF-16LE-prefix reading of FF FE.
        return (Encoding::Utf8, EncodingSource::Bom, true);
    }
    if let [0xFF, 0xFE, ..] = head {
        return (Encoding::Utf16Le, EncodingSource::Bom, true);
    }
    if let [0xFE, 0xFF, ..] = head {
        return (Encoding::Utf16Be, EncodingSource::Bom, true);
    }
    if head.is_empty() {
        // No content, no signal.
        return (
            fallback.unwrap_or(Encoding::Latin1),
            EncodingSource::Default,
            false,
        );
    }

    // 2. BOM-less UTF-16. An ASCII-heavy UTF-16 head either passes strict
    // UTF-8 (NUL is valid ASCII) or fails on its first non-ASCII code unit, so
    // this check must run before both. `chardetng` cannot find UTF-16 without
    // a BOM.
    if let Some(enc) = detect_utf16_by_nul_pattern(head) {
        return (enc, EncodingSource::Detected, false);
    }

    // 3. Strict UTF-8 (an incomplete trailing sequence is still UTF-8:
    // `error_len() == None` means the input ends mid-character).
    match std::str::from_utf8(head) {
        Ok(_) => return (Encoding::Utf8, EncodingSource::Utf8Validated, false),
        Err(e) if e.error_len().is_none() => {
            return (Encoding::Utf8, EncodingSource::Utf8Validated, false);
        }
        Err(_) => {}
    }

    // 4. chardetng over the head.
    let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Deny);
    detector.feed(head, true);
    let guessed = detector.guess(None, chardetng::Utf8Detection::Deny);
    if let Some(enc) = map_chardetng(guessed) {
        return (enc, EncodingSource::Detected, false);
    }

    // 5. No signal: the user's configured default, else Latin-1 (which never
    // fails to decode).
    (
        fallback.unwrap_or(Encoding::Latin1),
        EncodingSource::Default,
        false,
    )
}

/// Detects BOM-less UTF-16 from the NUL pattern of the first bytes.
///
/// ASCII-heavy UTF-16 LE puts a NUL in every odd byte; UTF-16 BE puts it in
/// every even byte. A candidate needs four code units, one byte parity that is
/// mostly zero and the other nearly free of zeros, and a decode with no
/// replacement character and no control character except tab, CR and LF. Those
/// conditions keep a binary file with scattered NULs from becoming text, and
/// they reject UTF-32, whose two low bytes are both zero.
///
/// Text with many CJK characters has few NULs, so it is not detected here;
/// the user can still re-interpret it by hand.
fn detect_utf16_by_nul_pattern(head: &[u8]) -> Option<Encoding> {
    const MIN_UNITS: usize = 4;
    /// Percent of code units that must hold a NUL in the codec's byte position.
    const ZERO_SHARE: usize = 20;
    /// Percent of code units that may hold a NUL in the other position.
    const OTHER_SHARE: usize = 5;

    if !head.contains(&0) {
        return None;
    }
    let units = head.len() / 2;
    if units < MIN_UNITS {
        return None;
    }
    let mut zeros_even = 0usize;
    let mut zeros_odd = 0usize;
    for unit in head[..units * 2].as_chunks::<2>().0 {
        zeros_even += usize::from(unit[0] == 0);
        zeros_odd += usize::from(unit[1] == 0);
    }
    let le = zeros_odd * 100 >= ZERO_SHARE * units && zeros_even * 100 <= OTHER_SHARE * units;
    let be = zeros_even * 100 >= ZERO_SHARE * units && zeros_odd * 100 <= OTHER_SHARE * units;
    let candidate = match (le, be) {
        (true, false) => Encoding::Utf16Le,
        (false, true) => Encoding::Utf16Be,
        _ => return None,
    };
    let text = decode_bytes(&head[..units * 2], candidate);
    if text.contains('\u{fffd}')
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
    {
        return None;
    }
    Some(candidate)
}

/// Runs chardetng over bounded regions from several parts of a file. The head
/// has already passed BOM/UTF-8 checks; these extra samples only refine an
/// ASCII head or a no-signal head. `allow_utf8` keeps a genuinely UTF-8 body
/// from being reclassified while still letting a legacy body win over an ASCII
/// header. Returns `None` when the samples add no usable signal.
pub fn guess_from_samples(samples: &[&[u8]], allow_utf8: bool) -> Option<Encoding> {
    if samples.is_empty() {
        return None;
    }
    let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Deny);
    let last = samples.len() - 1;
    for (index, sample) in samples.iter().enumerate() {
        detector.feed(sample, index == last);
    }
    let guessed = detector.guess(
        None,
        if allow_utf8 {
            chardetng::Utf8Detection::Allow
        } else {
            chardetng::Utf8Detection::Deny
        },
    );
    map_chardetng(guessed)
}

/// Maps a `chardetng` guess onto Whim's [`Encoding`] set; `None` when the
/// guessed codec has no Whim equivalent (treated as "no signal").
fn map_chardetng(guessed: &'static encoding_rs::Encoding) -> Option<Encoding> {
    use encoding_rs as er;
    let enc = if guessed == er::UTF_8 {
        Encoding::Utf8
    } else if guessed == er::UTF_16LE {
        // BOM-less UTF-16: rare, but NUL-heavy text is almost certainly it.
        Encoding::Utf16Le
    } else if guessed == er::UTF_16BE {
        Encoding::Utf16Be
    } else if guessed == er::SHIFT_JIS {
        Encoding::ShiftJis
    } else if guessed == er::GB18030 || guessed == er::GBK {
        Encoding::Gbk
    } else if guessed == er::BIG5 {
        Encoding::Big5
    } else if guessed == er::EUC_JP {
        Encoding::EucJp
    } else if guessed == er::EUC_KR {
        Encoding::EucKr
    } else if guessed == er::WINDOWS_1250
        || guessed == er::WINDOWS_1251
        || guessed == er::WINDOWS_1252
        || guessed == er::WINDOWS_1253
        || guessed == er::WINDOWS_1254
        || guessed == er::WINDOWS_1255
        || guessed == er::WINDOWS_1256
        || guessed == er::WINDOWS_1257
        || guessed == er::WINDOWS_1258
        || guessed == er::ISO_8859_2
        || guessed == er::ISO_8859_3
        || guessed == er::ISO_8859_4
        || guessed == er::ISO_8859_5
        || guessed == er::ISO_8859_6
        || guessed == er::ISO_8859_7
        || guessed == er::ISO_8859_8
        || guessed == er::ISO_8859_8_I
        || guessed == er::ISO_8859_10
        || guessed == er::ISO_8859_13
        || guessed == er::ISO_8859_14
        || guessed == er::ISO_8859_15
        || guessed == er::ISO_8859_16
        || guessed == er::MACINTOSH
    {
        Encoding::Latin1
    } else {
        return None;
    };
    Some(enc)
}

/// Best-fit decode of one segment/chunk: invalid sequences become U+FFFD per
/// `encoding_rs` semantics. The piece table keeps the original bytes, so this
/// is display-only and never mutates content (ENC-06).
pub fn decode_bytes(bytes: &[u8], enc: Encoding) -> String {
    let (cow, _had_errors) = enc.encoding_rs().decode_without_bom_handling(bytes);
    cow.into_owned()
}

/// A pending encoding/EOL conversion for the save worker (ENC-02, ENC-03).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConvertTransform {
    /// Codec the bytes on disk are currently in.
    pub from: Encoding,
    /// Codec to write.
    pub to: Encoding,
    /// Line-ending style to normalize to; `None` keeps the stream's EOLs as-is.
    pub eol: Option<EolKind>,
    /// The source starts with a BOM (stripped from the decoded text).
    pub from_has_bom: bool,
    /// The target should start with a BOM (prepended to the output).
    pub to_has_bom: bool,
}

impl ConvertTransform {
    /// True when applying this transform would change nothing.
    pub fn is_identity(&self) -> bool {
        self.from == self.to && self.eol.is_none() && self.from_has_bom == self.to_has_bom
    }
}

/// Streaming decode -> EOL-normalize -> encode pipeline for [`ConvertTransform`].
///
/// Decoder and encoder state is carried across [`ConvertStream::push`] calls,
/// and EOL state (a pending CR that an LF may complete) survives chunk
/// boundaries too, so feeding arbitrary byte slices in order is equivalent to
/// converting the whole file at once. Only one chunk plus the output buffer is
/// ever in memory (huge-file guarantee).
///
/// Notes:
/// - UTF-16 targets are written code-unit by code-unit (`encoding_rs` exposes
///   no UTF-16 *encoder`; its UTF-16 codecs decode only).
/// - Characters unmappable in an 8-bit target follow `encoding_rs`'s default
///   replacement: HTML numeric character references (e.g. `&#26085;`), which
///   keep the text readable and reversible rather than dropping it.
pub struct ConvertStream {
    t: ConvertTransform,
    dec: encoding_rs::Decoder,
    /// Target encoder; `None` for UTF-16 targets (written manually).
    enc_out: Option<encoding_rs::Encoder>,
    /// Decoded source text not yet EOL-normalized + encoded.
    mid: String,
    /// Normalized target text awaiting the encoder.
    norm: String,
    /// `from_has_bom`: the first decoded char may be the BOM (U+FEFF) to strip.
    strip_bom_pending: bool,
    /// A CR was emitted and an immediately following LF must be swallowed.
    prev_was_cr: bool,
    /// The target BOM has been written to the output.
    bom_written: bool,
}

impl ConvertStream {
    pub fn new(t: &ConvertTransform) -> Self {
        Self {
            t: *t,
            dec: t.from.encoding_rs().new_decoder_without_bom_handling(),
            enc_out: (!t.to.is_utf16()).then(|| t.to.encoding_rs().new_encoder()),
            mid: String::new(),
            norm: String::new(),
            strip_bom_pending: t.from_has_bom,
            prev_was_cr: false,
            bom_written: false,
        }
    }

    /// Feeds one input chunk, appending converted bytes to `out`.
    pub fn push(&mut self, in_bytes: &[u8], out: &mut Vec<u8>) {
        if self.t.to_has_bom && !self.bom_written {
            out.extend_from_slice(target_bom(self.t.to));
            self.bom_written = true;
        }
        self.decode_chunk(in_bytes, false);
        self.encode_mid(out, false);
    }

    /// Flushes both codecs and finishes the BOM; call once after the last [`Self::push`].
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        if self.t.to_has_bom && !self.bom_written {
            out.extend_from_slice(target_bom(self.t.to));
            self.bom_written = true;
        }
        self.decode_chunk(b"", true);
        self.encode_mid(out, true);
    }

    /// Decodes `src` (with `last` flush semantics) into [`Self::mid`].
    fn decode_chunk(&mut self, src: &[u8], last: bool) {
        let mut input = src;
        loop {
            self.mid
                .reserve(input.len().saturating_mul(4).saturating_add(16));
            let (result, read, _replaced) = self.dec.decode_to_string(input, &mut self.mid, last);
            input = &input[read..];
            match result {
                encoding_rs::CoderResult::InputEmpty => break,
                encoding_rs::CoderResult::OutputFull => continue,
            }
        }
    }

    /// Runs the BOM-strip + EOL state machine over [`Self::mid`], then encodes
    /// the normalized text into `out` (with `last` flush semantics).
    fn encode_mid(&mut self, out: &mut Vec<u8>, last: bool) {
        self.norm.clear();
        for c in std::mem::take(&mut self.mid).chars() {
            if self.strip_bom_pending {
                self.strip_bom_pending = false;
                if c == '\u{FEFF}' {
                    continue;
                }
            }
            match self.t.eol {
                Some(target) => match c {
                    '\r' => {
                        self.prev_was_cr = true;
                        push_eol(&mut self.norm, target);
                    }
                    '\n' if self.prev_was_cr => {
                        // The LF completing a CRLF: the CR already emitted it.
                        self.prev_was_cr = false;
                    }
                    '\n' => {
                        self.prev_was_cr = false;
                        push_eol(&mut self.norm, target);
                    }
                    other => {
                        self.prev_was_cr = false;
                        self.norm.push(other);
                    }
                },
                None => self.norm.push(c),
            }
        }

        if self.t.to.is_utf16() {
            // encoding_rs has no UTF-16 encoder: write code units directly.
            let le = self.t.to == Encoding::Utf16Le;
            for unit in self.norm.encode_utf16() {
                if le {
                    out.extend_from_slice(&unit.to_le_bytes());
                } else {
                    out.extend_from_slice(&unit.to_be_bytes());
                }
            }
        } else if let Some(enc_out) = self.enc_out.as_mut() {
            let mut enc_input: &str = &self.norm;
            loop {
                out.reserve(enc_input.len().saturating_mul(2).saturating_add(16));
                let (result, read, _replaced) =
                    enc_out.encode_from_utf8_to_vec(enc_input, out, false);
                enc_input = &enc_input[read..];
                match result {
                    encoding_rs::CoderResult::InputEmpty => break,
                    encoding_rs::CoderResult::OutputFull => continue,
                }
            }
        }
        if last {
            out.reserve(16);
            if let Some(enc_out) = self.enc_out.as_mut() {
                let _ = enc_out.encode_from_utf8_to_vec("", out, true);
            }
        }
    }
}

/// Encodes `target` line endings into `out`.
fn push_eol(out: &mut String, target: EolKind) {
    match target {
        EolKind::Crlf => out.push_str("\r\n"),
        _ => out.push('\n'),
    }
}

/// The BOM bytes for a UTF target (empty for 8-bit codecs).
fn target_bom(to: Encoding) -> &'static [u8] {
    match to {
        Encoding::Utf8 => &[0xEF, 0xBB, 0xBF],
        Encoding::Utf16Le => &[0xFF, 0xFE],
        Encoding::Utf16Be => &[0xFE, 0xFF],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_with(enc: Encoding, s: &str) -> Vec<u8> {
        match enc {
            // encoding_rs exposes no UTF-16 encoder (its UTF-16 codecs decode
            // only), so build the code units by hand — same as ConvertStream.
            Encoding::Utf16Le => s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect(),
            Encoding::Utf16Be => s.encode_utf16().flat_map(|u| u.to_be_bytes()).collect(),
            _ => enc.encoding_rs().encode(s).0.into_owned(),
        }
    }

    #[test]
    fn detect_boms() {
        assert_eq!(
            detect(&[0xEF, 0xBB, 0xBF, b'h', b'i']),
            (Encoding::Utf8, EncodingSource::Bom, true)
        );
        assert_eq!(
            detect(&[0xFF, 0xFE, b'h', 0]),
            (Encoding::Utf16Le, EncodingSource::Bom, true)
        );
        assert_eq!(
            detect(&[0xFE, 0xFF, 0, b'h']),
            (Encoding::Utf16Be, EncodingSource::Bom, true)
        );
    }

    #[test]
    fn detect_utf8_variants() {
        // Pure ASCII.
        assert_eq!(
            detect(b"hello world\n"),
            (Encoding::Utf8, EncodingSource::Utf8Validated, false)
        );
        // Valid multi-byte UTF-8.
        assert_eq!(
            detect("é日\n".as_bytes()),
            (Encoding::Utf8, EncodingSource::Utf8Validated, false)
        );
        // Truncated trailing sequence (head cut mid-char) still counts as UTF-8.
        let full = "日本語テスト".as_bytes();
        let truncated = &full[..full.len() - 1];
        assert_eq!(
            detect(truncated),
            (Encoding::Utf8, EncodingSource::Utf8Validated, false)
        );
    }

    #[test]
    fn detect_legacy_codecs() {
        // Test vectors are generated with the encoding_rs encoders, not hand-typed.
        let sjis = encode_with(Encoding::ShiftJis, &"日本語テスト".repeat(20));
        assert_eq!(detect(&sjis).0, Encoding::ShiftJis);
        assert_eq!(detect(&sjis).1, EncodingSource::Detected);

        let gbk = encode_with(Encoding::Gbk, &"中文漢字測試".repeat(20));
        assert_eq!(detect(&gbk).0, Encoding::Gbk);

        let euc_jp = encode_with(Encoding::EucJp, &"日本語のテキスト".repeat(20));
        assert_eq!(detect(&euc_jp).0, Encoding::EucJp);

        let euc_kr = encode_with(Encoding::EucKr, &"한국어 텍스트".repeat(20));
        assert_eq!(detect(&euc_kr).0, Encoding::EucKr);

        let big5 = encode_with(Encoding::Big5, &"繁體中文測試".repeat(20));
        assert_eq!(detect(&big5).0, Encoding::Big5);
    }

    #[test]
    fn detect_bomless_utf16_before_utf8_validation() {
        // LE with non-ASCII bytes is invalid UTF-8, so it used to fall through
        // to chardetng and become Latin-1.
        let le = encode_with(Encoding::Utf16Le, "name,city\r\ncaf\u{e9},M\u{fc}nchen\r\n");
        assert_eq!(
            detect(&le),
            (Encoding::Utf16Le, EncodingSource::Detected, false)
        );
        let be = encode_with(Encoding::Utf16Be, "name,city\r\ncaf\u{e9},M\u{fc}nchen\r\n");
        assert_eq!(
            detect(&be),
            (Encoding::Utf16Be, EncodingSource::Detected, false)
        );

        // ASCII-only UTF-16 is valid UTF-8 (NUL is ASCII), so the NUL pattern
        // must win before the strict UTF-8 step.
        let ascii = encode_with(Encoding::Utf16Le, "hello world\n");
        assert_eq!(
            detect(&ascii),
            (Encoding::Utf16Le, EncodingSource::Detected, false)
        );

        // Plain ASCII has no NUL and stays UTF-8.
        assert_eq!(
            detect(b"hello world\n"),
            (Encoding::Utf8, EncodingSource::Utf8Validated, false)
        );
    }

    #[test]
    fn binary_is_not_mistaken_for_utf16() {
        // A PNG header plus NULs: neither byte parity is mostly zero.
        let png = [
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0xFF, 0xD8, 0x00, 0x01,
            0x80, 0x02,
        ];
        assert!(!matches!(
            detect(&png).0,
            Encoding::Utf16Le | Encoding::Utf16Be
        ));

        // Parity-aligned NULs, but the decode is all control characters.
        let control = [0x01, 0x00, 0x02, 0x00, 0x03, 0x00, 0x04, 0x00];
        assert!(!matches!(
            detect(&control).0,
            Encoding::Utf16Le | Encoding::Utf16Be
        ));

        // All zeros: both parities are zero, so it is not UTF-16 text.
        assert!(!matches!(
            detect(&[0u8; 32]).0,
            Encoding::Utf16Le | Encoding::Utf16Be
        ));
    }

    #[test]
    fn detect_latin1_and_empty() {
        // windows-1252 accented text: decoded as Latin-1 (windows-1252).
        let latin = encode_with(Encoding::Latin1, &"café naïve résumé ".repeat(20));
        assert_eq!(detect(&latin).0, Encoding::Latin1);

        // A lone 0xE9 is an incomplete (but valid-prefix) UTF-8 sequence, so
        // strict validation claims it as UTF-8; it must never panic.
        let (enc, _src, _bom) = detect(&[0xE9]);
        assert_eq!(enc, Encoding::Utf8);

        // Empty head: no signal at all.
        assert_eq!(
            detect(b""),
            (Encoding::Latin1, EncodingSource::Default, false)
        );
    }

    #[test]
    fn a_stamped_result_can_only_be_read_under_its_own_codec() {
        let stamped = Stamped::new(Encoding::Utf8, "caf\u{e9}");
        assert_eq!(stamped.stamp().encoding(), Encoding::Utf8);
        assert_eq!(stamped.into_value_if(Encoding::Utf8), Some("caf\u{e9}"));

        let stale = Stamped::new(Encoding::Utf8, "caf\u{e9}");
        assert_eq!(
            stale.into_value_if(Encoding::Utf16Le),
            None,
            "a result from another codec cannot be read"
        );
    }

    #[test]
    fn label_round_trip() {
        for enc in Encoding::ALL {
            assert_eq!(Encoding::from_label(enc.label()), Some(enc));
        }
        assert_eq!(Encoding::from_label("nope"), None);
        assert_eq!(Encoding::default(), Encoding::Utf8);
        assert!(Encoding::Utf16Le.is_utf16() && Encoding::Utf16Be.is_utf16());
        assert!(!Encoding::Utf8.is_utf16());
        assert!(Encoding::ShiftJis.is_8bit());
    }

    #[test]
    fn encode_text_utf16_uses_code_units_without_bom() {
        assert_eq!(
            Encoding::Utf16Le.encode_text("日本"),
            vec![0xE5, 0x65, 0x2C, 0x67]
        );
        assert_eq!(
            Encoding::Utf16Be.encode_text("日本"),
            vec![0x65, 0xE5, 0x67, 0x2C]
        );
        assert_eq!(
            Encoding::Utf16Le.encode_text("😀"),
            vec![0x3D, 0xD8, 0x00, 0xDE],
            "surrogate pair is two little-endian code units"
        );
        let (bytes, had_errors) = Encoding::ShiftJis.encode_text_checked("😀");
        assert!(had_errors, "Shift-JIS cannot represent the emoji");
        assert!(!bytes.is_empty(), "encoder still returns replacement bytes");
    }

    #[test]
    fn decode_bytes_round_trip_per_codec() {
        // (codec, sample mappable in that codec)
        let cases: &[(Encoding, &str)] = &[
            (Encoding::Utf8, "café 日本語 中文 한국어"),
            (Encoding::Utf16Le, "café 日本語 中文 한국어"),
            (Encoding::Utf16Be, "café 日本語 中文 한국어"),
            (Encoding::Latin1, "café Ñ ö ü"),
            (Encoding::ShiftJis, "日本語テスト半角"),
            (Encoding::Gbk, "中文漢字"),
            (Encoding::Big5, "繁體中文"),
            (Encoding::EucJp, "日本語"),
            (Encoding::EucKr, "한국어"),
            (Encoding::EucTw, "繁體中文"),
        ];
        for &(enc, s) in cases {
            let bytes = encode_with(enc, s);
            assert_eq!(decode_bytes(&bytes, enc), s, "codec {:?}", enc);
        }
    }

    #[test]
    fn decode_bytes_invalid_does_not_panic() {
        // windows-1252 never fails to decode: 0x81 (undefined in the codec)
        // maps to the C1 control U+0081, which the text view renders as the
        // visible `·` glyph (ENC-06). No byte can panic or vanish.
        let s = decode_bytes(b"a\x81b", Encoding::Latin1);
        assert_eq!(s, "a\u{0081}b");
        // A truncated multi-byte sequence in a legacy codec also just
        // replaces, never fails.
        let sjis = decode_bytes(&[0x93, 0x93], Encoding::ShiftJis);
        assert!(!sjis.is_empty());
    }

    #[test]
    fn convert_stream_utf8_to_utf16_le_with_bom() {
        let t = ConvertTransform {
            from: Encoding::Utf8,
            to: Encoding::Utf16Le,
            eol: None,
            from_has_bom: false,
            to_has_bom: true,
        };
        assert!(!t.is_identity());
        let mut stream = ConvertStream::new(&t);
        let mut out = Vec::new();
        stream.push("héllo".as_bytes(), &mut out);
        stream.finish(&mut out);
        assert_eq!(&out[..2], &[0xFF, 0xFE], "LE BOM first");
        let body = &out[2..];
        assert_eq!(
            body.len(),
            2 * "héllo".chars().count(),
            "one UTF-16 code unit (2 bytes) per BMP char"
        );
        // Round-trips back through the reverse transform.
        let back = ConvertTransform {
            from: Encoding::Utf16Le,
            to: Encoding::Utf8,
            eol: None,
            from_has_bom: true,
            to_has_bom: false,
        };
        let mut stream2 = ConvertStream::new(&back);
        let mut out2 = Vec::new();
        stream2.push(&out, &mut out2);
        stream2.finish(&mut out2);
        assert_eq!(out2, "héllo".as_bytes());
    }

    #[test]
    fn convert_stream_strips_source_bom() {
        // UTF-16LE with BOM -> UTF-8: the BOM must not survive as U+FEFF.
        let mut with_bom = vec![0xFF, 0xFE];
        with_bom.extend_from_slice(&encode_with(Encoding::Utf16Le, "ok"));
        let t = ConvertTransform {
            from: Encoding::Utf16Le,
            to: Encoding::Utf8,
            eol: None,
            from_has_bom: true,
            to_has_bom: false,
        };
        let mut stream = ConvertStream::new(&t);
        let mut out = Vec::new();
        stream.push(&with_bom, &mut out);
        stream.finish(&mut out);
        assert_eq!(out, b"ok");
    }

    #[test]
    fn convert_stream_eol_conversions() {
        let conv = |input: &str, eol: EolKind| -> Vec<u8> {
            let t = ConvertTransform {
                from: Encoding::Utf8,
                to: Encoding::Utf8,
                eol: Some(eol),
                from_has_bom: false,
                to_has_bom: false,
            };
            let mut stream = ConvertStream::new(&t);
            let mut out = Vec::new();
            stream.push(input.as_bytes(), &mut out);
            stream.finish(&mut out);
            out
        };
        assert_eq!(conv("a\nb\n", EolKind::Crlf), b"a\r\nb\r\n");
        assert_eq!(conv("a\r\nb\r\n", EolKind::Lf), b"a\nb\n");
        assert_eq!(conv("a\rb\r\nc", EolKind::Lf), b"a\nb\nc");
        // A lone trailing CR is still a terminator.
        assert_eq!(conv("a\r", EolKind::Crlf), b"a\r\n");
    }

    #[test]
    fn convert_stream_state_across_chunk_boundaries() {
        // Feed 3 bytes at a time: CR/LF pairs and multi-byte chars split mid-sequence.
        let input = "a\r\né日\nb\r\nc";
        let t = ConvertTransform {
            from: Encoding::Utf8,
            to: Encoding::Utf8,
            eol: Some(EolKind::Crlf),
            from_has_bom: false,
            to_has_bom: false,
        };
        let mut stream = ConvertStream::new(&t);
        let mut out = Vec::new();
        for chunk in input.as_bytes().chunks(3) {
            stream.push(chunk, &mut out);
        }
        stream.finish(&mut out);
        assert_eq!(out, "a\r\né日\r\nb\r\nc".as_bytes());

        // Same input through a UTF-16LE target with LF normalization.
        let t2 = ConvertTransform {
            from: Encoding::Utf8,
            to: Encoding::Utf16Le,
            eol: Some(EolKind::Lf),
            from_has_bom: false,
            to_has_bom: false,
        };
        let mut stream2 = ConvertStream::new(&t2);
        let mut out2 = Vec::new();
        stream2.push(input.as_bytes(), &mut out2);
        stream2.finish(&mut out2);
        let expected = {
            let mut e = Vec::new();
            for unit in "a\né日\nb\nc".encode_utf16() {
                e.extend_from_slice(&unit.to_le_bytes());
            }
            e
        };
        assert_eq!(out2, expected);
    }

    #[test]
    fn convert_stream_identity_detection() {
        let id = ConvertTransform {
            from: Encoding::Utf8,
            to: Encoding::Utf8,
            eol: None,
            from_has_bom: false,
            to_has_bom: false,
        };
        assert!(id.is_identity());
        let mut not_id = id;
        not_id.eol = Some(EolKind::Crlf);
        assert!(!not_id.is_identity());
        not_id.eol = None;
        not_id.to_has_bom = true;
        assert!(!not_id.is_identity());
    }

    #[test]
    fn convert_stream_multibyte_source_chunked() {
        // Shift-JIS source split mid-character across pushes.
        let src_text = "日本語のテキスト一行目二行目";
        let encoded = encode_with(Encoding::ShiftJis, src_text);
        let t = ConvertTransform {
            from: Encoding::ShiftJis,
            to: Encoding::Utf8,
            eol: None,
            from_has_bom: false,
            to_has_bom: false,
        };
        let mut stream = ConvertStream::new(&t);
        let mut out = Vec::new();
        for chunk in encoded.chunks(3) {
            stream.push(chunk, &mut out);
        }
        stream.finish(&mut out);
        assert_eq!(out, src_text.as_bytes());
    }
}
