// Process inspection, UWP child enumeration, PE version resource, and HICON extraction FFI.
#![allow(unsafe_code)]

use std::{
    ffi::{OsStr, OsString, c_void},
    fs::{self, File},
    io::Read,
    os::windows::ffi::OsStringExt,
    panic::catch_unwind,
    path::{Component, Path, PathBuf},
};

use image::{ImageFormat, imageops::FilterType};
use raymob_core::{
    domain::{ExeName, RgbaImage, SourceAppInfo},
    ports::AppInfoProvider,
};
use windows::{
    Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, HWND, LPARAM},
        Graphics::Gdi::{
            BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetDIBits, GetObjectW,
            HGDIOBJ,
        },
        Storage::FileSystem::{
            FILE_FLAGS_AND_ATTRIBUTES, GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
        },
        System::{
            DataExchange::GetClipboardOwner,
            Threading::{
                OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
        },
        UI::{
            Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW},
            WindowsAndMessaging::{
                EnumChildWindows, GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId,
                HICON, PrivateExtractIconsW,
            },
        },
    },
    core::{BOOL, HSTRING, PWSTR, w},
};

use super::{
    PlatformError, WindowTarget,
    raii::{OwnedHandle, OwnedHbitmap, OwnedHicon, OwnedIconInfo, OwnedScreenDc},
};

const ICON_SIDE: u32 = 32;
const MAX_ICON_DIM: i32 = 1024;
const MAX_VERSION_INFO_BYTES: u32 = 8 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 512 * 1024;
const MAX_LOGO_FILE_BYTES: u64 = 4 * 1024 * 1024;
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
}

impl AppInfoProvider for WinAppInfoProvider {
    type Error = PlatformError;
    type Target = WindowTarget;

    fn source_app(
        &self,
        window: Option<&Self::Target>,
    ) -> Result<Option<SourceAppInfo>, Self::Error> {
        let Some(hwnd) = window
            .map(|target| target.as_hwnd())
            .or_else(discover_source_hwnd)
        else {
            return Ok(None);
        };

        let mut pid: u32 = 0;
        // SAFETY: Win32 validates `hwnd` and writes the owning process ID to `pid`.
        let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
        if pid == 0 {
            return Ok(None);
        }

        let Some(mut exe_path) = query_process_image_path(pid) else {
            return Ok(None);
        };

        if exe_path
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| name.eq_ignore_ascii_case("ApplicationFrameHost.exe"))
        {
            if let Some(real_pid) = find_uwp_child_pid(hwnd, pid) {
                if let Some(real_path) = query_process_image_path(real_pid) {
                    exe_path = real_path;
                }
            }
        }

        Ok(source_app_from_exe_path(exe_path))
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

fn is_shell_desktop_class(class_name: &str) -> bool {
    matches!(
        class_name,
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Progman"
            | "WorkerW"
            | "NotifyIconOverflowWindow"
            | "TaskListThumbnailWnd"
    )
}

fn discover_source_hwnd() -> Option<HWND> {
    // SAFETY: GetForegroundWindow takes no parameters and returns either null or a window handle.
    let fg = unsafe { GetForegroundWindow() };
    if !fg.0.is_null() {
        let is_shell = window_class_name(fg)
            .as_deref()
            .is_some_and(is_shell_desktop_class);
        if !is_shell {
            return Some(fg);
        }
        // SAFETY: GetClipboardOwner takes no parameters and returns the clipboard owner HWND if any.
        if let Some(owner) = unsafe { GetClipboardOwner() }
            .ok()
            .filter(|h| !h.0.is_null())
        {
            return Some(owner);
        }
        return Some(fg);
    }

    // SAFETY: GetClipboardOwner takes no parameters and returns the clipboard owner HWND if any.
    unsafe { GetClipboardOwner() }
        .ok()
        .filter(|h| !h.0.is_null())
}

fn window_class_name(hwnd: HWND) -> Option<String> {
    let mut buf = [0u16; 256];
    // SAFETY: `buf` is valid writable UTF-16 storage; GetClassNameW returns character count without NUL.
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    let len = usize::try_from(len).ok()?;
    if len == 0 || len > buf.len() {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..len]))
}

