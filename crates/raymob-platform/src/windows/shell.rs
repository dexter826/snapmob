// ShellExecuteW integration for opening HTTP(S) URLs and revealing paths in Explorer.
#![allow(unsafe_code)]

use std::path::Path;

use raymob_core::{domain::HttpUrl, ports::ShellLauncher};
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
    let normalized = if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        if let Some(unc) = stripped.strip_prefix(r"UNC\") {
            format!("\\\\{unc}")
        } else {
            stripped.to_owned()
        }
    } else {
        raw.to_owned()
    };
    // Strip trailing backslashes on non-root paths so the closing `"` cannot be escaped as `\"`.
    let cleaned = if normalized.len() > 3 && !normalized.starts_with(r"\\") {
        normalized.trim_end_matches('\\')
    } else {
        normalized.as_str()
    };
    Ok(format!("/select,\"{cleaned}\""))
}

fn shell_execute_open(file: PCWSTR, parameters: PCWSTR) -> Result<(), PlatformError> {
    // SAFETY: `file` and `parameters` are valid NUL-terminated UTF-16 strings (or null) for the call.
    let result = unsafe { ShellExecuteW(None, w!("open"), file, parameters, None, SW_SHOWNORMAL) };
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
        shell_execute_open(PCWSTR(wide_url.as_ptr()), PCWSTR::null())
    }

    fn reveal_in_explorer(&self, path: &Path) -> Result<(), Self::Error> {
        let args = format_explorer_select_arg(path)?;
        let wide_args = HSTRING::from(args);
        shell_execute_open(w!("explorer.exe"), PCWSTR(wide_args.as_ptr()))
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

        for invalid in [
            "",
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
