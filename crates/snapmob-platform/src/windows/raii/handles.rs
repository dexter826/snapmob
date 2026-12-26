// Win32 kernel, GDI, registry, clipboard, and memory handle ownership is isolated here.
#![allow(unsafe_code)]

use std::{ffi::c_void, marker::PhantomData};

use windows::{
    Win32::{
        Foundation::{
            CloseHandle, E_INVALIDARG, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS,
            ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, GetLastError, GlobalFree, HANDLE, HGLOBAL, HLOCAL,
            HWND, LocalFree, RPC_E_CHANGED_MODE, S_FALSE, S_OK, SetLastError,
        },
        Graphics::Gdi::{DeleteObject, GetDC, HBITMAP, HDC, HGDIOBJ, ReleaseDC},
        Security::Cryptography::CRYPT_INTEGER_BLOB,
        System::{
            Com::{
                COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
            },
            DataExchange::{CloseClipboard, OpenClipboard, SetClipboardData},
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
            Registry::{HKEY, RegCloseKey},
            Threading::{
                CreateEventW, CreateMutexW, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE, SetEvent,
            },
        },
        UI::WindowsAndMessaging::{
            DestroyIcon, GetIconInfo, HHOOK, HICON, ICONINFO, UnhookWindowsHookEx,
        },
    },
    core::{Error, HSTRING, Result},
};
use zeroize::Zeroize;

pub(in crate::windows) struct OwnedHandle(HANDLE);

// SAFETY: Kernel event and process handles can be signaled, queried, and closed from any thread.
unsafe impl Send for OwnedHandle {}
// SAFETY: Concurrent kernel handle operations are synchronized by the OS; the owner keeps the handle live.
unsafe impl Sync for OwnedHandle {}

impl OwnedHandle {
    /// # Safety
    /// If `handle` is valid (not invalid/null), the caller must transfer unique ownership of an
    /// open Win32 kernel handle that may be closed via `CloseHandle` from any thread, and must not
    /// close it elsewhere.
    pub(in crate::windows) unsafe fn from_raw(handle: HANDLE) -> Option<Self> {
        (!handle.is_invalid()).then_some(Self(handle))
    }

    pub(in crate::windows) const fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: This guard uniquely owns the kernel handle and closes it once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// RAII owner for a Win32 event handle created with `EVENT_MODIFY_STATE` access.
pub(in crate::windows) struct OwnedEvent(OwnedHandle);

impl OwnedEvent {
    pub(in crate::windows) fn create_manual_reset() -> Result<Self> {
        // SAFETY: No attributes or name are needed for the unnamed manual-reset shutdown event.
        let handle = unsafe { CreateEventW(None, true, false, None) }?;
        Ok(Self(OwnedHandle(handle)))
    }

    pub(in crate::windows) fn create_auto_reset() -> Result<Self> {
        // SAFETY: No attributes or name are needed for the unnamed auto-reset notification event.
        let handle = unsafe { CreateEventW(None, false, false, None) }?;
        Ok(Self(OwnedHandle(handle)))
    }

    pub(in crate::windows) const fn raw(&self) -> HANDLE {
        self.0.raw()
    }

    pub(in crate::windows) fn signal(&self) -> Result<()> {
        // SAFETY: `self` owns a live event created with EVENT_MODIFY_STATE access.
        unsafe { SetEvent(self.0.raw()) }
    }
}

pub(in crate::windows) struct OwnedHhook(HHOOK);

impl OwnedHhook {
    /// # Safety
    /// If `hook` is non-null, the caller must transfer unique ownership of a live `HHOOK`
    /// installed on the current thread and drop this guard on that same thread without unhooking
    /// it elsewhere.
    pub(in crate::windows) unsafe fn new(hook: HHOOK) -> Option<Self> {
        (!hook.0.is_null()).then_some(Self(hook))
    }
}

impl Drop for OwnedHhook {
    fn drop(&mut self) {
        // SAFETY: This guard uniquely owns the hook and drops on its installing thread.
        let _ = unsafe { UnhookWindowsHookEx(self.0) };
    }
}

/// RAII owner for a Win32 `HICON` handle.
pub(in crate::windows) struct OwnedHicon(HICON);

impl OwnedHicon {
    /// # Safety
    /// If `hicon` is non-null, the caller must transfer unique ownership of a live `HICON` that
    /// must be freed via `DestroyIcon`, and must not destroy it elsewhere.
    pub(in crate::windows) unsafe fn new(hicon: HICON) -> Option<Self> {
        (!hicon.0.is_null()).then_some(Self(hicon))
    }

