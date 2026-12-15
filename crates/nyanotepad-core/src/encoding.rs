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

    /// Decode raw bytes for display AND return a char-index -> raw-byte-offset map
    /// (length = `display.chars().count() + 1`, ending at `raw.len()`) plus a flag
    /// indicating whether any invalid byte sequences were encountered.
    pub fn decode_for_display_mapped(self, raw: &[u8]) -> (String, Vec<usize>, bool) {
        match self {
            Self::Utf8 | Self::Utf8Bom => decode_utf8_mapped(raw),
            Self::Utf16Le => decode_utf16_mapped(raw, true),
            Self::Utf16Be => decode_utf16_mapped(raw, false),
            _ => decode_legacy_mapped(self.encoding_rs(), raw),
        }
    }
}

/// Count logical line breaks (`\r\n` counts as 1, standalone `\n` or `\r` counts as 1)
/// respecting single-byte and UTF-16 LE/BE encodings.
pub fn scan_newlines_for_encoding(bytes: &[u8], encoding: TextEncoding) -> (u64, bool, bool) {
    if bytes.is_empty() {
        return (0, false, false);
    }
    if !encoding.is_utf16() {
        let starts_with_lf = bytes[0] == b'\n';
        let ends_with_cr = bytes[bytes.len() - 1] == b'\r';
        let mut count = 0u64;
        let mut pos = 0usize;
        while let Some(rel) = memchr::memchr2(b'\n', b'\r', &bytes[pos..]) {
            let idx = pos + rel;
            count += 1;
            if bytes[idx] == b'\r' && idx + 1 < bytes.len() && bytes[idx + 1] == b'\n' {
                pos = idx + 2;
            } else {
                pos = idx + 1;
            }
        }
        return (count, starts_with_lf, ends_with_cr);
    }

    let le = encoding == TextEncoding::Utf16Le;
    let read_u16 = |off: usize| -> u16 {
        if le {
            u16::from_le_bytes([bytes[off], bytes[off + 1]])
        } else {
            u16::from_be_bytes([bytes[off], bytes[off + 1]])
        }
    };
    let even_len = bytes.len() & !1;
    if even_len == 0 {
        return (0, false, false);
    }
    let starts_with_lf = read_u16(0) == 0x000A;
    let ends_with_cr = read_u16(even_len - 2) == 0x000D;
    let mut count = 0u64;
    let mut i = 0usize;
    while i < even_len {
        let u = read_u16(i);
        if u == 0x000D {
            count += 1;
            if i + 2 < even_len && read_u16(i + 2) == 0x000A {
                i += 4;
            } else {
                i += 2;
            }
        } else if u == 0x000A {
            count += 1;
            i += 2;
        } else {
            i += 2;
        }
    }
    (count, starts_with_lf, ends_with_cr)
}

/// Find the first newline in `bytes` respecting `encoding`.
/// Returns `Some((content_end_offset, next_line_start_offset))`.
pub fn find_next_newline(bytes: &[u8], encoding: TextEncoding) -> Option<(usize, usize)> {
    if !encoding.is_utf16() {
        let rel = memchr::memchr2(b'\n', b'\r', bytes)?;
        let next = if bytes[rel] == b'\r' && rel + 1 < bytes.len() && bytes[rel + 1] == b'\n' {
            rel + 2
        } else {
            rel + 1
        };
        return Some((rel, next));
    }

    let le = encoding == TextEncoding::Utf16Le;
    let even_len = bytes.len() & !1;
    let mut i = 0usize;
    while i < even_len {
        let u = if le {
            u16::from_le_bytes([bytes[i], bytes[i + 1]])
        } else {
            u16::from_be_bytes([bytes[i], bytes[i + 1]])
        };
        if u == 0x000D {
            let next = if i + 2 < even_len {
                let n = if le {
                    u16::from_le_bytes([bytes[i + 2], bytes[i + 3]])
                } else {
                    u16::from_be_bytes([bytes[i + 2], bytes[i + 3]])
                };
                if n == 0x000A { i + 4 } else { i + 2 }
            } else {
                i + 2
            };
            return Some((i, next));
        }
        if u == 0x000A {
            return Some((i, i + 2));
        }
        i += 2;
    }
    None
}

