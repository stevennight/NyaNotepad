use crate::error::{CoreError, Result};
use encoding_rs::{BIG5, Encoding, GB18030, GBK, SHIFT_JIS, UTF_8, UTF_16BE, UTF_16LE};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TextEncoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    Gbk,
    Gb18030,
    Big5,
    ShiftJis,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LineEnding {
    Lf,
    CrLf,
    Cr,
    Mixed,
}

impl TextEncoding {
    pub fn name(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf8Bom => "UTF-8 BOM",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
            Self::Gbk => "GBK",
            Self::Gb18030 => "GB18030",
            Self::Big5 => "Big5",
            Self::ShiftJis => "Shift-JIS",
        }
    }

    pub fn bom_bytes(self) -> &'static [u8] {
        match self {
            Self::Utf8Bom => &[0xEF, 0xBB, 0xBF],
            Self::Utf16Le => &[0xFF, 0xFE],
            Self::Utf16Be => &[0xFE, 0xFF],
            _ => &[],
        }
    }

    pub fn code_unit_bytes(self) -> usize {
        match self {
            Self::Utf16Le | Self::Utf16Be => 2,
            _ => 1,
        }
    }

    pub fn is_utf16(self) -> bool {
        matches!(self, Self::Utf16Le | Self::Utf16Be)
    }

    fn encoding_rs(self) -> &'static Encoding {
        match self {
            Self::Utf8 | Self::Utf8Bom => UTF_8,
            Self::Utf16Le => UTF_16LE,
            Self::Utf16Be => UTF_16BE,
            Self::Gbk => GBK,
            Self::Gb18030 => GB18030,
            Self::Big5 => BIG5,
            Self::ShiftJis => SHIFT_JIS,
        }
    }

    /// Detect encoding from a file's leading sample (typically up to 64 KiB).
    pub fn detect(sample: &[u8]) -> Self {
        if sample.starts_with(&[0xEF, 0xBB, 0xBF]) {
            return Self::Utf8Bom;
        }
        if sample.starts_with(&[0xFF, 0xFE]) {
            return Self::Utf16Le;
        }
        if sample.starts_with(&[0xFE, 0xFF]) {
            return Self::Utf16Be;
        }
        if sample.is_empty() || std::str::from_utf8(sample).is_ok() {
            return Self::Utf8;
        }

        // Check if sample looks like UTF-8 except for a truncated trailing multi-byte sequence
        if let Err(err) = std::str::from_utf8(sample)
            && err.error_len().is_none()
            && err.valid_up_to() > 0
        {
            return Self::Utf8;
        }

        let mut detector =
            chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Deny);
        detector.feed(sample, true);
        let guessed = detector.guess(None, chardetng::Utf8Detection::Allow);
        if guessed == UTF_8 {
            Self::Utf8
        } else if guessed == GB18030 {
            Self::Gb18030
        } else if guessed == GBK {
            Self::Gbk
        } else if guessed == BIG5 {
            Self::Big5
        } else if guessed == SHIFT_JIS {
            Self::ShiftJis
        } else if guessed == UTF_16LE {
            Self::Utf16Le
        } else if guessed == UTF_16BE {
            Self::Utf16Be
        } else {
            Self::Utf8
        }
    }

    /// Decode raw bytes for viewport display without mutating underlying bytes.
    /// For UTF-8, invalid byte sequences are rendered as visible `<0xXX>` tokens
    /// so users can see corrupt bytes while keeping untouched bytes 100% lossless.
    pub fn decode_for_display(self, raw: &[u8]) -> String {
        match self {
            Self::Utf8 | Self::Utf8Bom => decode_utf8_with_hex_placeholders(raw),
            Self::Utf16Le => decode_utf16(raw, true),
            Self::Utf16Be => decode_utf16(raw, false),
            _ => {
                let (cow, _, _) = self.encoding_rs().decode(raw);
                cow.into_owned()
            }
        }
    }

    /// Encode UTF-8 text into this document's target encoding.
    /// Refuses to silently substitute `?` for unmappable characters (e.g. Emoji in GBK).
    pub fn encode_checked(self, text: &str) -> Result<Vec<u8>> {
        match self {
            Self::Utf8 | Self::Utf8Bom => Ok(text.as_bytes().to_vec()),
            Self::Utf16Le => {
                let mut out = Vec::with_capacity(text.len() * 2);
                for u in text.encode_utf16() {
                    out.extend_from_slice(&u.to_le_bytes());
                }
                Ok(out)
            }
            Self::Utf16Be => {
                let mut out = Vec::with_capacity(text.len() * 2);
                for u in text.encode_utf16() {
                    out.extend_from_slice(&u.to_be_bytes());
                }
                Ok(out)
            }
            _ => {
                let (cow, _, had_unmappable) = self.encoding_rs().encode(text);
                if had_unmappable {
                    let sample: String = text.chars().take(16).collect();
                    return Err(CoreError::UnmappableCharacters {
                        encoding: self.name().to_string(),
                        sample,
                    });
                }
                Ok(cow.into_owned())
            }
        }
    }

    pub fn newline_bytes(self, eol: LineEnding) -> Vec<u8> {
        let s = match eol {
            LineEnding::Lf | LineEnding::Mixed => "\n",
            LineEnding::CrLf => "\r\n",
            LineEnding::Cr => "\r",
        };
        // ASCII newline is always representable in every supported encoding.
        self.encode_checked(s).expect("ASCII newline must encode")
    }
}

