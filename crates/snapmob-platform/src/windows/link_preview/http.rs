// WinHTTP request execution, header queries, and bounded reads require Win32 FFI.
#![allow(unsafe_code)]

use std::{rc::Rc, sync::atomic::AtomicBool, time::Instant};

use async_channel::Receiver;
use snapmob_core::{
    domain::{
        HttpUrl, HttpsUrlParts, LinkPreviewScope, classify_link_preview_scope,
        parse_https_url_parts, resolve_https_url,
    },
    ports::LinkPreviewFetchError,
};
use windows::{
    Win32::{
        Foundation::ERROR_INSUFFICIENT_BUFFER,
        Networking::WinHttp::{
            WINHTTP_DISABLE_AUTHENTICATION, WINHTTP_DISABLE_COOKIES, WINHTTP_DISABLE_REDIRECTS,
            WINHTTP_FLAG_SECURE, WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_QUERY_FLAG_NUMBER,
            WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE, WinHttpConnect, WinHttpOpenRequest,
            WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
            WinHttpSetOption, WinHttpSetStatusCallback,
        },
    },
    core::{HSTRING, PCWSTR},
};

use super::session::{
    ActiveRequest, CallbackContext, HINTERNET, OwnedHinternet, RequestGuard, SSRF_CALLBACK_FLAGS,
    winhttp_status_callback,
};

const MAX_LOCATION_HEADER_BYTES: u32 = 16 * 1024;
const READ_CHUNK_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReadLimitMode {
    Truncate,
    Reject,
}

#[derive(Clone, Copy)]
pub(super) struct FetchSpec<'a> {
    pub(super) max_bytes: usize,
    pub(super) limit_mode: ReadLimitMode,
    pub(super) max_redirects: usize,
    pub(super) accept_header: &'a str,
}

enum HopOutcome {
    Ok(Vec<u8>),
    Redirect(String),
}

