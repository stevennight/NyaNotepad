use crate::error::{CoreError, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

pub const DEFAULT_PAGE_SIZE: usize = 128 * 1024; // 128 KiB
pub const DEFAULT_MAX_CACHED_PAGES: usize = 256; // 32 MiB bounded cache

/// Lightweight fingerprint used for fast external-change detection and WAL validation
/// without hashing the full multi-GB file on hot paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFingerprint {
    pub path: PathBuf,
    pub size: u64,
    pub mtime_ns: i128,
    pub sample_hash: [u8; 32],
}

struct LruPageCache {
    max_pages: usize,
    pages: HashMap<u64, Arc<[u8]>>,
    order: VecDeque<u64>,
}

impl LruPageCache {
    fn new(max_pages: usize) -> Self {
        Self {
            max_pages: max_pages.max(1),
            pages: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(&mut self, page_idx: u64) -> Option<Arc<[u8]>> {
        let val = self.pages.get(&page_idx)?.clone();
        if let Some(pos) = self.order.iter().position(|&k| k == page_idx) {
            self.order.remove(pos);
            self.order.push_back(page_idx);
        }
        Some(val)
    }

    fn insert(&mut self, page_idx: u64, data: Arc<[u8]>) {
        if self.pages.contains_key(&page_idx) {
            if let Some(pos) = self.order.iter().position(|&k| k == page_idx) {
                self.order.remove(pos);
            }
        } else if self.pages.len() >= self.max_pages
            && let Some(evicted) = self.order.pop_front()
        {
            self.pages.remove(&evicted);
        }
        self.pages.insert(page_idx, data);
        self.order.push_back(page_idx);
    }

    fn clear(&mut self) {
        self.pages.clear();
        self.order.clear();
    }

    fn cached_bytes(&self) -> usize {
        self.pages.values().map(|p| p.len()).sum()
    }
}

/// Safe, SIGBUS-immune paged file reader with bounded LRU cache.
/// Opens with full share flags on Windows and supports explicit handle release
/// during atomic save replacement.
pub struct PagedFileSource {
    path: PathBuf,
    file: Mutex<Option<File>>,
    len: u64,
    page_size: usize,
    cache: Mutex<LruPageCache>,
    fingerprint: FileFingerprint,
}

impl PagedFileSource {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_config(path, DEFAULT_PAGE_SIZE, DEFAULT_MAX_CACHED_PAGES)
    }

    pub fn open_with_config(
        path: impl AsRef<Path>,
        page_size: usize,
        max_cached_pages: usize,
    ) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let file = open_shared_readonly(&path)?;
        let meta = file.metadata()?;
        let len = meta.len();
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as i128)
            .unwrap_or(0);
        let sample_hash = compute_sample_hash(&file, len)?;
        let fingerprint = FileFingerprint {
            path: path.clone(),
            size: len,
            mtime_ns,
            sample_hash,
        };

