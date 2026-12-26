// Win32 DPAPI CryptProtectData / CryptUnprotectData FFI is isolated in this private module.
#![allow(unsafe_code)]

use snapmob_core::ports::{SecretStore, SecretStoreError, Zeroizing};
use windows::{
    Win32::{
        Foundation::{
            CRYPT_E_ASN1_BADPDU, CRYPT_E_ASN1_BADREAL, CRYPT_E_ASN1_BADTAG,
            CRYPT_E_ASN1_CONSTRAINT, CRYPT_E_ASN1_CORRUPT, CRYPT_E_ASN1_EOD, CRYPT_E_ASN1_LARGE,
            CRYPT_E_ASN1_OVERFLOW, CRYPT_E_ASN1_UTF8, CRYPT_E_BAD_MSG, CRYPT_E_INVALID_MSG_TYPE,
            CRYPT_E_UNEXPECTED_MSG_TYPE, ERROR_INVALID_DATA, ERROR_INVALID_PARAMETER, NTE_BAD_DATA,
            NTE_BAD_HASH, NTE_BAD_KEY, NTE_BAD_KEY_STATE, NTE_NO_KEY,
        },
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    },
    core::{Error as WinError, HRESULT, PCWSTR},
};

use super::{PlatformError, raii::DpapiBuffer};

/// Windows DPAPI implementation of [`SecretStore`] scoped to the current user.
#[derive(Clone, Copy, Debug, Default)]
pub struct WinDpapiSecretStore;

impl WinDpapiSecretStore {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl SecretStore for WinDpapiSecretStore {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, SecretStoreError> {
        let Ok(len) = u32::try_from(plaintext.len()) else {
            return Err(SecretStoreError::Backend(Box::new(
                PlatformError::InvalidArgument("DPAPI plaintext exceeds u32::MAX bytes"),
            )));
        };
        let input = CRYPT_INTEGER_BLOB {
            cbData: len,
            pbData: if plaintext.is_empty() {
                std::ptr::null_mut()
            } else {
                plaintext.as_ptr().cast_mut()
            },
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        // SAFETY: `input` borrows `plaintext` for the duration of the call (DPAPI does not mutate it),
        // `output` receives a LocalAlloc-allocated buffer on success, and UI prompts are forbidden.
        unsafe {
            CryptProtectData(
                &raw const input,
                PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &raw mut output,
            )
        }
        .map_err(|err| SecretStoreError::Backend(Box::new(PlatformError::Windows(err))))?;

        // SAFETY: CryptProtectData succeeded and transferred ownership of `output.pbData` (LocalAlloc).
        let guarded = unsafe { DpapiBuffer::from_blob(output) };
        Ok(guarded.as_slice().to_vec())
    }

    fn unprotect(&self, protected: &[u8]) -> Result<Zeroizing<Vec<u8>>, SecretStoreError> {
        if protected.is_empty() {
            return Err(SecretStoreError::UnusableKey(Box::new(
                PlatformError::InvalidArgument("DPAPI protected payload is empty"),
            )));
        }
        let Ok(len) = u32::try_from(protected.len()) else {
            return Err(SecretStoreError::UnusableKey(Box::new(
                PlatformError::InvalidArgument("DPAPI protected payload exceeds u32::MAX bytes"),
            )));
        };
        let input = CRYPT_INTEGER_BLOB {
            cbData: len,
            pbData: protected.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        // SAFETY: `input` borrows `protected` for the duration of the call (DPAPI does not mutate it),
        // `ppszDataDescr` is None so no description string is allocated, and UI prompts are forbidden.
        if let Err(err) = unsafe {
            CryptUnprotectData(
                &raw const input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &raw mut output,
            )
        } {
            return Err(classify_unprotect_error(err));
        }

        // SAFETY: CryptUnprotectData succeeded and transferred ownership of `output.pbData` (LocalAlloc).
        // Dropping `guarded` zeroizes decrypted plaintext memory before calling LocalFree.
        let guarded = unsafe { DpapiBuffer::from_blob(output) };
        Ok(Zeroizing::new(guarded.as_slice().to_vec()))
    }
}

/// Returns `true` ONLY for positively identified corrupt/malformed blobs or unusable user/machine
/// DPAPI key contexts. Transient, permission, OOM, and ambiguous errors MUST return `false` so
/// storage never archives and resets clipboard history on transient failures.
///
/// Note: Because `unprotect` passes fixed valid flags and pointers to `CryptUnprotectData`,
/// `ERROR_INVALID_PARAMETER` (0x80070057) from `CryptUnprotectData` specifically indicates that
/// the input byte slice is structurally not a valid DPAPI blob (e.g., too short or invalid length
/// fields), as verified empirically on Windows 11.
fn is_unreadable_dpapi_hresult(code: HRESULT) -> bool {
    code == ERROR_INVALID_DATA.to_hresult()
        || code == ERROR_INVALID_PARAMETER.to_hresult()
        || matches!(
            code,
            CRYPT_E_BAD_MSG
                | CRYPT_E_INVALID_MSG_TYPE
                | CRYPT_E_UNEXPECTED_MSG_TYPE
                | NTE_BAD_DATA
                | NTE_BAD_HASH
                | NTE_BAD_KEY
                | NTE_BAD_KEY_STATE
                | NTE_NO_KEY
                | CRYPT_E_ASN1_EOD
                | CRYPT_E_ASN1_CORRUPT
                | CRYPT_E_ASN1_LARGE
                | CRYPT_E_ASN1_BADTAG
                | CRYPT_E_ASN1_BADREAL
                | CRYPT_E_ASN1_BADPDU
                | CRYPT_E_ASN1_CONSTRAINT
                | CRYPT_E_ASN1_OVERFLOW
                | CRYPT_E_ASN1_UTF8
        )
}

fn classify_unprotect_error(err: WinError) -> SecretStoreError {
    if is_unreadable_dpapi_hresult(err.code()) {
        SecretStoreError::UnusableKey(Box::new(PlatformError::Windows(err)))
    } else {
        SecretStoreError::Backend(Box::new(PlatformError::Windows(err)))
    }
}

#[cfg(test)]
fn classify_unprotect_hresult(code: HRESULT) -> SecretStoreError {
    classify_unprotect_error(WinError::from_hresult(code))
}

#[cfg(test)]
mod tests {
    use snapmob_core::ports::{SecretStore, SecretStoreError};
    use windows::Win32::Foundation::{
        CRYPT_E_ASN1_BADARGS, CRYPT_E_ASN1_MEMORY, E_ACCESSDENIED, E_OUTOFMEMORY,
        ERROR_NOT_ENOUGH_MEMORY, ERROR_SHARING_VIOLATION, NTE_BAD_KEYSET, NTE_BAD_PROV_TYPE,
        NTE_FAIL, WIN32_ERROR,
    };

