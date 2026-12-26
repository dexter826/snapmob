// Process inspection and PE version resource queries require Win32 FFI.
#![allow(unsafe_code)]

mod icon;
mod uwp;

#[cfg(test)]
mod tests;

use std::{
    ffi::{OsStr, OsString, c_void},
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};
use snapmob_core::{
    domain::{ExeName, RgbaImage, SourceAppInfo},
    ports::AppInfoProvider,
};
use windows::{
    Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, HWND},
        Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW},
        System::{
            DataExchange::GetClipboardOwner,
            Threading::{
                OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
        },
        UI::WindowsAndMessaging::{GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId},
    },
    core::{HSTRING, PWSTR, w},
};

use self::{
    icon::{extract_private_icon, extract_shell_icon, hicon_to_rgba_32},
    uwp::{extract_appx_manifest_logo_32, find_uwp_child_pid},
};
use crate::windows::{PlatformError, WindowTarget, raii::OwnedHandle};

const MAX_VERSION_INFO_BYTES: u32 = 8 * 1024 * 1024;
const MAX_IMAGE_PATH_LEN: usize = 32_768;

/// Windows implementation of [`AppInfoProvider`] supporting Win32 PE and UWP/MSIX apps.
#[derive(Clone, Copy, Debug, Default)]
pub struct WinAppInfoProvider;

impl WinAppInfoProvider {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Resolves source application metadata directly from a Windows process ID.
    ///
    /// # Errors
    /// Returns a platform error only on unexpected system failures; inaccessible or exited
    /// processes return `Ok(None)`.
    pub fn source_app_for_pid(&self, pid: u32) -> Result<Option<SourceAppInfo>, PlatformError> {
        if pid == 0 {
            return Ok(None);
        }
        let Some(exe_path) = query_process_image_path(pid) else {
            return Ok(None);
        };
        Ok(source_app_from_exe_path(exe_path))
    }

    /// Resolves candidate source applications for clipboard capture: the current clipboard owner
    /// (preferred) and the foreground window (secondary).
    ///
    /// When both windows resolve to the same process ID and the owner already resolved, the second
    /// slot is `None` to avoid duplicate PE version reads.
    #[must_use]
    pub(crate) fn source_app_candidates(&self) -> (Option<SourceAppInfo>, Option<SourceAppInfo>) {
        let _ = self;
        // SAFETY: `GetClipboardOwner` takes no arguments and returns either null or the owner HWND.
        let owner_hwnd = unsafe { GetClipboardOwner() }
            .ok()
            .filter(|hwnd| !hwnd.0.is_null());
        // SAFETY: `GetForegroundWindow` takes no arguments and returns either null or an HWND.
        let foreground_hwnd =
            Some(unsafe { GetForegroundWindow() }).filter(|hwnd| !hwnd.0.is_null());

        resolve_source_app_candidates_with(
            owner_hwnd,
            foreground_hwnd,
            window_pid,
            source_app_for_window_pid,
        )
    }
}

impl AppInfoProvider for WinAppInfoProvider {
    type Error = PlatformError;
    type Target = WindowTarget;

    fn source_app(
        &self,
        window: Option<&Self::Target>,
    ) -> Result<Option<SourceAppInfo>, Self::Error> {
        if let Some(target) = window {
            let hwnd = target.as_hwnd();
            let Some(pid) = window_pid(hwnd) else {
                return Ok(None);
            };
            return Ok(source_app_for_window_pid(hwnd, pid));
        }

        let (owner, foreground) = self.source_app_candidates();
        Ok(owner.or(foreground))
    }

    fn extract_icon_rgba_32(&self, exe_path: &Path) -> Result<Option<RgbaImage>, Self::Error> {
        if !exe_path.is_file() {
            return Ok(None);
        }

        let mut last_error = None;

        if let Some(icon) = extract_private_icon(exe_path) {
            match hicon_to_rgba_32(&icon) {
                Ok(Some(rgba)) => return Ok(Some(rgba)),
                Ok(None) => {}
                Err(err) => last_error = Some(err),
            }
        }

        match extract_appx_manifest_logo_32(exe_path) {
            Ok(Some(rgba)) => return Ok(Some(rgba)),
            Ok(None) => {}
            Err(err) => last_error = Some(err),
        }

        if let Some(icon) = extract_shell_icon(exe_path) {
            match hicon_to_rgba_32(&icon) {
                Ok(Some(rgba)) => return Ok(Some(rgba)),
                Ok(None) => {}
                Err(err) => last_error = Some(err),
            }
        }

        match last_error {
            Some(err) => Err(err),
            None => Ok(None),
        }
    }
}

