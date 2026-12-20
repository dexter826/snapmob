// Clipboard watcher message-only window and WndProc require Win32 DataExchange/WindowsAndMessaging FFI.
#![allow(unsafe_code)]

use std::{
    panic::catch_unwind,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{SystemTime, UNIX_EPOCH},
};

use crossbeam_channel::{Receiver, Sender, bounded};
use parking_lot::RwLock;
use raymob_core::{
    domain::{ClipboardSnapshot, ExeName, SourceAppInfo},
    ports::{AppInfoProvider, ClipboardEvent, ClipboardWatcher},
};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WAIT_EVENT, WPARAM},
        System::{
            DataExchange::GetClipboardSequenceNumber, LibraryLoader::GetModuleHandleW,
            Threading::INFINITE,
        },
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DispatchMessageW, GWLP_USERDATA, GetWindowLongPtrW,
            HWND_MESSAGE, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
            PeekMessageW, QS_ALLINPUT, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
            WM_CLIPBOARDUPDATE, WM_QUIT,
        },
    },
    core::{HSTRING, w},
};

use super::{
    dib::{decode_png_bounded, dib_to_rgba},
    reader::{
        ClipboardFormatIds, RawClipboardCapture, open_clipboard_with_retry, read_privacy_flags,
        read_raw_capture,
    },
    suppressor::{PrivacyFormatFlags, SelfWriteSuppressor, is_app_excluded, is_privacy_excluded},
};
use crate::windows::{
    PlatformError, WinAppInfoProvider,
    raii::{ClipboardListenerGuard, OwnedHandle, OwnedHwnd, OwnedWindowClass, WindowUserDataGuard},
};

const EVENT_CHANNEL_CAPACITY: usize = 64;

static CLASS_COUNTER: AtomicU64 = AtomicU64::new(1);

struct WatcherState {
    pause_flag: Arc<AtomicBool>,
    suppressor: Arc<SelfWriteSuppressor>,
    excluded_apps: Arc<RwLock<Vec<ExeName>>>,
    app_info: Arc<WinAppInfoProvider>,
    formats: ClipboardFormatIds,
    events_tx: Sender<ClipboardEvent>,
}

struct ClipboardWindowResources<'a> {
    // Struct fields drop in declaration order:
    // 1. Remove the clipboard format listener while HWND and state are live.
    _listener: ClipboardListenerGuard,
    // 2. Clear GWLP_USERDATA before HWND destruction or WatcherState drop (`dropck` enforces `'a`).
    _user_data: WindowUserDataGuard<'a, WatcherState>,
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
    let user_data = WindowUserDataGuard::install(owned_hwnd.raw(), state)?;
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
    clippy::too_many_arguments,
    reason = "injectable steps keep clipboard-lock ordering deterministically unit-testable"
)]
pub(super) fn capture_clipboard_update_with<G, ResolveApp, OpenCb, ReadPrivacy, ReadCapture>(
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
