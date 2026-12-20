// WinHTTP FFI and RAII handle ownership are isolated in this private module.
#![allow(unsafe_code)]

use std::{ffi::c_void, io::Cursor, net::ToSocketAddrs};

use image::{DynamicImage, ImageReader, Limits, imageops::FilterType};
use raymob_core::{
    domain::{
        HttpUrl, LinkPreviewData, LinkPreviewScope, ParsedLinkMeta, RgbaImage,
        classify_link_preview_scope, extract_host_lowercase, is_public_ip, parse_link_metadata,
        resolve_https_url,
    },
    ports::LinkPreviewFetcher,
};
use windows::{
    Win32::{
        Foundation::ERROR_INSUFFICIENT_BUFFER,
        Networking::WinHttp::{
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_DISABLE_AUTHENTICATION,
            WINHTTP_DISABLE_COOKIES, WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_SECURE,
            WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION,
            WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
            WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
            WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
        },
    },
    core::{HSTRING, PCWSTR},
};

const DEFAULT_USER_AGENT: &str = "RayMOB/0.1";
const HTML_ACCEPT_HEADER: &str = "text/html, application/xhtml+xml;q=0.9, */*;q=0.1";
const IMAGE_ACCEPT_HEADER: &str = "image/*, */*;q=0.1";

const MAX_REDIRECTS: usize = 3;
const MAX_HTML_BYTES: usize = 256 * 1024;
const MAX_OG_IMAGE_BYTES: usize = 5 * 1024 * 1024;
const MAX_FAVICON_BYTES: usize = 512 * 1024;
const MAX_LOCATION_HEADER_BYTES: u32 = 16 * 1024;
const READ_CHUNK_BYTES: usize = 16 * 1024;

const RESOLVE_TIMEOUT_MS: i32 = 2_000;
const CONNECT_TIMEOUT_MS: i32 = 3_000;
const SEND_TIMEOUT_MS: i32 = 3_000;
const RECEIVE_TIMEOUT_MS: i32 = 4_000;

const MAX_DECODE_DIM: u32 = 4096;
const MAX_DECODE_ALLOC_BYTES: u64 = 64 * 1024 * 1024;
const FAVICON_SIDE: u32 = 32;
const MAX_OG_WIDTH: u32 = 640;
const MAX_OG_HEIGHT: u32 = 360;

/// Raw `WinHTTP` handle pointer (`HINTERNET` in `winhttp.h`, represented as `*mut c_void` in `windows` 0.61).
#[allow(non_camel_case_types, clippy::upper_case_acronyms)]
type HINTERNET = *mut c_void;

/// RAII owner for a `WinHTTP` `HINTERNET` session, connection, or request handle.
struct OwnedHinternet(HINTERNET);

impl OwnedHinternet {
    /// # Safety
    /// If `raw` is non-null, the caller must transfer unique ownership of a live `WinHTTP` handle
    /// opened by `WinHttpOpen`, `WinHttpConnect`, or `WinHttpOpenRequest` that must be closed via
    /// `WinHttpCloseHandle`, and must not close it elsewhere.
    unsafe fn new(raw: HINTERNET) -> Option<Self> {
        (!raw.is_null()).then_some(Self(raw))
    }

    const fn raw(&self) -> HINTERNET {
        self.0
    }
}

impl Drop for OwnedHinternet {
    fn drop(&mut self) {
        // SAFETY: This guard uniquely owns the WinHTTP handle and closes it once.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HttpsParts {
    host: String,
    port: u16,
    path_and_query: String,
}

enum HopOutcome {
    Ok(Vec<u8>),
    Redirect(String),
}

/// Native Windows `WinHTTP` implementation of [`LinkPreviewFetcher`] with SSRF and privacy guards.
#[derive(Clone, Debug)]
pub struct WinLinkPreviewFetcher {
    user_agent: String,
}

impl Default for WinLinkPreviewFetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl WinLinkPreviewFetcher {
    #[must_use]
    pub fn new() -> Self {
        Self {
            user_agent: String::from(DEFAULT_USER_AGENT),
        }
    }

