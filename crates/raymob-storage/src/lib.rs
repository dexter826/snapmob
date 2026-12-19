#![forbid(unsafe_code)]

mod blobs;
mod crypto;
mod error;
mod icons;
mod recovery;
mod sqlite;

use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use atomicwrites::{OverwriteBehavior, move_atomic, replace_atomic};
use tempfile::NamedTempFile;

pub use blobs::{DecodedImage, EncryptedBlobStore};
pub use crypto::CryptoBox;
pub use error::StorageError;
pub use icons::DiskIconCache;
pub use recovery::open_or_recover_storage;
pub use sqlite::SqliteHistoryRepository;

pub struct OpenedStorage {
    pub repo: SqliteHistoryRepository,
    pub blobs: EncryptedBlobStore,
    pub icons: DiskIconCache,
    pub crypto: Arc<CryptoBox>,
    pub recovery: Option<StorageRecovery>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum StorageRecovery {
    ResetFromBackup { backup_dir: PathBuf },
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn write_atomic(path: &Path, bytes: &[u8], behavior: OverwriteBehavior) -> io::Result<()> {
    let mut temp = NamedTempFile::new_in(parent_dir(path))?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    let temp = temp.into_temp_path();
    match behavior {
        OverwriteBehavior::DisallowOverwrite => move_atomic(&temp, path),
        OverwriteBehavior::AllowOverwrite => replace_atomic(&temp, path),
    }
}
