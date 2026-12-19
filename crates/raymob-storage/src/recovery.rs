use std::{
    fs::{self, File, Metadata},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

use atomicwrites::{AllowOverwrite, DisallowOverwrite, move_atomic};
use raymob_core::ports::SecretStore;
use tempfile::Builder;

use crate::{
    CryptoBox, DiskIconCache, EncryptedBlobStore, OpenedStorage, SqliteHistoryRepository,
    StorageError, StorageRecovery, parent_dir, write_atomic,
};

const BACKUP_PREFIX: &str = "raymob-";
const BACKUP_SUFFIX: &str = ".bak";
const BACKUP_ID_LEN: usize = 12;
const COMPLETED_PREFIX: &str = "complete:";
const MARKER_LEN: u64 = (BACKUP_PREFIX.len() + BACKUP_SUFFIX.len() + BACKUP_ID_LEN) as u64;
const COMPLETED_LEN: u64 = MARKER_LEN + COMPLETED_PREFIX.len() as u64;
const SQLITE_HEADER_BYTES: u64 = 100;

/// Open the active store under the application's single-instance guard.
///
/// `SecretStore` should report a confirmed unusable wrapped key as `io::ErrorKind::InvalidData`.
/// Other wrapper errors are returned without resetting the active storage.
///
/// # Errors
/// Returns access, key, database, or recovery errors without initializing over a pending recovery.
pub fn open_or_recover_storage(
    data_dir: &Path,
    secret_store: &dyn SecretStore,
) -> Result<OpenedStorage, StorageError> {
    let marker = marker_path(data_dir)?;
    let previous = RecoveryRecord::load(&marker)?;
    if let Some(record) = &previous {
        if !record.completed {
            return match record
                .state(data_dir)
                .map_err(|error| record.error(error))?
            {
                RecoveryState::NotMoved => record.install(data_dir, &marker, secret_store, true),
                RecoveryState::Archived => record.install(data_dir, &marker, secret_store, false),
                RecoveryState::Installed => {
                    record.complete_install(data_dir, &marker, secret_store)
                }
            };
        }
        if !has_directory(data_dir).map_err(|error| record.error(error))? {
            return Err(record.error(invalid_layout("the recovered active directory is missing")));
        }
        require_database(data_dir).map_err(|error| record.error(error))?;
    }

    let key_path = data_dir.join("master.key");
    match CryptoBox::load(&key_path, secret_store) {
        Ok(Some(crypto)) => {
            let opened = open_with_key(data_dir, Arc::new(crypto));
            if let Some(record) = previous {
                return opened.map_err(|error| record.error(error));
            }
            opened
        }
        Ok(None) if previous.is_none() && !has_history(data_dir)? => open_with_key(
            data_dir,
            Arc::new(CryptoBox::init(&key_path, secret_store)?),
        ),
        Ok(None) | Err(StorageError::MasterKeyUnreadable) => {
            start_recovery(data_dir, &marker, secret_store, previous.is_some())
        }
        Err(error) => Err(error),
    }
}

struct RecoveryRecord {
    name: String,
    backup_dir: PathBuf,
    staged_dir: PathBuf,
    completed: bool,
}

enum RecoveryState {
    NotMoved,
    Archived,
    Installed,
}

impl RecoveryRecord {
    fn new(parent: &Path, name: &str, completed: bool) -> Self {
        let root = parent.join(name);
        Self {
            name: name.to_owned(),
            backup_dir: root.join("store"),
            staged_dir: root.join("staged"),
            completed,
        }
    }

    fn load(marker: &Path) -> Result<Option<Self>, StorageError> {
        let invalid = || StorageError::InvalidRecoveryMarker(marker.to_path_buf());
        let Some(metadata) = local_metadata(marker)? else {
            return Ok(None);
        };
        if !metadata.is_file() || !matches!(metadata.len(), MARKER_LEN | COMPLETED_LEN) {
            return Err(invalid());
        }
        let mut bytes = Vec::new();
        File::open(marker)?
            .take(COMPLETED_LEN + 1)
            .read_to_end(&mut bytes)?;
        let record = std::str::from_utf8(&bytes).map_err(|_| invalid())?;
        let completed_name = record.strip_prefix(COMPLETED_PREFIX);
        let name = completed_name.unwrap_or(record);
        let id = name
            .strip_prefix(BACKUP_PREFIX)
            .and_then(|name| name.strip_suffix(BACKUP_SUFFIX))
            .ok_or_else(invalid)?;
        if id.len() != BACKUP_ID_LEN || !id.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            return Err(invalid());
        }
        Ok(Some(Self::new(
            parent_dir(marker),
            name,
            completed_name.is_some(),
        )))
    }

    fn state(&self, data_dir: &Path) -> Result<RecoveryState, StorageError> {
        if !has_directory(parent_dir(&self.backup_dir))? {
            return Err(invalid_layout("the recovery directory is missing"));
        }
        match (
            has_directory(data_dir)?,
            has_directory(&self.backup_dir)?,
            has_directory(&self.staged_dir)?,
        ) {
            (true, false, true) => Ok(RecoveryState::NotMoved),
            (false, true, true) => Ok(RecoveryState::Archived),
            (true, true, false) => Ok(RecoveryState::Installed),
            _ => Err(invalid_layout(
                "the active, archived and staged paths do not match a recovery state",
            )),
        }
    }

    fn install(
        &self,
        data_dir: &Path,
        marker: &Path,
        secret_store: &dyn SecretStore,
        archive_active: bool,
    ) -> Result<OpenedStorage, StorageError> {
        let move_stores = || -> Result<(), StorageError> {
            let crypto = CryptoBox::load(&self.staged_dir.join("master.key"), secret_store)?
                .ok_or(StorageError::MasterKeyUnreadable)?;
            require_database(&self.staged_dir)?;
            open_with_key(&self.staged_dir, Arc::new(crypto))?
                .repo
                .close()?;

            if archive_active {
                match CryptoBox::load(&data_dir.join("master.key"), secret_store) {
                    Err(StorageError::MasterKeyUnreadable) => {}
                    Ok(None) if has_history(data_dir)? => {}
                    Ok(_) => {
                        return Err(invalid_layout("the active store no longer needs archival"));
                    }
                    Err(error) => return Err(error),
                }
                move_atomic(data_dir, &self.backup_dir)?;
            }
            // If either move fails, retain the marker and both paths for the next open.
            move_atomic(&self.staged_dir, data_dir)?;
            Ok(())
        };
        move_stores().map_err(|error| self.error(error))?;
        self.complete_install(data_dir, marker, secret_store)
    }

    fn complete_install(
        &self,
        data_dir: &Path,
        marker: &Path,
        secret_store: &dyn SecretStore,
    ) -> Result<OpenedStorage, StorageError> {
        let complete = || -> Result<OpenedStorage, StorageError> {
            require_database(data_dir)?;
            let crypto = CryptoBox::load(&data_dir.join("master.key"), secret_store)?
                .ok_or(StorageError::MasterKeyUnreadable)?;
            let mut opened = open_with_key(data_dir, Arc::new(crypto))?;
            let notice = format!("{COMPLETED_PREFIX}{}", self.name);
            write_atomic(marker, notice.as_bytes(), AllowOverwrite)?;
            opened.recovery = Some(StorageRecovery::ResetFromBackup {
                backup_dir: self.backup_dir.clone(),
            });
            Ok(opened)
        };
        complete().map_err(|error| self.error(error))
    }

    fn error(&self, source: StorageError) -> StorageError {
        if self.completed {
            return StorageError::RecoveredStoreUnavailable {
                backup_dir: self.backup_dir.clone(),
                source: Box::new(source),
            };
        }
        StorageError::RecoveryPending {
            backup_dir: self.backup_dir.clone(),
            staged_dir: self.staged_dir.clone(),
            source: Box::new(source),
        }
    }
}

