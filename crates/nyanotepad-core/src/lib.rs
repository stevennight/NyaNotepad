pub mod buffer;
pub mod checkpoint;
pub mod diff;
pub mod encoding;
pub mod error;
pub mod index;
pub mod io;
pub mod markdown;
pub mod paths;
pub mod recovery;
pub mod search;
pub mod session;
pub mod source;
pub mod text_tools;

use crate::buffer::DocumentBuffer;
use crate::encoding::{LineEnding, TextEncoding};
use crate::error::{CoreError, Result};
use crate::index::LineIndex;
use crate::source::PagedFileSource;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A line-aligned editable byte window inside a large `Document`, allowing seamless
/// `text_editor` editing on multi-GB files with O(window_size) memory.
#[derive(Debug, Clone)]
pub struct EditableWindow {
    pub start_byte: u64,
    pub byte_len: u64,
    pub approx_start_line: u64,
    pub text_lf: String,
}

/// High-level headless Document facade used by both tests and GUI frontends.
pub struct Document {
    path: Option<PathBuf>,
    encoding: TextEncoding,
    line_ending: LineEnding,
    buffer: DocumentBuffer,
    line_index: LineIndex,
}

impl Document {
    pub fn new_untitled() -> Self {
        Self {
            path: None,
            encoding: TextEncoding::Utf8,
            line_ending: LineEnding::Lf,
            buffer: DocumentBuffer::empty(),
            line_index: LineIndex::empty(),
        }
    }

    /// Open a file of any size (10 KB to multi-GB) in O(1) time.
    /// Reads only up to 64 KiB for encoding/EOL sniffing and 512 KiB for initial viewport indexing.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let source = Arc::new(PagedFileSource::open(&path)?);

        let sniff_len = source.len().min(64 * 1024) as usize;
        let mut sample = vec![0u8; sniff_len];
        if sniff_len > 0 {
            source.read_exact_at(0, &mut sample)?;
        }
        let encoding = TextEncoding::detect(&sample);
        let line_ending = LineEnding::detect(&sample, encoding);

        let line_index = LineIndex::scan_initial(&source)?;
        let buffer = DocumentBuffer::from_paged_source(source)?;

        Ok(Self {
            path: Some(path),
            encoding,
            line_ending,
            buffer,
            line_index,
        })
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn encoding(&self) -> TextEncoding {
        self.encoding
    }

    pub fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    pub fn total_bytes(&self) -> u64 {
        self.buffer.total_bytes()
    }

    pub fn is_dirty(&self) -> bool {
        self.buffer.is_dirty()
    }

    pub fn buffer(&self) -> &DocumentBuffer {
        &self.buffer
    }

    pub fn buffer_mut(&mut self) -> &mut DocumentBuffer {
        &mut self.buffer
    }

    pub fn line_index(&self) -> &LineIndex {
        &self.line_index
    }

    /// Run full SIMD background-capable line indexing over the original backing file.
    pub fn build_full_line_index(&mut self) -> Result<()> {
        if let Some(src) = self.buffer.original_source().cloned() {
            self.line_index = LineIndex::build_full(&src, None, None)?;
        }
        Ok(())
    }

    /// Resolve a 1-based line number to its starting byte offset using the sparse `LineIndex`
    /// plus a bounded local `memchr` scan from the nearest checkpoint.
    pub fn byte_offset_of_line(&mut self, target_line_1based: u64) -> Result<u64> {
        let target_zero = target_line_1based.saturating_sub(1);
        if target_zero == 0 || self.total_bytes() == 0 {
            return Ok(0);
        }
        if !self.line_index.is_complete() && target_zero >= self.line_index.total_lines() {
            self.build_full_line_index()?;
        }

        let cp = self.line_index.checkpoint_for_line(target_zero);
        let mut cur_line = cp.line_index;
        let mut cur_off = cp.byte_offset;
        let total = self.total_bytes();
        let mut buf = vec![0u8; 256 * 1024];

        while cur_line < target_zero && cur_off < total {
            let n = self.buffer.read_into(cur_off, &mut buf)?;
            if n == 0 {
                break;
            }
            let chunk = &buf[..n];
            let mut pos = 0usize;
            while cur_line < target_zero {
                let Some(rel) = memchr::memchr(b'\n', &chunk[pos..]) else {
                    break;
                };
                pos += rel + 1;
                cur_line += 1;
                if cur_line == target_zero {
                    return Ok(cur_off + pos as u64);
                }
            }
            cur_off += n as u64;
        }

        Ok(cur_off.min(total))
    }

