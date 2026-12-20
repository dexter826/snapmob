// Single-instance named mutex and hidden HWND_MESSAGE wake listener require Win32 FFI.
#![allow(unsafe_code)]

use std::{
    marker::PhantomData,
    panic::catch_unwind,
    sync::Arc,
    thread::{self, JoinHandle},
    time::Duration,
};

use crossbeam_channel::{Receiver, Sender, bounded};
use windows::{
    Win32::{
        Foundation::{
            ERROR_SUCCESS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, SetLastError,
            WAIT_EVENT, WPARAM,
        },
        System::{LibraryLoader::GetModuleHandleW, Threading::INFINITE},
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowExW, GWLP_USERDATA,
            GetWindowLongPtrW, HWND_MESSAGE, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx,
            PM_REMOVE, PeekMessageW, PostMessageW, QS_ALLINPUT, RegisterClassExW,
            SetWindowLongPtrW, TranslateMessage, UnregisterClassW, WINDOW_EX_STYLE, WINDOW_STYLE,
            WM_APP, WM_QUIT, WNDCLASSEXW,
        },
    },
    core::{Error as WinError, HSTRING, PCWSTR},
};

use super::{
    PlatformError,
    raii::{OwnedHandle, OwnedHwnd, OwnedMutex},
};

pub const DEFAULT_MUTEX_NAME: &str = r"Local\MOB.RayMOB.SingleInstance";

const WM_WAKE: u32 = WM_APP + 1;
const WAKE_TOKEN: usize = 0x5241_594D;
const WAKE_FIND_ATTEMPTS: usize = 20;
const WAKE_FIND_DELAY: Duration = Duration::from_millis(10);

struct WakeWindowState {
    wake_tx: Sender<()>,
}

struct OwnedWindowClass {
    class_name: HSTRING,
    instance: HINSTANCE,
}

impl Drop for OwnedWindowClass {
    fn drop(&mut self) {
        // SAFETY: All windows using this class were destroyed before this guard drops.
        let _ = unsafe { UnregisterClassW(&self.class_name, Some(self.instance)) };
    }
}

struct UserDataGuard<'a>(HWND, PhantomData<&'a WakeWindowState>);

impl Drop for UserDataGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: Clears GWLP_USERDATA on the window's owning thread before state or HWND drops.
        let _ = unsafe { SetWindowLongPtrW(self.0, GWLP_USERDATA, 0) };
    }
}

/// Guards single-instance ownership and delivers wake signals from secondary launches.
pub struct SingleInstanceGuard {
    stop: Arc<OwnedHandle>,
    worker: Option<JoinHandle<()>>,
    wake_rx: Receiver<()>,
    _mutex: OwnedMutex,
}

impl SingleInstanceGuard {
    /// Acquires the default `RayMOB` single-instance mutex or wakes the existing instance.
    /// Returns `Ok(None)` when another instance is already running.
    ///
    /// # Errors
    /// Returns a platform error if the mutex or wake listener cannot be created.
    pub fn acquire_or_notify() -> Result<Option<Self>, PlatformError> {
        Self::acquire_or_notify_named(DEFAULT_MUTEX_NAME)
    }

    /// Acquires a named single-instance mutex or wakes its existing owner.
    /// Returns `Ok(None)` when another instance already owns `mutex_name`.
    ///
    /// # Errors
    /// Returns a platform error if `mutex_name` is invalid or Win32 setup fails.
    pub fn acquire_or_notify_named(mutex_name: &str) -> Result<Option<Self>, PlatformError> {
        if mutex_name.is_empty() || mutex_name.contains('\0') {
            return Err(PlatformError::InvalidArgument(
                "single-instance mutex name must be non-empty without NUL bytes",
            ));
        }

        let wide_mutex = HSTRING::from(mutex_name);
        let (class_name, window_title) = wake_window_names(mutex_name);

        let Some(mutex) = OwnedMutex::try_create(&wide_mutex)? else {
            notify_existing_instance(&class_name, &window_title);
            return Ok(None);
        };

        let stop = Arc::new(OwnedHandle::event()?);
        let worker_stop = Arc::clone(&stop);
        let (wake_tx, wake_rx) = bounded(16);
        let (ready_tx, ready_rx) = bounded(1);

        let worker = thread::Builder::new()
            .name("raymob-single-instance".into())
            .spawn(move || {
                run_wake_thread(&class_name, &window_title, wake_tx, &worker_stop, &ready_tx);
            })
            .map_err(PlatformError::SingleInstanceThread)?;

        let guard = Self {
            stop,
            worker: Some(worker),
            wake_rx,
            _mutex: mutex,
        };

        ready_rx
            .recv()
            .map_err(|_| PlatformError::SingleInstanceStopped)??;

        Ok(Some(guard))
    }

