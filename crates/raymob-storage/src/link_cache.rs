use std::{
    fs::{self, File},
    io,
    num::NonZeroUsize,
    path::{Path, PathBuf},
};

use lru::LruCache;
use parking_lot::Mutex;
use raymob_core::domain::RgbaImage;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    StorageError,
    blobs::{decode_png, encode_png, read_bounded_file},
    write_atomic,
};

const FAVICON_SIDE: u32 = 32;
const MAX_FAVICON_BYTES: usize = 16 * 1024;
const MAX_FAVICON_PIXELS_BYTES: usize = (FAVICON_SIDE as usize) * (FAVICON_SIDE as usize) * 4;
const FAVICON_CACHE_ENTRIES: NonZeroUsize = NonZeroUsize::new(128).expect("nonzero cache capacity");

const MAX_PAGE_JSON_BYTES: usize = 4 * 1024;
const MAX_OG_WIDTH: u32 = 640;
const MAX_OG_HEIGHT: u32 = 360;
const MAX_OG_BYTES: usize = 512 * 1024;
const MAX_OG_PIXELS_BYTES: usize = (MAX_OG_WIDTH as usize) * (MAX_OG_HEIGHT as usize) * 4;
const PAGE_CACHE_ENTRIES: NonZeroUsize = NonZeroUsize::new(64).expect("nonzero cache capacity");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedLinkPage {
    pub title: Option<String>,
    pub description: Option<String>,
    pub og_image: Option<RgbaImage>,
}

#[derive(Serialize, Deserialize)]
struct PageMetaJson {
    title: Option<String>,
    description: Option<String>,
    has_image: bool,
}

pub struct DiskLinkPreviewCache {
    directory: PathBuf,
    favicons: Mutex<LruCache<[u8; 32], RgbaImage>>,
    pages: Mutex<LruCache<[u8; 32], CachedLinkPage>>,
}

