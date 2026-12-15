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

use crate::buffer::{BufferSnapshot, DocumentBuffer, EditOp, PieceSource};
use crate::encoding::{
    LineEnding, TextEncoding, find_last_newline_end, find_next_newline,
};
use crate::error::{CoreError, Result};
use crate::index::LineIndex;
use crate::source::PagedFileSource;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A line-aligned editable byte window inside a large `Document` (kept for compatibility).
#[derive(Debug, Clone)]
pub struct EditableWindow {
    pub start_byte: u64,
    pub byte_len: u64,
    pub approx_start_line: u64,
    pub text_lf: String,
}

/// A single decoded logical line for the unified virtual viewport renderer.
/// Works identically for 0 B untitled buffers and multi-GB files.
#[derive(Debug, Clone)]
pub struct ViewportLine {
    /// 0-based logical line index (exact when indexed, estimated while background indexing runs).
    pub line_index: u64,
    /// True if `line_index` is exact; false if provisionally estimated before full index completes.
    pub line_index_exact: bool,
    /// Inclusive starting byte offset in `DocumentBuffer`.
    pub byte_start: u64,
    /// Exclusive byte offset before the line ending (`\r\n`, `\n`, or `\r`).
    pub byte_end_content: u64,
    /// Exclusive byte offset after the line ending (start of next line, or `total_bytes`).
    pub byte_end_full: u64,
    /// Display-decoded text (without trailing newline).
    pub text: String,
    /// Maps each char index `0..=text.chars().count()` to its raw byte offset relative to `byte_start`.
    pub char_byte_offsets: Vec<usize>,
    /// True when this line exceeded `max_line_bytes` and was sliced for viewport safety.
    pub truncated: bool,
    /// True when this line contains invalid byte sequences rendered as `<0xXX>`.
    pub has_invalid_bytes: bool,
}

impl ViewportLine {
    /// Convert a 0-based char column within `self.text` to an exact byte offset in the `Document`.
    pub fn byte_offset_for_char(&self, char_idx: usize) -> u64 {
        if self.char_byte_offsets.is_empty() {
            return self.byte_start;
        }
        let clamped = char_idx.min(self.char_byte_offsets.len() - 1);
        self.byte_start + self.char_byte_offsets[clamped] as u64
    }

    /// Convert a UTF-8 byte offset inside `self.text` (as returned by `cosmic_text` / `hit_test`)
    /// to an exact byte offset in the `Document`.
    pub fn byte_offset_for_display_byte(&self, display_byte_idx: usize) -> u64 {
        let clamped = display_byte_idx.min(self.text.len());
        let char_idx = self.text[..clamped].chars().count();
        self.byte_offset_for_char(char_idx)
    }

    /// Convert a document byte offset on this line to a 0-based char column in `self.text`.
    pub fn char_index_for_byte(&self, byte_offset: u64) -> usize {
        if byte_offset <= self.byte_start || self.char_byte_offsets.len() <= 1 {
            return 0;
        }
        let rel = byte_offset.saturating_sub(self.byte_start) as usize;
        let max_char = self.char_byte_offsets.len() - 1;
        if rel >= self.char_byte_offsets[max_char] {
            return max_char;
        }
        match self.char_byte_offsets.binary_search(&rel) {
            Ok(mut idx) => {
                // If multiple display chars share the same raw byte (e.g. `<0xFF>`), snap to the first
                while idx > 0 && self.char_byte_offsets[idx - 1] == rel {
                    idx -= 1;
                }
                idx
            }
            Err(insert_pos) => insert_pos.saturating_sub(1),
        }
    }

    /// Convert a document byte offset on this line to a UTF-8 byte offset in `self.text`.
    pub fn display_byte_for_doc_byte(&self, byte_offset: u64) -> usize {
        let char_idx = self.char_index_for_byte(byte_offset);
        self.text
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(self.text.len())
    }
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

        let line_index = LineIndex::scan_initial_with_encoding(&source, encoding)?;
        let mut buffer = DocumentBuffer::from_paged_source_with_encoding(source, encoding)?;
        if line_index.is_complete() {
            let _ = buffer.populate_original_line_breaks(&line_index);
        }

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

    pub fn revision(&self) -> u64 {
        self.buffer.revision()
    }

    pub fn is_dirty(&self) -> bool {
        self.buffer.is_dirty()
    }

