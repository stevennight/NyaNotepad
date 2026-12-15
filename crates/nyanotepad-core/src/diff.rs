use crate::buffer::{BufferSnapshot, PieceSource};
use crate::encoding::{TextEncoding, find_next_newline};
use crate::error::Result;
use crate::source::PagedFileSource;
use std::sync::atomic::{AtomicBool, Ordering};

pub const LARGE_DIFF_CHUNK_SIZE: usize = 64 * 1024; // 64 KiB chunk unit for GB-scale files
pub const MAX_INLINE_DIFF_LINES: usize = 4000;

const LOCALIZED_MID_LIMIT: u64 = 256 * 1024;
const RESYNC_WINDOW_BYTES: usize = 128 * 1024;
const RESYNC_ANCHOR_LEN: usize = 64;
const RESYNC_VERIFY_LEN: usize = 256;
const MERGE_GAP_BYTES: u64 = 1024;
const MAX_MERGED_HUNK_BYTES: u64 = 48 * 1024;
const MAX_CHANGED_RANGES: usize = 500;
const MAX_PREVIEW_HUNKS: usize = 64;
const MAX_HUNK_PREVIEW_BYTES: usize = 48 * 1024;
const LOCAL_CONTEXT_SCAN_BYTES: u64 = 4 * 1024;
const LONG_LINE_SNIPPET_PADDING: u64 = 512;
const LOCAL_CONTEXT_LINES: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLineKind {
    Equal,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub left_line: Option<usize>,
    pub right_line: Option<usize>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextDiffReport {
    pub lines: Vec<DiffLine>,
    pub added_count: usize,
    pub removed_count: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkDiffKind {
    Modified,
    OnlyInLeft,
    OnlyInRight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LargeDiffStrategy {
    /// Disk fingerprint matched open-time baseline; exact dirty regions were extracted
    /// directly from the Piece Table in O(pieces) without scanning untouched gigabytes.
    PieceTableDirtyRegions,
    /// Full bounded-memory streaming comparison (prefix/suffix trim + 64 KiB scan with resync).
    StreamingChunked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkDiffRange {
    /// Summary byte start (min of `left_start` and `right_start`).
    pub start_byte: u64,
    /// Summary byte end (max of `left_end` and `right_end`).
    pub end_byte: u64,
    pub left_start: u64,
    pub left_end: u64,
    pub right_start: u64,
    pub right_end: u64,
    pub kind: ChunkDiffKind,
    /// Byte offset in the left source where `preview`'s first line starts.
    pub left_preview_start: u64,
    /// Byte offset in the right source where `preview`'s first line starts.
    pub right_preview_start: u64,
    /// Optional 1-based line number of `left_preview_start` (populated when exact line index is available).
    pub left_start_line: Option<u64>,
    /// Optional 1-based line number of `right_preview_start` (populated when exact line index is available).
    pub right_start_line: Option<u64>,
    /// Bounded local line-level diff preview around this changed region.
    pub preview: Option<TextDiffReport>,
}

#[derive(Debug, Clone)]
pub struct LargeFileDiffReport {
    pub left_bytes: u64,
    pub right_bytes: u64,
    pub total_chunks: u64,
    pub identical_chunks: u64,
    pub changed_ranges: Vec<ChunkDiffRange>,
    pub strategy: LargeDiffStrategy,
    /// True if the disk file's fingerprint changed externally since the document was opened.
    pub external_disk_changed: bool,
    /// True if an external modification overwrote the same underlying OS file in-place,
    /// meaning untouched `Original` pieces read the latest disk bytes rather than a frozen copy.
    pub in_place_external_warning: bool,
    /// True if the scan was cancelled early or hit the changed-range cap.
    pub truncated: bool,
}

/// Line-level diff for normal-sized texts (with bounded line cap so pathological inputs never hang).
/// When `context_only` is true, collapses long unchanged runs to `context_lines` around each change.
pub fn diff_lines(
    left: &str,
    right: &str,
    context_only: bool,
    context_lines: usize,
) -> TextDiffReport {
    let a: Vec<&str> = left.lines().collect();
    let b: Vec<&str> = right.lines().collect();

    // Trim common prefix and suffix first (fast path for localized edits)
    let mut prefix = 0usize;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix < (a.len() - prefix)
        && suffix < (b.len() - prefix)
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let a_mid = &a[prefix..a.len() - suffix];
    let b_mid = &b[prefix..b.len() - suffix];

    let mut raw: Vec<DiffLine> = Vec::with_capacity(a.len().max(b.len()) + 16);

    for (i, line) in a[..prefix].iter().enumerate() {
        raw.push(DiffLine {
            kind: DiffLineKind::Equal,
            left_line: Some(i + 1),
            right_line: Some(i + 1),
            text: (*line).to_string(),
        });
    }

    let mut added_count = 0usize;
    let mut removed_count = 0usize;
    let mut truncated = false;

    if a_mid.len().saturating_mul(b_mid.len()) <= 4_000_000 {
        // Exact LCS dynamic programming over the trimmed middle slice
        let m = a_mid.len();
        let n = b_mid.len();
        let mut dp = vec![0u32; (m + 1) * (n + 1)];
        let stride = n + 1;
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i * stride + j] = if a_mid[i] == b_mid[j] {
                    dp[(i + 1) * stride + (j + 1)] + 1
                } else {
                    dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
                };
            }
        }

        let mut i = 0usize;
        let mut j = 0usize;
        while i < m || j < n {
            if i < m && j < n && a_mid[i] == b_mid[j] {
                raw.push(DiffLine {
                    kind: DiffLineKind::Equal,
                    left_line: Some(prefix + i + 1),
                    right_line: Some(prefix + j + 1),
                    text: a_mid[i].to_string(),
                });
                i += 1;
                j += 1;
            } else if i < m && (j == n || dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)]) {
                raw.push(DiffLine {
                    kind: DiffLineKind::Removed,
                    left_line: Some(prefix + i + 1),
                    right_line: None,
                    text: a_mid[i].to_string(),
                });
                removed_count += 1;
                i += 1;
            } else {
                raw.push(DiffLine {
                    kind: DiffLineKind::Added,
                    left_line: None,
                    right_line: Some(prefix + j + 1),
                    text: b_mid[j].to_string(),
                });
                added_count += 1;
                j += 1;
            }
        }
    } else {
        // Bounded fallback for huge middle diffs: emit removed block then added block
        truncated = true;
        for (i, line) in a_mid.iter().take(MAX_INLINE_DIFF_LINES / 2).enumerate() {
            raw.push(DiffLine {
                kind: DiffLineKind::Removed,
                left_line: Some(prefix + i + 1),
                right_line: None,
                text: (*line).to_string(),
            });
            removed_count += 1;
        }
        for (j, line) in b_mid.iter().take(MAX_INLINE_DIFF_LINES / 2).enumerate() {
            raw.push(DiffLine {
                kind: DiffLineKind::Added,
                left_line: None,
                right_line: Some(prefix + j + 1),
                text: (*line).to_string(),
            });
            added_count += 1;
        }
    }

    let a_suf_start = a.len() - suffix;
    let b_suf_start = b.len() - suffix;
    for k in 0..suffix {
        raw.push(DiffLine {
            kind: DiffLineKind::Equal,
            left_line: Some(a_suf_start + k + 1),
            right_line: Some(b_suf_start + k + 1),
            text: a[a_suf_start + k].to_string(),
        });
    }

    let lines = if context_only {
        filter_context_lines(&raw, context_lines)
    } else {
        raw
    };

    TextDiffReport {
        lines,
        added_count,
        removed_count,
        truncated,
    }
}

