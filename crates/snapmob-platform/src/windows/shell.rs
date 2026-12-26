// ShellExecuteW integration for opening HTTP(S) URLs and revealing paths in Explorer.
#![allow(unsafe_code)]

use std::{
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
};

use snapmob_core::{domain::HttpUrl, ports::ShellLauncher};
use windows::{
    Win32::{
        System::SystemInformation::GetSystemWindowsDirectoryW,
        UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    },
    core::{Error, HSTRING, PCWSTR, w},
};

use super::{PlatformError, raii::OwnedComSta};

const MAX_WINDOWS_DIR_LEN: usize = 32_768;

/// Windows implementation of [`ShellLauncher`] using `ShellExecuteW`.
#[derive(Clone, Copy, Debug, Default)]
pub struct WinShellLauncher;

impl WinShellLauncher {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

pub(crate) fn validate_shell_http_url(raw: &str) -> Result<&str, PlatformError> {
    if raw.is_empty()
        || !raw.is_ascii()
        || raw.bytes().any(|byte| {
            byte.is_ascii_control()
                || byte.is_ascii_whitespace()
                || matches!(byte, b'"' | b'<' | b'>' | b'`' | b'\\')
        })
    {
        return Err(PlatformError::InvalidArgument(
            "URL must be RFC 3986 ASCII without control, whitespace, or shell-sensitive characters",
        ));
    }
    let Some((scheme, rest)) = raw.split_once("://") else {
        return Err(PlatformError::InvalidArgument("URL is missing a scheme"));
    };
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
        return Err(PlatformError::InvalidArgument(
            "only http:// and https:// URLs may be launched",
        ));
    }
    if rest.is_empty() || rest.starts_with(['/', '?', '#']) {
        return Err(PlatformError::InvalidArgument(
            "URL host is missing or invalid",
        ));
    }
    Ok(raw)
}

pub(crate) fn prepare_shell_http_url(url: &HttpUrl) -> Result<String, PlatformError> {
    let launch_url = url.to_launch_url().map_err(|_| {
        PlatformError::InvalidArgument("URL contains unsafe characters for shell launch")
    })?;
    let _ = validate_shell_http_url(&launch_url)?;
    Ok(launch_url)
}

pub(crate) fn resolve_explorer_exe_path() -> Result<PathBuf, PlatformError> {
    let mut buf = vec![0u16; 260];
    loop {
        // SAFETY: `buf` is valid writable UTF-16 storage for `GetSystemWindowsDirectoryW`.
        let written = unsafe { GetSystemWindowsDirectoryW(Some(&mut buf)) };
        if written == 0 {
            return Err(PlatformError::from(Error::from_win32()));
        }
        let written_usize = usize::try_from(written)
            .map_err(|_| PlatformError::InvalidArgument("Windows directory path overflow"))?;
        if written_usize < buf.len() {
            let windows_dir = PathBuf::from(OsString::from_wide(&buf[..written_usize]));
            return Ok(windows_dir.join("explorer.exe"));
        }
        if written_usize > MAX_WINDOWS_DIR_LEN {
            return Err(PlatformError::InvalidArgument(
                "Windows directory path exceeds safety limit",
            ));
        }
        let next_len = written_usize.max(buf.len().saturating_add(1));
        buf.resize(next_len, 0);
    }
}

pub(crate) fn format_explorer_select_arg(path: &Path) -> Result<String, PlatformError> {
    let raw = path
        .to_str()
        .ok_or(PlatformError::InvalidArgument("path is not valid UTF-8"))?;
    if raw.trim().is_empty() || raw.contains(|ch: char| ch.is_control() || ch == '"') {
        return Err(PlatformError::InvalidArgument(
            "explorer path must be non-empty without control characters or quotes",
        ));
    }

    let cleaned = if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        if stripped
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"UNC\"))
        {
            normalize_unc_explorer_path(&stripped[4..])?
        } else {
            normalize_drive_explorer_path(stripped)?
        }
    } else if let Some(unc) = raw.strip_prefix(r"\\") {
        normalize_unc_explorer_path(unc)?
    } else {
        normalize_drive_explorer_path(raw)?
    };

    Ok(format!("/select,\"{cleaned}\""))
}

