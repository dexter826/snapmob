// WinHTTP handle ownership and SSRF status callback FFI are isolated in this private module.
#![allow(unsafe_code)]

use std::{
    ffi::c_void,
    net::IpAddr,
    str::FromStr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use parking_lot::Mutex;
use snapmob_core::domain::is_public_ip;
use windows::{
    Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_CALLBACK_STATUS_CONNECTING_TO_SERVER,
        WINHTTP_CALLBACK_STATUS_NAME_RESOLVED, WinHttpCloseHandle, WinHttpOpen,
        WinHttpSetStatusCallback, WinHttpSetTimeouts,
    },
    core::{HSTRING, PCWSTR},
};

const RESOLVE_TIMEOUT_MS: i32 = 2_000;
const CONNECT_TIMEOUT_MS: i32 = 3_000;
const SEND_TIMEOUT_MS: i32 = 3_000;
const RECEIVE_TIMEOUT_MS: i32 = 4_000;

pub(super) const SSRF_CALLBACK_FLAGS: u32 =
    WINHTTP_CALLBACK_STATUS_NAME_RESOLVED | WINHTTP_CALLBACK_STATUS_CONNECTING_TO_SERVER;

/// Raw `WinHTTP` handle pointer (`HINTERNET` in `winhttp.h`, represented as `*mut c_void` in `windows` 0.61).
#[allow(non_camel_case_types, clippy::upper_case_acronyms)]
pub(super) type HINTERNET = *mut c_void;

/// RAII owner for a `WinHTTP` `HINTERNET` session or connection handle.
pub(crate) struct OwnedHinternet(HINTERNET);

impl OwnedHinternet {
    /// # Safety
    /// If `raw` is non-null, the caller must transfer unique ownership of a live `WinHTTP` handle
    /// opened by `WinHttpOpen` or `WinHttpConnect` that must be closed via `WinHttpCloseHandle`,
    /// and must not close it elsewhere.
    pub(super) unsafe fn new(raw: HINTERNET) -> Option<Self> {
        (!raw.is_null()).then_some(Self(raw))
    }

    pub(super) const fn raw(&self) -> HINTERNET {
        self.0
    }
}

impl Drop for OwnedHinternet {
    fn drop(&mut self) {
        // SAFETY: This guard uniquely owns the WinHTTP handle and closes it once.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

pub(crate) fn open_session(user_agent: &str) -> Option<OwnedHinternet> {
    let agent = HSTRING::from(user_agent);
    // SAFETY: `agent` is a valid NUL-terminated UTF-16 string; `WINHTTP_ACCESS_TYPE_NO_PROXY`
    // prevents local/WPAD proxies from bypassing IP validation; synchronous mode (`dwflags = 0`).
    let session = unsafe {
        OwnedHinternet::new(WinHttpOpen(
            &agent,
            WINHTTP_ACCESS_TYPE_NO_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ))
    }?;

    // SAFETY: `session.raw()` is a live WinHTTP session handle.
    unsafe {
        WinHttpSetTimeouts(
            session.raw(),
            RESOLVE_TIMEOUT_MS,
            CONNECT_TIMEOUT_MS,
            SEND_TIMEOUT_MS,
            RECEIVE_TIMEOUT_MS,
        )
    }
    .ok()?;
    Some(session)
}

/// Thread-safe owner for a `WinHTTP` request handle that supports one-shot cancellation via
/// `WinHttpCloseHandle` from either the status callback or another thread (`cancel_inflight`).
pub(crate) struct ActiveRequest {
    handle: Mutex<Option<HINTERNET>>,
}

// SAFETY: WinHTTP `HINTERNET` request handles are safe to close from another thread via
// `WinHttpCloseHandle` to abort an in-flight synchronous operation.
unsafe impl Send for ActiveRequest {}
// SAFETY: Concurrent access to the raw handle is serialized by `self.handle`, guaranteeing
// `WinHttpCloseHandle` is called at most once.
unsafe impl Sync for ActiveRequest {}

impl ActiveRequest {
    /// # Safety
    /// If `raw` is non-null, caller transfers unique ownership of a live `WinHttpOpenRequest` handle.
    pub(super) unsafe fn new(raw: HINTERNET) -> Option<Self> {
        (!raw.is_null()).then(|| Self {
            handle: Mutex::new(Some(raw)),
        })
    }

    pub(super) fn raw_if_open(&self) -> Option<HINTERNET> {
        *self.handle.lock()
    }

    pub(crate) fn close(&self) {
        let raw = self.handle.lock().take();
        if let Some(raw) = raw {
            // SAFETY: `raw` was uniquely owned and is closed at most once.
            let _ = unsafe { WinHttpCloseHandle(raw) };
        }
    }

    pub(super) fn close_and_uninstall_callback(&self) {
        let raw = self.handle.lock().take();
        if let Some(raw) = raw {
            // SAFETY: `raw` is still open and uniquely owned; clear callback before closing.
            unsafe {
                let _ = WinHttpSetStatusCallback(raw, None, 0, 0);
                let _ = WinHttpCloseHandle(raw);
            }
        }
    }
}

pub(crate) struct CallbackContext {
    pub(crate) request: Arc<ActiveRequest>,
    pub(crate) blocked: AtomicBool,
    pub(crate) cancelled: AtomicBool,
}

impl CallbackContext {
    pub(super) fn is_aborted(&self) -> bool {
        self.blocked.load(Ordering::Acquire) || self.cancelled.load(Ordering::Acquire)
    }
}

pub(super) struct RequestGuard<'a> {
    pub(super) inflight: &'a Mutex<Option<Arc<CallbackContext>>>,
    pub(super) ctx: Arc<CallbackContext>,
}

impl Drop for RequestGuard<'_> {
    fn drop(&mut self) {
        {
            let mut slot = self.inflight.lock();
            if slot
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &self.ctx))
            {
                *slot = None;
            }
        }
        self.ctx.request.close_and_uninstall_callback();
    }
}