fn start_recovery(
    data_dir: &Path,
    marker: &Path,
    secret_store: &dyn SecretStore,
    had_previous_recovery: bool,
) -> Result<OpenedStorage, StorageError> {
    let root = Builder::new()
        .prefix(BACKUP_PREFIX)
        .suffix(BACKUP_SUFFIX)
        .rand_bytes(BACKUP_ID_LEN)
        .tempdir_in(parent_dir(data_dir))?;
    let name = root
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| StorageError::InvalidRecoveryMarker(marker.to_path_buf()))?;
    let pending = RecoveryRecord::new(parent_dir(root.path()), name, false);
    let crypto = Arc::new(CryptoBox::init(
        &pending.staged_dir.join("master.key"),
        secret_store,
    )?);
    open_with_key(&pending.staged_dir, crypto)?.repo.close()?;
    let _root = root.keep();
    let behavior = if had_previous_recovery {
        AllowOverwrite
    } else {
        DisallowOverwrite
    };
    write_atomic(marker, pending.name.as_bytes(), behavior)
        .map_err(|error| pending.error(error.into()))?;
    pending.install(data_dir, marker, secret_store, true)
}

fn marker_path(data_dir: &Path) -> Result<PathBuf, StorageError> {
    let mut name = data_dir
        .file_name()
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "the history directory needs a name",
            )
        })?
        .to_os_string();
    name.push(".recovery");
    Ok(parent_dir(data_dir).join(name))
}

fn local_metadata(path: &Path) -> Result<Option<Metadata>, StorageError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    #[cfg(windows)]
    let redirected = {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    };
    #[cfg(not(windows))]
    let redirected = metadata.file_type().is_symlink();
    if redirected {
        return Err(invalid_layout(
            "a recovery path redirects to another location",
        ));
    }
    Ok(Some(metadata))
}

fn has_directory(path: &Path) -> Result<bool, StorageError> {
    match local_metadata(path)? {
        None => Ok(false),
        Some(metadata) if metadata.is_dir() => Ok(true),
        Some(_) => Err(invalid_layout("a recovery directory path is occupied")),
    }
}

fn invalid_layout(reason: &str) -> StorageError {
    io::Error::new(io::ErrorKind::InvalidData, reason.to_owned()).into()
}

fn require_database(data_dir: &Path) -> Result<(), StorageError> {
    if local_metadata(&data_dir.join("history.db"))?
        .is_some_and(|metadata| metadata.is_file() && metadata.len() >= SQLITE_HEADER_BYTES)
    {
        Ok(())
    } else {
        Err(invalid_layout(
            "the replacement history database is missing or incomplete",
        ))
    }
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
