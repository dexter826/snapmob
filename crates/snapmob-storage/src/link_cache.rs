use std::{
    fs::{self, File},
    io,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::Arc,
};

use lru::LruCache;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use snapmob_core::{
    domain::RgbaImage,
    ports::{CachedLinkPage, LinkPreviewCache},
};
use zeroize::Zeroizing;

use crate::{
    CryptoBox, StorageError,
    cache_prune::prune_enc_dir,
    crypto::{
        ENCRYPTION_OVERHEAD, MAC_DOMAIN_LINK_FAVICON, MAC_DOMAIN_LINK_PAGE, link_favicon_aad,
        link_page_aad,
    },
    fs_util::{
        BoundedZeroizingWriter, local_metadata, read_bounded_file, remove_dir_if_present,
        write_atomic,
    },
    image_codec::{decode_png, encode_png},
};

const FAVICON_SIDE: u32 = 32;
const MAX_FAVICON_BYTES: usize = 16 * 1024;
const MAX_FAVICON_PIXELS_BYTES: usize = (FAVICON_SIDE as usize) * (FAVICON_SIDE as usize) * 4;
const FAVICON_CACHE_ENTRIES: NonZeroUsize = NonZeroUsize::new(128).expect("nonzero cache capacity");
const MAX_DISK_FAVICON_FILES: usize = 256;
const MAX_DISK_FAVICON_BYTES: u64 = 4 * 1024 * 1024;

const PAGE_ENVELOPE_VERSION: u8 = 1;
const PAGE_ENVELOPE_HEADER_BYTES: usize = 1 + 4 + 4;
const MAX_PAGE_JSON_BYTES: usize = 4 * 1024;
const MAX_OG_WIDTH: u32 = 640;
const MAX_OG_HEIGHT: u32 = 360;
const MAX_OG_BYTES: usize = 1024 * 1024;
const MAX_OG_PIXELS_BYTES: usize = (MAX_OG_WIDTH as usize) * (MAX_OG_HEIGHT as usize) * 4;
const MAX_PAGE_ENVELOPE_BYTES: usize =
    PAGE_ENVELOPE_HEADER_BYTES + MAX_PAGE_JSON_BYTES + MAX_OG_BYTES;
const PAGE_CACHE_ENTRIES: NonZeroUsize = NonZeroUsize::new(64).expect("nonzero cache capacity");
const MAX_DISK_PAGE_FILES: usize = 128;
const MAX_DISK_PAGE_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct PageMetaJson {
    title: Option<String>,
    description: Option<String>,
}

struct CacheState {
    clear_generation: u64,
    read_generation: u64,
    favicons: LruCache<[u8; 32], RgbaImage>,
    pages: LruCache<[u8; 32], Arc<CachedLinkPage>>,
}

pub struct DiskLinkPreviewCache {
    directory: PathBuf,
    crypto: Arc<CryptoBox>,
    // Lock ordering: always acquire `disk_lock` before `state` when both are needed.
    disk_lock: RwLock<()>,
    state: Mutex<CacheState>,
}

impl DiskLinkPreviewCache {
    #[must_use]
    pub fn new(directory: PathBuf, crypto: Arc<CryptoBox>) -> Self {
        purge_legacy_plaintext_dirs(&directory);
        Self {
            directory,
            crypto,
            disk_lock: RwLock::new(()),
            state: Mutex::new(CacheState {
                clear_generation: 0,
                read_generation: 0,
                favicons: LruCache::new(FAVICON_CACHE_ENTRIES),
                pages: LruCache::new(PAGE_CACHE_ENTRIES),
            }),
        }
    }

    fn favicons_dir(&self) -> PathBuf {
        self.directory.join("v2").join("favicons")
    }

    fn pages_dir(&self) -> PathBuf {
        self.directory.join("v2").join("pages")
    }

    fn favicon_path(&self, stem: &str) -> PathBuf {
        self.favicons_dir().join(format!("{stem}.enc"))
    }

    fn page_path(&self, stem: &str) -> PathBuf {
        self.pages_dir().join(format!("{stem}.enc"))
    }
}

impl LinkPreviewCache for DiskLinkPreviewCache {
    type Error = StorageError;

