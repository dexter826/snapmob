// Window styles and DWM settings need Win32 FFI; callers supply a borrowed handle.
#![allow(unsafe_code)]

use raw_window_handle::{RawWindowHandle, WindowHandle};
use windows::{
    Win32::{
        Foundation::{ERROR_SUCCESS, GetLastError, HWND, POINT, SetLastError},
        Graphics::{
            Dwm::{
                DWMSBT_MAINWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
                DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmExtendFrameIntoClientArea,
                DwmSetWindowAttribute,
            },
            Gdi::{
                GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
                MonitorFromWindow,
            },
        },
        System::Threading::GetCurrentThreadId,
        UI::{
            Controls::MARGINS,
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
            Input::KeyboardAndMouse::{GetFocus, SetFocus},
            Shell::SetCurrentProcessExplicitAppUserModelID,
            WindowsAndMessaging::{
                GWL_EXSTYLE, GetCursorPos, GetForegroundWindow, GetWindowLongW,
                GetWindowThreadProcessId, IsWindowVisible, MB_ICONERROR, MB_OK, MessageBoxW,
                SW_HIDE, SW_SHOW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
                SWP_NOZORDER, SetForegroundWindow, SetWindowLongW, SetWindowPos, ShowWindow,
                WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
            },
        },
    },
    core::{BOOL, Error, HSTRING, w},
};

use super::PlatformError;

/// Sets the Windows shell identity before the application creates its windows.
///
/// # Errors
/// Returns the Win32 error if the shell rejects the application ID.
pub fn initialize_app() -> Result<(), PlatformError> {
    // SAFETY: The ID is a null-terminated static wide string.
    unsafe { SetCurrentProcessExplicitAppUserModelID(w!("MOB.RayMOB")) }?;
    Ok(())
}

/// Displays an error even when the Windows GUI application has no console.
pub fn show_error(message: &str) {
    let message = HSTRING::from(message);
    // SAFETY: Both strings are null-terminated and valid until the call returns.
    unsafe { MessageBoxW(None, &message, w!("RayMOB"), MB_OK | MB_ICONERROR) };
}

/// A non-owning, UI-thread-only reference to a window managed by the caller.
#[derive(Clone, Copy)]
pub struct WindowController {
    hwnd: HWND,
}

impl WindowController {
    /// # Errors
    /// Returns an error if the handle does not name a Win32 window on this thread.
    pub fn new(handle: WindowHandle<'_>) -> Result<Self, PlatformError> {
        let RawWindowHandle::Win32(raw) = handle.as_raw() else {
            return Err(PlatformError::InvalidWindowHandle);
        };
        let controller = Self {
            hwnd: HWND(raw.hwnd.get() as *mut _),
        };
        controller.live_hwnd()?;
        Ok(controller)
    }

    fn live_hwnd(self) -> Result<HWND, PlatformError> {
        // SAFETY: Win32 validates the window value, and no process ID output is requested.
        if unsafe { GetWindowThreadProcessId(self.hwnd, None) == GetCurrentThreadId() } {
            Ok(self.hwnd)
        } else {
            Err(PlatformError::InvalidWindowHandle)
        }
    }

    /// Configures the initially hidden window and returns whether Mica was enabled.
    ///
    /// # Errors
    /// Returns an error if the taskbar/window style could not be applied.
    pub fn configure(&self) -> Result<bool, PlatformError> {
        const ATTRIBUTE_SIZE: u32 = 4;
        let hwnd = self.live_hwnd()?;
        // SAFETY: The HWND is live on this UI thread. Zero can be a valid previous style.
        unsafe {
            SetLastError(ERROR_SUCCESS);
            let style = GetWindowLongW(hwnd, GWL_EXSTYLE);
            if style == 0 && GetLastError() != ERROR_SUCCESS {
                return Err(Error::from_win32().into());
            }
            let style =
                (u32::from_ne_bytes(style.to_ne_bytes()) | WS_EX_TOOLWINDOW.0) & !WS_EX_APPWINDOW.0;
            SetLastError(ERROR_SUCCESS);
            if SetWindowLongW(hwnd, GWL_EXSTYLE, i32::from_ne_bytes(style.to_ne_bytes())) == 0
                && GetLastError() != ERROR_SUCCESS
            {
                return Err(Error::from_win32().into());
            }
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOSIZE | SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            )?;
        }

