// DWM backdrop/theme attributes and HKCU theme registry queries require Win32 FFI.
#![allow(unsafe_code)]

use snapmob_core::config::{AppearanceConfig, BackdropMode, ThemeMode};
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, HWND},
        Graphics::Dwm::{
            DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
            DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
            DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
        },
        System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, REG_DWORD, REG_VALUE_TYPE, RegOpenKeyExW,
            RegQueryValueExW,
        },
        UI::Controls::MARGINS,
    },
    core::{BOOL, HSTRING},
};

use crate::windows::{PlatformError, raii::OwnedHkey};

const PERSONALIZE_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
const DWM_ATTRIBUTE_SIZE: u32 = 4;

fn read_hkcu_personalize_dword(value_name: &HSTRING) -> Result<Option<u32>, PlatformError> {
    let subkey = HSTRING::from(PERSONALIZE_SUBKEY);
    let mut raw_key = HKEY::default();
    // SAFETY: `subkey` is valid UTF-16 and `raw_key` is valid output storage.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &subkey,
            Some(0),
            KEY_QUERY_VALUE,
            &raw mut raw_key,
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    status.ok()?;
    // SAFETY: `raw_key` was just opened by `RegOpenKeyExW` and is uniquely owned here.
    let Some(key) = (unsafe { OwnedHkey::new(raw_key) }) else {
        return Ok(None);
    };

    let mut value_type = REG_VALUE_TYPE::default();
    let mut data = [0u8; 4];
    let mut data_len = 4u32;
    // SAFETY: `key` is open with KEY_QUERY_VALUE and `data` has 4 writable bytes for REG_DWORD.
    let status = unsafe {
        RegQueryValueExW(
            key.raw(),
            value_name,
            None,
            Some(&raw mut value_type),
            Some(data.as_mut_ptr()),
            Some(&raw mut data_len),
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    status.ok()?;
    if value_type != REG_DWORD || data_len < 4 {
        return Ok(None);
    }
    Ok(Some(u32::from_le_bytes(data)))
}

/// Reads `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\AppsUseLightTheme`.
/// Returns `true` for dark mode (`0` or missing key/value) and `false` for light mode.
pub(crate) fn read_system_is_dark() -> Result<bool, PlatformError> {
    match read_hkcu_personalize_dword(&HSTRING::from("AppsUseLightTheme"))? {
        Some(0) | None => Ok(true),
        Some(_) => Ok(false),
    }
}

fn read_system_transparency_enabled() -> Result<bool, PlatformError> {
    match read_hkcu_personalize_dword(&HSTRING::from("EnableTransparency"))? {
        Some(0) => Ok(false),
        Some(_) | None => Ok(true),
    }
}

pub(super) fn apply_dwm_theme_and_backdrop(
    hwnd: HWND,
    appearance: AppearanceConfig,
) -> BackdropMode {
    let is_dark = match appearance.theme {
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
        ThemeMode::System => read_system_is_dark().unwrap_or(true),
    };
    let dark_attr = BOOL::from(is_dark);
    let corners = DWMWCP_ROUND;

    // SAFETY: `hwnd` is live on this thread and each DWM attribute points to a 4-byte value.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark_attr).cast(),
            DWM_ATTRIBUTE_SIZE,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const corners).cast(),
            DWM_ATTRIBUTE_SIZE,
        );
    }

    let transparency_enabled = read_system_transparency_enabled().unwrap_or(true);
    let desired_backdrop = if transparency_enabled {
        match appearance.backdrop {
            BackdropMode::Mica => Some(DWMSBT_MAINWINDOW),
            BackdropMode::Acrylic => Some(DWMSBT_TRANSIENTWINDOW),
            BackdropMode::Solid => None,
        }
    } else {
        None
    };

    if let Some(backdrop) = desired_backdrop {
        let margins = MARGINS {
            cxLeftWidth: -1,
            ..Default::default()
        };
        // SAFETY: `hwnd` is live on this thread; fallback resets backdrop to DWMSBT_NONE.
        let ok = unsafe {
            DwmExtendFrameIntoClientArea(hwnd, &raw const margins).is_ok()
                && DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_SYSTEMBACKDROP_TYPE,
                    (&raw const backdrop).cast(),
                    DWM_ATTRIBUTE_SIZE,
                )
                .is_ok()
        };
        if ok {
            appearance.backdrop
        } else {
            reset_solid_backdrop(hwnd);
            BackdropMode::Solid
        }
    } else {
        reset_solid_backdrop(hwnd);
        BackdropMode::Solid
    }
}

fn reset_solid_backdrop(hwnd: HWND) {
    let none_backdrop = DWMSBT_NONE;
    let zero_margins = MARGINS::default();
    // SAFETY: `hwnd` is live on this thread; restoring solid frame ignores unsupported DWM codes.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&raw const none_backdrop).cast(),
            DWM_ATTRIBUTE_SIZE,
        );
        let _ = DwmExtendFrameIntoClientArea(hwnd, &raw const zero_margins);
    }
}
