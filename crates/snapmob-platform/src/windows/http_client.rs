use std::{net::SocketAddr, sync::Arc, time::Duration};

use async_channel::Receiver;
use reqwest::{
    Client, Response,
    dns::{Name, Resolve, Resolving},
    header::{ACCEPT, ACCEPT_ENCODING, HeaderMap, LOCATION},
    redirect::Policy,
};
use snapmob_core::domain::is_public_ip;

pub(crate) const USER_AGENT: &str = concat!("SnapMOB/", env!("CARGO_PKG_VERSION"));
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_LOCATION_HEADER_BYTES: usize = 4096;
const MAX_INITIAL_CAPACITY_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HttpClientError {
    Blocked,
    Transport,
    BodyTooLarge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadLimitMode {
    Truncate,
    Reject,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChunkDecision {
    Continue,
    Done,
}

/// Run an async operation on a dedicated single-thread Tokio runtime, returning immediately
/// on pre-cancellation and calling `shutdown_background` so OS DNS/certificate loading tasks
/// never stall cancellation or timeout exits.
pub(crate) fn block_on_cancellable<T, E>(
    cancel: &Receiver<()>,
    cancelled_err: E,
    runtime_err: E,
    fut: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    if cancel.is_closed() {
        return Err(cancelled_err);
    }
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return Err(runtime_err);
    };
    let result = runtime.block_on(fut);
    // OS DNS and certificate loading may finish in the blocking pool after
    // cancellation or timeout. Neither task can open an HTTP connection.
    runtime.shutdown_background();
    result
}

/// Race an async operation against cancellation and an absolute deadline.
pub(crate) async fn run_cancellable<T, E: Copy>(
    cancel: &Receiver<()>,
    deadline: tokio::time::Instant,
    cancelled_err: E,
    timed_out_err: E,
    fut: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    if cancel.is_closed() {
        return Err(cancelled_err);
    }
    if tokio::time::Instant::now() >= deadline {
        return Err(timed_out_err);
    }
    futures_lite::future::or(
        async {
            let _ = cancel.recv().await;
            Err(cancelled_err)
        },
        async {
            let result = tokio::time::timeout_at(deadline, fut)
                .await
                .map_err(|_| timed_out_err)?;
            if tokio::time::Instant::now() >= deadline {
                return Err(timed_out_err);
            }
            result
        },
    )
    .await
}

/// Enforce that DNS returned at least one address and every resolved address is a public IP.
/// Rejecting mixed public/private DNS responses prevents split-horizon or rebinding bypasses.
pub(crate) fn filter_public_addrs(
    addrs: impl IntoIterator<Item = SocketAddr>,
) -> Result<Vec<SocketAddr>, HttpClientError> {
    let resolved: Vec<SocketAddr> = addrs.into_iter().collect();
    if resolved.is_empty() {
        return Err(HttpClientError::Transport);
    }
    if resolved.iter().any(|addr| !is_public_ip(addr.ip())) {
        return Err(HttpClientError::Blocked);
    }
    Ok(resolved)
}

async fn resolve_public_addrs(host: &str, port: u16) -> Result<Vec<SocketAddr>, HttpClientError> {
    let resolved = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| HttpClientError::Transport)?;
    filter_public_addrs(resolved)
}

struct RejectUnpinnedDns;

impl Resolve for RejectUnpinnedDns {
    fn resolve(&self, name: Name) -> Resolving {
        let err = std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("unpinned DNS lookup blocked for {}", name.as_str()),
        );
        Box::pin(std::future::ready(Err(err.into())))
    }
}