    pub fn is_indexed(&self) -> bool {
        self.buffer.exact_line_count().is_some()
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

    pub fn snapshot(&self) -> BufferSnapshot {
        self.buffer.snapshot(self.encoding, self.line_ending)
    }

    /// Byte offset where visible text begins (skips BOM if present at byte 0).
    pub fn content_start_byte(&self) -> u64 {
        let bom = self.encoding.bom_bytes();
        if bom.is_empty() || self.total_bytes() < bom.len() as u64 {
            return 0;
        }
        if let Ok(head) = self.buffer.read_range(0, bom.len())
            && head.as_slice() == bom
        {
            return bom.len() as u64;
        }
        0
    }

    /// Exact total logical line count (>= 1) if all pieces are indexed.
    pub fn total_lines_exact(&self) -> Option<u64> {
        self.buffer.exact_line_count().map(|n| n.max(1))
    }

    /// Total line count for scrollbars: exact when indexed, proportional estimate before background indexing finishes.
    pub fn estimated_total_lines(&self) -> u64 {
        if let Some(exact) = self.total_lines_exact() {
            return exact;
        }
        self.line_index.estimated_total_lines().max(1)
    }

    /// Run full SIMD background-capable line indexing over the original backing file.
    pub fn build_full_line_index(&mut self) -> Result<()> {
        if let Some(src) = self.buffer.original_source().cloned() {
            let idx = LineIndex::build_full_with_encoding(&src, self.encoding, None, None)?;
            self.install_full_line_index(idx)?;
        }
        Ok(())
    }

    /// Install a `LineIndex` built on a background thread and populate exact piece line counts.
    pub fn install_full_line_index(&mut self, index: LineIndex) -> Result<()> {
        self.line_index = index;
        if self.line_index.is_complete() {
            self.buffer.populate_original_line_breaks(&self.line_index)?;
        }
        Ok(())
    }

    fn refresh_missing_piece_breaks(&mut self) {
        if self.line_index.is_complete() {
            let _ = self.buffer.populate_original_line_breaks(&self.line_index);
        }
    }

    /// Non-blocking O(log C + local scan) resolution from 0-based line index to byte offset.
    /// Never blocks the UI thread with synchronous full-file indexing.
    /// Returns `(byte_offset, resolved_line_0based, is_exact)`.
    pub fn byte_offset_of_line_fast(&self, target_line_0based: u64) -> Result<(u64, u64, bool)> {
        let content_start = self.content_start_byte();
        let total = self.total_bytes();
        if target_line_0based == 0 || total <= content_start {
            return Ok((content_start, 0, true));
        }

        // Fast exact path when all pieces have known line_breaks (always true for <=512KB and after background indexing!)
        if self.buffer.exact_line_count().is_some() {
            let off = self.exact_byte_offset_of_line_0based(target_line_0based)?;
            return Ok((off, target_line_0based, true));
        }

        // Before background indexing finishes: if target is inside the initially scanned 512 KiB prefix, exact!
        if target_line_0based < self.line_index.total_lines().saturating_sub(1) {
            let off = self.scan_from_checkpoint_in_buffer(target_line_0based)?;
            return Ok((off, target_line_0based, true));
        }

        // Proportional fallback aligned cleanly to a line start (UTF-16 safe)
        let est_total = self.estimated_total_lines().max(1);
        let ratio = (target_line_0based as f64 / est_total as f64).clamp(0.0, 1.0);
        let mut approx = ((total as f64) * ratio) as u64;
        if self.encoding.is_utf16() {
            approx &= !1;
        }
        let aligned = self.align_to_line_start(approx.max(content_start))?;
        Ok((aligned, target_line_0based, false))
    }

    fn exact_byte_offset_of_line_0based(&self, target_line: u64) -> Result<u64> {
        let content_start = self.content_start_byte();
        let mut cur_line = 0u64;
        let mut cur_doc_off = 0u64;
        let mut prev_ended_cr = false;

        for piece in self.buffer.pieces() {
            let mut piece_breaks = piece.line_breaks.unwrap_or(0);
            let skip_leading_lf = prev_ended_cr && piece.starts_with_lf;
            if skip_leading_lf {
                piece_breaks = piece_breaks.saturating_sub(1);
            }
            if cur_line + piece_breaks < target_line {
                cur_line += piece_breaks;
                cur_doc_off += piece.len;
                prev_ended_cr = piece.ends_with_cr;
                continue;
            }

            // Target line starts inside (or immediately after) this piece!
            let step = if self.encoding.is_utf16() { 2u64 } else { 1u64 };
            let mut local_start = if skip_leading_lf { step } else { 0 };
            if cur_doc_off == 0 && local_start < content_start {
                local_start = content_start.min(piece.len);
            }

            // If this is a large Original piece and LineIndex is complete, jump to nearest checkpoint inside this piece!
            if piece.source == PieceSource::Original
                && self.line_index.is_complete()
                && piece.len > 64 * 1024
                && let Some(src) = self.buffer.original_source()
            {
                let orig_begin = piece.offset + local_start;
                let (orig_begin_line, _) = self.line_index.line_at_byte_in_source(src, orig_begin)?;
                let needed_in_piece = target_line - cur_line;
                let target_orig_line = orig_begin_line + needed_in_piece;
                let cp = self.line_index.checkpoint_for_line(target_orig_line);
                if cp.byte_offset >= orig_begin && cp.byte_offset < piece.offset + piece.len {
                    let advanced_lines = cp.line_index.saturating_sub(orig_begin_line);
                    cur_line += advanced_lines;
                    local_start = cp.byte_offset - piece.offset;
                    if cur_line == target_line {
                        return Ok((cur_doc_off + local_start).max(content_start));
                    }
                }
            }

            // Bounded scan from `cur_doc_off + local_start` to find `target_line`
            let start_off = cur_doc_off + local_start;
            return self.scan_forward_to_line(start_off, cur_line, target_line);
        }

        Ok(self.total_bytes().max(content_start))
    }

    fn scan_from_checkpoint_in_buffer(&self, target_zero: u64) -> Result<u64> {
        let cp = self.line_index.checkpoint_for_line(target_zero);
        self.scan_forward_to_line(cp.byte_offset, cp.line_index, target_zero)
    }

    fn scan_forward_to_line(
        &self,
        mut cur_off: u64,
        mut cur_line: u64,
        target_zero: u64,
    ) -> Result<u64> {
        let total = self.total_bytes();
        let step = if self.encoding.is_utf16() { 2usize } else { 1usize };
        let mut buf = vec![0u8; 128 * 1024];
        let mut prev_cr = false;

        while cur_line < target_zero && cur_off < total {
            let mut n = self.buffer.read_into(cur_off, &mut buf)?;
            if n == 0 {
                break;
            }
            if step == 2 && n % 2 == 1 && cur_off + (n as u64) < total {
                n -= 1;
                if n == 0 {
                    break;
                }
            }
            let chunk = &buf[..n];
            let mut pos = 0usize;
            if prev_cr {
                let is_lf = if step == 1 {
                    chunk[0] == b'\n'
                } else {
                    let u = if self.encoding == TextEncoding::Utf16Le {
                        u16::from_le_bytes([chunk[0], chunk[1]])
                    } else {
                        u16::from_be_bytes([chunk[0], chunk[1]])
                    };
                    u == 0x000A
                };
                if is_lf {
                    pos = step;
                }
                prev_cr = false;
            }
            while cur_line < target_zero && pos < chunk.len() {
                let Some((nl_rel, next_rel)) = find_next_newline(&chunk[pos..], self.encoding) else {
                    break;
                };
                let nl_off = pos + nl_rel;
                let next_pos = pos + next_rel;
                let trailing_cr = if step == 1 {
                    chunk[nl_off] == b'\r' && next_pos == chunk.len()
                } else {
                    let u = if self.encoding == TextEncoding::Utf16Le {
                        u16::from_le_bytes([chunk[nl_off], chunk[nl_off + 1]])
                    } else {
                        u16::from_be_bytes([chunk[nl_off], chunk[nl_off + 1]])
                    };
                    u == 0x000D && next_pos == chunk.len()
                };
                cur_line += 1;
                if cur_line == target_zero {
                    let mut result_off = cur_off + next_pos as u64;
                    if trailing_cr && result_off + (step as u64) <= total {
                        let mut peek = [0u8; 2];
                        if self.buffer.read_into(result_off, &mut peek[..step]).unwrap_or(0) == step {
                            let is_lf = if step == 1 {
                                peek[0] == b'\n'
                            } else {
                                let u = if self.encoding == TextEncoding::Utf16Le {
                                    u16::from_le_bytes(peek)
                                } else {
                                    u16::from_be_bytes(peek)
                                };
                                u == 0x000A
                            };
                            if is_lf {
                                result_off += step as u64;
                            }
                        }
                    }
                    return Ok(result_off.min(total));
                }
                if trailing_cr {
                    prev_cr = true;
                }
                pos = next_pos;
            }
            cur_off += n as u64;
        }
        Ok(cur_off.min(total))
    }

    /// Resolve a 1-based line number to its starting byte offset using the sparse `LineIndex`
    /// plus a bounded local scan from the nearest checkpoint.
    pub fn byte_offset_of_line(&mut self, target_line_1based: u64) -> Result<u64> {
        let target_zero = target_line_1based.saturating_sub(1);
        if target_zero == 0 || self.total_bytes() == 0 {
            return Ok(self.content_start_byte());
        }
        if !self.line_index.is_complete() && target_zero >= self.line_index.total_lines() {
            self.build_full_line_index()?;
        }
        if self.buffer.exact_line_count().is_some() {
            return self.exact_byte_offset_of_line_0based(target_zero);
        }
        self.scan_from_checkpoint_in_buffer(target_zero)
    }

    /// Resolve any byte offset to `(0-based line_index, 0-based char_column, is_exact)`.
    pub fn line_and_col_at_byte(&self, byte_offset: u64) -> Result<(u64, usize, bool)> {
        let content_start = self.content_start_byte();
        let clamped = byte_offset.clamp(content_start, self.total_bytes());

        if self.buffer.exact_line_count().is_some() {
            let mut cur_line = 0u64;
            let mut cur_doc_off = 0u64;
            let mut prev_ended_cr = false;

            for piece in self.buffer.pieces() {
                let p_end = cur_doc_off + piece.len;
                let skip_leading_lf = prev_ended_cr && piece.starts_with_lf;

                if p_end <= clamped {
                    let mut b = piece.line_breaks.unwrap_or(0);
                    if skip_leading_lf {
                        b = b.saturating_sub(1);
                    }
                    cur_line += b;
                    cur_doc_off = p_end;
                    prev_ended_cr = piece.ends_with_cr;
                    continue;
                }

                // `clamped` falls inside this piece!
                let local_target = clamped - cur_doc_off;
                let step = if self.encoding.is_utf16() { 2u64 } else { 1u64 };
                let local_start = if skip_leading_lf { step } else { 0 };
                let added_lines = if local_target <= local_start {
                    0
                } else if piece.source == PieceSource::Original
                    && self.line_index.is_complete()
                    && local_target > 64 * 1024
                    && let Some(src) = self.buffer.original_source()
                {
                    let (l0, _) = self
                        .line_index
                        .line_at_byte_in_source(src, piece.offset + local_start)?;
                    let (l1, _) = self
                        .line_index
                        .line_at_byte_in_source(src, piece.offset + local_target)?;
                    l1.saturating_sub(l0)
                } else {
                    let raw = self.buffer.read_range(
                        cur_doc_off + local_start,
                        (local_target - local_start) as usize,
                    )?;
                    crate::encoding::scan_newlines_for_encoding(&raw, self.encoding).0
                };

                let line_idx = cur_line + added_lines;
                let line = self.read_line_at_byte(clamped, 8192)?;
                let col = line.char_index_for_byte(clamped);
                return Ok((line_idx, col, true));
            }

            // At EOF
            let line = self.read_line_at_byte(clamped, 8192)?;
            let col = line.char_index_for_byte(clamped);
            return Ok((cur_line, col, true));
        }

        // Before full index completes: estimate line number proportionally, exact col within line
        let line = self.read_line_at_byte(clamped, 8192)?;
        let col = line.char_index_for_byte(clamped);
        let est_total = self.estimated_total_lines().max(1);
        let total = self.total_bytes().max(1);
        let est_line = ((clamped as f64 / total as f64) * est_total as f64) as u64;
        Ok((est_line, col, false))
    }

    /// Align `byte_offset` backwards to the start of its logical line (UTF-16 and BOM safe).
    pub fn align_to_line_start(&self, byte_offset: u64) -> Result<u64> {
        let content_start = self.content_start_byte();
        let mut clamped = byte_offset.clamp(content_start, self.total_bytes());
        if self.encoding.is_utf16() && (clamped - content_start) % 2 == 1 {
            clamped -= 1;
        }
        if clamped <= content_start {
            return Ok(content_start);
        }

        // Scan backwards in 8 KiB chunks (up to 256 KiB for pathological single-line files)
        let mut cursor = clamped;
        let max_back = 256 * 1024u64;
        while cursor > content_start && clamped - cursor < max_back {
            let chunk_start = cursor.saturating_sub(8192).max(content_start);
            let chunk_start = if self.encoding.is_utf16() && (chunk_start - content_start) % 2 == 1 {
                chunk_start + 1
            } else {
                chunk_start
            };
            let len = (cursor - chunk_start) as usize;
            if len == 0 {
                break;
            }
            let buf = self.buffer.read_range(chunk_start, len)?;
            if let Some(after_nl) = find_last_newline_end(&buf, self.encoding) {
                let candidate = chunk_start + after_nl as u64;
                // Handle split CRLF if cursor landed between `\r` and `\n`
                return Ok(candidate.max(content_start));
            }
            cursor = chunk_start;
        }
        Ok(cursor.max(content_start))
    }

    /// Return `(line_start, line_end_content, line_end_full)` for the logical line containing `byte_offset`.
    pub fn line_bounds_at(&self, byte_offset: u64) -> (u64, u64, u64) {
        let content_start = self.content_start_byte();
        let total = self.total_bytes();
        let start = self
            .align_to_line_start(byte_offset)
            .unwrap_or(content_start);
        let mut scan = start;
        let mut buf = vec![0u8; 16 * 1024];
        let step = if self.encoding.is_utf16() { 2usize } else { 1usize };

        while scan < total && scan - start < 512 * 1024 {
            let Ok(mut n) = self.buffer.read_into(scan, &mut buf) else {
                break;
            };
            if n == 0 {
                break;
            }
            if step == 2 && n % 2 == 1 && scan + n as u64 <= total {
                n -= 1;
                if n == 0 {
                    break;
                }
            }
            if let Some((content_rel, next_rel)) = find_next_newline(&buf[..n], self.encoding) {
                let end_content = scan + content_rel as u64;
                let mut end_full = scan + next_rel as u64;
                // Check cross-chunk CRLF
                if end_full == scan + n as u64 && end_full + (step as u64) <= total {
                    let is_cr = if step == 1 {
                        buf[content_rel] == b'\r'
                    } else {
                        let u = if self.encoding == TextEncoding::Utf16Le {
                            u16::from_le_bytes([buf[content_rel], buf[content_rel + 1]])
                        } else {
                            u16::from_be_bytes([buf[content_rel], buf[content_rel + 1]])
                        };
                        u == 0x000D
                    };
                    if is_cr {
                        let mut peek = [0u8; 2];
                        if self.buffer.read_into(end_full, &mut peek[..step]).unwrap_or(0) == step {
                            let is_lf = if step == 1 {
                                peek[0] == b'\n'
                            } else {
                                let u = if self.encoding == TextEncoding::Utf16Le {
                                    u16::from_le_bytes(peek)
                                } else {
                                    u16::from_be_bytes(peek)
                                };
                                u == 0x000A
                            };
                            if is_lf {
                                end_full += step as u64;
                            }
                        }
                    }
                }
                return (start, end_content, end_full);
            }
            scan += n as u64;
        }
        (start, scan.min(total), scan.min(total))
    }

    /// Read a single decoded `ViewportLine` at `byte_offset`.
    pub fn read_line_at_byte(&self, byte_offset: u64, max_line_bytes: usize) -> Result<ViewportLine> {
        let (start, end_content, end_full) = self.line_bounds_at(byte_offset);
        let raw_len = (end_content - start) as usize;
        let truncated = raw_len > max_line_bytes;
        let mut take = raw_len.min(max_line_bytes);
        if self.encoding.is_utf16() {
            take &= !1;
        }
        let raw = self.buffer.read_range(start, take)?;
        let (mut text, char_byte_offsets, has_invalid_bytes) =
            self.encoding.decode_for_display_mapped(&raw);
        if truncated {
            text.push_str(" …");
        }
        Ok(ViewportLine {
            line_index: 0,
            line_index_exact: self.is_indexed(),
            byte_start: start,
            byte_end_content: end_content,
            byte_end_full: end_full,
            text,
            char_byte_offsets,
            truncated,
            has_invalid_bytes,
        })
    }

    /// Unified O(visible_lines) viewport reader for ANY document size (0 B to multi-GB).
    /// Reads up to `max_lines` logical lines starting at `top_line_0based`.
    pub fn read_viewport_from_line(
        &self,
        top_line_0based: u64,
        max_lines: usize,
        max_line_bytes: usize,
    ) -> Result<Vec<ViewportLine>> {
        let content_start = self.content_start_byte();
        let total = self.total_bytes();
        if max_lines == 0 {
            return Ok(Vec::new());
        }

        if total <= content_start {
            if top_line_0based == 0 {
                return Ok(vec![ViewportLine {
                    line_index: 0,
                    line_index_exact: true,
                    byte_start: content_start,
                    byte_end_content: content_start,
                    byte_end_full: content_start,
                    text: String::new(),
                    char_byte_offsets: vec![0],
                    truncated: false,
                    has_invalid_bytes: false,
                }]);
            }
            return Ok(Vec::new());
        }

        let (start_byte, resolved_line, is_exact) =
            self.byte_offset_of_line_fast(top_line_0based)?;

        // If start_byte == total, check whether there is a trailing empty line (file ends with newline)
        if start_byte >= total {
            let ends_with_nl = self.ends_with_newline();
            if ends_with_nl {
                return Ok(vec![ViewportLine {
                    line_index: resolved_line,
                    line_index_exact: is_exact,
                    byte_start: total,
                    byte_end_content: total,
                    byte_end_full: total,
                    text: String::new(),
                    char_byte_offsets: vec![0],
                    truncated: false,
                    has_invalid_bytes: false,
                }]);
            }
            return Ok(Vec::new());
        }

        let window_bytes = (max_lines.saturating_mul(max_line_bytes.min(2048))).clamp(16 * 1024, 512 * 1024);
        let mut raw = self.buffer.read_range(start_byte, window_bytes)?;
        if self.encoding.is_utf16() && raw.len() % 2 == 1 {
            raw.pop();
        }

        let mut lines = Vec::with_capacity(max_lines);
        let mut cur_byte = start_byte;
        let mut pos = 0usize;
        let mut cur_line = resolved_line;
        let mut last_ended_with_nl = false;

        while lines.len() < max_lines && pos < raw.len() {
            let slice = &raw[pos..];
            if let Some((content_rel, next_rel)) = find_next_newline(slice, self.encoding) {
                let line_raw_full = &slice[..content_rel];
                let truncated = line_raw_full.len() > max_line_bytes;
                let mut take = line_raw_full.len().min(max_line_bytes);
                if self.encoding.is_utf16() {
                    take &= !1;
                }
                let (mut text, char_byte_offsets, has_invalid_bytes) =
                    self.encoding.decode_for_display_mapped(&line_raw_full[..take]);
                if truncated {
                    text.push_str(" …");
                }

                let byte_start = cur_byte;
                let byte_end_content = cur_byte + content_rel as u64;
                let mut byte_end_full = cur_byte + next_rel as u64;

                // Handle `\r` at the very end of `raw` followed by `\n` right outside `raw`
                if pos + next_rel == raw.len() && byte_end_full < total {
                    let step = if self.encoding.is_utf16() { 2usize } else { 1usize };
                    let is_cr = if step == 1 {
                        slice[content_rel] == b'\r'
                    } else {
                        let u = if self.encoding == TextEncoding::Utf16Le {
                            u16::from_le_bytes([slice[content_rel], slice[content_rel + 1]])
                        } else {
                            u16::from_be_bytes([slice[content_rel], slice[content_rel + 1]])
                        };
                        u == 0x000D
                    };
                    if is_cr && byte_end_full + step as u64 <= total {
                        let mut peek = [0u8; 2];
                        if self.buffer.read_into(byte_end_full, &mut peek[..step]).unwrap_or(0) == step {
                            let is_lf = if step == 1 {
                                peek[0] == b'\n'
                            } else {
                                let u = if self.encoding == TextEncoding::Utf16Le {
                                    u16::from_le_bytes(peek)
                                } else {
                                    u16::from_be_bytes(peek)
                                };
                                u == 0x000A
                            };
                            if is_lf {
                                byte_end_full += step as u64;
                            }
                        }
                    }
                }

                lines.push(ViewportLine {
                    line_index: cur_line,
                    line_index_exact: is_exact,
                    byte_start,
                    byte_end_content,
                    byte_end_full,
                    text,
                    char_byte_offsets,
                    truncated,
                    has_invalid_bytes,
                });

                cur_line += 1;
                cur_byte = byte_end_full;
                pos += next_rel;
                last_ended_with_nl = true;
            } else {
                // Remaining line didn't finish within `raw` (either EOF or very long line > remaining window)
                let reached_eof = start_byte + raw.len() as u64 >= total;
                let (byte_end_content, byte_end_full) = if reached_eof {
                    (total, total)
                } else {
                    let (_, ec, ef) = self.line_bounds_at(cur_byte);
                    (ec, ef)
                };
                let full_len = (byte_end_content - cur_byte) as usize;
                let truncated = full_len > max_line_bytes;
                let mut take = full_len.min(max_line_bytes).min(slice.len());
                if self.encoding.is_utf16() {
                    take &= !1;
                }
                let (mut text, char_byte_offsets, has_invalid_bytes) =
                    self.encoding.decode_for_display_mapped(&slice[..take]);
                if truncated {
                    text.push_str(" …");
                }
                lines.push(ViewportLine {
                    line_index: cur_line,
                    line_index_exact: is_exact,
                    byte_start: cur_byte,
                    byte_end_content,
                    byte_end_full,
                    text,
                    char_byte_offsets,
                    truncated,
                    has_invalid_bytes,
                });
                cur_line += 1;
                last_ended_with_nl = byte_end_full > byte_end_content;
                cur_byte = byte_end_full;

                if cur_byte >= total || lines.len() >= max_lines {
                    break;
                }
                // Refill window starting from `cur_byte` after a super-long line
                raw = self.buffer.read_range(cur_byte, window_bytes)?;
                if self.encoding.is_utf16() && raw.len() % 2 == 1 {
                    raw.pop();
                }
                pos = 0;
            }
        }

        // Emit trailing empty line if document ends with a newline and there's room in viewport
        if lines.len() < max_lines && cur_byte >= total && last_ended_with_nl {
            lines.push(ViewportLine {
                line_index: cur_line,
                line_index_exact: is_exact,
                byte_start: total,
                byte_end_content: total,
                byte_end_full: total,
                text: String::new(),
                char_byte_offsets: vec![0],
                truncated: false,
                has_invalid_bytes: false,
            });
        }

        Ok(lines)
    }

    fn ends_with_newline(&self) -> bool {
        let total = self.total_bytes();
        let start = self.content_start_byte();
        if total <= start {
            return false;
        }
        if !self.encoding.is_utf16() {
            let mut b = [0u8; 1];
            if self.buffer.read_into(total - 1, &mut b).unwrap_or(0) == 1 {
                return b[0] == b'\n' || b[0] == b'\r';
            }
            return false;
        }
        if total - start < 2 {
            return false;
        }
        let mut b = [0u8; 2];
        if self.buffer.read_into(total - 2, &mut b).unwrap_or(0) == 2 {
            let u = if self.encoding == TextEncoding::Utf16Le {
                u16::from_le_bytes(b)
            } else {
                u16::from_be_bytes(b)
            };
            return u == 0x000A || u == 0x000D;
        }
        false
    }

    /// Previous character/newline boundary before `byte_offset` (respects CRLF, UTF-8, UTF-16, GBK).
    pub fn prev_char_boundary(&self, byte_offset: u64) -> u64 {
        let content_start = self.content_start_byte();
        let cur = byte_offset.clamp(content_start, self.total_bytes());
        if cur <= content_start {
            return content_start;
        }
        let (line_start, _, _) = self.line_bounds_at(cur);
        if cur == line_start {
            // Step across the preceding line ending (`\r\n`, `\n`, or `\r`)
            let step = if self.encoding.is_utf16() { 2u64 } else { 1u64 };
            if cur >= content_start + 2 * step {
                let mut prev2 = [0u8; 4];
                let need = (2 * step) as usize;
                if self.buffer.read_into(cur - 2 * step, &mut prev2[..need]).unwrap_or(0) == need {
                    let is_crlf = if step == 1 {
                        prev2[0] == b'\r' && prev2[1] == b'\n'
                    } else if self.encoding == TextEncoding::Utf16Le {
                        u16::from_le_bytes([prev2[0], prev2[1]]) == 0x000D
                            && u16::from_le_bytes([prev2[2], prev2[3]]) == 0x000A
                    } else {
                        u16::from_be_bytes([prev2[0], prev2[1]]) == 0x000D
                            && u16::from_be_bytes([prev2[2], prev2[3]]) == 0x000A
                    };
                    if is_crlf {
                        return cur - 2 * step;
                    }
                }
            }
            return cur.saturating_sub(step).max(content_start);
        }

        // Inside the current line: decode a small suffix up to `cur` and step back 1 char
        if let Ok(line) = self.read_line_at_byte(cur, 16384) {
            let ci = line.char_index_for_byte(cur);
            if ci > 0 {
                let mut prev_ci = ci - 1;
                let cur_raw = line.byte_offset_for_char(ci);
                while prev_ci > 0 && line.byte_offset_for_char(prev_ci) == cur_raw {
                    prev_ci -= 1;
                }
                let prev_off = line.byte_offset_for_char(prev_ci);
                if prev_off < cur {
                    return prev_off;
                }
            }
        }
        cur.saturating_sub(self.encoding.code_unit_bytes() as u64)
            .max(content_start)
    }

    /// Next character/newline boundary after `byte_offset` (respects CRLF, UTF-8, UTF-16, GBK).
    pub fn next_char_boundary(&self, byte_offset: u64) -> u64 {
        let content_start = self.content_start_byte();
        let total = self.total_bytes();
        let cur = byte_offset.clamp(content_start, total);
        if cur >= total {
            return total;
        }
        let (_, end_content, end_full) = self.line_bounds_at(cur);
        if cur >= end_content && end_full > cur {
            return end_full;
        }
        if let Ok(line) = self.read_line_at_byte(cur, 16384) {
            let ci = line.char_index_for_byte(cur);
            let max_ci = line.char_byte_offsets.len().saturating_sub(1);
            if ci < max_ci {
                let cur_raw = line.byte_offset_for_char(ci);
                let mut next_ci = ci + 1;
                while next_ci < max_ci && line.byte_offset_for_char(next_ci) == cur_raw {
                    next_ci += 1;
                }
                let next_off = line.byte_offset_for_char(next_ci);
                if next_off > cur {
                    return next_off.min(total);
                }
            }
        }
        (cur + self.encoding.code_unit_bytes() as u64).min(total)
    }

    /// Word boundaries `(start_byte, end_byte)` around `byte_offset` for double-click / Ctrl+Arrow.
    pub fn word_boundaries_at(&self, byte_offset: u64) -> (u64, u64) {
        let Ok(line) = self.read_line_at_byte(byte_offset, 16384) else {
            return (byte_offset, byte_offset);
        };
        let chars: Vec<char> = line.text.chars().collect();
        if chars.is_empty() {
            return (line.byte_start, line.byte_start);
        }
        let idx = line.char_index_for_byte(byte_offset).min(chars.len() - 1);
        let cls = char_word_class(chars[idx]);
        let mut left = idx;
        while left > 0 && char_word_class(chars[left - 1]) == cls {
            left -= 1;
        }
        let mut right = idx + 1;
        while right < chars.len() && char_word_class(chars[right]) == cls {
            right += 1;
        }
        (
            line.byte_offset_for_char(left),
            line.byte_offset_for_char(right),
        )
    }

    /// Word step left/right for `Alt/Ctrl + Left/Right`.
    pub fn move_word_left(&self, byte_offset: u64) -> u64 {
        let content_start = self.content_start_byte();
        let cur = byte_offset.clamp(content_start, self.total_bytes());
        if cur <= content_start {
            return content_start;
        }
        let (line_start, _, _) = self.line_bounds_at(cur);
        if cur == line_start {
            return self.prev_char_boundary(cur);
        }
        let Ok(line) = self.read_line_at_byte(cur, 16384) else {
            return self.prev_char_boundary(cur);
        };
        let chars: Vec<char> = line.text.chars().collect();
        let mut i = line.char_index_for_byte(cur).min(chars.len());
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        if i > 0 {
            let cls = char_word_class(chars[i - 1]);
            while i > 0 && char_word_class(chars[i - 1]) == cls {
                i -= 1;
            }
        }
        line.byte_offset_for_char(i)
    }

    pub fn move_word_right(&self, byte_offset: u64) -> u64 {
        let total = self.total_bytes();
        let cur = byte_offset.clamp(self.content_start_byte(), total);
        if cur >= total {
            return total;
        }
        let (_, end_content, end_full) = self.line_bounds_at(cur);
        if cur >= end_content {
            return end_full.min(total);
        }
        let Ok(line) = self.read_line_at_byte(cur, 16384) else {
            return self.next_char_boundary(cur);
        };
        let chars: Vec<char> = line.text.chars().collect();
        let mut i = line.char_index_for_byte(cur).min(chars.len());
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i < chars.len() {
            let cls = char_word_class(chars[i]);
            while i < chars.len() && char_word_class(chars[i]) == cls {
                i += 1;
            }
        }
        line.byte_offset_for_char(i)
    }

    /// Safely read a selection range for clipboard copy, capped at `max_bytes`.
    /// Returns `(decoded_text, was_truncated)`.
    pub fn read_selection_capped(
        &self,
        start: u64,
        end: u64,
        max_bytes: usize,
    ) -> Result<(String, bool)> {
        let lo = start.min(end).clamp(self.content_start_byte(), self.total_bytes());
        let hi = start.max(end).clamp(self.content_start_byte(), self.total_bytes());
        if hi <= lo {
            return Ok((String::new(), false));
        }
        let len = (hi - lo) as usize;
        let truncated = len > max_bytes;
        let mut take = len.min(max_bytes);
        if self.encoding.is_utf16() {
            take &= !1;
        }
        let raw = self.buffer.read_range(lo, take)?;
        let decoded = self.encoding.decode_for_display(&raw);
        let lf = decoded.replace("\r\n", "\n").replace('\r', "\n");
        Ok((lf, truncated))
    }

    /// Apply a unified text edit `[delete_start..delete_end)` replaced by `insert_text`
    /// (normalizing `\n` in `insert_text` to the document's active `LineEnding` and `TextEncoding`).
    /// Preserves untouched bytes, supports coalescing, updates exact piece line counts,
    /// and returns `(new_cursor_byte, applied_wal_ops)`.
    pub fn apply_text_edit(
        &mut self,
        delete_start: u64,
        delete_end: u64,
        insert_text: &str,
        cursor_before: u64,
        coalesce_key: Option<u64>,
    ) -> Result<(u64, Vec<EditOp>)> {
        let content_start = self.content_start_byte();
        let total = self.total_bytes();
        let lo = delete_start.min(delete_end).clamp(content_start, total);
        let hi = delete_start.max(delete_end).clamp(content_start, total);
        if self.encoding.is_utf16() && ((lo - content_start) % 2 != 0 || (hi - content_start) % 2 != 0)
        {
            return Err(CoreError::UnalignedOffset { offset: lo });
        }

        let normalized = if insert_text.is_empty() {
            String::new()
        } else {
            let lf_only = insert_text.replace("\r\n", "\n").replace('\r', "\n");
            match self.line_ending {
                LineEnding::CrLf => lf_only.replace('\n', "\r\n"),
                LineEnding::Cr => lf_only.replace('\n', "\r"),
                LineEnding::Lf | LineEnding::Mixed => lf_only,
            }
        };
        let encoded = if normalized.is_empty() {
            Vec::new()
        } else {
            self.encoding.encode_checked(&normalized)?
        };
        let new_cursor = lo + encoded.len() as u64;
        let del_len = hi - lo;
        if del_len == 0 && encoded.is_empty() {
            return Ok((cursor_before, Vec::new()));
        }
        let ops = self.buffer.apply_group(
            &[(lo, del_len, encoded)],
            cursor_before,
            new_cursor,
            coalesce_key,
        )?;
        self.refresh_missing_piece_breaks();
        Ok((new_cursor, ops))
    }

    /// Indent or unindent all logical lines intersecting `[sel_start..sel_end]` as ONE undo group.
    pub fn indent_range(
        &mut self,
        sel_start: u64,
        sel_end: u64,
        cursor_before: u64,
        indent_unit: &str,
        unindent: bool,
    ) -> Result<(u64, Option<u64>, Vec<EditOp>)> {
        let content_start = self.content_start_byte();
        let lo = sel_start.min(sel_end).clamp(content_start, self.total_bytes());
        let hi = sel_start.max(sel_end).clamp(content_start, self.total_bytes());

        // Collect starting byte offsets of every touched line (capped at 5000 lines for safety)
        let mut line_starts = Vec::new();
        let (first_start, _, mut next_start) = self.line_bounds_at(lo);
        line_starts.push(first_start);
        while next_start < hi && line_starts.len() < 5000 {
            let (ls, _, nf) = self.line_bounds_at(next_start);
            if Some(&ls) == line_starts.last() {
                break;
            }
            line_starts.push(ls);
            if nf <= next_start {
                break;
            }
            next_start = nf;
        }

        let indent_bytes = self.encoding.encode_checked(indent_unit)?;
        let tab_bytes = self.encoding.encode_checked("\t")?;
        let space_bytes = self.encoding.encode_checked(" ")?;

        let mut edits: Vec<(u64, u64, Vec<u8>)> = Vec::new();
        let mut total_delta: i64 = 0;

        // Apply from bottom to top so earlier byte offsets stay valid
        for &ls in line_starts.iter().rev() {
            if !unindent {
                edits.push((ls, 0, indent_bytes.clone()));
                total_delta += indent_bytes.len() as i64;
            } else {
                // Check leading tab or up to `indent_unit.len()` spaces
                let probe_len = indent_bytes.len().max(tab_bytes.len());
                let head = self.buffer.read_range(ls, probe_len)?;
                if !tab_bytes.is_empty() && head.starts_with(&tab_bytes) {
                    edits.push((ls, tab_bytes.len() as u64, Vec::new()));
                    total_delta -= tab_bytes.len() as i64;
                } else if !space_bytes.is_empty() {
                    let mut spaces = 0usize;
                    let max_spaces = indent_unit.chars().count().max(1);
                    while spaces < max_spaces
                        && head[(spaces * space_bytes.len())..].starts_with(&space_bytes)
                    {
                        spaces += 1;
                    }
                    if spaces > 0 {
                        let del = (spaces * space_bytes.len()) as u64;
                        edits.push((ls, del, Vec::new()));
                        total_delta -= del as i64;
                    }
                }
            }
        }

        if edits.is_empty() {
            return Ok((cursor_before, if sel_start != sel_end { Some(sel_start) } else { None }, Vec::new()));
        }

        let new_cursor = (cursor_before as i64 + total_delta).max(content_start as i64) as u64;
        let ops = self
            .buffer
            .apply_group(&edits, cursor_before, new_cursor, None)?;
        self.refresh_missing_piece_breaks();

        let new_anchor = if sel_start != sel_end {
            Some(first_start.min(self.total_bytes()))
        } else {
            None
        };
        Ok((new_cursor.min(self.total_bytes()), new_anchor, ops))
    }

    /// Toggle line comment (e.g. `//`, `#`, `--`) on all lines intersecting `[sel_start..sel_end]`
    /// as ONE atomic undo transaction.
    pub fn toggle_line_comment(
        &mut self,
        sel_start: u64,
        sel_end: u64,
        cursor_before: u64,
        prefix: &str,
    ) -> Result<(u64, Option<u64>, Vec<EditOp>)> {
        let content_start = self.content_start_byte();
        let lo = sel_start.min(sel_end).clamp(content_start, self.total_bytes());
        let hi = sel_start.max(sel_end).clamp(content_start, self.total_bytes());

        let mut lines = Vec::new();
        let (first_start, _, mut next_start) = self.line_bounds_at(lo);
        lines.push(self.read_line_at_byte(first_start, 16384)?);
        while next_start < hi && lines.len() < 5000 {
            let line = self.read_line_at_byte(next_start, 16384)?;
            if lines.last().is_some_and(|l| l.byte_start == line.byte_start) {
                break;
            }
            let nf = line.byte_end_full;
            lines.push(line);
            if nf <= next_start {
                break;
            }
            next_start = nf;
        }

        let non_empty: Vec<&ViewportLine> = lines
            .iter()
            .filter(|l| !l.text.trim().is_empty())
            .collect();
        if non_empty.is_empty() {
            return Ok((
                cursor_before,
                if sel_start != sel_end { Some(sel_start) } else { None },
                Vec::new(),
            ));
        }

        let all_commented = non_empty
            .iter()
            .all(|l| l.text.trim_start().starts_with(prefix));

        let prefix_with_space = format!("{prefix} ");
        let prefix_sp_bytes = self.encoding.encode_checked(&prefix_with_space)?;
        let prefix_only_bytes = self.encoding.encode_checked(prefix)?;

        let mut edits: Vec<(u64, u64, Vec<u8>)> = Vec::new();
        let mut total_delta: i64 = 0;

        for line in lines.iter().rev() {
            if line.text.trim().is_empty() && lines.len() > 1 {
                continue;
            }
            let first_non_ws_char = line
                .text
                .chars()
                .position(|c| !c.is_whitespace())
                .unwrap_or(0);
            let ins_off = line.byte_offset_for_char(first_non_ws_char);

            if all_commented {
                let trimmed = line.text.trim_start();
                let remove_bytes = if trimmed.starts_with(&prefix_with_space) {
                    prefix_sp_bytes.len() as u64
                } else if trimmed.starts_with(prefix) {
                    prefix_only_bytes.len() as u64
                } else {
                    0
                };
                if remove_bytes > 0 {
                    edits.push((ins_off, remove_bytes, Vec::new()));
                    total_delta -= remove_bytes as i64;
                }
            } else {
                edits.push((ins_off, 0, prefix_sp_bytes.clone()));
                total_delta += prefix_sp_bytes.len() as i64;
            }
        }

        if edits.is_empty() {
            return Ok((
                cursor_before,
                if sel_start != sel_end { Some(sel_start) } else { None },
                Vec::new(),
            ));
        }

        let new_cursor = (cursor_before as i64 + total_delta)
            .max(content_start as i64) as u64;
        let ops = self
            .buffer
            .apply_group(&edits, cursor_before, new_cursor, None)?;
        self.refresh_missing_piece_breaks();
        let new_anchor = if sel_start != sel_end {
            Some(first_start.min(self.total_bytes()))
        } else {
            None
        };
        Ok((new_cursor.min(self.total_bytes()), new_anchor, ops))
    }

    /// Move the current line or selected line block up or down by 1 logical line
    /// as ONE atomic undo transaction (O(block_size), works on any file size).
    pub fn move_lines_vertical(
        &mut self,
        sel_start: u64,
        sel_end: u64,
        cursor_before: u64,
        move_up: bool,
    ) -> Result<(u64, Option<u64>, Vec<EditOp>)> {
        let content_start = self.content_start_byte();
        let total = self.total_bytes();
        let lo = sel_start.min(sel_end).clamp(content_start, total);
        let hi = sel_start.max(sel_end).clamp(content_start, total);

        let (block_start, _, _) = self.line_bounds_at(lo);
        let hi_probe = if hi > lo && hi > content_start {
            let (ls, _, _) = self.line_bounds_at(hi);
            if ls == hi { self.prev_char_boundary(hi) } else { hi }
        } else {
            hi
        };
        let (_, block_end_content, block_end_full) = self.line_bounds_at(hi_probe);

        let eol_bytes = self.encoding.newline_bytes(self.line_ending);

        if move_up {
            if block_start <= content_start {
                return Ok((
                    cursor_before,
                    if sel_start != sel_end { Some(sel_start) } else { None },
                    Vec::new(),
                ));
            }
            let prev_end = self.prev_char_boundary(block_start);
            let (prev_start, prev_end_content, _) = self.line_bounds_at(prev_end);
            let prev_content = self
                .buffer
                .read_range(prev_start, (prev_end_content - prev_start) as usize)?;
            let block_content = self
                .buffer
                .read_range(block_start, (block_end_content - block_start) as usize)?;

            let mut replacement =
                Vec::with_capacity(block_content.len() + eol_bytes.len() + prev_content.len());
            replacement.extend_from_slice(&block_content);
            replacement.extend_from_slice(&eol_bytes);
            replacement.extend_from_slice(&prev_content);

            let span_len = block_end_content - prev_start;
            let shift = (block_start - prev_start) as i64;
            let new_cursor = (cursor_before as i64 - shift).max(prev_start as i64) as u64;
            let ops = self
                .buffer
                .apply_group(&[(prev_start, span_len, replacement)], cursor_before, new_cursor, None)?;
            self.refresh_missing_piece_breaks();
            let new_anchor = if sel_start != sel_end {
                Some((sel_start as i64 - shift).max(prev_start as i64) as u64)
            } else {
                None
            };
            Ok((new_cursor.min(self.total_bytes()), new_anchor, ops))
        } else {
            if block_end_full >= total {
                return Ok((
                    cursor_before,
                    if sel_start != sel_end { Some(sel_start) } else { None },
                    Vec::new(),
                ));
            }
            let (next_start, next_end_content, _) = self.line_bounds_at(block_end_full);
            let next_content = self
                .buffer
                .read_range(next_start, (next_end_content - next_start) as usize)?;
            let block_content = self
                .buffer
                .read_range(block_start, (block_end_content - block_start) as usize)?;

            let mut replacement =
                Vec::with_capacity(next_content.len() + eol_bytes.len() + block_content.len());
            replacement.extend_from_slice(&next_content);
            replacement.extend_from_slice(&eol_bytes);
            replacement.extend_from_slice(&block_content);

            let span_len = next_end_content - block_start;
            let shift = (next_content.len() + eol_bytes.len()) as u64;
            let new_cursor = (cursor_before + shift).min(self.total_bytes());
            let ops = self
                .buffer
                .apply_group(&[(block_start, span_len, replacement)], cursor_before, new_cursor, None)?;
            self.refresh_missing_piece_breaks();
            let new_anchor = if sel_start != sel_end {
                Some((sel_start + shift).min(self.total_bytes()))
            } else {
                None
            };
            Ok((new_cursor.min(self.total_bytes()), new_anchor, ops))
        }
    }

    /// Undo one compound edit group, refreshing exact line breaks.
    pub fn undo_with_cursor(&mut self) -> Result<Option<(u64, Vec<EditOp>)>> {
        let res = self.buffer.undo_with_cursor()?;
        if res.is_some() {
            self.refresh_missing_piece_breaks();
        }
        Ok(res)
    }

    /// Redo one compound edit group, refreshing exact line breaks.
    pub fn redo_with_cursor(&mut self) -> Result<Option<(u64, Vec<EditOp>)>> {
        let res = self.buffer.redo_with_cursor()?;
        if res.is_some() {
            self.refresh_missing_piece_breaks();
        }
        Ok(res)
    }

    /// Insert UTF-8 text at byte offset `offset`, validating representability in the document's encoding.
    pub fn insert_str(&mut self, offset: u64, text: &str) -> Result<()> {
        if self.encoding.is_utf16() && offset % 2 != 0 {
            return Err(CoreError::UnalignedOffset { offset });
        }
        let encoded = self.encoding.encode_checked(text)?;
        self.buffer.insert_bytes(offset, &encoded)?;
        self.refresh_missing_piece_breaks();
        Ok(())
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
        let aligned_start = self.align_to_line_start(start_byte_offset)?;
        let window_bytes =
            (max_lines.saturating_mul(max_line_bytes.min(4096))).clamp(4096, 256 * 1024);
        let raw = self.buffer.read_range(aligned_start, window_bytes)?;

        let mut lines = Vec::with_capacity(max_lines);
        let mut pos = 0usize;
        while pos < raw.len() && lines.len() < max_lines {
            let slice = &raw[pos..];
            let (line_end, next_pos) = match find_next_newline(slice, self.encoding) {
                Some((content_rel, next_rel)) => (pos + content_rel, pos + next_rel),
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

    /// Commit an already-written async temp file (phase 2 of non-blocking save).
    /// Call `LineIndex::build_full_with_encoding` asynchronously afterwards for large files.
    pub fn commit_async_save(&mut self, temp_path: &Path, target: PathBuf) -> Result<()> {
        io::commit_temp_save(&mut self.buffer, temp_path, &target)?;
        self.path = Some(target);
        if let Some(src) = self.buffer.original_source().cloned() {
            self.line_index = LineIndex::scan_initial_with_encoding(&src, self.encoding)?;
            if self.line_index.is_complete() {
                self.buffer.populate_original_line_breaks(&self.line_index)?;
            }
        }
        Ok(())
    }

    pub fn set_encoding(&mut self, encoding: TextEncoding) {
        self.encoding = encoding;
        self.buffer.set_encoding(encoding);
    }

    pub fn set_line_ending(&mut self, line_ending: LineEnding) {
        self.line_ending = line_ending;
    }

    /// Re-encode an in-memory document (<= `max_bytes`) when the user explicitly converts encoding/EOL.
    pub fn reencode_buffer(&mut self, new_encoding: TextEncoding, new_eol: LineEnding, max_bytes: usize) -> Result<bool> {
        if self.total_bytes() > max_bytes as u64 {
            self.set_encoding(new_encoding);
            self.set_line_ending(new_eol);
            return Ok(false);
        }
        let text = self.read_all_for_display(max_bytes)?.unwrap_or_default();
        let lf = text.replace("\r\n", "\n").replace('\r', "\n");
        self.set_encoding(new_encoding);
        self.set_line_ending(new_eol);
        self.replace_all_from_editor_text(&lf)?;
        Ok(true)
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
        let start = self.content_start_byte();
        let raw = self.buffer.read_range(start, (self.total_bytes() - start) as usize)?;
        Ok(Some(self.encoding.decode_for_display(&raw)))
    }

    /// Replace buffer contents from edited UTF-8 string, restoring `LineEnding` and `TextEncoding` (with BOM).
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
        let _ = self
            .buffer
            .apply_group(&[(0, cur_len, encoded)], 0, 0, None)?;
        self.refresh_missing_piece_breaks();
        Ok(())
    }

    /// Read a line-aligned editable window (~64 KiB) around `approx_byte_offset` (compatibility helper).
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
        let start_byte = self.align_to_line_start(approx_byte_offset)?;
        let mut raw = self.buffer.read_range(start_byte, window_bytes.max(8192))?;
        if self.encoding.is_utf16() && raw.len() % 2 == 1 {
            raw.pop();
        }
        let at_eof = start_byte + raw.len() as u64 >= total;
        let slice_len = if at_eof {
            raw.len()
        } else if let Some(after_nl) = find_last_newline_end(&raw, self.encoding) {
            after_nl
        } else {
            raw.len()
        };
        let slice = &raw[..slice_len];
        let decoded = self.encoding.decode_for_display(slice);
        let text_lf = decoded.replace("\r\n", "\n").replace('\r', "\n");

        let (approx_line_0, _, _) = self.line_and_col_at_byte(start_byte).unwrap_or((0, 0, false));
        Ok(EditableWindow {
            start_byte,
            byte_len: slice_len as u64,
            approx_start_line: approx_line_0 + 1,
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
        let len = encoded.len() as u64;
        let _ = self
            .buffer
            .apply_group(&[(start_byte, orig_byte_len, encoded)], start_byte, start_byte + len, None)?;
        self.refresh_missing_piece_breaks();
        Ok(len)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WordClass {
    Whitespace,
    Word,
    Cjk,
    Punct,
}

fn char_word_class(c: char) -> WordClass {
    if c.is_whitespace() {
        WordClass::Whitespace
    } else if c.is_ascii_alphanumeric() || c == '_' {
        WordClass::Word
    } else if ('\u{4E00}'..='\u{9FFF}').contains(&c)
        || ('\u{3400}'..='\u{4DBF}').contains(&c)
        || ('\u{3040}'..='\u{30FF}').contains(&c)
    {
        WordClass::Cjk
    } else if c.is_alphanumeric() {
        WordClass::Word
    } else {
        WordClass::Punct
    }
}
