use std::time::Duration;

use async_channel::Receiver;
use reqwest::{Client, StatusCode, header::ACCEPT, redirect::Policy};
use snapmob_core::{
    domain::is_public_ip,
    ports::{UpdateFetchError, UpdateReleaseFetcher},
};

const RELEASE_HOST: &str = "api.github.com";
const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/dexter826/snapmob/releases/latest";
const MAX_RELEASE_BYTES: usize = 256 * 1024;
const FETCH_DEADLINE: Duration = Duration::from_secs(8);

pub struct HttpUpdateReleaseFetcher;

impl UpdateReleaseFetcher for HttpUpdateReleaseFetcher {
    fn fetch_latest_release_json(&self, cancel: &Receiver<()>) -> Result<String, UpdateFetchError> {
        if cancel.is_closed() {
            return Err(UpdateFetchError::Cancelled);
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| UpdateFetchError::Transport)?;
        let result = runtime.block_on(bounded_request(cancel, FETCH_DEADLINE, fetch_release()));
        // OS DNS and certificate loading may finish in the blocking pool
        // after cancellation. Neither task can open an HTTP connection.
        runtime.shutdown_background();
        result
    }
}

async fn bounded_request(
    cancel: &Receiver<()>,
    timeout: Duration,
    request: impl Future<Output = Result<String, UpdateFetchError>>,
) -> Result<String, UpdateFetchError> {
    let deadline = tokio::time::Instant::now() + timeout;
    futures_lite::future::or(
        async {
            let _ = cancel.recv().await;
            Err(UpdateFetchError::Cancelled)
        },
        async {
            let result = tokio::time::timeout_at(deadline, request)
                .await
                .map_err(|_| UpdateFetchError::TimedOut)?;
            if tokio::time::Instant::now() >= deadline {
                return Err(UpdateFetchError::TimedOut);
            }
            result
        },
    )
    .await
}

async fn fetch_release() -> Result<String, UpdateFetchError> {
    // Pin the public addresses we actually connect to while keeping the GitHub
    // hostname for TLS verification. Never retry the lookup through a proxy.
    let addresses: Vec<_> = tokio::net::lookup_host((RELEASE_HOST, 443))
        .await
        .map_err(|_| UpdateFetchError::Transport)?
        .filter(|addr| is_public_ip(addr.ip()))
        .collect();
    if addresses.is_empty() {
        return Err(UpdateFetchError::Transport);
    }

    // Loading native certificates can block. Keep it off the runtime thread
    // so timeout and cancellation remain active during client construction.
    let client = tokio::task::spawn_blocking(move || {
        Client::builder()
            .resolve_to_addrs(RELEASE_HOST, &addresses)
            .no_proxy()
            .https_only(true)
            .redirect_policy(Policy::none())
            .user_agent(concat!("SnapMOB/", env!("CARGO_PKG_VERSION")))
            .build()
    })
    .await
    .map_err(|_| UpdateFetchError::Transport)?
    .map_err(|_| UpdateFetchError::Transport)?;
    let mut response = client
        .get(LATEST_RELEASE_URL)
        .header(ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(|_| UpdateFetchError::Transport)?;
    let status = response.status();
    if status == StatusCode::TOO_MANY_REQUESTS
        || (status == StatusCode::FORBIDDEN
            && (response
                .headers()
                .get("x-ratelimit-remaining")
                .is_some_and(|value| value == "0")
                || response.headers().contains_key("retry-after")))
    {
        return Err(UpdateFetchError::RateLimited);
    }
    if status != StatusCode::OK {
        return Err(UpdateFetchError::HttpStatus(status.as_u16()));
    }

    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| UpdateFetchError::Transport)?
    {
        if chunk.len() > MAX_RELEASE_BYTES - body.len() {
            return Err(UpdateFetchError::InvalidResponse);
        }
        body.extend_from_slice(&chunk);
    }
    String::from_utf8(body).map_err(|_| UpdateFetchError::InvalidResponse)
}

#[cfg(test)]
mod tests {
    use std::{future::pending, time::Duration};

    use super::{
        HttpUpdateReleaseFetcher, UpdateFetchError, UpdateReleaseFetcher, bounded_request,
    };

    #[test]
    fn cancelled_release_check_returns_without_network() {
        let (sender, cancel) = async_channel::bounded(1);
        sender.close();
        assert_eq!(
            HttpUpdateReleaseFetcher.fetch_latest_release_json(&cancel),
            Err(UpdateFetchError::Cancelled)
        );
    }

    #[test]
    fn pending_release_request_exits_on_timeout_or_cancellation() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (sender, cancel) = async_channel::bounded(1);
            assert_eq!(
                bounded_request(&cancel, Duration::from_millis(1), pending()).await,
                Err(UpdateFetchError::TimedOut)
            );

            let request = async {
                sender.close();
                pending().await
            };
            assert_eq!(
                bounded_request(&cancel, Duration::from_secs(1), request).await,
                Err(UpdateFetchError::Cancelled)
            );
        });
    }

    #[test]
    #[ignore = "requires access to the public GitHub Releases API"]
    fn public_release_endpoint_returns_an_installable_release() {
        let (_sender, cancel) = async_channel::bounded(1);
        let body = HttpUpdateReleaseFetcher
            .fetch_latest_release_json(&cancel)
            .expect("public GitHub release");
        let snapmob_core::services::UpdateCheckOutcome::Available(release) =
            snapmob_core::services::parse_latest_release_json(&body, "0.0.0")
        else {
            panic!("expected a stable public release");
        };
        let expected_name = format!("SnapMOB-{}-x64.msi", release.version_text);
        let data: serde_json::Value = serde_json::from_str(&body).unwrap();
        let assets = data["assets"].as_array().expect("release assets");
        assert!(
            assets.iter().any(|asset| {
                asset["name"].as_str() == Some(expected_name.as_str())
                    && asset["state"].as_str() == Some("uploaded")
                    && asset["size"].as_u64().is_some_and(|size| size > 0)
            }),
            "release must contain an uploaded {expected_name}"
        );
    }
}
