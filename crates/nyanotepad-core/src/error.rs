use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("backing file was truncated or modified externally at offset {offset}")]
    TruncatedOrModified { offset: u64 },

    #[error("byte offset {offset} is out of bounds (len = {len})")]
    OutOfBounds { offset: u64, len: u64 },

    #[error("byte offset {offset} is not aligned to encoding unit boundary")]
    UnalignedOffset { offset: u64 },

    #[error("characters cannot be represented in encoding {encoding}: {sample}")]
    UnmappableCharacters { encoding: String, sample: String },

    #[error("corrupt WAL file {path}: {reason}")]
    CorruptWal { path: PathBuf, reason: String },

    #[error("document has no associated file path")]
    NoFilePath,
}

pub type Result<T> = std::result::Result<T, CoreError>;