fn filter_context_lines(raw: &[DiffLine], ctx: usize) -> Vec<DiffLine> {
    let mut keep = vec![false; raw.len()];
    for (idx, line) in raw.iter().enumerate() {
        if line.kind != DiffLineKind::Equal {
            let start = idx.saturating_sub(ctx);
            let end = (idx + ctx + 1).min(raw.len());
            for flag in &mut keep[start..end] {
                *flag = true;
            }
        }
    }
    raw.iter()
        .enumerate()
        .filter_map(|(i, l)| if keep[i] { Some(l.clone()) } else { None })
        .collect()
}

/// Bounded-memory large-file diff between two on-disk `PagedFileSource`s.
/// Never loads either file fully into RAM.
pub fn diff_large_files_chunked(
    left: &PagedFileSource,
    right: &PagedFileSource,
) -> Result<LargeFileDiffReport> {
    let left_enc = detect_source_encoding(left, None)?;
    let right_enc = detect_source_encoding(right, None)?;
    let left_view = ByteView::from_paged_file(left, left_enc)?;
    let right_view = ByteView::from_paged_file(right, right_enc)?;
    diff_views_streaming(&left_view, &right_view, false, false, None)
}

/// Bounded-memory large-file diff between the current on-disk file (`disk`, left)
/// and the editor's live `BufferSnapshot` (`snapshot`, right — including all unsaved Piece Table edits).
///
/// - When the disk file matches the open-time fingerprint (no external change), extracts exact
///   dirty regions directly from the Piece Table in O(pieces) time (milliseconds even on GB files).
/// - When the disk file changed externally, runs bounded-memory streaming comparison with
///   prefix/suffix trimming and anchored resynchronization so edits that shift byte offsets
///   still isolate localized hunks instead of marking the rest of the file changed.
pub fn diff_disk_with_snapshot(
    disk: &PagedFileSource,
    snapshot: &BufferSnapshot,
    external_hint: bool,
    cancel: Option<&AtomicBool>,
) -> Result<LargeFileDiffReport> {
    let orig = snapshot.original_source();
    let disk_changed_since_open = external_hint
        || match orig {
            Some(o) => o.fingerprint() != disk.fingerprint(),
            None => true,
        };

    let disk_enc = if disk_changed_since_open {
        detect_source_encoding(disk, Some(snapshot.encoding()))?
    } else {
        snapshot.encoding()
    };

    let disk_view = ByteView::from_paged_file(disk, disk_enc)?;
    let snap_view = ByteView::from_snapshot(snapshot)?;

    if !disk_changed_since_open
        && orig.is_some()
        && let Some(raw_ranges) =
            extract_piece_table_dirty_ranges(&disk_view, &snap_view, snapshot, cancel)?
    {
        return build_report_from_raw_ranges(
            &disk_view,
            &snap_view,
            raw_ranges,
            LargeDiffStrategy::PieceTableDirtyRegions,
            false,
            false,
            is_cancelled(cancel),
        );
    }

    let in_place_external_warning = disk_changed_since_open
        && orig.is_some_and(|o| o.shares_underlying_file(disk));

    diff_views_streaming(
        &disk_view,
        &snap_view,
        disk_changed_since_open,
        in_place_external_warning,
        cancel,
    )
}

/// Bounded-memory large-file diff between two live `BufferSnapshot`s (e.g. split tabs,
/// including unsaved edits or untitled large buffers).
pub fn diff_large_snapshots(
    left: &BufferSnapshot,
    right: &BufferSnapshot,
    cancel: Option<&AtomicBool>,
) -> Result<LargeFileDiffReport> {
    let left_view = ByteView::from_snapshot(left)?;
    let right_view = ByteView::from_snapshot(right)?;
    diff_views_streaming(&left_view, &right_view, false, false, cancel)
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::Relaxed))
}

