use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Cursor, Read, Write},
    num::NonZeroUsize,
    path::PathBuf,
    sync::Arc,
};

use lru::LruCache;
use parking_lot::Mutex;
use snapmob_core::{
    domain::{BlobId, RgbaImage},
    ports::{BlobStore, BlobWrite, StoredImage},
};
use zeroize::Zeroizing;

use crate::{
    CryptoBox, StorageError,
    crypto::{ENCRYPTION_OVERHEAD, random_bytes},
    thumbnail::build_cover_thumbnail,
    write_atomic,
};

const MIB: usize = 1024 * 1024;
pub(crate) const MAX_PIXELS_BYTES: usize = 128 * MIB;
const MAX_PNG_BYTES: usize = 136 * MIB;
pub(crate) const MAX_IMAGE_SIDE: u32 = 16_384;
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
        let thumb = match File::open(self.thumb_path(id)) {
            Ok(file) => {
                let bytes = read_bounded_file(file, MAX_THUMB_BYTES + ENCRYPTION_OVERHEAD)?;
                let png =
                    Zeroizing::new(self.crypto.decrypt_owned(thumb_aad(id).as_bytes(), bytes)?);
                let image = decode_png(&png, THUMB_SIDE, THUMB_PIXELS_BYTES)?;
                if (image.width(), image.height()) != (THUMB_SIDE, THUMB_SIDE) {
                    return Err(StorageError::InvalidImage);
                }
                image
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let full = self.read(id)?;
                let generated = build_cover_thumbnail(&full, THUMB_SIDE)?;
                if self.thumb_cache.lock().generation == generation && self.path(id).exists() {
                    let _ = self.write_thumbnail(id, &generated);
                    if self.thumb_cache.lock().generation != generation || !self.path(id).exists() {
                        let _ = fs::remove_file(self.thumb_path(id));
                    }
                }
                generated
            }
            Err(error) => return Err(error.into()),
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
    ///
    /// # Errors
    /// Returns an I/O error if listing or removing files fails; earlier removals may have succeeded.
    pub fn sweep_orphans(&self, referenced: &HashSet<BlobId>) -> Result<usize, StorageError> {
        let entries = match fs::read_dir(&self.directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(error.into()),
        };
        let mut removed = 0;
        let mut swept = HashSet::new();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let Some(stem) = name.to_str().and_then(|name| {
                name.strip_suffix(".thumb.enc")
                    .or_else(|| name.strip_suffix(".enc"))
            }) else {
                continue;
            };
            let Ok(id) = BlobId::new(stem) else { continue };
            if !referenced.contains(&id)
                && !swept.contains(&id)
                && entry.file_type()?.is_file()
                && self.remove(&id)?
            {
                swept.insert(id);
                removed += 1;
            }
        }
        Ok(removed)
    }

    fn path(&self, id: &BlobId) -> PathBuf {
        self.directory.join(format!("{}.enc", id.as_str()))
    }

    fn thumb_path(&self, id: &BlobId) -> PathBuf {
        self.directory.join(format!("{}.thumb.enc", id.as_str()))
    }

    fn write_thumbnail(&self, id: &BlobId, thumb: &RgbaImage) -> Result<(), StorageError> {
        let png = Zeroizing::new(encode_png(thumb, MAX_THUMB_BYTES)?);
        let ciphertext = self.crypto.encrypt(thumb_aad(id).as_bytes(), &png)?;
        write_atomic(
            &self.thumb_path(id),
            &ciphertext,
            atomicwrites::AllowOverwrite,
        )?;
        Ok(())
    }

    fn remove(&self, id: &BlobId) -> Result<bool, StorageError> {
        let removed_main = match fs::remove_file(self.path(id)) {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        let removed_thumb = match fs::remove_file(self.thumb_path(id)) {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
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
        Ok(removed_main || removed_thumb)
    }
}

impl BlobStore for EncryptedBlobStore {
    type Error = StorageError;

    fn write(&mut self, image: &RgbaImage, max_image_mb: u32) -> Result<BlobWrite, Self::Error> {
        let limit = (u64::from(max_image_mb) * MIB as u64).min(MAX_PNG_BYTES as u64);
        let limit = usize::try_from(limit).map_err(|_| StorageError::ImageExceedsLimit)?;
        let png = match encode_png(image, limit) {
            Ok(png) => Zeroizing::new(png),
            Err(StorageError::ImageExceedsLimit) => return Ok(BlobWrite::TooLarge),
            Err(error) => return Err(error),
        };
        fs::create_dir_all(&self.directory)?;
        let mut random_id = [0; 16];
        random_bytes(&mut random_id)?;
        let id = BlobId::new(&hex::encode(random_id))?;
        let ciphertext = self.crypto.encrypt(blob_aad(&id).as_bytes(), &png)?;
        write_atomic(
            &self.path(&id),
            &ciphertext,
            atomicwrites::DisallowOverwrite,
        )?;
        if let Ok(thumb) = build_cover_thumbnail(image, THUMB_SIDE) {
            let _ = self.write_thumbnail(&id, &thumb);
        }
        Ok(BlobWrite::Stored(StoredImage {
            id,
            byte_size: png.len() as u64,
        }))
    }

    fn read(&self, id: &BlobId) -> Result<RgbaImage, Self::Error> {
        let file = File::open(self.path(id))?;
        let bytes = read_bounded_file(file, MAX_PNG_BYTES + ENCRYPTION_OVERHEAD)?;
        let png = Zeroizing::new(self.crypto.decrypt_owned(blob_aad(id).as_bytes(), bytes)?);
        decode_png(&png, MAX_IMAGE_SIDE, MAX_PIXELS_BYTES)
    }

    fn delete(&mut self, id: &BlobId) -> Result<(), Self::Error> {
        self.remove(id).map(|_| ())
    }
}

fn blob_aad(id: &BlobId) -> String {
    format!("blob-v1:{}", id.as_str())
}

fn thumb_aad(id: &BlobId) -> String {
    format!("thumb-v1:{}", id.as_str())
}

pub(crate) fn read_bounded_file(file: File, limit: usize) -> Result<Vec<u8>, StorageError> {
    let len = file.metadata()?.len();
    if len > limit as u64 {
        return Err(StorageError::ImageExceedsLimit);
    }
    let len = usize::try_from(len).map_err(|_| StorageError::ImageExceedsLimit)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len + 1)?;
    file.take(len as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() != len {
        return Err(io::Error::other("file length changed during read").into());
    }
    Ok(bytes)
}

pub(crate) fn decode_png(
    bytes: &[u8],
    max_side: u32,
    max_pixels_bytes: usize,
) -> Result<RgbaImage, StorageError> {
    let mut decoder =
        png::Decoder::new_with_limits(Cursor::new(bytes), png::Limits { bytes: 8 * MIB });
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    let header = decoder.read_header_info()?;
    let (width, height) = header.size();
    let size = rgba_size(width, height, max_side, max_pixels_bytes)?;
    if header.color_type != png::ColorType::Rgba || header.bit_depth != png::BitDepth::Eight {
        return Err(StorageError::InvalidImage);
    }
    let mut reader = decoder.read_info()?;
    if reader.output_buffer_size() != Some(size) || reader.info().animation_control.is_some() {
        return Err(StorageError::InvalidImage);
    }
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(size)?;
    pixels.resize(size, 0);
    reader.next_frame(&mut pixels)?;
    reader.finish()?;
    Ok(RgbaImage::new(width, height, pixels)?)
}

pub(crate) fn encode_png(image: &RgbaImage, limit: usize) -> Result<Vec<u8>, StorageError> {
    rgba_size(
        image.width(),
        image.height(),
        MAX_IMAGE_SIDE,
        MAX_PIXELS_BYTES,
    )?;
    let mut output = PngOutput {
        bytes: Zeroizing::new(Vec::new()),
        limit,
        exceeded: false,
    };
    let result = (|| -> Result<(), png::EncodingError> {
        let mut encoder = png::Encoder::new(&mut output, image.width(), image.height());
        encoder.set_color(png::ColorType::Rgba);
        let mut writer = encoder.write_header()?;
        let mut stream = writer.stream_writer()?;
        stream.write_all(image.rgba())?;
        stream.finish()?;
        writer.finish()
    })();
    if output.exceeded {
        return Err(StorageError::ImageExceedsLimit);
    }
    result?;
    Ok(std::mem::take(&mut *output.bytes))
}

pub(crate) fn rgba_size(
    width: u32,
    height: u32,
    max_side: u32,
    max_pixels_bytes: usize,
) -> Result<usize, StorageError> {
    let size = u64::from(width) * u64::from(height);
    if width > max_side || height > max_side || size > max_pixels_bytes as u64 / 4 {
        return Err(StorageError::ImageExceedsLimit);
    }
    usize::try_from(size * 4).map_err(|_| StorageError::ImageExceedsLimit)
}

struct PngOutput {
    bytes: Zeroizing<Vec<u8>>,
    limit: usize,
    exceeded: bool,
}

impl Write for PngOutput {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.exceeded || buffer.len() > self.limit - self.bytes.len() {
            self.exceeded = true;
            return Err(io::Error::other("PNG exceeds encoded size limit"));
        }
        self.bytes
            .try_reserve(buffer.len())
            .map_err(io::Error::other)?;
        self.bytes.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
