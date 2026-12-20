#[cfg(windows)]
mod error;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use error::PlatformError;
#[cfg(windows)]
pub use windows::{
    Hotkey, SingleInstanceGuard, WinAppInfoProvider, WinDpapiSecretStore, WinShellLauncher,
    WinStartupManager, WindowController, WindowTarget, initialize_app, show_error,
};