    pub(in crate::windows) const fn raw(&self) -> HICON {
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
pub(in crate::windows) struct ClipboardGuard {
    _not_send_sync: PhantomData<*mut ()>,
}

impl ClipboardGuard {
    pub(in crate::windows) fn open(owner: Option<HWND>) -> Result<Self> {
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

/// RAII lock guard for reading a borrowed `HGLOBAL` while the open [`ClipboardGuard`] session
/// remains alive.
pub(in crate::windows) struct GlobalLockGuard<'a> {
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
    pub(in crate::windows) unsafe fn lock(
        handle: HGLOBAL,
        _clipboard: &'a ClipboardGuard,
    ) -> Result<Self> {
        // SAFETY: Caller guarantees `handle` is a live HGLOBAL tied to `_clipboard`;
        // locking first pins the movable block before querying its size, and `guard` unlocks it on drop.
        let ptr = unsafe { GlobalLock(handle) };
        if ptr.is_null() {
            return Err(Error::from_win32());
        }
        let mut guard = Self {
            handle,
            ptr,
            size: 0,
            _owner: PhantomData,
            _not_send_sync: PhantomData,
        };
        // SAFETY: `handle` is locked and live while `guard` and `_clipboard` remain alive.
        let size = unsafe { GlobalSize(handle) };
        if size > isize::MAX.unsigned_abs() {
            // Dropping `guard` immediately calls `GlobalUnlock(handle)`.
            return Err(Error::from_hresult(E_INVALIDARG));
        }
        guard.size = size;
        Ok(guard)
    }

    pub(in crate::windows) fn as_bytes(&self) -> &[u8] {
        if self.size == 0 {
            return &[];
        }
        // SAFETY: `self.ptr` is non-null, locked for `self.size` readable bytes until Drop,
        // and `lock` verified `self.size <= isize::MAX.unsigned_abs()`.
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
pub(in crate::windows) struct OwnedGlobalMem(Option<HGLOBAL>);

impl OwnedGlobalMem {
    pub(in crate::windows) fn from_bytes(bytes: &[u8]) -> Result<Self> {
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
    pub(in crate::windows) fn set_clipboard_data(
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

/// RAII owner for a DPAPI `DATA_BLOB` allocated via `LocalAlloc`.
/// Zeroizes the buffer before calling `LocalFree`.
pub(in crate::windows) struct DpapiBuffer {
    ptr: *mut u8,
    len: usize,
}

impl DpapiBuffer {
    /// # Safety
    /// `blob.pbData` must be either null or a `LocalAlloc`-allocated buffer uniquely owned by
    /// this guard with at least `blob.cbData` readable and writable bytes.
    pub(in crate::windows) unsafe fn from_blob(blob: CRYPT_INTEGER_BLOB) -> Self {
        let len = usize::try_from(blob.cbData).unwrap_or(0);
        Self {
            ptr: blob.pbData,
            len,
        }
    }

    pub(in crate::windows) fn as_slice(&self) -> &[u8] {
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
pub(in crate::windows) struct OwnedMutex {
    _handle: OwnedHandle,
}

impl OwnedMutex {
    /// Creates a named mutex without acquiring thread-affine ownership.
    /// Returns `Ok(None)` when a mutex with the same name already exists.
    pub(in crate::windows) fn try_create(name: &HSTRING) -> Result<Option<Self>> {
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

    /// Checks whether a named mutex currently exists without creating or acquiring it.
    pub(in crate::windows) fn exists(name: &HSTRING) -> Result<bool> {
        // SAFETY: `name` is a valid null-terminated UTF-16 string; opening with SYNCHRONIZE
        // queries existence without creating a new kernel object or acquiring mutex ownership.
        match unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, name) } {
            Ok(handle) => {
                // SAFETY: `handle` was just opened by `OpenMutexW` and is closed immediately on drop.
                let _owned = unsafe { OwnedHandle::from_raw(handle) };
                Ok(true)
            }
            Err(err) if err.code() == ERROR_FILE_NOT_FOUND.to_hresult() => Ok(false),
            Err(err) if err.code() == ERROR_ACCESS_DENIED.to_hresult() => Ok(true),
            Err(err) => Err(err),
        }
    }
}

/// RAII owner for an opened Win32 registry key handle.
pub(in crate::windows) struct OwnedHkey(HKEY);

impl OwnedHkey {
    /// # Safety
    /// If `hkey` is non-null, the caller must transfer unique ownership of a live opened/created
    /// `HKEY` (not a predefined root handle such as `HKEY_CURRENT_USER`) that must be closed via
    /// `RegCloseKey`, and must not close it elsewhere.
    pub(in crate::windows) unsafe fn new(hkey: HKEY) -> Option<Self> {
        (!hkey.0.is_null()).then_some(Self(hkey))
    }

    pub(in crate::windows) const fn raw(&self) -> HKEY {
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
pub(in crate::windows) struct OwnedScreenDc(HDC);

impl OwnedScreenDc {
    pub(in crate::windows) fn acquire() -> Result<Self> {
        // SAFETY: Passing None requests the screen DC, released in Drop via ReleaseDC(None, hdc).
        let hdc = unsafe { GetDC(None) };
        if hdc.0.is_null() {
            return Err(Error::from_win32());
        }
        Ok(Self(hdc))
    }

    pub(in crate::windows) const fn raw(&self) -> HDC {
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
pub(in crate::windows) struct OwnedHbitmap(HBITMAP);

impl OwnedHbitmap {
    /// # Safety
    /// If `bitmap` is non-null, the caller must transfer unique ownership of a live GDI `HBITMAP`
    /// not selected into any DC that must be freed via `DeleteObject`, and must not delete it
    /// elsewhere.
    pub(in crate::windows) unsafe fn new(bitmap: HBITMAP) -> Option<Self> {
        (!bitmap.0.is_null()).then_some(Self(bitmap))
    }

    pub(in crate::windows) const fn raw(&self) -> HBITMAP {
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
pub(in crate::windows) struct OwnedIconInfo {
    pub(in crate::windows) color: Option<OwnedHbitmap>,
    pub(in crate::windows) mask: Option<OwnedHbitmap>,
}

impl OwnedIconInfo {
    pub(in crate::windows) fn from_icon(icon: &OwnedHicon) -> Result<Self> {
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

/// RAII guard initializing COM on the current thread as Single-Threaded Apartment (STA).
///
/// Paired with `CoUninitialize` in [`Drop`] only when `CoInitializeEx` returned `S_OK` or
/// `S_FALSE`. If the thread was already initialized with a different apartment model
/// (`RPC_E_CHANGED_MODE`), acquisition succeeds without taking ownership of `CoUninitialize`.
pub(in crate::windows) struct OwnedComSta {
    should_uninit: bool,
    _not_send_sync: PhantomData<*const ()>,
}

impl OwnedComSta {
    pub(in crate::windows) fn acquire() -> Result<Self> {
        // SAFETY: `pvReserved` is `None` as required by `CoInitializeEx`; STA with legacy OLE 1
        // DDE disabled is safe to initialize on any thread and is paired with `CoUninitialize`
        // only when `S_OK` or `S_FALSE` is returned.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        match hr {
            S_OK | S_FALSE => Ok(Self {
                should_uninit: true,
                _not_send_sync: PhantomData,
            }),
            RPC_E_CHANGED_MODE => Ok(Self {
                should_uninit: false,
                _not_send_sync: PhantomData,
            }),
            err => Err(Error::from_hresult(err)),
        }
    }

    #[cfg(test)]
    pub(super) const fn will_uninitialize(&self) -> bool {
        self.should_uninit
    }
}

impl Drop for OwnedComSta {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: `CoInitializeEx` returned `S_OK` or `S_FALSE` on this thread and
            // `OwnedComSta` is `!Send` / `!Sync`, guaranteeing `CoUninitialize` runs once on
            // the matching apartment thread.
            unsafe { CoUninitialize() };
        }
    }
}
