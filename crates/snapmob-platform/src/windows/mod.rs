mod app_info;
mod clipboard;
mod dpapi;
mod hotkey;
mod http_client;
mod link_preview;
mod paste;
mod raii;
mod shell;
mod single_instance;
mod startup;
mod update_check;
mod window_ctrl;

use std::num::NonZeroIsize;

use ::windows::Win32::Foundation::HWND;

pub use crate::error::PlatformError;
pub use app_info::WinAppInfoProvider;
pub use clipboard::{SelfWriteSuppressor, WinClipboardWatcher};
pub use dpapi::WinDpapiSecretStore;
pub use hotkey::{WinHotkeyManager, select_backend};
pub use link_preview::WinLinkPreviewFetcher;
pub use paste::WinPasteEngine;
pub use shell::WinShellLauncher;
pub use single_instance::SingleInstanceGuard;
pub use startup::WinStartupManager;
pub use update_check::HttpUpdateReleaseFetcher;
pub use window_ctrl::{
    DEFAULT_POPUP_LOGICAL_SIZE, Rect, WinWindowController, compute_centered_rect, initialize_app,
    show_error,
};

/// Non-null Win32 `HWND` identifier reusable across platform ports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WindowTarget(NonZeroIsize);

impl WindowTarget {
    #[must_use]
    pub const fn new(raw: NonZeroIsize) -> Self {
        Self(raw)
    }

    #[must_use]
    pub const fn from_raw(raw: isize) -> Option<Self> {
        match NonZeroIsize::new(raw) {
            Some(value) => Some(Self(value)),
            None => None,
        }
    }

    #[must_use]
    pub const fn as_raw(self) -> isize {
        self.0.get()
    }

    #[must_use]
    pub const fn as_non_zero(self) -> NonZeroIsize {
        self.0
    }

    pub(crate) fn from_hwnd(hwnd: HWND) -> Option<Self> {
        NonZeroIsize::new(hwnd.0 as isize).map(Self)
    }

    pub(crate) const fn as_hwnd(self) -> HWND {
        HWND(self.0.get() as *mut core::ffi::c_void)
    }
}