    #[must_use]
    pub fn wake_events(&self) -> &Receiver<()> {
        &self.wake_rx
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            if self.stop.signal().is_ok() {
                let _ = worker.join();
            }
        }
    }
}

fn wake_window_names(mutex_name: &str) -> (HSTRING, HSTRING) {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in mutex_name.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    (
        HSTRING::from(format!("RayMOB.Wake.{hash:016x}")),
        HSTRING::from(format!("RayMOB.WakeWindow.{hash:016x}")),
    )
}

fn notify_existing_instance(class_name: &HSTRING, window_title: &HSTRING) {
    for attempt in 0..WAKE_FIND_ATTEMPTS {
        // SAFETY: Passing HWND_MESSAGE searches message-only windows; strings are valid UTF-16.
        if let Ok(hwnd) =
            unsafe { FindWindowExW(Some(HWND_MESSAGE), None, class_name, window_title) }
        {
            if !hwnd.0.is_null() {
                // SAFETY: PostMessageW posts asynchronously to the target window without blocking.
                let _ = unsafe { PostMessageW(Some(hwnd), WM_WAKE, WPARAM(WAKE_TOKEN), LPARAM(0)) };
                return;
            }
        }
        if attempt + 1 < WAKE_FIND_ATTEMPTS {
            thread::sleep(WAKE_FIND_DELAY);
        }
    }
}

struct WakeWindowResources<'a> {
    // Struct fields drop in declaration order:
    // 1. Clear GWLP_USERDATA while both HWND and WakeWindowState are live.
    //    `UserDataGuard<'a>` implements `Drop` and carries `PhantomData<&'a WakeWindowState>`,
    //    so Rust's `dropck` requires `'a` to strictly outlive `WakeWindowResources<'a>`'s drop.
    _user_data: UserDataGuard<'a>,
    // 2. Destroy the HWND before unregistering its window class.
    _hwnd: OwnedHwnd,
    // 3. Unregister the window class once no windows remain.
    _class: OwnedWindowClass,
}

fn run_wake_thread(
    class_name: &HSTRING,
    window_title: &HSTRING,
    wake_tx: Sender<()>,
    stop: &OwnedHandle,
    ready_tx: &Sender<Result<(), PlatformError>>,
) {
    let state = Box::new(WakeWindowState { wake_tx });
    let _resources = match create_wake_window(class_name, window_title, &state) {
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

fn create_wake_window<'a>(
    class_name: &HSTRING,
    window_title: &HSTRING,
    state: &'a WakeWindowState,
) -> Result<WakeWindowResources<'a>, PlatformError> {
    // SAFETY: Passing None returns the HMODULE of the current executable, valid until exit.
    let module = unsafe { GetModuleHandleW(None) }?;
    let instance = HINSTANCE(module.0);

    let wc = WNDCLASSEXW {
        cbSize: u32::try_from(size_of::<WNDCLASSEXW>()).unwrap_or(0),
        lpfnWndProc: Some(wake_wnd_proc),
        hInstance: instance,
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    // SAFETY: `wc` is properly initialized and `class_name` stays live through RegisterClassExW.
    let atom = unsafe { RegisterClassExW(&raw const wc) };
    if atom == 0 {
        return Err(WinError::from_win32().into());
    }
    let owned_class = OwnedWindowClass {
        class_name: class_name.clone(),
        instance,
    };

    // SAFETY: Creates a hidden message-only window with the class just registered on this thread.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            window_title,
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance),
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

    Ok(WakeWindowResources {
        _user_data: user_data,
        _hwnd: owned_hwnd,
        _class: owned_class,
    })
}