    fn read_favicon(&self, host: &str) -> Result<Option<RgbaImage>, StorageError> {
        let hash = self.crypto.keyed_mac(
            MAC_DOMAIN_LINK_FAVICON,
            host.to_ascii_lowercase().as_bytes(),
        );
        let read_generation = {
            let mut state = self.state.lock();
            if let Some(icon) = state.favicons.get(&hash) {
                return Ok(Some(icon.clone()));
            }
            state.read_generation
        };
        let stem = hex::encode(hash);
        let bytes = {
            let _disk_guard = self.disk_lock.read();
            let file = match File::open(self.favicon_path(&stem)) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            read_bounded_file(file, MAX_FAVICON_BYTES + ENCRYPTION_OVERHEAD)?
        };
        let png = self
            .crypto
            .decrypt_owned(link_favicon_aad(&stem).as_bytes(), bytes)?;
        let icon = decode_png(&png, FAVICON_SIDE, MAX_FAVICON_PIXELS_BYTES)?;
        check_favicon(&icon)?;
        let mut state = self.state.lock();
        if state.read_generation == read_generation {
            state.favicons.put(hash, icon.clone());
        }
        Ok(Some(icon))
    }

    fn write_favicon(&self, host: &str, icon: &RgbaImage) -> Result<(), StorageError> {
        check_favicon(icon)?;
        let clear_generation = self.state.lock().clear_generation;
        let png = encode_png(icon, MAX_FAVICON_BYTES)?;
        let hash = self.crypto.keyed_mac(
            MAC_DOMAIN_LINK_FAVICON,
            host.to_ascii_lowercase().as_bytes(),
        );
        let stem = hex::encode(hash);
        let ciphertext = self
            .crypto
            .encrypt(link_favicon_aad(&stem).as_bytes(), &png)?;

        let _disk_guard = self.disk_lock.write();
        if self.state.lock().clear_generation != clear_generation {
            return Ok(());
        }
        let dir = self.favicons_dir();
        fs::create_dir_all(&dir)?;
        write_atomic(
            &self.favicon_path(&stem),
            &ciphertext,
            atomicwrites::AllowOverwrite,
        )?;
        if let Err(error) =
            prune_enc_dir(&dir, MAX_DISK_FAVICON_FILES, MAX_DISK_FAVICON_BYTES, &stem)
        {
            tracing::warn!(error = %error, "failed to prune encrypted link favicon cache");
        }
        let mut state = self.state.lock();
        if state.clear_generation == clear_generation {
            state.read_generation = state.read_generation.wrapping_add(1);
            state.favicons.put(hash, icon.clone());
        }
        Ok(())
    }

    fn read_page(&self, url: &str) -> Result<Option<Arc<CachedLinkPage>>, StorageError> {
        let hash = self.crypto.keyed_mac(MAC_DOMAIN_LINK_PAGE, url.as_bytes());
        let read_generation = {
            let mut state = self.state.lock();
            if let Some(page) = state.pages.get(&hash) {
                return Ok(Some(Arc::clone(page)));
            }
            state.read_generation
        };
        let stem = hex::encode(hash);
        let bytes = {
            let _disk_guard = self.disk_lock.read();
            let file = match File::open(self.page_path(&stem)) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            read_bounded_file(file, MAX_PAGE_ENVELOPE_BYTES + ENCRYPTION_OVERHEAD)?
        };
        let plain = self
            .crypto
            .decrypt_owned(link_page_aad(&stem).as_bytes(), bytes)?;
        let page = Arc::new(decode_page_envelope(&plain)?);
        let mut state = self.state.lock();
        if state.read_generation == read_generation {
            state.pages.put(hash, Arc::clone(&page));
        }
        Ok(Some(page))
    }

    fn write_page(&self, url: &str, page: &CachedLinkPage) -> Result<(), StorageError> {
        let clear_generation = self.state.lock().clear_generation;
        let envelope = encode_page_envelope(page)?;
        let hash = self.crypto.keyed_mac(MAC_DOMAIN_LINK_PAGE, url.as_bytes());
        let stem = hex::encode(hash);
        let ciphertext = self
            .crypto
            .encrypt(link_page_aad(&stem).as_bytes(), &envelope)?;

        let _disk_guard = self.disk_lock.write();
        if self.state.lock().clear_generation != clear_generation {
            return Ok(());
        }
        let dir = self.pages_dir();
        fs::create_dir_all(&dir)?;
        write_atomic(
            &self.page_path(&stem),
            &ciphertext,
            atomicwrites::AllowOverwrite,
        )?;
        if let Err(error) = prune_enc_dir(&dir, MAX_DISK_PAGE_FILES, MAX_DISK_PAGE_BYTES, &stem) {
            tracing::warn!(error = %error, "failed to prune encrypted link page cache");
        }
        let mut state = self.state.lock();
        if state.clear_generation == clear_generation {
            state.read_generation = state.read_generation.wrapping_add(1);
            state.pages.put(hash, Arc::new(page.clone()));
        }
        Ok(())
    }

