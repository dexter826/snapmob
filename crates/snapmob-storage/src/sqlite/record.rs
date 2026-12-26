use std::{
    borrow::Cow,
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use snapmob_core::domain::{
    BlobId, ClipId, ClipPayload, ColorValue, ContentHash, ContentType, EmailAddress, ExeName,
    HttpUrl, SourceAppInfo,
};
use zeroize::Zeroizing;

use crate::{CryptoBox, StorageError, crypto::ENCRYPTION_OVERHEAD};

// The search index is rebuilt in memory from the original payload and encrypted source fields.
const PAYLOAD: u8 = 0;
const SEARCH: u8 = 1;
const MAX_PAYLOAD_JSON: usize = 16 * 1024 * 1024;
const MAX_SOURCE_JSON: usize = 256 * 1024;
const MAX_NATIVE_PATH_UNITS: usize = 32_767;
const MAX_PATHS: usize = 4096;
const MAX_PATH_LIST_UNITS: usize = 256 * 1024;
// A Windows unit uses at most five decimal digits plus a separator.
const MAX_PATH_LIST_JSON: usize = 6 * MAX_PATH_LIST_UNITS + 3 * MAX_PATHS + 2;
pub(super) const MAX_ROW_BYTES: usize =
    MAX_PAYLOAD_JSON + MAX_SOURCE_JSON + 2 * ENCRYPTION_OVERHEAD + 4096;

pub(super) fn check_ciphertext_sizes(payload: &[u8], source: &[u8]) -> Result<(), StorageError> {
    if payload.len() > MAX_PAYLOAD_JSON + ENCRYPTION_OVERHEAD
        || source.len() > MAX_SOURCE_JSON + ENCRYPTION_OVERHEAD
    {
        Err(StorageError::RecordTooLarge)
    } else {
        Ok(())
    }
}

fn aad(field: u8, id: ClipId, hash: &ContentHash) -> [u8; 41] {
    let mut aad = [field; 41];
    aad[1..9].copy_from_slice(&id.value().to_le_bytes());
    aad[9..].copy_from_slice(hash.as_bytes());
    aad
}

#[derive(Serialize, Deserialize)]
enum StoredPayload<'a, Paths> {
    Text {
        #[serde(borrow)]
        text: Cow<'a, str>,
        char_count: usize,
        word_count: usize,
    },
    Link(#[serde(borrow)] Cow<'a, str>),
    Email(#[serde(borrow)] Cow<'a, str>),
    Color {
        #[serde(borrow)]
        raw: Cow<'a, str>,
        rgba: [u8; 4],
    },
    Image {
        #[serde(borrow)]
        blob_id: Cow<'a, str>,
        width: u32,
        height: u32,
        byte_size: u64,
    },
    File {
        paths: Paths,
        total_size: Option<u64>,
    },
}

#[derive(Serialize, Deserialize)]
struct StoredSource<'a> {
    #[serde(borrow)]
    exe_name: Cow<'a, str>,
    #[serde(borrow)]
    display_name: Cow<'a, str>,
    exe_path: Option<NativePath>,
    icon_key: Option<Cow<'a, str>>,
}

pub(super) fn encrypt_payload(
    crypto: &CryptoBox,
    id: ClipId,
    hash: &ContentHash,
    payload: &ClipPayload,
) -> Result<Vec<u8>, StorageError> {
    let payload = match payload {
        ClipPayload::Text {
            text,
            char_count,
            word_count,
        } => StoredPayload::Text {
            text: Cow::Borrowed(text),
            char_count: *char_count,
            word_count: *word_count,
        },
        ClipPayload::Link { url } => StoredPayload::Link(Cow::Borrowed(url.raw())),
        ClipPayload::Email { address } => StoredPayload::Email(Cow::Borrowed(address.raw())),
        ClipPayload::Color(color) => StoredPayload::Color {
            raw: Cow::Borrowed(color.raw()),
            rgba: color.rgba(),
        },
        ClipPayload::Image {
            blob_id,
            width,
            height,
            byte_size,
        } => StoredPayload::Image {
            blob_id: Cow::Borrowed(blob_id.as_str()),
            width: *width,
            height: *height,
            byte_size: *byte_size,
        },
        ClipPayload::File { paths, total_size } => StoredPayload::File {
            paths: encode_paths(paths)?,
            total_size: *total_size,
        },
    };
    let plain = encode_json(&payload, MAX_PAYLOAD_JSON)?;
    crypto.encrypt(&aad(PAYLOAD, id, hash), &plain)
}

pub(super) fn decrypt_payload(
    crypto: &CryptoBox,
    id: ClipId,
    hash: &ContentHash,
    ciphertext: &[u8],
) -> Result<ClipPayload, StorageError> {
    let plain = Zeroizing::new(crypto.decrypt(&aad(PAYLOAD, id, hash), ciphertext)?);
    let payload: StoredPayload<'_, &RawValue> = serde_json::from_slice(&plain)?;
    Ok(match payload {
        StoredPayload::Text {
            text,
            char_count,
            word_count,
        } => ClipPayload::Text {
            text: text.into_owned(),
            char_count,
            word_count,
        },
        StoredPayload::Link(raw) => ClipPayload::Link {
            url: HttpUrl::parse(&raw)?,
        },
        StoredPayload::Email(raw) => ClipPayload::Email {
            address: EmailAddress::parse(&raw)?,
        },
        StoredPayload::Color { raw, rgba } => {
            let parsed = ColorValue::parse(&raw)?;
            if parsed.rgba() != rgba {
                return Err(StorageError::InvalidRow);
            }
            ClipPayload::Color(parsed)
        }
        StoredPayload::Image {
            blob_id,
            width,
            height,
            byte_size,
        } => ClipPayload::Image {
            blob_id: BlobId::new(&blob_id)?,
            width,
            height,
            byte_size,
        },
        StoredPayload::File { paths, total_size } => ClipPayload::File {
            paths: decode_paths(paths)?,
            total_size,
        },
    })
}

pub(super) fn encrypt_source(
    crypto: &CryptoBox,
    id: ClipId,
    hash: &ContentHash,
    source: &SourceAppInfo,
) -> Result<Vec<u8>, StorageError> {
    let mut path_budget = MAX_NATIVE_PATH_UNITS;
    let source = StoredSource {
        exe_name: Cow::Borrowed(source.exe_name.as_str()),
        display_name: Cow::Borrowed(&source.display_name),
        exe_path: source
            .exe_path
            .as_deref()
            .map(|path| encode_path(path, &mut path_budget))
            .transpose()?,
        icon_key: source.icon_key.as_deref().map(Cow::Borrowed),
    };
    let plain = encode_json(&source, MAX_SOURCE_JSON)?;
    crypto.encrypt(&aad(SEARCH, id, hash), &plain)
}

pub(super) fn decrypt_source(
    crypto: &CryptoBox,
    id: ClipId,
    hash: &ContentHash,
    ciphertext: &[u8],
) -> Result<SourceAppInfo, StorageError> {
    let plain = Zeroizing::new(crypto.decrypt(&aad(SEARCH, id, hash), ciphertext)?);
    let source: StoredSource<'_> = serde_json::from_slice(&plain)?;
    let mut path_budget = MAX_NATIVE_PATH_UNITS;
    Ok(SourceAppInfo {
        exe_name: ExeName::parse(&source.exe_name)?,
        display_name: source.display_name.into_owned(),
        exe_path: source
            .exe_path
            .map(|path| decode_bounded_path(path, &mut path_budget))
            .transpose()?,
        icon_key: source.icon_key.map(Cow::into_owned),
    })
}

fn encode_json(value: &impl Serialize, limit: usize) -> Result<Zeroizing<Vec<u8>>, StorageError> {
    struct BoundedJson {
        bytes: Zeroizing<Vec<u8>>,
        limit: usize,
        exceeded: bool,
    }

    impl Write for BoundedJson {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            let len = self.bytes.len();
            if buffer.len() > self.limit - len {
                self.exceeded = true;
                return Err(io::Error::other("history record exceeds size limit"));
            }
            let needed = len + buffer.len();
            if needed > self.bytes.capacity() {
                let target = (self.bytes.capacity() * 2).max(needed).min(self.limit);
                self.bytes
                    .try_reserve_exact(target - len)
                    .map_err(io::Error::other)?;
            }
            self.bytes.extend_from_slice(buffer);
            Ok(buffer.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut output = BoundedJson {
        bytes: Zeroizing::new(Vec::new()),
        limit,
        exceeded: false,
    };
    let result = serde_json::to_writer(&mut output, value);
    if output.exceeded {
        return Err(StorageError::RecordTooLarge);
    }
    result?;
    Ok(output.bytes)
}

pub(super) fn content_type_code(kind: ContentType) -> i64 {
    match kind {
        ContentType::Text => 0,
        ContentType::Link => 1,
        ContentType::Email => 2,
        ContentType::Color => 3,
        ContentType::Image => 4,
        ContentType::File => 5,
    }
}

pub(super) fn blob_ref(payload: &ClipPayload) -> Option<&str> {
    match payload {
        ClipPayload::Image { blob_id, .. } => Some(blob_id.as_str()),
        _ => None,
    }
}

#[cfg(windows)]
type NativeUnit = u16;
#[cfg(unix)]
type NativeUnit = u8;
type NativePath = Vec<NativeUnit>;

fn encode_paths(paths: &[PathBuf]) -> Result<Vec<NativePath>, StorageError> {
    if paths.len() > MAX_PATHS {
        return Err(StorageError::RecordTooLarge);
    }
    let mut budget = MAX_PATH_LIST_UNITS;
    paths
        .iter()
        .map(|path| encode_path(path, &mut budget))
        .collect()
}

fn decode_paths(paths: &RawValue) -> Result<Vec<PathBuf>, StorageError> {
    if paths.get().len() > MAX_PATH_LIST_JSON {
        return Err(StorageError::RecordTooLarge);
    }
    let paths: Vec<NativePath> = serde_json::from_str(paths.get())?;
    if paths.len() > MAX_PATHS {
        return Err(StorageError::RecordTooLarge);
    }
    let mut budget = MAX_PATH_LIST_UNITS;
    paths
        .into_iter()
        .map(|path| decode_bounded_path(path, &mut budget))
        .collect()
}

fn encode_path(path: &Path, budget: &mut usize) -> Result<NativePath, StorageError> {
    let units: NativePath = native_units(path)
        .take((*budget).min(MAX_NATIVE_PATH_UNITS) + 1)
        .collect();
    use_path_budget(units.len(), budget)?;
    Ok(units)
}

fn decode_bounded_path(path: NativePath, budget: &mut usize) -> Result<PathBuf, StorageError> {
    use_path_budget(path.len(), budget)?;
    Ok(decode_path(path))
}

fn use_path_budget(len: usize, budget: &mut usize) -> Result<(), StorageError> {
    if len > MAX_NATIVE_PATH_UNITS || len > *budget {
        return Err(StorageError::RecordTooLarge);
    }
    *budget -= len;
    Ok(())
}

#[cfg(windows)]
fn native_units(path: &Path) -> impl Iterator<Item = NativeUnit> + '_ {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide()
}

#[cfg(windows)]
#[allow(
    clippy::needless_pass_by_value,
    reason = "matches the consuming Unix conversion"
)]
fn decode_path(path: NativePath) -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    std::ffi::OsString::from_wide(&path).into()
}

