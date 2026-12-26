// Win32 clipboard format registration and payload reading require DataExchange/Shell FFI.
#![allow(unsafe_code)]

use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf, thread, time::Duration};

use windows::{
    Win32::{
        Foundation::{HGLOBAL, HWND},
        System::DataExchange::{
            GetClipboardData, IsClipboardFormatAvailable, RegisterClipboardFormatW,
        },
        UI::Shell::{DragQueryFileW, HDROP},
    },
    core::HSTRING,
};

use super::{
    dib::{MAX_PNG_BYTES, MIB},
    suppressor::{
        HistoryPrivacyFlag, PRIVACY_CAN_INCLUDE_HISTORY, PRIVACY_EXCLUDE_MONITOR,
        PRIVACY_VIEWER_IGNORE, PrivacyFormatFlags,
    },
};
use crate::windows::{
    PlatformError,
    raii::{ClipboardGuard, GlobalLockGuard},
};

pub(crate) const CF_DIB: u32 = 8;
pub(crate) const CF_UNICODETEXT: u32 = 13;
pub(crate) const CF_HDROP: u32 = 15;
const CF_DIBV5: u32 = 17;

const OFFICE_AND_RICH_TEXT_FORMATS: [&str; 5] = [
    "XML Spreadsheet",
    "Biff12",
    "Csv",
    "Rich Text Format",
    "HTML Format",
];

const OPEN_CLIPBOARD_MAX_ATTEMPTS: usize = 5;
const OPEN_CLIPBOARD_RETRY_DELAY: Duration = Duration::from_millis(15);

const MAX_DIB_BYTES: usize = 136 * MIB;
const MAX_TEXT_BYTES: usize = 32 * MIB;
const MAX_HDROP_FILES: u32 = 10_000;
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];

pub(super) fn open_clipboard_with_retry_using<T, E, F, S>(
    max_attempts: usize,
    retry_delay: Duration,
    mut open_fn: F,
    mut sleep_fn: S,
) -> Result<T, E>
where
    F: FnMut() -> Result<T, E>,
    S: FnMut(Duration),
{
    let attempts = max_attempts.max(1);
    for attempt in 0..attempts {
        match open_fn() {
            Ok(guard) => return Ok(guard),
            Err(_) if attempt + 1 < attempts => {
                sleep_fn(retry_delay);
            }
            Err(err) => return Err(err),
        }
    }
    unreachable!("attempts is always >= 1")
}

pub(crate) fn open_clipboard_with_retry(
    owner: Option<HWND>,
) -> Result<ClipboardGuard, PlatformError> {
    open_clipboard_with_retry_using(
        OPEN_CLIPBOARD_MAX_ATTEMPTS,
        OPEN_CLIPBOARD_RETRY_DELAY,
        || ClipboardGuard::open(owner).map_err(PlatformError::from),
        thread::sleep,
    )
}

pub(crate) fn register_clipboard_format(name: &str) -> u32 {
    let wide = HSTRING::from(name);
    // SAFETY: `wide` is a valid null-terminated UTF-16 string.
    unsafe { RegisterClipboardFormatW(&wide) }
}

#[derive(Clone, Copy)]
pub(super) struct ClipboardFormatIds {
    png: u32,
    exclude_monitor: u32,
    viewer_ignore: u32,
    can_include_history: u32,
    office_and_rich_text: [u32; 5],
}

impl ClipboardFormatIds {
    pub(super) fn register_all() -> Self {
        Self {
            png: register_clipboard_format("PNG"),
            exclude_monitor: register_clipboard_format(PRIVACY_EXCLUDE_MONITOR),
            viewer_ignore: register_clipboard_format(PRIVACY_VIEWER_IGNORE),
            can_include_history: register_clipboard_format(PRIVACY_CAN_INCLUDE_HISTORY),
            office_and_rich_text: OFFICE_AND_RICH_TEXT_FORMATS.map(register_clipboard_format),
        }
    }
}