    fn clear(&self) -> Result<(), StorageError> {
        let _disk_guard = self.disk_lock.write();
        {
            let mut state = self.state.lock();
            state.clear_generation = state.clear_generation.wrapping_add(1);
            state.read_generation = state.read_generation.wrapping_add(1);
            state.favicons.clear();
            state.pages.clear();
        }
        let mut first_err: Option<StorageError> = None;
        for dir in [self.favicons_dir(), self.pages_dir()] {
            if let Err(error) = remove_dir_if_present(&dir)
                && first_err.is_none()
            {
                first_err = Some(error);
            }
        }
        if let Some(error) = first_err {
            return Err(error);
        }
        Ok(())
    }
}

fn encode_page_envelope(page: &CachedLinkPage) -> Result<Zeroizing<Vec<u8>>, StorageError> {
    let meta = PageMetaJson {
        title: page.title.clone(),
        description: page.description.clone(),
    };
    let mut json_writer = BoundedZeroizingWriter::with_capacity_hint(
        MAX_PAGE_JSON_BYTES,
        256.min(MAX_PAGE_JSON_BYTES),
    )?;
    let json_result = serde_json::to_writer(&mut json_writer, &meta);
    if json_writer.exceeded() {
        return Err(StorageError::RecordTooLarge);
    }
    if let Some(err) = json_writer.take_allocation_error() {
        return Err(StorageError::Allocation(err));
    }
    json_result?;
    let meta_json = json_writer.into_inner();

    let encoded_png = match &page.og_image {
        Some(image) => {
            check_og_image(image)?;
            Some(encode_png(image, MAX_OG_BYTES)?)
        }
        None => None,
    };
    let png_slice = encoded_png.as_deref().map_or(&[][..], Vec::as_slice);
    let meta_len = u32::try_from(meta_json.len()).map_err(|_| StorageError::RecordTooLarge)?;
    let png_len = u32::try_from(png_slice.len()).map_err(|_| StorageError::ImageExceedsLimit)?;
    let total_len = PAGE_ENVELOPE_HEADER_BYTES
        .checked_add(meta_json.len())
        .and_then(|len| len.checked_add(png_slice.len()))
        .ok_or(StorageError::RecordTooLarge)?;

    let mut envelope = Zeroizing::new(Vec::new());
    envelope.try_reserve_exact(total_len)?;
    envelope.push(PAGE_ENVELOPE_VERSION);
    envelope.extend_from_slice(&meta_len.to_le_bytes());
    envelope.extend_from_slice(&meta_json);
    envelope.extend_from_slice(&png_len.to_le_bytes());
    envelope.extend_from_slice(png_slice);
    Ok(envelope)
}

fn decode_page_envelope(bytes: &[u8]) -> Result<CachedLinkPage, StorageError> {
    if bytes.len() < PAGE_ENVELOPE_HEADER_BYTES || bytes[0] != PAGE_ENVELOPE_VERSION {
        return Err(StorageError::InvalidRow);
    }
    let meta_len = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]) as usize;
    if meta_len > MAX_PAGE_JSON_BYTES {
        return Err(StorageError::RecordTooLarge);
    }
    let meta_end = 5usize
        .checked_add(meta_len)
        .ok_or(StorageError::InvalidRow)?;
    let png_len_end = meta_end.checked_add(4).ok_or(StorageError::InvalidRow)?;
    if png_len_end > bytes.len() {
        return Err(StorageError::InvalidRow);
    }
    let png_len = u32::from_le_bytes([
        bytes[meta_end],
        bytes[meta_end + 1],
        bytes[meta_end + 2],
        bytes[meta_end + 3],
    ]) as usize;
    if png_len > MAX_OG_BYTES {
        return Err(StorageError::ImageExceedsLimit);
    }
    let total_end = png_len_end
        .checked_add(png_len)
        .ok_or(StorageError::InvalidRow)?;
    if total_end != bytes.len() {
        return Err(StorageError::InvalidRow);
    }
    let meta: PageMetaJson = serde_json::from_slice(&bytes[5..meta_end])?;
    let og_image = if png_len > 0 {
        let img = decode_png(
            &bytes[png_len_end..total_end],
            MAX_OG_WIDTH,
            MAX_OG_PIXELS_BYTES,
        )?;
        check_og_image(&img)?;
        Some(img)
    } else {
        None
    };
    Ok(CachedLinkPage {
        title: meta.title,
        description: meta.description,
        og_image,
    })
}