    fn fetch_favicon_from_url(&self, url: &HttpUrl) -> Option<RgbaImage> {
        let bytes =
            self.fetch_https_bytes(url, MAX_FAVICON_BYTES, MAX_REDIRECTS, IMAGE_ACCEPT_HEADER)?;
        decode_favicon_32(&bytes)
    }

    fn fetch_og_image_from_url(&self, url: &HttpUrl) -> Option<RgbaImage> {
        let bytes =
            self.fetch_https_bytes(url, MAX_OG_IMAGE_BYTES, MAX_REDIRECTS, IMAGE_ACCEPT_HEADER)?;
        decode_og_image_bounded(&bytes)
    }

    fn fetch_https_bytes(
        &self,
        url: &HttpUrl,
        max_bytes: usize,
        max_redirects: usize,
        accept_header: &str,
    ) -> Option<Vec<u8>> {
        let mut current_url = url.clone();

        for hop in 0..=max_redirects {
            if classify_link_preview_scope(&current_url) == LinkPreviewScope::Blocked {
                return None;
            }
            let parts = parse_https_parts(&current_url)?;
            if !verify_public_dns(&parts.host, parts.port) {
                return None;
            }

            match self.execute_https_hop(&parts, max_bytes, accept_header)? {
                HopOutcome::Ok(bytes) => return Some(bytes),
                HopOutcome::Redirect(location) => {
                    if hop == max_redirects {
                        return None;
                    }
                    current_url = resolve_https_url(current_url.as_str(), &location)?;
                }
            }
        }

        None
    }

