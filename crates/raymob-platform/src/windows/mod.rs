mod app_info;
mod dpapi;
mod hotkey;
mod raii;
mod shell;
mod single_instance;
mod startup;
mod window_ctrl;

use std::num::NonZeroIsize;

use ::windows::Win32::Foundation::HWND;

pub use crate::error::PlatformError;
pub use app_info::WinAppInfoProvider;
pub use dpapi::WinDpapiSecretStore;
pub use hotkey::Hotkey;
pub use shell::WinShellLauncher;
pub use single_instance::SingleInstanceGuard;
pub use startup::WinStartupManager;
pub use window_ctrl::{WindowController, initialize_app, show_error};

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

    #[allow(
        dead_code,
        reason = "Used by Task 6 hotkey, paste, and window adapters"
    )]
    pub(crate) fn from_hwnd(hwnd: HWND) -> Option<Self> {
        NonZeroIsize::new(hwnd.0 as isize).map(Self)
    }

    pub(crate) const fn as_hwnd(self) -> HWND {
        HWND(self.0.get() as *mut core::ffi::c_void)
    }
}
