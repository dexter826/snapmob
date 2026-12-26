// DWM backdrop/theme attributes and HKCU theme registry queries require Win32 FFI.
#![allow(unsafe_code)]

use snapmob_core::config::{AppearanceConfig, BackdropMode, ThemeMode};
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, HWND},
        Graphics::Dwm::{
            DWM_SYSTEMBACKDROP_TYPE, DWM_WINDOW_CORNER_PREFERENCE, DWMSBT_MAINWINDOW, DWMSBT_NONE,
            DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
            DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWMWINDOWATTRIBUTE,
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

pub(super) const PERSONALIZE_SUBKEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

const _: () = assert!(size_of::<BOOL>() == 4);
const _: () = assert!(size_of::<DWM_WINDOW_CORNER_PREFERENCE>() == 4);
const _: () = assert!(size_of::<DWM_SYSTEMBACKDROP_TYPE>() == 4);

/// # Safety
/// `hwnd` must be a live window owned by the current thread, and `T` must match the exact Win32
/// ABI type expected by `DwmSetWindowAttribute` for `attribute`.
unsafe fn set_dwm_attribute<T>(
    hwnd: HWND,
    attribute: DWMWINDOWATTRIBUTE,
    value: &T,
) -> windows::core::Result<()> {
    let size = u32::try_from(size_of_val(value)).unwrap_or(0);
    // SAFETY: Caller guarantees `hwnd` is live on this thread and `value` matches `attribute`'s
    // expected Win32 ABI type; `size` is the exact byte size of `*value`.
    unsafe { DwmSetWindowAttribute(hwnd, attribute, std::ptr::from_ref(value).cast(), size) }
}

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
    if status == ERROR_FILE_NOT_FOUND || status == ERROR_MORE_DATA {
        return Ok(None);
    }
    status.ok()?;
    if value_type != REG_DWORD || data_len != 4 {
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

    // SAFETY: `hwnd` is live on this thread and each value matches the Win32 attribute's ABI type.
    unsafe {
        let _ = set_dwm_attribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark_attr);
        let _ = set_dwm_attribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corners);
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
                && set_dwm_attribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &backdrop).is_ok()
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
        let _ = set_dwm_attribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &none_backdrop);
        let _ = DwmExtendFrameIntoClientArea(hwnd, &raw const zero_margins);
    }
}
