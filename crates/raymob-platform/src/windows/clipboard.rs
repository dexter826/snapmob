// Clipboard watcher and Win32 clipboard format parsing require Win32 DataExchange/Shell FFI.
#![allow(unsafe_code)]

use std::{
    ffi::OsString,
    io::Cursor,
    marker::PhantomData,
    os::windows::ffi::OsStringExt,
    panic::catch_unwind,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crossbeam_channel::{Receiver, Sender, bounded};
use image::{ImageFormat, ImageReader, Limits};
use parking_lot::{Mutex, RwLock};
use raymob_core::{
    domain::{ClipboardSnapshot, ExeName, RgbaImage, SourceAppInfo},
    ports::{AppInfoProvider, ClipboardEvent, ClipboardWatcher},
};
use windows::{
    Win32::{
        Foundation::{
            ERROR_SUCCESS, GetLastError, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, SetLastError,
            WAIT_EVENT, WPARAM,
        },
        Graphics::Gdi::{BI_BITFIELDS, BI_RGB},
        System::{
            DataExchange::{
                GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable,
                RegisterClipboardFormatW,
            },
            LibraryLoader::GetModuleHandleW,
            Threading::INFINITE,
        },
        UI::{
            Shell::{DragQueryFileW, HDROP},
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DispatchMessageW, GWLP_USERDATA,
                GetWindowLongPtrW, HWND_MESSAGE, MSG, MWMO_INPUTAVAILABLE,
                MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
                SetWindowLongPtrW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
                WM_CLIPBOARDUPDATE, WM_QUIT,
            },
        },
    },
    core::{Error as WinError, HSTRING, w},
};

use super::{
    PlatformError, WinAppInfoProvider,
    raii::{
        ClipboardGuard, ClipboardListenerGuard, GlobalLockGuard, OwnedHandle, OwnedHwnd,
        OwnedWindowClass,
    },
};

pub(crate) const CF_DIB: u32 = 8;
pub(crate) const CF_UNICODETEXT: u32 = 13;
pub(crate) const CF_HDROP: u32 = 15;
pub(crate) const CF_DIBV5: u32 = 17;

pub(crate) const PRIVACY_EXCLUDE_MONITOR: &str = "ExcludeClipboardContentFromMonitorProcessing";
pub(crate) const PRIVACY_VIEWER_IGNORE: &str = "Clipboard Viewer Ignore";
pub(crate) const PRIVACY_CAN_INCLUDE_HISTORY: &str = "CanIncludeInClipboardHistory";

const OFFICE_AND_RICH_TEXT_FORMATS: [&str; 5] = [
    "XML Spreadsheet",
    "Biff12",
    "Csv",
    "Rich Text Format",
    "HTML Format",
];

pub(crate) const OPEN_CLIPBOARD_MAX_ATTEMPTS: usize = 5;
pub(crate) const OPEN_CLIPBOARD_RETRY_DELAY: Duration = Duration::from_millis(15);

const MIB: usize = 1024 * 1024;
pub(crate) const MAX_IMAGE_SIDE: u32 = 16_384;
pub(crate) const MAX_PIXELS_BYTES: usize = 128 * MIB;
const MAX_PNG_BYTES: usize = 136 * MIB;
const MAX_DIB_BYTES: usize = 136 * MIB;
const MAX_TEXT_BYTES: usize = 32 * MIB;
const MAX_HDROP_FILES: u32 = 10_000;
const EVENT_CHANNEL_CAPACITY: usize = 64;

static CLASS_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Coordinates self-write suppression between [`WinPasteEngine`](super::WinPasteEngine) and
/// [`WinClipboardWatcher`] so `RayMOB`'s own clipboard writes are ignored exactly once.
#[derive(Default)]
pub struct SelfWriteSuppressor {
    pending_sequence: Mutex<Option<u32>>,
}

impl SelfWriteSuppressor {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `sequence` so the next `WM_CLIPBOARDUPDATE` observing that exact clipboard
    /// sequence number is ignored once.
    pub fn suppress_next(&self, sequence: u32) {
        *self.pending_sequence.lock() = Some(sequence);
    }

