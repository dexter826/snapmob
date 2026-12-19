mod hotkey;
mod raii;
mod window_ctrl;

pub use hotkey::Hotkey;
pub use window_ctrl::{WindowController, initialize_app, show_error};

#[derive(Debug, thiserror::Error)]
pub enum PlatformError {
    #[error(transparent)]
    Windows(#[from] ::windows::core::Error),
    #[error("could not start the hotkey thread: {0}")]
    HotkeyThread(#[from] std::io::Error),
    #[error("a hotkey is already registered")]
    HotkeyAlreadyRegistered,
    #[error("the hotkey thread stopped during startup")]
    HotkeyThreadStopped,
    #[error("expected a Win32 window handle")]
    InvalidWindowHandle,
    #[error("Windows did not give RayMOB keyboard focus")]
    ForegroundDenied,
}
