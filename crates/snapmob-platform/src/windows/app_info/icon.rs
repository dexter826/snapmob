// Win32 HICON and GDI bitmap extraction require Shell/GDI/WindowsAndMessaging FFI.
#![allow(unsafe_code)]

use std::path::Path;

use image::imageops::FilterType;
use snapmob_core::domain::RgbaImage;
use windows::{
    Win32::{
        Graphics::Gdi::{
            BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetDIBits, GetObjectW,
            HGDIOBJ,
        },
        Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES,
        UI::{
            Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW},
            WindowsAndMessaging::{HICON, PrivateExtractIconsW},
        },
    },
    core::HSTRING,
};

use crate::windows::{
    PlatformError,
    raii::{OwnedComSta, OwnedHbitmap, OwnedHicon, OwnedIconInfo, OwnedScreenDc},
};

const ICON_SIDE: u32 = 32;
const MAX_ICON_DIM: i32 = 1024;

pub(super) fn extract_private_icon(exe_path: &Path) -> Option<OwnedHicon> {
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
    // SAFETY: `PrivateExtractIconsW` returned a fresh HICON uniquely owned by this caller.
    unsafe { OwnedHicon::new(icons[0]) }
}

pub(super) fn extract_shell_icon(exe_path: &Path) -> Option<OwnedHicon> {
    let _com = OwnedComSta::acquire().ok()?;
    let wide_path = HSTRING::from(exe_path.as_os_str());
    let mut shfi = SHFILEINFOW::default();
    let struct_size = u32::try_from(size_of::<SHFILEINFOW>()).ok()?;
    // SAFETY: `_com` ensures COM is initialized on this thread, `wide_path` is valid UTF-16, and
    // `shfi` is properly sized output storage.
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
    // SAFETY: `SHGetFileInfoW` with `SHGFI_ICON` allocates a fresh HICON uniquely owned by this caller.
    unsafe { OwnedHicon::new(shfi.hIcon) }
}

pub(super) fn hicon_to_rgba_32(icon: &OwnedHicon) -> Result<Option<RgbaImage>, PlatformError> {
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

    let has_alpha = bgra.as_chunks::<4>().0.iter().any(|px| px[3] != 0);
    if has_alpha {
        for px in bgra.as_chunks_mut::<4>().0 {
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
    for (idx, px) in bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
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
    for (and_px, xor_px) in and_plane
        .as_chunks::<4>()
        .0
        .iter()
        .zip(xor_plane.as_chunks::<4>().0)
    {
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

pub(super) fn normalize_rgba_to_32(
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
