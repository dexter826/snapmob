use std::{
    collections::TryReserveError,
    fs::{self, File, Metadata},
    io::{self, Read, Write},
    path::Path,
};

use atomicwrites::{OverwriteBehavior, move_atomic, replace_atomic};
use zeroize::Zeroizing;

use crate::StorageError;

pub(crate) const SNAPMOB_TMP_PREFIX: &str = ".snapmob-tmp-";

pub(crate) fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub(crate) fn write_atomic(
    path: &Path,
    bytes: &[u8],
    behavior: OverwriteBehavior,
) -> io::Result<()> {
    let mut temp = tempfile::Builder::new()
        .prefix(SNAPMOB_TMP_PREFIX)
        .tempfile_in(parent_dir(path))?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    let temp = temp.into_temp_path();
    match behavior {
        OverwriteBehavior::DisallowOverwrite => move_atomic(&temp, path),
        OverwriteBehavior::AllowOverwrite => replace_atomic(&temp, path),
    }
}

pub(crate) fn read_bounded_file(file: File, limit: usize) -> Result<Vec<u8>, StorageError> {
    let len = file.metadata()?.len();
    if len > limit as u64 {
        return Err(StorageError::FileTooLarge);
    }
    let len = usize::try_from(len).map_err(|_| StorageError::FileTooLarge)?;
    let reserve = len.checked_add(1).ok_or(StorageError::FileTooLarge)?;
    let take_limit = (len as u64)
        .checked_add(1)
        .ok_or(StorageError::FileTooLarge)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(reserve)?;
    file.take(take_limit).read_to_end(&mut bytes)?;
    if bytes.len() != len {
        return Err(io::Error::other("file length changed during read").into());
    }
    Ok(bytes)
}

pub(crate) fn remove_dir_if_present(path: &Path) -> Result<(), StorageError> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn local_metadata(path: &Path) -> Result<Option<Metadata>, StorageError> {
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
        return Err(StorageError::InvalidRecoveryLayout(
            "a storage path redirects to another location",
        ));
    }
    Ok(Some(metadata))
}

/// A bounded `Write` sink whose capacity never exceeds `limit` and whose heap allocations
/// are zeroized before being freed on both growth and drop.
pub(crate) struct BoundedZeroizingWriter {
    bytes: Zeroizing<Vec<u8>>,
    limit: usize,
    exceeded: bool,
    allocation_error: Option<TryReserveError>,
}

impl BoundedZeroizingWriter {
    pub(crate) fn with_capacity_hint(
        limit: usize,
        capacity_hint: usize,
    ) -> Result<Self, StorageError> {
        let mut bytes = Zeroizing::new(Vec::new());
        let initial = capacity_hint.min(limit);
        if initial > 0 {
            bytes.try_reserve_exact(initial)?;
        }
        Ok(Self {
            bytes,
            limit,
            exceeded: false,
            allocation_error: None,
        })
    }

    pub(crate) const fn exceeded(&self) -> bool {
        self.exceeded
    }

    pub(crate) fn take_allocation_error(&mut self) -> Option<TryReserveError> {
        self.allocation_error.take()
    }

    pub(crate) fn into_inner(self) -> Zeroizing<Vec<u8>> {
        self.bytes
    }

    fn grow_zeroizing(&mut self, needed: usize) -> Result<(), TryReserveError> {
        let target = self
            .bytes
            .capacity()
            .saturating_mul(2)
            .max(needed)
            .max(256)
            .min(self.limit);
        let mut next = Zeroizing::new(Vec::new());
        next.try_reserve_exact(target)?;
        next.extend_from_slice(&self.bytes);
        // Assigning `next` drops the previous `Zeroizing<Vec<u8>>`, zeroizing it before free.
        self.bytes = next;
        Ok(())
    }
}

impl Write for BoundedZeroizingWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.exceeded || self.allocation_error.is_some() {
            return Err(io::Error::other("bounded writer already failed"));
        }
        let len = self.bytes.len();
        if buffer.len() > self.limit - len {
            self.exceeded = true;
            return Err(io::Error::other("output exceeds size limit"));
        }
        let needed = len + buffer.len();
        if needed > self.bytes.capacity()
            && let Err(err) = self.grow_zeroizing(needed)
        {
            self.allocation_error = Some(err);
            return Err(io::Error::other("buffer allocation failed"));
        }
        self.bytes.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs::{self, File},
        io::Write,
    };

    use tempfile::TempDir;

    use super::{BoundedZeroizingWriter, read_bounded_file};
    use crate::StorageError;

    #[test]
    fn bounded_zeroizing_writer_enforces_exact_limit_and_caps_capacity() {
        let mut writer = BoundedZeroizingWriter::with_capacity_hint(300, 16).expect("init");
        assert!(writer.bytes.capacity() <= 300);
        for chunk in [vec![1u8; 100], vec![2u8; 100], vec![3u8; 100]] {
            writer.write_all(&chunk).expect("write within limit");
            assert!(writer.bytes.capacity() <= 300);
        }
        assert!(!writer.exceeded());
        assert!(writer.write_all(&[4u8]).is_err());
        assert!(writer.exceeded());
        assert!(writer.take_allocation_error().is_none());
        let data = writer.into_inner();
        assert_eq!(data.len(), 300);
        assert_eq!(&data[..100], &[1u8; 100]);
        assert_eq!(&data[100..200], &[2u8; 100]);
        assert_eq!(&data[200..300], &[3u8; 100]);
    }

    #[test]
    fn read_bounded_file_returns_file_too_large_above_limit() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("sample.bin");
        fs::write(&path, vec![7u8; 65]).expect("write sample");
        let ok = read_bounded_file(File::open(&path).expect("open"), 65).expect("exact limit");
        assert_eq!(ok.len(), 65);
        assert!(matches!(
            read_bounded_file(File::open(&path).expect("open"), 64),
            Err(StorageError::FileTooLarge)
        ));
    }
}