    /// Returns `true` at most once if `sequence` matches the registered self-write sequence.
    /// Non-matching (external) sequence numbers are never swallowed.
    #[must_use]
    pub fn should_ignore(&self, sequence: u32) -> bool {
        let mut pending = self.pending_sequence.lock();
        if *pending == Some(sequence) {
            *pending = None;
            return true;
        }
        false
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PrivacyFormatFlags {
    pub(crate) exclude_from_monitor: bool,
    pub(crate) viewer_ignore: bool,
    pub(crate) can_include_in_history: Option<u32>,
}

#[must_use]
pub(crate) const fn is_privacy_excluded(flags: PrivacyFormatFlags) -> bool {
    flags.exclude_from_monitor
        || flags.viewer_ignore
        || matches!(flags.can_include_in_history, Some(0))
}

#[must_use]
pub(crate) fn is_app_excluded(exe_name: &ExeName, excluded_apps: &[ExeName]) -> bool {
    let candidate = exe_name.as_str();
    excluded_apps.iter().any(|excluded| {
        let target = excluded.as_str();
        if candidate.is_ascii() && target.is_ascii() {
            candidate.eq_ignore_ascii_case(target)
        } else {
            candidate.to_lowercase() == target.to_lowercase()
        }
    })
}

pub(crate) fn open_clipboard_with_retry_using<T, E, F, S>(
    max_attempts: usize,
    retry_delay: Duration,
    mut open_fn: F,
    mut sleep_fn: S,
) -> Result<T, E>
where
    F: FnMut() -> Result<T, E>,
    S: FnMut(Duration),
{
    let attempts = max_attempts.max(1);
    for attempt in 0..attempts {
        match open_fn() {
            Ok(guard) => return Ok(guard),
            Err(_) if attempt + 1 < attempts => {
                sleep_fn(retry_delay);
            }
            Err(err) => return Err(err),
        }
    }
    unreachable!("attempts is always >= 1")
}

pub(crate) fn open_clipboard_with_retry(
    owner: Option<HWND>,
) -> Result<ClipboardGuard, PlatformError> {
    open_clipboard_with_retry_using(
        OPEN_CLIPBOARD_MAX_ATTEMPTS,
        OPEN_CLIPBOARD_RETRY_DELAY,
        || ClipboardGuard::open(owner).map_err(PlatformError::from),
        thread::sleep,
    )
}

pub(crate) fn register_clipboard_format(name: &str) -> u32 {
    let wide = HSTRING::from(name);
    // SAFETY: `wide` is a valid null-terminated UTF-16 string.
    unsafe { RegisterClipboardFormatW(&wide) }
}

#[derive(Clone, Copy)]
struct ClipboardFormatIds {
    png: u32,
    exclude_monitor: u32,
    viewer_ignore: u32,
    can_include_history: u32,
    office_and_rich_text: [u32; 5],
}

impl ClipboardFormatIds {
    fn register_all() -> Self {
        Self {
            png: register_clipboard_format("PNG"),
            exclude_monitor: register_clipboard_format(PRIVACY_EXCLUDE_MONITOR),
            viewer_ignore: register_clipboard_format(PRIVACY_VIEWER_IGNORE),
            can_include_history: register_clipboard_format(PRIVACY_CAN_INCLUDE_HISTORY),
            office_and_rich_text: OFFICE_AND_RICH_TEXT_FORMATS.map(register_clipboard_format),
        }
    }
}

struct WatcherState {
    pause_flag: Arc<AtomicBool>,
    suppressor: Arc<SelfWriteSuppressor>,
    excluded_apps: Arc<RwLock<Vec<ExeName>>>,
    app_info: Arc<WinAppInfoProvider>,
    formats: ClipboardFormatIds,
    events_tx: Sender<ClipboardEvent>,
}

struct UserDataGuard<'a>(HWND, PhantomData<&'a WatcherState>);

impl Drop for UserDataGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: Clears GWLP_USERDATA on the window's owning thread before state or HWND drops.
        let _ = unsafe { SetWindowLongPtrW(self.0, GWLP_USERDATA, 0) };
    }
}

struct ClipboardWindowResources<'a> {
    // Struct fields drop in declaration order:
    // 1. Remove the clipboard format listener while HWND and state are live.
    _listener: ClipboardListenerGuard,
    // 2. Clear GWLP_USERDATA before HWND destruction or WatcherState drop (`dropck` enforces `'a`).
    _user_data: UserDataGuard<'a>,
    // 3. Destroy the HWND before unregistering its window class.
    _hwnd: OwnedHwnd,
    // 4. Unregister the window class once no windows remain.
    _class: OwnedWindowClass,
}

/// Win32 `WM_CLIPBOARDUPDATE` watcher backed by a dedicated `HWND_MESSAGE` thread.
pub struct WinClipboardWatcher {
    stop: Arc<OwnedHandle>,
    worker: Option<JoinHandle<()>>,
    events_rx: Receiver<ClipboardEvent>,
    excluded_apps: Arc<RwLock<Vec<ExeName>>>,
}

impl WinClipboardWatcher {
    /// Starts the dedicated `"raymob-clipboard"` message-loop thread and registers a
    /// Win32 clipboard format listener.
    ///
    /// # Errors
    /// Returns a platform error if the worker thread, message window, or clipboard listener
    /// cannot be initialized.
    pub fn start(
        pause_flag: Arc<AtomicBool>,
        suppressor: Arc<SelfWriteSuppressor>,
        excluded_apps: Vec<ExeName>,
        app_info: Arc<WinAppInfoProvider>,
    ) -> Result<Self, PlatformError> {
        let stop = Arc::new(OwnedHandle::event()?);
        let worker_stop = Arc::clone(&stop);
        let excluded_apps = Arc::new(RwLock::new(excluded_apps));
        let worker_excluded = Arc::clone(&excluded_apps);
        let (events_tx, events_rx) = bounded(EVENT_CHANNEL_CAPACITY);
        let (ready_tx, ready_rx) = bounded(1);

        let worker = thread::Builder::new()
            .name("raymob-clipboard".into())
            .spawn(move || {
                run_watcher_thread(
                    pause_flag,
                    suppressor,
                    worker_excluded,
                    app_info,
                    events_tx,
                    &worker_stop,
                    &ready_tx,
                );
            })
            .map_err(PlatformError::ClipboardThread)?;

        let watcher = Self {
            stop,
            worker: Some(worker),
            events_rx,
            excluded_apps,
        };

        ready_rx
            .recv()
            .map_err(|_| PlatformError::ClipboardThreadStopped)??;

        Ok(watcher)
    }

    /// Updates the excluded executable list live without restarting the watcher thread.
    pub fn set_excluded_apps(&self, apps: Vec<ExeName>) {
        *self.excluded_apps.write() = apps;
    }
}

impl ClipboardWatcher for WinClipboardWatcher {
    fn events(&self) -> &Receiver<ClipboardEvent> {
        &self.events_rx
    }
}

impl Drop for WinClipboardWatcher {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            if self.stop.signal().is_ok() {
                let _ = worker.join();
            }
        }
    }
}

