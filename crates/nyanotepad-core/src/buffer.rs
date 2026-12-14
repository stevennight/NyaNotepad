use crate::error::{CoreError, Result};
use crate::source::PagedFileSource;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PieceSource {
    Original,
    Append,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Piece {
    pub source: PieceSource,
    pub offset: u64,
    pub len: u64,
    /// Cached newline count within this piece if already scanned.
    /// `None` for large untouched original pieces before background indexing completes.
    pub line_breaks: Option<u64>,
    pub starts_with_lf: bool,
    pub ends_with_cr: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditOp {
    Insert { offset: u64, bytes: Vec<u8> },
    Delete { offset: u64, deleted_bytes: Vec<u8> },
}

/// Raw-byte Piece Table backed by an optional `PagedFileSource` (original file)
/// and an in-memory append buffer for user edits.
///
/// Design invariants:
/// - Opening a 1GB file is O(1): only 1 `Piece` referencing `Original` is created.
/// - Untouched byte slices (including invalid UTF-8) are never decoded or mutated.
/// - Cross-piece `\r` + `\n` boundaries are deduplicated via `ends_with_cr` / `starts_with_lf`.
/// - Undo entries inline deleted bytes so `undo()` remains 100% valid even after `save()`
///   replaces the backing disk file.
pub struct DocumentBuffer {
    original: Option<Arc<PagedFileSource>>,
    append: Vec<u8>,
    pieces: Vec<Piece>,
    total_bytes: u64,
    undo_stack: Vec<EditOp>,
    redo_stack: Vec<EditOp>,
    dirty: bool,
}

impl DocumentBuffer {
    pub fn empty() -> Self {
        Self {
            original: None,
            append: Vec::new(),
            pieces: Vec::new(),
            total_bytes: 0,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            dirty: false,
        }
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        if bytes.is_empty() {
            return Self::empty();
        }
        let len = bytes.len() as u64;
        let (line_breaks, starts_with_lf, ends_with_cr) = scan_newlines_single_byte(&bytes);
        let piece = Piece {
            source: PieceSource::Append,
            offset: 0,
            len,
            line_breaks: Some(line_breaks),
            starts_with_lf,
            ends_with_cr,
        };
        Self {
            original: None,
            append: bytes,
            pieces: vec![piece],
            total_bytes: len,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            dirty: false,
        }
    }

    /// O(1) open for files of any size (including multi-GB files).
    pub fn from_paged_source(source: Arc<PagedFileSource>) -> Result<Self> {
        let len = source.len();
        if len == 0 {
            return Ok(Self {
                original: Some(source),
                append: Vec::new(),
                pieces: Vec::new(),
                total_bytes: 0,
                undo_stack: Vec::new(),
                redo_stack: Vec::new(),
                dirty: false,
            });
        }

        let mut first = [0u8; 1];
        let mut last = [0u8; 1];
        source.read_exact_at(0, &mut first)?;
        source.read_exact_at(len - 1, &mut last)?;

        let piece = Piece {
            source: PieceSource::Original,
            offset: 0,
            len,
            line_breaks: None, // Computed lazily or via background LineIndex
            starts_with_lf: first[0] == b'\n',
            ends_with_cr: last[0] == b'\r',
        };

        Ok(Self {
            original: Some(source),
            append: Vec::new(),
            pieces: vec![piece],
            total_bytes: len,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            dirty: false,
        })
    }

    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    pub fn is_empty(&self) -> bool {
        self.total_bytes == 0
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn piece_count(&self) -> usize {
        self.pieces.len()
    }

    pub fn original_source(&self) -> Option<&Arc<PagedFileSource>> {
        self.original.as_ref()
    }

    pub fn undo_depth(&self) -> usize {
        self.undo_stack.len()
    }

    pub fn redo_depth(&self) -> usize {
        self.redo_stack.len()
    }

    /// Exact line count (1-based) when all pieces have known line break counts.
    /// Automatically deduplicates `\r` + `\n` split across adjacent piece boundaries.
    pub fn exact_line_count(&self) -> Option<u64> {
        let mut breaks = 0u64;
        let mut prev_ended_cr = false;
        for p in &self.pieces {
            let b = p.line_breaks?;
            breaks += b;
            if prev_ended_cr && p.starts_with_lf {
                breaks = breaks.saturating_sub(1);
            }
            prev_ended_cr = p.ends_with_cr;
        }
        Some(breaks + 1)
    }

    /// Insert raw bytes at `offset` and record an undoable op.
    pub fn insert_bytes(&mut self, offset: u64, bytes: &[u8]) -> Result<()> {
        self.apply_insert(offset, bytes)?;
        self.undo_stack.push(EditOp::Insert {
            offset,
            bytes: bytes.to_vec(),
        });
        self.redo_stack.clear();
        self.dirty = true;
        Ok(())
    }

    /// Delete `[offset .. offset + len)` and inline the deleted bytes in the undo stack.
    pub fn delete_range(&mut self, offset: u64, len: u64) -> Result<Vec<u8>> {
        if len == 0 {
            return Ok(Vec::new());
        }
        let deleted = self.read_range(offset, len as usize)?;
        self.apply_delete(offset, len)?;
        self.undo_stack.push(EditOp::Delete {
            offset,
            deleted_bytes: deleted.clone(),
        });
        self.redo_stack.clear();
        self.dirty = true;
        Ok(deleted)
    }

    pub fn undo(&mut self) -> Result<bool> {
        let Some(op) = self.undo_stack.pop() else {
            return Ok(false);
        };
        match &op {
            EditOp::Insert { offset, bytes } => {
                self.apply_delete(*offset, bytes.len() as u64)?;
            }
            EditOp::Delete {
                offset,
                deleted_bytes,
            } => {
                self.apply_insert(*offset, deleted_bytes)?;
            }
        }
        self.redo_stack.push(op);
        self.dirty = true;
        Ok(true)
    }

    pub fn redo(&mut self) -> Result<bool> {
        let Some(op) = self.redo_stack.pop() else {
            return Ok(false);
        };
        match &op {
            EditOp::Insert { offset, bytes } => {
                self.apply_insert(*offset, bytes)?;
            }
            EditOp::Delete {
                offset,
                deleted_bytes,
            } => {
                self.apply_delete(*offset, deleted_bytes.len() as u64)?;
            }
        }
        self.undo_stack.push(op);
        self.dirty = true;
        Ok(true)
    }

    /// Read up to `len` bytes starting at `offset` into a newly allocated buffer.
    pub fn read_range(&self, offset: u64, len: usize) -> Result<Vec<u8>> {
        if offset > self.total_bytes {
            return Err(CoreError::OutOfBounds {
                offset,
                len: self.total_bytes,
            });
        }
        let avail = (self.total_bytes - offset).min(len as u64) as usize;
        let mut out = vec![0u8; avail];
        self.read_into(offset, &mut out)?;
        Ok(out)
    }

    /// Read bytes starting at `offset` into `dst` (bounded by `dst.len()`).
    pub fn read_into(&self, offset: u64, dst: &mut [u8]) -> Result<usize> {
        if dst.is_empty() || offset >= self.total_bytes {
            return Ok(0);
        }
        let max_len = ((self.total_bytes - offset) as usize).min(dst.len());
        let mut remaining = max_len;
        let mut dst_pos = 0usize;
        let mut cur_doc_off = 0u64;

        for piece in &self.pieces {
            let piece_end = cur_doc_off + piece.len;
            if piece_end <= offset {
                cur_doc_off = piece_end;
                continue;
            }
            let local_start = offset.saturating_sub(cur_doc_off);
            let avail_in_piece = (piece.len - local_start) as usize;
            let take = avail_in_piece.min(remaining);
            self.read_from_piece(
                piece,
                local_start,
                &mut dst[dst_pos..dst_pos + take],
            )?;
            dst_pos += take;
            remaining -= take;
            cur_doc_off = piece_end;
            if remaining == 0 {
                break;
            }
        }
        Ok(dst_pos)
    }

    /// Stream the entire document in bounded chunks (used by `SafeSaver` and streaming search).
    pub fn for_each_chunk<F>(&self, chunk_size: usize, mut f: F) -> Result<()>
    where
        F: FnMut(&[u8]) -> Result<()>,
    {
        let mut buf = vec![0u8; chunk_size.max(4096)];
        for piece in &self.pieces {
            let mut off = 0u64;
            while off < piece.len {
                let take = ((piece.len - off) as usize).min(buf.len());
                self.read_from_piece_uncached(piece, off, &mut buf[..take])?;
                f(&buf[..take])?;
                off += take as u64;
            }
        }
        Ok(())
    }

    /// Rebind this buffer to a freshly saved `PagedFileSource`, collapsing the Piece Table
    /// to a single clean piece while **preserving the Undo/Redo stacks**!
    pub fn rebind_after_save(&mut self, new_source: Arc<PagedFileSource>) -> Result<()> {
        let len = new_source.len();
        self.original = Some(new_source);
        self.append.clear();
        self.pieces.clear();
        if len > 0 {
            let mut first = [0u8; 1];
            let mut last = [0u8; 1];
            let src = self.original.as_ref().unwrap();
            src.read_exact_at(0, &mut first)?;
            src.read_exact_at(len - 1, &mut last)?;
            self.pieces.push(Piece {
                source: PieceSource::Original,
                offset: 0,
                len,
                line_breaks: None,
                starts_with_lf: first[0] == b'\n',
                ends_with_cr: last[0] == b'\r',
            });
        }
        self.total_bytes = len;
        self.dirty = false;
        Ok(())
    }

    fn apply_insert(&mut self, offset: u64, bytes: &[u8]) -> Result<()> {
        if offset > self.total_bytes {
            return Err(CoreError::OutOfBounds {
                offset,
                len: self.total_bytes,
            });
        }
        if bytes.is_empty() {
            return Ok(());
        }

        let append_off = self.append.len() as u64;
        self.append.extend_from_slice(bytes);
        let (line_breaks, starts_with_lf, ends_with_cr) = scan_newlines_single_byte(bytes);
        let new_piece = Piece {
            source: PieceSource::Append,
            offset: append_off,
            len: bytes.len() as u64,
            line_breaks: Some(line_breaks),
            starts_with_lf,
            ends_with_cr,
        };

        let mut cur = 0u64;
        let mut idx = 0usize;
        while idx < self.pieces.len() {
            let p = self.pieces[idx];
            if offset == cur {
                self.pieces.insert(idx, new_piece);
                self.total_bytes += bytes.len() as u64;
                return Ok(());
            }
            if offset < cur + p.len {
                let split_at = offset - cur;
                let (left, right) = self.split_piece(p, split_at)?;
                self.pieces[idx] = left;
                self.pieces.insert(idx + 1, new_piece);
                self.pieces.insert(idx + 2, right);
                self.total_bytes += bytes.len() as u64;
                return Ok(());
            }
            cur += p.len;
            idx += 1;
        }

        self.pieces.push(new_piece);
        self.total_bytes += bytes.len() as u64;
        Ok(())
    }

    fn apply_delete(&mut self, offset: u64, len: u64) -> Result<()> {
        let end = offset.checked_add(len).ok_or(CoreError::OutOfBounds {
            offset,
            len: self.total_bytes,
        })?;
        if end > self.total_bytes {
            return Err(CoreError::OutOfBounds {
                offset: end,
                len: self.total_bytes,
            });
        }
        if len == 0 {
            return Ok(());
        }

        let mut new_pieces = Vec::with_capacity(self.pieces.len() + 1);
        let mut cur = 0u64;
        let old_pieces = std::mem::take(&mut self.pieces);

        for p in old_pieces {
            let p_start = cur;
            let p_end = cur + p.len;
            cur = p_end;

            if p_end <= offset || p_start >= end {
                // Completely outside deleted range
                new_pieces.push(p);
            } else if p_start >= offset && p_end <= end {
                // Completely inside deleted range -> drop
            } else if p_start < offset && p_end > end {
                // Deletion splits this piece into left and right
                let left_len = offset - p_start;
                let right_skip = end - p_start;
                let (left, _) = self.split_piece(p, left_len)?;
                let (_, right) = self.split_piece(p, right_skip)?;
                new_pieces.push(left);
                new_pieces.push(right);
            } else if p_start < offset {
                // Keep left prefix
                let left_len = offset - p_start;
                let (left, _) = self.split_piece(p, left_len)?;
                new_pieces.push(left);
            } else {
                // Keep right suffix
                let right_skip = end - p_start;
                let (_, right) = self.split_piece(p, right_skip)?;
                new_pieces.push(right);
            }
        }

        self.pieces = new_pieces;
        self.total_bytes -= len;
        Ok(())
    }

    fn split_piece(&self, piece: Piece, split_at: u64) -> Result<(Piece, Piece)> {
        debug_assert!(split_at > 0 && split_at < piece.len);
        let left_len = split_at;
        let right_len = piece.len - split_at;

        let left_last = self.read_single_byte(piece.source, piece.offset + left_len - 1)?;
        let right_first = self.read_single_byte(piece.source, piece.offset + left_len)?;

        // Compute exact line_breaks if the piece is small enough (<= 256 KiB) or from Append.
        let (left_breaks, right_breaks) = if piece.line_breaks.is_some() && piece.len <= 256 * 1024 {
            let mut lbuf = vec![0u8; left_len as usize];
            let mut rbuf = vec![0u8; right_len as usize];
            self.read_from_source(piece.source, piece.offset, &mut lbuf)?;
            self.read_from_source(piece.source, piece.offset + left_len, &mut rbuf)?;
            (
                Some(scan_newlines_single_byte(&lbuf).0),
                Some(scan_newlines_single_byte(&rbuf).0),
            )
        } else {
            (None, None)
        };

        let left = Piece {
            source: piece.source,
            offset: piece.offset,
            len: left_len,
            line_breaks: left_breaks,
            starts_with_lf: piece.starts_with_lf,
            ends_with_cr: left_last == b'\r',
        };
        let right = Piece {
            source: piece.source,
            offset: piece.offset + left_len,
            len: right_len,
            line_breaks: right_breaks,
            starts_with_lf: right_first == b'\n',
            ends_with_cr: piece.ends_with_cr,
        };
        Ok((left, right))
    }

    fn read_single_byte(&self, source: PieceSource, offset: u64) -> Result<u8> {
        let mut b = [0u8; 1];
        self.read_from_source(source, offset, &mut b)?;
        Ok(b[0])
    }

    fn read_from_piece(&self, piece: &Piece, local_off: u64, dst: &mut [u8]) -> Result<()> {
        self.read_from_source(piece.source, piece.offset + local_off, dst)
    }

    fn read_from_source(&self, source: PieceSource, offset: u64, dst: &mut [u8]) -> Result<()> {
        match source {
            PieceSource::Original => {
                let src = self
                    .original
                    .as_ref()
                    .ok_or(CoreError::TruncatedOrModified { offset })?;
                src.read_exact_at(offset, dst)
            }
            PieceSource::Append => {
                let start = offset as usize;
                let end = start + dst.len();
                dst.copy_from_slice(&self.append[start..end]);
                Ok(())
            }
        }
    }

    fn read_from_piece_uncached(&self, piece: &Piece, local_off: u64, dst: &mut [u8]) -> Result<()> {
        match piece.source {
            PieceSource::Original => {
                let src = self
                    .original
                    .as_ref()
                    .ok_or(CoreError::TruncatedOrModified {
                        offset: piece.offset + local_off,
                    })?;
                let mut written = 0;
                while written < dst.len() {
                    let n = src.read_uncached_at(
                        piece.offset + local_off + written as u64,
                        &mut dst[written..],
                    )?;
                    if n == 0 {
                        return Err(CoreError::TruncatedOrModified {
                            offset: piece.offset + local_off + written as u64,
                        });
                    }
                    written += n;
                }
                Ok(())
            }
            PieceSource::Append => {
                let start = (piece.offset + local_off) as usize;
                dst.copy_from_slice(&self.append[start..start + dst.len()]);
                Ok(())
            }
        }
    }
}

/// Count logical line breaks (CRLF counts as 1, standalone LF or CR counts as 1)
/// using `memchr` SIMD acceleration for single-byte / UTF-8 encodings.
pub fn scan_newlines_single_byte(bytes: &[u8]) -> (u64, bool, bool) {
    if bytes.is_empty() {
        return (0, false, false);
    }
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
    (count, starts_with_lf, ends_with_cr)
}
