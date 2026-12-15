use crate::encoding::{LineEnding, TextEncoding, scan_newlines_for_encoding};
use crate::error::{CoreError, Result};
use crate::index::LineIndex;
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct UndoGroup {
    ops: Vec<EditOp>,
    cursor_before: u64,
    cursor_after: u64,
    coalesce_key: Option<u64>,
}

/// Immutable, thread-safe snapshot of a `DocumentBuffer` for background search,
/// async save, and diffing without blocking the UI thread.
/// Creating a snapshot of a 1 GiB file is O(pieces + edited_bytes) — typically < 10 µs.
#[derive(Clone)]
pub struct BufferSnapshot {
    original: Option<Arc<PagedFileSource>>,
    append: Arc<Vec<u8>>,
    pieces: Vec<Piece>,
    total_bytes: u64,
    encoding: TextEncoding,
    line_ending: LineEnding,
    revision: u64,
}

impl BufferSnapshot {
    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    pub fn encoding(&self) -> TextEncoding {
        self.encoding
    }

    pub fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn original_source(&self) -> Option<&Arc<PagedFileSource>> {
        self.original.as_ref()
    }

    pub fn pieces(&self) -> &[Piece] {
        &self.pieces
    }

    /// Read bytes from a specific piece without polluting the viewport LRU page cache.
    /// Returns the number of bytes actually read (may be shorter than `dst.len()` if the
    /// backing original file was externally truncated in-place).
    pub fn read_piece_uncached(
        &self,
        piece_idx: usize,
        local_offset: u64,
        dst: &mut [u8],
    ) -> Result<usize> {
        let Some(piece) = self.pieces.get(piece_idx) else {
            return Ok(0);
        };
        if dst.is_empty() || local_offset >= piece.len {
            return Ok(0);
        }
        let take = ((piece.len - local_offset) as usize).min(dst.len());
        match piece.source {
            PieceSource::Original => {
                let src = self
                    .original
                    .as_ref()
                    .ok_or(CoreError::TruncatedOrModified {
                        offset: piece.offset + local_offset,
                    })?;
                src.read_uncached_at(piece.offset + local_offset, &mut dst[..take])
            }
            PieceSource::Append => {
                let start = (piece.offset + local_offset) as usize;
                dst[..take].copy_from_slice(&self.append[start..start + take]);
                Ok(take)
            }
        }
    }

    /// Read a byte range directly without touching the viewport LRU cache (ideal for
    /// background streaming diff). Stops cleanly on short reads if an underlying file
    /// was truncated externally.
    pub fn read_uncached_into(&self, offset: u64, dst: &mut [u8]) -> Result<usize> {
        if dst.is_empty() || offset >= self.total_bytes {
            return Ok(0);
        }
        let max_len = ((self.total_bytes - offset) as usize).min(dst.len());
        let mut remaining = max_len;
        let mut dst_pos = 0usize;
        let mut cur_doc_off = 0u64;

        for (idx, piece) in self.pieces.iter().enumerate() {
            let piece_end = cur_doc_off + piece.len;
            if piece_end <= offset {
                cur_doc_off = piece_end;
                continue;
            }
            let local_start = offset.saturating_sub(cur_doc_off);
            let avail_in_piece = (piece.len - local_start) as usize;
            let take = avail_in_piece.min(remaining);
            let n = self.read_piece_uncached(idx, local_start, &mut dst[dst_pos..dst_pos + take])?;
            dst_pos += n;
            remaining -= n;
            cur_doc_off = piece_end;
            if n < take || remaining == 0 {
                break;
            }
        }
        Ok(dst_pos)
    }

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
            match piece.source {
                PieceSource::Original => {
                    let src = self
                        .original
                        .as_ref()
                        .ok_or(CoreError::TruncatedOrModified {
                            offset: piece.offset + local_start,
                        })?;
                    src.read_exact_at(piece.offset + local_start, &mut dst[dst_pos..dst_pos + take])?;
                }
                PieceSource::Append => {
                    let start = (piece.offset + local_start) as usize;
                    dst[dst_pos..dst_pos + take].copy_from_slice(&self.append[start..start + take]);
                }
            }
            dst_pos += take;
            remaining -= take;
            cur_doc_off = piece_end;
            if remaining == 0 {
                break;
            }
        }
        Ok(dst_pos)
    }

    pub fn for_each_chunk<F>(&self, chunk_size: usize, mut f: F) -> Result<()>
    where
        F: FnMut(&[u8]) -> Result<()>,
    {
        let mut buf = vec![0u8; chunk_size.max(4096)];
        for piece in &self.pieces {
            let mut off = 0u64;
            while off < piece.len {
                let take = ((piece.len - off) as usize).min(buf.len());
                match piece.source {
                    PieceSource::Original => {
                        let src = self
                            .original
                            .as_ref()
                            .ok_or(CoreError::TruncatedOrModified {
                                offset: piece.offset + off,
                            })?;
                        let mut written = 0;
                        while written < take {
                            let n = src.read_uncached_at(
                                piece.offset + off + written as u64,
                                &mut buf[written..take],
                            )?;
                            if n == 0 {
                                return Err(CoreError::TruncatedOrModified {
                                    offset: piece.offset + off + written as u64,
                                });
                            }
                            written += n;
                        }
                    }
                    PieceSource::Append => {
                        let start = (piece.offset + off) as usize;
                        buf[..take].copy_from_slice(&self.append[start..start + take]);
                    }
                }
                f(&buf[..take])?;
                off += take as u64;
            }
        }
        Ok(())
    }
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
    encoding: TextEncoding,
    undo_stack: Vec<UndoGroup>,
    redo_stack: Vec<UndoGroup>,
    dirty: bool,
    clean_undo_depth: Option<usize>,
    revision: u64,
}