fn run_watcher_thread(
    pause_flag: Arc<AtomicBool>,
    suppressor: Arc<SelfWriteSuppressor>,
    excluded_apps: Arc<RwLock<Vec<ExeName>>>,
    app_info: Arc<WinAppInfoProvider>,
    events_tx: Sender<ClipboardEvent>,
    stop: &OwnedHandle,
    ready_tx: &Sender<Result<(), PlatformError>>,
) {
    let state = Box::new(WatcherState {
        pause_flag,
        suppressor,
        excluded_apps,
        app_info,
        formats: ClipboardFormatIds::register_all(),
        events_tx,
    });

    let _resources = match create_clipboard_window(&state) {
        Ok(resources) => {
            if ready_tx.send(Ok(())).is_err() {
                return;
            }
            resources
        }
        Err(error) => {
            let _ = ready_tx.send(Err(error));
            return;
        }
    };

    let handles = [stop.raw()];
    let mut msg = MSG::default();
    loop {
        // SAFETY: `handles` points to the live shutdown event for the duration of the wait.
        let ready = unsafe {
            MsgWaitForMultipleObjectsEx(Some(&handles), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if ready != WAIT_EVENT(1) {
            return;
        }
        // SAFETY: `msg` is valid output storage and no HWND filter is applied.
        while unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                return;
            }
            // SAFETY: Win32 just populated `msg` for this thread's message queue.
            unsafe {
                let _ = TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }
        }
    }
}

fn create_clipboard_window(
    state: &WatcherState,
) -> Result<ClipboardWindowResources<'_>, PlatformError> {
    // SAFETY: Passing None returns the HMODULE of the current executable, valid until process exit.
    let module = unsafe { GetModuleHandleW(None) }?;
    let instance = HINSTANCE(module.0);

    let seq = CLASS_COUNTER.fetch_add(1, Ordering::Relaxed);
    let class_name = HSTRING::from(format!("RayMOB.Clipboard.{}.{seq}", std::process::id()));
    let owned_class = OwnedWindowClass::register(class_name, instance, Some(clipboard_wnd_proc))?;

    // SAFETY: Creates a hidden message-only window with the class just registered on this thread.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            owned_class.class_name(),
            w!("RayMOB.ClipboardWatcher"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(owned_class.instance()),
            None,
        )
    }?;
    let owned_hwnd = OwnedHwnd::new(hwnd).ok_or(PlatformError::InvalidWindowHandle)?;

    // SAFETY: Clears thread error before SetWindowLongPtrW, which returns 0 on both prior-zero and error.
    unsafe { SetLastError(ERROR_SUCCESS) };
    let state_ptr = std::ptr::from_ref(state) as isize;
    // SAFETY: `owned_hwnd` is live on this thread; `UserDataGuard` clears this pointer before `state` drops.
    let prev = unsafe { SetWindowLongPtrW(owned_hwnd.raw(), GWLP_USERDATA, state_ptr) };
    // SAFETY: Reads the Win32 error status from SetWindowLongPtrW on this thread.
    if prev == 0 && unsafe { GetLastError() } != ERROR_SUCCESS {
        return Err(WinError::from_win32().into());
    }
    let user_data = UserDataGuard(owned_hwnd.raw(), PhantomData);
    let listener = ClipboardListenerGuard::register(owned_hwnd.raw())?;

    Ok(ClipboardWindowResources {
        _listener: listener,
        _user_data: user_data,
        _hwnd: owned_hwnd,
        _class: owned_class,
    })
}

unsafe extern "system" fn clipboard_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let handled = catch_unwind(|| {
        if msg != WM_CLIPBOARDUPDATE {
            return false;
        }
        // SAFETY: `hwnd` is a live window owned by this thread.
        let raw_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WatcherState;
        // SAFETY: GWLP_USERDATA is either null or points to the heap-allocated `WatcherState`
        // owned by `run_watcher_thread`; `ClipboardWindowResources<'a>` removes the listener and
        // clears GWLP_USERDATA before `hwnd` or `state` is dropped.
        if let Some(state) = unsafe { raw_ptr.as_ref() } {
            handle_clipboard_update(hwnd, state);
        }
        true
    })
    .unwrap_or(false);

    if handled {
        return LRESULT(0);
    }
    // SAFETY: Forward unhandled messages to the default Win32 window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[allow(
    clippy::struct_excessive_bools,
    reason = "mirrors ClipboardSnapshot format presence flags"
)]
struct RawClipboardCapture {
    has_hdrop: bool,
    has_png: bool,
    has_dib: bool,
    has_unicode_text: bool,
    has_office_or_rich_text_formats: bool,
    hdrop_paths: Vec<PathBuf>,
    raw_png: Option<Vec<u8>>,
    raw_dib: Option<Vec<u8>>,
    unicode_text: Option<String>,
}

#[allow(
    clippy::too_many_arguments,
    reason = "injectable steps keep clipboard-lock ordering deterministically unit-testable"
)]
fn capture_clipboard_update_with<G, ResolveApp, OpenCb, ReadPrivacy, ReadCapture>(
    pause_flag: &AtomicBool,
    suppressor: &SelfWriteSuppressor,
    excluded_apps: &[ExeName],
    sequence: u32,
    resolve_source_app: ResolveApp,
    open_clipboard: OpenCb,
    read_privacy: ReadPrivacy,
    read_capture: ReadCapture,
) -> Option<(SourceAppInfo, RawClipboardCapture)>
where
    ResolveApp: FnOnce() -> Option<SourceAppInfo>,
    OpenCb: FnOnce() -> Option<G>,
    ReadPrivacy: FnOnce(&G) -> PrivacyFormatFlags,
    ReadCapture: FnOnce(&G) -> RawClipboardCapture,
{
    if pause_flag.load(Ordering::Acquire) {
        return None;
    }
    if suppressor.should_ignore(sequence) {
        return None;
    }

    // Resolve source_app (which may read PE version resources from disk) and check excluded_apps
    // strictly BEFORE acquiring the global Win32 clipboard lock.
    let source_app = if let Some(info) = resolve_source_app() {
        if is_app_excluded(&info.exe_name, excluded_apps) {
            return None;
        }
        info
    } else {
        unknown_source_app()?
    };

    let clipboard = open_clipboard()?;

    // Check privacy markers strictly BEFORE reading any content payload.
    let privacy = read_privacy(&clipboard);
    if is_privacy_excluded(privacy) {
        return None;
    }

    let capture = read_capture(&clipboard);
    // Release the global clipboard lock before decoding PNG/DIB payloads.
    drop(clipboard);
    Some((source_app, capture))
}

