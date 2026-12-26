#![forbid(unsafe_code)]

mod blobs;
mod cache_prune;
mod crypto;
mod error;
mod fs_util;
mod icons;
mod image_codec;
mod link_cache;
mod recovery;
mod sqlite;
mod thumbnail;

use std::{path::PathBuf, sync::Arc};

pub use blobs::{DecodedImage, EncryptedBlobStore, THUMB_SIDE};
pub use crypto::CryptoBox;
pub use error::StorageError;
pub use icons::DiskIconCache;
pub use link_cache::DiskLinkPreviewCache;
pub use recovery::open_or_recover_storage;
pub use sqlite::SqliteHistoryRepository;
pub use thumbnail::build_cover_thumbnail;

pub struct OpenedStorage {
    pub repo: SqliteHistoryRepository,
    pub blobs: EncryptedBlobStore,
    pub icons: DiskIconCache,
    pub link_previews: Arc<DiskLinkPreviewCache>,
    pub crypto: Arc<CryptoBox>,
    pub recovery: Option<StorageRecovery>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum StorageRecovery {
    ResetFromBackup { backup_dir: PathBuf },
}
