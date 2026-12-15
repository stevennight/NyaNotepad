use crate::buffer::{BufferSnapshot, DocumentBuffer};
use crate::error::Result;
use crate::source::PagedFileSource;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

const SAVE_CHUNK_SIZE: usize = 1024 * 1024; // 1 MiB streaming write buffer

/// Background-safe phase 1 of atomic save: stream a `BufferSnapshot` to a sibling temp file
/// and `sync_all()` it to disk without holding `&mut DocumentBuffer`.
pub fn write_snapshot_to_temp(snapshot: &BufferSnapshot, target: &Path) -> Result<(PathBuf, u64)> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;

    let temp_path = sibling_temp_path(target);
    let mut written_bytes = 0u64;

    let write_res: Result<()> = (|| {
        let mut tmp = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp_path)?;
        snapshot.for_each_chunk(SAVE_CHUNK_SIZE, |chunk| {
            tmp.write_all(chunk)?;
            written_bytes += chunk.len() as u64;
            Ok(())
        })?;
        tmp.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&temp_path);
        return Err(err);
    }

    Ok((temp_path, written_bytes))
}

/// Fast phase 2 of atomic save (<1 ms on UI thread): release original handle, atomically
/// replace `target` with `temp_path`, and rebind the `DocumentBuffer` preserving Undo/Redo.
pub fn commit_temp_save(
    buffer: &mut DocumentBuffer,
    temp_path: &Path,
    target: &Path,
) -> Result<()> {
    if let Some(orig) = buffer.original_source() {
        orig.release_handle();
    }

    if let Err(err) = atomic_replace(temp_path, target) {
        let _ = std::fs::remove_file(temp_path);
        return Err(err);
    }

    let new_source = Arc::new(PagedFileSource::open(target)?);
    buffer.rebind_after_save(new_source)?;
    Ok(())
}

/// Crash-safe atomic save that streams the Piece Table to a sibling temp file,
/// calls `sync_all()`, releases the original file handle (preventing Windows
/// `ERROR_SHARING_VIOLATION`), atomically replaces the target file, and rebinds
/// the `DocumentBuffer` without losing the Undo stack.
pub fn save_buffer_atomically(buffer: &mut DocumentBuffer, target: &Path) -> Result<u64> {
    let snap = buffer.snapshot(
        crate::encoding::TextEncoding::Utf8,
        crate::encoding::LineEnding::Lf,
    );
    let (temp_path, written_bytes) = write_snapshot_to_temp(&snap, target)?;
    commit_temp_save(buffer, &temp_path, target)?;
    Ok(written_bytes)
}

fn sibling_temp_path(target: &Path) -> PathBuf {
    let file_name = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    target.with_file_name(format!(".{file_name}.nyatmp.{pid}.{nanos}"))
}

fn atomic_replace(temp_path: &Path, target: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        std::fs::rename(temp_path, target)?;
        Ok(())
    }
    #[cfg(windows)]
    {
        if target.exists() {
            std::fs::remove_file(target)?;
        }
        std::fs::rename(temp_path, target)?;
        Ok(())
    }
}