fn detect_source_encoding(
    src: &PagedFileSource,
    preferred: Option<TextEncoding>,
) -> Result<TextEncoding> {
    let sample_len = src.len().min(64 * 1024) as usize;
    let mut sample = vec![0u8; sample_len];
    let n = if sample_len > 0 {
        src.read_uncached_at(0, &mut sample)?
    } else {
        0
    };
    let slice = &sample[..n];
    if slice.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Ok(TextEncoding::Utf8Bom);
    }
    if slice.starts_with(&[0xFF, 0xFE]) {
        return Ok(TextEncoding::Utf16Le);
    }
    if slice.starts_with(&[0xFE, 0xFF]) {
        return Ok(TextEncoding::Utf16Be);
    }
    if let Some(pref) = preferred {
        return Ok(pref);
    }
    Ok(TextEncoding::detect(slice))
}

enum ByteView<'a> {
    PagedFile {
        src: &'a PagedFileSource,
        encoding: TextEncoding,
        content_start: u64,
    },
    Snapshot {
        snap: &'a BufferSnapshot,
        piece_starts: Vec<u64>,
        content_start: u64,
    },
}

impl<'a> ByteView<'a> {
    fn from_paged_file(src: &'a PagedFileSource, encoding: TextEncoding) -> Result<Self> {
        let bom = encoding.bom_bytes();
        let content_start = if !bom.is_empty() && src.len() >= bom.len() as u64 {
            let mut head = [0u8; 4];
            let n = src.read_uncached_at(0, &mut head[..bom.len()])?;
            if n == bom.len() && &head[..n] == bom {
                bom.len() as u64
            } else {
                0
            }
        } else {
            0
        };
        Ok(Self::PagedFile {
            src,
            encoding,
            content_start,
        })
    }

    fn from_snapshot(snap: &'a BufferSnapshot) -> Result<Self> {
        let pieces = snap.pieces();
        let mut piece_starts = Vec::with_capacity(pieces.len());
        let mut acc = 0u64;
        for p in pieces {
            piece_starts.push(acc);
            acc += p.len;
        }
        let bom = snap.encoding().bom_bytes();
        let content_start = if !bom.is_empty() && snap.total_bytes() >= bom.len() as u64 {
            let mut head = [0u8; 4];
            let n = snap.read_uncached_into(0, &mut head[..bom.len()])?;
            if n == bom.len() && &head[..n] == bom {
                bom.len() as u64
            } else {
                0
            }
        } else {
            0
        };
        Ok(Self::Snapshot {
            snap,
            piece_starts,
            content_start,
        })
    }

    fn len(&self) -> u64 {
        match self {
            Self::PagedFile { src, .. } => src.len(),
            Self::Snapshot { snap, .. } => snap.total_bytes(),
        }
    }

    fn encoding(&self) -> TextEncoding {
        match self {
            Self::PagedFile { encoding, .. } => *encoding,
            Self::Snapshot { snap, .. } => snap.encoding(),
        }
    }

    fn content_start(&self) -> u64 {
        match self {
            Self::PagedFile { content_start, .. } | Self::Snapshot { content_start, .. } => {
                *content_start
            }
        }
    }

    fn read_at(&self, offset: u64, dst: &mut [u8]) -> Result<usize> {
        if dst.is_empty() || offset >= self.len() {
            return Ok(0);
        }
        match self {
            Self::PagedFile { src, .. } => src.read_uncached_at(offset, dst),
            Self::Snapshot {
                snap, piece_starts, ..
            } => {
                let pieces = snap.pieces();
                if pieces.is_empty() {
                    return Ok(0);
                }
                let mut idx = piece_starts.partition_point(|&s| s <= offset).saturating_sub(1);
                let mut remaining = ((snap.total_bytes() - offset) as usize).min(dst.len());
                let mut dst_pos = 0usize;
                let mut cur_off = offset;

                while idx < pieces.len() && remaining > 0 {
                    let p_start = piece_starts[idx];
                    let p_len = pieces[idx].len;
                    if cur_off >= p_start + p_len {
                        idx += 1;
                        continue;
                    }
                    let local_off = cur_off - p_start;
                    let take = ((p_len - local_off) as usize).min(remaining);
                    let n = snap.read_piece_uncached(idx, local_off, &mut dst[dst_pos..dst_pos + take])?;
                    dst_pos += n;
                    remaining -= n;
                    cur_off += n as u64;
                    if n < take {
                        break;
                    }
                    idx += 1;
                }
                Ok(dst_pos)
            }
        }
    }

    fn read_exact_vec(&self, start: u64, end: u64) -> Result<Vec<u8>> {
        let clamped_start = start.min(self.len());
        let clamped_end = end.min(self.len()).max(clamped_start);
        let len = (clamped_end - clamped_start) as usize;
        let mut buf = vec![0u8; len];
        let n = self.read_at(clamped_start, &mut buf)?;
        buf.truncate(n);
        Ok(buf)
    }
}