fn handle_clipboard_update(hwnd: HWND, state: &WatcherState) {
    // SAFETY: GetClipboardSequenceNumber has no preconditions or pointer arguments.
    let seq = unsafe { GetClipboardSequenceNumber() };

    let excluded_snapshot = state.excluded_apps.read().clone();
    let Some((source_app, capture)) = capture_clipboard_update_with(
        &state.pause_flag,
        &state.suppressor,
        &excluded_snapshot,
        seq,
        || state.app_info.source_app(None).ok().flatten(),
        || open_clipboard_with_retry(Some(hwnd)).ok(),
        |clipboard| read_privacy_flags(state.formats, clipboard),
        |clipboard| read_raw_capture(state.formats, clipboard),
    ) else {
        return;
    };

    let png = capture
        .raw_png
        .as_deref()
        .and_then(|bytes| decode_png_bounded(bytes).ok());
    let dib = if png.is_none() {
        capture
            .raw_dib
            .as_deref()
            .and_then(|bytes| dib_to_rgba(bytes).ok())
    } else {
        None
    };

    let snapshot = ClipboardSnapshot {
        has_hdrop: capture.has_hdrop,
        has_png: capture.has_png,
        has_dib: capture.has_dib,
        has_unicode_text: capture.has_unicode_text,
        has_office_or_rich_text_formats: capture.has_office_or_rich_text_formats,
        hdrop_paths: capture.hdrop_paths,
        png,
        dib,
        unicode_text: capture.unicode_text,
    };

    let copied_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));

    let _ = state.events_tx.try_send(ClipboardEvent {
        snapshot,
        source_app,
        copied_at_ms,
    });
}

fn unknown_source_app() -> Option<SourceAppInfo> {
    let exe_name = ExeName::parse("unknown.exe").ok()?;
    Some(SourceAppInfo {
        exe_name,
        display_name: "Unknown".to_owned(),
        exe_path: None,
        icon_key: None,
    })
}

fn format_available(format: u32) -> bool {
    if format == 0 {
        return false;
    }
    // SAFETY: IsClipboardFormatAvailable takes a numeric format ID and has no pointer arguments.
    unsafe { IsClipboardFormatAvailable(format) }.is_ok()
}

fn read_privacy_flags(
    formats: ClipboardFormatIds,
    clipboard: &ClipboardGuard,
) -> PrivacyFormatFlags {
    let exclude_from_monitor = format_available(formats.exclude_monitor);
    let viewer_ignore = format_available(formats.viewer_ignore);
    let can_include_in_history = if format_available(formats.can_include_history) {
        read_clipboard_dword(formats.can_include_history, clipboard)
    } else {
        None
    };
    PrivacyFormatFlags {
        exclude_from_monitor,
        viewer_ignore,
        can_include_in_history,
    }
}

fn read_clipboard_dword(format: u32, clipboard: &ClipboardGuard) -> Option<u32> {
    let bytes = read_clipboard_bytes(format, 64, clipboard)?;
    if bytes.len() >= 4 {
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    } else if bytes.len() == 1 {
        Some(u32::from(bytes[0]))
    } else {
        None
    }
}

fn read_raw_capture(
    formats: ClipboardFormatIds,
    clipboard: &ClipboardGuard,
) -> RawClipboardCapture {
    let has_hdrop = format_available(CF_HDROP);
    let has_png = format_available(formats.png);
    let has_dibv5 = format_available(CF_DIBV5);
    let has_dib_plain = format_available(CF_DIB);
    let has_dib = has_dibv5 || has_dib_plain;
    let has_unicode_text = format_available(CF_UNICODETEXT);
    let has_office_or_rich_text_formats = formats
        .office_and_rich_text
        .iter()
        .any(|&fmt| format_available(fmt));

    let hdrop_paths = if has_hdrop {
        read_hdrop_paths(clipboard)
    } else {
        Vec::new()
    };

    let has_valid_hdrop = hdrop_paths.iter().any(|path| {
        let bytes = path.as_os_str().as_encoded_bytes();
        !bytes.is_empty() && !bytes.contains(&0)
    });

    if has_valid_hdrop {
        return RawClipboardCapture {
            has_hdrop,
            has_png,
            has_dib,
            has_unicode_text,
            has_office_or_rich_text_formats,
            hdrop_paths,
            raw_png: None,
            raw_dib: None,
            unicode_text: None,
        };
    }

    let prefer_office_text = has_unicode_text && has_office_or_rich_text_formats;
    let unicode_text = if has_unicode_text {
        read_unicode_text(clipboard)
    } else {
        None
    };

    if prefer_office_text {
        return RawClipboardCapture {
            has_hdrop,
            has_png,
            has_dib,
            has_unicode_text,
            has_office_or_rich_text_formats,
            hdrop_paths,
            raw_png: None,
            raw_dib: None,
            unicode_text,
        };
    }

    let raw_png = if has_png {
        read_clipboard_bytes(formats.png, MAX_PNG_BYTES, clipboard)
    } else {
        None
    };

    let raw_dib = if has_dib {
        if has_dibv5 {
            read_clipboard_bytes(CF_DIBV5, MAX_DIB_BYTES, clipboard).or_else(|| {
                has_dib_plain
                    .then(|| read_clipboard_bytes(CF_DIB, MAX_DIB_BYTES, clipboard))
                    .flatten()
            })
        } else {
            read_clipboard_bytes(CF_DIB, MAX_DIB_BYTES, clipboard)
        }
    } else {
        None
    };

    RawClipboardCapture {
        has_hdrop,
        has_png,
        has_dib,
        has_unicode_text,
        has_office_or_rich_text_formats,
        hdrop_paths,
        raw_png,
        raw_dib,
        unicode_text,
    }
}

