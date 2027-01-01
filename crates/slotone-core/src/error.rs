#![forbid(unsafe_code)]

use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SlotOneError {
    #[error("I/O error at '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Close the game first — save file or folder '{path}' is currently in use ({source})")]
    SaveInUse {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Unsafe path rejected: '{0}'")]
    UnsafePath(String),

    #[error("Missing or invalid path variable expansion: '{0}'")]
    InvalidPathTemplate(String),

    #[error("Vault corruption detected: {0}")]
    CorruptVault(String),

    #[error("Game not found: '{0}'")]
    GameNotFound(String),

    #[error("Snapshot not found: '{0}'")]
    SnapshotNotFound(String),

    #[error("Sync conflict for game '{game_id}': {detail}")]
    SyncConflict { game_id: String, detail: String },

    #[error("Manifest parse error: {0}")]
    ManifestParse(String),

    #[error("Operation cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, SlotOneError>;

pub fn io_err(path: impl Into<PathBuf>, source: std::io::Error) -> SlotOneError {
    SlotOneError::Io {
        path: path.into(),
        source,
    }
}

/// Maps file-in-use / sharing-violation I/O errors during save restore to `SaveInUse`.
pub fn restore_io_err(path: impl Into<PathBuf>, source: std::io::Error) -> SlotOneError {
    let locked = source.kind() == std::io::ErrorKind::PermissionDenied || {
        #[cfg(windows)]
        {
            matches!(source.raw_os_error(), Some(5 | 32 | 33))
        }
        #[cfg(not(windows))]
        {
            matches!(source.raw_os_error(), Some(16 | 26))
        }
    };
    if locked {
        SlotOneError::SaveInUse {
            path: path.into(),
            source,
        }
    } else {
        io_err(path, source)
    }
}