struct UwpSearchState {
    host_pid: u32,
    found_pid: Option<u32>,
}

fn find_uwp_child_pid(host_hwnd: HWND, host_pid: u32) -> Option<u32> {
    let mut state = UwpSearchState {
        host_pid,
        found_pid: None,
    };
    let lparam = LPARAM((&raw mut state) as isize);
    // SAFETY: `state` remains live on the stack for the entire synchronous EnumChildWindows call,
    // and `enum_uwp_child_proc` wraps its body in `catch_unwind`.
    let _ = unsafe { EnumChildWindows(Some(host_hwnd), Some(enum_uwp_child_proc), lparam) };
    state.found_pid
}

unsafe extern "system" fn enum_uwp_child_proc(child: HWND, lparam: LPARAM) -> BOOL {
    let should_continue = catch_unwind(|| {
        let state_ptr = lparam.0 as *mut UwpSearchState;
        // SAFETY: `lparam` points exclusively to the `UwpSearchState` owned by `find_uwp_child_pid`
        // for the synchronous duration of EnumChildWindows.
        let Some(state) = (unsafe { state_ptr.as_mut() }) else {
            return false;
        };

        let Some(class_name) = window_class_name(child) else {
            return true;
        };
        if class_name != "Windows.UI.Core.CoreWindow" {
            return true;
        }

        let mut child_pid: u32 = 0;
        // SAFETY: Win32 validates `child` and writes its process ID to `child_pid`.
        let _ = unsafe { GetWindowThreadProcessId(child, Some(&raw mut child_pid)) };
        if child_pid != 0 && child_pid != state.host_pid {
            state.found_pid = Some(child_pid);
            return false;
        }
        true
    })
    .unwrap_or(false);

    BOOL::from(should_continue)
}

