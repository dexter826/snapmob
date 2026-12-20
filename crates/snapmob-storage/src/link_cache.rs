use std::{
    collections::HashMap,
    fs::{self, File},
    io,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use lru::LruCache;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use snapmob_core::domain::RgbaImage;

use crate::{
    StorageError,
    blobs::{decode_png, encode_png, read_bounded_file},
    write_atomic,
};

const FAVICON_SIDE: u32 = 32;
const MAX_FAVICON_BYTES: usize = 16 * 1024;
const MAX_FAVICON_PIXELS_BYTES: usize = (FAVICON_SIDE as usize) * (FAVICON_SIDE as usize) * 4;
const FAVICON_CACHE_ENTRIES: NonZeroUsize = NonZeroUsize::new(128).expect("nonzero cache capacity");
const MAX_DISK_FAVICON_FILES: usize = 256;
const MAX_DISK_FAVICON_BYTES: u64 = 4 * 1024 * 1024;

const MAX_PAGE_JSON_BYTES: usize = 4 * 1024;
const MAX_OG_WIDTH: u32 = 640;
const MAX_OG_HEIGHT: u32 = 360;
const MAX_OG_BYTES: usize = 1024 * 1024;
const MAX_OG_PIXELS_BYTES: usize = (MAX_OG_WIDTH as usize) * (MAX_OG_HEIGHT as usize) * 4;
const PAGE_CACHE_ENTRIES: NonZeroUsize = NonZeroUsize::new(64).expect("nonzero cache capacity");
const MAX_DISK_PAGE_SETS: usize = 128;
const MAX_DISK_PAGE_BYTES: u64 = 32 * 1024 * 1024;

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

struct CacheState {
    generation: u64,
    favicons: LruCache<[u8; 32], RgbaImage>,
    pages: LruCache<[u8; 32], Arc<CachedLinkPage>>,
}

pub struct DiskLinkPreviewCache {
    directory: PathBuf,
    // Lock ordering: always acquire `disk_lock` before `state` when both are needed.
    disk_lock: Mutex<()>,
    state: Mutex<CacheState>,
}

impl DiskLinkPreviewCache {
    #[must_use]
    pub fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            disk_lock: Mutex::new(()),
            state: Mutex::new(CacheState {
                generation: 0,
                favicons: LruCache::new(FAVICON_CACHE_ENTRIES),
                pages: LruCache::new(PAGE_CACHE_ENTRIES),
            }),
        }
    }

    /// Read a cached 32x32 host favicon from memory or disk.
    ///
    /// # Errors
    /// Returns an I/O or bounded PNG decoding error if a cached favicon is unreadable or invalid.
    pub fn read_favicon(&self, host: &str) -> Result<Option<RgbaImage>, StorageError> {
        let hash = hash_key(&host.to_ascii_lowercase());
        let generation = {
            let mut state = self.state.lock();
            if let Some(icon) = state.favicons.get(&hash) {
                return Ok(Some(icon.clone()));
            }
            state.generation
        };
        let file = match File::open(self.favicon_path(&hash)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let bytes = read_bounded_file(file, MAX_FAVICON_BYTES)?;
        let icon = decode_png(&bytes, FAVICON_SIDE, MAX_FAVICON_PIXELS_BYTES)?;
        check_favicon(&icon)?;
        let mut state = self.state.lock();
        if state.generation == generation {
            state.favicons.put(hash, icon.clone());
        }
        Ok(Some(icon))
    }

    /// Write a 32x32 host favicon to disk and update the in-memory cache.
    ///
    /// # Errors
    /// Returns an image validation, PNG encoding, or I/O error.
    pub fn write_favicon(&self, host: &str, icon: &RgbaImage) -> Result<(), StorageError> {
        check_favicon(icon)?;
        let generation = self.state.lock().generation;
        let png = encode_png(icon, MAX_FAVICON_BYTES)?;
        let hash = hash_key(&host.to_ascii_lowercase());
        let stem = hex::encode(hash);

        let _disk_guard = self.disk_lock.lock();
        if self.state.lock().generation != generation {
            return Ok(());
        }
        let dir = self.favicons_dir();
        fs::create_dir_all(&dir)?;
        write_atomic(
            &self.favicon_path(&hash),
            &png,
            atomicwrites::AllowOverwrite,
        )?;
        let _ = prune_favicons_dir(&dir, MAX_DISK_FAVICON_FILES, MAX_DISK_FAVICON_BYTES, &stem);
        let mut state = self.state.lock();
        if state.generation == generation {
            state.favicons.put(hash, icon.clone());
        }
        Ok(())
    }

    /// Read cached page metadata and optional Open Graph preview image from memory or disk.
    ///
    /// # Errors
    /// Returns an I/O, JSON decoding, or bounded PNG decoding error.
    pub fn read_page(&self, url: &str) -> Result<Option<Arc<CachedLinkPage>>, StorageError> {
        let hash = hash_key(url);
        let generation = {
            let mut state = self.state.lock();
            if let Some(page) = state.pages.get(&hash) {
                return Ok(Some(Arc::clone(page)));
            }
            state.generation
        };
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
        let page = Arc::new(CachedLinkPage {
            title: meta.title,
            description: meta.description,
            og_image,
        });
        let mut state = self.state.lock();
        if state.generation == generation {
            state.pages.put(hash, Arc::clone(&page));
        }
        Ok(Some(page))
    }

    /// Persist page metadata and optional Open Graph image to disk and update memory cache.
    ///
    /// # Errors
    /// Returns a size-limit, image validation, serialization, PNG encoding, or I/O error.
    pub fn write_page(&self, url: &str, page: &CachedLinkPage) -> Result<(), StorageError> {
        let generation = self.state.lock().generation;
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
        let stem = hex::encode(hash);

        let _disk_guard = self.disk_lock.lock();
        if self.state.lock().generation != generation {
            return Ok(());
        }
        let dir = self.pages_dir();
        fs::create_dir_all(&dir)?;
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
        let _ = prune_pages_dir(&dir, MAX_DISK_PAGE_SETS, MAX_DISK_PAGE_BYTES, &stem);
        let mut state = self.state.lock();
        if state.generation == generation {
            state.pages.put(hash, Arc::new(page.clone()));
        }
        Ok(())
    }

    /// Clear all cached favicons and pages from memory and disk.
    ///
    /// # Errors
    /// Returns an I/O error if removing cached directories fails.
    pub fn clear(&self) -> Result<(), StorageError> {
        let _disk_guard = self.disk_lock.lock();
        {
            let mut state = self.state.lock();
            state.generation = state.generation.wrapping_add(1);
            state.favicons.clear();
            state.pages.clear();
        }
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

fn prune_favicons_dir(
    dir: &Path,
    max_files: usize,
    max_bytes: u64,
    keep_stem: &str,
) -> io::Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };

    let mut total_count = 0usize;
    let mut total_bytes = 0u64;
    let mut candidates: Vec<(SystemTime, String, PathBuf, u64)> = Vec::new();

    for entry in entries {
        let Ok(entry) = entry else { continue };
        let file_name = entry.file_name();
        let Some(stem) = file_name
            .to_str()
            .and_then(|name| name.strip_suffix(".png"))
        else {
            continue;
        };
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
        total_count += 1;
        total_bytes = total_bytes.saturating_add(len);
        if stem != keep_stem {
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            candidates.push((mtime, stem.to_owned(), entry.path(), len));
        }
    }

    if total_count <= max_files && total_bytes <= max_bytes {
        return Ok(());
    }

    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for (_, _, path, len) in candidates {
        if total_count <= max_files && total_bytes <= max_bytes {
            break;
        }
        match fs::remove_file(&path) {
            Ok(()) => {
                total_count = total_count.saturating_sub(1);
                total_bytes = total_bytes.saturating_sub(len);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                total_count = total_count.saturating_sub(1);
                total_bytes = total_bytes.saturating_sub(len);
            }
            Err(_) => {}
        }
    }
    Ok(())
}