fn normalize_unc_explorer_path(rest: &str) -> Result<String, PlatformError> {
    if rest.trim().is_empty() || rest.starts_with('\\') {
        return Err(PlatformError::InvalidArgument(
            "UNC path must specify server and share",
        ));
    }
    let trimmed = rest.trim_end_matches('\\');
    let Some((server, share_and_more)) = trimmed.split_once('\\') else {
        return Err(PlatformError::InvalidArgument(
            "UNC path must specify both server and share",
        ));
    };
    let share = share_and_more.split('\\').next().unwrap_or("");
    if server.trim().is_empty()
        || matches!(server, "." | ".." | "?")
        || server.contains(['/', ':'])
        || share.trim().is_empty()
    {
        return Err(PlatformError::InvalidArgument(
            "UNC path server and share must be non-empty",
        ));
    }
    Ok(format!("\\\\{trimmed}"))
}

fn normalize_drive_explorer_path(path: &str) -> Result<String, PlatformError> {
    let bytes = path.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return Err(PlatformError::InvalidArgument(
            "explorer path must be an absolute Windows drive or UNC path",
        ));
    }
    let drive = &path[..2];
    let after_drive = &path[2..];
    let trimmed = after_drive.trim_end_matches('\\');
    if trimmed.is_empty() {
        return Ok(format!("{drive}\\"));
    }
    Ok(format!("{drive}{trimmed}"))
}

fn shell_execute_open(file: &HSTRING, parameters: Option<&HSTRING>) -> Result<(), PlatformError> {
    let _com = OwnedComSta::acquire()?;
    // SAFETY: `_com` ensures COM is initialized on this thread, and `file` plus optional
    // `parameters` are live NUL-terminated UTF-16 `HSTRING`s for the duration of the call.
    let result = unsafe {
        let file_ptr = PCWSTR::from_raw(file.as_ptr());
        let params_ptr = parameters.map_or(PCWSTR::null(), |p| PCWSTR::from_raw(p.as_ptr()));
        ShellExecuteW(None, w!("open"), file_ptr, params_ptr, None, SW_SHOWNORMAL)
    };
    let code = result.0 as isize;
    if code <= 32 {
        return Err(PlatformError::ShellLaunchFailed { code });
    }
    Ok(())
}

impl ShellLauncher for WinShellLauncher {
    type Error = PlatformError;

    fn open_url(&self, url: &HttpUrl) -> Result<(), Self::Error> {
        let launch_url = prepare_shell_http_url(url)?;
        let wide_url = HSTRING::from(launch_url);
        shell_execute_open(&wide_url, None)
    }