    /// Insert UTF-8 text at byte offset `offset`, validating representability in the document's encoding.
    pub fn insert_str(&mut self, offset: u64, text: &str) -> Result<()> {
        if self.encoding.is_utf16() && offset % 2 != 0 {
            return Err(CoreError::UnalignedOffset { offset });
        }
        let encoded = self.encoding.encode_checked(text)?;
        self.buffer.insert_bytes(offset, &encoded)
    }

    /// Read a viewport window of up to `max_lines` lines starting around `start_byte_offset`,
    /// truncating individual super-long lines to `max_line_bytes` to prevent text-shaper freezes.
    pub fn read_viewport_lines(
        &self,
        start_byte_offset: u64,
        max_lines: usize,
        max_line_bytes: usize,
    ) -> Result<Vec<String>> {
        if self.total_bytes() == 0 || start_byte_offset >= self.total_bytes() {
            return Ok(Vec::new());
        }

        // Align to start of current line by scanning backwards up to 4 KiB
        let probe_start = start_byte_offset.saturating_sub(4096);
        let back_len = (start_byte_offset - probe_start) as usize;
        let aligned_start = if back_len > 0 && start_byte_offset > 0 {
            let back = self.buffer.read_range(probe_start, back_len)?;
            if let Some(last_nl) = memchr::memrchr(b'\n', &back) {
                probe_start + last_nl as u64 + 1
            } else {
                probe_start
            }
        } else {
            start_byte_offset
        };

        // Read a bounded window (never more than max_lines * max_line_bytes or 256 KiB)
        let window_bytes = (max_lines.saturating_mul(max_line_bytes.min(4096))).clamp(4096, 256 * 1024);
        let raw = self.buffer.read_range(aligned_start, window_bytes)?;

        let mut lines = Vec::with_capacity(max_lines);
        let mut pos = 0usize;
        while pos < raw.len() && lines.len() < max_lines {
            let slice = &raw[pos..];
            let (line_end, next_pos) = match memchr::memchr2(b'\n', b'\r', slice) {
                Some(rel) => {
                    let next = if slice[rel] == b'\r'
                        && rel + 1 < slice.len()
                        && slice[rel + 1] == b'\n'
                    {
                        pos + rel + 2
                    } else {
                        pos + rel + 1
                    };
                    (pos + rel, next)
                }
                None => (raw.len(), raw.len()),
            };

            let line_raw = &raw[pos..line_end.min(pos + max_line_bytes)];
            let mut decoded = self.encoding.decode_for_display(line_raw);
            if line_end - pos > max_line_bytes {
                decoded.push_str(" …[long line sliced]");
            }
            lines.push(decoded);
            pos = next_pos;
        }

        Ok(lines)
    }

    pub fn save(&mut self) -> Result<u64> {
        let target = self.path.clone().ok_or(CoreError::NoFilePath)?;
        let written = io::save_buffer_atomically(&mut self.buffer, &target)?;
        self.build_full_line_index()?;
        Ok(written)
    }

    pub fn save_as(&mut self, target: impl AsRef<Path>) -> Result<u64> {
        let target = target.as_ref().to_path_buf();
        let written = io::save_buffer_atomically(&mut self.buffer, &target)?;
        self.path = Some(target);
        self.build_full_line_index()?;
        Ok(written)
    }

    pub fn set_encoding(&mut self, encoding: TextEncoding) {
        self.encoding = encoding;
    }

    pub fn set_line_ending(&mut self, line_ending: LineEnding) {
        self.line_ending = line_ending;
    }

    /// Check if the backing file on disk changed externally (via fast sample fingerprint).
    pub fn has_changed_on_disk(&self) -> Result<bool> {
        let Some(src) = self.buffer.original_source() else {
            return Ok(false);
        };
        src.has_changed_on_disk()
    }

    /// Reload clean or user-confirmed document from disk.
    pub fn reload_from_disk(&mut self) -> Result<()> {
        let Some(path) = self.path.clone() else {
            return Err(CoreError::NoFilePath);
        };
        let fresh = Self::open(&path)?;
        *self = fresh;
        Ok(())
    }

    /// Read full document text for normal-sized files (`<= max_bytes`) with lossless display decoding.
    pub fn read_all_for_display(&self, max_bytes: usize) -> Result<Option<String>> {
        if self.total_bytes() > max_bytes as u64 {
            return Ok(None);
        }
        let raw = self.buffer.read_range(0, self.total_bytes() as usize)?;
        let stripped = if !self.encoding.bom_bytes().is_empty()
            && raw.starts_with(self.encoding.bom_bytes())
        {
            &raw[self.encoding.bom_bytes().len()..]
        } else {
            &raw[..]
        };
        Ok(Some(self.encoding.decode_for_display(stripped)))
    }

