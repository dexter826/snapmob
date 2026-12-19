#![forbid(unsafe_code)]

mod blobs;
mod crypto;
mod error;
mod icons;
mod sqlite;

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use atomicwrites::{OverwriteBehavior, move_atomic, replace_atomic};
use raymob_core::ports::SecretStore;
use tempfile::{Builder, NamedTempFile};

pub use blobs::{DecodedImage, EncryptedBlobStore};
pub use crypto::CryptoBox;
pub use error::StorageError;
pub use icons::DiskIconCache;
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

/// Open the active store under the application's single-instance guard.
///
/// `SecretStore` should report a confirmed unusable wrapped key as `io::ErrorKind::InvalidData`.
/// Other wrapper errors are returned without touching the active storage.
///
/// # Errors
/// Returns access, key, or database errors, or an error if archival or staging fails.
pub fn open_or_recover_storage(
    data_dir: &Path,
    secret_store: &dyn SecretStore,
) -> Result<OpenedStorage, StorageError> {
    let key_path = data_dir.join("master.key");
    let crypto = match CryptoBox::load(&key_path, secret_store) {
        Ok(Some(crypto)) => Arc::new(crypto),
        Ok(None) if !has_history(data_dir)? => Arc::new(CryptoBox::init(&key_path, secret_store)?),
        Ok(None) | Err(StorageError::MasterKeyUnreadable) => {
            return recover_corrupted_store(data_dir, secret_store);
        }
        Err(error) => return Err(error),
    };
    open_with_key(data_dir, crypto)
}

fn open_with_key(data_dir: &Path, crypto: Arc<CryptoBox>) -> Result<OpenedStorage, StorageError> {
    let blobs_dir = data_dir.join("blobs");
    let icons_dir = data_dir.join("icons");
    let repo = SqliteHistoryRepository::open(&data_dir.join("history.db"), Arc::clone(&crypto))?;
    fs::create_dir_all(&blobs_dir)?;
    fs::create_dir_all(&icons_dir)?;
    Ok(OpenedStorage {
        repo,
        blobs: EncryptedBlobStore::new(blobs_dir, Arc::clone(&crypto)),
        icons: DiskIconCache::new(icons_dir),
        crypto,
        recovery: None,
    })
}

fn has_history(data_dir: &Path) -> io::Result<bool> {
    for name in [
        "history.db",
        "history.db-wal",
        "history.db-shm",
        "history.db-journal",
    ] {
        if data_dir.join(name).try_exists()? {
            return Ok(true);
        }
    }
    match fs::read_dir(data_dir.join("blobs")) {
        Ok(mut entries) => entries.next().transpose().map(|entry| entry.is_some()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn recover_corrupted_store(
    data_dir: &Path,
    secret_store: &dyn SecretStore,
) -> Result<OpenedStorage, StorageError> {
    let parent = parent_dir(data_dir);
    let staged = Builder::new().prefix("raymob-stage-").tempdir_in(parent)?;
    let crypto = Arc::new(CryptoBox::init(
        &staged.path().join("master.key"),
        secret_store,
    )?);
    open_with_key(staged.path(), Arc::clone(&crypto))?
        .repo
        .close()?;

    // Move the closed store as a unit, keeping the database, sidecars, key and blobs paired.
    let backup = Builder::new()
        .prefix("raymob-")
        .suffix(".bak")
        .tempdir_in(parent)?;
    let backup_dir = backup.path().join("store");
    fs::rename(data_dir, &backup_dir)?;
    let _kept_backup = backup.keep();

    if let Err(install) = fs::rename(staged.path(), data_dir) {
        if let Err(restore) = fs::rename(&backup_dir, data_dir) {
            return Err(StorageError::RecoveryInstall {
                backup_dir,
                install,
                restore,
            });
        }
        return Err(install.into());
    }
    let mut opened = open_with_key(data_dir, crypto)?;
    opened.recovery = Some(StorageRecovery::ResetFromBackup { backup_dir });
    Ok(opened)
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
