#[derive(Debug, thiserror::Error)]
pub enum PlatformError {
    #[error(transparent)]
    Windows(#[from] ::windows::core::Error),
    #[error("could not start the hotkey thread: {0}")]
    HotkeyThread(#[source] std::io::Error),
    #[error("a hotkey is already registered")]
    HotkeyAlreadyRegistered,
    #[error("the hotkey thread stopped")]
    HotkeyThreadStopped,
    #[error("timed out waiting for the hotkey thread to rebind")]
    HotkeyRebindTimeout,
    #[error("expected a Win32 window handle")]
    InvalidWindowHandle,
    #[error("Windows did not give SnapMOB keyboard focus")]
    ForegroundDenied,
    #[error("could not start the single-instance wake thread: {0}")]
    SingleInstanceThread(#[source] std::io::Error),
    #[error("the single-instance wake thread stopped during startup")]
    SingleInstanceStopped,
    #[error("could not start the clipboard watcher thread: {0}")]
    ClipboardThread(#[source] std::io::Error),
    #[error("the clipboard watcher thread stopped during startup")]
    ClipboardThreadStopped,
    #[error("could not start the theme watcher thread: {0}")]
    ThemeThread(#[source] std::io::Error),
    #[error("the theme watcher thread stopped during startup")]
    ThemeThreadStopped,
    #[error("Windows rejected the synthetic paste input")]
    PasteSendInputFailed,
    #[error("invalid platform argument: {0}")]
    InvalidArgument(&'static str),
    #[error("internal platform error: {0}")]
    Internal(&'static str),
    #[error("Windows shell launch failed with code {code}")]
    ShellLaunchFailed { code: isize },
    #[error("could not decode or validate icon image")]
    InvalidImageData,
    #[error("platform I/O error: {0}")]
    Io(#[source] std::io::Error),
}
