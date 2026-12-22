use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use snapmob_core::{domain::HttpUrl, ports::UpdateReleaseFetcher};

use crate::windows::link_preview::{
    CallbackContext, FetchSpec, ReadLimitMode, fetch_https_bytes, open_session,
};

const LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/dexter826/snapmob/releases/latest";
const MAX_RELEASE_BYTES: usize = 256 * 1024;
const FETCH_DEADLINE: Duration = Duration::from_secs(8);
const ACCEPT_HEADER: &str = "application/vnd.github+json";

fn user_agent() -> String {
    format!("SnapMOB/{}", env!("CARGO_PKG_VERSION"))
}

fn latest_release_url() -> Option<HttpUrl> {
    HttpUrl::parse(LATEST_RELEASE_URL).ok()
}

/// Native Windows `WinHTTP` implementation of [`UpdateReleaseFetcher`]:
/// one bounded HTTPS GET of the hardcoded GitHub latest-release endpoint,
/// reusing the link-preview transport (SSRF guard, timeouts, cancellation).
pub struct WinUpdateReleaseFetcher {
    user_agent: String,
    inflight: Mutex<Option<Arc<CallbackContext>>>,
}

impl fmt::Debug for WinUpdateReleaseFetcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WinUpdateReleaseFetcher")
            .field("user_agent", &self.user_agent)
            .finish_non_exhaustive()
    }
}

impl Default for WinUpdateReleaseFetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl WinUpdateReleaseFetcher {
    #[must_use]
    pub fn new() -> Self {
        Self {
            user_agent: user_agent(),
            inflight: Mutex::new(None),
        }
    }
}

impl UpdateReleaseFetcher for WinUpdateReleaseFetcher {
    fn fetch_latest_release_json(&self, cancel: &AtomicBool) -> Option<String> {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        let url = latest_release_url()?;
        let session = open_session(&self.user_agent)?;
        let deadline = Instant::now() + FETCH_DEADLINE;
        let (bytes, _) = fetch_https_bytes(
            &self.inflight,
            &session,
            &url,
            FetchSpec {
                max_bytes: MAX_RELEASE_BYTES,
                limit_mode: ReadLimitMode::Reject,
                max_redirects: 0,
                accept_header: ACCEPT_HEADER,
            },
            cancel,
            deadline,
        )?;
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        String::from_utf8(bytes).ok()
    }

    fn cancel_inflight(&self) {
        let active = self.inflight.lock().take();
        if let Some(ctx) = active {
            ctx.cancelled.store(true, Ordering::Release);
            ctx.request.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use snapmob_core::domain::extract_host_lowercase;

    use super::{latest_release_url, user_agent};

    #[test]
    fn user_agent_includes_package_version() {
        assert_eq!(
            user_agent(),
            format!("SnapMOB/{}", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn latest_release_url_points_at_github_api() {
        let url = latest_release_url().expect("hardcoded release URL must parse");
        assert_eq!(
            extract_host_lowercase(&url).as_deref(),
            Some("api.github.com")
        );
    }
}