fn check_favicon(icon: &RgbaImage) -> Result<(), StorageError> {
    if (icon.width(), icon.height()) == (FAVICON_SIDE, FAVICON_SIDE) {
        Ok(())
    } else {
        Err(StorageError::InvalidImage)
    }
}

fn check_og_image(image: &RgbaImage) -> Result<(), StorageError> {
    if image.width() <= MAX_OG_WIDTH && image.height() <= MAX_OG_HEIGHT {
        Ok(())
    } else {
        Err(StorageError::ImageExceedsLimit)
    }
}

fn purge_legacy_plaintext_dirs(directory: &Path) {
    match local_metadata(directory) {
        Ok(Some(meta)) if meta.is_dir() => {}
        Ok(_) => return,
        Err(error) => {
            tracing::warn!(
                error = %error,
                "skipped unsafe link cache root during legacy plaintext cleanup"
            );
            return;
        }
    }
    for legacy_name in ["favicons", "pages"] {
        let legacy_dir = directory.join(legacy_name);
        match local_metadata(&legacy_dir) {
            Ok(Some(meta)) if meta.is_dir() => {
                if let Err(error) = remove_dir_if_present(&legacy_dir) {
                    tracing::warn!(error = %error, "failed to purge legacy plaintext link cache directory");
                }
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(error = %error, "skipped unsafe legacy link cache directory during cleanup");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use snapmob_core::ports::CachedLinkPage;

    use super::{
        MAX_OG_BYTES, MAX_PAGE_JSON_BYTES, PAGE_ENVELOPE_VERSION, decode_page_envelope,
        encode_page_envelope,
    };
    use crate::StorageError;

    #[test]
    fn decode_page_envelope_rejects_malformed_inputs() {
        // Header shorter than 9 bytes.
        assert!(matches!(
            decode_page_envelope(&[]),
            Err(StorageError::InvalidRow)
        ));
        assert!(matches!(
            decode_page_envelope(&[PAGE_ENVELOPE_VERSION, 0, 0, 0, 0, 0, 0, 0]),
            Err(StorageError::InvalidRow)
        ));

        let valid = CachedLinkPage {
            title: Some("Title".to_owned()),
            description: Some("Desc".to_owned()),
            og_image: None,
        };
        let encoded = encode_page_envelope(&valid).expect("encode valid");
        assert_eq!(decode_page_envelope(&encoded).expect("decode valid"), valid);

        // Bad version byte.
        let mut bad_version = encoded.to_vec();
        bad_version[0] = PAGE_ENVELOPE_VERSION + 1;
        assert!(matches!(
            decode_page_envelope(&bad_version),
            Err(StorageError::InvalidRow)
        ));

        // meta_len > MAX_PAGE_JSON_BYTES.
        let mut huge_meta = Vec::new();
        huge_meta.push(PAGE_ENVELOPE_VERSION);
        let over_meta = u32::try_from(MAX_PAGE_JSON_BYTES + 1).expect("fits u32");
        huge_meta.extend_from_slice(&over_meta.to_le_bytes());
        huge_meta.extend_from_slice(&0u32.to_le_bytes());
        assert!(matches!(
            decode_page_envelope(&huge_meta),
            Err(StorageError::RecordTooLarge)
        ));

        // png_len > MAX_OG_BYTES.
        let mut huge_png = Vec::new();
        huge_png.push(PAGE_ENVELOPE_VERSION);
        huge_png.extend_from_slice(&2u32.to_le_bytes());
        huge_png.extend_from_slice(b"{}");
        let over_png = u32::try_from(MAX_OG_BYTES + 1).expect("fits u32");
        huge_png.extend_from_slice(&over_png.to_le_bytes());
        assert!(matches!(
            decode_page_envelope(&huge_png),
            Err(StorageError::ImageExceedsLimit)
        ));

        // Truncated payload (declared length exceeds remaining bytes).
        assert!(matches!(
            decode_page_envelope(&encoded[..encoded.len() - 1]),
            Err(StorageError::InvalidRow)
        ));
        let mut truncated_meta = Vec::new();
        truncated_meta.push(PAGE_ENVELOPE_VERSION);
        truncated_meta.extend_from_slice(&50u32.to_le_bytes());
        truncated_meta.extend_from_slice(b"{}");
        truncated_meta.extend_from_slice(&0u32.to_le_bytes());
        assert!(matches!(
            decode_page_envelope(&truncated_meta),
            Err(StorageError::InvalidRow)
        ));

        // Trailing bytes past declared payload.
        let mut trailing = encoded.to_vec();
        trailing.push(0x99);
        assert!(matches!(
            decode_page_envelope(&trailing),
            Err(StorageError::InvalidRow)
        ));
    }
}
