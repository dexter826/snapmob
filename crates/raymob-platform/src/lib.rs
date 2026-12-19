#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use windows::{Hotkey, PlatformError, WindowController, initialize_app, show_error};
