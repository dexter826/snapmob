use std::{
    fs::{self, File},
    io::{self, Read},
    path::Path,
};

use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce, Tag, aead::AeadInPlace};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use snapmob_core::{
    domain::{BlobId, ClipId, ContentHash},
    ports::{SecretStore, SecretStoreError},
};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::{
    StorageError,
    fs_util::{parent_dir, write_atomic},
};

type HmacSha256 = Hmac<Sha256>;

const STORAGE_KDF_SALT: &[u8] = b"SnapMOB storage v1";
const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;
pub(crate) const ENCRYPTION_OVERHEAD: usize = NONCE_BYTES + 16;
const MAX_WRAPPED_KEY_BYTES: u64 = 64 * 1024;

// Domain-separated AAD field tags & keyed-MAC domain prefixes.
// Record AADs begin with byte `0x00` or `0x01`, while all string-prefixed AADs begin with
// printable ASCII letters, ensuring strict pairwise prefix disjointness across all families.
pub(crate) const RECORD_PAYLOAD_FIELD: u8 = 0;
pub(crate) const RECORD_SOURCE_APP_FIELD: u8 = 1;
pub(crate) const MAC_DOMAIN_LINK_FAVICON: &[u8] = b"link-favicon-v1:";
pub(crate) const MAC_DOMAIN_LINK_PAGE: &[u8] = b"link-page-v1:";
pub(crate) const MAC_DOMAIN_ICON: &[u8] = b"icon-v1:";

pub struct CryptoBox {
    aead_key: Zeroizing<[u8; KEY_BYTES]>,
    hmac_key: Zeroizing<[u8; KEY_BYTES]>,
}

impl ZeroizeOnDrop for CryptoBox {}

impl CryptoBox {
    /// Open the wrapped key, or create one exclusively if the file is absent.
    ///
    /// # Errors
    /// Returns a key, entropy, or file error. Use `open_or_recover_storage` for a complete history.
    pub fn open_or_init(
        key_path: &Path,
        secret_store: &dyn SecretStore,
    ) -> Result<Self, StorageError> {
        match Self::load(key_path, secret_store)? {
            Some(crypto) => Ok(crypto),
            None => Self::init(key_path, secret_store),
        }
    }

