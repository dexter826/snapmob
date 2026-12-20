mod dib;
mod reader;
mod suppressor;
mod watcher;

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use dib::dib_to_rgba;
pub(crate) use reader::{
    CF_DIB, CF_HDROP, CF_UNICODETEXT, open_clipboard_with_retry, register_clipboard_format,
};
pub use suppressor::SelfWriteSuppressor;
pub use watcher::WinClipboardWatcher;
