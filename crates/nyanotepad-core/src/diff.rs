use crate::error::Result;
use crate::source::PagedFileSource;

pub const LARGE_DIFF_CHUNK_SIZE: usize = 64 * 1024; // 64 KiB chunk hashing for GB-scale files
pub const MAX_INLINE_DIFF_LINES: usize = 4000;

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

#[derive(Debug, Clone)]
pub struct TextDiffReport {
    pub lines: Vec<DiffLine>,
    pub added_count: usize,
    pub removed_count: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkDiffRange {
    pub start_byte: u64,
    pub end_byte: u64,
    pub kind: ChunkDiffKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkDiffKind {
    Modified,
    OnlyInLeft,
    OnlyInRight,
}

#[derive(Debug, Clone)]
pub struct LargeFileDiffReport {
    pub left_bytes: u64,
    pub right_bytes: u64,
    pub total_chunks: u64,
    pub identical_chunks: u64,
    pub changed_ranges: Vec<ChunkDiffRange>,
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

/// Bounded-memory chunked BLAKE3 diff for multi-hundred-MB to multi-GB files.
/// Never loads either file fully into RAM; skips identical 64 KiB chunks at disk speed.
pub fn diff_large_files_chunked(
    left: &PagedFileSource,
    right: &PagedFileSource,
) -> Result<LargeFileDiffReport> {
    let left_bytes = left.len();
    let right_bytes = right.len();
    let max_bytes = left_bytes.max(right_bytes);
    let chunk_size = LARGE_DIFF_CHUNK_SIZE as u64;
    let total_chunks = max_bytes.div_ceil(chunk_size);

    let mut lbuf = vec![0u8; LARGE_DIFF_CHUNK_SIZE];
    let mut rbuf = vec![0u8; LARGE_DIFF_CHUNK_SIZE];
    let mut identical_chunks = 0u64;
    let mut changed_ranges: Vec<ChunkDiffRange> = Vec::new();

    for c in 0..total_chunks {
        let start = c * chunk_size;
        let ln = if start < left_bytes {
            left.read_uncached_at(start, &mut lbuf)?
        } else {
            0
        };
        let rn = if start < right_bytes {
            right.read_uncached_at(start, &mut rbuf)?
        } else {
            0
        };

        let kind = if ln == rn && blake3::hash(&lbuf[..ln]) == blake3::hash(&rbuf[..rn]) {
            identical_chunks += 1;
            continue;
        } else if ln > 0 && rn == 0 {
            ChunkDiffKind::OnlyInLeft
        } else if ln == 0 && rn > 0 {
            ChunkDiffKind::OnlyInRight
        } else {
            ChunkDiffKind::Modified
        };

        let end = start + (ln.max(rn) as u64);
        if let Some(last) = changed_ranges.last_mut()
            && last.kind == kind
            && last.end_byte == start
        {
            last.end_byte = end;
        } else {
            changed_ranges.push(ChunkDiffRange {
                start_byte: start,
                end_byte: end,
                kind,
            });
        }
    }

    Ok(LargeFileDiffReport {
        left_bytes,
        right_bytes,
        total_chunks,
        identical_chunks,
        changed_ranges,
    })
}
