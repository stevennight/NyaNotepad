use crate::buffer::{DocumentBuffer, EditOp};
use crate::encoding::{LineEnding, TextEncoding};
use crate::error::{CoreError, Result};
use crate::source::FileFingerprint;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const WAL_MAGIC: &[u8; 8] = b"NYAWAL01";
pub const WAL_VERSION: u16 = 1;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameType {
    InsertBytes = 1,
    DeleteRange = 2,
    Undo = 3,
    Redo = 4,
    SetEncoding = 5,
    SetLineEnding = 6,
    CleanSaveMarker = 7,
}

impl FrameType {
    fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::InsertBytes),
            2 => Some(Self::DeleteRange),
            3 => Some(Self::Undo),
            4 => Some(Self::Redo),
            5 => Some(Self::SetEncoding),
            6 => Some(Self::SetLineEnding),
            7 => Some(Self::CleanSaveMarker),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct WalHeader {
    pub version: u16,
    pub flags: u16,
    pub doc_id: [u8; 16],
    pub base_fingerprint: Option<FileFingerprint>,
}

#[derive(Debug, Clone)]
pub struct WalReplayReport {
    pub header: WalHeader,
    pub frames_applied: usize,
    pub truncated_tail_ignored: bool,
    pub fingerprint_matched: Option<bool>,
    pub clean_after_replay: bool,
}

/// Append-only crash recovery journal with explicit format magic, version, and per-frame CRC32.
pub struct WalWriter {
    path: PathBuf,
    file: File,
    next_seq: u64,
}

impl WalWriter {
    pub fn create(
        path: impl AsRef<Path>,
        doc_id: [u8; 16],
        base_fingerprint: Option<&FileFingerprint>,
    ) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&path)?;

        let mut header_buf = Vec::new();
        header_buf.extend_from_slice(WAL_MAGIC);
        header_buf.extend_from_slice(&WAL_VERSION.to_le_bytes());
        header_buf.extend_from_slice(&0u16.to_le_bytes()); // flags
        header_buf.extend_from_slice(&doc_id);

        if let Some(fp) = base_fingerprint {
            let meta_bytes = toml::to_string(fp)
                .map_err(|e| std::io::Error::other(e.to_string()))?
                .into_bytes();
            header_buf.extend_from_slice(&(meta_bytes.len() as u32).to_le_bytes());
            header_buf.extend_from_slice(&meta_bytes);
        } else {
            header_buf.extend_from_slice(&0u32.to_le_bytes());
        }

        let header_crc = crc32fast::hash(&header_buf);
        header_buf.extend_from_slice(&header_crc.to_le_bytes());
        file.write_all(&header_buf)?;
        file.flush()?;

        Ok(Self {
            path,
            file,
            next_seq: 1,
        })
    }

    /// Reopen an existing valid WAL file in append mode (used after session restore
    /// so subsequent edits append seamlessly after previously replayed frames).
    pub fn open_append(path: impl AsRef<Path>, next_seq: u64) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let file = OpenOptions::new().append(true).open(&path)?;
        Ok(Self {
            path,
            file,
            next_seq: next_seq.max(1),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn append_edit(&mut self, op: &EditOp) -> Result<()> {
        match op {
            EditOp::Insert { offset, bytes } => {
                let mut payload = Vec::with_capacity(8 + bytes.len());
                payload.extend_from_slice(&offset.to_le_bytes());
                payload.extend_from_slice(bytes);
                self.append_frame(FrameType::InsertBytes, &payload)
            }
            EditOp::Delete {
                offset,
                deleted_bytes,
            } => {
                let mut payload = Vec::with_capacity(16 + deleted_bytes.len());
                payload.extend_from_slice(&offset.to_le_bytes());
                payload.extend_from_slice(&(deleted_bytes.len() as u64).to_le_bytes());
                payload.extend_from_slice(deleted_bytes);
                self.append_frame(FrameType::DeleteRange, &payload)
            }
        }
    }

    pub fn append_ops(&mut self, ops: &[EditOp]) -> Result<()> {
        for op in ops {
            self.append_edit(op)?;
        }
        Ok(())
    }

    pub fn append_undo(&mut self) -> Result<()> {
        self.append_frame(FrameType::Undo, &[])
    }

    pub fn append_redo(&mut self) -> Result<()> {
        self.append_frame(FrameType::Redo, &[])
    }

    pub fn append_clean_save_marker(&mut self) -> Result<()> {
        self.append_frame(FrameType::CleanSaveMarker, &[])
    }

    fn append_frame(&mut self, frame_type: FrameType, payload: &[u8]) -> Result<()> {
        let seq = self.next_seq;
        self.next_seq += 1;
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);

        let body_len = 1 + 8 + 8 + payload.len();
        let mut frame = Vec::with_capacity(4 + body_len + 4);
        frame.extend_from_slice(&(body_len as u32).to_le_bytes());
        frame.push(frame_type as u8);
        frame.extend_from_slice(&seq.to_le_bytes());
        frame.extend_from_slice(&ts.to_le_bytes());
        frame.extend_from_slice(payload);

        let crc = crc32fast::hash(&frame);
        frame.extend_from_slice(&crc.to_le_bytes());
        self.file.write_all(&frame)?;
        self.file.flush()?;
        Ok(())
    }

    pub fn sync(&self) -> Result<()> {
        self.file.sync_data()?;
        Ok(())
    }
}