#[cfg(unix)]
fn native_units(path: &Path) -> impl Iterator<Item = NativeUnit> + '_ {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().iter().copied()
}

#[cfg(unix)]
fn decode_path(path: NativePath) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    std::ffi::OsString::from_vec(path).into()
}

#[cfg(test)]
mod tests {
    use snapmob_core::{
        CoreError,
        ports::{SecretStore, SecretStoreError},
    };

    use super::*;

    struct FakeSecretStore;

    impl SecretStore for FakeSecretStore {
        fn protect(&self, data: &[u8]) -> Result<Vec<u8>, SecretStoreError> {
            Ok(data.iter().map(|byte| byte ^ 0xa5).collect())
        }

        fn unprotect(&self, data: &[u8]) -> Result<Zeroizing<Vec<u8>>, SecretStoreError> {
            self.protect(data).map(Zeroizing::new)
        }
    }

    #[test]
    fn decrypt_payload_validates_color_raw_and_rgba() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let crypto = CryptoBox::open_or_init(&root.path().join("master.key"), &FakeSecretStore)?;
        let id = ClipId::new(1)?;
        let hash = ContentHash::new([9; 32]);

        let valid = ClipPayload::Color(ColorValue::parse(" #ff0000 ")?);
        let valid_ct = encrypt_payload(&crypto, id, &hash, &valid)?;
        assert_eq!(decrypt_payload(&crypto, id, &hash, &valid_ct)?, valid);

        let mismatched: StoredPayload<'_, Vec<NativePath>> = StoredPayload::Color {
            raw: Cow::Borrowed("#ff0000"),
            rgba: [0, 255, 0, 255],
        };
        let mismatched_plain = encode_json(&mismatched, MAX_PAYLOAD_JSON)?;
        let mismatched_ct = crypto.encrypt(&aad(PAYLOAD, id, &hash), &mismatched_plain)?;
        assert!(matches!(
            decrypt_payload(&crypto, id, &hash, &mismatched_ct),
            Err(StorageError::InvalidRow)
        ));

        let invalid_raw: StoredPayload<'_, Vec<NativePath>> = StoredPayload::Color {
            raw: Cow::Borrowed("not-a-color"),
            rgba: [255, 0, 0, 255],
        };
        let invalid_raw_plain = encode_json(&invalid_raw, MAX_PAYLOAD_JSON)?;
        let invalid_raw_ct = crypto.encrypt(&aad(PAYLOAD, id, &hash), &invalid_raw_plain)?;
        assert!(matches!(
            decrypt_payload(&crypto, id, &hash, &invalid_raw_ct),
            Err(StorageError::InvalidData(CoreError::InvalidColor))
        ));

        Ok(())
    }
}