fn read_clipboard_bytes(
    format: u32,
    max_bytes: usize,
    clipboard: &ClipboardGuard,
) -> Option<Vec<u8>> {
    // SAFETY: `clipboard` proves the clipboard is open on this thread.
    let handle = unsafe { GetClipboardData(format) }.ok()?;
    if handle.0.is_null() {
        return None;
    }
    // SAFETY: `handle` is an HGLOBAL owned by the open clipboard guarded by `clipboard`.
    let lock = unsafe { GlobalLockGuard::lock(HGLOBAL(handle.0), clipboard) }.ok()?;
    let slice = lock.as_bytes();
    if slice.is_empty() || slice.len() > max_bytes {
        return None;
    }
    Some(slice.to_vec())
}

fn read_unicode_text(clipboard: &ClipboardGuard) -> Option<String> {
    // SAFETY: `clipboard` proves the clipboard is open on this thread.
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT) }.ok()?;
    if handle.0.is_null() {
        return None;
    }
    // SAFETY: `handle` is a live clipboard HGLOBAL guarded by `clipboard`.
    let lock = unsafe { GlobalLockGuard::lock(HGLOBAL(handle.0), clipboard) }.ok()?;
    let bytes = lock.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_TEXT_BYTES {
        return None;
    }
    let mut units = Vec::with_capacity((bytes.len() / 2).min(4096));
    for chunk in bytes.chunks_exact(2) {
        let unit = u16::from_le_bytes([chunk[0], chunk[1]]);
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    Some(String::from_utf16_lossy(&units))
}

fn read_hdrop_paths(_clipboard: &ClipboardGuard) -> Vec<PathBuf> {
    // SAFETY: `_clipboard` proves the clipboard is open on this thread.
    let Ok(handle) = (unsafe { GetClipboardData(CF_HDROP) }) else {
        return Vec::new();
    };
    if handle.0.is_null() {
        return Vec::new();
    }
    let hdrop = HDROP(handle.0);
    // SAFETY: Passing u32::MAX with None buffer queries the file count from a valid clipboard HDROP.
    let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) }.min(MAX_HDROP_FILES);
    let mut paths = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
    for index in 0..count {
        // SAFETY: Passing None buffer queries the required UTF-16 length (excluding NUL).
        let len = unsafe { DragQueryFileW(hdrop, index, None) };
        let Ok(len_usize) = usize::try_from(len) else {
            continue;
        };
        if len_usize == 0 || len_usize > 32_768 {
            continue;
        }
        let mut buf = vec![0u16; len_usize + 1];
        // SAFETY: `buf` has space for `len_usize` characters plus NUL terminator.
        let copied = unsafe { DragQueryFileW(hdrop, index, Some(&mut buf)) };
        let copied_usize = usize::try_from(copied).unwrap_or(0).min(len_usize);
        if copied_usize > 0 {
            paths.push(PathBuf::from(OsString::from_wide(&buf[..copied_usize])));
        }
    }
    paths
}

pub(crate) fn decode_png_bounded(bytes: &[u8]) -> Result<RgbaImage, PlatformError> {
    if bytes.is_empty() || bytes.len() > MAX_PNG_BYTES {
        return Err(PlatformError::InvalidImageData);
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_SIDE);
    limits.max_image_height = Some(MAX_IMAGE_SIDE);
    limits.max_alloc = Some(MAX_PIXELS_BYTES as u64);

    let mut dim_reader = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    dim_reader.limits(limits.clone());
    let (width, height) = dim_reader
        .into_dimensions()
        .map_err(|_| PlatformError::InvalidImageData)?;
    validate_image_dimensions(width, height)?;

    let mut decoder = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    decoder.limits(limits);
    let rgba_img = decoder
        .decode()
        .map_err(|_| PlatformError::InvalidImageData)?
        .into_rgba8();
    let (w, h) = rgba_img.dimensions();
    validate_image_dimensions(w, h)?;
    RgbaImage::new(w, h, rgba_img.into_raw()).map_err(|_| PlatformError::InvalidImageData)
}

