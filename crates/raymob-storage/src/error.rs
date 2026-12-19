use std::{collections::TryReserveError, io, path::PathBuf};

use raymob_core::{CoreError, ports::SecretStoreError};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("the protected master key is missing or unreadable")]
    MasterKeyUnreadable,
    #[error("the encrypted record could not be authenticated")]
    CiphertextTampered,
    #[error("the image exceeds the storage limit")]
    ImageExceedsLimit,
    #[error("the image is not in the expected RGBA format")]
    InvalidImage,
    #[error("could not protect or unprotect the master key")]
    SecretStore(#[source] SecretStoreError),
    #[error("the OS random number generator failed: {0}")]
    Entropy(getrandom::Error),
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
    #[error(
        "could not install the replacement store ({install}); the old store is at {backup_dir:?} (restore failed: {restore})"
    )]
    RecoveryInstall {
        backup_dir: PathBuf,
        #[source]
        install: io::Error,
        restore: io::Error,
    },
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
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