/// Extract exact dirty regions directly from a `BufferSnapshot`'s Piece Table when its
/// `Original` source matches the disk file. Returns `Ok(None)` if pieces are non-monotonic
/// so caller falls back cleanly to streaming comparison.
fn extract_piece_table_dirty_ranges(
    disk: &ByteView<'_>,
    snap_view: &ByteView<'_>,
    snap: &BufferSnapshot,
    cancel: Option<&AtomicBool>,
) -> Result<Option<Vec<(u64, u64, u64, u64)>>> {
    let disk_len = disk.len();
    let mut prev_orig_end = 0u64;
    let mut doc_off = 0u64;
    let mut dirty_doc_start: Option<u64> = None;
    let mut ranges = Vec::new();

    for piece in snap.pieces() {
        if is_cancelled(cancel) {
            break;
        }
        if piece.len == 0 {
            continue;
        }
        match piece.source {
            PieceSource::Append => {
                if dirty_doc_start.is_none() {
                    dirty_doc_start = Some(doc_off);
                }
                doc_off += piece.len;
            }
            PieceSource::Original => {
                if piece.offset < prev_orig_end || piece.offset.saturating_add(piece.len) > disk_len {
                    return Ok(None);
                }
                let l0 = prev_orig_end;
                let l1 = piece.offset;
                let r0 = dirty_doc_start.unwrap_or(doc_off);
                let r1 = doc_off;
                if (l0 < l1 || r0 < r1)
                    && let Some(trimmed) = trim_common_edges(disk, snap_view, l0, l1, r0, r1, cancel)?
                {
                    ranges.push(trimmed);
                }
                dirty_doc_start = None;
                prev_orig_end = piece.offset + piece.len;
                doc_off += piece.len;
            }
        }
    }

    if !is_cancelled(cancel) {
        let l0 = prev_orig_end;
        let l1 = disk_len;
        let r0 = dirty_doc_start.unwrap_or(doc_off);
        let r1 = doc_off;
        if (l0 < l1 || r0 < r1)
            && let Some(trimmed) = trim_common_edges(disk, snap_view, l0, l1, r0, r1, cancel)?
        {
            ranges.push(trimmed);
        }
    }

    Ok(Some(ranges))
}

/// Narrow a differing pair `(l0..l1, r0..r1)` by trimming identical leading and trailing bytes
/// in bounded memory. Returns `None` if both byte spans turn out to be completely identical.
fn trim_common_edges(
    left: &ByteView<'_>,
    right: &ByteView<'_>,
    mut l0: u64,
    mut l1: u64,
    mut r0: u64,
    mut r1: u64,
    cancel: Option<&AtomicBool>,
) -> Result<Option<(u64, u64, u64, u64)>> {
    const STEP: usize = 16 * 1024;
    let mut lbuf = vec![0u8; STEP];
    let mut rbuf = vec![0u8; STEP];

    // Trim common prefix
    while l0 < l1 && r0 < r1 && !is_cancelled(cancel) {
        let take = (l1 - l0).min(r1 - r0).min(STEP as u64) as usize;
        let ln = left.read_at(l0, &mut lbuf[..take])?;
        let rn = right.read_at(r0, &mut rbuf[..take])?;
        let n = ln.min(rn);
        if n == 0 {
            break;
        }
        if lbuf[..n] == rbuf[..n] {
            l0 += n as u64;
            r0 += n as u64;
            if n < take {
                break;
            }
        } else {
            let m = first_mismatch(&lbuf[..n], &rbuf[..n]);
            l0 += m as u64;
            r0 += m as u64;
            break;
        }
    }

    // Trim common suffix
    while l0 < l1 && r0 < r1 && !is_cancelled(cancel) {
        let take = (l1 - l0).min(r1 - r0).min(STEP as u64) as usize;
        let ln = left.read_at(l1 - take as u64, &mut lbuf[..take])?;
        let rn = right.read_at(r1 - take as u64, &mut rbuf[..take])?;
        if ln != take || rn != take {
            break;
        }
        if lbuf[..take] == rbuf[..take] {
            l1 -= take as u64;
            r1 -= take as u64;
        } else {
            let m = trailing_match(&lbuf[..take], &rbuf[..take]);
            l1 -= m as u64;
            r1 -= m as u64;
            break;
        }
    }

    if l0 == l1 && r0 == r1 {
        Ok(None)
    } else {
        Ok(Some((l0, l1, r0, r1)))
    }
}

fn first_mismatch(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    for i in 0..n {
        if a[i] != b[i] {
            return i;
        }
    }
    n
}

fn trailing_match(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let mut k = 0usize;
    while k < n && a[a.len() - 1 - k] == b[b.len() - 1 - k] {
        k += 1;
    }
    k
}

