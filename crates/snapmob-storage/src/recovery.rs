use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

use atomicwrites::{AllowOverwrite, DisallowOverwrite, OverwriteBehavior, move_atomic};
use rusqlite::ErrorCode;
use snapmob_core::ports::SecretStore;
use tempfile::Builder;

use crate::{
    CryptoBox, DiskIconCache, DiskLinkPreviewCache, EncryptedBlobStore, OpenedStorage,
    SqliteHistoryRepository, StorageError, StorageRecovery,
    fs_util::{local_metadata, parent_dir, write_atomic},
};

const BACKUP_PREFIX: &str = "snapmob-";
const BACKUP_SUFFIX: &str = ".bak";
const BACKUP_ID_LEN: usize = 12;
const COMPLETED_PREFIX: &str = "complete:";
const MARKER_LEN: u64 = (BACKUP_PREFIX.len() + BACKUP_SUFFIX.len() + BACKUP_ID_LEN) as u64;
const COMPLETED_LEN: u64 = MARKER_LEN + COMPLETED_PREFIX.len() as u64;
const SQLITE_HEADER_BYTES: u64 = 100;

/// Open the active store under the application's single-instance guard.
///
/// `SecretStore` should report a confirmed unusable wrapped key as
/// [`snapmob_core::ports::SecretStoreError::UnusableKey`].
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
                RecoveryState::NotMoved => {
                    record.archive_and_install(data_dir, &marker, secret_store)
                }
                RecoveryState::Archived => record.install_staged(data_dir, &marker, secret_store),
                RecoveryState::Installed => {
                    record.complete_install(data_dir, &marker, secret_store)
                }
            };
        }
        match has_directory(data_dir) {
            Ok(true) => {}
            Ok(false) => {
                return Err(
                    record.error(invalid_layout("the recovered active directory is missing"))
                );
            }
            Err(error) => return Err(wrap_if_structural(record, error)),
        }
        if let Err(error) = require_database(data_dir) {
            return Err(wrap_if_structural(record, error));
        }
    }

    if let Err(error) = validate_store_paths(data_dir) {
        if let Some(record) = &previous {
            return Err(wrap_if_structural(record, error));
        }
        return Err(error);
    }

    let key_path = data_dir.join("master.key");
    let marker_overwrite = if previous.is_some() {
        AllowOverwrite
    } else {
        DisallowOverwrite
    };
    match CryptoBox::load(&key_path, secret_store) {
        Ok(Some(crypto)) => {
            let db_path = data_dir.join("history.db");
            if previous.is_none()
                && local_metadata(&db_path)?.is_none_or(|meta| meta.len() == 0)
                && has_non_db_history(data_dir)?
            {
                return start_recovery(data_dir, &marker, secret_store, DisallowOverwrite);
            }
            match open_with_key(data_dir, Arc::new(crypto)) {
                Ok(opened) => Ok(opened),
                Err(error) if is_sqlite_corruption(&error) => {
                    start_recovery(data_dir, &marker, secret_store, marker_overwrite)
                }
                Err(error) => {
                    if let Some(record) = previous {
                        return Err(wrap_if_structural(&record, error));
                    }
                    Err(error)
                }
            }
        }
        Ok(None) if previous.is_none() && !has_history(data_dir)? => open_with_key(
            data_dir,
            Arc::new(CryptoBox::init(&key_path, secret_store)?),
        ),
        Ok(None) | Err(StorageError::MasterKeyUnreadable) => {
            start_recovery(data_dir, &marker, secret_store, marker_overwrite)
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

    fn verify_staged(&self, secret_store: &dyn SecretStore) -> Result<(), StorageError> {
        validate_store_paths(&self.staged_dir)?;
        let crypto = CryptoBox::load(&self.staged_dir.join("master.key"), secret_store)?
            .ok_or(StorageError::MasterKeyUnreadable)?;
        require_database(&self.staged_dir)?;
        open_with_key(&self.staged_dir, Arc::new(crypto))?
            .repo
            .close()?;
        Ok(())
    }

    fn archive_and_install(
        &self,
        data_dir: &Path,
        marker: &Path,
        secret_store: &dyn SecretStore,
    ) -> Result<OpenedStorage, StorageError> {
        let move_stores = || -> Result<(), StorageError> {
            self.verify_staged(secret_store)?;
            validate_store_paths(data_dir)?;
            if !active_store_needs_recovery(data_dir, secret_store)? {
                return Err(invalid_layout("the active store no longer needs archival"));
            }
            // If either move fails, retain the marker and both paths for the next open.
            move_atomic(data_dir, &self.backup_dir)?;
            move_atomic(&self.staged_dir, data_dir)?;
            Ok(())
        };
        move_stores().map_err(|error| self.error(error))?;
        self.complete_install(data_dir, marker, secret_store)
    }

    fn install_staged(
        &self,
        data_dir: &Path,
        marker: &Path,
        secret_store: &dyn SecretStore,
    ) -> Result<OpenedStorage, StorageError> {
        let move_stores = || -> Result<(), StorageError> {
            self.verify_staged(secret_store)?;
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
            validate_store_paths(data_dir)?;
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
    marker_overwrite: OverwriteBehavior,
) -> Result<OpenedStorage, StorageError> {
    validate_store_paths(data_dir)?;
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
    write_atomic(marker, pending.name.as_bytes(), marker_overwrite)?;
    let _root = root.keep();
    pending.archive_and_install(data_dir, marker, secret_store)
}

fn active_store_needs_recovery(
    data_dir: &Path,
    secret_store: &dyn SecretStore,
) -> Result<bool, StorageError> {
    match CryptoBox::load(&data_dir.join("master.key"), secret_store) {
        Err(StorageError::MasterKeyUnreadable) => Ok(true),
        Ok(None) => Ok(has_history(data_dir)?),
        Ok(Some(crypto)) => {
            let db_path = data_dir.join("history.db");
            if local_metadata(&db_path)?.is_none_or(|meta| meta.len() == 0) {
                return Ok(has_non_db_history(data_dir)?);
            }
            match SqliteHistoryRepository::open(&db_path, Arc::new(crypto)) {
                Ok(repo) => {
                    repo.close()?;
                    Ok(false)
                }
                Err(error) if is_sqlite_corruption(&error) => Ok(true),
                Err(error) => Err(error),
            }
        }
        Err(error) => Err(error),
    }
}

fn is_sqlite_corruption(error: &StorageError) -> bool {
    matches!(
        error,
        StorageError::Sqlite(sqlite_err)
            if matches!(
                sqlite_err.sqlite_error_code(),
                Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
            )
    )
}

fn wrap_if_structural(record: &RecoveryRecord, error: StorageError) -> StorageError {
    if matches!(
        error,
        StorageError::InvalidRecoveryLayout(_)
            | StorageError::CiphertextTampered
            | StorageError::InvalidRow
    ) || is_sqlite_corruption(&error)
    {
        record.error(error)
    } else {
        error
    }
}

const STORE_FILES: &[&str] = &[
    "master.key",
    "history.db",
    "history.db-wal",
    "history.db-shm",
    "history.db-journal",
];

const STORE_SUBDIRS: &[&[&str]] = &[
    &["blobs"],
    &["icons"],
    &["icons", "v2"],
    &["link_previews"],
    &["link_previews", "v2"],
    &["link_previews", "v2", "favicons"],
    &["link_previews", "v2", "pages"],
];

fn validate_store_paths(data_dir: &Path) -> Result<(), StorageError> {
    match local_metadata(data_dir)? {
        None => return Ok(()),
        Some(meta) if meta.is_dir() => {}
        Some(_) => {
            return Err(invalid_layout(
                "the active history directory path is occupied",
            ));
        }
    }
    for file_name in STORE_FILES {
        if let Some(meta) = local_metadata(&data_dir.join(file_name))?
            && !meta.is_file()
        {
            return Err(invalid_layout("a history file path is not a regular file"));
        }
    }
    for segments in STORE_SUBDIRS {
        let mut path = data_dir.to_path_buf();
        for segment in *segments {
            path.push(segment);
        }
        if let Some(meta) = local_metadata(&path)?
            && !meta.is_dir()
        {
            return Err(invalid_layout(
                "a history subdirectory path is not a directory",
            ));
        }
    }
    Ok(())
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

fn has_directory(path: &Path) -> Result<bool, StorageError> {
    match local_metadata(path)? {
        None => Ok(false),
        Some(metadata) if metadata.is_dir() => Ok(true),
        Some(_) => Err(invalid_layout("a recovery directory path is occupied")),
    }
}

fn invalid_layout(reason: &'static str) -> StorageError {
    StorageError::InvalidRecoveryLayout(reason)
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
    validate_store_paths(data_dir)?;
    let blobs_dir = data_dir.join("blobs");
    let icons_dir = data_dir.join("icons");
    let link_previews_dir = data_dir.join("link_previews");
    let repo = SqliteHistoryRepository::open(&data_dir.join("history.db"), Arc::clone(&crypto))?;
    fs::create_dir_all(&blobs_dir)?;
    fs::create_dir_all(&icons_dir)?;
    fs::create_dir_all(&link_previews_dir)?;
    Ok(OpenedStorage {
        repo,
        blobs: EncryptedBlobStore::new(blobs_dir, Arc::clone(&crypto)),
        icons: DiskIconCache::new(icons_dir, Arc::clone(&crypto)),
        link_previews: Arc::new(DiskLinkPreviewCache::new(
            link_previews_dir,
            Arc::clone(&crypto),
        )),
        crypto,
        recovery: None,
    })
}

fn has_non_db_history(data_dir: &Path) -> io::Result<bool> {
    for name in ["history.db-wal", "history.db-shm", "history.db-journal"] {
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

fn has_history(data_dir: &Path) -> io::Result<bool> {
    if data_dir.join("history.db").try_exists()? {
        return Ok(true);
    }
    has_non_db_history(data_dir)
}
