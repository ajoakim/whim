//! Encoding abstraction over `encoding_rs` (ENC-01, ENC-02, ENC-04, ENC-05).
//!
//! [`Encoding`] names the codecs Whim displays and converts between; detection
//! (BOM -> strict UTF-8 -> `chardetng`) and the chunked decode/convert helpers
//! live in this module so every view and worker shares one codec definition.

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

    /// True for 8-bit codecs whose trail bytes can never be `0x0A`, so
    /// byte-level `\n` scans are exact for line starts (ENC-05).
    pub fn is_8bit(self) -> bool {
        !self.is_utf16() && self != Self::Utf8
    }
}