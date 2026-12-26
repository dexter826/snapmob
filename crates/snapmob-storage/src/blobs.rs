use std::{
    collections::HashSet,
    fs::{self, File},
    io,
    num::NonZeroUsize,
    path::PathBuf,
    sync::Arc,
};

use lru::LruCache;
use parking_lot::{Mutex, RwLock};
use snapmob_core::{
    domain::{BlobId, RgbaImage},
    ports::{BlobStore, BlobWrite, StoredImage},
};

use crate::{
    CryptoBox, StorageError,
    crypto::{ENCRYPTION_OVERHEAD, blob_aad, random_bytes, thumb_aad},
    fs_util::{SNAPMOB_TMP_PREFIX, read_bounded_file, write_atomic},
    image_codec::{MAX_IMAGE_SIDE, MAX_PIXELS_BYTES, decode_png, encode_png},
    thumbnail::build_cover_thumbnail,
};

const MIB: usize = 1024 * 1024;
const MAX_PNG_BYTES: usize = 136 * MIB;
const CACHE_ENTRIES: NonZeroUsize = NonZeroUsize::new(24).expect("nonzero cache capacity");
const CACHE_BYTES: usize = 32 * MIB;

pub const THUMB_SIDE: u32 = 48;
const MAX_THUMB_BYTES: usize = 32 * 1024;
const THUMB_PIXELS_BYTES: usize = (THUMB_SIDE as usize) * (THUMB_SIDE as usize) * 4;
const THUMB_CACHE_ENTRIES: NonZeroUsize = NonZeroUsize::new(128).expect("nonzero cache capacity");

pub type DecodedImage = RgbaImage;

pub struct EncryptedBlobStore {
    directory: PathBuf,
    crypto: Arc<CryptoBox>,
    // Serializes filesystem reads against atomic writes/deletes/sweeps so concurrent readers on
    // Windows cannot observe STATUS_DELETE_PENDING (ERROR_ACCESS_DENIED) or live temp sweeps.
    // Lock order: `disk_lock` -> `cache` -> `thumb_cache`.
    disk_lock: RwLock<()>,
    cache: Mutex<PreviewCache>,
    thumb_cache: Mutex<ThumbCache>,
}

struct PreviewCache {
    generation: u64,
    bytes: usize,
    entries: LruCache<BlobId, Arc<DecodedImage>>,
}

struct ThumbCache {
    generation: u64,
    entries: LruCache<BlobId, Arc<DecodedImage>>,
}

impl EncryptedBlobStore {
    #[must_use]
    pub fn new(directory: PathBuf, crypto: Arc<CryptoBox>) -> Self {
        Self {
            directory,
            crypto,
            disk_lock: RwLock::new(()),
            cache: Mutex::new(PreviewCache {
                generation: 0,
                bytes: 0,
                entries: LruCache::new(CACHE_ENTRIES),
            }),
            thumb_cache: Mutex::new(ThumbCache {
                generation: 0,
                entries: LruCache::new(THUMB_CACHE_ENTRIES),
            }),
        }
    }

    /// Decode on the caller's worker. Call `shrink_cache_on_hide` to invalidate pending inserts.
    ///
    /// # Errors
    /// Returns an I/O, authentication, or bounded PNG decoding error.
    pub fn decode_preview_cached(&self, id: &BlobId) -> Result<Arc<DecodedImage>, StorageError> {
        let generation = {
            let mut cache = self.cache.lock();
            if let Some(image) = cache.entries.get(id) {
                return Ok(Arc::clone(image));
            }
            cache.generation
        };
        let image = Arc::new(self.read(id)?);
        let size = image.rgba().len();
        let mut cache = self.cache.lock();
        if cache.generation == generation && size <= CACHE_BYTES {
            if let Some(existing) = cache.entries.get(id) {
                return Ok(Arc::clone(existing));
            }
            while cache.entries.len() == CACHE_ENTRIES.get() || cache.bytes + size > CACHE_BYTES {
                if let Some((_, old)) = cache.entries.pop_lru() {
                    cache.bytes -= old.rgba().len();
                }
            }
            cache.entries.put(id.clone(), Arc::clone(&image));
            cache.bytes += size;
        }
        Ok(image)
    }

