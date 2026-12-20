// Registry Run-key startup management requires Win32 Registry FFI.
#![allow(unsafe_code)]

use std::path::{Path, PathBuf};

use snapmob_core::ports::StartupManager;
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA},
        System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_EXPAND_SZ,
            REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE, RegCreateKeyExW, RegDeleteValueW,
            RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
        },
    },
    core::HSTRING,
};

use super::{PlatformError, raii::OwnedHkey};

const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const DEFAULT_VALUE_NAME: &str = "SnapMOB";
const LEGACY_VALUE_NAME: &str = "RayMOB";
const MAX_REG_STRING_BYTES: u32 = 64 * 1024;

/// Manages `SnapMOB`'s per-user Windows Startup Registry entry (`HKCU\...\Run\SnapMOB`).
pub struct WinStartupManager {
    app_exe_path: PathBuf,
    subkey: String,
    value_name: String,
}

impl WinStartupManager {
    #[must_use]
    pub fn new(app_exe_path: PathBuf) -> Self {
        Self {
            app_exe_path,
            subkey: RUN_SUBKEY.to_owned(),
            value_name: DEFAULT_VALUE_NAME.to_owned(),
        }
    }

    #[cfg(test)]
    fn with_registry_path(app_exe_path: PathBuf, subkey: String, value_name: String) -> Self {
        Self {
            app_exe_path,
            subkey,
            value_name,
        }
    }
}

pub(crate) fn format_startup_command(exe_path: &Path) -> Result<String, PlatformError> {
    let raw = exe_path.to_str().ok_or(PlatformError::InvalidArgument(
        "startup executable path is not valid UTF-8",
    ))?;
    if raw.trim().is_empty() || raw.contains(['\0', '"', '\r', '\n']) {
        return Err(PlatformError::InvalidArgument(
            "startup executable path must be non-empty without NUL, quotes, or line breaks",
        ));
    }
    Ok(format!("\"{raw}\" --minimized"))
}

fn encode_reg_sz(value: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity((value.len() + 1) * 2);
    for unit in value.encode_utf16().chain(std::iter::once(0u16)) {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

fn decode_reg_sz(bytes: &[u8]) -> Option<String> {
    if bytes.len() % 2 != 0 {
        return None;
    }
    let mut units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
        .collect();
    while units.last() == Some(&0) {
        units.pop();
    }
    String::from_utf16(&units).ok()
}

fn open_hkcu_key(
    subkey: &HSTRING,
    access: windows::Win32::System::Registry::REG_SAM_FLAGS,
) -> Result<Option<OwnedHkey>, PlatformError> {
    let mut raw_key = HKEY::default();
    // SAFETY: `subkey` is a valid null-terminated UTF-16 string and `raw_key` is valid output storage.
    let status =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey, Some(0), access, &raw mut raw_key) };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    status.ok()?;
    // SAFETY: `raw_key` was just opened by `RegOpenKeyExW` and is uniquely owned here.
    Ok(unsafe { OwnedHkey::new(raw_key) })
}