async fn build_pinned_client(
    host: String,
    addrs: Vec<SocketAddr>,
) -> Result<Client, HttpClientError> {
    // Loading Windows native root certificates can block; keep it off the
    // runtime thread so cancellation and deadlines remain responsive.
    tokio::task::spawn_blocking(move || {
        Client::builder()
            .dns_resolver(Arc::new(RejectUnpinnedDns))
            .resolve_to_addrs(&host, &addrs)
            .use_rustls_tls()
            .no_proxy()
            .https_only(true)
            .redirect_policy(Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .user_agent(USER_AGENT)
            .build()
    })
    .await
    .map_err(|_| HttpClientError::Transport)?
    .map_err(|_| HttpClientError::Transport)
}

/// Format a normalized `https://` request URL whose authority matches `(host, port)`
/// verbatim so `ClientBuilder::resolve_to_addrs` pins the exact connection target.
pub(crate) fn format_https_request_url(host: &str, port: u16, path_and_query: &str) -> String {
    if port == 443 {
        format!("https://{host}{path_and_query}")
    } else {
        format!("https://{host}:{port}{path_and_query}")
    }
}

/// Resolve `host`, verify all resolved IPs are public, pin the `rustls` client to those
/// addresses with proxies/redirects/unpinned-DNS disabled, and issue a cookie-free `GET`.
pub(crate) async fn send_pinned_https_get(
    host: &str,
    port: u16,
    path_and_query: &str,
    accept: &str,
) -> Result<Response, HttpClientError> {
    let url = format_https_request_url(host, port, path_and_query);
    let addrs = resolve_public_addrs(host, port).await?;
    let client = build_pinned_client(host.to_owned(), addrs).await?;
    client
        .get(&url)
        .header(ACCEPT, accept)
        .header(ACCEPT_ENCODING, "identity")
        .send()
        .await
        .map_err(|_| HttpClientError::Transport)
}

/// Extract a bounded, valid UTF-8 `Location` redirect target from response headers.
pub(crate) fn extract_location_header(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(LOCATION)?;
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_LOCATION_HEADER_BYTES {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    Some(text.to_owned())
}

pub(crate) fn check_content_length(
    content_length: Option<u64>,
    max_bytes: usize,
    limit_mode: ReadLimitMode,
) -> Result<(), HttpClientError> {
    if limit_mode == ReadLimitMode::Reject
        && content_length.is_some_and(|len| !usize::try_from(len).is_ok_and(|n| n <= max_bytes))
    {
        return Err(HttpClientError::BodyTooLarge);
    }
    Ok(())
}

pub(crate) fn push_body_chunk(
    out: &mut Vec<u8>,
    chunk: &[u8],
    max_bytes: usize,
    limit_mode: ReadLimitMode,
) -> Result<ChunkDecision, HttpClientError> {
    if chunk.is_empty() {
        return Ok(ChunkDecision::Continue);
    }
    let prev_len = out.len();
    match limit_mode {
        ReadLimitMode::Truncate => {
            let remaining = max_bytes.saturating_sub(prev_len);
            let take = chunk.len().min(remaining);
            out.extend_from_slice(&chunk[..take]);
            let scan_start = prev_len.saturating_sub(6);
            if out.len() >= max_bytes || html_head_complete(&out[scan_start..]) {
                return Ok(ChunkDecision::Done);
            }
            Ok(ChunkDecision::Continue)
        }
        ReadLimitMode::Reject => {
            if prev_len
                .checked_add(chunk.len())
                .is_none_or(|total| total > max_bytes)
            {
                return Err(HttpClientError::BodyTooLarge);
            }
            out.extend_from_slice(chunk);
            Ok(ChunkDecision::Continue)
        }
    }
}

/// Stream a response body with bounded memory and either strict rejection or early HTML
/// `<head>` termination.
pub(crate) async fn read_response_bytes(
    mut response: Response,
    max_bytes: usize,
    limit_mode: ReadLimitMode,
) -> Result<Vec<u8>, HttpClientError> {
    check_content_length(response.content_length(), max_bytes, limit_mode)?;
    let initial_cap = response
        .content_length()
        .and_then(|len| usize::try_from(len).ok())
        .map_or(0, |len| len.min(max_bytes).min(MAX_INITIAL_CAPACITY_BYTES));
    let mut out = Vec::with_capacity(initial_cap);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| HttpClientError::Transport)?
    {
        if push_body_chunk(&mut out, &chunk, max_bytes, limit_mode)? == ChunkDecision::Done {
            break;
        }
    }
    Ok(out)
}

pub(crate) fn html_head_complete(bytes: &[u8]) -> bool {
    contains_ascii_case_insensitive(bytes, b"</head>")
        || contains_ascii_case_insensitive(bytes, b"<body")
}

fn contains_ascii_case_insensitive(haystack: &[u8], needle_lower: &[u8]) -> bool {
    haystack
        .windows(needle_lower.len())
        .any(|window| window.eq_ignore_ascii_case(needle_lower))
}

#[cfg(test)]
mod tests {
    use std::{
        future::pending,
        net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
        time::Duration,
    };

    use reqwest::{
        dns::{Name, Resolve},
        header::{HeaderMap, HeaderValue, LOCATION},
    };
    use snapmob_core::domain::{HttpUrl, parse_https_url_parts};

    use super::{
        ChunkDecision, HttpClientError, MAX_LOCATION_HEADER_BYTES, ReadLimitMode,
        RejectUnpinnedDns, check_content_length, extract_location_header, filter_public_addrs,
        format_https_request_url, push_body_chunk, run_cancellable,
    };

    fn addr(ip: &str, port: u16) -> SocketAddr {
        SocketAddr::new(ip.parse::<IpAddr>().expect("valid test IP"), port)
    }

    #[test]
    fn filter_public_addrs_rejects_empty_non_public_and_mixed_results() {
        assert_eq!(filter_public_addrs([]), Err(HttpClientError::Transport));

        for blocked in [
            "127.0.0.1",
            "10.0.0.1",
            "169.254.169.254",
            "192.168.1.5",
            "::1",
            "fe80::1",
            "64:ff9b::169.254.169.254",
            "::ffff:127.0.0.1",
        ] {
            assert_eq!(
                filter_public_addrs([addr(blocked, 443)]),
                Err(HttpClientError::Blocked),
                "expected Blocked for {blocked}"
            );
        }

        // Mixed public + private DNS response must be rejected as Blocked.
        assert_eq!(
            filter_public_addrs([addr("93.184.216.34", 443), addr("10.0.0.5", 443)]),
            Err(HttpClientError::Blocked)
        );

        let public = vec![
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), 443),
            SocketAddr::new(
                IpAddr::V6(
                    "2606:2800:220:1:248:1893:25c8:1946"
                        .parse::<Ipv6Addr>()
                        .unwrap(),
                ),
                443,
            ),
        ];
        assert_eq!(filter_public_addrs(public.clone()), Ok(public));
    }

    #[test]
    fn reject_unpinned_dns_fails_closed() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let name: Name = "unpinned.example".parse().expect("valid DNS name");
            assert!(RejectUnpinnedDns.resolve(name).await.is_err());
        });
    }

    #[test]
    fn format_https_request_url_normalizes_host_and_port() {
        let standard = HttpUrl::parse("https://Example.COM./docs?q=1#section").unwrap();
        let parts = parse_https_url_parts(&standard).unwrap();
        assert_eq!(
            format_https_request_url(&parts.host, parts.port, &parts.path_and_query),
            "https://example.com/docs?q=1"
        );

        let custom_port = HttpUrl::parse("https://Example.COM:8443/path").unwrap();
        let custom_parts = parse_https_url_parts(&custom_port).unwrap();
        assert_eq!(
            format_https_request_url(
                &custom_parts.host,
                custom_parts.port,
                &custom_parts.path_and_query,
            ),
            "https://example.com:8443/path"
        );
    }

    #[test]
    fn read_limit_reject_enforces_content_length_and_cumulative_cap() {
        assert_eq!(
            check_content_length(Some(101), 100, ReadLimitMode::Reject),
            Err(HttpClientError::BodyTooLarge)
        );
        assert_eq!(
            check_content_length(Some(100), 100, ReadLimitMode::Reject),
            Ok(())
        );
        assert_eq!(
            check_content_length(Some(10_000_000), 100, ReadLimitMode::Truncate),
            Ok(())
        );

        let mut buf = Vec::new();
        assert_eq!(
            push_body_chunk(&mut buf, b"hello", 8, ReadLimitMode::Reject),
            Ok(ChunkDecision::Continue)
        );
        assert_eq!(
            push_body_chunk(&mut buf, b"123", 8, ReadLimitMode::Reject),
            Ok(ChunkDecision::Continue)
        );
        assert_eq!(buf, b"hello123");
        assert_eq!(
            push_body_chunk(&mut buf, b"!", 8, ReadLimitMode::Reject),
            Err(HttpClientError::BodyTooLarge)
        );
    }

    #[test]
    fn read_limit_truncate_stops_on_split_head_end_or_max_bytes() {
        let mut head_buf = Vec::new();
        assert_eq!(
            push_body_chunk(
                &mut head_buf,
                b"<head><title>A</title></head",
                256,
                ReadLimitMode::Truncate,
            ),
            Ok(ChunkDecision::Continue)
        );
        assert_eq!(
            push_body_chunk(&mut head_buf, b">rest", 256, ReadLimitMode::Truncate),
            Ok(ChunkDecision::Done)
        );
        assert_eq!(head_buf, b"<head><title>A</title></head>rest");

        let mut body_buf = Vec::new();
        assert_eq!(
            push_body_chunk(
                &mut body_buf,
                b"<title>A</title><bod",
                256,
                ReadLimitMode::Truncate,
            ),
            Ok(ChunkDecision::Continue)
        );
        assert_eq!(
            push_body_chunk(&mut body_buf, b"y>rest", 256, ReadLimitMode::Truncate),
            Ok(ChunkDecision::Done)
        );
        assert_eq!(body_buf, b"<title>A</title><body>rest");

        let mut capped = Vec::new();
        assert_eq!(
            push_body_chunk(&mut capped, b"0123456789", 6, ReadLimitMode::Truncate),
            Ok(ChunkDecision::Done)
        );
        assert_eq!(capped, b"012345");
    }

    #[test]
    fn extract_location_header_validates_presence_utf8_and_length() {
        let mut headers = HeaderMap::new();
        assert_eq!(extract_location_header(&headers), None);

        headers.insert(LOCATION, HeaderValue::from_static(""));
        assert_eq!(extract_location_header(&headers), None);

        headers.insert(
            LOCATION,
            HeaderValue::from_static("https://example.com/next"),
        );
        assert_eq!(
            extract_location_header(&headers).as_deref(),
            Some("https://example.com/next")
        );

        let exact_limit = "a".repeat(MAX_LOCATION_HEADER_BYTES);
        headers.insert(LOCATION, HeaderValue::from_str(&exact_limit).unwrap());
        assert_eq!(
            extract_location_header(&headers).as_deref(),
            Some(exact_limit.as_str())
        );

        let oversized = "a".repeat(MAX_LOCATION_HEADER_BYTES + 1);
        headers.insert(LOCATION, HeaderValue::from_str(&oversized).unwrap());
        assert_eq!(extract_location_header(&headers), None);

        headers.insert(LOCATION, HeaderValue::from_bytes(&[0xff, 0xfe]).unwrap());
        assert_eq!(extract_location_header(&headers), None);
    }

    #[test]
    fn run_cancellable_aborts_on_timeout_and_cancellation() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum WaitError {
            Cancelled,
            TimedOut,
        }

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (sender, cancel) = async_channel::bounded(1);
            let short_deadline = tokio::time::Instant::now() + Duration::from_millis(1);
            assert_eq!(
                run_cancellable(
                    &cancel,
                    short_deadline,
                    WaitError::Cancelled,
                    WaitError::TimedOut,
                    pending::<Result<(), WaitError>>(),
                )
                .await,
                Err(WaitError::TimedOut)
            );

            let long_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            let request = async {
                sender.close();
                pending::<Result<(), WaitError>>().await
            };
            assert_eq!(
                run_cancellable(
                    &cancel,
                    long_deadline,
                    WaitError::Cancelled,
                    WaitError::TimedOut,
                    request,
                )
                .await,
                Err(WaitError::Cancelled)
            );
        });
    }
}