    pub(crate) fn load(
        key_path: &Path,
        secret_store: &dyn SecretStore,
    ) -> Result<Option<Self>, StorageError> {
        let file = match File::open(key_path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut wrapped = Vec::new();
        file.take(MAX_WRAPPED_KEY_BYTES + 1)
            .read_to_end(&mut wrapped)?;
        if wrapped.len() as u64 > MAX_WRAPPED_KEY_BYTES {
            return Err(StorageError::MasterKeyUnreadable);
        }
        let master = secret_store
            .unprotect(&wrapped)
            .map_err(|error| match error {
                SecretStoreError::UnusableKey(_) => StorageError::MasterKeyUnreadable,
                err @ SecretStoreError::Backend(_) => StorageError::SecretStore(err),
            })?;
        if master.len() != KEY_BYTES {
            return Err(StorageError::MasterKeyUnreadable);
        }
        Self::derive(&master).map(Some)
    }

    pub(crate) fn init(
        key_path: &Path,
        secret_store: &dyn SecretStore,
    ) -> Result<Self, StorageError> {
        let mut master = Zeroizing::new([0; KEY_BYTES]);
        random_bytes(master.as_mut())?;
        let crypto = Self::derive(&master[..])?;
        let wrapped = secret_store
            .protect(master.as_ref())
            .map_err(StorageError::SecretStore)?;
        if wrapped.is_empty() || wrapped.len() as u64 > MAX_WRAPPED_KEY_BYTES {
            return Err(StorageError::MasterKeyUnreadable);
        }
        fs::create_dir_all(parent_dir(key_path))?;
        write_atomic(key_path, &wrapped, atomicwrites::DisallowOverwrite)?;
        Ok(crypto)
    }

    fn derive(master: &[u8]) -> Result<Self, StorageError> {
        let hkdf = Hkdf::<Sha256>::new(Some(STORAGE_KDF_SALT), master);
        let mut aead_key = Zeroizing::new([0; KEY_BYTES]);
        let mut hmac_key = Zeroizing::new([0; KEY_BYTES]);
        hkdf.expand(b"clipboard AEAD", aead_key.as_mut())
            .map_err(|_| StorageError::KeyDerivation)?;
        hkdf.expand(b"clipboard content HMAC", hmac_key.as_mut())
            .map_err(|_| StorageError::KeyDerivation)?;
        Ok(Self { aead_key, hmac_key })
    }

    #[must_use]
    pub fn hmac_key(&self) -> &[u8; KEY_BYTES] {
        &self.hmac_key
    }

    /// Compute a domain-separated keyed HMAC-SHA256 using the storage HMAC key.
    ///
    /// Callers must pass one of the prefix-free `MAC_DOMAIN_*` tags defined in this module.
    #[must_use]
    pub(crate) fn keyed_mac(&self, domain: &[u8], input: &[u8]) -> [u8; KEY_BYTES] {
        let mut mac = <HmacSha256 as Mac>::new_from_slice(&*self.hmac_key)
            .expect("HMAC-SHA256 accepts 32-byte key");
        mac.update(domain);
        mac.update(input);
        mac.finalize().into_bytes().into()
    }

    /// # Errors
    /// Returns an entropy, allocation, or encryption error.
    pub fn encrypt(&self, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, StorageError> {
        let mut nonce = [0; NONCE_BYTES];
        random_bytes(&mut nonce)?;
        let capacity = plaintext
            .len()
            .checked_add(ENCRYPTION_OVERHEAD)
            .ok_or(StorageError::Encryption)?;
        let mut ciphertext = Zeroizing::new(Vec::new());
        ciphertext.try_reserve_exact(capacity)?;
        ciphertext.extend_from_slice(&nonce);
        ciphertext.extend_from_slice(plaintext);
        let cipher = ChaCha20Poly1305::new((&*self.aead_key).into());
        let tag = cipher
            .encrypt_in_place_detached((&nonce).into(), aad, &mut ciphertext[NONCE_BYTES..])
            .map_err(|_| StorageError::Encryption)?;
        ciphertext.extend_from_slice(&tag);
        Ok(std::mem::take(&mut *ciphertext))
    }

    /// # Errors
    /// Returns `CiphertextTampered` when authentication fails, or an allocation error.
    pub fn decrypt(
        &self,
        aad: &[u8],
        ciphertext: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, StorageError> {
        let mut buffer = Vec::new();
        buffer.try_reserve_exact(ciphertext.len())?;
        buffer.extend_from_slice(ciphertext);
        self.decrypt_owned(aad, buffer)
    }

    pub(crate) fn decrypt_owned(
        &self,
        aad: &[u8],
        ciphertext: Vec<u8>,
    ) -> Result<Zeroizing<Vec<u8>>, StorageError> {
        let mut buffer = Zeroizing::new(ciphertext);
        let len = buffer.len();
        let payload_len = len
            .checked_sub(ENCRYPTION_OVERHEAD)
            .ok_or(StorageError::CiphertextTampered)?;
        let (nonce, body) = buffer.split_at_mut(NONCE_BYTES);
        let (payload, tag) = body.split_at_mut(payload_len);
        let cipher = ChaCha20Poly1305::new((&*self.aead_key).into());
        cipher
            .decrypt_in_place_detached(Nonce::from_slice(nonce), aad, payload, Tag::from_slice(tag))
            .map_err(|_| StorageError::CiphertextTampered)?;
        buffer.copy_within(NONCE_BYTES..NONCE_BYTES + payload_len, 0);
        buffer[payload_len..].zeroize();
        buffer.truncate(payload_len);
        Ok(buffer)
    }
}

pub(crate) fn record_aad(field: u8, id: ClipId, hash: &ContentHash) -> [u8; 41] {
    let mut aad = [field; 41];
    aad[1..9].copy_from_slice(&id.value().to_le_bytes());
    aad[9..].copy_from_slice(hash.as_bytes());
    aad
}

pub(crate) fn blob_aad(id: &BlobId) -> String {
    format!("blob-v1:{}", id.as_str())
}

pub(crate) fn thumb_aad(id: &BlobId) -> String {
    format!("thumb-v1:{}", id.as_str())
}

pub(crate) fn link_favicon_aad(key_hex: &str) -> String {
    format!("link-favicon-v1:{key_hex}")
}

pub(crate) fn link_page_aad(key_hex: &str) -> String {
    format!("link-page-v1:{key_hex}")
}

pub(crate) fn icon_aad(key_hex: &str) -> String {
    format!("icon-v1:{key_hex}")
}

pub(crate) fn random_bytes(bytes: &mut [u8]) -> Result<(), StorageError> {
    getrandom::fill(bytes).map_err(StorageError::Entropy)
}

#[cfg(test)]
mod tests {
    use std::{fs, io};

    use snapmob_core::{
        domain::{BlobId, ClipId, ContentHash},
        ports::{SecretStore, SecretStoreError},
    };
    use tempfile::TempDir;
    use zeroize::Zeroizing;

    use super::{
        CryptoBox, MAC_DOMAIN_ICON, MAC_DOMAIN_LINK_FAVICON, MAC_DOMAIN_LINK_PAGE,
        MAX_WRAPPED_KEY_BYTES, RECORD_PAYLOAD_FIELD, RECORD_SOURCE_APP_FIELD, blob_aad, icon_aad,
        link_favicon_aad, link_page_aad, record_aad, thumb_aad,
    };
    use crate::StorageError;

    struct FakeSecretStore {
        override_unprotect_len: Option<usize>,
    }

    impl FakeSecretStore {
        fn normal() -> Self {
            Self {
                override_unprotect_len: None,
            }
        }
    }

    impl SecretStore for FakeSecretStore {
        fn protect(&self, data: &[u8]) -> Result<Vec<u8>, SecretStoreError> {
            Ok(data.iter().map(|byte| byte ^ 0xa5).collect())
        }

        fn unprotect(&self, data: &[u8]) -> Result<Zeroizing<Vec<u8>>, SecretStoreError> {
            if let Some(len) = self.override_unprotect_len {
                return Ok(Zeroizing::new(vec![0x11; len]));
            }
            self.protect(data).map(Zeroizing::new)
        }
    }

    #[test]
    fn aad_domains_are_strictly_prefix_disjoint_and_distinct() {
        let prefixes: [&[u8]; 7] = [
            &[RECORD_PAYLOAD_FIELD],
            &[RECORD_SOURCE_APP_FIELD],
            b"blob-v1:",
            b"thumb-v1:",
            b"link-favicon-v1:",
            b"link-page-v1:",
            b"icon-v1:",
        ];
        for (i, left) in prefixes.iter().enumerate() {
            for (j, right) in prefixes.iter().enumerate() {
                if i != j {
                    assert!(
                        !left.starts_with(right) && !right.starts_with(left),
                        "AAD prefixes must be prefix-disjoint: {left:?} vs {right:?}"
                    );
                }
            }
        }

        let id = ClipId::new(42).expect("clip id");
        let hash = ContentHash::new([7; 32]);
        let blob_id = BlobId::new("abcdef0123456789").expect("blob id");
        let samples: Vec<Vec<u8>> = vec![
            record_aad(RECORD_PAYLOAD_FIELD, id, &hash).to_vec(),
            record_aad(RECORD_SOURCE_APP_FIELD, id, &hash).to_vec(),
            blob_aad(&blob_id).into_bytes(),
            thumb_aad(&blob_id).into_bytes(),
            link_favicon_aad("abcdef0123456789").into_bytes(),
            link_page_aad("abcdef0123456789").into_bytes(),
            icon_aad("abcdef0123456789").into_bytes(),
        ];
        for (i, left) in samples.iter().enumerate() {
            for (j, right) in samples.iter().enumerate() {
                if i != j {
                    assert_ne!(left, right);
                }
            }
        }
    }

    #[test]
    fn keyed_mac_separates_domains_and_keys() {
        let root = TempDir::new().expect("temp dir");
        let store = FakeSecretStore::normal();
        let first = CryptoBox::init(&root.path().join("k1.key"), &store).expect("k1");
        let second = CryptoBox::init(&root.path().join("k2.key"), &store).expect("k2");

        let fav = first.keyed_mac(MAC_DOMAIN_LINK_FAVICON, b"example.com");
        let page = first.keyed_mac(MAC_DOMAIN_LINK_PAGE, b"example.com");
        let icon = first.keyed_mac(MAC_DOMAIN_ICON, b"example.com");
        let other_key_fav = second.keyed_mac(MAC_DOMAIN_LINK_FAVICON, b"example.com");

        assert_ne!(fav, page);
        assert_ne!(fav, icon);
        assert_ne!(page, icon);
        assert_ne!(fav, other_key_fav);
        assert_eq!(
            fav,
            first.keyed_mac(MAC_DOMAIN_LINK_FAVICON, b"example.com")
        );
    }

    #[test]
    fn load_rejects_wrong_key_length_and_oversized_wrapped_key() {
        let root = TempDir::new().expect("temp dir");
        let key_path = root.path().join("master.key");
        let normal = FakeSecretStore::normal();
        CryptoBox::init(&key_path, &normal).expect("init key");

        let short_key_store = FakeSecretStore {
            override_unprotect_len: Some(16),
        };
        assert!(matches!(
            CryptoBox::load(&key_path, &short_key_store),
            Err(StorageError::MasterKeyUnreadable)
        ));

        let long_key_store = FakeSecretStore {
            override_unprotect_len: Some(64),
        };
        assert!(matches!(
            CryptoBox::load(&key_path, &long_key_store),
            Err(StorageError::MasterKeyUnreadable)
        ));

        let oversized_len = usize::try_from(MAX_WRAPPED_KEY_BYTES).expect("fits") + 1;
        fs::write(&key_path, vec![0x5a; oversized_len]).expect("write oversized key");
        assert!(matches!(
            CryptoBox::load(&key_path, &normal),
            Err(StorageError::MasterKeyUnreadable)
        ));
    }

    #[test]
    fn init_refuses_to_overwrite_existing_master_key() {
        let root = TempDir::new().expect("temp dir");
        let key_path = root.path().join("master.key");
        let store = FakeSecretStore::normal();
        let original = CryptoBox::init(&key_path, &store).expect("initial init");
        let err = CryptoBox::init(&key_path, &store)
            .err()
            .expect("second init must fail");
        assert!(matches!(
            err,
            StorageError::Io(io_err) if io_err.kind() == io::ErrorKind::AlreadyExists
        ));
        let loaded = CryptoBox::load(&key_path, &store)
            .expect("load after collision")
            .expect("key exists");
        assert_eq!(loaded.hmac_key(), original.hmac_key());
    }
}
