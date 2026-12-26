mod decode;
mod http;
mod session;

#[cfg(test)]
mod tests;

use std::{
    fmt,
    time::{Duration, Instant},
};

use async_channel::Receiver;
use snapmob_core::{
    domain::{
        HttpUrl, LinkPreviewData, LinkPreviewScope, ParsedLinkMeta, RgbaImage,
        classify_link_preview_scope, extract_host_lowercase, parse_link_metadata,
        resolve_https_url,
    },
    ports::{LinkPreviewFetchError, LinkPreviewFetcher},
};

use self::{
    decode::{decode_favicon_32, decode_og_image_bounded},
    http::{FetchSpec, ReadLimitMode, fetch_https_bytes},
    session::{OwnedHinternet, open_session},
};

const DEFAULT_USER_AGENT: &str = "SnapMOB/0.1";
const HTML_ACCEPT_HEADER: &str = "text/html, application/xhtml+xml;q=0.9, */*;q=0.1";
const IMAGE_ACCEPT_HEADER: &str = "image/*, */*;q=0.1";

const MAX_REDIRECTS: usize = 3;
const MAX_HTML_BYTES: usize = 256 * 1024;
const MAX_OG_IMAGE_BYTES: usize = 5 * 1024 * 1024;
const MAX_FAVICON_BYTES: usize = 512 * 1024;
const FETCH_DEADLINE: Duration = Duration::from_secs(8);

/// Native Windows `WinHTTP` implementation of [`LinkPreviewFetcher`] with SSRF and privacy guards.
pub struct WinLinkPreviewFetcher {
    user_agent: String,
}

impl fmt::Debug for WinLinkPreviewFetcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WinLinkPreviewFetcher")
            .field("user_agent", &self.user_agent)
            .finish_non_exhaustive()
    }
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

    fn fetch_favicon_from_url(
        session: &OwnedHinternet,
        url: &HttpUrl,
        cancel: &Receiver<()>,
        deadline: Instant,
    ) -> Result<RgbaImage, LinkPreviewFetchError> {
        let (bytes, _) = fetch_https_bytes(
            session,
            url,
            FetchSpec {
                max_bytes: MAX_FAVICON_BYTES,
                limit_mode: ReadLimitMode::Reject,
                max_redirects: MAX_REDIRECTS,
                accept_header: IMAGE_ACCEPT_HEADER,
            },
            cancel,
            deadline,
        )?;
        decode_favicon_32(&bytes).ok_or(LinkPreviewFetchError::NoMetadata)
    }

    fn fetch_og_image_from_url(
        session: &OwnedHinternet,
        url: &HttpUrl,
        cancel: &Receiver<()>,
        deadline: Instant,
    ) -> Result<RgbaImage, LinkPreviewFetchError> {
        let (bytes, _) = fetch_https_bytes(
            session,
            url,
            FetchSpec {
                max_bytes: MAX_OG_IMAGE_BYTES,
                limit_mode: ReadLimitMode::Reject,
                max_redirects: MAX_REDIRECTS,
                accept_header: IMAGE_ACCEPT_HEADER,
            },
            cancel,
            deadline,
        )?;
        decode_og_image_bounded(&bytes).ok_or(LinkPreviewFetchError::NoMetadata)
    }

    fn fetch_optional_image(
        fetch: impl FnOnce() -> Result<RgbaImage, LinkPreviewFetchError>,
    ) -> Result<Option<RgbaImage>, LinkPreviewFetchError> {
        match fetch() {
            Ok(img) => Ok(Some(img)),
            Err(LinkPreviewFetchError::Cancelled) => Err(LinkPreviewFetchError::Cancelled),
            Err(_) => Ok(None),
        }
    }

    fn fetch_full_page(
        session: &OwnedHinternet,
        url: &HttpUrl,
        host: String,
        cancel: &Receiver<()>,
        deadline: Instant,
    ) -> Result<LinkPreviewData, LinkPreviewFetchError> {
        let mut html_failed_transient = false;
        let (meta, final_url) = match fetch_https_bytes(
            session,
            url,
            FetchSpec {
                max_bytes: MAX_HTML_BYTES,
                limit_mode: ReadLimitMode::Truncate,
                max_redirects: MAX_REDIRECTS,
                accept_header: HTML_ACCEPT_HEADER,
            },
            cancel,
            deadline,
        ) {
            Ok((html_bytes, final_url)) => {
                let html = String::from_utf8_lossy(&html_bytes);
                (parse_link_metadata(&html, final_url.as_str()), final_url)
            }
            Err(err @ (LinkPreviewFetchError::Cancelled | LinkPreviewFetchError::Blocked)) => {
                return Err(err);
            }
            Err(LinkPreviewFetchError::Transient | LinkPreviewFetchError::NoMetadata) => {
                html_failed_transient = true;
                (ParsedLinkMeta::default(), url.clone())
            }
        };

        if cancel.is_closed() {
            return Err(LinkPreviewFetchError::Cancelled);
        }

        let og_image = match meta
            .og_image_url
            .as_deref()
            .and_then(|raw| resolve_https_url(final_url.as_str(), raw))
        {
            Some(img_url) => Self::fetch_optional_image(|| {
                Self::fetch_og_image_from_url(session, &img_url, cancel, deadline)
            })?,
            None => None,
        };

        if cancel.is_closed() {
            return Err(LinkPreviewFetchError::Cancelled);
        }

        let favicon_from_meta = match meta
            .icon_url
            .as_deref()
            .and_then(|raw| resolve_https_url(final_url.as_str(), raw))
        {
            Some(icon_url) => Self::fetch_optional_image(|| {
                Self::fetch_favicon_from_url(session, &icon_url, cancel, deadline)
            })?,
            None => None,
        };

        let fallback_host = extract_host_lowercase(&final_url).unwrap_or_else(|| host.clone());
        let favicon = match favicon_from_meta {
            Some(icon) => Some(icon),
            None if cancel.is_closed() => return Err(LinkPreviewFetchError::Cancelled),
            None if Instant::now() >= deadline => None,
            None => match HttpUrl::parse(&format!("https://{fallback_host}/favicon.ico")).ok() {
                Some(fallback) => Self::fetch_optional_image(|| {
                    Self::fetch_favicon_from_url(session, &fallback, cancel, deadline)
                })?,
                None => None,
            },
        };

        if cancel.is_closed() {
            return Err(LinkPreviewFetchError::Cancelled);
        }
        if meta.title.is_none()
            && meta.description.is_none()
            && og_image.is_none()
            && favicon.is_none()
        {
            return Err(if html_failed_transient {
                LinkPreviewFetchError::Transient
            } else {
                LinkPreviewFetchError::NoMetadata
            });
        }

        Ok(LinkPreviewData {
            host,
            title: meta.title,
            description: meta.description,
            og_image,
            favicon,
        })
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
        let session = open_session(&self.user_agent).ok_or(LinkPreviewFetchError::Transient)?;
        let deadline = Instant::now() + FETCH_DEADLINE;

        if effective_scope == LinkPreviewScope::HostFaviconOnly {
            let favicon_url = HttpUrl::parse(&format!("https://{host}/favicon.ico"))
                .map_err(|_| LinkPreviewFetchError::Blocked)?;
            let favicon = Self::fetch_favicon_from_url(&session, &favicon_url, cancel, deadline)?;
            return Ok(LinkPreviewData {
                host,
                title: None,
                description: None,
                og_image: None,
                favicon: Some(favicon),
            });
        }

        Self::fetch_full_page(&session, url, host, cancel, deadline)
    }
}
