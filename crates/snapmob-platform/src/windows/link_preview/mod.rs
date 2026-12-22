mod decode;
mod http;
mod session;

#[cfg(test)]
mod tests;

use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use snapmob_core::{
    domain::{
        HttpUrl, LinkPreviewData, LinkPreviewScope, ParsedLinkMeta, RgbaImage,
        classify_link_preview_scope, extract_host_lowercase, parse_link_metadata,
        resolve_https_url,
    },
    ports::LinkPreviewFetcher,
};

use self::{
    decode::{decode_favicon_32, decode_og_image_bounded},
    session::OwnedHinternet,
};

pub(crate) use self::{
    http::{FetchSpec, ReadLimitMode, fetch_https_bytes},
    session::{CallbackContext, open_session},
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
    inflight: Mutex<Option<Arc<CallbackContext>>>,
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
            inflight: Mutex::new(None),
        }
    }

    fn fetch_favicon_from_url(
        &self,
        session: &OwnedHinternet,
        url: &HttpUrl,
        cancel: &AtomicBool,
        deadline: Instant,
    ) -> Option<RgbaImage> {
        let (bytes, _) = fetch_https_bytes(
            &self.inflight,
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
        decode_favicon_32(&bytes)
    }

    fn fetch_og_image_from_url(
        &self,
        session: &OwnedHinternet,
        url: &HttpUrl,
        cancel: &AtomicBool,
        deadline: Instant,
    ) -> Option<RgbaImage> {
        let (bytes, _) = fetch_https_bytes(
            &self.inflight,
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
        decode_og_image_bounded(&bytes)
    }
}

impl LinkPreviewFetcher for WinLinkPreviewFetcher {
    fn fetch(
        &self,
        url: &HttpUrl,
        scope: LinkPreviewScope,
        cancel: &AtomicBool,
    ) -> Option<LinkPreviewData> {
        if cancel.load(Ordering::Acquire) {
            return None;
        }

        // Self-enforce URL scope clamp so callers cannot bypass Blocked or HostFaviconOnly rules.
        let actual_scope = classify_link_preview_scope(url);
        let effective_scope = match (scope, actual_scope) {
            (LinkPreviewScope::Blocked, _) | (_, LinkPreviewScope::Blocked) => return None,
            (LinkPreviewScope::HostFaviconOnly, _) | (_, LinkPreviewScope::HostFaviconOnly) => {
                LinkPreviewScope::HostFaviconOnly
            }
            (LinkPreviewScope::FullPage, LinkPreviewScope::FullPage) => LinkPreviewScope::FullPage,
        };

        let host = extract_host_lowercase(url)?;
        let session = open_session(&self.user_agent)?;
        let deadline = Instant::now() + FETCH_DEADLINE;

        if effective_scope == LinkPreviewScope::HostFaviconOnly {
            let favicon_url = HttpUrl::parse(&format!("https://{host}/favicon.ico")).ok()?;
            let favicon = self.fetch_favicon_from_url(&session, &favicon_url, cancel, deadline)?;
            return Some(LinkPreviewData {
                host,
                title: None,
                description: None,
                og_image: None,
                favicon: Some(favicon),
            });
        }

        let (meta, final_url) = fetch_https_bytes(
            &self.inflight,
            &session,
            url,
            FetchSpec {
                max_bytes: MAX_HTML_BYTES,
                limit_mode: ReadLimitMode::Truncate,
                max_redirects: MAX_REDIRECTS,
                accept_header: HTML_ACCEPT_HEADER,
            },
            cancel,
            deadline,
        )
        .map_or_else(
            || (ParsedLinkMeta::default(), url.clone()),
            |(html_bytes, final_url)| {
                let html = String::from_utf8_lossy(&html_bytes);
                let parsed = parse_link_metadata(&html, final_url.as_str());
                (parsed, final_url)
            },
        );

        if cancel.load(Ordering::Acquire) {
            return None;
        }

        let og_image = meta
            .og_image_url
            .as_deref()
            .and_then(|raw| resolve_https_url(final_url.as_str(), raw))
            .and_then(|img_url| self.fetch_og_image_from_url(&session, &img_url, cancel, deadline));

        if cancel.load(Ordering::Acquire) {
            return None;
        }

        let fallback_host = extract_host_lowercase(&final_url).unwrap_or_else(|| host.clone());
        let favicon = meta
            .icon_url
            .as_deref()
            .and_then(|raw| resolve_https_url(final_url.as_str(), raw))
            .and_then(|icon_url| self.fetch_favicon_from_url(&session, &icon_url, cancel, deadline))
            .or_else(|| {
                if cancel.load(Ordering::Acquire) || Instant::now() >= deadline {
                    return None;
                }
                let fallback =
                    HttpUrl::parse(&format!("https://{fallback_host}/favicon.ico")).ok()?;
                self.fetch_favicon_from_url(&session, &fallback, cancel, deadline)
            });

        if cancel.load(Ordering::Acquire) {
            return None;
        }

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

    fn cancel_inflight(&self) {
        let active = self.inflight.lock().take();
        if let Some(ctx) = active {
            ctx.cancelled.store(true, Ordering::Release);
            ctx.request.close();
        }
    }
}