impl DocumentBuffer {
    pub fn empty() -> Self {
        Self {
            original: None,
            append: Vec::new(),
            pieces: Vec::new(),
            total_bytes: 0,
            encoding: TextEncoding::Utf8,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            dirty: false,
            clean_undo_depth: Some(0),
            revision: 0,
        }
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self::from_bytes_with_encoding(bytes, TextEncoding::Utf8)
    }

    pub fn from_bytes_with_encoding(bytes: Vec<u8>, encoding: TextEncoding) -> Self {
        if bytes.is_empty() {
            let mut b = Self::empty();
            b.encoding = encoding;
            return b;
        }
        let len = bytes.len() as u64;
        let (line_breaks, starts_with_lf, ends_with_cr) =
            scan_newlines_for_encoding(&bytes, encoding);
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
            encoding,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            dirty: false,
            clean_undo_depth: Some(0),
            revision: 0,
        }
    }

    /// O(1) open for files of any size (including multi-GB files).
    pub fn from_paged_source(source: Arc<PagedFileSource>) -> Result<Self> {
        Self::from_paged_source_with_encoding(source, TextEncoding::Utf8)
    }

    pub fn from_paged_source_with_encoding(
        source: Arc<PagedFileSource>,
        encoding: TextEncoding,
    ) -> Result<Self> {
        let len = source.len();
        if len == 0 {
            return Ok(Self {
                original: Some(source),
                append: Vec::new(),
                pieces: Vec::new(),
                total_bytes: 0,
                encoding,
                undo_stack: Vec::new(),
                redo_stack: Vec::new(),
                dirty: false,
                clean_undo_depth: Some(0),
                revision: 0,
            });
        }

        let (starts_with_lf, ends_with_cr) = read_boundary_flags(&source, 0, len, encoding)?;

        // For small files (<= 512 KiB), count exact line breaks immediately so line numbers are 100% exact on frame 0
        let line_breaks = if len <= 512 * 1024 {
            let mut raw = vec![0u8; len as usize];
            source.read_exact_at(0, &mut raw)?;
            Some(scan_newlines_for_encoding(&raw, encoding).0)
        } else {
            None
        };

        let piece = Piece {
            source: PieceSource::Original,
            offset: 0,
            len,
            line_breaks,
            starts_with_lf,
            ends_with_cr,
        };

        Ok(Self {
            original: Some(source),
            append: Vec::new(),
            pieces: vec![piece],
            total_bytes: len,
            encoding,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            dirty: false,
            clean_undo_depth: Some(0),
            revision: 0,
        })
    }

    pub fn set_encoding(&mut self, encoding: TextEncoding) {
        self.encoding = encoding;
    }

    pub fn revision(&self) -> u64 {
        self.revision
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

    pub fn set_dirty(&mut self, dirty: bool) {
        self.dirty = dirty;
        if dirty {
            self.clean_undo_depth = None;
        } else {
            self.clean_undo_depth = Some(self.undo_stack.len());
        }
    }

    pub fn piece_count(&self) -> usize {
        self.pieces.len()
    }

    pub fn pieces(&self) -> &[Piece] {
        &self.pieces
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

    pub fn snapshot(&self, encoding: TextEncoding, line_ending: LineEnding) -> BufferSnapshot {
        BufferSnapshot {
            original: self.original.clone(),
            append: Arc::new(self.append.clone()),
            pieces: self.pieces.clone(),
            total_bytes: self.total_bytes,
            encoding,
            line_ending,
            revision: self.revision,
        }
    }

    /// Populate exact `line_breaks` on all `Original` pieces once full `LineIndex` finishes.
    pub fn populate_original_line_breaks(&mut self, index: &LineIndex) -> Result<()> {
        let Some(src) = self.original.clone() else {
            return Ok(());
        };
        if !index.is_complete() {
            return Ok(());
        }
        for p in &mut self.pieces {
            if p.source == PieceSource::Original && p.line_breaks.is_none() {
                let count = index.line_breaks_in_source_range(&src, p.offset, p.offset + p.len)?;
                p.line_breaks = Some(count);
            }
        }
        Ok(())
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
        if bytes.is_empty() {
            return Ok(());
        }
        self.apply_insert(offset, bytes)?;
        let op = EditOp::Insert {
            offset,
            bytes: bytes.to_vec(),
        };
        self.push_undo_group(
            vec![op],
            offset,
            offset + bytes.len() as u64,
            None,
        );
        Ok(())
    }

    /// Delete `[offset .. offset + len)` and inline the deleted bytes in the undo stack.
    pub fn delete_range(&mut self, offset: u64, len: u64) -> Result<Vec<u8>> {
        if len == 0 {
            return Ok(Vec::new());
        }
        let deleted = self.read_range(offset, len as usize)?;
        self.apply_delete(offset, len)?;
        let op = EditOp::Delete {
            offset,
            deleted_bytes: deleted.clone(),
        };
        self.push_undo_group(vec![op], offset + len, offset, None);
        Ok(deleted)
    }

    /// Apply a compound list of `(offset, delete_len, insert_bytes)` edits as ONE undo transaction,
    /// with optional typing coalescing (`coalesce_key`).
    /// Returns the concrete `EditOp`s applied (suitable for incremental WAL recording).
    pub fn apply_group(
        &mut self,
        edits: &[(u64, u64, Vec<u8>)],
        cursor_before: u64,
        cursor_after: u64,
        coalesce_key: Option<u64>,
    ) -> Result<Vec<EditOp>> {
        let mut ops = Vec::new();
        for (offset, del_len, ins_bytes) in edits {
            if *del_len > 0 {
                let deleted = self.read_range(*offset, *del_len as usize)?;
                self.apply_delete(*offset, *del_len)?;
                ops.push(EditOp::Delete {
                    offset: *offset,
                    deleted_bytes: deleted,
                });
            }
            if !ins_bytes.is_empty() {
                self.apply_insert(*offset, ins_bytes)?;
                ops.push(EditOp::Insert {
                    offset: *offset,
                    bytes: ins_bytes.clone(),
                });
            }
        }
        if !ops.is_empty() {
            self.push_undo_group(ops.clone(), cursor_before, cursor_after, coalesce_key);
        }
        Ok(ops)
    }

    fn push_undo_group(
        &mut self,
        ops: Vec<EditOp>,
        cursor_before: u64,
        cursor_after: u64,
        coalesce_key: Option<u64>,
    ) {
        self.redo_stack.clear();
        if let Some(clean_depth) = self.clean_undo_depth
            && self.undo_stack.len() < clean_depth
        {
            self.clean_undo_depth = None;
        }

        // Try coalescing consecutive typing/backspace bursts with the same coalesce_key
        let undo_len = self.undo_stack.len();
        if let Some(key) = coalesce_key
            && self.clean_undo_depth != Some(undo_len)
            && ops.len() == 1
            && let Some(last) = self.undo_stack.last_mut()
            && last.coalesce_key == Some(key)
            && last.ops.len() == 1
        {
            match (&mut last.ops[0], &ops[0]) {
                (
                    EditOp::Insert {
                        offset: prev_off,
                        bytes: prev_bytes,
                    },
                    EditOp::Insert {
                        offset: new_off,
                        bytes: new_bytes,
                    },
                ) if *prev_off + prev_bytes.len() as u64 == *new_off
                    && prev_bytes.len() < 256 =>
                {
                    prev_bytes.extend_from_slice(new_bytes);
                    last.cursor_after = cursor_after;
                    self.dirty = true;
                    self.revision = self.revision.wrapping_add(1);
                    return;
                }
                (
                    EditOp::Delete {
                        offset: prev_off,
                        deleted_bytes: prev_del,
                    },
                    EditOp::Delete {
                        offset: new_off,
                        deleted_bytes: new_del,
                    },
                ) if *new_off + new_del.len() as u64 == *prev_off && prev_del.len() < 256 => {
                    // Contiguous Backspace: prepend newly deleted bytes
                    let mut combined = new_del.clone();
                    combined.extend_from_slice(prev_del);
                    *prev_off = *new_off;
                    *prev_del = combined;
                    last.cursor_after = cursor_after;
                    self.dirty = true;
                    self.revision = self.revision.wrapping_add(1);
                    return;
                }
                _ => {}
            }
        }

        self.undo_stack.push(UndoGroup {
            ops,
            cursor_before,
            cursor_after,
            coalesce_key,
        });
        self.dirty = self.clean_undo_depth != Some(self.undo_stack.len());
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn undo(&mut self) -> Result<bool> {
        Ok(self.undo_with_cursor()?.is_some())
    }

    pub fn redo(&mut self) -> Result<bool> {
        Ok(self.redo_with_cursor()?.is_some())
    }

    /// Undo the top compound edit group. Returns `Some((restored_cursor_byte, inverse_ops_applied))`.
    pub fn undo_with_cursor(&mut self) -> Result<Option<(u64, Vec<EditOp>)>> {
        let Some(group) = self.undo_stack.pop() else {
            return Ok(None);
        };
        let mut inverse_ops = Vec::with_capacity(group.ops.len());
        for op in group.ops.iter().rev() {
            match op {
                EditOp::Insert { offset, bytes } => {
                    self.apply_delete(*offset, bytes.len() as u64)?;
                    inverse_ops.push(EditOp::Delete {
                        offset: *offset,
                        deleted_bytes: bytes.clone(),
                    });
                }
                EditOp::Delete {
                    offset,
                    deleted_bytes,
                } => {
                    self.apply_insert(*offset, deleted_bytes)?;
                    inverse_ops.push(EditOp::Insert {
                        offset: *offset,
                        bytes: deleted_bytes.clone(),
                    });
                }
            }
        }
        let cursor = group.cursor_before.min(self.total_bytes);
        self.redo_stack.push(group);
        self.dirty = self.clean_undo_depth != Some(self.undo_stack.len());
        self.revision = self.revision.wrapping_add(1);
        Ok(Some((cursor, inverse_ops)))
    }

    /// Redo the top undone edit group. Returns `Some((restored_cursor_byte, forward_ops_applied))`.
    pub fn redo_with_cursor(&mut self) -> Result<Option<(u64, Vec<EditOp>)>> {
        let Some(group) = self.redo_stack.pop() else {
            return Ok(None);
        };
        let mut forward_ops = Vec::with_capacity(group.ops.len());
        for op in &group.ops {
            match op {
                EditOp::Insert { offset, bytes } => {
                    self.apply_insert(*offset, bytes)?;
                    forward_ops.push(op.clone());
                }
                EditOp::Delete {
                    offset,
                    deleted_bytes,
                } => {
                    self.apply_delete(*offset, deleted_bytes.len() as u64)?;
                    forward_ops.push(op.clone());
                }
            }
        }
        let cursor = group.cursor_after.min(self.total_bytes);
        self.undo_stack.push(group);
        self.dirty = self.clean_undo_depth != Some(self.undo_stack.len());
        self.revision = self.revision.wrapping_add(1);
        Ok(Some((cursor, forward_ops)))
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
            self.read_from_piece(piece, local_start, &mut dst[dst_pos..dst_pos + take])?;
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
            let src = self.original.as_ref().unwrap();
            let (starts_with_lf, ends_with_cr) = read_boundary_flags(src, 0, len, self.encoding)?;
            let line_breaks = if len <= 512 * 1024 {
                let mut raw = vec![0u8; len as usize];
                src.read_exact_at(0, &mut raw)?;
                Some(scan_newlines_for_encoding(&raw, self.encoding).0)
            } else {
                None
            };
            self.pieces.push(Piece {
                source: PieceSource::Original,
                offset: 0,
                len,
                line_breaks,
                starts_with_lf,
                ends_with_cr,
            });
        }
        self.total_bytes = len;
        self.dirty = false;
        self.clean_undo_depth = Some(self.undo_stack.len());
        self.revision = self.revision.wrapping_add(1);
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
        let (line_breaks, starts_with_lf, ends_with_cr) =
            scan_newlines_for_encoding(bytes, self.encoding);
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
                new_pieces.push(p);
            } else if p_start >= offset && p_end <= end {
                // Completely inside deleted range -> drop
            } else if p_start < offset && p_end > end {
                let left_len = offset - p_start;
                let right_skip = end - p_start;
                let (left, _) = self.split_piece(p, left_len)?;
                let (_, right) = self.split_piece(p, right_skip)?;
                new_pieces.push(left);
                new_pieces.push(right);
            } else if p_start < offset {
                let left_len = offset - p_start;
                let (left, _) = self.split_piece(p, left_len)?;
                new_pieces.push(left);
            } else {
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

        let (left_ends_cr, right_starts_lf) = if !self.encoding.is_utf16() {
            let left_last = self.read_single_byte(piece.source, piece.offset + left_len - 1)?;
            let right_first = self.read_single_byte(piece.source, piece.offset + left_len)?;
            (left_last == b'\r', right_first == b'\n')
        } else {
            let le = self.encoding == TextEncoding::Utf16Le;
            let left_cr = if left_len >= 2 {
                let mut b = [0u8; 2];
                self.read_from_source(piece.source, piece.offset + left_len - 2, &mut b)?;
                let u = if le {
                    u16::from_le_bytes(b)
                } else {
                    u16::from_be_bytes(b)
                };
                u == 0x000D
            } else {
                false
            };
            let right_lf = if right_len >= 2 {
                let mut b = [0u8; 2];
                self.read_from_source(piece.source, piece.offset + left_len, &mut b)?;
                let u = if le {
                    u16::from_le_bytes(b)
                } else {
                    u16::from_be_bytes(b)
                };
                u == 0x000A
            } else {
                false
            };
            (left_cr, right_lf)
        };

        // Compute exact line_breaks if the piece is small enough (<= 256 KiB) or from Append.
        let (left_breaks, right_breaks) =
            if piece.line_breaks.is_some() && piece.len <= 256 * 1024 {
                let mut lbuf = vec![0u8; left_len as usize];
                let mut rbuf = vec![0u8; right_len as usize];
                self.read_from_source(piece.source, piece.offset, &mut lbuf)?;
                self.read_from_source(piece.source, piece.offset + left_len, &mut rbuf)?;
                (
                    Some(scan_newlines_for_encoding(&lbuf, self.encoding).0),
                    Some(scan_newlines_for_encoding(&rbuf, self.encoding).0),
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
            ends_with_cr: left_ends_cr,
        };
        let right = Piece {
            source: piece.source,
            offset: piece.offset + left_len,
            len: right_len,
            line_breaks: right_breaks,
            starts_with_lf: right_starts_lf,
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

    fn read_from_piece_uncached(
        &self,
        piece: &Piece,
        local_off: u64,
        dst: &mut [u8],
    ) -> Result<()> {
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

fn read_boundary_flags(
    source: &PagedFileSource,
    offset: u64,
    len: u64,
    encoding: TextEncoding,
) -> Result<(bool, bool)> {
    if len == 0 {
        return Ok((false, false));
    }
    if !encoding.is_utf16() {
        let mut first = [0u8; 1];
        let mut last = [0u8; 1];
        source.read_exact_at(offset, &mut first)?;
        source.read_exact_at(offset + len - 1, &mut last)?;
        return Ok((first[0] == b'\n', last[0] == b'\r'));
    }
    if len < 2 {
        return Ok((false, false));
    }
    let le = encoding == TextEncoding::Utf16Le;
    let mut first = [0u8; 2];
    let mut last = [0u8; 2];
    source.read_exact_at(offset, &mut first)?;
    let even_end = len & !1;
    source.read_exact_at(offset + even_end - 2, &mut last)?;
    let f_u16 = if le {
        u16::from_le_bytes(first)
    } else {
        u16::from_be_bytes(first)
    };
    let l_u16 = if le {
        u16::from_le_bytes(last)
    } else {
        u16::from_be_bytes(last)
    };
    Ok((f_u16 == 0x000A, l_u16 == 0x000D))
}

/// Count logical line breaks (CRLF counts as 1, standalone LF or CR counts as 1)
/// using `memchr` SIMD acceleration for single-byte / UTF-8 encodings.
pub fn scan_newlines_single_byte(bytes: &[u8]) -> (u64, bool, bool) {
    scan_newlines_for_encoding(bytes, TextEncoding::Utf8)
}
