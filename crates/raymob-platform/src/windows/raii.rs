// Win32 handle and resource ownership is implemented in this private module.
#![allow(unsafe_code)]

use std::{ffi::c_void, marker::PhantomData};

use windows::{
    Win32::{
        Foundation::{
            CloseHandle, E_INVALIDARG, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError,
            GlobalFree, HANDLE, HGLOBAL, HINSTANCE, HLOCAL, HWND, LocalFree, SetLastError,
            WAIT_EVENT,
        },
        Graphics::Gdi::{DeleteObject, GetDC, HBITMAP, HDC, HGDIOBJ, ReleaseDC},
        Security::Cryptography::CRYPT_INTEGER_BLOB,
        System::{
            DataExchange::{
                AddClipboardFormatListener, CloseClipboard, OpenClipboard,
                RemoveClipboardFormatListener, SetClipboardData,
            },
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
            Registry::{HKEY, RegCloseKey},
            Threading::{CreateEventW, CreateMutexW, INFINITE, SetEvent},
        },
        UI::{
            Input::KeyboardAndMouse::{HOT_KEY_MODIFIERS, RegisterHotKey, UnregisterHotKey},
            WindowsAndMessaging::{
                DestroyIcon, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetIconInfo, HHOOK,
                HICON, ICONINFO, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
                PeekMessageW, QS_ALLINPUT, RegisterClassExW, SetWindowLongPtrW, TranslateMessage,
                UnhookWindowsHookEx, UnregisterClassW, WM_QUIT, WNDCLASSEXW, WNDPROC,
            },
        },
    },
    core::{Error, HSTRING, PCWSTR, Result},
};
use zeroize::Zeroize;

pub(super) struct OwnedHandle(HANDLE);

// SAFETY: Kernel event and process handles can be signaled, queried, and closed from any thread.
unsafe impl Send for OwnedHandle {}
// SAFETY: Concurrent kernel handle operations are synchronized by the OS; the owner keeps the handle live.
unsafe impl Sync for OwnedHandle {}

impl OwnedHandle {
    /// # Safety
    /// If `handle` is valid (not invalid/null), the caller must transfer unique ownership of an
    /// open Win32 kernel handle that may be closed via `CloseHandle` from any thread, and must not
    /// close it elsewhere.
    pub(super) unsafe fn from_raw(handle: HANDLE) -> Option<Self> {
        (!handle.is_invalid()).then_some(Self(handle))
    }

    pub(super) const fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: This guard uniquely owns the kernel handle and closes it once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// RAII owner for a manual-reset Win32 event handle created with `EVENT_MODIFY_STATE` access.
pub(super) struct OwnedEvent(OwnedHandle);

impl OwnedEvent {
    pub(super) fn create_manual_reset() -> Result<Self> {
        // SAFETY: No attributes or name are needed for the unnamed manual-reset shutdown event.
        let handle = unsafe { CreateEventW(None, true, false, None) }?;
        Ok(Self(OwnedHandle(handle)))
    }

    pub(super) const fn raw(&self) -> HANDLE {
        self.0.raw()
    }