fn diff_views_streaming(
    left: &ByteView<'_>,
    right: &ByteView<'_>,
    external_disk_changed: bool,
    in_place_external_warning: bool,
    cancel: Option<&AtomicBool>,
) -> Result<LargeFileDiffReport> {
    let left_bytes = left.len();
    let right_bytes = right.len();
    let min_bytes = left_bytes.min(right_bytes);
    let chunk_size = LARGE_DIFF_CHUNK_SIZE as u64;

    let mut lbuf = vec![0u8; LARGE_DIFF_CHUNK_SIZE];
    let mut rbuf = vec![0u8; LARGE_DIFF_CHUNK_SIZE];

    // 1. Scan common prefix in 64 KiB chunks
    let mut prefix = 0u64;
    let mut cancelled = false;
    while prefix < min_bytes {
        if is_cancelled(cancel) {
            cancelled = true;
            break;
        }
        let take = (min_bytes - prefix).min(chunk_size) as usize;
        let ln = left.read_at(prefix, &mut lbuf[..take])?;
        let rn = right.read_at(prefix, &mut rbuf[..take])?;
        let n = ln.min(rn);
        if n == 0 {
            break;
        }
        if lbuf[..n] == rbuf[..n] {
            prefix += n as u64;
            if ln != rn || n < take {
                break;
            }
        } else {
            prefix += first_mismatch(&lbuf[..n], &rbuf[..n]) as u64;
            break;
        }
    }

    if cancelled {
        return build_report_from_raw_ranges(
            left,
            right,
            Vec::new(),
            LargeDiffStrategy::StreamingChunked,
            external_disk_changed,
            in_place_external_warning,
            true,
        );
    }

    // Fast exit: completely identical
    if prefix == left_bytes && prefix == right_bytes {
        let total_chunks = left_bytes.div_ceil(chunk_size);
        return Ok(LargeFileDiffReport {
            left_bytes,
            right_bytes,
            total_chunks,
            identical_chunks: total_chunks,
            changed_ranges: Vec::new(),
            strategy: LargeDiffStrategy::StreamingChunked,
            external_disk_changed,
            in_place_external_warning,
            truncated: false,
        });
    }

    // 2. Scan common suffix backward in 64 KiB chunks
    let max_suffix = (left_bytes - prefix).min(right_bytes - prefix);
    let mut suffix = 0u64;
    while suffix < max_suffix {
        if is_cancelled(cancel) {
            cancelled = true;
            break;
        }
        let take = (max_suffix - suffix).min(chunk_size) as usize;
        let ln = left.read_at(left_bytes - suffix - take as u64, &mut lbuf[..take])?;
        let rn = right.read_at(right_bytes - suffix - take as u64, &mut rbuf[..take])?;
        if ln != take || rn != take {
            break;
        }
        if lbuf[..take] == rbuf[..take] {
            suffix += take as u64;
        } else {
            suffix += trailing_match(&lbuf[..take], &rbuf[..take]) as u64;
            break;
        }
    }

    let l_mid_start = prefix;
    let l_mid_end = left_bytes - suffix;
    let r_mid_start = prefix;
    let r_mid_end = right_bytes - suffix;

    if cancelled {
        return build_report_from_raw_ranges(
            left,
            right,
            vec![(l_mid_start, l_mid_end, r_mid_start, r_mid_end)],
            LargeDiffStrategy::StreamingChunked,
            external_disk_changed,
            in_place_external_warning,
            true,
        );
    }

    let l_rem = l_mid_end - l_mid_start;
    let r_rem = r_mid_end - r_mid_start;

    // 3a. Single localized diff (even if offsets shifted across gigabytes!)
    if l_rem <= LOCALIZED_MID_LIMIT && r_rem <= LOCALIZED_MID_LIMIT {
        return build_report_from_raw_ranges(
            left,
            right,
            vec![(l_mid_start, l_mid_end, r_mid_start, r_mid_end)],
            LargeDiffStrategy::StreamingChunked,
            external_disk_changed,
            in_place_external_warning,
            false,
        );
    }

    // 3b. Multi-region or large diff: stream middle with bounded anchored resynchronization
    let mut raw_ranges: Vec<(u64, u64, u64, u64)> = Vec::new();
    let mut l_pos = l_mid_start;
    let mut r_pos = r_mid_start;
    let mut open_diff: Option<(u64, u64)> = None;
    let mut truncated = false;
    let mut l_win = vec![0u8; RESYNC_WINDOW_BYTES];
    let mut r_win = vec![0u8; RESYNC_WINDOW_BYTES];

    while l_pos < l_mid_end || r_pos < r_mid_end {
        if is_cancelled(cancel) {
            truncated = true;
            break;
        }
        if raw_ranges.len() >= MAX_CHANGED_RANGES {
            truncated = true;
            let (ds_l, ds_r) = open_diff.take().unwrap_or((l_pos, r_pos));
            raw_ranges.push((ds_l, l_mid_end, ds_r, r_mid_end));
            break;
        }
        if l_pos >= l_mid_end || r_pos >= r_mid_end {
            let (ds_l, ds_r) = open_diff.take().unwrap_or((l_pos, r_pos));
            raw_ranges.push((ds_l, l_mid_end, ds_r, r_mid_end));
            break;
        }

        let l_take = (l_mid_end - l_pos).min(chunk_size) as usize;
        let r_take = (r_mid_end - r_pos).min(chunk_size) as usize;
        let ln = left.read_at(l_pos, &mut lbuf[..l_take])?;
        let rn = right.read_at(r_pos, &mut rbuf[..r_take])?;
        let common_n = ln.min(rn);

        if common_n == 0 {
            let (ds_l, ds_r) = open_diff.take().unwrap_or((l_pos, r_pos));
            raw_ranges.push((ds_l, l_mid_end, ds_r, r_mid_end));
            break;
        }

        if lbuf[..common_n] == rbuf[..common_n] {
            if let Some((ds_l, ds_r)) = open_diff.take() {
                raw_ranges.push((ds_l, l_pos, ds_r, r_pos));
            }
            l_pos += common_n as u64;
            r_pos += common_n as u64;
            continue;
        }

        if open_diff.is_none() {
            let m = first_mismatch(&lbuf[..common_n], &rbuf[..common_n]) as u64;
            l_pos += m;
            r_pos += m;
            open_diff = Some((l_pos, r_pos));
        }

        // Attempt bounded resynchronization within ±128 KiB
        let lw_take = (l_mid_end - l_pos).min(RESYNC_WINDOW_BYTES as u64) as usize;
        let rw_take = (r_mid_end - r_pos).min(RESYNC_WINDOW_BYTES as u64) as usize;
        let lwn = left.read_at(l_pos, &mut l_win[..lw_take])?;
        let rwn = right.read_at(r_pos, &mut r_win[..rw_take])?;

        if let Some((dl, dr, matched)) = find_resync(&l_win[..lwn], &r_win[..rwn]) {
            let (ds_l, ds_r) = open_diff.take().unwrap_or((l_pos, r_pos));
            let end_l = l_pos + dl as u64;
            let end_r = r_pos + dr as u64;
            if end_l > ds_l || end_r > ds_r {
                raw_ranges.push((ds_l, end_l, ds_r, end_r));
            }
            l_pos = end_l + matched as u64;
            r_pos = end_r + matched as u64;
        } else {
            // No local resync: advance by one chunk while keeping open_diff coalesced
            let step_l = (l_mid_end - l_pos).min(chunk_size).max(1);
            let step_r = (r_mid_end - r_pos).min(chunk_size).max(1);
            l_pos = (l_pos + step_l).min(l_mid_end);
            r_pos = (r_pos + step_r).min(r_mid_end);
        }
    }

    if let Some((ds_l, ds_r)) = open_diff {
        raw_ranges.push((ds_l, l_mid_end, ds_r, r_mid_end));
    }

    build_report_from_raw_ranges(
        left,
        right,
        raw_ranges,
        LargeDiffStrategy::StreamingChunked,
        external_disk_changed,
        in_place_external_warning,
        truncated,
    )
}

