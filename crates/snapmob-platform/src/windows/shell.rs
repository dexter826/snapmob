// ShellExecuteW integration for opening HTTP(S) URLs and revealing paths in Explorer.
#![allow(unsafe_code)]

use std::path::Path;

use snapmob_core::{domain::HttpUrl, ports::ShellLauncher};
use windows::{
    Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    core::{HSTRING, PCWSTR, w},
};

use super::PlatformError;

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
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains(|ch: char| ch.is_control() || ch.is_whitespace() || ch == '\0')
    {
        return Err(PlatformError::InvalidArgument(
            "URL contains control, whitespace, or NUL characters",
        ));
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(PlatformError::InvalidArgument("URL is missing a scheme"));
    };
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
        return Err(PlatformError::InvalidArgument(
            "only http:// and https:// URLs may be launched",
        ));
    }
    if rest.is_empty() || rest.starts_with(['/', '\\', '?', '#']) || rest.contains('\\') {
        return Err(PlatformError::InvalidArgument(
            "URL host is missing or invalid",
        ));
    }
    Ok(trimmed)
}

pub(crate) fn format_explorer_select_arg(path: &Path) -> Result<String, PlatformError> {
    let raw = path
        .to_str()
        .ok_or(PlatformError::InvalidArgument("path is not valid UTF-8"))?;
    if raw.trim().is_empty() || raw.contains(['\0', '"', '\r', '\n']) {
        return Err(PlatformError::InvalidArgument(
            "explorer path must be non-empty without NUL, quotes, or line breaks",
        ));
    }

    let cleaned = if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        if stripped
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"UNC\"))
        {
            normalize_unc_explorer_path(&stripped[4..])?
        } else {
            normalize_non_unc_explorer_path(stripped)?
        }
    } else if let Some(unc) = raw.strip_prefix(r"\\") {
        normalize_unc_explorer_path(unc)?
    } else {
        normalize_non_unc_explorer_path(raw)?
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
    if server.trim().is_empty() || share_and_more.trim_matches('\\').trim().is_empty() {
        return Err(PlatformError::InvalidArgument(
            "UNC path server and share must be non-empty",
        ));
    }
    Ok(format!("\\\\{trimmed}"))
}

fn normalize_non_unc_explorer_path(path: &str) -> Result<String, PlatformError> {
    if path.trim().is_empty() {
        return Err(PlatformError::InvalidArgument(
            "explorer path must not be empty after stripping prefix",
        ));
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = &path[..2];
        let after_drive = &path[2..];
        if after_drive.starts_with('\\') {
            let trimmed = after_drive.trim_end_matches('\\');
            if trimmed.is_empty() {
                return Ok(format!("{drive}\\"));
            }
            return Ok(format!("{drive}{trimmed}"));
        }
        return Ok(format!("{drive}{}", after_drive.trim_end_matches('\\')));
    }
    let trimmed = path.trim_end_matches('\\');
    if trimmed.trim().is_empty() {
        return Err(PlatformError::InvalidArgument(
            "explorer path must not consist only of separators",
        ));
    }
    Ok(trimmed.to_owned())
}

fn shell_execute_open(file: &HSTRING, parameters: Option<&HSTRING>) -> Result<(), PlatformError> {
    // SAFETY: `file` and optional `parameters` are live NUL-terminated UTF-16 `HSTRING`s for the call.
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
        let validated = validate_shell_http_url(url.as_str())?;
        let wide_url = HSTRING::from(validated);
        shell_execute_open(&wide_url, None)
    }

    fn reveal_in_explorer(&self, path: &Path) -> Result<(), Self::Error> {
        let args = format_explorer_select_arg(path)?;
        let wide_exe = HSTRING::from("explorer.exe");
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
                r"\\server\share\folder\",
                "/select,\"\\\\server\\share\\folder\"",
            ),
            (r"\\?\UNC\server\share\", "/select,\"\\\\server\\share\""),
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
            r"\\?\",
            r"\\?\   ",
            r"\\?\UNC\",
            r"\\?\UNC\   ",
            r"\\",
            r"\\\",
            r"\\server",
            r"\\?\UNC\server\",
            "C:\\bad\"quote\\doc.txt",
            "C:\\bad\0nul\\doc.txt",
            "C:\\bad\nline\\doc.txt",
            "C:\\bad\rcr\\doc.txt",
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
            "http://",
            "https:///leading-slash",
        ] {
            assert!(
                validate_shell_http_url(invalid).is_err(),
                "expected unsafe URL {invalid:?} to be rejected"
            );
        }
    }
}
