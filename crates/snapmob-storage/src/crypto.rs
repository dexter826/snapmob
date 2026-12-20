use std::{
    fs::{self, File},
    io::{self, Read},
    path::Path,
};

use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce, Tag, aead::AeadInPlace};
use hkdf::Hkdf;
use sha2::Sha256;
use snapmob_core::ports::{SecretStore, SecretStoreError};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::{StorageError, parent_dir, write_atomic};

// Retained as the v1 HKDF domain separator so local stores migrated from RayMOB decrypt cleanly.
const LEGACY_STORAGE_KDF_SALT_V1: &[u8] = b"RayMOB storage v1";
const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;
pub(crate) const ENCRYPTION_OVERHEAD: usize = NONCE_BYTES + 16;
const MAX_WRAPPED_KEY_BYTES: u64 = 64 * 1024;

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
        let master = Zeroizing::new(secret_store.unprotect(&wrapped).map_err(
            |error| match error {
                SecretStoreError::UnusableKey(_) => StorageError::MasterKeyUnreadable,
                err @ SecretStoreError::Backend(_) => StorageError::SecretStore(err),
            },
        )?);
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
        let hkdf = Hkdf::<Sha256>::new(Some(LEGACY_STORAGE_KDF_SALT_V1), master);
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
    pub fn decrypt(&self, aad: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, StorageError> {
        let mut buffer = Vec::new();
        buffer.try_reserve_exact(ciphertext.len())?;
        buffer.extend_from_slice(ciphertext);
        self.decrypt_owned(aad, buffer)
    }

    pub(crate) fn decrypt_owned(
        &self,
        aad: &[u8],
        ciphertext: Vec<u8>,
    ) -> Result<Vec<u8>, StorageError> {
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
        Ok(std::mem::take(&mut *buffer))
    }
}

pub(crate) fn random_bytes(bytes: &mut [u8]) -> Result<(), StorageError> {
    getrandom::fill(bytes).map_err(StorageError::Entropy)
}