impl LineEnding {
    pub fn name(self) -> &'static str {
        match self {
            Self::Lf => "LF",
            Self::CrLf => "CRLF",
            Self::Cr => "CR",
            Self::Mixed => "Mixed",
        }
    }

    pub fn detect(sample: &[u8], encoding: TextEncoding) -> Self {
        let mut lf = 0usize;
        let mut crlf = 0usize;
        let mut cr = 0usize;

        if encoding.is_utf16() {
            let le = encoding == TextEncoding::Utf16Le;
            let mut i = 0;
            while i + 1 < sample.len() {
                let unit = if le {
                    u16::from_le_bytes([sample[i], sample[i + 1]])
                } else {
                    u16::from_be_bytes([sample[i], sample[i + 1]])
                };
                if unit == 0x000D {
                    if i + 3 < sample.len() {
                        let next = if le {
                            u16::from_le_bytes([sample[i + 2], sample[i + 3]])
                        } else {
                            u16::from_be_bytes([sample[i + 2], sample[i + 3]])
                        };
                        if next == 0x000A {
                            crlf += 1;
                            i += 4;
                            continue;
                        }
                    }
                    cr += 1;
                } else if unit == 0x000A {
                    lf += 1;
                }
                i += 2;
            }
        } else {
            let mut i = 0;
            while i < sample.len() {
                if sample[i] == b'\r' {
                    if i + 1 < sample.len() && sample[i + 1] == b'\n' {
                        crlf += 1;
                        i += 2;
                        continue;
                    }
                    cr += 1;
                } else if sample[i] == b'\n' {
                    lf += 1;
                }
                i += 1;
            }
        }

        match (lf > 0, crlf > 0, cr > 0) {
            (false, false, false) => Self::Lf,
            (true, false, false) => Self::Lf,
            (false, true, false) => Self::CrLf,
            (false, false, true) => Self::Cr,
            _ => Self::Mixed,
        }
    }
}

fn decode_utf8_with_hex_placeholders(mut bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    while !bytes.is_empty() {
        match std::str::from_utf8(bytes) {
            Ok(valid) => {
                out.push_str(valid);
                break;
            }
            Err(err) => {
                let valid_len = err.valid_up_to();
                if valid_len > 0 {
                    // SAFETY: validated by std::str::from_utf8
                    out.push_str(unsafe { std::str::from_utf8_unchecked(&bytes[..valid_len]) });
                }
                let invalid_len = err.error_len().unwrap_or(bytes.len() - valid_len);
                for &b in &bytes[valid_len..valid_len + invalid_len] {
                    out.push_str(&format!("<0x{b:02X}>"));
                }
                bytes = &bytes[valid_len + invalid_len..];
            }
        }
    }
    out
}

fn decode_utf16(raw: &[u8], little_endian: bool) -> String {
    let mut units = Vec::with_capacity(raw.len() / 2);
    let mut i = 0;
    while i + 1 < raw.len() {
        let u = if little_endian {
            u16::from_le_bytes([raw[i], raw[i + 1]])
        } else {
            u16::from_be_bytes([raw[i], raw[i + 1]])
        };
        units.push(u);
        i += 2;
    }
    let mut s = String::from_utf16_lossy(&units);
    if i < raw.len() {
        s.push_str(&format!("<0x{:02X}>", raw[i]));
    }
    s
}