fn query_process_image_path(pid: u32) -> Option<PathBuf> {
    // SAFETY: PROCESS_QUERY_LIMITED_INFORMATION is the minimal read-only permission for image name.
    let raw_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let handle = OwnedHandle::from_raw(raw_handle)?;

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

fn source_app_from_exe_path(exe_path: PathBuf) -> Option<SourceAppInfo> {
    let file_name = exe_path.file_name().and_then(OsStr::to_str)?;
    let exe_name = ExeName::parse(file_name).ok()?;
    let display_name = read_pe_display_name(&exe_path).unwrap_or_else(|| {
        exe_name
            .as_str()
            .rsplit_once('.')
            .map_or(exe_name.as_str(), |(stem, _)| stem)
            .to_owned()
    });
    let icon_key = Some(exe_path.to_string_lossy().to_lowercase());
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

    let mut data = vec![0u8; usize::try_from(size).ok()?];
    // SAFETY: `data` has `size` writable bytes for GetFileVersionInfoW.
    unsafe { GetFileVersionInfoW(&wide_path, Some(0), size, data.as_mut_ptr().cast()) }.ok()?;

    let mut translations = read_version_translations(&data);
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
            if let Some(value) = query_version_string(&data, &sub_block) {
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
        .chunks_exact(4)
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
        .chunks_exact(2)
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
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

fn extract_private_icon(exe_path: &Path) -> Option<OwnedHicon> {
    use std::os::windows::ffi::OsStrExt;

    let mut wide_buf = [0u16; 260];
    let mut len = 0usize;
    for unit in exe_path.as_os_str().encode_wide() {
        if unit == 0 || len + 1 >= wide_buf.len() {
            return None;
        }
        wide_buf[len] = unit;
        len += 1;
    }
    if len == 0 {
        return None;
    }

    let mut icons = [HICON::default(); 1];
    // SAFETY: `wide_buf` is a NUL-terminated fixed-size UTF-16 array and `icons` holds 1 slot.
    let count = unsafe {
        PrivateExtractIconsW(
            &wide_buf,
            0,
            i32::try_from(ICON_SIDE).unwrap_or(32),
            i32::try_from(ICON_SIDE).unwrap_or(32),
            Some(&mut icons),
            None,
            0,
        )
    };
    if count == 0 || count == u32::MAX {
        return None;
    }
    OwnedHicon::new(icons[0])
}

fn extract_shell_icon(exe_path: &Path) -> Option<OwnedHicon> {
    let wide_path = HSTRING::from(exe_path.as_os_str());
    let mut shfi = SHFILEINFOW::default();
    let struct_size = u32::try_from(size_of::<SHFILEINFOW>()).ok()?;
    // SAFETY: `wide_path` is valid UTF-16 and `shfi` is properly sized output storage.
    let res = unsafe {
        SHGetFileInfoW(
            &wide_path,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&raw mut shfi),
            struct_size,
            SHGFI_ICON | SHGFI_LARGEICON,
        )
    };
    if res == 0 {
        return None;
    }
    OwnedHicon::new(shfi.hIcon)
}

fn hicon_to_rgba_32(icon: &OwnedHicon) -> Result<Option<RgbaImage>, PlatformError> {
    let info = OwnedIconInfo::from_icon(icon)?;
    let dc = OwnedScreenDc::acquire()?;

    let (width, height, rgba) = if let Some(color_bm) = info.color.as_ref() {
        extract_color_icon_rgba(
            &dc,
            color_bm.raw(),
            info.mask.as_ref().map(OwnedHbitmap::raw),
        )?
    } else if let Some(mask_bm) = info.mask.as_ref() {
        extract_mono_icon_rgba(&dc, mask_bm.raw())?
    } else {
        return Ok(None);
    };

    normalize_rgba_to_32(width, height, rgba).map(Some)
}

fn extract_color_icon_rgba(
    dc: &OwnedScreenDc,
    hbm_color: windows::Win32::Graphics::Gdi::HBITMAP,
    hbm_mask: Option<windows::Win32::Graphics::Gdi::HBITMAP>,
) -> Result<(u32, u32, Vec<u8>), PlatformError> {
    let (width, height) = bitmap_dimensions(hbm_color)?;
    let mut bgra = read_dib_top_down(dc, hbm_color, width, height)?;

    let has_alpha = bgra.chunks_exact(4).any(|px| px[3] != 0);
    if has_alpha {
        for px in bgra.chunks_exact_mut(4) {
            if px[3] == 0 {
                px.copy_from_slice(&[0, 0, 0, 0]);
            } else {
                px.swap(0, 2);
            }
        }
        return Ok((width, height, bgra));
    }

    let mask_bgra = match hbm_mask {
        Some(mask) => read_dib_top_down(dc, mask, width, height).ok(),
        None => None,
    };
    for (idx, px) in bgra.chunks_exact_mut(4).enumerate() {
        px.swap(0, 2);
        let transparent = mask_bgra
            .as_ref()
            .and_then(|mask| mask.get(idx * 4))
            .is_some_and(|&byte| byte != 0);
        if transparent {
            px.copy_from_slice(&[0, 0, 0, 0]);
        } else {
            px[3] = 255;
        }
    }
    Ok((width, height, bgra))
}

fn extract_mono_icon_rgba(
    dc: &OwnedScreenDc,
    hbm_mask: windows::Win32::Graphics::Gdi::HBITMAP,
) -> Result<(u32, u32, Vec<u8>), PlatformError> {
    let (width, total_height) = bitmap_dimensions(hbm_mask)?;
    let height = total_height / 2;
    if height == 0 {
        return Err(PlatformError::InvalidImageData);
    }
    let full = read_dib_top_down(dc, hbm_mask, width, total_height)?;
    let half_bytes = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|px| px.checked_mul(4))
        .ok_or(PlatformError::InvalidImageData)?;
    if full.len() < half_bytes * 2 {
        return Err(PlatformError::InvalidImageData);
    }
    let (and_plane, xor_plane) = full.split_at(half_bytes);
    let mut rgba = Vec::with_capacity(half_bytes);
    for (and_px, xor_px) in and_plane.chunks_exact(4).zip(xor_plane.chunks_exact(4)) {
        let and_one = and_px[0] != 0;
        let xor_one = xor_px[0] != 0;
        let out = match (and_one, xor_one) {
            (false, false) => [0, 0, 0, 255],
            (_, true) => [255, 255, 255, 255],
            (true, false) => [0, 0, 0, 0],
        };
        rgba.extend_from_slice(&out);
    }
    Ok((width, height, rgba))
}

fn bitmap_dimensions(
    hbm: windows::Win32::Graphics::Gdi::HBITMAP,
) -> Result<(u32, u32), PlatformError> {
    let mut bm = BITMAP::default();
    let struct_size =
        i32::try_from(size_of::<BITMAP>()).map_err(|_| PlatformError::InvalidImageData)?;
    // SAFETY: `hbm` is a live HBITMAP and `bm` is properly sized output storage.
    let written = unsafe { GetObjectW(HGDIOBJ(hbm.0), struct_size, Some((&raw mut bm).cast())) };
    if written == 0
        || bm.bmWidth <= 0
        || bm.bmHeight <= 0
        || bm.bmWidth > MAX_ICON_DIM
        || bm.bmHeight > MAX_ICON_DIM * 2
    {
        return Err(PlatformError::InvalidImageData);
    }
    let width = u32::try_from(bm.bmWidth).map_err(|_| PlatformError::InvalidImageData)?;
    let height = u32::try_from(bm.bmHeight).map_err(|_| PlatformError::InvalidImageData)?;
    Ok((width, height))
}

fn read_dib_top_down(
    dc: &OwnedScreenDc,
    hbm: windows::Win32::Graphics::Gdi::HBITMAP,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, PlatformError> {
    let width_i32 = i32::try_from(width).map_err(|_| PlatformError::InvalidImageData)?;
    let height_i32 = i32::try_from(height).map_err(|_| PlatformError::InvalidImageData)?;
    let byte_len = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|px| px.checked_mul(4))
        .ok_or(PlatformError::InvalidImageData)?;

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: u32::try_from(size_of::<BITMAPINFOHEADER>())
                .map_err(|_| PlatformError::InvalidImageData)?,
            biWidth: width_i32,
            // Negative height requests top-down row order directly from GetDIBits.
            biHeight: -height_i32,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut pixels = vec![0u8; byte_len];
    // SAFETY: `pixels` holds exact top-down 32bpp storage for `width x height`, `hbm` is not
    // selected into `dc`, and `bmi` has initialized `BITMAPINFOHEADER`.
    let scanlines = unsafe {
        GetDIBits(
            dc.raw(),
            hbm,
            0,
            height,
            Some(pixels.as_mut_ptr().cast()),
            &raw mut bmi,
            DIB_RGB_COLORS,
        )
    };
    if scanlines == 0 {
        return Err(PlatformError::InvalidImageData);
    }
    Ok(pixels)
}

fn normalize_rgba_to_32(
    width: u32,
    height: u32,
    rgba: Vec<u8>,
) -> Result<RgbaImage, PlatformError> {
    let final_bytes = if (width, height) == (ICON_SIDE, ICON_SIDE) {
        rgba
    } else {
        let img = image::RgbaImage::from_raw(width, height, rgba)
            .ok_or(PlatformError::InvalidImageData)?;
        image::imageops::resize(&img, ICON_SIDE, ICON_SIDE, FilterType::Lanczos3).into_raw()
    };
    RgbaImage::new(ICON_SIDE, ICON_SIDE, final_bytes).map_err(|_| PlatformError::InvalidImageData)
}

fn extract_appx_manifest_logo_32(exe_path: &Path) -> Result<Option<RgbaImage>, PlatformError> {
    let mut current = exe_path.parent();
    for _ in 0..3 {
        let Some(dir) = current else {
            break;
        };
        let manifest_path = dir.join("AppxManifest.xml");
        if manifest_path.is_file() {
            let xml = read_bounded_file(&manifest_path, MAX_MANIFEST_BYTES)?;
            let xml_str = String::from_utf8_lossy(&xml);
            if let Some(relative_logo) = parse_appx_logo_from_manifest_xml(&xml_str) {
                if let Some(logo_path) = resolve_appx_logo_path(dir, &relative_logo) {
                    let bytes = read_bounded_file(&logo_path, MAX_LOGO_FILE_BYTES)?;
                    let decoded = image::load_from_memory_with_format(&bytes, ImageFormat::Png)
                        .map_err(|_| PlatformError::InvalidImageData)?
                        .into_rgba8();
                    let (w, h) = decoded.dimensions();
                    return normalize_rgba_to_32(w, h, decoded.into_raw()).map(Some);
                }
            }
            return Ok(None);
        }
        current = dir.parent();
    }
    Ok(None)
}

fn read_bounded_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>, PlatformError> {
    let file = File::open(path).map_err(PlatformError::Io)?;
    let mut bytes = Vec::new();
    file.take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(PlatformError::Io)?;
    if bytes.len() as u64 > max_bytes {
        return Err(PlatformError::InvalidImageData);
    }
    Ok(bytes)
}

pub(crate) fn parse_appx_logo_from_manifest_xml(xml: &str) -> Option<String> {
    let stripped = strip_xml_comments(xml);
    for attr in ["Square44x44Logo", "Square150x150Logo"] {
        if let Some(value) = extract_xml_attribute(&stripped, attr) {
            let decoded = unescape_xml_entities(value.trim());
            if is_safe_relative_package_path(&decoded) {
                return Some(decoded);
            }
        }
    }
    None
}

fn strip_xml_comments(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 4..];
        if let Some(end) = after_start.find("-->") {
            rest = &after_start[end + 3..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn extract_xml_attribute<'a>(xml: &'a str, attr_name: &str) -> Option<&'a str> {
    let mut search = xml;
    while let Some(pos) = search.find(attr_name) {
        let preceded_ok = pos == 0
            || search[..pos]
                .chars()
                .next_back()
                .is_some_and(|ch| ch.is_whitespace() || ch == '<' || ch == ':');
        let after_name = &search[pos + attr_name.len()..];
        if preceded_ok {
            let after_ws = after_name.trim_start();
            if let Some(after_eq) = after_ws.strip_prefix('=') {
                let after_eq_ws = after_eq.trim_start();
                if let Some(quote) = after_eq_ws
                    .chars()
                    .next()
                    .filter(|&c| c == '"' || c == '\'')
                {
                    let body = &after_eq_ws[quote.len_utf8()..];
                    if let Some(end) = body.find(quote) {
                        return Some(&body[..end]);
                    }
                }
            }
        }
        search = after_name;
    }
    None
}

fn unescape_xml_entities(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn is_safe_relative_package_path(raw: &str) -> bool {
    if raw.is_empty() || raw.contains('\0') || raw.contains(':') || raw.starts_with(['/', '\\']) {
        return false;
    }
    let normalized = raw.replace('\\', "/");
    let path = Path::new(&normalized);
    let mut has_normal = false;
    for component in path.components() {
        match component {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    has_normal
}

pub(crate) fn resolve_appx_logo_path(package_root: &Path, relative_logo: &str) -> Option<PathBuf> {
    if !is_safe_relative_package_path(relative_logo) {
        return None;
    }
    let rel_path = PathBuf::from(relative_logo.replace('/', "\\"));
    let exact = package_root.join(&rel_path);
    if exact.is_file() {
        return Some(exact);
    }

    let parent_dir = exact.parent()?;
    let stem = exact.file_stem()?.to_str()?;
    let ext = exact.extension()?.to_str()?;
    resolve_appx_logo_variant_in_dir(parent_dir, stem, ext)
}

fn resolve_appx_logo_variant_in_dir(parent_dir: &Path, stem: &str, ext: &str) -> Option<PathBuf> {
    let stem = stem.to_ascii_lowercase();
    let ext = ext.to_ascii_lowercase();
    let prefix = format!("{stem}.");
    let suffix = format!(".{ext}");

    let entries = fs::read_dir(parent_dir).ok()?;
    let mut best: Option<(i32, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        let Some(qualifiers) = lower
            .strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix(&suffix))
        else {
            continue;
        };
        let score = score_appx_logo_qualifiers(qualifiers);
        if best
            .as_ref()
            .is_none_or(|(best_score, _)| score < *best_score)
        {
            best = Some((score, path));
        }
    }
    best.map(|(_, path)| path)
}

fn score_appx_logo_qualifiers(qualifiers: &str) -> i32 {
    let mut penalty = 0i32;
    if qualifiers.contains("contrast-") {
        penalty = penalty.saturating_add(10_000);
    }
    if !qualifiers.contains("altform-unplated") {
        penalty = penalty.saturating_add(20);
    }

    if let Some(size) = parse_qualifier_number(qualifiers, "targetsize-") {
        let diff = i32::try_from(size.abs_diff(32)).unwrap_or(i32::MAX);
        let upscale_penalty = if size < 32 { 200 } else { 0 };
        return penalty.saturating_add(diff).saturating_add(upscale_penalty);
    }
    if let Some(scale) = parse_qualifier_number(qualifiers, "scale-") {
        // Base Square44x44Logo at scale-100 is 44px; prefer scale-100..200 closest to 100.
        let approx_px = scale.saturating_mul(44) / 100;
        let diff = i32::try_from(approx_px.abs_diff(32)).unwrap_or(i32::MAX);
        let upscale_penalty = if approx_px < 32 { 200 } else { 0 };
        return penalty
            .saturating_add(50)
            .saturating_add(diff)
            .saturating_add(upscale_penalty);
    }
    penalty.saturating_add(500)
}

fn parse_qualifier_number(qualifiers: &str, key: &str) -> Option<i32> {
    let idx = qualifiers.find(key)?;
    let rest = &qualifiers[idx + key.len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<i32>().ok()
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use image::{ImageBuffer, Rgba};
    use raymob_core::ports::AppInfoProvider;
    use windows::Win32::{
        Foundation::HINSTANCE,
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{CreateWindowExW, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE},
    };

    use super::*;
    use crate::windows::raii::OwnedHwnd;

    #[test]
    fn test_parse_appx_logo_from_manifest_xml() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
         xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10">
  <!-- <uap:VisualElements Square44x44Logo="Assets\CommentedOut.png" /> -->
  <Applications>
    <Application Id="App" Executable="CalculatorApp.exe">
      <uap:VisualElements
          DisplayName="ms-resource:AppName"
          Square150x150Logo="Assets\CalculatorMedTile.png"
          Square44x44Logo="Assets\CalculatorAppList.png">
      </uap:VisualElements>
    </Application>
  </Applications>
</Package>"#;
        assert_eq!(
            parse_appx_logo_from_manifest_xml(xml).as_deref(),
            Some(r"Assets\CalculatorAppList.png")
        );

        let single_quoted = r"<uap:VisualElements Square44x44Logo = 'Assets\App.png' />";
        assert_eq!(
            parse_appx_logo_from_manifest_xml(single_quoted).as_deref(),
            Some(r"Assets\App.png")
        );

        for unsafe_xml in [
            r#"<uap:VisualElements Square44x44Logo="..\outside.png" />"#,
            r#"<uap:VisualElements Square44x44Logo="C:\abs.png" />"#,
            r#"<uap:VisualElements Square44x44Logo="\root.png" />"#,
        ] {
            assert_eq!(
                parse_appx_logo_from_manifest_xml(unsafe_xml),
                None,
                "unsafe manifest path must be rejected: {unsafe_xml}"
            );
        }
    }

    #[test]
    fn test_appx_manifest_scaled_logo_fallback_extracts_32x32_rgba() {
        let temp = tempfile::tempdir().expect("tempdir");
        let assets = temp.path().join("Assets");
        fs::create_dir_all(&assets).expect("create Assets dir");
        fs::write(
            temp.path().join("AppxManifest.xml"),
            r#"<Package><Applications><Application><uap:VisualElements Square44x44Logo="Assets\Logo.png" /></Application></Applications></Package>"#,
        )
        .expect("write AppxManifest.xml");
        // Dummy exe file with no embedded Win32 icon so AppxManifest fallback runs.
        let fake_exe = temp.path().join("DemoUwp.exe");
        fs::write(&fake_exe, b"not-a-pe-executable").expect("write dummy exe");

        // Write two MRT variants: contrast-black and targetsize-32_altform-unplated.
        let contrast_img: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_pixel(44, 44, Rgba([0, 0, 0, 255]));
        contrast_img
            .save(assets.join("Logo.scale-100_contrast-black.png"))
            .expect("save contrast variant");

        let unplated_img: ImageBuffer<Rgba<u8>, Vec<u8>> =
            ImageBuffer::from_pixel(44, 44, Rgba([10, 200, 120, 255]));
        unplated_img
            .save(assets.join("Logo.targetsize-32_altform-unplated.png"))
            .expect("save targetsize variant");

        let provider = WinAppInfoProvider::new();
        let extracted = provider
            .extract_icon_rgba_32(&fake_exe)
            .expect("AppxManifest fallback succeeds")
            .expect("returns 32x32 RGBA icon");
        assert_eq!((extracted.width(), extracted.height()), (32, 32));
        // Should pick the green unplated variant over the contrast-black variant.
        assert_eq!(&extracted.rgba()[..4], &[10, 200, 120, 255]);
    }

    #[test]
    fn test_resolve_appx_logo_variant_does_not_panic_on_exact_stem_dot_ext() {
        let temp = tempfile::tempdir().expect("tempdir");
        let assets = temp.path().join("Assets");
        fs::create_dir_all(&assets).expect("create Assets dir");
        // Simulates a case-sensitive folder or TOCTOU where `logo.png` is visited by read_dir.
        fs::write(assets.join("logo.png"), b"not-empty").expect("write lowercase exact file");
        fs::write(assets.join("Logo.scale-100.png"), b"not-empty").expect("write scaled variant");

        let chosen = resolve_appx_logo_variant_in_dir(&assets, "Logo", "png")
            .expect("should select valid qualified variant without panicking");
        assert_eq!(
            chosen.file_name().and_then(OsStr::to_str),
            Some("Logo.scale-100.png")
        );

        let only_exact = tempfile::tempdir().expect("tempdir");
        fs::write(only_exact.path().join("logo.png"), b"not-empty").expect("write exact file");
        assert_eq!(
            resolve_appx_logo_variant_in_dir(only_exact.path(), "Logo", "png"),
            None
        );
    }

    #[test]
    fn test_score_appx_logo_qualifiers_saturates_large_values() {
        let huge_scale = score_appx_logo_qualifiers("scale-100000000");
        let normal_scale = score_appx_logo_qualifiers("scale-100");
        assert!(
            normal_scale < huge_scale,
            "normal scale-100 ({normal_scale}) must rank better than huge scale ({huge_scale})"
        );

        let huge_target = score_appx_logo_qualifiers("targetsize-2147483647");
        let exact_target = score_appx_logo_qualifiers("targetsize-32_altform-unplated");
        assert!(exact_target < huge_target);

        let temp = tempfile::tempdir().expect("tempdir");
        fs::write(temp.path().join("Logo.scale-100000000.png"), b"a").expect("write huge scale");
        fs::write(temp.path().join("Logo.scale-100.png"), b"b").expect("write normal scale");
        let chosen = resolve_appx_logo_variant_in_dir(temp.path(), "Logo", "png")
            .expect("selects variant without overflowing");
        assert_eq!(
            chosen.file_name().and_then(OsStr::to_str),
            Some("Logo.scale-100.png")
        );
    }

    #[test]
    fn test_extract_icon_falls_through_on_non_png_or_unreadable_appx_logo() {
        let temp = tempfile::tempdir().expect("tempdir");
        let assets = temp.path().join("Assets");
        fs::create_dir_all(&assets).expect("create Assets dir");
        fs::write(
            temp.path().join("AppxManifest.xml"),
            r#"<Package><Applications><Application><uap:VisualElements Square44x44Logo="Assets\Logo.jpg" /></Application></Applications></Package>"#,
        )
        .expect("write AppxManifest.xml");
        // Non-PNG bytes cause Tier 2 (AppxManifest) PNG decode to fail; Tier 3 (SHGetFileInfoW)
        // must still succeed rather than aborting with Err.
        fs::write(assets.join("Logo.jpg"), b"\xFF\xD8\xFF\xE0not-a-png").expect("write jpg");
        let fake_exe = temp.path().join("DemoNonPng.exe");
        fs::write(&fake_exe, b"not-a-pe-executable").expect("write dummy exe");

        let provider = WinAppInfoProvider::new();
        let extracted = provider
            .extract_icon_rgba_32(&fake_exe)
            .expect("non-PNG Appx logo must fall through to shell icon tier")
            .expect("shell icon fallback returns 32x32 RGBA icon");
        assert_eq!((extracted.width(), extracted.height()), (32, 32));

        // Also test an oversized AppxManifest.xml (> 512 KiB) falling through cleanly.
        let oversized = tempfile::tempdir().expect("tempdir");
        fs::write(
            oversized.path().join("AppxManifest.xml"),
            vec![b' '; usize::try_from(MAX_MANIFEST_BYTES + 64).expect("fits usize")],
        )
        .expect("write oversized manifest");
        let exe2 = oversized.path().join("DemoBigManifest.exe");
        fs::write(&exe2, b"not-a-pe-executable").expect("write dummy exe");
        let extracted2 = provider
            .extract_icon_rgba_32(&exe2)
            .expect("oversized AppxManifest must fall through to shell icon tier")
            .expect("shell icon fallback returns 32x32 RGBA icon");
        assert_eq!((extracted2.width(), extracted2.height()), (32, 32));
    }

    #[test]
    fn test_current_process_info_and_icon() {
        let provider = WinAppInfoProvider::new();
        let current = provider
            .source_app_for_pid(std::process::id())
            .expect("current process lookup succeeds")
            .expect("current process returns SourceAppInfo");
        assert!(
            current
                .exe_name
                .as_str()
                .to_ascii_lowercase()
                .ends_with(".exe")
        );
        assert_ne!(current.display_name.trim(), "");
        assert!(current.exe_path.is_some());
        assert!(current.icon_key.as_deref().is_some_and(|k| !k.is_empty()));

        // Also test source_app(Some(&WindowTarget)) with a live message-only window owned by this process.
        // SAFETY: Current module handle and built-in STATIC class are valid for a message-only window.
        let hwnd = unsafe {
            let module = GetModuleHandleW(None).expect("module handle");
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("RayMOBTestWindow"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(HINSTANCE(module.0)),
                None,
            )
            .expect("create message-only test window")
        };
        let owned_hwnd = OwnedHwnd::new(hwnd).expect("non-null test HWND");
        let target = WindowTarget::from_hwnd(owned_hwnd.raw()).expect("WindowTarget from HWND");
        let via_window = provider
            .source_app(Some(&target))
            .expect("source_app(Some(&target)) succeeds")
            .expect("source_app resolves current process");
        assert_eq!(via_window.exe_name, current.exe_name);
        drop(owned_hwnd);

        let explorer = Path::new(r"C:\Windows\explorer.exe");
        if explorer.exists() {
            let explorer_info =
                source_app_from_exe_path(explorer.to_path_buf()).expect("explorer SourceAppInfo");
            assert_eq!(explorer_info.exe_name.as_str(), "explorer.exe");
            assert_ne!(explorer_info.display_name.trim(), "");

            let icon = provider
                .extract_icon_rgba_32(explorer)
                .expect("explorer icon extraction succeeds")
                .expect("explorer.exe has an icon");
            assert_eq!((icon.width(), icon.height()), (32, 32));
            assert!(
                icon.rgba().chunks_exact(4).any(|px| px[3] > 0),
                "extracted icon must contain visible pixels"
            );
        }
    }
}
