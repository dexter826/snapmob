// UWP child CoreWindow enumeration requires Win32 WindowsAndMessaging FFI.
#![allow(unsafe_code)]

use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{Cursor, Read},
    panic::catch_unwind,
    path::{Component, Path, PathBuf},
};

use image::{ImageFormat, ImageReader, Limits};
use snapmob_core::domain::RgbaImage;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM},
        UI::WindowsAndMessaging::{EnumChildWindows, GetWindowThreadProcessId},
    },
    core::BOOL,
};

use super::{icon::normalize_rgba_to_32, window_class_name};
use crate::windows::PlatformError;

pub(super) const MAX_MANIFEST_BYTES: u64 = 512 * 1024;
const MAX_LOGO_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_LOGO_DIM: u32 = 4096;
const MAX_LOGO_DECODE_ALLOC: u64 = 64 * 1024 * 1024;

struct UwpSearchState {
    host_pid: u32,
    found_pid: Option<u32>,
}

pub(super) fn find_uwp_child_pid(host_hwnd: HWND, host_pid: u32) -> Option<u32> {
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

pub(super) fn extract_appx_manifest_logo_32(
    exe_path: &Path,
) -> Result<Option<RgbaImage>, PlatformError> {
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
                    return decode_uwp_logo_png_32(&bytes).map(Some);
                }
            }
            return Ok(None);
        }
        current = dir.parent();
    }
    Ok(None)
}

fn decode_uwp_logo_png_32(bytes: &[u8]) -> Result<RgbaImage, PlatformError> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_LOGO_DIM);
    limits.max_image_height = Some(MAX_LOGO_DIM);
    limits.max_alloc = Some(MAX_LOGO_DECODE_ALLOC);

    let mut reader = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    reader.limits(limits);
    let decoded = reader
        .decode()
        .map_err(|_| PlatformError::InvalidImageData)?
        .into_rgba8();
    let (w, h) = decoded.dimensions();
    normalize_rgba_to_32(w, h, decoded.into_raw())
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

pub(super) fn parse_appx_logo_from_manifest_xml(xml: &str) -> Option<String> {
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

fn resolve_appx_logo_path(package_root: &Path, relative_logo: &str) -> Option<PathBuf> {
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

pub(super) fn resolve_appx_logo_variant_in_dir(
    parent_dir: &Path,
    stem: &str,
    ext: &str,
) -> Option<PathBuf> {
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

pub(super) fn score_appx_logo_qualifiers(qualifiers: &str) -> i32 {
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