/// Find the closest verified synchronization point `(dl, dr, matched_len)` between `l_win` and `r_win`.
fn find_resync(l_win: &[u8], r_win: &[u8]) -> Option<(usize, usize, usize)> {
    if l_win.len() < RESYNC_ANCHOR_LEN || r_win.len() < RESYNC_ANCHOR_LEN {
        return None;
    }

    const PROBES: [usize; 6] = [0, 64, 512, 4096, 16384, 49152];
    let mut best: Option<(usize, usize, usize)> = None;

    let consider = |best: &mut Option<(usize, usize, usize)>, mut dl: usize, mut dr: usize| {
        if dl == 0 && dr == 0 {
            return;
        }
        // Verify enough consecutive bytes match to prevent false sync on short repeated patterns
        let avail = (l_win.len() - dl).min(r_win.len() - dr);
        let need = RESYNC_VERIFY_LEN.min(avail);
        if need < RESYNC_ANCHOR_LEN || l_win[dl..dl + need] != r_win[dr..dr + need] {
            return;
        }
        // Walk backward to find the exact end of the differing region
        while dl > 0 && dr > 0 && l_win[dl - 1] == r_win[dr - 1] {
            dl -= 1;
            dr -= 1;
        }
        if dl == 0 && dr == 0 {
            return;
        }
        // Extend forward match length within the window
        let mut matched = need;
        let max_m = (l_win.len() - dl).min(r_win.len() - dr);
        while matched < max_m && l_win[dl + matched] == r_win[dr + matched] {
            matched += 1;
        }
        let score = dl + dr;
        if best.is_none_or(|(bl, br, _)| score < bl + br) {
            *best = Some((dl, dr, matched));
        }
    };

    for &probe in &PROBES {
        // Anchor from left searched inside right (handles insertions in right or replacements)
        if probe + RESYNC_ANCHOR_LEN <= l_win.len() {
            let needle = &l_win[probe..probe + RESYNC_ANCHOR_LEN];
            let finder = memchr::memmem::Finder::new(needle);
            let mut search_from = 0usize;
            for _ in 0..8 {
                let Some(rel) = finder.find(&r_win[search_from..]) else {
                    break;
                };
                let dr = search_from + rel;
                consider(&mut best, probe, dr);
                search_from = dr + 1;
                if search_from + RESYNC_ANCHOR_LEN > r_win.len() {
                    break;
                }
            }
        }

        // Anchor from right searched inside left (handles deletions from right / only-in-left)
        if probe + RESYNC_ANCHOR_LEN <= r_win.len() {
            let needle = &r_win[probe..probe + RESYNC_ANCHOR_LEN];
            let finder = memchr::memmem::Finder::new(needle);
            let mut search_from = 0usize;
            for _ in 0..8 {
                let Some(rel) = finder.find(&l_win[search_from..]) else {
                    break;
                };
                let dl = search_from + rel;
                consider(&mut best, dl, probe);
                search_from = dl + 1;
                if search_from + RESYNC_ANCHOR_LEN > l_win.len() {
                    break;
                }
            }
        }

        if best.is_some() {
            break;
        }
    }

    best
}