pub(super) fn fetch_https_bytes(
    session: &OwnedHinternet,
    url: &HttpUrl,
    spec: FetchSpec<'_>,
    cancel: &Receiver<()>,
    deadline: Instant,
) -> Result<(Vec<u8>, HttpUrl), LinkPreviewFetchError> {
    let mut current_url = url.clone();

    for hop in 0..=spec.max_redirects {
        if cancel.is_closed() {
            return Err(LinkPreviewFetchError::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(LinkPreviewFetchError::Transient);
        }
        if classify_link_preview_scope(&current_url) == LinkPreviewScope::Blocked {
            return Err(LinkPreviewFetchError::Blocked);
        }
        let parts = parse_https_url_parts(&current_url).ok_or(LinkPreviewFetchError::Blocked)?;

        match execute_https_hop(session, &parts, spec, cancel, deadline)? {
            HopOutcome::Ok(bytes) => return Ok((bytes, current_url)),
            HopOutcome::Redirect(location) => {
                if hop == spec.max_redirects {
                    return Err(LinkPreviewFetchError::Transient);
                }
                current_url = resolve_https_url(current_url.as_str(), &location)
                    .ok_or(LinkPreviewFetchError::Blocked)?;
            }
        }
    }

    Err(LinkPreviewFetchError::Transient)
}

fn check_abort(
    ctx: &CallbackContext,
    cancel: &Receiver<()>,
    deadline: Instant,
) -> Result<(), LinkPreviewFetchError> {
    if ctx.is_blocked() {
        return Err(LinkPreviewFetchError::Blocked);
    }
    if cancel.is_closed() {
        return Err(LinkPreviewFetchError::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(LinkPreviewFetchError::Transient);
    }
    Ok(())
}

fn classify_winhttp_failure(ctx: &CallbackContext, cancel: &Receiver<()>) -> LinkPreviewFetchError {
    if ctx.is_blocked() {
        LinkPreviewFetchError::Blocked
    } else if cancel.is_closed() {
        LinkPreviewFetchError::Cancelled
    } else {
        LinkPreviewFetchError::Transient
    }
}

fn execute_https_hop(
    session: &OwnedHinternet,
    parts: &HttpsUrlParts,
    spec: FetchSpec<'_>,
    cancel: &Receiver<()>,
    deadline: Instant,
) -> Result<HopOutcome, LinkPreviewFetchError> {
    if cancel.is_closed() {
        return Err(LinkPreviewFetchError::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(LinkPreviewFetchError::Transient);
    }

    let server_name = HSTRING::from(parts.host.as_str());
    // SAFETY: `session.raw()` is a live WinHTTP session handle and `server_name` is valid UTF-16.
    let connection =
        unsafe { OwnedHinternet::new(WinHttpConnect(session.raw(), &server_name, parts.port, 0)) }
            .ok_or(LinkPreviewFetchError::Transient)?;

    let verb = HSTRING::from("GET");
    let object_name = HSTRING::from(parts.path_and_query.as_str());
    // SAFETY: `connection.raw()` is a live WinHTTP connection handle; verb and object_name are
    // valid UTF-16; null version/referrer/accept-types request defaults over TLS (`WINHTTP_FLAG_SECURE`).
    let raw_request = unsafe {
        WinHttpOpenRequest(
            connection.raw(),
            &verb,
            &object_name,
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    };
    // SAFETY: `raw_request` was just opened by `WinHttpOpenRequest` and ownership moves to `ActiveRequest`.
    let active_request =
        unsafe { ActiveRequest::new(raw_request) }.ok_or(LinkPreviewFetchError::Transient)?;
    let ctx = Rc::new(CallbackContext {
        request: active_request,
        blocked: AtomicBool::new(false),
    });
    let _guard = RequestGuard {
        ctx: Rc::clone(&ctx),
    };

    let disable_flags: u32 =
        WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_AUTHENTICATION;
    let disable_bytes = disable_flags.to_ne_bytes();
    // SAFETY: `raw_request` is live and owned by `_guard`; `disable_bytes` is a 4-byte DWORD mask.
    unsafe {
        WinHttpSetOption(
            Some(raw_request.cast_const()),
            WINHTTP_OPTION_DISABLE_FEATURE,
            Some(&disable_bytes),
        )
    }
    .map_err(|_| LinkPreviewFetchError::Transient)?;

    // SAFETY: `raw_request` is live and `_guard` uninstalls this callback before dropping `ctx`.
    let prev_cb = unsafe {
        WinHttpSetStatusCallback(
            raw_request,
            Some(winhttp_status_callback),
            SSRF_CALLBACK_FLAGS,
            0,
        )
    };
    if prev_cb.is_some_and(|cb| cb as usize == usize::MAX) {
        return Err(LinkPreviewFetchError::Transient);
    }

    check_abort(&ctx, cancel, deadline)?;

    let headers_utf16: Vec<u16> = format!("Accept: {}\r\n", spec.accept_header)
        .encode_utf16()
        .collect();
    let raw = ctx
        .request
        .raw_if_open()
        .ok_or_else(|| classify_winhttp_failure(&ctx, cancel))?;
    let dw_context = Rc::as_ptr(&ctx) as usize;
    // SAFETY: `raw` is a live request handle, `headers_utf16` is valid UTF-16, and `dw_context`
    // points to `ctx` which `_guard` keeps alive for the full synchronous call.
    unsafe { WinHttpSendRequest(raw, Some(&headers_utf16), None, 0, 0, dw_context) }
        .map_err(|_| classify_winhttp_failure(&ctx, cancel))?;

    check_abort(&ctx, cancel, deadline)?;

    let raw = ctx
        .request
        .raw_if_open()
        .ok_or_else(|| classify_winhttp_failure(&ctx, cancel))?;
    // SAFETY: `raw` is a live request handle whose request was sent; `lpReserved` must be null.
    unsafe { WinHttpReceiveResponse(raw, std::ptr::null_mut()) }
        .map_err(|_| classify_winhttp_failure(&ctx, cancel))?;

    check_abort(&ctx, cancel, deadline)?;

    let raw = ctx
        .request
        .raw_if_open()
        .ok_or_else(|| classify_winhttp_failure(&ctx, cancel))?;
    match query_status_code(raw).ok_or(LinkPreviewFetchError::Transient)? {
        200 => read_response_bounded(&ctx, spec.max_bytes, spec.limit_mode, cancel, deadline)
            .map(HopOutcome::Ok),
        301 | 302 | 303 | 307 | 308 => query_location_header(raw)
            .map(HopOutcome::Redirect)
            .ok_or(LinkPreviewFetchError::Transient),
        _ => Err(LinkPreviewFetchError::Transient),
    }
}

pub(super) fn html_head_complete(bytes: &[u8]) -> bool {
    contains_ascii_case_insensitive(bytes, b"</head>")
        || contains_ascii_case_insensitive(bytes, b"<body")
}

fn contains_ascii_case_insensitive(haystack: &[u8], needle_lower: &[u8]) -> bool {
    haystack
        .windows(needle_lower.len())
        .any(|window| window.eq_ignore_ascii_case(needle_lower))
}

fn query_status_code(request: HINTERNET) -> Option<u32> {
    let mut status_code = 0u32;
    let mut status_len = u32::try_from(size_of::<u32>()).ok()?;
    let mut header_index = 0u32;
    // SAFETY: `request` is a live received response handle; `WINHTTP_QUERY_FLAG_NUMBER`
    // writes a 4-byte `u32` into `status_code` when `status_len == 4`.
    unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut status_code).cast()),
            &raw mut status_len,
            &raw mut header_index,
        )
    }
    .ok()?;
    Some(status_code)
}