    fn execute_https_hop(
        &self,
        parts: &HttpsParts,
        max_bytes: usize,
        accept_header: &str,
    ) -> Option<HopOutcome> {
        let agent = HSTRING::from(self.user_agent.as_str());
        // SAFETY: `agent` is a valid NUL-terminated UTF-16 string; automatic proxy uses null proxy
        // strings; synchronous mode (`dwflags = 0`). Ownership transfers immediately to `OwnedHinternet`.
        let session = unsafe {
            OwnedHinternet::new(WinHttpOpen(
                &agent,
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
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

        let server_name = HSTRING::from(parts.host.as_str());
        // SAFETY: `session.raw()` is a live WinHTTP session handle and `server_name` is valid UTF-16.
        let connection = unsafe {
            OwnedHinternet::new(WinHttpConnect(session.raw(), &server_name, parts.port, 0))
        }?;

        let verb = HSTRING::from("GET");
        let object_name = HSTRING::from(parts.path_and_query.as_str());
        // SAFETY: `connection.raw()` is a live WinHTTP connection handle; verb and object_name are
        // valid UTF-16; null version/referrer/accept-types request defaults over TLS (`WINHTTP_FLAG_SECURE`).
        let request = unsafe {
            OwnedHinternet::new(WinHttpOpenRequest(
                connection.raw(),
                &verb,
                &object_name,
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            ))
        }?;

        let disable_flags: u32 =
            WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_AUTHENTICATION;
        let disable_bytes = disable_flags.to_ne_bytes();
        // SAFETY: `request.raw()` is a live WinHTTP request handle and `disable_bytes` is a 4-byte
        // DWORD mask for `WINHTTP_OPTION_DISABLE_FEATURE`.
        unsafe {
            WinHttpSetOption(
                Some(request.raw().cast_const()),
                WINHTTP_OPTION_DISABLE_FEATURE,
                Some(&disable_bytes),
            )
        }
        .ok()?;

        let headers_utf16: Vec<u16> = format!("Accept: {accept_header}\r\n")
            .encode_utf16()
            .collect();
        // SAFETY: `request.raw()` is a live WinHTTP request handle and `headers_utf16` contains
        // valid UTF-16 code units whose exact length is passed to WinHTTP.
        unsafe { WinHttpSendRequest(request.raw(), Some(&headers_utf16), None, 0, 0, 0) }.ok()?;

        // SAFETY: `request.raw()` is a live WinHTTP request handle whose request was sent;
        // `lpReserved` must be null.
        unsafe { WinHttpReceiveResponse(request.raw(), std::ptr::null_mut()) }.ok()?;

        match query_status_code(&request)? {
            200 => read_response_bounded(&request, max_bytes).map(HopOutcome::Ok),
            301 | 302 | 303 | 307 | 308 => {
                query_location_header(&request).map(HopOutcome::Redirect)
            }
            _ => None,
        }
    }
}

impl LinkPreviewFetcher for WinLinkPreviewFetcher {
    fn fetch(&self, url: &HttpUrl, scope: LinkPreviewScope) -> Option<LinkPreviewData> {
        if scope == LinkPreviewScope::Blocked {
            return None;
        }

        let host = extract_host_lowercase(url)?;

        if scope == LinkPreviewScope::HostFaviconOnly {
            let favicon_url = HttpUrl::parse(&format!("https://{host}/favicon.ico")).ok()?;
            let favicon = self.fetch_favicon_from_url(&favicon_url)?;
            return Some(LinkPreviewData {
                host,
                title: None,
                description: None,
                og_image: None,
                favicon: Some(favicon),
            });
        }

        if classify_link_preview_scope(url) == LinkPreviewScope::Blocked {
            return None;
        }

        let meta = self
            .fetch_https_bytes(url, MAX_HTML_BYTES, MAX_REDIRECTS, HTML_ACCEPT_HEADER)
            .map_or_else(ParsedLinkMeta::default, |html_bytes| {
                let html = String::from_utf8_lossy(&html_bytes);
                parse_link_metadata(&html, url.as_str())
            });

        let og_image = meta
            .og_image_url
            .as_deref()
            .and_then(|raw| resolve_https_url(url.as_str(), raw))
            .and_then(|img_url| self.fetch_og_image_from_url(&img_url));

        let favicon = meta
            .icon_url
            .as_deref()
            .and_then(|raw| resolve_https_url(url.as_str(), raw))
            .and_then(|icon_url| self.fetch_favicon_from_url(&icon_url))
            .or_else(|| {
                let fallback = HttpUrl::parse(&format!("https://{host}/favicon.ico")).ok()?;
                self.fetch_favicon_from_url(&fallback)
            });

        if meta.title.is_none()
            && meta.description.is_none()
            && og_image.is_none()
            && favicon.is_none()
        {
            return None;
        }

        Some(LinkPreviewData {
            host,
            title: meta.title,
            description: meta.description,
            og_image,
            favicon,
        })
    }
}

fn query_status_code(request: &OwnedHinternet) -> Option<u32> {
    let mut status_code = 0u32;
    let mut status_len = u32::try_from(size_of::<u32>()).ok()?;
    let mut header_index = 0u32;
    // SAFETY: `request.raw()` is a live received response handle; `WINHTTP_QUERY_FLAG_NUMBER`
    // writes a 4-byte `u32` into `status_code` when `status_len == 4`.
    unsafe {
        WinHttpQueryHeaders(
            request.raw(),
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

fn query_location_header(request: &OwnedHinternet) -> Option<String> {
    let mut required_bytes = 0u32;
    let mut header_index = 0u32;
    // SAFETY: `request.raw()` is a live received response handle; passing `None` buffer probes
    // the required UTF-16 byte length into `required_bytes`.
    let probe = unsafe {
        WinHttpQueryHeaders(
            request.raw(),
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
    // SAFETY: `request.raw()` is a live received response handle and `wide` has `buf_bytes`
    // writable bytes.
    unsafe {
        WinHttpQueryHeaders(
            request.raw(),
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

fn read_response_bounded(request: &OwnedHinternet, max_bytes: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut chunk = [0u8; READ_CHUNK_BYTES];
    let chunk_len = u32::try_from(chunk.len()).ok()?;

    loop {
        let mut bytes_read = 0u32;
        // SAFETY: `request.raw()` is a live received response handle, `chunk` provides
        // `chunk_len` writable bytes, and `bytes_read` is valid output storage.
        unsafe {
            WinHttpReadData(
                request.raw(),
                chunk.as_mut_ptr().cast(),
                chunk_len,
                &raw mut bytes_read,
            )
        }
        .ok()?;

        let read = usize::try_from(bytes_read).ok()?;
        if read == 0 {
            return Some(out);
        }
        if out
            .len()
            .checked_add(read)
            .is_none_or(|total| total > max_bytes)
        {
            return None;
        }
        out.extend_from_slice(chunk.get(..read)?);
    }
}

fn parse_https_parts(url: &HttpUrl) -> Option<HttpsParts> {
    let raw = url.as_str();
    if raw.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return None;
    }
    let (scheme, rest) = raw.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") {
        return None;
    }

    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let remainder = &rest[authority_end..];
    if authority.is_empty() || authority.contains('@') {
        return None;
    }

    let (raw_host, port) = if let Some((host_part, port_part)) = authority.split_once(':') {
        if port_part.is_empty() || !port_part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let parsed_port = port_part.parse::<u16>().ok()?;
        if parsed_port == 0 {
            return None;
        }
        (host_part, parsed_port)
    } else {
        (authority, 443)
    };

    if raw_host.is_empty() || raw_host.contains(['[', ']', ':']) {
        return None;
    }

    let host = extract_host_lowercase(url)?;
    let without_fragment = remainder
        .split_once('#')
        .map_or(remainder, |(before, _)| before);
    let path_and_query = if without_fragment.is_empty() {
        String::from("/")
    } else if without_fragment.starts_with('?') {
        format!("/{without_fragment}")
    } else {
        without_fragment.to_owned()
    };

    Some(HttpsParts {
        host,
        port,
        path_and_query,
    })
}

fn verify_public_dns(host: &str, port: u16) -> bool {
    let Ok(addrs) = (host, port).to_socket_addrs() else {
        return false;
    };
    let mut resolved_any = false;
    for addr in addrs {
        resolved_any = true;
        if !is_public_ip(addr.ip()) {
            return false;
        }
    }
    resolved_any
}

fn decode_bounded_dynamic(bytes: &[u8]) -> Option<DynamicImage> {
    if bytes.is_empty() {
        return None;
    }
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_DIM);
    limits.max_image_height = Some(MAX_DECODE_DIM);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);
    reader.decode().ok()
}

fn decode_favicon_32(bytes: &[u8]) -> Option<RgbaImage> {
    let decoded = decode_bounded_dynamic(bytes)?;
    let rgba = decoded.to_rgba8();
    let resized = if rgba.dimensions() == (FAVICON_SIDE, FAVICON_SIDE) {
        rgba
    } else {
        image::imageops::resize(&rgba, FAVICON_SIDE, FAVICON_SIDE, FilterType::Triangle)
    };
    let (width, height) = resized.dimensions();
    RgbaImage::new(width, height, resized.into_raw()).ok()
}

fn decode_og_image_bounded(bytes: &[u8]) -> Option<RgbaImage> {
    let decoded = decode_bounded_dynamic(bytes)?;
    let resized = if decoded.width() > MAX_OG_WIDTH || decoded.height() > MAX_OG_HEIGHT {
        decoded.resize(MAX_OG_WIDTH, MAX_OG_HEIGHT, FilterType::Triangle)
    } else {
        decoded
    };
    let rgba = resized.to_rgba8();
    let (width, height) = rgba.dimensions();
    RgbaImage::new(width, height, rgba.into_raw()).ok()
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{ImageFormat, Rgba};
    use raymob_core::{
        domain::{HttpUrl, LinkPreviewScope},
        ports::LinkPreviewFetcher,
    };

    use super::{
        HttpsParts, WinLinkPreviewFetcher, decode_favicon_32, decode_og_image_bounded,
        parse_https_parts,
    };

    fn url(raw: &str) -> HttpUrl {
        HttpUrl::parse(raw).expect("valid test HttpUrl")
    }

    fn encode_image(width: u32, height: u32, format: ImageFormat) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(width, height, Rgba([40, 120, 200, 255]));
        let mut cursor = Cursor::new(Vec::new());
        img.write_to(&mut cursor, format)
            .expect("test image encodes cleanly");
        cursor.into_inner()
    }

    #[test]
    fn parse_https_parts_extracts_default_port_custom_port_and_strips_fragment() {
        assert_eq!(
            parse_https_parts(&url("https://Example.COM")),
            Some(HttpsParts {
                host: String::from("example.com"),
                port: 443,
                path_and_query: String::from("/"),
            })
        );
        assert_eq!(
            parse_https_parts(&url(
                "https://docs.example.com:8443/guide/page?lang=en&v=2#top"
            )),
            Some(HttpsParts {
                host: String::from("docs.example.com"),
                port: 8443,
                path_and_query: String::from("/guide/page?lang=en&v=2"),
            })
        );
        assert_eq!(
            parse_https_parts(&url("https://example.com?q=rust#section")),
            Some(HttpsParts {
                host: String::from("example.com"),
                port: 443,
                path_and_query: String::from("/?q=rust"),
            })
        );
    }

    #[test]
    fn parse_https_parts_rejects_http_userinfo_and_invalid_ports() {
        assert_eq!(parse_https_parts(&url("http://example.com/page")), None);
        assert_eq!(
            parse_https_parts(&url("https://user@example.com/page")),
            None
        );
        assert_eq!(
            parse_https_parts(&url("https://user:pass@example.com:443/page")),
            None
        );
        assert_eq!(parse_https_parts(&url("https://example.com:0/page")), None);
    }

    #[test]
    fn decode_favicon_32_handles_png_ico_and_rejects_invalid_bytes() {
        let png_bytes = encode_image(48, 24, ImageFormat::Png);
        let decoded_png = decode_favicon_32(&png_bytes).expect("PNG favicon decodes");
        assert_eq!(decoded_png.width(), 32);
        assert_eq!(decoded_png.height(), 32);

        let ico_bytes = encode_image(16, 16, ImageFormat::Ico);
        let decoded_ico = decode_favicon_32(&ico_bytes).expect("ICO favicon decodes");
        assert_eq!(decoded_ico.width(), 32);
        assert_eq!(decoded_ico.height(), 32);

        assert!(decode_favicon_32(b"").is_none());
        assert!(decode_favicon_32(b"not an image").is_none());
    }

    #[test]
    fn decode_og_image_bounded_downscales_preserving_aspect_and_preserves_small_images() {
        let wide_png = encode_image(1200, 600, ImageFormat::Png);
        let resized_wide = decode_og_image_bounded(&wide_png).expect("wide OG image decodes");
        assert_eq!(resized_wide.width(), 640);
        assert_eq!(resized_wide.height(), 320);

        let tall_png = encode_image(500, 1000, ImageFormat::Png);
        let resized_tall = decode_og_image_bounded(&tall_png).expect("tall OG image decodes");
        assert_eq!(resized_tall.width(), 180);
        assert_eq!(resized_tall.height(), 360);

        let small_png = encode_image(120, 80, ImageFormat::Png);
        let preserved = decode_og_image_bounded(&small_png).expect("small OG image decodes");
        assert_eq!(preserved.width(), 120);
        assert_eq!(preserved.height(), 80);

        assert!(decode_og_image_bounded(b"").is_none());
        assert!(decode_og_image_bounded(b"corrupt payload").is_none());
    }

    #[test]
    fn fetch_blocked_scope_returns_none_immediately_without_network_io() {
        let fetcher = WinLinkPreviewFetcher::new();
        assert!(
            fetcher
                .fetch(
                    &url("https://nonexistent.invalid/blocked"),
                    LinkPreviewScope::Blocked,
                )
                .is_none()
        );
        assert!(
            fetcher
                .fetch(&url("http://127.0.0.1/admin"), LinkPreviewScope::Blocked)
                .is_none()
        );
    }
}