    fn reveal_in_explorer(&self, path: &Path) -> Result<(), Self::Error> {
        let args = format_explorer_select_arg(path)?;
        let explorer_exe = resolve_explorer_exe_path()?;
        let wide_exe = HSTRING::from(explorer_exe.as_os_str());
        let wide_args = HSTRING::from(args);
        shell_execute_open(&wide_exe, Some(&wide_args))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn test_explorer_select_arg_formatting() {
        let arg = format_explorer_select_arg(Path::new(r"C:\My Folder\doc.txt"))
            .expect("valid path formats cleanly");
        assert_eq!(arg, "/select,\"C:\\My Folder\\doc.txt\"");

        let verbatim = format_explorer_select_arg(Path::new(r"\\?\C:\My Folder\doc.txt"))
            .expect("verbatim drive path strips prefix");
        assert_eq!(verbatim, "/select,\"C:\\My Folder\\doc.txt\"");

        let trailing_slash = format_explorer_select_arg(Path::new(r"C:\My Folder\"))
            .expect("trailing backslash on directory is trimmed");
        assert_eq!(trailing_slash, "/select,\"C:\\My Folder\"");

        // Drive roots (single or multiple backslashes, normal or verbatim) normalize to `X:\`.
        for root in [r"C:\", r"C:\\", r"C:\\\", r"\\?\C:\", r"\\?\C:\\"] {
            assert_eq!(
                format_explorer_select_arg(Path::new(root)).expect("drive root preserved"),
                "/select,\"C:\\\"",
                "root={root:?}"
            );
        }

        // UNC paths and verbatim UNC paths trim trailing backslashes cleanly.
        for (input, expected) in [
            (r"\\server\share", "/select,\"\\\\server\\share\""),
            (r"\\server\share\", "/select,\"\\\\server\\share\""),
            (
                r"\\server\share\file.txt",
                "/select,\"\\\\server\\share\\file.txt\"",
            ),
            (
                r"\\server\share\folder\",
                "/select,\"\\\\server\\share\\folder\"",
            ),
            (r"\\?\UNC\server\share\", "/select,\"\\\\server\\share\""),
            (
                r"\\?\UNC\server\share\file.txt",
                "/select,\"\\\\server\\share\\file.txt\"",
            ),
            (
                r"\\?\UNC\server\share\folder\",
                "/select,\"\\\\server\\share\\folder\"",
            ),
        ] {
            assert_eq!(
                format_explorer_select_arg(Path::new(input)).expect("UNC path formats cleanly"),
                expected,
                "input={input:?}"
            );
        }

        for invalid in [
            "",
            "   ",
            "foo.txt",
            r"sub\a.txt",
            r"\root\a.txt",
            "C:",
            "C:foo.txt",
            r"\\?\C:foo.txt",
            r"\\?\foo\bar.txt",
            "C:/dir/file.txt",
            "https://evil.example",
            "https://evil.example/path",
            "shell:::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
            r"\\.\C:\Windows\notepad.exe",
            r"\\?\",
            r"\\?\   ",
            r"\\?\UNC\",
            r"\\?\UNC\   ",
            r"\\",
            r"\\\",
            r"\\server",
            r"\\server\\share",
            r"\\?\UNC\server\",
            "C:\\bad\"quote\\doc.txt",
            "C:\\bad\0nul\\doc.txt",
            "C:\\bad\nline\\doc.txt",
            "C:\\bad\rcr\\doc.txt",
            "C:\\bad\ttab\\doc.txt",
        ] {
            assert!(
                format_explorer_select_arg(Path::new(invalid)).is_err(),
                "expected invalid path {invalid:?} to be rejected"
            );
        }
    }

    #[test]
    fn test_shell_url_validation() {
        assert_eq!(
            validate_shell_http_url("https://example.com/path?a=1").expect("valid https"),
            "https://example.com/path?a=1"
        );
        assert_eq!(
            validate_shell_http_url("HTTP://example.com").expect("valid uppercase http"),
            "HTTP://example.com"
        );
        for invalid in [
            "",
            "file:///C:/Windows/calc.exe",
            "javascript:alert(1)",
            "https://example.com/\0bad",
            "https://example.com/\r\nbad",
            "https://example.com/?q=\" --evil-flag",
            "https://example.com/?q=\"quoted\"",
            "https://example.com/?q=<script>",
            "https://example.com/?q=a>b",
            "https://example.com/?q=`whoami`",
            "https://example.com/a\\b",
            "https://example.com/café",
            " https://example.com",
            "http://",
            "https:///leading-slash",
        ] {
            assert!(
                validate_shell_http_url(invalid).is_err(),
                "expected unsafe URL {invalid:?} to be rejected"
            );
        }

        // Valid URLs with non-ASCII path/IDN host are encoded to ASCII RFC 3986 form cleanly.
        let encoded = prepare_shell_http_url(
            &HttpUrl::parse("https://münchen.de/café?x=1").expect("valid http url"),
        )
        .expect("encodes to safe ASCII launch URL");
        assert_eq!(encoded, "https://xn--mnchen-3ya.de/caf%C3%A9?x=1");

        // URLs containing shell-sensitive characters that parse into HttpUrl are still rejected
        // by prepare_shell_http_url and WinShellLauncher::open_url before ShellExecuteW runs.
        let launcher = WinShellLauncher::new();
        for dangerous in [
            "https://example.com/?q=\"quoted\"",
            "https://example.com/?q=<tag>",
            "https://example.com/?q=a>b",
            "https://example.com/?q=`cmd`",
        ] {
            let parsed = HttpUrl::parse(dangerous).expect("parses as HttpUrl");
            assert!(
                prepare_shell_http_url(&parsed).is_err(),
                "expected prepare_shell_http_url to reject {dangerous:?}"
            );
            assert!(
                matches!(
                    launcher.open_url(&parsed),
                    Err(PlatformError::InvalidArgument(_))
                ),
                "expected open_url to reject {dangerous:?} without launching"
            );
        }
    }

    #[test]
    fn test_resolve_explorer_exe_path_returns_existing_windows_explorer() {
        let explorer = resolve_explorer_exe_path().expect("resolves explorer.exe path");
        assert!(
            explorer.is_absolute(),
            "explorer path must be absolute: {}",
            explorer.display()
        );
        assert!(
            explorer.is_file(),
            "explorer.exe must exist on disk: {}",
            explorer.display()
        );
        let lower = explorer.to_string_lossy().to_ascii_lowercase();
        assert!(
            lower.ends_with(r"\explorer.exe"),
            "expected path ending in \\explorer.exe, got {lower}"
        );
    }
}