    /// Decode a 48x48 cover thumbnail from the encrypted thumbnail file, generating and persisting
    /// it lazily for legacy blobs that predate thumbnail generation.
    ///
    /// # Errors
    /// Returns an I/O, authentication, or bounded PNG decoding error.
    pub fn decode_thumbnail_cached(&self, id: &BlobId) -> Result<Arc<DecodedImage>, StorageError> {
        let generation = {
            let mut cache = self.thumb_cache.lock();
            if let Some(image) = cache.entries.get(id) {
                return Ok(Arc::clone(image));
            }
            cache.generation
        };
        let thumb_bytes = {
            let _disk_guard = self.disk_lock.read();
            match File::open(self.thumb_path(id)) {
                Ok(file) => Some(read_bounded_file(
                    file,
                    MAX_THUMB_BYTES + ENCRYPTION_OVERHEAD,
                )?),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            }
        };
        let thumb = if let Some(bytes) = thumb_bytes {
            let png = self.crypto.decrypt_owned(thumb_aad(id).as_bytes(), bytes)?;
            let image = decode_png(&png, THUMB_SIDE, THUMB_PIXELS_BYTES)?;
            if (image.width(), image.height()) != (THUMB_SIDE, THUMB_SIDE) {
                return Err(StorageError::InvalidImage);
            }
            image
        } else {
            let full = self.read(id)?;
            let generated = build_cover_thumbnail(&full, THUMB_SIDE)?;
            match self.encode_encrypted_thumbnail(id, &generated) {
                Ok(ciphertext) => {
                    let _disk_guard = self.disk_lock.write();
                    if self.thumb_cache.lock().generation == generation
                        && self.path(id).exists()
                        && !self.thumb_path(id).exists()
                        && let Err(error) = write_atomic(
                            &self.thumb_path(id),
                            &ciphertext,
                            atomicwrites::AllowOverwrite,
                        )
                    {
                        tracing::warn!(
                            blob_id = id.as_str(),
                            error = %error,
                            "failed to persist regenerated blob thumbnail"
                        );
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        blob_id = id.as_str(),
                        error = %error,
                        "failed to encode regenerated blob thumbnail"
                    );
                }
            }
            generated
        };
        let thumb = Arc::new(thumb);
        let mut cache = self.thumb_cache.lock();
        if cache.generation == generation {
            if let Some(existing) = cache.entries.get(id) {
                return Ok(Arc::clone(existing));
            }
            cache.entries.put(id.clone(), Arc::clone(&thumb));
        }
        Ok(thumb)
    }

    pub fn shrink_cache_on_hide(&self) {
        let mut cache = self.cache.lock();
        cache.generation = cache.generation.wrapping_add(1);
        cache.entries.clear();
        cache.bytes = 0;
    }

    /// Sweep only the active directory, with a complete reference set and no concurrent writes.
    /// Continues across all directory entries even if an individual entry fails, returning the
    /// first error only after attempting every entry.
    ///
    /// # Errors
    /// Returns an I/O error if listing or removing files fails; earlier removals may have succeeded.
    pub fn sweep_orphans(&self, referenced: &HashSet<BlobId>) -> Result<usize, StorageError> {
        let _disk_guard = self.disk_lock.write();
        let entries = match fs::read_dir(&self.directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(error.into()),
        };
        let mut removed = 0;
        let mut swept = HashSet::new();
        let mut first_err: Option<StorageError> = None;

        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    tracing::warn!(error = %error, "failed to read blob directory entry during sweep");
                    if first_err.is_none() {
                        first_err = Some(error.into());
                    }
                    continue;
                }
            };
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let is_file = match entry.file_type() {
                Ok(ft) => ft.is_file(),
                Err(error) => {
                    tracing::warn!(error = %error, "failed to inspect blob entry type during sweep");
                    if first_err.is_none() {
                        first_err = Some(error.into());
                    }
                    continue;
                }
            };
            if !is_file {
                continue;
            }
            if name_str.starts_with(SNAPMOB_TMP_PREFIX) {
                if let Err(error) = fs::remove_file(entry.path())
                    && error.kind() != io::ErrorKind::NotFound
                {
                    tracing::warn!(error = %error, "failed to remove stale temp file during blob sweep");
                    if first_err.is_none() {
                        first_err = Some(error.into());
                    }
                }
                continue;
            }
            let Some(stem) = name_str
                .strip_suffix(".thumb.enc")
                .or_else(|| name_str.strip_suffix(".enc"))
            else {
                continue;
            };
            let Ok(id) = BlobId::new(stem) else { continue };
            if referenced.contains(&id) || !swept.insert(id.clone()) {
                continue;
            }
            match self.remove_locked(&id) {
                Ok(true) => removed += 1,
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(
                        blob_id = id.as_str(),
                        error = %error,
                        "failed to remove orphaned blob during sweep"
                    );
                    if first_err.is_none() {
                        first_err = Some(error);
                    }
                }
            }
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(removed)
    }

    fn path(&self, id: &BlobId) -> PathBuf {
        self.directory.join(format!("{}.enc", id.as_str()))
    }

    fn thumb_path(&self, id: &BlobId) -> PathBuf {
        self.directory.join(format!("{}.thumb.enc", id.as_str()))
    }

    fn encode_encrypted_thumbnail(
        &self,
        id: &BlobId,
        thumb: &RgbaImage,
    ) -> Result<Vec<u8>, StorageError> {
        let png = encode_png(thumb, MAX_THUMB_BYTES)?;
        self.crypto.encrypt(thumb_aad(id).as_bytes(), &png)
    }

    fn remove(&self, id: &BlobId) -> Result<bool, StorageError> {
        let _disk_guard = self.disk_lock.write();
        self.remove_locked(id)
    }

    /// Caller must hold `self.disk_lock.write()`.
    fn remove_locked(&self, id: &BlobId) -> Result<bool, StorageError> {
        let mut removed_any = false;
        let mut first_err: Option<StorageError> = None;
        for path in [self.path(id), self.thumb_path(id)] {
            match fs::remove_file(&path) {
                Ok(()) => removed_any = true,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    if first_err.is_none() {
                        first_err = Some(error.into());
                    }
                }
            }
        }
        {
            let mut cache = self.cache.lock();
            cache.generation = cache.generation.wrapping_add(1);
            if let Some(image) = cache.entries.pop(id) {
                cache.bytes -= image.rgba().len();
            }
        }
        {
            let mut thumb_cache = self.thumb_cache.lock();
            thumb_cache.generation = thumb_cache.generation.wrapping_add(1);
            thumb_cache.entries.pop(id);
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(removed_any)
    }
}

