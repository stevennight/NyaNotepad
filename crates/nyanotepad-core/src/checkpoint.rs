use crate::error::Result;
use crate::paths::DataPaths;
use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const CHECKPOINT_FORMAT_VERSION: u32 = 1;
pub const DEFAULT_MAX_AUTO_CHECKPOINTS: usize = 50;
pub const DEFAULT_RETENTION_DAYS: u64 = 30;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointEntry {
    pub id: String,
    pub timestamp_ms: i64,
    pub label: String,
    pub is_manual: bool,
    pub content_hash: String,
    pub byte_len: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CheckpointIndex {
    format_version: u32,
    entries: Vec<CheckpointEntry>,
}

impl Default for CheckpointIndex {
    fn default() -> Self {
        Self {
            format_version: CHECKPOINT_FORMAT_VERSION,
            entries: Vec::new(),
        }
    }
}

/// Compute a stable directory key for a document (by canonical path or untitled tab ID).
pub fn document_key(path: Option<&Path>, fallback_id: &str) -> String {
    let raw = match path {
        Some(p) => p.to_string_lossy().into_owned(),
        None => format!("untitled:{fallback_id}"),
    };
    let hash = blake3::hash(raw.as_bytes());
    hash.to_hex()[..16].to_string()
}

/// Create a content-addressed checkpoint for a document and run retention pruning on auto-checkpoints.
/// Manual checkpoints are protected from automatic count/age pruning.
pub fn create_checkpoint(
    paths: &DataPaths,
    doc_key: &str,
    label: impl Into<String>,
    is_manual: bool,
    bytes: &[u8],
) -> Result<CheckpointEntry> {
    let dir = doc_checkpoint_dir(paths, doc_key);
    let blobs_dir = dir.join("blobs");
    std::fs::create_dir_all(&blobs_dir)?;

    let hash_hex = blake3::hash(bytes).to_hex().to_string();
    let blob_path = blobs_dir.join(&hash_hex);
    if !blob_path.exists() {
        atomic_write(&blob_path, bytes)?;
    }

    let now_ms = now_epoch_ms();
    let entry = CheckpointEntry {
        id: format!("cp_{now_ms}"),
        timestamp_ms: now_ms,
        label: label.into(),
        is_manual,
        content_hash: hash_hex,
        byte_len: bytes.len(),
    };

    let mut index = load_index(&dir);
    index.entries.insert(0, entry.clone());
    prune_index(&mut index, DEFAULT_MAX_AUTO_CHECKPOINTS, DEFAULT_RETENTION_DAYS, now_ms);
    save_index(&dir, &index)?;
    gc_unreferenced_blobs(&dir, &index);

    Ok(entry)
}

pub fn list_checkpoints(paths: &DataPaths, doc_key: &str) -> Vec<CheckpointEntry> {
    let dir = doc_checkpoint_dir(paths, doc_key);
    load_index(&dir).entries
}

pub fn load_checkpoint_bytes(
    paths: &DataPaths,
    doc_key: &str,
    entry: &CheckpointEntry,
) -> Result<Vec<u8>> {
    let blob_path = doc_checkpoint_dir(paths, doc_key)
        .join("blobs")
        .join(&entry.content_hash);
    Ok(std::fs::read(blob_path)?)
}

pub fn prune_checkpoints_with_limits(
    paths: &DataPaths,
    doc_key: &str,
    max_auto: usize,
    retention_days: u64,
) -> Result<usize> {
    let dir = doc_checkpoint_dir(paths, doc_key);
    let mut index = load_index(&dir);
    let before = index.entries.len();
    prune_index(&mut index, max_auto, retention_days, now_epoch_ms());
    let removed = before.saturating_sub(index.entries.len());
    save_index(&dir, &index)?;
    gc_unreferenced_blobs(&dir, &index);
    Ok(removed)
}

fn prune_index(index: &mut CheckpointIndex, max_auto: usize, retention_days: u64, now_ms: i64) {
    let cutoff_ms = now_ms.saturating_sub((retention_days as i64) * 86_400_000);
    let mut auto_seen = 0usize;
    index.entries.retain(|e| {
        if e.is_manual {
            return true;
        }
        if e.timestamp_ms < cutoff_ms {
            return false;
        }
        auto_seen += 1;
        auto_seen <= max_auto
    });
}

fn gc_unreferenced_blobs(dir: &Path, index: &CheckpointIndex) {
    let blobs_dir = dir.join("blobs");
    let Ok(entries) = std::fs::read_dir(&blobs_dir) else {
        return;
    };
    let live: std::collections::HashSet<&str> =
        index.entries.iter().map(|e| e.content_hash.as_str()).collect();
    for ent in entries.flatten() {
        let name = ent.file_name();
        if let Some(s) = name.to_str()
            && !live.contains(s)
        {
            let _ = std::fs::remove_file(ent.path());
        }
    }
}

fn doc_checkpoint_dir(paths: &DataPaths, doc_key: &str) -> PathBuf {
    paths.checkpoints_dir().join(doc_key)
}

fn load_index(dir: &Path) -> CheckpointIndex {
    let path = dir.join("index.toml");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return CheckpointIndex::default();
    };
    toml::from_str(&raw).unwrap_or_default()
}

fn save_index(dir: &Path, index: &CheckpointIndex) -> Result<()> {
    let content =
        toml::to_string_pretty(index).map_err(|e| std::io::Error::other(e.to_string()))?;
    atomic_write(&dir.join("index.toml"), content.as_bytes())
}

fn atomic_write(target: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = target.with_extension("nyatmp");
    {
        let mut f = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    #[cfg(windows)]
    {
        if target.exists() {
            let _ = std::fs::remove_file(target);
        }
    }
    std::fs::rename(&tmp, target)?;
    Ok(())
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