fn query_reg_string(
    key: &OwnedHkey,
    value_name: &HSTRING,
) -> Result<Option<String>, PlatformError> {
    let mut value_type = REG_VALUE_TYPE::default();
    let mut byte_len: u32 = 0;
    // SAFETY: Passing None for lpData queries the required byte length and value type.
    let status = unsafe {
        RegQueryValueExW(
            key.raw(),
            value_name,
            None,
            Some(&raw mut value_type),
            None,
            Some(&raw mut byte_len),
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    status.ok()?;
    if value_type != REG_SZ && value_type != REG_EXPAND_SZ {
        return Ok(None);
    }
    if byte_len == 0 || byte_len > MAX_REG_STRING_BYTES {
        return Ok(None);
    }

    let mut buffer = vec![0u8; usize::try_from(byte_len).unwrap_or(0)];
    let mut actual_len = byte_len;
    // SAFETY: `buffer` has `actual_len` writable bytes and `key` is a live HKEY.
    let status = unsafe {
        RegQueryValueExW(
            key.raw(),
            value_name,
            None,
            Some(&raw mut value_type),
            Some(buffer.as_mut_ptr()),
            Some(&raw mut actual_len),
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if status == ERROR_MORE_DATA {
        return Ok(None);
    }
    status.ok()?;
    let valid_len = usize::try_from(actual_len).unwrap_or(0).min(buffer.len());
    Ok(decode_reg_sz(&buffer[..valid_len]))
}

impl StartupManager for WinStartupManager {
    type Error = PlatformError;

    fn is_enabled(&self) -> Result<bool, Self::Error> {
        let expected = format_startup_command(&self.app_exe_path)?;
        let subkey = HSTRING::from(&self.subkey);
        let Some(key) = open_hkcu_key(&subkey, KEY_QUERY_VALUE)? else {
            return Ok(false);
        };
        let value_name = HSTRING::from(&self.value_name);
        let Some(actual) = query_reg_string(&key, &value_name)? else {
            return Ok(false);
        };
        Ok(actual.trim().to_lowercase() == expected.to_lowercase())
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), Self::Error> {
        let subkey = HSTRING::from(&self.subkey);
        let value_name = HSTRING::from(&self.value_name);

        if enabled {
            let command = format_startup_command(&self.app_exe_path)?;
            let encoded = encode_reg_sz(&command);
            let mut raw_key = HKEY::default();
            // SAFETY: `subkey` is valid UTF-16 and `raw_key` receives the opened/created HKEY.
            unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    &subkey,
                    Some(0),
                    None,
                    REG_OPTION_NON_VOLATILE,
                    KEY_SET_VALUE,
                    None,
                    &raw mut raw_key,
                    None,
                )
            }
            .ok()?;
            // SAFETY: `raw_key` was just opened/created by `RegCreateKeyExW` and is uniquely owned here.
            let key = unsafe { OwnedHkey::new(raw_key) }.ok_or(PlatformError::InvalidArgument(
                "RegCreateKeyExW returned null HKEY",
            ))?;
            // SAFETY: `encoded` is a valid NUL-terminated UTF-16 REG_SZ byte slice.
            unsafe { RegSetValueExW(key.raw(), &value_name, Some(0), REG_SZ, Some(&encoded)) }
                .ok()?;
            if self.value_name != LEGACY_VALUE_NAME {
                let legacy_value = HSTRING::from(LEGACY_VALUE_NAME);
                // SAFETY: `key` is open with KEY_SET_VALUE and `legacy_value` is valid UTF-16.
                let _ = unsafe { RegDeleteValueW(key.raw(), &legacy_value) };
            }
            Ok(())
        } else {
            let Some(key) = open_hkcu_key(&subkey, KEY_SET_VALUE)? else {
                return Ok(());
            };
            // SAFETY: `key` is open with KEY_SET_VALUE and `value_name` is valid UTF-16.
            let status = unsafe { RegDeleteValueW(key.raw(), &value_name) };
            if self.value_name != LEGACY_VALUE_NAME {
                let legacy_value = HSTRING::from(LEGACY_VALUE_NAME);
                // SAFETY: `key` is open with KEY_SET_VALUE and `legacy_value` is valid UTF-16.
                let _ = unsafe { RegDeleteValueW(key.raw(), &legacy_value) };
            }
            if status == ERROR_FILE_NOT_FOUND {
                return Ok(());
            }
            status.ok()?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use windows::Win32::System::Registry::RegDeleteTreeW;

    use super::*;

    struct TestRegKeyGuard(String);

    impl Drop for TestRegKeyGuard {
        fn drop(&mut self) {
            let subkey = HSTRING::from(&self.0);
            // SAFETY: Cleans up the isolated HKCU test key created by this test.
            let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &subkey) };
        }
    }

    #[test]
    fn test_startup_command_line_quoting() {
        let quoted = format_startup_command(Path::new(r"C:\Path With Space\snapmob.exe"))
            .expect("valid path formats cleanly");
        assert_eq!(quoted, "\"C:\\Path With Space\\snapmob.exe\" --minimized");

        for invalid in [
            "",
            "C:\\bad\"quote\\snapmob.exe",
            "C:\\bad\0nul\\snapmob.exe",
            "C:\\bad\nline\\snapmob.exe",
            "C:\\bad\rcr\\snapmob.exe",
        ] {
            assert!(
                format_startup_command(Path::new(invalid)).is_err(),
                "expected invalid startup path {invalid:?} to be rejected"
            );
        }
    }

    #[test]
    fn test_startup_registry_roundtrip_isolated_key() {
        let subkey = format!(r"Software\MOB.SnapMOB.Test.Startup.{}", std::process::id());
        let _cleanup = TestRegKeyGuard(subkey.clone());
        let legacy = WinStartupManager::with_registry_path(
            PathBuf::from(r"C:\Path With Space\raymob.exe"),
            subkey.clone(),
            LEGACY_VALUE_NAME.to_owned(),
        );
        legacy
            .set_enabled(true)
            .expect("seed legacy RayMOB startup value");
        assert!(legacy.is_enabled().expect("legacy entry present"));

        let manager = WinStartupManager::with_registry_path(
            PathBuf::from(r"C:\Path With Space\snapmob.exe"),
            subkey,
            "SnapMOBTest".to_owned(),
        );
        assert!(!manager.is_enabled().expect("initially disabled"));
        manager.set_enabled(true).expect("enable startup");
        assert!(
            manager
                .is_enabled()
                .expect("enabled after set_enabled(true)")
        );
        assert!(
            !legacy
                .is_enabled()
                .expect("legacy RayMOB startup entry cleaned up"),
            "enabling SnapMOB startup should remove any legacy RayMOB Run value"
        );
        manager.set_enabled(false).expect("disable startup");
        assert!(
            !manager
                .is_enabled()
                .expect("disabled after set_enabled(false)")
        );
        // Disabling when already disabled must be an idempotent no-op.
        manager.set_enabled(false).expect("idempotent disable");
    }
}