impl BlobStore for EncryptedBlobStore {
    type Error = StorageError;

    fn write(&mut self, image: &RgbaImage, max_image_mb: u32) -> Result<BlobWrite, Self::Error> {
        let limit = (u64::from(max_image_mb) * MIB as u64).min(MAX_PNG_BYTES as u64);
        let limit = usize::try_from(limit).map_err(|_| StorageError::ImageExceedsLimit)?;
        let png = match encode_png(image, limit) {
            Ok(png) => png,
            Err(StorageError::ImageExceedsLimit) => return Ok(BlobWrite::TooLarge),
            Err(error) => return Err(error),
        };
        let mut random_id = [0; 16];
        random_bytes(&mut random_id)?;
        let id = BlobId::new(&hex::encode(random_id))?;
        let ciphertext = self.crypto.encrypt(blob_aad(&id).as_bytes(), &png)?;
        let thumb_ciphertext = match build_cover_thumbnail(image, THUMB_SIDE) {
            Ok(thumb) => match self.encode_encrypted_thumbnail(&id, &thumb) {
                Ok(bytes) => Some(bytes),
                Err(error) => {
                    tracing::warn!(
                        blob_id = id.as_str(),
                        error = %error,
                        "failed to encode blob thumbnail"
                    );
                    None
                }
            },
            Err(error) => {
                tracing::warn!(
                    blob_id = id.as_str(),
                    error = %error,
                    "failed to build blob thumbnail"
                );
                None
            }
        };
        {
            let _disk_guard = self.disk_lock.write();
            fs::create_dir_all(&self.directory)?;
            write_atomic(
                &self.path(&id),
                &ciphertext,
                atomicwrites::DisallowOverwrite,
            )?;
            if let Some(thumb_bytes) = thumb_ciphertext
                && let Err(error) = write_atomic(
                    &self.thumb_path(&id),
                    &thumb_bytes,
                    atomicwrites::AllowOverwrite,
                )
            {
                tracing::warn!(
                    blob_id = id.as_str(),
                    error = %error,
                    "failed to persist blob thumbnail"
                );
            }
        }
        Ok(BlobWrite::Stored(StoredImage {
            id,
            byte_size: png.len() as u64,
        }))
    }

    fn read(&self, id: &BlobId) -> Result<RgbaImage, Self::Error> {
        let bytes = {
            let _disk_guard = self.disk_lock.read();
            let file = File::open(self.path(id))?;
            read_bounded_file(file, MAX_PNG_BYTES + ENCRYPTION_OVERHEAD)?
        };
        let png = self.crypto.decrypt_owned(blob_aad(id).as_bytes(), bytes)?;
        decode_png(&png, MAX_IMAGE_SIDE, MAX_PIXELS_BYTES)
    }

    fn delete(&mut self, id: &BlobId) -> Result<(), Self::Error> {
        self.remove(id).map(|_| ())
    }
}