        Ok(Self {
            path,
            file: Mutex::new(Some(file)),
            len,
            page_size: page_size.max(4096),
            cache: Mutex::new(LruPageCache::new(max_cached_pages)),
            fingerprint,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn page_size(&self) -> usize {
        self.page_size
    }

    pub fn fingerprint(&self) -> &FileFingerprint {
        &self.fingerprint
    }

    pub fn cached_bytes(&self) -> usize {
        self.cache.lock().unwrap().cached_bytes()
    }

    /// Release the OS file handle (critical on Windows before atomic file replace).
    pub fn release_handle(&self) {
        let mut guard = self.file.lock().unwrap();
        *guard = None;
        self.cache.lock().unwrap().clear();
    }

    /// Read a byte range via the bounded LRU page cache.
    pub fn read_exact_at(&self, offset: u64, dst: &mut [u8]) -> Result<()> {
        if dst.is_empty() {
            return Ok(());
        }
        let end = offset.checked_add(dst.len() as u64).ok_or(CoreError::OutOfBounds {
            offset,
            len: self.len,
        })?;
        if end > self.len {
            return Err(CoreError::OutOfBounds {
                offset: end,
                len: self.len,
            });
        }

        let mut written = 0usize;
        let mut cur = offset;
        let ps = self.page_size as u64;

        while written < dst.len() {
            let page_idx = cur / ps;
            let page_off = (cur % ps) as usize;
            let page = self.get_or_load_page(page_idx)?;
            if page_off >= page.len() {
                return Err(CoreError::TruncatedOrModified { offset: cur });
            }
            let avail = page.len() - page_off;
            let take = avail.min(dst.len() - written);
            dst[written..written + take].copy_from_slice(&page[page_off..page_off + take]);
            written += take;
            cur += take as u64;
        }
        Ok(())
    }

    /// Read directly from disk without polluting the LRU cache (used by background line indexing
    /// and streaming search/save).
    pub fn read_uncached_at(&self, offset: u64, dst: &mut [u8]) -> Result<usize> {
        if offset >= self.len || dst.is_empty() {
            return Ok(0);
        }
        let max_read = ((self.len - offset) as usize).min(dst.len());
        let mut guard = self.file.lock().unwrap();
        if guard.is_none() {
            *guard = Some(open_shared_readonly(&self.path)?);
        }
        let file = guard.as_ref().unwrap();
        read_at_full(file, offset, &mut dst[..max_read])
    }

    /// Returns true if both `PagedFileSource` instances refer to the same underlying OS file
    /// (same `(dev, ino)` on Unix, or same path when handles are unavailable / on Windows).
    /// Useful for distinguishing external in-place overwrites from atomic rename replacements.
    pub fn shares_underlying_file(&self, other: &PagedFileSource) -> bool {
        if std::ptr::eq(self, other) {
            return true;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta_a = {
                let guard = self.file.lock().unwrap();
                guard.as_ref().and_then(|f| f.metadata().ok())
            };
            let meta_b = {
                let guard = other.file.lock().unwrap();
                guard.as_ref().and_then(|f| f.metadata().ok())
            };
            if let (Some(a), Some(b)) = (meta_a, meta_b) {
                return a.dev() == b.dev() && a.ino() == b.ino();
            }
        }
        self.path == other.path
    }

    fn get_or_load_page(&self, page_idx: u64) -> Result<Arc<[u8]>> {
        if let Some(hit) = self.cache.lock().unwrap().get(page_idx) {
            return Ok(hit);
        }

        let page_start = page_idx * self.page_size as u64;
        if page_start >= self.len {
            return Err(CoreError::OutOfBounds {
                offset: page_start,
                len: self.len,
            });
        }
        let expected_len = ((self.len - page_start) as usize).min(self.page_size);
        let mut buf = vec![0u8; expected_len];

        let bytes_read = {
            let mut guard = self.file.lock().unwrap();
            if guard.is_none() {
                *guard = Some(open_shared_readonly(&self.path)?);
            }
            let file = guard.as_ref().unwrap();
            read_at_full(file, page_start, &mut buf)?
        };

        if bytes_read < expected_len {
            return Err(CoreError::TruncatedOrModified {
                offset: page_start + bytes_read as u64,
            });
        }

        let arc: Arc<[u8]> = Arc::from(buf.into_boxed_slice());
        self.cache.lock().unwrap().insert(page_idx, arc.clone());
        Ok(arc)
    }

    /// Check whether the file on disk has changed compared to our open-time fingerprint.
    pub fn has_changed_on_disk(&self) -> Result<bool> {
        let fresh = compute_fingerprint_for_path(&self.path)?;
        Ok(fresh != self.fingerprint)
    }
}

pub fn compute_fingerprint_for_path(path: &Path) -> Result<FileFingerprint> {
    let file = open_shared_readonly(path)?;
    let meta = file.metadata()?;
    let len = meta.len();
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i128)
        .unwrap_or(0);
    let sample_hash = compute_sample_hash(&file, len)?;
    Ok(FileFingerprint {
        path: path.to_path_buf(),
        size: len,
        mtime_ns,
        sample_hash,
    })
}

fn compute_sample_hash(file: &File, len: u64) -> Result<[u8; 32]> {
    const SAMPLE: usize = 4096;
    let mut hasher = blake3::Hasher::new();
    hasher.update(&len.to_le_bytes());

    let mut buf = vec![0u8; SAMPLE];
    let offsets = if len <= (SAMPLE as u64) * 3 {
        vec![0u64]
    } else {
        vec![0u64, len / 2, len - SAMPLE as u64]
    };

    for off in offsets {
        let to_read = if len <= (SAMPLE as u64) * 3 {
            len as usize
        } else {
            SAMPLE
        };
        if to_read > buf.len() {
            buf.resize(to_read, 0);
        }
        let n = read_at_full(file, off, &mut buf[..to_read])?;
        hasher.update(&buf[..n]);
    }
    Ok(*hasher.finalize().as_bytes())
}

fn open_shared_readonly(path: &Path) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ (1) | FILE_SHARE_WRITE (2) | FILE_SHARE_DELETE (4)
        opts.share_mode(0x0000_0001 | 0x0000_0002 | 0x0000_0004);
    }
    Ok(opts.open(path)?)
}

fn read_at_platform(file: &File, offset: u64, buf: &mut [u8]) -> Result<usize> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        Ok(file.read_at(buf, offset)?)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        Ok(file.seek_read(buf, offset)?)
    }
}

fn read_at_full(file: &File, mut offset: u64, mut buf: &mut [u8]) -> Result<usize> {
    let mut total = 0;
    while !buf.is_empty() {
        let n = read_at_platform(file, offset, buf)?;
        if n == 0 {
            break;
        }
        total += n;
        offset += n as u64;
        buf = &mut buf[n..];
    }
    Ok(total)
}