pub(super) unsafe extern "system" fn winhttp_status_callback(
    _hinternet: HINTERNET,
    dwcontext: usize,
    dwinternetstatus: u32,
    lpvstatusinformation: *mut c_void,
    dwstatusinformationlength: u32,
) {
    let _ = std::panic::catch_unwind(|| {
        if dwcontext == 0 {
            return;
        }
        if dwinternetstatus != WINHTTP_CALLBACK_STATUS_NAME_RESOLVED
            && dwinternetstatus != WINHTTP_CALLBACK_STATUS_CONNECTING_TO_SERVER
        {
            return;
        }
        // SAFETY: `dwcontext` was passed as `Arc::as_ptr(&ctx) as usize` to `WinHttpSendRequest`
        // and `RequestGuard` keeps `ctx` alive until after the synchronous call returns and the
        // callback is uninstalled.
        let ctx = unsafe { &*(dwcontext as *const CallbackContext) };
        if ctx.is_aborted() {
            ctx.request.close();
            return;
        }
        // SAFETY: For `NAME_RESOLVED` and `CONNECTING_TO_SERVER`, WinHTTP provides a pointer to a
        // NUL-terminated UTF-16 IP string.
        let ip_text =
            unsafe { read_winhttp_wide_str(lpvstatusinformation, dwstatusinformationlength) };
        let allowed = ip_text
            .as_deref()
            .and_then(parse_winhttp_ip_str)
            .is_some_and(is_public_ip);
        if !allowed {
            ctx.blocked.store(true, Ordering::Release);
            ctx.request.close();
        }
    });
}

/// # Safety
/// If `ptr` is non-null and `len > 0`, `ptr` must point to a NUL-terminated UTF-16 string valid
/// for reading up to the first NUL terminator or `len.min(128)` code units.
unsafe fn read_winhttp_wide_str(ptr: *mut c_void, len: u32) -> Option<String> {
    if ptr.is_null() || len == 0 {
        return None;
    }
    let max_units = usize::try_from(len).ok()?.min(128);
    let wide_ptr = ptr.cast::<u16>();
    let mut units = Vec::with_capacity(max_units.min(64));
    for index in 0..max_units {
        // SAFETY: Reading one UTF-16 code unit at a time and stopping immediately at NUL avoids
        // reading past the allocation regardless of whether WinHTTP reports `len` in chars or bytes.
        let unit = unsafe { wide_ptr.add(index).read_unaligned() };
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    String::from_utf16(&units).ok()
}

pub(super) fn parse_winhttp_ip_str(raw: &str) -> Option<IpAddr> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(trimmed);
    IpAddr::from_str(unbracketed).ok()
}
