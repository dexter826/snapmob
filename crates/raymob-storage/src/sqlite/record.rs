use std::{
    borrow::Cow,
    path::{Path, PathBuf},
};

use raymob_core::domain::{
    BlobId, ClipId, ClipPayload, ContentHash, ContentType, EmailAddress, ExeName, HttpUrl,
    SourceAppInfo,
};
use serde::{Deserialize, Serialize};

use crate::{CryptoBox, StorageError};

// The search index is rebuilt in memory from the original payload and encrypted source fields.
const PAYLOAD: u8 = 0;
const SEARCH: u8 = 1;

fn aad(field: u8, id: ClipId, hash: &ContentHash) -> [u8; 41] {
    let mut aad = [field; 41];
    aad[1..9].copy_from_slice(&id.value().to_le_bytes());
    aad[9..].copy_from_slice(hash.as_bytes());
    aad
}

#[derive(Serialize, Deserialize)]
enum StoredPayload<'a> {
    Text {
        text: Cow<'a, str>,
        char_count: usize,
        word_count: usize,
    },
    Link(Cow<'a, str>),
    Email(Cow<'a, str>),
    Color {
        raw: Cow<'a, str>,
        rgba: [u8; 4],
    },
    Image {
        blob_id: Cow<'a, str>,
        width: u32,
        height: u32,
        byte_size: u64,
    },
    File {
        paths: Vec<NativePath>,
        total_size: Option<u64>,
    },
}

#[derive(Serialize, Deserialize)]
struct StoredSource<'a> {
    exe_name: Cow<'a, str>,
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
        ClipPayload::Color { raw, rgba } => StoredPayload::Color {
            raw: Cow::Borrowed(raw),
            rgba: *rgba,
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
            paths: paths.iter().map(|path| encode_path(path)).collect(),
            total_size: *total_size,
        },
    };
    let plain = zeroize::Zeroizing::new(serde_json::to_vec(&payload)?);
    crypto.encrypt(&aad(PAYLOAD, id, hash), &plain)
}

pub(super) fn decrypt_payload(
    crypto: &CryptoBox,
    id: ClipId,
    hash: &ContentHash,
    ciphertext: &[u8],
) -> Result<ClipPayload, StorageError> {
    let plain = zeroize::Zeroizing::new(crypto.decrypt(&aad(PAYLOAD, id, hash), ciphertext)?);
    Ok(match serde_json::from_slice(&plain)? {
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
        StoredPayload::Color { raw, rgba } => ClipPayload::Color {
            raw: raw.into_owned(),
            rgba,
        },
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
            paths: paths.into_iter().map(decode_path).collect(),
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
    let source = StoredSource {
        exe_name: Cow::Borrowed(source.exe_name.as_str()),
        display_name: Cow::Borrowed(&source.display_name),
        exe_path: source.exe_path.as_deref().map(encode_path),
        icon_key: source.icon_key.as_deref().map(Cow::Borrowed),
    };
    let plain = zeroize::Zeroizing::new(serde_json::to_vec(&source)?);
    crypto.encrypt(&aad(SEARCH, id, hash), &plain)
}

pub(super) fn decrypt_source(
    crypto: &CryptoBox,
    id: ClipId,
    hash: &ContentHash,
    ciphertext: &[u8],
) -> Result<SourceAppInfo, StorageError> {
    let plain = zeroize::Zeroizing::new(crypto.decrypt(&aad(SEARCH, id, hash), ciphertext)?);
    let source: StoredSource<'_> = serde_json::from_slice(&plain)?;
    Ok(SourceAppInfo {
        exe_name: ExeName::parse(&source.exe_name)?,
        display_name: source.display_name.into_owned(),
        exe_path: source.exe_path.map(decode_path),
        icon_key: source.icon_key.map(Cow::into_owned),
    })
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
type NativePath = Vec<u16>;
#[cfg(unix)]
type NativePath = Vec<u8>;

#[cfg(windows)]
fn encode_path(path: &Path) -> NativePath {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().collect()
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
fn encode_path(path: &Path) -> NativePath {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(unix)]
fn decode_path(path: NativePath) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    std::ffi::OsString::from_vec(path).into()
}
