#[cfg(windows)]
mod error;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use error::PlatformError;
#[cfg(windows)]
pub use windows::{
    DEFAULT_POPUP_LOGICAL_SIZE, Hotkey, Rect, SelfWriteSuppressor, SingleInstanceGuard,
    WinAppInfoProvider, WinClipboardWatcher, WinDpapiSecretStore, WinHotkeyManager, WinPasteEngine,
    WinShellLauncher, WinStartupManager, WinWindowController, WindowController, WindowTarget,
    compute_centered_rect, initialize_app, select_backend, show_error,
};
