use crate::error::Result;
use crate::source::PagedFileSource;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub const INITIAL_SCAN_LIMIT: u64 = 512 * 1024; // 512 KiB instant first-frame scan
pub const CHECKPOINT_LINE_STRIDE: u64 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineCheckpoint {
    pub line_index: u64, // 0-based line number
    pub byte_offset: u64,
}

/// Sparse line index for fast O(1) initial open + SIMD background full indexing.
/// Supports byte-offset proportional fallback while indexing is still in progress.
#[derive(Debug)]
pub struct LineIndex {
    checkpoints: Vec<LineCheckpoint>,
    indexed_bytes: u64,
    total_bytes: u64,
    total_lines_so_far: u64,
    complete: bool,
}

impl LineIndex {
    pub fn empty() -> Self {
        Self {
            checkpoints: vec![LineCheckpoint {
                line_index: 0,
                byte_offset: 0,
            }],
            indexed_bytes: 0,
            total_bytes: 0,
            total_lines_so_far: 1,
            complete: true,
        }
    }

    /// Scan only the first 512 KiB synchronously so 1GB files open in milliseconds.
    pub fn scan_initial(source: &PagedFileSource) -> Result<Self> {
        let total_bytes = source.len();
        let limit = total_bytes.min(INITIAL_SCAN_LIMIT);
        let mut buf = vec![0u8; limit as usize];
        if limit > 0 {
            source.read_exact_at(0, &mut buf)?;
        }

        let mut checkpoints = vec![LineCheckpoint {
            line_index: 0,
            byte_offset: 0,
        }];
        let mut line_no = 0u64;
        let mut pos = 0usize;
        while let Some(rel) = memchr::memchr2(b'\n', b'\r', &buf[pos..]) {
            let idx = pos + rel;
            let next_pos = if buf[idx] == b'\r' && idx + 1 < buf.len() && buf[idx + 1] == b'\n' {
                idx + 2
            } else {
                idx + 1
            };
            line_no += 1;
            if line_no % CHECKPOINT_LINE_STRIDE == 0 {
                checkpoints.push(LineCheckpoint {
                    line_index: line_no,
                    byte_offset: next_pos as u64,
                });
            }
            pos = next_pos;
        }

        Ok(Self {
            checkpoints,
            indexed_bytes: limit,
            total_bytes,
            total_lines_so_far: line_no + 1,
            complete: limit >= total_bytes,
        })
    }

    /// Full streaming SIMD scan over the entire file without polluting the LRU page cache.
    pub fn build_full(
        source: &Arc<PagedFileSource>,
        cancel: Option<&AtomicBool>,
        progress_bytes: Option<&AtomicU64>,
    ) -> Result<Self> {
        let total_bytes = source.len();
        let mut checkpoints = vec![LineCheckpoint {
            line_index: 0,
            byte_offset: 0,
        }];
        let mut buf = vec![0u8; 1024 * 1024]; // 1 MiB streaming buffer
        let mut file_off = 0u64;
        let mut line_no = 0u64;
        let mut prev_ended_cr = false;

        while file_off < total_bytes {
            if let Some(c) = cancel
                && c.load(Ordering::Relaxed)
            {
                return Ok(Self {
                    checkpoints,
                    indexed_bytes: file_off,
                    total_bytes,
                    total_lines_so_far: line_no + 1,
                    complete: false,
                });
            }

            let n = source.read_uncached_at(file_off, &mut buf)?;
            if n == 0 {
                break;
            }
            let chunk = &buf[..n];
            let mut pos = 0usize;

            // Handle CRLF split across 1 MiB chunk boundary
            if prev_ended_cr && chunk[0] == b'\n' {
                pos = 1;
                // Update last checkpoint if it landed right after the `\r`
                if let Some(last) = checkpoints.last_mut()
                    && last.line_index == line_no
                    && last.byte_offset == file_off
                {
                    last.byte_offset = file_off + 1;
                }
            }
            prev_ended_cr = false;

            while pos < chunk.len() {
                let Some(rel) = memchr::memchr2(b'\n', b'\r', &chunk[pos..]) else {
                    break;
                };
                let idx = pos + rel;
                let next_pos = if chunk[idx] == b'\r' {
                    if idx + 1 < chunk.len() {
                        if chunk[idx + 1] == b'\n' {
                            idx + 2
                        } else {
                            idx + 1
                        }
                    } else {
                        prev_ended_cr = true;
                        idx + 1
                    }
                } else {
                    idx + 1
                };

                line_no += 1;
                if line_no % CHECKPOINT_LINE_STRIDE == 0 {
                    checkpoints.push(LineCheckpoint {
                        line_index: line_no,
                        byte_offset: file_off + next_pos as u64,
                    });
                }
                pos = next_pos;
            }

            file_off += n as u64;
            if let Some(p) = progress_bytes {
                p.store(file_off, Ordering::Relaxed);
            }
        }

        Ok(Self {
            checkpoints,
            indexed_bytes: file_off,
            total_bytes,
            total_lines_so_far: line_no + 1,
            complete: file_off >= total_bytes,
        })
    }

    pub fn is_complete(&self) -> bool {
        self.complete
    }

    pub fn total_lines(&self) -> u64 {
        self.total_lines_so_far
    }

    pub fn indexed_bytes(&self) -> u64 {
        self.indexed_bytes
    }

    pub fn checkpoint_count(&self) -> usize {
        self.checkpoints.len()
    }

    /// Nearest checkpoint at or before `target_line`.
    pub fn checkpoint_for_line(&self, target_line: u64) -> LineCheckpoint {
        let idx = self
            .checkpoints
            .partition_point(|cp| cp.line_index <= target_line)
            .saturating_sub(1);
        self.checkpoints[idx]
    }

    /// Byte-offset proportional fallback for instant scrollbar jump (e.g. jump to tail of 2GB log)
    /// even before background line indexing completes.
    pub fn approx_byte_offset_for_ratio(&self, ratio: f64) -> u64 {
        let clamped = ratio.clamp(0.0, 1.0);
        ((self.total_bytes as f64) * clamped) as u64
    }
}