    pub(super) fn signal(&self) -> Result<()> {
        // SAFETY: `self` owns a live event created with EVENT_MODIFY_STATE access.
        unsafe { SetEvent(self.0.raw()) }
    }
}

/// Pumps Win32 messages on the current thread until `stop` is signaled, `WM_QUIT` arrives, or
/// waiting fails, invoking `dispatch` for each non-quit message.
pub(super) fn run_message_loop_with(stop: &OwnedEvent, mut dispatch: impl FnMut(&MSG)) {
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
pub(super) fn run_message_loop(stop: &OwnedEvent) {
    run_message_loop_with(stop, |msg| {
        // SAFETY: Win32 just populated `msg` for this thread's message queue.
        unsafe {
            let _ = TranslateMessage(msg);
            DispatchMessageW(msg);
        }
    });
}

pub(super) struct OwnedHhook(HHOOK);

impl OwnedHhook {
    /// # Safety
    /// If `hook` is non-null, the caller must transfer unique ownership of a live `HHOOK`
    /// installed on the current thread and drop this guard on that same thread without unhooking
    /// it elsewhere.
    pub(super) unsafe fn new(hook: HHOOK) -> Option<Self> {
        (!hook.0.is_null()).then_some(Self(hook))
    }
}

impl Drop for OwnedHhook {
    fn drop(&mut self) {
        // SAFETY: This guard uniquely owns the hook and drops on its installing thread.
        let _ = unsafe { UnhookWindowsHookEx(self.0) };
    }
}

/// RAII owner for a Win32 window created on the current thread.
pub(super) struct OwnedHwnd(HWND);

impl OwnedHwnd {
    /// # Safety
    /// If `hwnd` is non-null, the caller must transfer unique ownership of a live `HWND` created on
    /// the current thread and drop this guard on that same thread without destroying it elsewhere.
    pub(super) unsafe fn new(hwnd: HWND) -> Option<Self> {
        (!hwnd.0.is_null()).then_some(Self(hwnd))
    }

    pub(super) const fn raw(&self) -> HWND {
        self.0
    }
}

impl Drop for OwnedHwnd {
    fn drop(&mut self) {
        // SAFETY: This guard uniquely owns the HWND and drops on its creating thread.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

/// RAII owner for a Win32 `HICON` handle.
pub(super) struct OwnedHicon(HICON);

impl OwnedHicon {
    /// # Safety
    /// If `hicon` is non-null, the caller must transfer unique ownership of a live `HICON` that
    /// must be freed via `DestroyIcon`, and must not destroy it elsewhere.
    pub(super) unsafe fn new(hicon: HICON) -> Option<Self> {
        (!hicon.0.is_null()).then_some(Self(hicon))
    }

    pub(super) const fn raw(&self) -> HICON {
        self.0
    }
}

impl Drop for OwnedHicon {
    fn drop(&mut self) {
        // SAFETY: This guard uniquely owns the HICON and destroys it once.
        let _ = unsafe { DestroyIcon(self.0) };
    }
}

/// RAII guard for an open Win32 clipboard session on the current thread.
pub(super) struct ClipboardGuard {
    _not_send_sync: PhantomData<*mut ()>,
}

impl ClipboardGuard {
    pub(super) fn open(owner: Option<HWND>) -> Result<Self> {
        // SAFETY: OpenClipboard accepts an optional window handle and pairs with CloseClipboard in Drop.
        unsafe { OpenClipboard(owner) }?;
        Ok(Self {
            _not_send_sync: PhantomData,
        })
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: This guard was created by a successful OpenClipboard on this thread.
        let _ = unsafe { CloseClipboard() };
    }
}

/// RAII owner for a registered Win32 window class.
pub(super) struct OwnedWindowClass {
    class_name: HSTRING,
    instance: HINSTANCE,
}

impl OwnedWindowClass {
    pub(super) fn register(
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

    pub(super) const fn class_name(&self) -> &HSTRING {
        &self.class_name
    }

    pub(super) const fn instance(&self) -> HINSTANCE {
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
pub(super) struct WindowUserDataGuard<'a, T> {
    hwnd: HWND,
    _state: PhantomData<&'a T>,
    _not_send_sync: PhantomData<*mut ()>,
}

impl<'a, T> WindowUserDataGuard<'a, T> {
    /// # Safety
    /// `hwnd` must be a live window owned by the current thread that outlives this guard (so `Drop`
    /// runs before `DestroyWindow`), and its window procedure must only interpret `GWLP_USERDATA`
    /// as `*const T` while this guard is alive.
    pub(super) unsafe fn install(hwnd: HWND, state: &'a T) -> Result<Self> {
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
pub(super) struct ClipboardListenerGuard {
    hwnd: HWND,
    _not_send_sync: PhantomData<*mut ()>,
}

impl ClipboardListenerGuard {
    pub(super) fn register(hwnd: HWND) -> Result<Self> {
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

/// RAII lock guard for reading a borrowed `HGLOBAL` while the open [`ClipboardGuard`] session
/// remains alive.
pub(super) struct GlobalLockGuard<'a> {
    handle: HGLOBAL,
    ptr: *mut c_void,
    size: usize,
    _owner: PhantomData<&'a ClipboardGuard>,
    _not_send_sync: PhantomData<*mut ()>,
}

impl<'a> GlobalLockGuard<'a> {
    /// # Safety
    /// `handle` must be a valid `HGLOBAL` returned from the open clipboard session guarded by
    /// `_clipboard`.
    pub(super) unsafe fn lock(handle: HGLOBAL, _clipboard: &'a ClipboardGuard) -> Result<Self> {
        // SAFETY: Caller guarantees `handle` is a live HGLOBAL tied to `_clipboard`.
        let size = unsafe { GlobalSize(handle) };
        // SAFETY: Caller guarantees `handle` is a live HGLOBAL; Drop unlocks it once.
        let ptr = unsafe { GlobalLock(handle) };
        if ptr.is_null() {
            return Err(Error::from_win32());
        }
        Ok(Self {
            handle,
            ptr,
            size,
            _owner: PhantomData,
            _not_send_sync: PhantomData,
        })
    }

    pub(super) fn as_bytes(&self) -> &[u8] {
        if self.size == 0 {
            return &[];
        }
        // SAFETY: `self.ptr` is non-null and locked for `self.size` readable bytes until Drop.
        unsafe { std::slice::from_raw_parts(self.ptr.cast::<u8>(), self.size) }
    }
}

impl Drop for GlobalLockGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.handle` was locked in `GlobalLockGuard::lock` and is unlocked once here.
        let _ = unsafe { GlobalUnlock(self.handle) };
    }
}

/// RAII owner for a `GMEM_MOVEABLE` global memory allocation prepared for `SetClipboardData`.
pub(super) struct OwnedGlobalMem(Option<HGLOBAL>);

impl OwnedGlobalMem {
    pub(super) fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.is_empty() {
            return Err(Error::from_hresult(E_INVALIDARG));
        }
        // SAFETY: Allocates a movable global memory block owned by this guard until Drop or transfer.
        let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }?;
        let owned = Self(Some(handle));
        // SAFETY: `handle` is uniquely owned by `owned` and locked exclusively across the copy.
        let ptr = unsafe { GlobalLock(handle) };
        if ptr.is_null() {
            return Err(Error::from_win32());
        }
        // SAFETY: `ptr` points to `bytes.len()` writable bytes; unlock runs immediately after copy.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
            let _ = GlobalUnlock(handle);
        }
        Ok(owned)
    }

    /// Transfers ownership of this `HGLOBAL` to the open clipboard via `SetClipboardData`.
    /// On error, Windows does not take ownership, so `Drop` frees the allocation cleanly.
    pub(super) fn set_clipboard_data(
        mut self,
        format: u32,
        _clipboard: &ClipboardGuard,
    ) -> Result<()> {
        let Some(handle) = self.0 else {
            return Err(Error::from_hresult(E_INVALIDARG));
        };
        // SAFETY: `_clipboard` proves the clipboard is open on this thread and `handle` is GMEM_MOVEABLE.
        unsafe { SetClipboardData(format, Some(HANDLE(handle.0))) }?;
        self.0 = None;
        Ok(())
    }
}

impl Drop for OwnedGlobalMem {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            // SAFETY: Ownership was not transferred to the clipboard; free the HGLOBAL once.
            let _ = unsafe { GlobalFree(Some(handle)) };
        }
    }
}

/// RAII guard for a Win32 hotkey registered via `RegisterHotKey`.
pub(super) struct OwnedHotKey {
    hwnd: Option<HWND>,
    id: i32,
    _not_send_sync: PhantomData<*mut ()>,
}

impl OwnedHotKey {
    pub(super) fn register(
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

/// RAII owner for a DPAPI `DATA_BLOB` allocated via `LocalAlloc`.
/// Zeroizes the buffer before calling `LocalFree`.
pub(super) struct DpapiBuffer {
    ptr: *mut u8,
    len: usize,
}

impl DpapiBuffer {
    /// # Safety
    /// `blob.pbData` must be either null or a `LocalAlloc`-allocated buffer uniquely owned by
    /// this guard with at least `blob.cbData` readable and writable bytes.
    pub(super) unsafe fn from_blob(blob: CRYPT_INTEGER_BLOB) -> Self {
        let len = usize::try_from(blob.cbData).unwrap_or(0);
        Self {
            ptr: blob.pbData,
            len,
        }
    }

    pub(super) fn as_slice(&self) -> &[u8] {
        if self.ptr.is_null() || self.len == 0 {
            return &[];
        }
        // SAFETY: Constructor guarantees `self.ptr` points to `self.len` initialized readable bytes.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for DpapiBuffer {
    fn drop(&mut self) {
        if self.ptr.is_null() {
            return;
        }
        if self.len > 0 {
            // SAFETY: Constructor guarantees exclusive mutable access to `self.len` bytes until LocalFree.
            let slice = unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) };
            slice.zeroize();
        }
        // SAFETY: `self.ptr` was allocated by Win32 DPAPI via LocalAlloc and is freed once here.
        let _ = unsafe { LocalFree(Some(HLOCAL(self.ptr.cast()))) };
        self.ptr = std::ptr::null_mut();
        self.len = 0;
    }
}

/// RAII owner for a named Win32 mutex used for single-instance enforcement.
pub(super) struct OwnedMutex {
    _handle: OwnedHandle,
}

impl OwnedMutex {
    /// Creates a named mutex without acquiring thread-affine ownership.
    /// Returns `Ok(None)` when a mutex with the same name already exists.
    pub(super) fn try_create(name: &HSTRING) -> Result<Option<Self>> {
        // SAFETY: SetLastError clears thread-local error state before CreateMutexW.
        unsafe { SetLastError(ERROR_SUCCESS) };
        // SAFETY: `name` is a valid null-terminated UTF-16 string; bInitialOwner is false.
        let handle = unsafe { CreateMutexW(None, false, name) }?;
        // SAFETY: GetLastError reads the error status recorded by CreateMutexW on this thread.
        let last_error = unsafe { GetLastError() };
        // SAFETY: `handle` was just returned by CreateMutexW and is uniquely owned here.
        let owned = unsafe { OwnedHandle::from_raw(handle) }.ok_or_else(Error::from_win32)?;
        if last_error == ERROR_ALREADY_EXISTS {
            // Drop `owned` immediately so we do not keep the existing mutex alive.
            return Ok(None);
        }
        Ok(Some(Self { _handle: owned }))
    }
}

/// RAII owner for an opened Win32 registry key handle.
pub(super) struct OwnedHkey(HKEY);

impl OwnedHkey {
    /// # Safety
    /// If `hkey` is non-null, the caller must transfer unique ownership of a live opened/created
    /// `HKEY` (not a predefined root handle such as `HKEY_CURRENT_USER`) that must be closed via
    /// `RegCloseKey`, and must not close it elsewhere.
    pub(super) unsafe fn new(hkey: HKEY) -> Option<Self> {
        (!hkey.0.is_null()).then_some(Self(hkey))
    }

    pub(super) const fn raw(&self) -> HKEY {
        self.0
    }
}

impl Drop for OwnedHkey {
    fn drop(&mut self) {
        // SAFETY: This guard uniquely owns the registry key handle and closes it once.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

/// RAII owner for the screen device context obtained via `GetDC(None)`.
pub(super) struct OwnedScreenDc(HDC);

impl OwnedScreenDc {
    pub(super) fn acquire() -> Result<Self> {
        // SAFETY: Passing None requests the screen DC, released in Drop via ReleaseDC(None, hdc).
        let hdc = unsafe { GetDC(None) };
        if hdc.0.is_null() {
            return Err(Error::from_win32());
        }
        Ok(Self(hdc))
    }

    pub(super) const fn raw(&self) -> HDC {
        self.0
    }
}

impl Drop for OwnedScreenDc {
    fn drop(&mut self) {
        // SAFETY: `self.0` was returned by GetDC(None) and has not been released yet.
        let _ = unsafe { ReleaseDC(None, self.0) };
    }
}

/// RAII owner for a GDI `HBITMAP` handle.
pub(super) struct OwnedHbitmap(HBITMAP);

impl OwnedHbitmap {
    /// # Safety
    /// If `bitmap` is non-null, the caller must transfer unique ownership of a live GDI `HBITMAP`
    /// not selected into any DC that must be freed via `DeleteObject`, and must not delete it
    /// elsewhere.
    pub(super) unsafe fn new(bitmap: HBITMAP) -> Option<Self> {
        (!bitmap.0.is_null()).then_some(Self(bitmap))
    }

    pub(super) const fn raw(&self) -> HBITMAP {
        self.0
    }
}

impl Drop for OwnedHbitmap {
    fn drop(&mut self) {
        // SAFETY: This guard uniquely owns the GDI bitmap object and deletes it once.
        let _ = unsafe { DeleteObject(HGDIOBJ(self.0.0)) };
    }
}

/// RAII owner for the bitmaps allocated by `GetIconInfo`.
pub(super) struct OwnedIconInfo {
    pub(super) color: Option<OwnedHbitmap>,
    pub(super) mask: Option<OwnedHbitmap>,
}

impl OwnedIconInfo {
    pub(super) fn from_icon(icon: &OwnedHicon) -> Result<Self> {
        let mut info = ICONINFO::default();
        // SAFETY: `icon.raw()` is a live HICON and `info` is valid writable output storage.
        unsafe { GetIconInfo(icon.raw(), &raw mut info) }?;
        // SAFETY: `GetIconInfo` allocates fresh `hbmColor` and `hbmMask` bitmaps uniquely owned by the caller.
        let (color, mask) = unsafe {
            (
                OwnedHbitmap::new(info.hbmColor),
                OwnedHbitmap::new(info.hbmMask),
            )
        };
        Ok(Self { color, mask })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::GetHandleInformation;

    #[test]
    fn owned_handle_closes_event_on_drop() -> windows::core::Result<()> {
        let owned = OwnedEvent::create_manual_reset()?;
        let handle = owned.raw();
        let mut flags = 0;
        // SAFETY: The event is live and flags is a valid output.
        unsafe { GetHandleInformation(handle, &raw mut flags) }?;
        drop(owned);
        // SAFETY: GetHandleInformation validates a handle value, including a closed one.
        let result = unsafe { GetHandleInformation(handle, &raw mut flags) };
        assert!(result.is_err());
        Ok(())
    }

    #[test]
    fn owned_mutex_releases_on_drop() -> windows::core::Result<()> {
        let name = HSTRING::from(format!(
            r"Local\MOB.RayMOB.Test.RaiiMutex.{}",
            std::process::id()
        ));
        let first = OwnedMutex::try_create(&name)?.expect("first mutex creation succeeds");
        assert!(OwnedMutex::try_create(&name)?.is_none());
        drop(first);
        let third = OwnedMutex::try_create(&name)?;
        assert!(third.is_some());
        Ok(())
    }

    #[test]
    fn dpapi_buffer_reads_and_frees_local_alloc() -> windows::core::Result<()> {
        use windows::Win32::System::Memory::{LPTR, LocalAlloc};

        let secret = b"top-secret-bytes";
        // SAFETY: Allocates a zero-initialized LocalAlloc block of `secret.len()` bytes.
        let mem = unsafe { LocalAlloc(LPTR, secret.len()) }?;
        let ptr = mem.0.cast::<u8>();
        assert!(!ptr.is_null());
        // SAFETY: `ptr` points to `secret.len()` writable bytes uniquely owned here.
        unsafe { std::ptr::copy_nonoverlapping(secret.as_ptr(), ptr, secret.len()) };

        let blob = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(secret.len()).expect("fits u32"),
            pbData: ptr,
        };
        // SAFETY: `blob.pbData` was allocated by LocalAlloc with `blob.cbData` bytes and transferred here.
        let guard = unsafe { DpapiBuffer::from_blob(blob) };
        assert_eq!(guard.as_slice(), secret);
        drop(guard);

        // SAFETY: Null pointer with zero length is explicitly allowed by DpapiBuffer.
        let empty = unsafe { DpapiBuffer::from_blob(CRYPT_INTEGER_BLOB::default()) };
        assert_eq!(empty.as_slice(), &[] as &[u8]);
        drop(empty);
        Ok(())
    }

    #[test]
    fn test_global_lock_guard_binds_lifetime_to_clipboard_guard() {
        fn assert_bound(
            handle: HGLOBAL,
            clipboard: &ClipboardGuard,
        ) -> windows::core::Result<GlobalLockGuard<'_>> {
            // SAFETY: Compile-time lifetime check only; this helper is not invoked at runtime.
            unsafe { GlobalLockGuard::lock(handle, clipboard) }
        }

        let check: fn(HGLOBAL, &ClipboardGuard) -> windows::core::Result<GlobalLockGuard<'_>> =
            assert_bound;
        let _ = check;
        assert!(std::mem::needs_drop::<GlobalLockGuard<'_>>());
    }
}