fn window_pid(hwnd: HWND) -> Option<u32> {
    let mut pid: u32 = 0;
    // SAFETY: Win32 validates `hwnd` and writes the owning process ID to `pid`.
    let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
    (pid != 0).then_some(pid)
}

fn source_app_for_window_pid(hwnd: HWND, pid: u32) -> Option<SourceAppInfo> {
    let mut exe_path = query_process_image_path(pid)?;
    if exe_path
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name.eq_ignore_ascii_case("ApplicationFrameHost.exe"))
        && let Some(real_pid) = find_uwp_child_pid(hwnd, pid)
        && let Some(real_path) = query_process_image_path(real_pid)
    {
        exe_path = real_path;
    }
    source_app_from_exe_path(exe_path)
}

pub(super) fn resolve_source_app_candidates_with<PidFn, ResolveFn>(
    owner_hwnd: Option<HWND>,
    foreground_hwnd: Option<HWND>,
    mut get_pid: PidFn,
    mut resolve: ResolveFn,
) -> (Option<SourceAppInfo>, Option<SourceAppInfo>)
where
    PidFn: FnMut(HWND) -> Option<u32>,
    ResolveFn: FnMut(HWND, u32) -> Option<SourceAppInfo>,
{
    let owner_hwnd = owner_hwnd.filter(|hwnd| !hwnd.0.is_null());
    let foreground_hwnd = foreground_hwnd.filter(|hwnd| !hwnd.0.is_null());

    let owner_pid = owner_hwnd.and_then(&mut get_pid);
    let owner_info = owner_hwnd.and_then(|hwnd| {
        let pid = owner_pid?;
        resolve(hwnd, pid)
    });

    let foreground_pid = foreground_hwnd.and_then(&mut get_pid);
    let foreground_info = match (foreground_hwnd, foreground_pid) {
        (Some(hwnd), Some(pid)) if owner_pid != Some(pid) => resolve(hwnd, pid),
        (Some(hwnd), Some(pid)) if owner_info.is_none() => resolve(hwnd, pid),
        _ => None,
    };

    (owner_info, foreground_info)
}

pub(super) fn window_class_name(hwnd: HWND) -> Option<String> {
    let mut buf = [0u16; 256];
    // SAFETY: `buf` is valid writable UTF-16 storage; GetClassNameW returns character count without NUL.
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    let len = usize::try_from(len).ok()?;
    if len == 0 || len > buf.len() {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..len]))
}