/// Replay a WAL file onto a `DocumentBuffer`.
/// Gracefully tolerates an incomplete/truncated tail frame (power-loss scenario).
pub fn replay_wal(
    path: impl AsRef<Path>,
    buffer: &mut DocumentBuffer,
    current_fingerprint: Option<&FileFingerprint>,
) -> Result<WalReplayReport> {
    let path = path.as_ref();
    let mut raw = Vec::new();
    File::open(path)?.read_to_end(&mut raw)?;

    // Parse header
    if raw.len() < 8 + 2 + 2 + 16 + 4 + 4 {
        return Err(CoreError::CorruptWal {
            path: path.to_path_buf(),
            reason: "header truncated".into(),
        });
    }
    if &raw[0..8] != WAL_MAGIC {
        return Err(CoreError::CorruptWal {
            path: path.to_path_buf(),
            reason: "invalid WAL magic".into(),
        });
    }
    let version = u16::from_le_bytes([raw[8], raw[9]]);
    if version != WAL_VERSION {
        return Err(CoreError::CorruptWal {
            path: path.to_path_buf(),
            reason: format!("unsupported WAL version {version}"),
        });
    }
    let flags = u16::from_le_bytes([raw[10], raw[11]]);
    let mut doc_id = [0u8; 16];
    doc_id.copy_from_slice(&raw[12..28]);
    let fp_len = u32::from_le_bytes([raw[28], raw[29], raw[30], raw[31]]) as usize;
    let header_end = 32 + fp_len;
    if raw.len() < header_end + 4 {
        return Err(CoreError::CorruptWal {
            path: path.to_path_buf(),
            reason: "header metadata truncated".into(),
        });
    }
    let expected_crc = u32::from_le_bytes([
        raw[header_end],
        raw[header_end + 1],
        raw[header_end + 2],
        raw[header_end + 3],
    ]);
    let actual_crc = crc32fast::hash(&raw[..header_end]);
    if expected_crc != actual_crc {
        return Err(CoreError::CorruptWal {
            path: path.to_path_buf(),
            reason: "header CRC32 mismatch".into(),
        });
    }

    let base_fingerprint = if fp_len > 0 {
        let s = std::str::from_utf8(&raw[32..header_end]).map_err(|_| CoreError::CorruptWal {
            path: path.to_path_buf(),
            reason: "non-UTF8 fingerprint metadata".into(),
        })?;
        let fp: FileFingerprint = toml::from_str(s).map_err(|e| CoreError::CorruptWal {
            path: path.to_path_buf(),
            reason: format!("invalid fingerprint TOML: {e}"),
        })?;
        Some(fp)
    } else {
        None
    };

    let fingerprint_matched = match (&base_fingerprint, current_fingerprint) {
        (Some(a), Some(b)) => Some(a == b),
        _ => None,
    };

    let header = WalHeader {
        version,
        flags,
        doc_id,
        base_fingerprint,
    };

    let mut pos = header_end + 4;
    let mut frames_applied = 0usize;
    let mut truncated_tail_ignored = false;
    let mut clean_after_replay = true;

    while pos < raw.len() {
        if pos + 4 > raw.len() {
            truncated_tail_ignored = true;
            break;
        }
        let body_len = u32::from_le_bytes([raw[pos], raw[pos + 1], raw[pos + 2], raw[pos + 3]])
            as usize;
        let frame_total = 4 + body_len + 4;
        if body_len < 17 || pos + frame_total > raw.len() {
            truncated_tail_ignored = true;
            break;
        }
        let frame_slice = &raw[pos..pos + 4 + body_len];
        let stored_crc = u32::from_le_bytes([
            raw[pos + 4 + body_len],
            raw[pos + 4 + body_len + 1],
            raw[pos + 4 + body_len + 2],
            raw[pos + 4 + body_len + 3],
        ]);
        if crc32fast::hash(frame_slice) != stored_crc {
            truncated_tail_ignored = true;
            break;
        }

        let Some(ft) = FrameType::from_u8(raw[pos + 4]) else {
            truncated_tail_ignored = true;
            break;
        };
        let payload = &raw[pos + 4 + 17..pos + 4 + body_len];

        match ft {
            FrameType::InsertBytes => {
                if payload.len() < 8 {
                    truncated_tail_ignored = true;
                    break;
                }
                let offset = u64::from_le_bytes(payload[0..8].try_into().unwrap());
                buffer.insert_bytes(offset, &payload[8..])?;
                clean_after_replay = false;
            }
            FrameType::DeleteRange => {
                if payload.len() < 16 {
                    truncated_tail_ignored = true;
                    break;
                }
                let offset = u64::from_le_bytes(payload[0..8].try_into().unwrap());
                let len = u64::from_le_bytes(payload[8..16].try_into().unwrap());
                buffer.delete_range(offset, len)?;
                clean_after_replay = false;
            }
            FrameType::Undo => {
                buffer.undo()?;
                clean_after_replay = !buffer.is_dirty();
            }
            FrameType::Redo => {
                buffer.redo()?;
                clean_after_replay = !buffer.is_dirty();
            }
            FrameType::CleanSaveMarker => {
                clean_after_replay = true;
            }
            FrameType::SetEncoding | FrameType::SetLineEnding => {
                let _ = (TextEncoding::Utf8, LineEnding::Lf);
            }
        }

        frames_applied += 1;
        pos += frame_total;
    }

    if clean_after_replay {
        buffer.set_dirty(false);
    }

    Ok(WalReplayReport {
        header,
        frames_applied,
        truncated_tail_ignored,
        fingerprint_matched,
        clean_after_replay,
    })
}