fn build_report_from_raw_ranges(
    left: &ByteView<'_>,
    right: &ByteView<'_>,
    raw_ranges: Vec<(u64, u64, u64, u64)>,
    strategy: LargeDiffStrategy,
    external_disk_changed: bool,
    in_place_external_warning: bool,
    mut truncated: bool,
) -> Result<LargeFileDiffReport> {
    let left_bytes = left.len();
    let right_bytes = right.len();
    let max_bytes = left_bytes.max(right_bytes);
    let chunk_size = LARGE_DIFF_CHUNK_SIZE as u64;
    let total_chunks = max_bytes.div_ceil(chunk_size);

    // Coalesce closely adjacent raw ranges so nearby edits share one crisp diff hunk
    let mut merged: Vec<(u64, u64, u64, u64)> = Vec::new();
    for (l0, l1, r0, r1) in raw_ranges {
        if l0 == l1 && r0 == r1 {
            continue;
        }
        if let Some(last) = merged.last_mut()
            && l0 >= last.1
            && r0 >= last.3
            && l0 - last.1 <= MERGE_GAP_BYTES
            && r0 - last.3 <= MERGE_GAP_BYTES
            && l1 - last.0 <= MAX_MERGED_HUNK_BYTES
            && r1 - last.2 <= MAX_MERGED_HUNK_BYTES
        {
            last.1 = l1;
            last.3 = r1;
        } else {
            merged.push((l0, l1, r0, r1));
        }
    }

    if merged.len() > MAX_CHANGED_RANGES {
        merged.truncate(MAX_CHANGED_RANGES);
        truncated = true;
    }

    // Compute union of touched 64 KiB chunks for accurate chunk summary statistics
    let mut touched_intervals: Vec<(u64, u64)> = Vec::with_capacity(merged.len());
    for &(l0, l1, r0, r1) in &merged {
        let start = l0.min(r0);
        let end = l1.max(r1).max(start + 1);
        let c_start = start / chunk_size;
        let c_end = end.div_ceil(chunk_size).min(total_chunks.max(1));
        if c_start < c_end {
            touched_intervals.push((c_start, c_end));
        }
    }
    touched_intervals.sort_unstable();
    let mut changed_chunks = 0u64;
    let mut cur_interval: Option<(u64, u64)> = None;
    for (s, e) in touched_intervals {
        match cur_interval {
            Some((cs, ce)) if s <= ce => cur_interval = Some((cs, ce.max(e))),
            Some((cs, ce)) => {
                changed_chunks += ce - cs;
                cur_interval = Some((s, e));
            }
            None => cur_interval = Some((s, e)),
        }
    }
    if let Some((cs, ce)) = cur_interval {
        changed_chunks += ce - cs;
    }
    if !merged.is_empty() && changed_chunks == 0 && total_chunks > 0 {
        changed_chunks = 1;
    }
    let identical_chunks = total_chunks.saturating_sub(changed_chunks);

    let mut changed_ranges = Vec::with_capacity(merged.len());
    for (idx, (l0, l1, r0, r1)) in merged.into_iter().enumerate() {
        let kind = if l1 > l0 && r1 == r0 {
            ChunkDiffKind::OnlyInLeft
        } else if l1 == l0 && r1 > r0 {
            ChunkDiffKind::OnlyInRight
        } else {
            ChunkDiffKind::Modified
        };

        let (left_preview_start, right_preview_start, preview) = if idx < MAX_PREVIEW_HUNKS {
            let (lps, rps, rep) = build_local_line_diff_preview(left, right, l0, l1, r0, r1)?;
            (lps, rps, Some(rep))
        } else {
            (l0, r0, None)
        };

        changed_ranges.push(ChunkDiffRange {
            start_byte: l0.min(r0),
            end_byte: l1.max(r1),
            left_start: l0,
            left_end: l1,
            right_start: r0,
            right_end: r1,
            kind,
            left_preview_start,
            right_preview_start,
            left_start_line: None,
            right_start_line: None,
            preview,
        });
    }

    Ok(LargeFileDiffReport {
        left_bytes,
        right_bytes,
        total_chunks,
        identical_chunks,
        changed_ranges,
        strategy,
        external_disk_changed,
        in_place_external_warning,
        truncated,
    })
}

fn build_local_line_diff_preview(
    left: &ByteView<'_>,
    right: &ByteView<'_>,
    l0: u64,
    l1: u64,
    r0: u64,
    r1: u64,
) -> Result<(u64, u64, TextDiffReport)> {
    let l_win_start = expand_window_start(left, l0, LOCAL_CONTEXT_LINES)?;
    let r_win_start = expand_window_start(right, r0, LOCAL_CONTEXT_LINES)?;

    let mut preview_truncated = false;
    let l_max_end = l_win_start.saturating_add(MAX_HUNK_PREVIEW_BYTES as u64);
    let r_max_end = r_win_start.saturating_add(MAX_HUNK_PREVIEW_BYTES as u64);

    let l_win_end = if l1 > l_max_end {
        preview_truncated = true;
        align_end_safe(left, l_max_end)?
    } else {
        let expanded = expand_window_end(left, l1, LOCAL_CONTEXT_LINES)?;
        if expanded > l_max_end {
            preview_truncated = true;
            align_end_safe(left, l_max_end)?
        } else {
            expanded
        }
    };

    let r_win_end = if r1 > r_max_end {
        preview_truncated = true;
        align_end_safe(right, r_max_end)?
    } else {
        let expanded = expand_window_end(right, r1, LOCAL_CONTEXT_LINES)?;
        if expanded > r_max_end {
            preview_truncated = true;
            align_end_safe(right, r_max_end)?
        } else {
            expanded
        }
    };

    let l_raw = left.read_exact_vec(l_win_start, l_win_end)?;
    let r_raw = right.read_exact_vec(r_win_start, r_win_end)?;

    let l_text = left.encoding().decode_for_display(&l_raw);
    let r_text = right.encoding().decode_for_display(&r_raw);

    let mut report = diff_lines(&l_text, &r_text, true, LOCAL_CONTEXT_LINES);
    if preview_truncated {
        report.truncated = true;
    }

    Ok((l_win_start, r_win_start, report))
}

fn align_down_code_unit(off: u64, enc: TextEncoding, min_off: u64) -> u64 {
    let clamped = off.max(min_off);
    if enc.is_utf16() {
        let rel = clamped - min_off;
        min_off + (rel & !1)
    } else {
        clamped
    }
}

fn align_up_code_unit(off: u64, enc: TextEncoding, min_off: u64, max_off: u64) -> u64 {
    let clamped = off.clamp(min_off, max_off);
    if enc.is_utf16() {
        let rel = clamped - min_off;
        let rounded = if rel & 1 == 1 { rel + 1 } else { rel };
        (min_off + rounded).min(max_off)
    } else {
        clamped
    }
}