#[allow(
    clippy::struct_excessive_bools,
    reason = "mirrors ClipboardSnapshot format presence flags"
)]
pub(super) struct RawClipboardCapture {
    pub(super) has_hdrop: bool,
    pub(super) has_png: bool,
    pub(super) has_dib: bool,
    pub(super) has_unicode_text: bool,
    pub(super) has_office_or_rich_text_formats: bool,
    pub(super) hdrop_paths: Vec<PathBuf>,
    pub(super) raw_png: Option<Vec<u8>>,
    pub(super) raw_dib: Option<Vec<u8>>,
    pub(super) unicode_text: Option<String>,
}

fn format_available(format: u32) -> bool {
    if format == 0 {
        return false;
    }
    // SAFETY: IsClipboardFormatAvailable takes a numeric format ID and has no pointer arguments.
    unsafe { IsClipboardFormatAvailable(format) }.is_ok()
}

pub(super) fn classify_history_privacy_flag(
    format_present: bool,
    dword_value: Option<u32>,
) -> HistoryPrivacyFlag {
    if !format_present {
        return HistoryPrivacyFlag::Absent;
    }
    match dword_value {
        Some(value) if value != 0 => HistoryPrivacyFlag::Allowed,
        _ => HistoryPrivacyFlag::ExcludedOrUnreadable,
    }
}

pub(super) fn read_privacy_flags(
    formats: ClipboardFormatIds,
    clipboard: &ClipboardGuard,
) -> PrivacyFormatFlags {
    let exclude_from_monitor = format_available(formats.exclude_monitor);
    let viewer_ignore = format_available(formats.viewer_ignore);
    let history_present = format_available(formats.can_include_history);
    let history_value = history_present
        .then(|| read_clipboard_dword(formats.can_include_history, clipboard))
        .flatten();
    let can_include_in_history = classify_history_privacy_flag(history_present, history_value);
    PrivacyFormatFlags {
        exclude_from_monitor,
        viewer_ignore,
        can_include_in_history,
    }
}

fn read_clipboard_dword(format: u32, clipboard: &ClipboardGuard) -> Option<u32> {
    let bytes = read_clipboard_bytes(format, 64, clipboard)?;
    if bytes.len() >= 4 {
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    } else if bytes.len() == 1 {
        Some(u32::from(bytes[0]))
    } else {
        None
    }
}

pub(super) fn has_valid_png_signature(bytes: &[u8]) -> bool {
    bytes.starts_with(&PNG_SIGNATURE)
}

pub(super) fn read_raw_capture(
    formats: ClipboardFormatIds,
    clipboard: &ClipboardGuard,
) -> RawClipboardCapture {
    let has_hdrop = format_available(CF_HDROP);
    let has_png = format_available(formats.png);
    let has_dibv5 = format_available(CF_DIBV5);
    let has_dib_plain = format_available(CF_DIB);
    let has_dib = has_dibv5 || has_dib_plain;
    let has_unicode_text = format_available(CF_UNICODETEXT);
    let has_office_or_rich_text_formats = formats
        .office_and_rich_text
        .iter()
        .any(|&fmt| format_available(fmt));

    let hdrop_paths = if has_hdrop {
        read_hdrop_paths(clipboard)
    } else {
        Vec::new()
    };

    let has_valid_hdrop = hdrop_paths.iter().any(|path| {
        let bytes = path.as_os_str().as_encoded_bytes();
        !bytes.is_empty() && !bytes.contains(&0)
    });

    if has_valid_hdrop {
        return RawClipboardCapture {
            has_hdrop,
            has_png,
            has_dib,
            has_unicode_text,
            has_office_or_rich_text_formats,
            hdrop_paths,
            raw_png: None,
            raw_dib: None,
            unicode_text: None,
        };
    }

    let prefer_office_text = has_unicode_text && has_office_or_rich_text_formats;
    let unicode_text = if has_unicode_text {
        read_unicode_text(clipboard)
    } else {
        None
    };

    if prefer_office_text {
        return RawClipboardCapture {
            has_hdrop,
            has_png,
            has_dib,
            has_unicode_text,
            has_office_or_rich_text_formats,
            hdrop_paths,
            raw_png: None,
            raw_dib: None,
            unicode_text,
        };
    }

    let raw_png = if has_png {
        read_clipboard_bytes(formats.png, MAX_PNG_BYTES, clipboard)
    } else {
        None
    };

    // Skip copying up to 136 MiB of CF_DIBV5/CF_DIB under the global clipboard lock when a valid
    // PNG stream is already present; DIB fallback still runs if PNG is absent or lacks signature.
    let skip_dib_copy = raw_png.as_deref().is_some_and(has_valid_png_signature);
    let raw_dib = if has_dib && !skip_dib_copy {
        if has_dibv5 {
            read_clipboard_bytes(CF_DIBV5, MAX_DIB_BYTES, clipboard).or_else(|| {
                has_dib_plain
                    .then(|| read_clipboard_bytes(CF_DIB, MAX_DIB_BYTES, clipboard))
                    .flatten()
            })
        } else {
            read_clipboard_bytes(CF_DIB, MAX_DIB_BYTES, clipboard)
        }
    } else {
        None
    };

    RawClipboardCapture {
        has_hdrop,
        has_png,
        has_dib,
        has_unicode_text,
        has_office_or_rich_text_formats,
        hdrop_paths,
        raw_png,
        raw_dib,
        unicode_text,
    }
}