    use super::*;
    use crate::PlatformError;

    #[test]
    fn test_dpapi_protect_unprotect_roundtrip() {
        let store = WinDpapiSecretStore::new();
        let plaintext = b"snapmob-master-key-32-bytes-test!";
        let protected = store.protect(plaintext).expect("DPAPI protect succeeds");
        assert_ne!(protected.as_slice(), plaintext);
        assert!(protected.len() > plaintext.len());

        let recovered = store
            .unprotect(&protected)
            .expect("DPAPI unprotect succeeds");
        assert_eq!(recovered.as_slice(), plaintext);

        // Empty plaintext passes pbData = null (never a dangling non-null slice pointer);
        // Win32 CryptProtectData rejects the null buffer cleanly rather than accepting a dangling pointer.
        let empty_err = store
            .protect(&[])
            .expect_err("DPAPI protect with empty slice (pbData = null) returns error");
        assert!(matches!(empty_err, SecretStoreError::Backend(_)));

        // Tampering at header, middle, end, or truncating must all classify as UnusableKey.
        let mut tampered_header = protected.clone();
        tampered_header[0] ^= 0xFF;

        let mut tampered_mid = protected.clone();
        let mid = tampered_mid.len() / 2;
        tampered_mid[mid] ^= 0xFF;

        let mut tampered_end = protected.clone();
        if let Some(last) = tampered_end.last_mut() {
            *last ^= 0xFF;
        }

        let truncated = protected[..protected.len() / 2].to_vec();

        for (label, blob) in [
            ("header", tampered_header),
            ("middle", tampered_mid),
            ("end", tampered_end),
            ("truncated", truncated),
        ] {
            let err = store
                .unprotect(&blob)
                .expect_err("tampered DPAPI blob must fail");
            assert!(
                matches!(err, SecretStoreError::UnusableKey(_)),
                "{label} tampered DPAPI blob must classify as UnusableKey, got: {err:?}"
            );
        }
    }

    #[test]
    fn test_dpapi_empty_and_garbage_map_to_invalid_data() {
        let store = WinDpapiSecretStore::new();
        let zeros_32 = [0u8; 32];
        let ones_256 = [0xFFu8; 256];
        for invalid in [
            &[][..],
            b"x",
            b"not a valid dpapi blob",
            &zeros_32[..],
            &ones_256[..],
        ] {
            let err = store
                .unprotect(invalid)
                .expect_err("invalid DPAPI blob must fail");
            assert!(
                matches!(err, SecretStoreError::UnusableKey(_)),
                "invalid DPAPI blob (len={}) must classify as UnusableKey, got: {err:?}",
                invalid.len()
            );
        }
    }

    #[test]
    fn test_dpapi_non_corruption_errors_do_not_map_to_invalid_data() {
        for code in [
            E_ACCESSDENIED,
            E_OUTOFMEMORY,
            ERROR_NOT_ENOUGH_MEMORY.to_hresult(),
            ERROR_SHARING_VIOLATION.to_hresult(),
            // RPC_S_SERVER_UNAVAILABLE (1722)
            WIN32_ERROR(1722).to_hresult(),
            CRYPT_E_ASN1_MEMORY,
            CRYPT_E_ASN1_BADARGS,
            NTE_BAD_PROV_TYPE,
            NTE_BAD_KEYSET,
            NTE_FAIL,
        ] {
            let err = classify_unprotect_hresult(code);
            let SecretStoreError::Backend(inner) = err else {
                panic!("non-corruption code {code:?} must classify as Backend, got: {err:?}");
            };
            assert!(
                inner.downcast_ref::<PlatformError>().is_some(),
                "non-corruption code {code:?} should preserve PlatformError"
            );
        }
    }
}
