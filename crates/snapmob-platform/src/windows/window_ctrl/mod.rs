// Window styles, focus management, and shell identity require Win32 FFI.
#![allow(unsafe_code)]

mod backdrop;
mod monitor;
mod theme_watcher;

#[cfg(test)]
mod tests;

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use crossbeam_channel::Receiver;
use raw_window_handle::{RawWindowHandle, WindowHandle};
use snapmob_core::{
    config::{AppearanceConfig, BackdropMode},
    ports::WindowController as WindowControllerPort,
};
use windows::{
    Win32::{
        Foundation::{ERROR_SUCCESS, GetLastError, HWND, SetLastError},
        System::Threading::GetCurrentThreadId,
        UI::{
            Input::KeyboardAndMouse::{GetFocus, SetFocus},
            Shell::SetCurrentProcessExplicitAppUserModelID,
            WindowsAndMessaging::{
                GWL_EXSTYLE, GetForegroundWindow, GetWindowLongW, GetWindowThreadProcessId,
                IsWindowVisible, MB_ICONERROR, MB_OK, MessageBoxW, SW_HIDE, SW_SHOW,
                SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
                SetForegroundWindow, SetWindowLongW, SetWindowPos, ShowWindow, WS_EX_APPWINDOW,
                WS_EX_TOOLWINDOW,
            },
        },
    },
    core::{Error, HSTRING, w},
};

pub(crate) use self::backdrop::read_system_is_dark;
pub use self::monitor::{Rect, compute_centered_rect};
use self::{
    backdrop::apply_dwm_theme_and_backdrop,
    monitor::{compute_centered_rect_xy, query_target_monitor},
    theme_watcher::ThemeWatcher,
};
use crate::windows::{PlatformError, WindowTarget};

/// Default logical size (in 96-DPI logical pixels) for the `SnapMOB` popup window.
pub const DEFAULT_POPUP_LOGICAL_SIZE: (i32, i32) = (820, 540);

/// Sets the Windows shell identity before the application creates its windows.
///
/// # Errors
/// Returns the Win32 error if the shell rejects the application ID.
pub fn initialize_app() -> Result<(), PlatformError> {
    // SAFETY: The ID is a null-terminated static wide string.
    unsafe { SetCurrentProcessExplicitAppUserModelID(w!("MOB.SnapMOB")) }?;
    Ok(())
}

/// Displays an error even when the Windows GUI application has no console.
pub fn show_error(message: &str) {
    let message = HSTRING::from(message);
    // SAFETY: Both strings are null-terminated and valid until the call returns.
    unsafe { MessageBoxW(None, &message, w!("SnapMOB"), MB_OK | MB_ICONERROR) };
}

fn apply_tool_window_style(hwnd: HWND) -> Result<(), PlatformError> {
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
    Ok(())
}

pub(super) fn confirm_foreground(focused: bool, hide: impl FnOnce()) -> Result<(), PlatformError> {
    if focused {
        Ok(())
    } else {
        hide();
        Err(PlatformError::ForegroundDenied)
    }
}

/// Thread-safe overlay focus-loss guard blocking `WA_INACTIVE` auto-hide while an in-app modal or
/// popover (such as the Settings overlay or Clear History confirmation) is open.
#[derive(Default)]
pub(crate) struct OverlayGuard(AtomicBool);

impl OverlayGuard {
    pub(crate) fn set_open(&self, open: bool) {
        self.0.store(open, Ordering::Release);
    }

    pub(crate) fn should_hide_on_deactivate(&self) -> bool {
        !self.0.load(Ordering::Acquire)
    }
}

const fn encode_backdrop(mode: BackdropMode) -> u8 {
    match mode {
        BackdropMode::Solid => 0,
        BackdropMode::Mica => 1,
        BackdropMode::Acrylic => 2,
    }
}

const fn decode_backdrop(code: u8) -> BackdropMode {
    match code {
        1 => BackdropMode::Mica,
        2 => BackdropMode::Acrylic,
        _ => BackdropMode::Solid,
    }
}

/// Full Task 6 multi-monitor, DPI-aware, DWM backdrop and system-theme [`WindowControllerPort`]
/// implementation for the `SnapMOB` popup window.
pub struct WinWindowController {
    hwnd: HWND,
    logical_size: (i32, i32),
    effective_backdrop: AtomicU8,
    overlay_guard: OverlayGuard,
    theme_watcher: ThemeWatcher,
}

impl WinWindowController {
    /// Creates a controller with [`DEFAULT_POPUP_LOGICAL_SIZE`] (`820x540`).
    ///
    /// # Errors
    /// Returns an error if `handle` is not a Win32 window on this thread, tool-window styling
    /// fails, or the theme watcher thread cannot start.
    pub fn new(handle: WindowHandle<'_>) -> Result<Self, PlatformError> {
        Self::with_logical_size(handle, DEFAULT_POPUP_LOGICAL_SIZE)
    }