    /// Replace buffer contents from edited UTF-8 string (used when syncing normal-mode editor buffer),
    /// restoring the document's selected `LineEnding` and `TextEncoding` (with BOM if configured).
    pub fn replace_all_from_editor_text(&mut self, lf_text: &str) -> Result<()> {
        let normalized = match self.line_ending {
            LineEnding::CrLf => lf_text.replace('\n', "\r\n"),
            LineEnding::Cr => lf_text.replace('\n', "\r"),
            LineEnding::Lf | LineEnding::Mixed => lf_text.to_string(),
        };
        let mut encoded = Vec::new();
        encoded.extend_from_slice(self.encoding.bom_bytes());
        encoded.extend_from_slice(&self.encoding.encode_checked(&normalized)?);

        let cur_len = self.buffer.total_bytes();
        if cur_len > 0 {
            self.buffer.delete_range(0, cur_len)?;
        }
        if !encoded.is_empty() {
            self.buffer.insert_bytes(0, &encoded)?;
        }
        Ok(())
    }

    /// Read a line-aligned editable window (~64 KiB) around `approx_byte_offset` so huge files
    /// can be edited directly inside a real text editor without loading the full file into RAM.
    pub fn read_editable_window(
        &self,
        approx_byte_offset: u64,
        window_bytes: usize,
    ) -> Result<EditableWindow> {
        let total = self.total_bytes();
        if total == 0 {
            return Ok(EditableWindow {
                start_byte: 0,
                byte_len: 0,
                approx_start_line: 1,
                text_lf: String::new(),
            });
        }

        let clamped = approx_byte_offset.min(total.saturating_sub(1));
        // Align start backwards to line boundary (up to 4 KiB)
        let probe_start = clamped.saturating_sub(4096);
        let back_len = (clamped - probe_start) as usize;
        let start_byte = if back_len > 0 && clamped > 0 {
            let back = self.buffer.read_range(probe_start, back_len)?;
            if let Some(last_nl) = memchr::memrchr(b'\n', &back) {
                probe_start + last_nl as u64 + 1
            } else {
                probe_start
            }
        } else {
            0
        };

        let raw = self.buffer.read_range(start_byte, window_bytes.max(8192))?;
        let at_eof = start_byte + raw.len() as u64 >= total;

        // Align end to the last newline if not at EOF so we never split a line or UTF-8 char
        let slice_len = if at_eof {
            raw.len()
        } else if let Some(last_nl) = memchr::memrchr(b'\n', &raw) {
            last_nl + 1
        } else {
            raw.len()
        };

        let slice = &raw[..slice_len];
        let decoded = self.encoding.decode_for_display(slice);
        let text_lf = decoded.replace("\r\n", "\n").replace('\r', "\n");

        // Estimate 1-based starting line number from ratio or exact index
        let approx_start_line = if start_byte == 0 {
            1
        } else if self.line_index.is_complete() {
            let total_lines = self.line_index.total_lines().max(1);
            (((start_byte as f64 / total as f64) * total_lines as f64) as u64).max(1)
        } else {
            // Rough estimate (~120 bytes/line) until full index completes
            (start_byte / 120).max(1) + 1
        };

        Ok(EditableWindow {
            start_byte,
            byte_len: slice_len as u64,
            approx_start_line,
            text_lf,
        })
    }

    /// Commit an edited sliding window back into the Piece Table without touching the rest of the file.
    pub fn commit_editable_window(
        &mut self,
        start_byte: u64,
        orig_byte_len: u64,
        edited_lf_text: &str,
    ) -> Result<u64> {
        let normalized = match self.line_ending {
            LineEnding::CrLf => edited_lf_text.replace('\n', "\r\n"),
            LineEnding::Cr => edited_lf_text.replace('\n', "\r"),
            LineEnding::Lf | LineEnding::Mixed => edited_lf_text.to_string(),
        };
        let encoded = self.encoding.encode_checked(&normalized)?;
        if orig_byte_len > 0 {
            self.buffer.delete_range(start_byte, orig_byte_len)?;
        }
        if !encoded.is_empty() {
            self.buffer.insert_bytes(start_byte, &encoded)?;
        }
        Ok(encoded.len() as u64)
    }
}
