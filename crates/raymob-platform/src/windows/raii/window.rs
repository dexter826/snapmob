// Win32 window, window-class, listener, hotkey, and message-loop FFI is isolated here.
#![allow(unsafe_code)]

use std::marker::PhantomData;

use windows::{
    Win32::{
        Foundation::{ERROR_SUCCESS, GetLastError, HINSTANCE, HWND, SetLastError, WAIT_EVENT},
        System::{
            DataExchange::{AddClipboardFormatListener, RemoveClipboardFormatListener},
            Threading::INFINITE,
        },
        UI::{
            Input::KeyboardAndMouse::{HOT_KEY_MODIFIERS, RegisterHotKey, UnregisterHotKey},
            WindowsAndMessaging::{
                DestroyWindow, DispatchMessageW, GWLP_USERDATA, MSG, MWMO_INPUTAVAILABLE,
                MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
                RegisterClassExW, SetWindowLongPtrW, TranslateMessage, UnregisterClassW, WM_QUIT,
                WNDCLASSEXW, WNDPROC,
            },
        },
    },
    core::{Error, HSTRING, PCWSTR, Result},
};

use super::OwnedEvent;

/// Pumps Win32 messages on the current thread until `stop` is signaled, `WM_QUIT` arrives, or
/// waiting fails, invoking `dispatch` for each non-quit message.
pub(in crate::windows) fn run_message_loop_with(stop: &OwnedEvent, mut dispatch: impl FnMut(&MSG)) {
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
            dispatch(&msg);
        }
    }
}

/// Pumps and dispatches Win32 messages on the current thread until `stop` is signaled, `WM_QUIT`
/// arrives, or waiting fails.
pub(in crate::windows) fn run_message_loop(stop: &OwnedEvent) {
    run_message_loop_with(stop, |msg| {
        // SAFETY: Win32 just populated `msg` for this thread's message queue.
        unsafe {
            let _ = TranslateMessage(msg);
            DispatchMessageW(msg);
        }
    });
}

/// RAII owner for a Win32 window created on the current thread.
pub(in crate::windows) struct OwnedHwnd(HWND);

impl OwnedHwnd {
    /// # Safety
    /// If `hwnd` is non-null, the caller must transfer unique ownership of a live `HWND` created on
    /// the current thread and drop this guard on that same thread without destroying it elsewhere.
    pub(in crate::windows) unsafe fn new(hwnd: HWND) -> Option<Self> {
        (!hwnd.0.is_null()).then_some(Self(hwnd))
    }

    pub(in crate::windows) const fn raw(&self) -> HWND {
        self.0
    }
}