/// Find the byte offset immediately AFTER the last newline in `bytes` respecting `encoding`.
pub fn find_last_newline_end(bytes: &[u8], encoding: TextEncoding) -> Option<usize> {
    if !encoding.is_utf16() {
        let pos = memchr::memrchr2(b'\n', b'\r', bytes)?;
        return Some(pos + 1);
    }

    let le = encoding == TextEncoding::Utf16Le;
    let mut i = bytes.len() & !1;
    while i >= 2 {
        i -= 2;
        let u = if le {
            u16::from_le_bytes([bytes[i], bytes[i + 1]])
        } else {
            u16::from_be_bytes([bytes[i], bytes[i + 1]])
        };
        if u == 0x000A || u == 0x000D {
            return Some(i + 2);
        }
    }
    None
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

fn decode_utf8_mapped(raw: &[u8]) -> (String, Vec<usize>, bool) {
    if let Ok(valid) = std::str::from_utf8(raw) {
        let mut map = Vec::with_capacity(valid.chars().count() + 1);
        for (b, _) in valid.char_indices() {
            map.push(b);
        }
        map.push(raw.len());
        return (valid.to_string(), map, false);
    }

    let mut out = String::with_capacity(raw.len());
    let mut map = Vec::with_capacity(raw.len() + 1);
    let mut base = 0usize;
    let mut bytes = raw;
    let mut has_invalid = false;

    while !bytes.is_empty() {
        match std::str::from_utf8(bytes) {
            Ok(valid) => {
                for (b, ch) in valid.char_indices() {
                    map.push(base + b);
                    out.push(ch);
                }
                break;
            }
            Err(err) => {
                has_invalid = true;
                let valid_len = err.valid_up_to();
                if valid_len > 0 {
                    // SAFETY: validated by std::str::from_utf8
                    let valid = unsafe { std::str::from_utf8_unchecked(&bytes[..valid_len]) };
                    for (b, ch) in valid.char_indices() {
                        map.push(base + b);
                        out.push(ch);
                    }
                }
                let invalid_len = err.error_len().unwrap_or(bytes.len() - valid_len);
                for i in 0..invalid_len {
                    let b_off = base + valid_len + i;
                    let token = format!("<0x{:02X}>", bytes[valid_len + i]);
                    for ch in token.chars() {
                        map.push(b_off);
                        out.push(ch);
                    }
                }
                let advance = valid_len + invalid_len;
                base += advance;
                bytes = &bytes[advance..];
            }
        }
    }
    map.push(raw.len());
    (out, map, has_invalid)
}

fn decode_utf16_mapped(raw: &[u8], little_endian: bool) -> (String, Vec<usize>, bool) {
    let mut out = String::with_capacity(raw.len() / 2);
    let mut map = Vec::with_capacity(raw.len() / 2 + 1);
    let mut has_invalid = false;
    let mut i = 0usize;

    while i + 1 < raw.len() {
        let u = if little_endian {
            u16::from_le_bytes([raw[i], raw[i + 1]])
        } else {
            u16::from_be_bytes([raw[i], raw[i + 1]])
        };
        if (0xD800..=0xDBFF).contains(&u) && i + 3 < raw.len() {
            let low = if little_endian {
                u16::from_le_bytes([raw[i + 2], raw[i + 3]])
            } else {
                u16::from_be_bytes([raw[i + 2], raw[i + 3]])
            };
            if (0xDC00..=0xDFFF).contains(&low) {
                let code = 0x10000 + (((u as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                if let Some(ch) = char::from_u32(code) {
                    map.push(i);
                    out.push(ch);
                    i += 4;
                    continue;
                }
            }
            has_invalid = true;
            map.push(i);
            out.push('\u{FFFD}');
            i += 2;
        } else if (0xDC00..=0xDFFF).contains(&u) {
            has_invalid = true;
            map.push(i);
            out.push('\u{FFFD}');
            i += 2;
        } else {
            let ch = char::from_u32(u as u32).unwrap_or('\u{FFFD}');
            map.push(i);
            out.push(ch);
            i += 2;
        }
    }

    if i < raw.len() {
        has_invalid = true;
        let token = format!("<0x{:02X}>", raw[i]);
        for ch in token.chars() {
            map.push(i);
            out.push(ch);
        }
    }
    map.push(raw.len());
    (out, map, has_invalid)
}

fn decode_legacy_mapped(encoding: &'static Encoding, raw: &[u8]) -> (String, Vec<usize>, bool) {
    let mut decoder = encoding.new_decoder();
    let mut out = String::with_capacity(raw.len());
    let mut map = Vec::with_capacity(raw.len() + 1);
    let mut has_invalid = false;
    let mut pos = 0usize;
    let mut char_buf = [0u8; 16];

    while pos < raw.len() {
        // Fast path for ASCII bytes
        if raw[pos] < 0x80 {
            map.push(pos);
            out.push(raw[pos] as char);
            pos += 1;
            continue;
        }
        let start = pos;
        let mut emitted = false;
        // Feed 1..=4 bytes until decoder emits a character
        while pos < raw.len() {
            let (res, read, written, had_err) =
                decoder.decode_to_utf8(&raw[pos..pos + 1], &mut char_buf, pos + 1 == raw.len());
            if had_err {
                has_invalid = true;
            }
            pos += read.max(1);
            if written > 0 {
                if let Ok(s) = std::str::from_utf8(&char_buf[..written]) {
                    for ch in s.chars() {
                        map.push(start);
                        out.push(ch);
                    }
                }
                emitted = true;
                break;
            }
            if matches!(res, encoding_rs::CoderResult::OutputFull) {
                break;
            }
        }
        if !emitted && pos == raw.len() {
            let (_, _, written, had_err) = decoder.decode_to_utf8(&[], &mut char_buf, true);
            if had_err {
                has_invalid = true;
            }
            if written > 0
                && let Ok(s) = std::str::from_utf8(&char_buf[..written])
            {
                for ch in s.chars() {
                    map.push(start);
                    out.push(ch);
                }
            }
        }
    }

    map.push(raw.len());
    (out, map, has_invalid)
}