impl DiskLinkPreviewCache {
    #[must_use]
    pub fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            favicons: Mutex::new(LruCache::new(FAVICON_CACHE_ENTRIES)),
            pages: Mutex::new(LruCache::new(PAGE_CACHE_ENTRIES)),
        }
    }

    /// Read a cached 32x32 host favicon from memory or disk.
    ///
    /// # Errors
    /// Returns an I/O or bounded PNG decoding error if a cached favicon is unreadable or invalid.
    pub fn read_favicon(&self, host: &str) -> Result<Option<RgbaImage>, StorageError> {
        let hash = hash_key(&host.to_ascii_lowercase());
        if let Some(icon) = self.favicons.lock().get(&hash) {
            return Ok(Some(icon.clone()));
        }
        let file = match File::open(self.favicon_path(&hash)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let bytes = read_bounded_file(file, MAX_FAVICON_BYTES)?;
        let icon = decode_png(&bytes, FAVICON_SIDE, MAX_FAVICON_PIXELS_BYTES)?;
        check_favicon(&icon)?;
        self.favicons.lock().put(hash, icon.clone());
        Ok(Some(icon))
    }

    /// Write a 32x32 host favicon to disk and update the in-memory cache.
    ///
    /// # Errors
    /// Returns an image validation, PNG encoding, or I/O error.
    pub fn write_favicon(&self, host: &str, icon: &RgbaImage) -> Result<(), StorageError> {
        check_favicon(icon)?;
        let png = encode_png(icon, MAX_FAVICON_BYTES)?;
        let hash = hash_key(&host.to_ascii_lowercase());
        fs::create_dir_all(self.favicons_dir())?;
        write_atomic(
            &self.favicon_path(&hash),
            &png,
            atomicwrites::AllowOverwrite,
        )?;
        self.favicons.lock().put(hash, icon.clone());
        Ok(())
    }

    /// Read cached page metadata and optional Open Graph preview image from memory or disk.
    ///
    /// # Errors
    /// Returns an I/O, JSON decoding, or bounded PNG decoding error.
    pub fn read_page(&self, url: &str) -> Result<Option<CachedLinkPage>, StorageError> {
        let hash = hash_key(url);
        if let Some(page) = self.pages.lock().get(&hash) {
            return Ok(Some(page.clone()));
        }
        let file = match File::open(self.page_meta_path(&hash)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let bytes = read_bounded_file(file, MAX_PAGE_JSON_BYTES).map_err(|error| match error {
            StorageError::ImageExceedsLimit => StorageError::RecordTooLarge,
            other => other,
        })?;
        let meta: PageMetaJson = serde_json::from_slice(&bytes)?;
        let og_image = if meta.has_image {
            match File::open(self.page_image_path(&hash)) {
                Ok(img_file) => {
                    let img_bytes = read_bounded_file(img_file, MAX_OG_BYTES)?;
                    let img = decode_png(&img_bytes, MAX_OG_WIDTH, MAX_OG_PIXELS_BYTES)?;
                    check_og_image(&img)?;
                    Some(img)
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            }
        } else {
            None
        };
        let page = CachedLinkPage {
            title: meta.title,
            description: meta.description,
            og_image,
        };
        self.pages.lock().put(hash, page.clone());
        Ok(Some(page))
    }

    /// Persist page metadata and optional Open Graph image to disk and update memory cache.
    ///
    /// # Errors
    /// Returns a size-limit, image validation, serialization, PNG encoding, or I/O error.
    pub fn write_page(&self, url: &str, page: &CachedLinkPage) -> Result<(), StorageError> {
        let meta = PageMetaJson {
            title: page.title.clone(),
            description: page.description.clone(),
            has_image: page.og_image.is_some(),
        };
        let json = serde_json::to_vec(&meta)?;
        if json.len() > MAX_PAGE_JSON_BYTES {
            return Err(StorageError::RecordTooLarge);
        }
        let encoded_image = match &page.og_image {
            Some(image) => {
                check_og_image(image)?;
                Some(encode_png(image, MAX_OG_BYTES)?)
            }
            None => None,
        };
        let hash = hash_key(url);
        fs::create_dir_all(self.pages_dir())?;
        let image_path = self.page_image_path(&hash);
        if let Some(png) = encoded_image {
            write_atomic(&image_path, &png, atomicwrites::AllowOverwrite)?;
        } else if let Err(error) = fs::remove_file(&image_path)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error.into());
        }
        write_atomic(
            &self.page_meta_path(&hash),
            &json,
            atomicwrites::AllowOverwrite,
        )?;
        self.pages.lock().put(hash, page.clone());
        Ok(())
    }

    /// Clear all cached favicons and pages from memory and disk.
    ///
    /// # Errors
    /// Returns an I/O error if removing cached directories fails.
    pub fn clear(&self) -> Result<(), StorageError> {
        self.favicons.lock().clear();
        self.pages.lock().clear();
        remove_dir_if_present(&self.favicons_dir())?;
        remove_dir_if_present(&self.pages_dir())?;
        Ok(())
    }

    fn favicons_dir(&self) -> PathBuf {
        self.directory.join("favicons")
    }

    fn pages_dir(&self) -> PathBuf {
        self.directory.join("pages")
    }

    fn favicon_path(&self, hash: &[u8; 32]) -> PathBuf {
        self.favicons_dir()
            .join(format!("{}.png", hex::encode(hash)))
    }

    fn page_meta_path(&self, hash: &[u8; 32]) -> PathBuf {
        self.pages_dir().join(format!("{}.json", hex::encode(hash)))
    }

    fn page_image_path(&self, hash: &[u8; 32]) -> PathBuf {
        self.pages_dir().join(format!("{}.png", hex::encode(hash)))
    }
}

fn hash_key(key: &str) -> [u8; 32] {
    Sha256::digest(key.as_bytes()).into()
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

fn remove_dir_if_present(path: &Path) -> Result<(), StorageError> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}