impl Drop for OwnedHwnd {
    fn drop(&mut self) {
        // SAFETY: This guard uniquely owns the HWND and drops on its creating thread.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

/// RAII owner for a registered Win32 window class.
pub(in crate::windows) struct OwnedWindowClass {
    class_name: HSTRING,
    instance: HINSTANCE,
}

impl OwnedWindowClass {
    pub(in crate::windows) fn register(
        class_name: HSTRING,
        instance: HINSTANCE,
        wnd_proc: WNDPROC,
    ) -> Result<Self> {
        let wc = WNDCLASSEXW {
            cbSize: u32::try_from(size_of::<WNDCLASSEXW>()).unwrap_or(0),
            lpfnWndProc: wnd_proc,
            hInstance: instance,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        // SAFETY: `wc` is properly initialized and `class_name` remains live through RegisterClassExW.
        let atom = unsafe { RegisterClassExW(&raw const wc) };
        if atom == 0 {
            return Err(Error::from_win32());
        }
        Ok(Self {
            class_name,
            instance,
        })
    }

    pub(in crate::windows) const fn class_name(&self) -> &HSTRING {
        &self.class_name
    }

    pub(in crate::windows) const fn instance(&self) -> HINSTANCE {
        self.instance
    }
}

impl Drop for OwnedWindowClass {
    fn drop(&mut self) {
        // SAFETY: All windows using this class are destroyed before this guard drops.
        let _ = unsafe { UnregisterClassW(&self.class_name, Some(self.instance)) };
    }
}

/// RAII guard binding `GWLP_USERDATA` on `hwnd` to `&'a T` and clearing it to `0` on drop.
///
/// Deliberately omits `#[may_dangle]` so Rust's drop checker (`dropck_outlives`) enforces that
/// `T` strictly outlives this guard's drop.
pub(in crate::windows) struct WindowUserDataGuard<'a, T> {
    hwnd: HWND,
    _state: PhantomData<&'a T>,
    _not_send_sync: PhantomData<*mut ()>,
}

impl<'a, T> WindowUserDataGuard<'a, T> {
    /// # Safety
    /// `hwnd` must be a live window owned by the current thread that outlives this guard (so `Drop`
    /// runs before `DestroyWindow`), and its window procedure must only interpret `GWLP_USERDATA`
    /// as `*const T` while this guard is alive.
    pub(in crate::windows) unsafe fn install(hwnd: HWND, state: &'a T) -> Result<Self> {
        // SAFETY: Clears thread error before SetWindowLongPtrW, which returns 0 on both
        // prior-zero and error.
        unsafe { SetLastError(ERROR_SUCCESS) };
        let state_ptr = std::ptr::from_ref(state) as isize;
        // SAFETY: `hwnd` is live on this thread; Drop clears GWLP_USERDATA before `state` drops.
        let prev = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr) };
        // SAFETY: Reads the Win32 error status recorded by SetWindowLongPtrW on this thread.
        if prev == 0 && unsafe { GetLastError() } != ERROR_SUCCESS {
            return Err(Error::from_win32());
        }
        Ok(Self {
            hwnd,
            _state: PhantomData,
            _not_send_sync: PhantomData,
        })
    }
}

impl<T> Drop for WindowUserDataGuard<'_, T> {
    fn drop(&mut self) {
        // SAFETY: Clears GWLP_USERDATA on the window's owning thread before state or HWND drops.
        let _ = unsafe { SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0) };
    }
}

/// RAII guard for a Win32 clipboard format listener registered via `AddClipboardFormatListener`.
pub(in crate::windows) struct ClipboardListenerGuard {
    hwnd: HWND,
    _not_send_sync: PhantomData<*mut ()>,
}

impl ClipboardListenerGuard {
    pub(in crate::windows) fn register(hwnd: HWND) -> Result<Self> {
        // SAFETY: `hwnd` is a live window owned by this thread; Drop calls RemoveClipboardFormatListener.
        unsafe { AddClipboardFormatListener(hwnd) }?;
        Ok(Self {
            hwnd,
            _not_send_sync: PhantomData,
        })
    }
}

impl Drop for ClipboardListenerGuard {
    fn drop(&mut self) {
        // SAFETY: Listener was registered on `self.hwnd` on this thread and is removed once.
        let _ = unsafe { RemoveClipboardFormatListener(self.hwnd) };
    }
}

/// RAII guard for a Win32 hotkey registered via `RegisterHotKey`.
pub(in crate::windows) struct OwnedHotKey {
    hwnd: Option<HWND>,
    id: i32,
    _not_send_sync: PhantomData<*mut ()>,
}

impl OwnedHotKey {
    pub(in crate::windows) fn register(
        hwnd: Option<HWND>,
        id: i32,
        modifiers: HOT_KEY_MODIFIERS,
        vk: u32,
    ) -> Result<Self> {
        // SAFETY: Registers a hotkey on this thread/window; Drop calls UnregisterHotKey once.
        unsafe { RegisterHotKey(hwnd, id, modifiers, vk) }?;
        Ok(Self {
            hwnd,
            id,
            _not_send_sync: PhantomData,
        })
    }
}

impl Drop for OwnedHotKey {
    fn drop(&mut self) {
        // SAFETY: Hotkey was registered on this thread/window and is unregistered once on Drop.
        let _ = unsafe { UnregisterHotKey(self.hwnd, self.id) };
    }
}
