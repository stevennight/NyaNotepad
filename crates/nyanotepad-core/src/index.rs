use crate::encoding::{TextEncoding, find_next_newline};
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
#[derive(Debug, Clone)]
pub struct LineIndex {
    checkpoints: Vec<LineCheckpoint>,
    indexed_bytes: u64,
    total_bytes: u64,
    total_lines_so_far: u64,
    complete: bool,
    encoding: TextEncoding,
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
            encoding: TextEncoding::Utf8,
        }
    }

    /// Scan only the first 512 KiB synchronously so 1GB files open in milliseconds.
    pub fn scan_initial(source: &PagedFileSource) -> Result<Self> {
        Self::scan_initial_with_encoding(source, TextEncoding::Utf8)
    }

    pub fn scan_initial_with_encoding(
        source: &PagedFileSource,
        encoding: TextEncoding,
    ) -> Result<Self> {
        let total_bytes = source.len();
        let mut limit = total_bytes.min(INITIAL_SCAN_LIMIT);
        if encoding.is_utf16() {
            limit &= !1;
        }
        let mut buf = vec![0u8; limit as usize];
        if limit > 0 {
            source.read_exact_at(0, &mut buf)?;
        }

        let bom_len = if !encoding.bom_bytes().is_empty() && buf.starts_with(encoding.bom_bytes()) {
            encoding.bom_bytes().len()
        } else {
            0
        };

        let mut checkpoints = vec![LineCheckpoint {
            line_index: 0,
            byte_offset: bom_len as u64,
        }];
        let mut line_no = 0u64;
        let mut pos = bom_len;

        while pos < buf.len() {
            let Some((_, next_rel)) = find_next_newline(&buf[pos..], encoding) else {
                break;
            };
            let next_pos = pos + next_rel;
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
            encoding,
        })
    }

    /// Full streaming SIMD scan over the entire file without polluting the LRU page cache.
    pub fn build_full(
        source: &Arc<PagedFileSource>,
        cancel: Option<&AtomicBool>,
        progress_bytes: Option<&AtomicU64>,
    ) -> Result<Self> {
        Self::build_full_with_encoding(source, TextEncoding::Utf8, cancel, progress_bytes)
    }

    pub fn build_full_with_encoding(
        source: &Arc<PagedFileSource>,
        encoding: TextEncoding,
        cancel: Option<&AtomicBool>,
        progress_bytes: Option<&AtomicU64>,
    ) -> Result<Self> {
        let total_bytes = source.len();
        let mut bom_probe = [0u8; 4];
        let probe_len = (total_bytes as usize).min(4);
        if probe_len > 0 {
            let _ = source.read_uncached_at(0, &mut bom_probe[..probe_len]);
        }
        let bom_len = if !encoding.bom_bytes().is_empty()
            && bom_probe[..probe_len].starts_with(encoding.bom_bytes())
        {
            encoding.bom_bytes().len() as u64
        } else {
            0
        };

        let mut checkpoints = vec![LineCheckpoint {
            line_index: 0,
            byte_offset: bom_len,
        }];
        let mut buf = vec![0u8; 1024 * 1024]; // 1 MiB streaming buffer (even length for UTF-16)
        let mut file_off = bom_len;
        let mut line_no = 0u64;
        let mut prev_ended_cr = false;

        let step: usize = if encoding.is_utf16() { 2 } else { 1 };
        let le = encoding == TextEncoding::Utf16Le;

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
                    encoding,
                });
            }

            let mut n = source.read_uncached_at(file_off, &mut buf)?;
            if n == 0 {
                break;
            }
            if step == 2 && n % 2 == 1 && file_off + (n as u64) < total_bytes {
                n -= 1;
                if n == 0 {
                    break;
                }
            }
            let chunk = &buf[..n];
            let mut pos = 0usize;

            // Handle CRLF split across 1 MiB chunk boundary
            let starts_with_lf = if step == 1 {
                chunk[0] == b'\n'
            } else if chunk.len() >= 2 {
                let u = if le {
                    u16::from_le_bytes([chunk[0], chunk[1]])
                } else {
                    u16::from_be_bytes([chunk[0], chunk[1]])
                };
                u == 0x000A
            } else {
                false
            };

            if prev_ended_cr && starts_with_lf {
                pos = step;
                if let Some(last) = checkpoints.last_mut()
                    && last.line_index == line_no
                    && last.byte_offset == file_off
                {
                    last.byte_offset = file_off + step as u64;
                }
            }
            prev_ended_cr = false;

            if step == 1 {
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
            } else {
                let even_len = chunk.len() & !1;
                while pos < even_len {
                    let u = if le {
                        u16::from_le_bytes([chunk[pos], chunk[pos + 1]])
                    } else {
                        u16::from_be_bytes([chunk[pos], chunk[pos + 1]])
                    };
                    if u == 0x000D {
                        let next_pos = if pos + 2 < even_len {
                            let nxt = if le {
                                u16::from_le_bytes([chunk[pos + 2], chunk[pos + 3]])
                            } else {
                                u16::from_be_bytes([chunk[pos + 2], chunk[pos + 3]])
                            };
                            if nxt == 0x000A { pos + 4 } else { pos + 2 }
                        } else {
                            prev_ended_cr = true;
                            pos + 2
                        };
                        line_no += 1;
                        if line_no % CHECKPOINT_LINE_STRIDE == 0 {
                            checkpoints.push(LineCheckpoint {
                                line_index: line_no,
                                byte_offset: file_off + next_pos as u64,
                            });
                        }
                        pos = next_pos;
                    } else if u == 0x000A {
                        let next_pos = pos + 2;
                        line_no += 1;
                        if line_no % CHECKPOINT_LINE_STRIDE == 0 {
                            checkpoints.push(LineCheckpoint {
                                line_index: line_no,
                                byte_offset: file_off + next_pos as u64,
                            });
                        }
                        pos = next_pos;
                    } else {
                        pos += 2;
                    }
                }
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
            encoding,
        })
    }

    pub fn is_complete(&self) -> bool {
        self.complete
    }

    pub fn encoding(&self) -> TextEncoding {
        self.encoding
    }

    pub fn total_lines(&self) -> u64 {
        self.total_lines_so_far
    }

    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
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

    /// Nearest checkpoint whose `byte_offset <= target_byte`.
    pub fn checkpoint_for_byte(&self, target_byte: u64) -> LineCheckpoint {
        let idx = self
            .checkpoints
            .partition_point(|cp| cp.byte_offset <= target_byte)
            .saturating_sub(1);
        self.checkpoints[idx]
    }

    /// Exact `(0-based line_index, line_start_byte)` for any `target_byte` within `source`
    /// (requires `target_byte <= self.indexed_bytes`).
    pub fn line_at_byte_in_source(
        &self,
        source: &PagedFileSource,
        target_byte: u64,
    ) -> Result<(u64, u64)> {
        let clamped = target_byte.min(source.len());
        let cp = self.checkpoint_for_byte(clamped);
        if clamped <= cp.byte_offset {
            return Ok((cp.line_index, cp.byte_offset));
        }
        let mut cur_off = cp.byte_offset;
        let mut cur_line = cp.line_index;
        let mut line_start = cp.byte_offset;
        let mut buf = vec![0u8; 128 * 1024];
        let step = if self.encoding.is_utf16() { 2usize } else { 1usize };
        let mut prev_cr = false;

        while cur_off < clamped {
            let mut take = ((clamped - cur_off) as usize).min(buf.len());
            if step == 2 && take % 2 == 1 {
                take -= 1;
                if take == 0 {
                    break;
                }
            }
            source.read_exact_at(cur_off, &mut buf[..take])?;
            let chunk = &buf[..take];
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
                    line_start = cur_off + step as u64;
                }
                prev_cr = false;
            }
            while pos < chunk.len() {
                let Some((content_rel, next_rel)) =
                    find_next_newline(&chunk[pos..], self.encoding)
                else {
                    break;
                };
                let nl_byte_off = pos + content_rel;
                let next_pos = pos + next_rel;
                // Check if `\r` was at the very end of the chunk
                let is_trailing_cr = if step == 1 {
                    chunk[nl_byte_off] == b'\r' && next_pos == chunk.len()
                } else {
                    let u = if self.encoding == TextEncoding::Utf16Le {
                        u16::from_le_bytes([chunk[nl_byte_off], chunk[nl_byte_off + 1]])
                    } else {
                        u16::from_be_bytes([chunk[nl_byte_off], chunk[nl_byte_off + 1]])
                    };
                    u == 0x000D && next_pos == chunk.len()
                };
                cur_line += 1;
                line_start = cur_off + next_pos as u64;
                if is_trailing_cr {
                    prev_cr = true;
                }
                pos = next_pos;
            }
            cur_off += take as u64;
        }
        Ok((cur_line, line_start))
    }

    /// Exact count of line breaks in `[start..end)` of the original `source` in O(log C + 4096 lines).
    pub fn line_breaks_in_source_range(
        &self,
        source: &PagedFileSource,
        start: u64,
        end: u64,
    ) -> Result<u64> {
        if end <= start || !self.complete {
            return Ok(0);
        }
        let (l_start, _) = self.line_at_byte_in_source(source, start)?;
        let (l_end, _) = self.line_at_byte_in_source(source, end)?;
        Ok(l_end.saturating_sub(l_start))
    }

    /// Byte-offset proportional fallback for instant scrollbar jump (e.g. jump to tail of 2GB log)
    /// even before background line indexing completes.
    pub fn approx_byte_offset_for_ratio(&self, ratio: f64) -> u64 {
        let clamped = ratio.clamp(0.0, 1.0);
        let off = ((self.total_bytes as f64) * clamped) as u64;
        if self.encoding.is_utf16() {
            off & !1
        } else {
            off
        }
    }

    /// Estimated total lines across the entire file (exact if `is_complete()`).
    pub fn estimated_total_lines(&self) -> u64 {
        if self.complete || self.indexed_bytes == 0 || self.total_bytes == 0 {
            return self.total_lines_so_far.max(1);
        }
        let ratio = self.total_bytes as f64 / self.indexed_bytes as f64;
        ((self.total_lines_so_far as f64) * ratio).round().max(self.total_lines_so_far as f64) as u64
    }
}