    /// Creates a controller with a custom logical popup size (in 96-DPI logical pixels).
    ///
    /// # Errors
    /// Returns an error if `handle` is not a Win32 window on this thread, tool-window styling
    /// fails, or the theme watcher thread cannot start.
    pub fn with_logical_size(
        handle: WindowHandle<'_>,
        logical_size: (i32, i32),
    ) -> Result<Self, PlatformError> {
        let RawWindowHandle::Win32(raw) = handle.as_raw() else {
            return Err(PlatformError::InvalidWindowHandle);
        };
        let hwnd = HWND(raw.hwnd.get() as *mut _);
        // SAFETY: Win32 validates the window value and no process ID output is requested.
        if unsafe { GetWindowThreadProcessId(hwnd, None) != GetCurrentThreadId() } {
            return Err(PlatformError::InvalidWindowHandle);
        }
        apply_tool_window_style(hwnd)?;
        let theme_watcher = ThemeWatcher::start()?;
        Ok(Self {
            hwnd,
            logical_size,
            effective_backdrop: AtomicU8::new(encode_backdrop(BackdropMode::Solid)),
            overlay_guard: OverlayGuard::default(),
            theme_watcher,
        })
    }

    fn live_hwnd(&self) -> Result<HWND, PlatformError> {
        // SAFETY: Win32 validates the window value, and no process ID output is requested.
        if unsafe { GetWindowThreadProcessId(self.hwnd, None) == GetCurrentThreadId() } {
            Ok(self.hwnd)
        } else {
            Err(PlatformError::InvalidWindowHandle)
        }
    }

    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.live_hwnd().is_ok_and(|hwnd| {
            // SAFETY: Win32 has just validated the HWND on this thread.
            unsafe { IsWindowVisible(hwnd) }.as_bool()
        })
    }

    /// Returns the effective DWM backdrop currently applied (used by GPUI to choose the window
    /// surface opacity for the active material).
    #[must_use]
    pub fn effective_backdrop(&self) -> BackdropMode {
        decode_backdrop(self.effective_backdrop.load(Ordering::Acquire))
    }

    /// Marks an in-app overlay (Settings / confirmation modal) as open or closed to guard
    /// against `WA_INACTIVE` auto-hide.
    pub fn set_overlay_open(&self, open: bool) {
        self.overlay_guard.set_open(open);
    }

    /// Returns `true` if `WA_INACTIVE` focus loss should auto-hide the popup window.
    #[must_use]
    pub fn should_hide_on_deactivate(&self) -> bool {
        self.overlay_guard.should_hide_on_deactivate()
    }

    /// Applies DWM dark/light frame, rounded corners, and system backdrop according to
    /// `appearance`, falling back gracefully to solid if DWM backdrop or Windows transparency
    /// is unavailable. Returns the effective backdrop that was applied.
    ///
    /// # Errors
    /// Returns [`PlatformError::InvalidWindowHandle`] if the window is no longer valid on this thread.
    pub fn apply_theme_and_backdrop(
        &self,
        appearance: AppearanceConfig,
    ) -> Result<BackdropMode, PlatformError> {
        let hwnd = self.live_hwnd()?;
        let effective = apply_dwm_theme_and_backdrop(hwnd, appearance);
        self.effective_backdrop
            .store(encode_backdrop(effective), Ordering::Release);
        Ok(effective)
    }
}

impl WindowControllerPort for WinWindowController {
    type Error = PlatformError;
    type Target = WindowTarget;

    fn capture_target(&self) -> Option<Self::Target> {
        // SAFETY: GetForegroundWindow takes no parameters.
        let fg = unsafe { GetForegroundWindow() };
        if fg.0.is_null() || fg == self.hwnd {
            return None;
        }
        WindowTarget::from_hwnd(fg)
    }

    fn show(&self, target: Option<&Self::Target>) -> Result<(), Self::Error> {
        let hwnd = self.live_hwnd()?;
        let (work_area, dpi_x, dpi_y) = query_target_monitor(hwnd, target)?;
        let rect = compute_centered_rect_xy(work_area, dpi_x, dpi_y, self.logical_size);

        // SAFETY: `hwnd` is live on this thread and `rect` is clamped strictly inside `work_area`.
        let focused = unsafe {
            SetWindowPos(
                hwnd,
                None,
                rect.left,
                rect.top,
                rect.width(),
                rect.height(),
                SWP_NOACTIVATE | SWP_NOZORDER,
            )?;
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            if GetForegroundWindow() == hwnd {
                let _ = SetFocus(Some(hwnd));
            }
            GetForegroundWindow() == hwnd && GetFocus() == hwnd
        };
        confirm_foreground(focused, || {
            let _ = self.hide();
        })
    }

    fn hide(&self) -> Result<(), Self::Error> {
        let hwnd = self.live_hwnd()?;
        // SAFETY: `hwnd` has just been validated on this thread.
        let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        Ok(())
    }

    fn apply_appearance(&self, appearance: AppearanceConfig) -> Result<(), Self::Error> {
        self.apply_theme_and_backdrop(appearance).map(|_| ())
    }

    fn system_is_dark(&self) -> Result<bool, Self::Error> {
        read_system_is_dark()
    }

    fn system_theme_changes(&self) -> &Receiver<bool> {
        &self.theme_watcher.changes_rx
    }
}