fn validate_image_dimensions(width: u32, height: u32) -> Result<usize, PlatformError> {
    if width == 0 || height == 0 || width > MAX_IMAGE_SIDE || height > MAX_IMAGE_SIDE {
        return Err(PlatformError::InvalidImageData);
    }
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or(PlatformError::InvalidImageData)?;
    let byte_len = pixels
        .checked_mul(4)
        .ok_or(PlatformError::InvalidImageData)?;
    if byte_len > MAX_PIXELS_BYTES as u64 {
        return Err(PlatformError::InvalidImageData);
    }
    usize::try_from(byte_len).map_err(|_| PlatformError::InvalidImageData)
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16, PlatformError> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or(PlatformError::InvalidImageData)?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, PlatformError> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or(PlatformError::InvalidImageData)?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_i32_le(bytes: &[u8], offset: usize) -> Result<i32, PlatformError> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or(PlatformError::InvalidImageData)?;
    Ok(i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn extract_masked_channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max_val = mask >> shift;
    let raw = (pixel & mask) >> shift;
    if max_val == 255 {
        u8::try_from(raw).unwrap_or(255)
    } else if max_val == 0 {
        0
    } else {
        let scaled = (u64::from(raw) * 255 + u64::from(max_val) / 2) / u64::from(max_val);
        u8::try_from(scaled.min(255)).unwrap_or(255)
    }
}

struct ParsedDibHeader {
    width: u32,
    height: u32,
    top_down: bool,
    bit_count: u16,
    bitfields_masks: Option<(u32, u32, u32, u32)>,
    pixel_offset: usize,
    stride: usize,
    rgba_byte_len: usize,
}

fn parse_dib_header(bytes: &[u8]) -> Result<ParsedDibHeader, PlatformError> {
    if bytes.len() < 40 {
        return Err(PlatformError::InvalidImageData);
    }

    let bi_size = read_u32_le(bytes, 0)?;
    let header_size = usize::try_from(bi_size).map_err(|_| PlatformError::InvalidImageData)?;
    if header_size < 40 || header_size > bytes.len() {
        return Err(PlatformError::InvalidImageData);
    }

    let raw_width = read_i32_le(bytes, 4)?;
    let raw_height = read_i32_le(bytes, 8)?;
    let planes = read_u16_le(bytes, 12)?;
    let bit_count = read_u16_le(bytes, 14)?;
    let compression = read_u32_le(bytes, 16)?;
    let clr_used = read_u32_le(bytes, 32)?;

    if raw_width <= 0 || raw_height == 0 || raw_height == i32::MIN || planes != 1 {
        return Err(PlatformError::InvalidImageData);
    }
    let width = u32::try_from(raw_width).map_err(|_| PlatformError::InvalidImageData)?;
    let height = raw_height.unsigned_abs();
    let top_down = raw_height < 0;
    let rgba_byte_len = validate_image_dimensions(width, height)?;

    let (extra_masks_bytes, bitfields_masks) = if compression == BI_RGB.0 {
        if bit_count != 24 && bit_count != 32 {
            return Err(PlatformError::InvalidImageData);
        }
        (0usize, None)
    } else if compression == BI_BITFIELDS.0 {
        if bit_count != 32 {
            return Err(PlatformError::InvalidImageData);
        }
        if header_size >= 56 {
            (
                0usize,
                Some((
                    read_u32_le(bytes, 40)?,
                    read_u32_le(bytes, 44)?,
                    read_u32_le(bytes, 48)?,
                    read_u32_le(bytes, 52)?,
                )),
            )
        } else if header_size == 40 {
            (
                12usize,
                Some((
                    read_u32_le(bytes, 40)?,
                    read_u32_le(bytes, 44)?,
                    read_u32_le(bytes, 48)?,
                    0,
                )),
            )
        } else {
            return Err(PlatformError::InvalidImageData);
        }
    } else {
        return Err(PlatformError::InvalidImageData);
    };

    let palette_bytes = usize::try_from(clr_used)
        .ok()
        .and_then(|c| c.checked_mul(4))
        .ok_or(PlatformError::InvalidImageData)?;
    let pixel_offset = header_size
        .checked_add(extra_masks_bytes)
        .and_then(|v| v.checked_add(palette_bytes))
        .ok_or(PlatformError::InvalidImageData)?;

    let width_usize = usize::try_from(width).map_err(|_| PlatformError::InvalidImageData)?;
    let stride = if bit_count == 32 {
        width_usize
            .checked_mul(4)
            .ok_or(PlatformError::InvalidImageData)?
    } else {
        width_usize
            .checked_mul(3)
            .and_then(|b| b.checked_add(3))
            .map(|b| b & !3)
            .ok_or(PlatformError::InvalidImageData)?
    };

    Ok(ParsedDibHeader {
        width,
        height,
        top_down,
        bit_count,
        bitfields_masks,
        pixel_offset,
        stride,
        rgba_byte_len,
    })
}

/// Converts a Win32 `CF_DIB` or `CF_DIBV5` buffer (24bpp or 32bpp, bottom-up or top-down,
/// `BI_RGB` or 32bpp `BI_BITFIELDS`) into a top-down straight-alpha [`RgbaImage`].
pub(crate) fn dib_to_rgba(bytes: &[u8]) -> Result<RgbaImage, PlatformError> {
    let header = parse_dib_header(bytes)?;
    let width_usize = usize::try_from(header.width).map_err(|_| PlatformError::InvalidImageData)?;
    let height_usize =
        usize::try_from(header.height).map_err(|_| PlatformError::InvalidImageData)?;

    let required_pixel_bytes = header
        .stride
        .checked_mul(height_usize)
        .ok_or(PlatformError::InvalidImageData)?;
    let pixel_end = header
        .pixel_offset
        .checked_add(required_pixel_bytes)
        .ok_or(PlatformError::InvalidImageData)?;
    let pixel_data = bytes
        .get(header.pixel_offset..pixel_end)
        .ok_or(PlatformError::InvalidImageData)?;

    let mut rgba = vec![0u8; header.rgba_byte_len];
    let mut any_nonzero_alpha = false;

    for dst_y in 0..height_usize {
        let src_y = if header.top_down {
            dst_y
        } else {
            height_usize - 1 - dst_y
        };
        let src_row = &pixel_data[src_y * header.stride..(src_y + 1) * header.stride];
        let dst_row = &mut rgba[dst_y * width_usize * 4..(dst_y + 1) * width_usize * 4];

        if header.bit_count == 24 {
            for x in 0..width_usize {
                let s = x * 3;
                let d = x * 4;
                dst_row[d] = src_row[s + 2];
                dst_row[d + 1] = src_row[s + 1];
                dst_row[d + 2] = src_row[s];
                dst_row[d + 3] = 255;
            }
            any_nonzero_alpha = true;
        } else if let Some((r_mask, g_mask, b_mask, a_mask)) = header.bitfields_masks {
            for x in 0..width_usize {
                let s = x * 4;
                let d = x * 4;
                let pixel = u32::from_le_bytes([
                    src_row[s],
                    src_row[s + 1],
                    src_row[s + 2],
                    src_row[s + 3],
                ]);
                let a = if a_mask == 0 {
                    255
                } else {
                    extract_masked_channel(pixel, a_mask)
                };
                if a != 0 {
                    any_nonzero_alpha = true;
                }
                dst_row[d] = extract_masked_channel(pixel, r_mask);
                dst_row[d + 1] = extract_masked_channel(pixel, g_mask);
                dst_row[d + 2] = extract_masked_channel(pixel, b_mask);
                dst_row[d + 3] = a;
            }
        } else {
            for x in 0..width_usize {
                let s = x * 4;
                let d = x * 4;
                let a = src_row[s + 3];
                if a != 0 {
                    any_nonzero_alpha = true;
                }
                dst_row[d] = src_row[s + 2];
                dst_row[d + 1] = src_row[s + 1];
                dst_row[d + 2] = src_row[s];
                dst_row[d + 3] = a;
            }
        }
    }

    // Many Windows apps write 32bpp BGRX with zeroed alpha byte; promote fully zero alpha to opaque.
    if !any_nonzero_alpha {
        for px in rgba.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }

    RgbaImage::new(header.width, header.height, rgba).map_err(|_| PlatformError::InvalidImageData)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_self_write_suppressor_ignores_own_sequence_once() {
        let suppressor = SelfWriteSuppressor::new();
        suppressor.suppress_next(42);
        // Non-matching external sequences are never swallowed and do not consume our pending slot.
        assert!(!suppressor.should_ignore(41));
        assert!(!suppressor.should_ignore(43));
        // Exact sequence is ignored once, then cleared.
        assert!(suppressor.should_ignore(42));
        assert!(!suppressor.should_ignore(42));
        assert!(!suppressor.should_ignore(43));
    }

    #[test]
    fn test_open_clipboard_retry_backoff_succeeds_after_transient_lock() {
        let mut attempts = 0usize;
        let mut sleeps = Vec::new();
        let ok: Result<&str, u32> = open_clipboard_with_retry_using(
            5,
            Duration::from_millis(15),
            || {
                attempts += 1;
                if attempts < 3 {
                    Err(5u32) // ERROR_ACCESS_DENIED
                } else {
                    Ok("acquired")
                }
            },
            |delay| sleeps.push(delay),
        );
        assert_eq!(ok, Ok("acquired"));
        assert_eq!(attempts, 3);
        assert_eq!(
            sleeps,
            vec![Duration::from_millis(15), Duration::from_millis(15)]
        );

        let mut fail_attempts = 0usize;
        let mut fail_sleeps = 0usize;
        let err: Result<(), u32> = open_clipboard_with_retry_using(
            5,
            Duration::from_millis(15),
            || {
                fail_attempts += 1;
                Err(5u32)
            },
            |_| fail_sleeps += 1,
        );
        assert_eq!(err, Err(5u32));
        assert_eq!(fail_attempts, 5);
        assert_eq!(fail_sleeps, 4);
    }

    #[test]
    fn test_privacy_format_names_and_excluded_apps_filter() {
        assert_eq!(
            PRIVACY_EXCLUDE_MONITOR,
            "ExcludeClipboardContentFromMonitorProcessing"
        );
        assert_eq!(PRIVACY_VIEWER_IGNORE, "Clipboard Viewer Ignore");
        assert_eq!(PRIVACY_CAN_INCLUDE_HISTORY, "CanIncludeInClipboardHistory");

        assert!(!is_privacy_excluded(PrivacyFormatFlags::default()));
        assert!(!is_privacy_excluded(PrivacyFormatFlags {
            can_include_in_history: Some(1),
            ..Default::default()
        }));
        assert!(is_privacy_excluded(PrivacyFormatFlags {
            exclude_from_monitor: true,
            ..Default::default()
        }));
        assert!(is_privacy_excluded(PrivacyFormatFlags {
            viewer_ignore: true,
            ..Default::default()
        }));
        assert!(is_privacy_excluded(PrivacyFormatFlags {
            can_include_in_history: Some(0),
            ..Default::default()
        }));

        let excluded = vec![
            ExeName::parse("1Password.exe").expect("valid exe"),
            ExeName::parse("Bitwarden.exe").expect("valid exe"),
        ];
        assert!(is_app_excluded(
            &ExeName::parse("1password.exe").expect("valid exe"),
            &excluded
        ));
        assert!(is_app_excluded(
            &ExeName::parse("BITWARDEN.EXE").expect("valid exe"),
            &excluded
        ));
        assert!(!is_app_excluded(
            &ExeName::parse("notepad.exe").expect("valid exe"),
            &excluded
        ));
    }

    fn make_dib_header(size: u32, width: i32, height: i32, bpp: u16, compression: u32) -> Vec<u8> {
        let mut buf = vec![0u8; size as usize];
        buf[0..4].copy_from_slice(&size.to_le_bytes());
        buf[4..8].copy_from_slice(&width.to_le_bytes());
        buf[8..12].copy_from_slice(&height.to_le_bytes());
        buf[12..14].copy_from_slice(&1u16.to_le_bytes()); // planes
        buf[14..16].copy_from_slice(&bpp.to_le_bytes());
        buf[16..20].copy_from_slice(&compression.to_le_bytes());
        buf
    }

    #[test]
    fn test_dib_v5_and_dib_to_rgba_conversion() {
        // 2x2 32-bit bottom-up BITMAPINFOHEADER (BI_RGB = 0):
        // Bottom row (y=1): Blue, Green
        // Top row    (y=0): Red, White(alpha=128)
        let mut dib32 = make_dib_header(40, 2, 2, 32, 0);
        // Stored bottom-up in BGRA order:
        // Row 0 in memory = bottom row (y=1): Blue (255,0,0,255), Green (0,255,0,255)
        dib32.extend_from_slice(&[255, 0, 0, 255, 0, 255, 0, 255]);
        // Row 1 in memory = top row (y=0): Red (0,0,255,255), White (255,255,255,128)
        dib32.extend_from_slice(&[0, 0, 255, 255, 255, 255, 255, 128]);

        let rgba = dib_to_rgba(&dib32).expect("32-bit bottom-up DIB decodes");
        assert_eq!(rgba.width(), 2);
        assert_eq!(rgba.height(), 2);
        assert_eq!(
            rgba.rgba(),
            &[
                // Top row (y=0): Red, White(128)
                255, 0, 0, 255, 255, 255, 255, 128, // Bottom row (y=1): Blue, Green
                0, 0, 255, 255, 0, 255, 0, 255,
            ]
        );

        // 2x2 24-bit top-down BITMAPINFOHEADER (negative height = -2, stride padded to 8 bytes):
        let mut dib24 = make_dib_header(40, 2, -2, 24, 0);
        // Row 0 (top): Red (BGR: 0,0,255), Green (BGR: 0,255,0) + 2 padding bytes
        dib24.extend_from_slice(&[0, 0, 255, 0, 255, 0, 0, 0]);
        // Row 1 (bottom): Blue (BGR: 255,0,0), Gray (BGR: 10,20,30) + 2 padding bytes
        dib24.extend_from_slice(&[255, 0, 0, 10, 20, 30, 0, 0]);

        let rgba24 = dib_to_rgba(&dib24).expect("24-bit top-down DIB decodes");
        assert_eq!(rgba24.width(), 2);
        assert_eq!(rgba24.height(), 2);
        assert_eq!(
            rgba24.rgba(),
            &[
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 30, 20, 10, 255,
            ]
        );

        // 1x1 BITMAPV5HEADER (124 bytes) with BI_BITFIELDS = 3 (BGRA masks):
        let mut dib_v5 = make_dib_header(124, 1, 1, 32, 3);
        dib_v5[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes()); // R mask
        dib_v5[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes()); // G mask
        dib_v5[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes()); // B mask
        dib_v5[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes()); // A mask
        // Pixel: 0x80_11_22_33 -> A=0x80, R=0x11, G=0x22, B=0x33
        dib_v5.extend_from_slice(&0x8011_2233u32.to_le_bytes());

        let rgba_v5 = dib_to_rgba(&dib_v5).expect("DIBV5 bitfields decodes");
        assert_eq!(rgba_v5.width(), 1);
        assert_eq!(rgba_v5.height(), 1);
        assert_eq!(rgba_v5.rgba(), &[0x11, 0x22, 0x33, 0x80]);
    }

    #[test]
    fn test_clipboard_watcher_starts_updates_exclusions_and_stops_cleanly() {
        let pause = Arc::new(AtomicBool::new(true));
        let suppressor = Arc::new(SelfWriteSuppressor::new());
        let app_info = Arc::new(WinAppInfoProvider::new());
        let watcher = WinClipboardWatcher::start(pause, suppressor, Vec::new(), app_info)
            .expect("clipboard watcher starts");
        watcher.set_excluded_apps(vec![ExeName::parse("1Password.exe").expect("valid exe")]);
        assert!(watcher.events().try_recv().is_err());
        drop(watcher);
    }

    #[test]
    fn test_excluded_app_short_circuits_before_opening_clipboard() {
        let pause = AtomicBool::new(false);
        let suppressor = SelfWriteSuppressor::new();
        let excluded = vec![ExeName::parse("1Password.exe").expect("valid exe")];
        let mut open_calls = 0usize;
        let result = capture_clipboard_update_with(
            &pause,
            &suppressor,
            &excluded,
            77,
            || {
                Some(SourceAppInfo {
                    exe_name: ExeName::parse("1password.exe").expect("valid exe"),
                    display_name: "1Password".to_owned(),
                    exe_path: None,
                    icon_key: None,
                })
            },
            || {
                open_calls += 1;
                Some(())
            },
            |()| unreachable!("privacy flags must not run for excluded app"),
            |()| unreachable!("payload capture must not run for excluded app"),
        );
        assert!(result.is_none());
        assert_eq!(
            open_calls, 0,
            "OpenClipboard must not be called for excluded apps"
        );

        // Also verify strict step ordering for non-excluded apps:
        // source_app -> open_clipboard -> privacy_flags -> read_capture.
        let order = std::cell::RefCell::new(Vec::new());
        let captured = capture_clipboard_update_with(
            &pause,
            &suppressor,
            &excluded,
            78,
            || {
                order.borrow_mut().push("source_app");
                Some(SourceAppInfo {
                    exe_name: ExeName::parse("notepad.exe").expect("valid exe"),
                    display_name: "Notepad".to_owned(),
                    exe_path: None,
                    icon_key: None,
                })
            },
            || {
                order.borrow_mut().push("open_clipboard");
                Some(())
            },
            |()| {
                order.borrow_mut().push("privacy_flags");
                PrivacyFormatFlags::default()
            },
            |()| {
                order.borrow_mut().push("read_capture");
                RawClipboardCapture {
                    has_hdrop: false,
                    has_png: false,
                    has_dib: false,
                    has_unicode_text: true,
                    has_office_or_rich_text_formats: false,
                    hdrop_paths: Vec::new(),
                    raw_png: None,
                    raw_dib: None,
                    unicode_text: Some("hello".to_owned()),
                }
            },
        );
        assert!(captured.is_some());
        assert_eq!(
            order.into_inner(),
            vec![
                "source_app",
                "open_clipboard",
                "privacy_flags",
                "read_capture"
            ]
        );
    }
}