fn read_clipboard_bytes(
    format: u32,
    max_bytes: usize,
    clipboard: &ClipboardGuard,
) -> Option<Vec<u8>> {
    // SAFETY: `clipboard` proves the clipboard is open on this thread.
    let handle = unsafe { GetClipboardData(format) }.ok()?;
    if handle.0.is_null() {
        return None;
    }
    // SAFETY: `handle` is an HGLOBAL owned by the open clipboard guarded by `clipboard`.
    let lock = unsafe { GlobalLockGuard::lock(HGLOBAL(handle.0), clipboard) }.ok()?;
    let slice = lock.as_bytes();
    if slice.is_empty() || slice.len() > max_bytes {
        return None;
    }
    Some(slice.to_vec())
}

fn read_unicode_text(clipboard: &ClipboardGuard) -> Option<String> {
    // SAFETY: `clipboard` proves the clipboard is open on this thread.
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT) }.ok()?;
    if handle.0.is_null() {
        return None;
    }
    // SAFETY: `handle` is a live clipboard HGLOBAL guarded by `clipboard`.
    let lock = unsafe { GlobalLockGuard::lock(HGLOBAL(handle.0), clipboard) }.ok()?;
    let bytes = lock.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_TEXT_BYTES {
        return None;
    }
    let mut units = Vec::with_capacity((bytes.len() / 2).min(4096));
    for chunk in bytes.chunks_exact(2) {
        let unit = u16::from_le_bytes([chunk[0], chunk[1]]);
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    Some(String::from_utf16_lossy(&units))
}

fn read_hdrop_paths(_clipboard: &ClipboardGuard) -> Vec<PathBuf> {
    // SAFETY: `_clipboard` proves the clipboard is open on this thread.
    let Ok(handle) = (unsafe { GetClipboardData(CF_HDROP) }) else {
        return Vec::new();
    };
    if handle.0.is_null() {
        return Vec::new();
    }
    let hdrop = HDROP(handle.0);
    // SAFETY: Passing u32::MAX with None buffer queries the file count from a valid clipboard HDROP.
    let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) }.min(MAX_HDROP_FILES);
    let mut paths = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
    for index in 0..count {
        // SAFETY: Passing None buffer queries the required UTF-16 length (excluding NUL).
        let len = unsafe { DragQueryFileW(hdrop, index, None) };
        let Ok(len_usize) = usize::try_from(len) else {
            continue;
        };
        if len_usize == 0 || len_usize > 32_768 {
            continue;
        }
        let mut buf = vec![0u16; len_usize + 1];
        // SAFETY: `buf` has space for `len_usize` characters plus NUL terminator.
        let copied = unsafe { DragQueryFileW(hdrop, index, Some(&mut buf)) };
        let copied_usize = usize::try_from(copied).unwrap_or(0).min(len_usize);
        if copied_usize > 0 {
            paths.push(PathBuf::from(OsString::from_wide(&buf[..copied_usize])));
        }
    }
    paths
}
