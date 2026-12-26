use std::time::Duration;

use async_channel::Receiver;
use reqwest::StatusCode;
use snapmob_core::ports::{UpdateFetchError, UpdateReleaseFetcher};

use super::http_client::{self, HttpClientError, ReadLimitMode};

const RELEASE_HOST: &str = "api.github.com";
const LATEST_RELEASE_PATH: &str = "/repos/dexter826/snapmob/releases/latest";
const MAX_RELEASE_BYTES: usize = 256 * 1024;
const FETCH_DEADLINE: Duration = Duration::from_secs(8);

pub struct HttpUpdateReleaseFetcher;

impl UpdateReleaseFetcher for HttpUpdateReleaseFetcher {
    fn fetch_latest_release_json(&self, cancel: &Receiver<()>) -> Result<String, UpdateFetchError> {
        http_client::block_on_cancellable(
            cancel,
            UpdateFetchError::Cancelled,
            UpdateFetchError::Transport,
            async {
                let deadline = tokio::time::Instant::now() + FETCH_DEADLINE;
                http_client::run_cancellable(
                    cancel,
                    deadline,
                    UpdateFetchError::Cancelled,
                    UpdateFetchError::TimedOut,
                    fetch_release(),
                )
                .await
            },
        )
    }
}

async fn fetch_release() -> Result<String, UpdateFetchError> {
    let response = http_client::send_pinned_https_get(
        RELEASE_HOST,
        443,
        LATEST_RELEASE_PATH,
        "application/vnd.github+json",
    )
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

    let body = http_client::read_response_bytes(response, MAX_RELEASE_BYTES, ReadLimitMode::Reject)
        .await
        .map_err(|err| match err {
            HttpClientError::BodyTooLarge => UpdateFetchError::InvalidResponse,
            HttpClientError::Blocked | HttpClientError::Transport => UpdateFetchError::Transport,
        })?;
    String::from_utf8(body).map_err(|_| UpdateFetchError::InvalidResponse)
}

#[cfg(test)]
mod tests {
    use std::{future::pending, time::Duration};

    use super::{HttpUpdateReleaseFetcher, UpdateFetchError, UpdateReleaseFetcher, http_client};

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
                http_client::run_cancellable(
                    &cancel,
                    tokio::time::Instant::now() + Duration::from_millis(1),
                    UpdateFetchError::Cancelled,
                    UpdateFetchError::TimedOut,
                    pending::<Result<String, UpdateFetchError>>(),
                )
                .await,
                Err(UpdateFetchError::TimedOut)
            );

            let request = async {
                sender.close();
                pending::<Result<String, UpdateFetchError>>().await
            };
            assert_eq!(
                http_client::run_cancellable(
                    &cancel,
                    tokio::time::Instant::now() + Duration::from_secs(1),
                    UpdateFetchError::Cancelled,
                    UpdateFetchError::TimedOut,
                    request,
                )
                .await,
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