        let dark = BOOL(1);
        let corners = DWMWCP_ROUND;
        let backdrop = DWMSBT_MAINWINDOW;
        let margins = MARGINS {
            cxLeftWidth: -1,
            ..Default::default()
        };
        // SAFETY: The HWND is live and all attributes point to their documented 4-byte types.
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&raw const dark).cast(),
                ATTRIBUTE_SIZE,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&raw const corners).cast(),
                ATTRIBUTE_SIZE,
            );
            Ok(
                DwmExtendFrameIntoClientArea(hwnd, &raw const margins).is_ok()
                    && DwmSetWindowAttribute(
                        hwnd,
                        DWMWA_SYSTEMBACKDROP_TYPE,
                        (&raw const backdrop).cast(),
                        ATTRIBUTE_SIZE,
                    )
                    .is_ok(),
            )
        }
    }

    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.live_hwnd().is_ok_and(|hwnd| {
            // SAFETY: Win32 has just validated the HWND on this thread.
            unsafe { IsWindowVisible(hwnd) }.as_bool()
        })
    }

    /// Centers on the foreground window's monitor, falling back to the pointer monitor.
    ///
    /// # Errors
    /// Returns an error if Windows cannot position the window or refuses keyboard focus.
    pub fn show_centered(&self, width: i32, height: i32) -> Result<(), PlatformError> {
        const _: () = assert!(size_of::<MONITORINFO>() == 40);
        let hwnd = self.live_hwnd()?;
        let mut area = MONITORINFO {
            cbSize: 40,
            ..Default::default()
        };
        let (mut dpi_x, mut dpi_y) = (96, 96);
        // SAFETY: The output structures are initialized and monitor handles are borrowed from Windows.
        unsafe {
            let foreground = GetForegroundWindow();
            let monitor = if foreground.0.is_null() || foreground == hwnd {
                let mut cursor = POINT::default();
                GetCursorPos(&raw mut cursor)?;
                MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST)
            } else {
                MonitorFromWindow(foreground, MONITOR_DEFAULTTONEAREST)
            };
            GetMonitorInfoW(monitor, &raw mut area).ok()?;
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &raw mut dpi_x, &raw mut dpi_y);
        }
        let area = area.rcWork;
        let (work_width, work_height) = (area.right - area.left, area.bottom - area.top);
        let width = scaled_size(width, dpi_x, work_width);
        let height = scaled_size(height, dpi_y, work_height);

        // SAFETY: The HWND is live on this thread and the dimensions fit the selected work area.
        let focused = unsafe {
            SetWindowPos(
                hwnd,
                None,
                area.left + (work_width - width) / 2,
                area.top + (work_height - height) / 2,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )?;
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            if GetForegroundWindow() == hwnd {
                let _ = SetFocus(Some(hwnd));
            }
            GetForegroundWindow() == hwnd && GetFocus() == hwnd
        };
        confirm_foreground(focused, || self.hide())
    }

    pub fn hide(&self) {
        if let Ok(hwnd) = self.live_hwnd() {
            // SAFETY: Win32 has just validated the HWND on this thread.
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
    }
}

fn scaled_size(logical: i32, dpi: u32, work_area: i32) -> i32 {
    let physical = i64::from(logical) * i64::from(dpi) / 96;
    let limit = work_area.saturating_mul(9) / 10;
    i32::try_from(physical.clamp(1, i64::from(limit.max(1)))).unwrap_or(1)
}

fn confirm_foreground(focused: bool, hide: impl FnOnce()) -> Result<(), PlatformError> {
    if focused {
        Ok(())
    } else {
        hide();
        Err(PlatformError::ForegroundDenied)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denied_foreground_hides_the_popup_and_returns_an_error() {
        let mut hidden = false;
        let result = confirm_foreground(false, || hidden = true);
        assert!(matches!(result, Err(PlatformError::ForegroundDenied)));
        assert!(hidden);
    }

    #[test]
    fn confirmed_foreground_keeps_the_popup_open() {
        let mut hidden = false;
        assert!(confirm_foreground(true, || hidden = true).is_ok());
        assert!(!hidden);
    }
}