fn query_process_image_path(pid: u32) -> Option<PathBuf> {
    // SAFETY: PROCESS_QUERY_LIMITED_INFORMATION is the minimal read-only permission for image name.
    let raw_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    // SAFETY: `raw_handle` was just returned by `OpenProcess` and is uniquely owned here.
    let handle = unsafe { OwnedHandle::from_raw(raw_handle) }?;

    let mut capacity: usize = 512;
    loop {
        let mut buf = vec![0u16; capacity];
        let Ok(mut len) = u32::try_from(buf.len()) else {
            return None;
        };
        // SAFETY: `buf` has `len` writable UTF-16 code units and `handle` is a live process handle.
        match unsafe {
            QueryFullProcessImageNameW(
                handle.raw(),
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &raw mut len,
            )
        } {
            Ok(()) => {
                let actual = usize::try_from(len).ok()?.min(buf.len());
                return Some(PathBuf::from(OsString::from_wide(&buf[..actual])));
            }
            Err(err) if err.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => {
                capacity = capacity.saturating_mul(2);
                if capacity > MAX_IMAGE_PATH_LEN {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
}

pub(super) fn hash_icon_key(exe_path: &Path) -> String {
    let normalized = exe_path.to_string_lossy().to_lowercase();
    hex::encode(Sha256::digest(normalized.as_bytes()))
}

pub(super) fn source_app_from_exe_path(exe_path: PathBuf) -> Option<SourceAppInfo> {
    let file_name = exe_path.file_name().and_then(OsStr::to_str)?;
    let exe_name = ExeName::parse(file_name).ok()?;
    let display_name = read_pe_display_name(&exe_path).unwrap_or_else(|| {
        exe_name
            .as_str()
            .rsplit_once('.')
            .map_or(exe_name.as_str(), |(stem, _)| stem)
            .to_owned()
    });
    let icon_key = Some(hash_icon_key(&exe_path));
    Some(SourceAppInfo {
        exe_name,
        display_name,
        exe_path: Some(exe_path),
        icon_key,
    })
}

fn read_pe_display_name(exe_path: &Path) -> Option<String> {
    let wide_path = HSTRING::from(exe_path.as_os_str());
    let mut unused_handle: u32 = 0;
    // SAFETY: `wide_path` is valid UTF-16 and `unused_handle` is valid output storage.
    let size = unsafe { GetFileVersionInfoSizeW(&wide_path, Some(&raw mut unused_handle)) };
    if size == 0 || size > MAX_VERSION_INFO_BYTES {
        return None;
    }

    let byte_len = usize::try_from(size).ok()?;
    let word_len = byte_len.div_ceil(size_of::<u32>());
    let mut aligned_buf = vec![0u32; word_len];
    // SAFETY: `aligned_buf` is 4-byte aligned and has `word_len * 4 >= byte_len` writable bytes
    // for GetFileVersionInfoW / VerQueryValueW.
    unsafe { GetFileVersionInfoW(&wide_path, Some(0), size, aligned_buf.as_mut_ptr().cast()) }
        .ok()?;
    // SAFETY: `aligned_buf` holds `word_len * 4 >= byte_len` initialized bytes and is not mutated
    // while `data` borrows it; `byte_len <= MAX_VERSION_INFO_BYTES <= isize::MAX`.
    let data = unsafe { std::slice::from_raw_parts(aligned_buf.as_ptr().cast::<u8>(), byte_len) };

    let mut translations = read_version_translations(data);
    for fallback in [(0x0409u16, 0x04B0u16), (0x0409, 0x04E4), (0x0000, 0x04B0)] {
        if !translations.contains(&fallback) {
            translations.push(fallback);
        }
    }

    for field in ["FileDescription", "ProductName"] {
        for &(lang, code_page) in &translations {
            let sub_block = HSTRING::from(format!(
                "\\StringFileInfo\\{lang:04X}{code_page:04X}\\{field}"
            ));
            if let Some(value) = query_version_string(data, &sub_block) {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_owned());
                }
            }
        }
    }
    None
}

fn read_version_translations(data: &[u8]) -> Vec<(u16, u16)> {
    let mut ptr: *mut c_void = std::ptr::null_mut();
    let mut byte_len: u32 = 0;
    // SAFETY: `data` holds a valid version info resource populated by GetFileVersionInfoW.
    let ok = unsafe {
        VerQueryValueW(
            data.as_ptr().cast(),
            w!("\\VarFileInfo\\Translation"),
            &raw mut ptr,
            &raw mut byte_len,
        )
    };
    if !ok.as_bool() || ptr.is_null() || byte_len < 4 {
        return Vec::new();
    }
    let Some(bytes) = slice_within_buffer(
        data,
        ptr.cast::<u8>(),
        usize::try_from(byte_len).unwrap_or(0),
    ) else {
        return Vec::new();
    };
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| {
            (
                u16::from_le_bytes([chunk[0], chunk[1]]),
                u16::from_le_bytes([chunk[2], chunk[3]]),
            )
        })
        .collect()
}

fn query_version_string(data: &[u8], sub_block: &HSTRING) -> Option<String> {
    let mut ptr: *mut c_void = std::ptr::null_mut();
    let mut char_len: u32 = 0;
    // SAFETY: `data` holds a valid version info resource and `sub_block` is valid UTF-16.
    let ok = unsafe {
        VerQueryValueW(
            data.as_ptr().cast(),
            sub_block,
            &raw mut ptr,
            &raw mut char_len,
        )
    };
    if !ok.as_bool() || ptr.is_null() || char_len == 0 {
        return None;
    }
    let byte_len = usize::try_from(char_len).ok()?.checked_mul(2)?;
    let bytes = slice_within_buffer(data, ptr.cast::<u8>(), byte_len)?;
    let mut units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&chunk| u16::from_le_bytes(chunk))
        .collect();
    while units.last() == Some(&0) {
        units.pop();
    }
    Some(String::from_utf16_lossy(&units))
}

fn slice_within_buffer(buffer: &[u8], ptr: *const u8, len: usize) -> Option<&[u8]> {
    let start = buffer.as_ptr() as usize;
    let end = start.checked_add(buffer.len())?;
    let target = ptr as usize;
    let target_end = target.checked_add(len)?;
    if target < start || target_end > end {
        return None;
    }
    let offset = target - start;
    buffer.get(offset..offset + len)
}
