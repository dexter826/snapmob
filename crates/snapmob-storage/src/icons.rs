use std::{
    fs::{self, File},
    io,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::Arc,
};

use lru::LruCache;
use parking_lot::Mutex;
use snapmob_core::{domain::RgbaImage, ports::IconCache};

use crate::{
    CryptoBox, StorageError,
    cache_prune::prune_enc_dir,
    crypto::{ENCRYPTION_OVERHEAD, MAC_DOMAIN_ICON, icon_aad},
    fs_util::{local_metadata, read_bounded_file, remove_dir_if_present, write_atomic},
    image_codec::{decode_png, encode_png},
};

const ICON_SIDE: u32 = 32;
const MAX_ICON_BYTES: usize = 8 * 1024;
const CACHE_ENTRIES: NonZeroUsize = NonZeroUsize::new(64).expect("nonzero cache capacity");
const MAX_DISK_ICON_FILES: usize = 128;
const MAX_DISK_ICON_BYTES: u64 = 2 * 1024 * 1024;

pub struct DiskIconCache {
    directory: PathBuf,
    crypto: Arc<CryptoBox>,
    icons: Mutex<LruCache<[u8; 32], RgbaImage>>,
}

impl DiskIconCache {
    #[must_use]
    pub fn new(directory: PathBuf, crypto: Arc<CryptoBox>) -> Self {
        purge_legacy_plaintext_icons(&directory);
        Self {
            directory,
            crypto,
            icons: Mutex::new(LruCache::new(CACHE_ENTRIES)),
        }
    }

    fn v2_dir(&self) -> PathBuf {
        self.directory.join("v2")
    }

    fn path(&self, stem: &str) -> PathBuf {
        self.v2_dir().join(format!("{stem}.enc"))
    }
}

impl IconCache for DiskIconCache {
    type Error = StorageError;

    fn read(&self, key: &str) -> Result<Option<RgbaImage>, Self::Error> {
        let hash = self.crypto.keyed_mac(MAC_DOMAIN_ICON, key.as_bytes());
        if let Some(icon) = self.icons.lock().get(&hash) {
            return Ok(Some(icon.clone()));
        }
        let stem = hex::encode(hash);
        let file = match File::open(self.path(&stem)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let bytes = read_bounded_file(file, MAX_ICON_BYTES + ENCRYPTION_OVERHEAD)?;
        let png = self
            .crypto
            .decrypt_owned(icon_aad(&stem).as_bytes(), bytes)?;
        let icon = decode_png(&png, ICON_SIDE, 32 * 32 * 4)?;
        check_icon(&icon)?;
        self.icons.lock().put(hash, icon.clone());
        Ok(Some(icon))
    }

    fn write(&mut self, key: &str, icon: &RgbaImage) -> Result<(), Self::Error> {
        check_icon(icon)?;
        let png = encode_png(icon, MAX_ICON_BYTES)?;
        let hash = self.crypto.keyed_mac(MAC_DOMAIN_ICON, key.as_bytes());
        let stem = hex::encode(hash);
        let ciphertext = self.crypto.encrypt(icon_aad(&stem).as_bytes(), &png)?;
        let dir = self.v2_dir();
        fs::create_dir_all(&dir)?;
        write_atomic(&self.path(&stem), &ciphertext, atomicwrites::AllowOverwrite)?;
        if let Err(error) = prune_enc_dir(&dir, MAX_DISK_ICON_FILES, MAX_DISK_ICON_BYTES, &stem) {
            tracing::warn!(error = %error, "failed to prune encrypted icon cache");
        }
        self.icons.get_mut().put(hash, icon.clone());
        Ok(())
    }

    fn clear(&mut self) -> Result<(), Self::Error> {
        self.icons.get_mut().clear();
        remove_dir_if_present(&self.directory)
    }
}

fn check_icon(icon: &RgbaImage) -> Result<(), StorageError> {
    if (icon.width(), icon.height()) == (ICON_SIDE, ICON_SIDE) {
        Ok(())
    } else {
        Err(StorageError::InvalidImage)
    }
}

fn purge_legacy_plaintext_icons(directory: &Path) {
    let Ok(Some(meta)) = local_metadata(directory) else {
        return;
    };
    if !meta.is_dir() {
        return;
    }
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            tracing::warn!(error = %error, "failed to scan icon directory for legacy plaintext cleanup");
            return;
        }
    };
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let is_legacy_png = Path::new(&entry.file_name())
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"));
        if is_legacy_png
            && let Err(error) = fs::remove_file(entry.path())
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(error = %error, "failed to remove legacy plaintext cached icon");
        }
    }
}