struct PageSetDiskEntry {
    newest_mtime: SystemTime,
    total_bytes: u64,
    paths: Vec<PathBuf>,
}

fn prune_pages_dir(dir: &Path, max_sets: usize, max_bytes: u64, keep_stem: &str) -> io::Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };

    let mut sets: HashMap<String, PageSetDiskEntry> = HashMap::new();
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let file_name = entry.file_name();
        let Some(stem) = file_name.to_str().and_then(|name| {
            name.strip_suffix(".json")
                .or_else(|| name.strip_suffix(".png"))
        }) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let group = sets
            .entry(stem.to_owned())
            .or_insert_with(|| PageSetDiskEntry {
                newest_mtime: mtime,
                total_bytes: 0,
                paths: Vec::new(),
            });
        if mtime > group.newest_mtime {
            group.newest_mtime = mtime;
        }
        group.total_bytes = group.total_bytes.saturating_add(len);
        group.paths.push(entry.path());
    }

    let mut total_sets = sets.len();
    let mut total_bytes: u64 = sets.values().map(|group| group.total_bytes).sum();
    if total_sets <= max_sets && total_bytes <= max_bytes {
        return Ok(());
    }

    let mut candidates: Vec<(SystemTime, String, PageSetDiskEntry)> = sets
        .into_iter()
        .filter(|(stem, _)| stem != keep_stem)
        .map(|(stem, group)| (group.newest_mtime, stem, group))
        .collect();
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    for (_, _, group) in candidates {
        if total_sets <= max_sets && total_bytes <= max_bytes {
            break;
        }
        let mut all_removed = true;
        for path in &group.paths {
            if let Err(error) = fs::remove_file(path)
                && error.kind() != io::ErrorKind::NotFound
            {
                all_removed = false;
            }
        }
        if all_removed {
            total_sets = total_sets.saturating_sub(1);
            total_bytes = total_bytes.saturating_sub(group.total_bytes);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::{prune_favicons_dir, prune_pages_dir};

    #[test]
    fn prune_helpers_enforce_byte_budgets_while_preserving_keep_stem() {
        let root = TempDir::new().expect("temp dir");
        let fav_dir = root.path().join("favicons");
        fs::create_dir_all(&fav_dir).expect("create favicons dir");
        for i in 0..5 {
            fs::write(fav_dir.join(format!("item{i}.png")), vec![0u8; 100]).expect("write favicon");
        }
        prune_favicons_dir(&fav_dir, 10, 250, "item0").expect("prune favicons");
        let remaining: Vec<_> = fs::read_dir(&fav_dir)
            .expect("read favicons dir")
            .filter_map(Result::ok)
            .collect();
        assert_eq!(remaining.len(), 2);
        assert!(fav_dir.join("item0.png").exists());

        let pages_dir = root.path().join("pages");
        fs::create_dir_all(&pages_dir).expect("create pages dir");
        for i in 0..4 {
            fs::write(pages_dir.join(format!("page{i}.json")), vec![0u8; 50]).expect("write json");
            fs::write(pages_dir.join(format!("page{i}.png")), vec![0u8; 150]).expect("write png");
        }
        prune_pages_dir(&pages_dir, 10, 400, "page0").expect("prune pages");
        let remaining_pages: Vec<_> = fs::read_dir(&pages_dir)
            .expect("read pages dir")
            .filter_map(Result::ok)
            .collect();
        // 2 sets * 2 files = 4 files (400 bytes total).
        assert_eq!(remaining_pages.len(), 4);
        assert!(pages_dir.join("page0.json").exists());
        assert!(pages_dir.join("page0.png").exists());
    }
}
