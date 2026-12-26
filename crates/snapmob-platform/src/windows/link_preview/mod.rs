mod decode;

#[cfg(test)]
mod tests;

use std::time::Duration;

use async_channel::Receiver;
use snapmob_core::{
    domain::{
        HttpUrl, HttpsUrlParts, LinkPreviewData, LinkPreviewScope, RgbaImage,
        classify_link_preview_scope, extract_host_lowercase, parse_https_url_parts,
        parse_link_metadata, resolve_https_url,
    },
    ports::{LinkPreviewFetchError, LinkPreviewFetcher},
};

use self::decode::{decode_favicon_32, decode_og_image_bounded};
use super::http_client::{self, HttpClientError, ReadLimitMode};

const HTML_ACCEPT_HEADER: &str = "text/html, application/xhtml+xml;q=0.9, */*;q=0.1";
const IMAGE_ACCEPT_HEADER: &str = "image/*, */*;q=0.1";

const MAX_REDIRECTS: usize = 3;
const MAX_HTML_BYTES: usize = 256 * 1024;
const MAX_OG_IMAGE_BYTES: usize = 5 * 1024 * 1024;
const MAX_FAVICON_BYTES: usize = 512 * 1024;
const FETCH_DEADLINE: Duration = Duration::from_secs(8);

#[derive(Clone, Copy, Debug)]
pub(super) struct FetchSpec<'a> {
    pub(super) max_bytes: usize,
    pub(super) limit_mode: ReadLimitMode,
    pub(super) max_redirects: usize,
    pub(super) accept_header: &'a str,
    pub(super) reject_sensitive_redirects: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum HopOutcome {
    Ok(Vec<u8>),
    Redirect(String),
}

pub(super) trait HopExecutor {
    fn execute_hop<'a>(
        &'a self,
        parts: &'a HttpsUrlParts,
        spec: FetchSpec<'a>,
    ) -> impl Future<Output = Result<HopOutcome, LinkPreviewFetchError>> + 'a;
}

struct LiveHopExecutor;

impl HopExecutor for LiveHopExecutor {
    fn execute_hop<'a>(
        &'a self,
        parts: &'a HttpsUrlParts,
        spec: FetchSpec<'a>,
    ) -> impl Future<Output = Result<HopOutcome, LinkPreviewFetchError>> + 'a {
        execute_live_https_hop(parts, spec)
    }
}

const fn map_http_error(err: HttpClientError) -> LinkPreviewFetchError {
    match err {
        HttpClientError::Blocked => LinkPreviewFetchError::Blocked,
        HttpClientError::Transport | HttpClientError::BodyTooLarge => {
            LinkPreviewFetchError::Transient
        }
    }
}

async fn execute_live_https_hop(
    parts: &HttpsUrlParts,
    spec: FetchSpec<'_>,
) -> Result<HopOutcome, LinkPreviewFetchError> {
    let response = http_client::send_pinned_https_get(
        &parts.host,
        parts.port,
        &parts.path_and_query,
        spec.accept_header,
    )
    .await
    .map_err(map_http_error)?;

    match response.status().as_u16() {
        200 => http_client::read_response_bytes(response, spec.max_bytes, spec.limit_mode)
            .await
            .map(HopOutcome::Ok)
            .map_err(map_http_error),
        301 | 302 | 303 | 307 | 308 => http_client::extract_location_header(response.headers())
            .map(HopOutcome::Redirect)
            .ok_or(LinkPreviewFetchError::Transient),
        _ => Err(LinkPreviewFetchError::Transient),
    }
}

