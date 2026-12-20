// Broadcast WM_SETTINGCHANGE theme listening requires a Win32 hidden window and WndProc.
#![allow(unsafe_code)]

use std::{
    panic::catch_unwind,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
};

use crossbeam_channel::{Receiver, Sender, bounded};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WAIT_EVENT, WPARAM},
        System::{LibraryLoader::GetModuleHandleW, Threading::INFINITE},
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DispatchMessageW, GWLP_USERDATA, GetWindowLongPtrW,
            MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW,
            QS_ALLINPUT, TranslateMessage, WINDOW_STYLE, WM_QUIT, WM_SETTINGCHANGE,
            WS_EX_TOOLWINDOW,
        },
    },
    core::{HSTRING, w},
};

use super::backdrop::read_system_is_dark;
use crate::windows::{
    PlatformError,
    raii::{OwnedHandle, OwnedHwnd, OwnedWindowClass, WindowUserDataGuard},
};

static THEME_CLASS_COUNTER: AtomicU64 = AtomicU64::new(1);

struct ThemeWatcherState {
    last_is_dark: AtomicBool,
    changes_tx: Sender<bool>,
}

struct ThemeWindowResources<'a> {
    // Drop order: clear GWLP_USERDATA first (`dropck` enforces `'a`), then DestroyWindow, then UnregisterClassW.
    _user_data: WindowUserDataGuard<'a, ThemeWatcherState>,
    _hwnd: OwnedHwnd,
    _class: OwnedWindowClass,
}

pub(super) struct ThemeWatcher {
    stop: Arc<OwnedHandle>,
    worker: Option<JoinHandle<()>>,
    pub(super) changes_rx: Receiver<bool>,
}

impl ThemeWatcher {
    pub(super) fn start() -> Result<Self, PlatformError> {
        let stop = Arc::new(OwnedHandle::event()?);
        let worker_stop = Arc::clone(&stop);
        let (changes_tx, changes_rx) = bounded(16);
        let (ready_tx, ready_rx) = bounded(1);
        let initial_dark = read_system_is_dark().unwrap_or(true);

        let worker = thread::Builder::new()
            .name("raymob-theme-watcher".into())
            .spawn(move || {
                run_theme_watcher_thread(initial_dark, changes_tx, &worker_stop, &ready_tx);
            })
            .map_err(PlatformError::ThemeThread)?;

        let watcher = Self {
            stop,
            worker: Some(worker),
            changes_rx,
        };

        ready_rx
            .recv()
            .map_err(|_| PlatformError::ThemeThreadStopped)??;

        Ok(watcher)
    }
}

impl Drop for ThemeWatcher {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            if self.stop.signal().is_ok() {
                let _ = worker.join();
            }
        }
    }
}

fn run_theme_watcher_thread(
    initial_dark: bool,
    changes_tx: Sender<bool>,
    stop: &OwnedHandle,
    ready_tx: &Sender<Result<(), PlatformError>>,
) {
    let state = Box::new(ThemeWatcherState {
        last_is_dark: AtomicBool::new(initial_dark),
        changes_tx,
    });

    let _resources = match create_theme_listener_window(&state) {
        Ok(resources) => {
            if ready_tx.send(Ok(())).is_err() {
                return;
            }
            resources
        }
        Err(err) => {
            let _ = ready_tx.send(Err(err));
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

fn create_theme_listener_window(
    state: &ThemeWatcherState,
) -> Result<ThemeWindowResources<'_>, PlatformError> {
    // SAFETY: Passing None returns the HMODULE of the current executable, valid until process exit.
    let module = unsafe { GetModuleHandleW(None) }?;
    let instance = HINSTANCE(module.0);

    let seq = THEME_CLASS_COUNTER.fetch_add(1, Ordering::Relaxed);
    let class_name = HSTRING::from(format!("RayMOB.ThemeWatcher.{}.{seq}", std::process::id()));
    let owned_class = OwnedWindowClass::register(class_name, instance, Some(theme_wnd_proc))?;

    // Note: Windows does NOT deliver HWND_BROADCAST messages (including WM_SETTINGCHANGE) to
    // HWND_MESSAGE windows. We create an unshown 0x0 top-level tool window (parent = None) so
    // it remains completely hidden while still receiving broadcast WM_SETTINGCHANGE events.
    // SAFETY: Creates a hidden top-level window with the class just registered on this thread.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            owned_class.class_name(),
            w!("RayMOB.ThemeWatcher"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(owned_class.instance()),
            None,
        )
    }?;
    let owned_hwnd = OwnedHwnd::new(hwnd).ok_or(PlatformError::InvalidWindowHandle)?;
    let user_data = WindowUserDataGuard::install(owned_hwnd.raw(), state)?;

    Ok(ThemeWindowResources {
        _user_data: user_data,
        _hwnd: owned_hwnd,
        _class: owned_class,
    })
}

fn lparam_is_immersive_color_set(lparam: LPARAM) -> bool {
    if lparam.0 == 0 {
        return true;
    }
    let ptr = lparam.0 as *const u16;
    let mut units = [0u16; 32];
    let mut len = 0usize;
    while len < units.len() {
        // SAFETY: For WM_SETTINGCHANGE with non-null LPARAM, Win32 guarantees `ptr` points to a
        // NUL-terminated UTF-16 setting name string for the duration of the WndProc call.
        let unit = unsafe { *ptr.add(len) };
        if unit == 0 {
            break;
        }
        units[len] = unit;
        len += 1;
    }
    String::from_utf16_lossy(&units[..len]).eq_ignore_ascii_case("ImmersiveColorSet")
}

unsafe extern "system" fn theme_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let _ = catch_unwind(|| {
        if msg != WM_SETTINGCHANGE || !lparam_is_immersive_color_set(lparam) {
            return;
        }
        // SAFETY: `hwnd` is a live window owned by this thread.
        let raw_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const ThemeWatcherState;
        // SAFETY: GWLP_USERDATA is either null or points to `ThemeWatcherState` owned by
        // `run_theme_watcher_thread`; `WindowUserDataGuard<'a, ThemeWatcherState>` clears it before drop.
        let Some(state) = (unsafe { raw_ptr.as_ref() }) else {
            return;
        };
        if let Ok(is_dark) = read_system_is_dark() {
            let prev = state.last_is_dark.swap(is_dark, Ordering::AcqRel);
            if prev != is_dark {
                let _ = state.changes_tx.try_send(is_dark);
            }
        }
    });
    // SAFETY: Always forward WM_SETTINGCHANGE and other messages to DefWindowProcW.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}