fn query_location_header(request: HINTERNET) -> Option<String> {
    let mut required_bytes = 0u32;
    let mut header_index = 0u32;
    // SAFETY: `request` is a live received response handle; passing `None` buffer probes
    // the required UTF-16 byte length into `required_bytes`.
    let probe = unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_LOCATION,
            PCWSTR::null(),
            None,
            &raw mut required_bytes,
            &raw mut header_index,
        )
    };
    if let Err(err) = probe
        && err.code() != ERROR_INSUFFICIENT_BUFFER.to_hresult()
    {
        return None;
    }
    if required_bytes == 0 || required_bytes > MAX_LOCATION_HEADER_BYTES {
        return None;
    }

    let wide_len = usize::try_from(required_bytes).ok()?.div_ceil(2);
    let mut wide = vec![0u16; wide_len];
    let mut buf_bytes = u32::try_from(wide.len().checked_mul(2)?).ok()?;
    let mut read_index = 0u32;
    // SAFETY: `request` is a live received response handle and `wide` has `buf_bytes`
    // writable bytes.
    unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_LOCATION,
            PCWSTR::null(),
            Some(wide.as_mut_ptr().cast()),
            &raw mut buf_bytes,
            &raw mut read_index,
        )
    }
    .ok()?;

    let written_units = usize::try_from(buf_bytes).ok()? / 2;
    let slice = wide.get(..written_units)?;
    let trimmed = slice
        .iter()
        .position(|&unit| unit == 0)
        .map_or(slice, |nul| &slice[..nul]);
    String::from_utf16(trimmed).ok()
}

fn read_response_bounded(
    ctx: &CallbackContext,
    max_bytes: usize,
    limit_mode: ReadLimitMode,
    cancel: &Receiver<()>,
    deadline: Instant,
) -> Result<Vec<u8>, LinkPreviewFetchError> {
    let mut out = Vec::new();
    let mut chunk = [0u8; READ_CHUNK_BYTES];
    let chunk_len = u32::try_from(chunk.len()).map_err(|_| LinkPreviewFetchError::Transient)?;

    loop {
        check_abort(ctx, cancel, deadline)?;
        let raw = ctx
            .request
            .raw_if_open()
            .ok_or_else(|| classify_winhttp_failure(ctx, cancel))?;
        let mut bytes_read = 0u32;
        // SAFETY: `raw` is a live received response handle, `chunk` provides
        // `chunk_len` writable bytes, and `bytes_read` is valid output storage.
        unsafe {
            WinHttpReadData(
                raw,
                chunk.as_mut_ptr().cast(),
                chunk_len,
                &raw mut bytes_read,
            )
        }
        .map_err(|_| classify_winhttp_failure(ctx, cancel))?;

        if ctx.is_blocked() {
            return Err(LinkPreviewFetchError::Blocked);
        }
        if cancel.is_closed() {
            return Err(LinkPreviewFetchError::Cancelled);
        }

        let read = usize::try_from(bytes_read).map_err(|_| LinkPreviewFetchError::Transient)?;
        if read == 0 {
            return Ok(out);
        }
        let prev_len = out.len();
        match limit_mode {
            ReadLimitMode::Truncate => {
                let remaining = max_bytes.saturating_sub(prev_len);
                let take = read.min(remaining);
                out.extend_from_slice(chunk.get(..take).ok_or(LinkPreviewFetchError::Transient)?);
                let scan_start = prev_len.saturating_sub(6);
                if out.len() >= max_bytes || html_head_complete(&out[scan_start..]) {
                    return Ok(out);
                }
            }
            ReadLimitMode::Reject => {
                if prev_len
                    .checked_add(read)
                    .is_none_or(|total| total > max_bytes)
                {
                    return Err(LinkPreviewFetchError::Transient);
                }
                out.extend_from_slice(chunk.get(..read).ok_or(LinkPreviewFetchError::Transient)?);
            }
        }
    }
}
