use std::{
    fs::{self, File},
    io,
    num::NonZeroUsize,
    path::PathBuf,
};

use lru::LruCache;
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use snapmob_core::{domain::RgbaImage, ports::IconCache};

use crate::{
    StorageError,
    blobs::{decode_png, encode_png, read_bounded_file},
    write_atomic,
};

const ICON_SIDE: u32 = 32;
const MAX_ICON_BYTES: usize = 8 * 1024;
const CACHE_ENTRIES: NonZeroUsize = NonZeroUsize::new(64).expect("nonzero cache capacity");

pub struct DiskIconCache {
    directory: PathBuf,
    icons: Mutex<LruCache<[u8; 32], RgbaImage>>,
}

impl DiskIconCache {
    #[must_use]
    pub fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            icons: Mutex::new(LruCache::new(CACHE_ENTRIES)),
        }
    }

    fn path(&self, hash: &[u8; 32]) -> PathBuf {
        self.directory.join(format!("{}.png", hex::encode(hash)))
    }
}

impl IconCache for DiskIconCache {
    type Error = StorageError;

    fn read(&self, key: &str) -> Result<Option<RgbaImage>, Self::Error> {
        let hash = Sha256::digest(key.as_bytes()).into();
        if let Some(icon) = self.icons.lock().get(&hash) {
            return Ok(Some(icon.clone()));
        }
        let file = match File::open(self.path(&hash)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let bytes = read_bounded_file(file, MAX_ICON_BYTES)?;
        let icon = decode_png(&bytes, ICON_SIDE, 32 * 32 * 4)?;
        check_icon(&icon)?;
        self.icons.lock().put(hash, icon.clone());
        Ok(Some(icon))
    }

    fn write(&mut self, key: &str, icon: &RgbaImage) -> Result<(), Self::Error> {
        check_icon(icon)?;
        let png = encode_png(icon, MAX_ICON_BYTES)?;
        let hash = Sha256::digest(key.as_bytes()).into();
        fs::create_dir_all(&self.directory)?;
        write_atomic(&self.path(&hash), &png, atomicwrites::AllowOverwrite)?;
        self.icons.get_mut().put(hash, icon.clone());
        Ok(())
    }

    fn clear(&mut self) -> Result<(), Self::Error> {
        self.icons.get_mut().clear();
        match fs::remove_dir_all(&self.directory) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

fn check_icon(icon: &RgbaImage) -> Result<(), StorageError> {
    if (icon.width(), icon.height()) == (ICON_SIDE, ICON_SIDE) {
        Ok(())
    } else {
        Err(StorageError::InvalidImage)
    }
}