fn expand_window_start(view: &ByteView<'_>, start: u64, context_lines: usize) -> Result<u64> {
    let enc = view.encoding();
    let min_off = view.content_start();
    let aligned = align_down_code_unit(start.min(view.len()), enc, min_off);
    if aligned <= min_off {
        return Ok(min_off);
    }

    let scan_from = align_down_code_unit(
        aligned.saturating_sub(LOCAL_CONTEXT_SCAN_BYTES),
        enc,
        min_off,
    );
    let buf = view.read_exact_vec(scan_from, aligned)?;

    if let Some(rel) = find_nth_prev_newline_end(&buf, enc, context_lines + 1) {
        return Ok(scan_from + rel as u64);
    }
    if scan_from == min_off {
        return Ok(min_off);
    }
    // Fewer than `context_lines + 1` newlines in the 4 KiB window:
    // if there is at least one newline, start right after the earliest newline so lines stay aligned.
    if let Some((_, next_rel)) = find_next_newline(&buf, enc) {
        return Ok(scan_from + next_rel as u64);
    }

    // Super-long single line without newlines in 4 KiB: keep a crisp local snippet before `aligned`.
    let fallback = align_down_code_unit(
        aligned.saturating_sub(LONG_LINE_SNIPPET_PADDING),
        enc,
        min_off,
    );
    align_start_utf8_safe(view, fallback)
}

fn expand_window_end(view: &ByteView<'_>, end: u64, context_lines: usize) -> Result<u64> {
    let enc = view.encoding();
    let min_off = view.content_start();
    let total = view.len();
    let aligned = align_up_code_unit(end, enc, min_off, total);
    if aligned >= total {
        return Ok(total);
    }

    let scan_to = align_down_code_unit(
        aligned.saturating_add(LOCAL_CONTEXT_SCAN_BYTES).min(total),
        enc,
        min_off,
    );
    let buf = view.read_exact_vec(aligned, scan_to)?;

    let mut pos = 0usize;
    let mut found = 0usize;
    let target = context_lines + 1;
    while pos < buf.len() && found < target {
        let Some((_, next_rel)) = find_next_newline(&buf[pos..], enc) else {
            break;
        };
        pos += next_rel;
        found += 1;
    }

    if found == target {
        return Ok(aligned + pos as u64);
    }
    if scan_to == total {
        return Ok(total);
    }
    if found > 0 {
        return Ok(aligned + pos as u64);
    }

    // Super-long single line without newlines in 4 KiB: keep a crisp local snippet after `aligned`.
    let fallback = aligned.saturating_add(LONG_LINE_SNIPPET_PADDING).min(total);
    align_end_safe(view, fallback)
}

fn align_start_utf8_safe(view: &ByteView<'_>, off: u64) -> Result<u64> {
    let enc = view.encoding();
    if !matches!(enc, TextEncoding::Utf8 | TextEncoding::Utf8Bom) {
        return Ok(align_down_code_unit(off, enc, view.content_start()));
    }
    let probe = view.read_exact_vec(off, (off + 4).min(view.len()))?;
    let mut skip = 0usize;
    while skip < probe.len() && (probe[skip] & 0xC0) == 0x80 {
        skip += 1;
    }
    Ok(off + skip as u64)
}

fn align_end_safe(view: &ByteView<'_>, off: u64) -> Result<u64> {
    let enc = view.encoding();
    let clamped = align_down_code_unit(off.min(view.len()), enc, view.content_start());
    if !matches!(enc, TextEncoding::Utf8 | TextEncoding::Utf8Bom) || clamped >= view.len() {
        return Ok(clamped);
    }
    // If the byte right at `clamped` is a UTF-8 continuation byte, walk back up to 3 bytes
    // to avoid slicing inside a multi-byte character.
    let probe_start = clamped.saturating_sub(3).max(view.content_start());
    let probe = view.read_exact_vec(probe_start, (clamped + 1).min(view.len()))?;
    if probe.is_empty() {
        return Ok(clamped);
    }
    let last = *probe.last().unwrap();
    if (last & 0xC0) != 0x80 {
        return Ok(clamped);
    }
    let mut back = 1usize;
    while back < probe.len() && (probe[probe.len() - 1 - back] & 0xC0) == 0x80 {
        back += 1;
    }
    Ok(clamped.saturating_sub(back as u64).max(view.content_start()))
}

/// Walk backward in `bytes` and return the offset immediately AFTER the `n`-th newline from the end.
/// Treats `\r\n` as a single newline in both single-byte/MBCS and UTF-16 encodings.
fn find_nth_prev_newline_end(bytes: &[u8], encoding: TextEncoding, n: usize) -> Option<usize> {
    if n == 0 || bytes.is_empty() {
        return None;
    }
    if !encoding.is_utf16() {
        let mut i = bytes.len();
        let mut found = 0usize;
        while i > 0 {
            let b = bytes[i - 1];
            if b == b'\n' {
                found += 1;
                if found == n {
                    return Some(i);
                }
                if i >= 2 && bytes[i - 2] == b'\r' {
                    i -= 2;
                } else {
                    i -= 1;
                }
            } else if b == b'\r' {
                found += 1;
                if found == n {
                    return Some(i);
                }
                i -= 1;
            } else {
                i -= 1;
            }
        }
        return None;
    }

    let le = encoding == TextEncoding::Utf16Le;
    let read_u16 = |off: usize| -> u16 {
        if le {
            u16::from_le_bytes([bytes[off], bytes[off + 1]])
        } else {
            u16::from_be_bytes([bytes[off], bytes[off + 1]])
        }
    };
    let mut i = bytes.len() & !1;
    let mut found = 0usize;
    while i >= 2 {
        let u = read_u16(i - 2);
        if u == 0x000A {
            found += 1;
            if found == n {
                return Some(i);
            }
            if i >= 4 && read_u16(i - 4) == 0x000D {
                i -= 4;
            } else {
                i -= 2;
            }
        } else if u == 0x000D {
            found += 1;
            if found == n {
                return Some(i);
            }
            i -= 2;
        } else {
            i -= 2;
        }
    }
    None
}