unsafe extern "system" fn wake_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let handled = catch_unwind(|| {
        if msg != WM_WAKE || wparam.0 != WAKE_TOKEN {
            return false;
        }
        // SAFETY: `hwnd` is a live window owned by this thread.
        let raw_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WakeWindowState;
        // SAFETY: GWLP_USERDATA is either null or points to the heap-allocated `WakeWindowState`
        // (`Box<WakeWindowState>`) owned by `run_wake_thread` on this thread;
        // `UserDataGuard<'a>` implements `Drop` with `PhantomData<&'a WakeWindowState>`, so Rust's
        // drop checker enforces that `UserDataGuard` clears GWLP_USERDATA to 0 before HWND
        // destruction or `state` drop.
        if let Some(state) = unsafe { raw_ptr.as_ref() } {
            let _ = state.wake_tx.try_send(());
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

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use super::*;

    fn unique_mutex_name(tag: &str) -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        format!(
            r"Local\MOB.RayMOB.Test.{tag}.{}.{nanos}",
            std::process::id()
        )
    }

    #[test]
    fn test_single_instance_mutex_blocks_second_acquire() {
        let name = unique_mutex_name("single");
        let first = SingleInstanceGuard::acquire_or_notify_named(&name)
            .expect("first acquire succeeds")
            .expect("first acquire owns mutex");

        let second = SingleInstanceGuard::acquire_or_notify_named(&name)
            .expect("second acquire succeeds with notify");
        assert!(second.is_none());

        first
            .wake_events()
            .recv_timeout(Duration::from_secs(2))
            .expect("primary instance receives wake notification from second instance");

        drop(first);

        let third = SingleInstanceGuard::acquire_or_notify_named(&name)
            .expect("third acquire succeeds after drop")
            .expect("third acquire owns mutex again");
        drop(third);
    }

    #[test]
    fn test_single_instance_rejects_invalid_mutex_name() {
        assert!(SingleInstanceGuard::acquire_or_notify_named("").is_err());
        assert!(SingleInstanceGuard::acquire_or_notify_named("Local\\Bad\0Name").is_err());
    }

    #[test]
    fn test_wake_window_resources_binds_state_lifetime() {
        fn assert_bound<'a>(
            class_name: &HSTRING,
            window_title: &HSTRING,
            state: &'a WakeWindowState,
        ) -> Result<WakeWindowResources<'a>, PlatformError> {
            create_wake_window(class_name, window_title, state)
        }

        assert!(std::mem::needs_drop::<UserDataGuard<'_>>());

        let (wake_tx, _wake_rx) = bounded(1);
        let state = Box::new(WakeWindowState { wake_tx });
        let (class_name, window_title) = wake_window_names(&unique_mutex_name("lifetime"));
        let resources =
            assert_bound(&class_name, &window_title, &state).expect("create wake window");

        // SAFETY: Searching HWND_MESSAGE for the window just created on this thread.
        let hwnd = unsafe { FindWindowExW(Some(HWND_MESSAGE), None, &class_name, &window_title) }
            .expect("wake window exists while resources are live");
        // SAFETY: `hwnd` is owned by this thread and live until `resources` drops.
        let installed_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
        assert_eq!(installed_ptr, std::ptr::from_ref(&*state) as isize);

        drop(resources);
        // SAFETY: Searching HWND_MESSAGE after `resources` dropped confirms teardown.
        let after_drop =
            unsafe { FindWindowExW(Some(HWND_MESSAGE), None, &class_name, &window_title) };
        assert!(after_drop.is_err() || after_drop.is_ok_and(|h| h.0.is_null()));
        drop(state);
    }
}
