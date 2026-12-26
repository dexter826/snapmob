use std::{collections::TryReserveError, io, path::PathBuf};

use snapmob_core::{CoreError, ports::SecretStoreError};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("the protected master key is missing or unreadable")]
    MasterKeyUnreadable,
    #[error("the encrypted record could not be authenticated")]
    CiphertextTampered,
    #[error("the image exceeds the storage limit")]
    ImageExceedsLimit,
    #[error("the stored file exceeds the size limit")]
    FileTooLarge,
    #[error("the image is not in the expected RGBA format")]
    InvalidImage,
    #[error("could not protect or unprotect the master key")]
    SecretStore(#[source] SecretStoreError),
    #[error("the OS random number generator failed: {0}")]
    Entropy(#[source] getrandom::Error),
    #[error("could not derive a storage key")]
    KeyDerivation,
    #[error("could not encrypt a storage record")]
    Encryption,
    #[error("unsupported history schema version {0}")]
    UnsupportedSchema(i64),
    #[error("could not enable the required SQLite WAL mode")]
    WalUnavailable,
    #[error("inconsistent history row metadata")]
    InvalidRow,
    #[error("the history record exceeds the storage size limit")]
    RecordTooLarge,
    #[error("the history connection has an unresolved transaction; reopen storage")]
    UncommittedTransaction,
    #[error("invalid history recovery marker at {}", .0.display())]
    InvalidRecoveryMarker(PathBuf),
    #[error("invalid history recovery layout: {0}")]
    InvalidRecoveryLayout(&'static str),
    #[error(
        "history recovery could not finish: {source} (backup: {}, staging: {})",
        backup_dir.display(),
        staged_dir.display()
    )]
    RecoveryPending {
        backup_dir: PathBuf,
        staged_dir: PathBuf,
        #[source]
        source: Box<StorageError>,
    },
    #[error(
        "the recovered history cannot be opened: {source} (original backup location: {})",
        backup_dir.display()
    )]
    RecoveredStoreUnavailable {
        backup_dir: PathBuf,
        #[source]
        source: Box<StorageError>,
    },
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Sqlite(rusqlite::Error),
    #[error(transparent)]
    InvalidData(#[from] CoreError),
    #[error("could not encode or decode a history record")]
    Serialization(#[from] serde_json::Error),
    #[error("could not encode a PNG")]
    PngEncode(#[from] png::EncodingError),
    #[error("could not decode a PNG")]
    PngDecode(#[from] png::DecodingError),
    #[error("could not allocate a storage buffer")]
    Allocation(#[from] TryReserveError),
}

impl StorageError {
    /// Returns `true` when the failure is likely transient (I/O, unresolved transaction, or
    /// SQLite busy/locked contention) and retrying storage reopen/rebuild can recover cleanly.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Io(_) | Self::UncommittedTransaction => true,
            Self::Sqlite(err) => matches!(
                err.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
            ),
            _ => false,
        }
    }
}

impl From<rusqlite::Error> for StorageError {
    fn from(error: rusqlite::Error) -> Self {
        if error.sqlite_error_code() == Some(rusqlite::ErrorCode::TooBig) {
            Self::RecordTooLarge
        } else {
            Self::Sqlite(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::StorageError;

    #[test]
    fn is_transient_classifies_retryable_vs_permanent_errors() {
        assert!(StorageError::Io(io::Error::other("busy")).is_transient());
        assert!(StorageError::UncommittedTransaction.is_transient());
        assert!(
            StorageError::Sqlite(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                None,
            ))
            .is_transient()
        );
        assert!(
            StorageError::Sqlite(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_LOCKED),
                None,
            ))
            .is_transient()
        );
        assert!(!StorageError::InvalidRow.is_transient());
        assert!(!StorageError::CiphertextTampered.is_transient());
        assert!(!StorageError::UnsupportedSchema(99).is_transient());
    }
}