pub(super) async fn fetch_https_bytes<E: HopExecutor>(
    executor: &E,
    url: &HttpUrl,
    spec: FetchSpec<'_>,
    cancel: &Receiver<()>,
    deadline: tokio::time::Instant,
) -> Result<(Vec<u8>, HttpUrl), LinkPreviewFetchError> {
    let mut current_url = url.clone();

    for hop in 0..=spec.max_redirects {
        if cancel.is_closed() {
            return Err(LinkPreviewFetchError::Cancelled);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(LinkPreviewFetchError::Transient);
        }
        match classify_link_preview_scope(&current_url) {
            LinkPreviewScope::Blocked => return Err(LinkPreviewFetchError::Blocked),
            LinkPreviewScope::HostFaviconOnly if hop > 0 && spec.reject_sensitive_redirects => {
                return Err(LinkPreviewFetchError::Blocked);
            }
            LinkPreviewScope::HostFaviconOnly | LinkPreviewScope::FullPage => {}
        }
        let parts = parse_https_url_parts(&current_url).ok_or(LinkPreviewFetchError::Blocked)?;

        match http_client::run_cancellable(
            cancel,
            deadline,
            LinkPreviewFetchError::Cancelled,
            LinkPreviewFetchError::Transient,
            executor.execute_hop(&parts, spec),
        )
        .await?
        {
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

async fn fetch_favicon_from_url<E: HopExecutor>(
    executor: &E,
    url: &HttpUrl,
    cancel: &Receiver<()>,
    deadline: tokio::time::Instant,
) -> Result<RgbaImage, LinkPreviewFetchError> {
    let (bytes, _) = fetch_https_bytes(
        executor,
        url,
        FetchSpec {
            max_bytes: MAX_FAVICON_BYTES,
            limit_mode: ReadLimitMode::Reject,
            max_redirects: MAX_REDIRECTS,
            accept_header: IMAGE_ACCEPT_HEADER,
            reject_sensitive_redirects: false,
        },
        cancel,
        deadline,
    )
    .await?;
    decode_favicon_32(&bytes).ok_or(LinkPreviewFetchError::NoMetadata)
}

async fn fetch_og_image_from_url<E: HopExecutor>(
    executor: &E,
    url: &HttpUrl,
    cancel: &Receiver<()>,
    deadline: tokio::time::Instant,
) -> Result<RgbaImage, LinkPreviewFetchError> {
    let (bytes, _) = fetch_https_bytes(
        executor,
        url,
        FetchSpec {
            max_bytes: MAX_OG_IMAGE_BYTES,
            limit_mode: ReadLimitMode::Reject,
            max_redirects: MAX_REDIRECTS,
            accept_header: IMAGE_ACCEPT_HEADER,
            reject_sensitive_redirects: false,
        },
        cancel,
        deadline,
    )
    .await?;
    decode_og_image_bounded(&bytes).ok_or(LinkPreviewFetchError::NoMetadata)
}

async fn fetch_optional_image(
    fetch: impl Future<Output = Result<RgbaImage, LinkPreviewFetchError>>,
) -> Result<Option<RgbaImage>, LinkPreviewFetchError> {
    match fetch.await {
        Ok(img) => Ok(Some(img)),
        Err(LinkPreviewFetchError::Cancelled) => Err(LinkPreviewFetchError::Cancelled),
        Err(
            LinkPreviewFetchError::Blocked
            | LinkPreviewFetchError::Transient
            | LinkPreviewFetchError::NoMetadata,
        ) => Ok(None),
    }
}

async fn fetch_transient_html_fallback<E: HopExecutor>(
    executor: &E,
    host: String,
    cancel: &Receiver<()>,
    deadline: tokio::time::Instant,
) -> Result<LinkPreviewData, LinkPreviewFetchError> {
    if cancel.is_closed() {
        return Err(LinkPreviewFetchError::Cancelled);
    }
    if tokio::time::Instant::now() >= deadline {
        return Err(LinkPreviewFetchError::Transient);
    }
    let Ok(fallback_url) = HttpUrl::parse(&format!("https://{host}/favicon.ico")) else {
        return Err(LinkPreviewFetchError::Transient);
    };
    match fetch_favicon_from_url(executor, &fallback_url, cancel, deadline).await {
        Ok(favicon) => Ok(LinkPreviewData {
            host,
            title: None,
            description: None,
            og_image: None,
            favicon: Some(favicon),
        }),
        Err(err @ (LinkPreviewFetchError::Cancelled | LinkPreviewFetchError::Blocked)) => Err(err),
        Err(LinkPreviewFetchError::Transient | LinkPreviewFetchError::NoMetadata) => {
            Err(LinkPreviewFetchError::Transient)
        }
    }
}

async fn fetch_full_page<E: HopExecutor>(
    executor: &E,
    url: &HttpUrl,
    host: String,
    cancel: &Receiver<()>,
    deadline: tokio::time::Instant,
) -> Result<LinkPreviewData, LinkPreviewFetchError> {
    let (html_bytes, final_url) = match fetch_https_bytes(
        executor,
        url,
        FetchSpec {
            max_bytes: MAX_HTML_BYTES,
            limit_mode: ReadLimitMode::Truncate,
            max_redirects: MAX_REDIRECTS,
            accept_header: HTML_ACCEPT_HEADER,
            reject_sensitive_redirects: true,
        },
        cancel,
        deadline,
    )
    .await
    {
        Ok(result) => result,
        Err(err @ (LinkPreviewFetchError::Cancelled | LinkPreviewFetchError::Blocked)) => {
            return Err(err);
        }
        Err(LinkPreviewFetchError::Transient | LinkPreviewFetchError::NoMetadata) => {
            return fetch_transient_html_fallback(executor, host, cancel, deadline).await;
        }
    };

    let html = String::from_utf8_lossy(&html_bytes);
    let meta = parse_link_metadata(&html, final_url.as_str());

    if cancel.is_closed() {
        return Err(LinkPreviewFetchError::Cancelled);
    }

    let og_image = match meta
        .og_image_url
        .as_deref()
        .and_then(|raw| HttpUrl::parse(raw).ok())
    {
        Some(img_url) => {
            fetch_optional_image(fetch_og_image_from_url(
                executor, &img_url, cancel, deadline,
            ))
            .await?
        }
        None => None,
    };

    if cancel.is_closed() {
        return Err(LinkPreviewFetchError::Cancelled);
    }

    let favicon_from_meta = match meta
        .icon_url
        .as_deref()
        .and_then(|raw| HttpUrl::parse(raw).ok())
    {
        Some(icon_url) => {
            fetch_optional_image(fetch_favicon_from_url(
                executor, &icon_url, cancel, deadline,
            ))
            .await?
        }
        None => None,
    };

    let fallback_host = extract_host_lowercase(&final_url).unwrap_or_else(|| host.clone());
    let favicon = match favicon_from_meta {
        Some(icon) => Some(icon),
        None if cancel.is_closed() => return Err(LinkPreviewFetchError::Cancelled),
        None if tokio::time::Instant::now() >= deadline => None,
        None => match HttpUrl::parse(&format!("https://{fallback_host}/favicon.ico")).ok() {
            Some(fallback) => {
                fetch_optional_image(fetch_favicon_from_url(
                    executor, &fallback, cancel, deadline,
                ))
                .await?
            }
            None => None,
        },
    };

    if cancel.is_closed() {
        return Err(LinkPreviewFetchError::Cancelled);
    }
    if meta.title.is_none() && meta.description.is_none() && og_image.is_none() && favicon.is_none()
    {
        return Err(LinkPreviewFetchError::NoMetadata);
    }

    Ok(LinkPreviewData {
        host,
        title: meta.title,
        description: meta.description,
        og_image,
        favicon,
    })
}

pub(super) async fn fetch_preview_with<E: HopExecutor>(
    executor: &E,
    url: &HttpUrl,
    scope: LinkPreviewScope,
    cancel: &Receiver<()>,
    deadline: tokio::time::Instant,
) -> Result<LinkPreviewData, LinkPreviewFetchError> {
    if cancel.is_closed() {
        return Err(LinkPreviewFetchError::Cancelled);
    }

    // Self-enforce URL scope clamp so callers cannot bypass Blocked or HostFaviconOnly rules.
    let actual_scope = classify_link_preview_scope(url);
    let effective_scope = match (scope, actual_scope) {
        (LinkPreviewScope::Blocked, _) | (_, LinkPreviewScope::Blocked) => {
            return Err(LinkPreviewFetchError::Blocked);
        }
        (LinkPreviewScope::HostFaviconOnly, _) | (_, LinkPreviewScope::HostFaviconOnly) => {
            LinkPreviewScope::HostFaviconOnly
        }
        (LinkPreviewScope::FullPage, LinkPreviewScope::FullPage) => LinkPreviewScope::FullPage,
    };

    let host = extract_host_lowercase(url).ok_or(LinkPreviewFetchError::Blocked)?;
    if effective_scope == LinkPreviewScope::HostFaviconOnly {
        let favicon_url = HttpUrl::parse(&format!("https://{host}/favicon.ico"))
            .map_err(|_| LinkPreviewFetchError::Blocked)?;
        let favicon = fetch_favicon_from_url(executor, &favicon_url, cancel, deadline).await?;
        return Ok(LinkPreviewData {
            host,
            title: None,
            description: None,
            og_image: None,
            favicon: Some(favicon),
        });
    }

    fetch_full_page(executor, url, host, cancel, deadline).await
}

/// Safe `rustls` HTTPS implementation of [`LinkPreviewFetcher`] with per-hop DNS IP pinning,
/// SSRF blocking, and sensitive-URL/redirect guards.
#[derive(Clone, Copy, Debug, Default)]
pub struct WinLinkPreviewFetcher;

impl WinLinkPreviewFetcher {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl LinkPreviewFetcher for WinLinkPreviewFetcher {
    fn fetch(
        &self,
        url: &HttpUrl,
        scope: LinkPreviewScope,
        cancel: &Receiver<()>,
    ) -> Result<LinkPreviewData, LinkPreviewFetchError> {
        if cancel.is_closed() {
            return Err(LinkPreviewFetchError::Cancelled);
        }
        if matches!(
            (scope, classify_link_preview_scope(url)),
            (LinkPreviewScope::Blocked, _) | (_, LinkPreviewScope::Blocked)
        ) {
            return Err(LinkPreviewFetchError::Blocked);
        }

        http_client::block_on_cancellable(
            cancel,
            LinkPreviewFetchError::Cancelled,
            LinkPreviewFetchError::Transient,
            async {
                let deadline = tokio::time::Instant::now() + FETCH_DEADLINE;
                fetch_preview_with(&LiveHopExecutor, url, scope, cancel, deadline).await
            },
        )
    }
}
