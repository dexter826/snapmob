use std::{
    collections::VecDeque,
    future::pending,
    io::Cursor,
    time::{Duration, Instant},
};

use async_channel::Sender;
use image::{ImageFormat, Rgba};
use parking_lot::Mutex;
use snapmob_core::{
    domain::{HttpUrl, HttpsUrlParts, LinkPreviewScope, RgbaImage},
    ports::{LinkPreviewFetchError, LinkPreviewFetcher},
};

use super::{
    FetchSpec, HopExecutor, HopOutcome, MAX_HTML_BYTES, MAX_REDIRECTS, WinLinkPreviewFetcher,
    decode::{decode_favicon_32, decode_og_image_bounded},
    fetch_https_bytes, fetch_preview_with,
};
use crate::windows::http_client::{ReadLimitMode, format_https_request_url, html_head_complete};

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

fn run_async<T>(fut: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("test tokio runtime")
        .block_on(fut)
}

enum ScriptedStep {
    Return(Result<HopOutcome, LinkPreviewFetchError>),
    CancelAndStall(Sender<()>),
    Stall,
}

struct ScriptedExecutor {
    recorded: Mutex<Vec<String>>,
    steps: Mutex<VecDeque<ScriptedStep>>,
}

impl ScriptedExecutor {
    fn from_results(
        results: impl IntoIterator<Item = Result<HopOutcome, LinkPreviewFetchError>>,
    ) -> Self {
        Self {
            recorded: Mutex::new(Vec::new()),
            steps: Mutex::new(results.into_iter().map(ScriptedStep::Return).collect()),
        }
    }

    fn from_steps(steps: impl IntoIterator<Item = ScriptedStep>) -> Self {
        Self {
            recorded: Mutex::new(Vec::new()),
            steps: Mutex::new(steps.into_iter().collect()),
        }
    }

    fn recorded_urls(&self) -> Vec<String> {
        self.recorded.lock().clone()
    }
}

impl HopExecutor for ScriptedExecutor {
    async fn execute_hop<'a>(
        &'a self,
        parts: &'a HttpsUrlParts,
        _spec: FetchSpec<'a>,
    ) -> Result<HopOutcome, LinkPreviewFetchError> {
        let req_url = format_https_request_url(&parts.host, parts.port, &parts.path_and_query);
        self.recorded.lock().push(req_url);
        let step = self
            .steps
            .lock()
            .pop_front()
            .expect("unexpected extra hop in test");
        match step {
            ScriptedStep::Return(result) => result,
            ScriptedStep::CancelAndStall(cancel_tx) => {
                cancel_tx.close();
                pending().await
            }
            ScriptedStep::Stall => pending().await,
        }
    }
}

#[test]
fn html_head_complete_detects_head_close_or_body_start_case_insensitively() {
    assert!(html_head_complete(b"<head><title>Hi</title></head>"));
    assert!(html_head_complete(b"<HEAD><title>Hi</title></HEAD>"));
    assert!(html_head_complete(b"<title>Hi</title><body class='main'>"));
    assert!(html_head_complete(b"<title>Hi</title><BODY>"));
    assert!(!html_head_complete(b"<head><title>Still open</title>"));
    assert!(!html_head_complete(b""));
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
fn fetch_blocked_scope_or_cancelled_returns_typed_error_immediately_without_network_io() {
    let fetcher = WinLinkPreviewFetcher::new();
    let (_open_tx, open_rx) = async_channel::bounded(1);
    let (closed_tx, closed_rx) = async_channel::bounded(1);
    closed_tx.close();
    assert_eq!(
        fetcher.fetch(
            &url("https://nonexistent.invalid/blocked"),
            LinkPreviewScope::Blocked,
            &open_rx,
        ),
        Err(LinkPreviewFetchError::Blocked)
    );
    assert_eq!(
        fetcher.fetch(
            &url("http://127.0.0.1/admin"),
            LinkPreviewScope::FullPage,
            &open_rx,
        ),
        Err(LinkPreviewFetchError::Blocked)
    );
    assert_eq!(
        fetcher.fetch(
            &url("https://example.com/cancelled"),
            LinkPreviewScope::FullPage,
            &closed_rx,
        ),
        Err(LinkPreviewFetchError::Cancelled)
    );
}

#[test]
fn full_page_redirect_into_sensitive_url_aborts_blocked_without_favicon_fallback() {
    run_async(async {
        let (_tx, cancel) = async_channel::bounded(1);
        let executor = ScriptedExecutor::from_results([Ok(HopOutcome::Redirect(
            "https://app.example/reset?token=secret".to_owned(),
        ))]);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);

        let result = fetch_preview_with(
            &executor,
            &url("https://short.example/go"),
            LinkPreviewScope::FullPage,
            &cancel,
            deadline,
        )
        .await;

        assert_eq!(result, Err(LinkPreviewFetchError::Blocked));
        assert_eq!(executor.recorded_urls(), vec!["https://short.example/go"]);
    });
}

#[test]
fn full_page_redirect_into_blocked_targets_aborts_blocked_without_favicon_fallback() {
    for target in [
        "http://insecure.example/page",
        "https://127.0.0.1/admin",
        "https://user:pass@example.com/page",
        "https://router.local/status",
    ] {
        run_async(async {
            let (_tx, cancel) = async_channel::bounded(1);
            let executor =
                ScriptedExecutor::from_results([Ok(HopOutcome::Redirect(target.to_owned()))]);
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);

            let result = fetch_preview_with(
                &executor,
                &url("https://short.example/go"),
                LinkPreviewScope::FullPage,
                &cancel,
                deadline,
            )
            .await;

            assert_eq!(
                result,
                Err(LinkPreviewFetchError::Blocked),
                "expected Blocked for redirect target {target}"
            );
            assert_eq!(executor.recorded_urls(), vec!["https://short.example/go"]);
        });
    }
}

#[test]
fn ssrf_blocked_initial_html_hop_aborts_without_favicon_fallback() {
    run_async(async {
        let (_tx, cancel) = async_channel::bounded(1);
        let executor = ScriptedExecutor::from_results([Err(LinkPreviewFetchError::Blocked)]);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);

        let result = fetch_preview_with(
            &executor,
            &url("https://rebind.example/article"),
            LinkPreviewScope::FullPage,
            &cancel,
            deadline,
        )
        .await;

        assert_eq!(result, Err(LinkPreviewFetchError::Blocked));
        assert_eq!(
            executor.recorded_urls(),
            vec!["https://rebind.example/article"]
        );
    });
}

#[test]
fn transient_html_failure_uses_favicon_fallback_and_propagates_blocked_fallback() {
    let png_bytes = encode_image(32, 32, ImageFormat::Png);

    run_async(async {
        let (_tx, cancel) = async_channel::bounded(1);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);

        let fallback_ok = ScriptedExecutor::from_results([
            Err(LinkPreviewFetchError::Transient),
            Ok(HopOutcome::Ok(png_bytes.clone())),
        ]);
        let preview = fetch_preview_with(
            &fallback_ok,
            &url("https://docs.example/page"),
            LinkPreviewScope::FullPage,
            &cancel,
            deadline,
        )
        .await
        .expect("fallback favicon succeeds");
        assert_eq!(preview.host, "docs.example");
        assert!(preview.title.is_none());
        assert!(preview.favicon.is_some());
        assert_eq!(
            fallback_ok.recorded_urls(),
            vec![
                "https://docs.example/page",
                "https://docs.example/favicon.ico",
            ]
        );

        let fallback_blocked = ScriptedExecutor::from_results([
            Err(LinkPreviewFetchError::Transient),
            Err(LinkPreviewFetchError::Blocked),
        ]);
        assert_eq!(
            fetch_preview_with(
                &fallback_blocked,
                &url("https://docs.example/page"),
                LinkPreviewScope::FullPage,
                &cancel,
                deadline,
            )
            .await,
            Err(LinkPreviewFetchError::Blocked)
        );
        assert_eq!(
            fallback_blocked.recorded_urls(),
            vec![
                "https://docs.example/page",
                "https://docs.example/favicon.ico",
            ]
        );
    });
}

#[test]
fn redirect_hop_limit_allows_three_hops_and_rejects_fourth() {
    run_async(async {
        let (_tx, cancel) = async_channel::bounded(1);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let spec = FetchSpec {
            max_bytes: MAX_HTML_BYTES,
            limit_mode: ReadLimitMode::Truncate,
            max_redirects: MAX_REDIRECTS,
            accept_header: "text/html",
            reject_sensitive_redirects: true,
        };

        let three_hops = ScriptedExecutor::from_results([
            Ok(HopOutcome::Redirect("https://hop1.example/a".to_owned())),
            Ok(HopOutcome::Redirect("https://hop2.example/b".to_owned())),
            Ok(HopOutcome::Redirect("https://hop3.example/c".to_owned())),
            Ok(HopOutcome::Ok(b"<title>Final</title>".to_vec())),
        ]);
        let (body, final_url) = fetch_https_bytes(
            &three_hops,
            &url("https://start.example/0"),
            spec,
            &cancel,
            deadline,
        )
        .await
        .expect("three redirects succeed");
        assert_eq!(body, b"<title>Final</title>");
        assert_eq!(final_url.as_str(), "https://hop3.example/c");
        assert_eq!(three_hops.recorded_urls().len(), 4);

        let four_hops = ScriptedExecutor::from_results([
            Ok(HopOutcome::Redirect("https://hop1.example/a".to_owned())),
            Ok(HopOutcome::Redirect("https://hop2.example/b".to_owned())),
            Ok(HopOutcome::Redirect("https://hop3.example/c".to_owned())),
            Ok(HopOutcome::Redirect("https://hop4.example/d".to_owned())),
        ]);
        assert_eq!(
            fetch_https_bytes(
                &four_hops,
                &url("https://start.example/0"),
                spec,
                &cancel,
                deadline,
            )
            .await,
            Err(LinkPreviewFetchError::Transient)
        );
        assert_eq!(four_hops.recorded_urls().len(), 4);
    });
}

#[test]
fn mid_flight_cancellation_aborts_immediately_without_subsequent_requests() {
    run_async(async {
        let (tx, cancel) = async_channel::bounded(1);
        let executor = ScriptedExecutor::from_steps([ScriptedStep::CancelAndStall(tx)]);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        let started = Instant::now();

        let result = fetch_preview_with(
            &executor,
            &url("https://slow.example/article"),
            LinkPreviewScope::FullPage,
            &cancel,
            deadline,
        )
        .await;

        assert_eq!(result, Err(LinkPreviewFetchError::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(
            executor.recorded_urls(),
            vec!["https://slow.example/article"]
        );
    });
}

#[test]
fn cancellation_during_og_image_propagates_and_timeout_preserves_html_metadata() {
    let html = concat!(
        "<html><head>",
        "<title>Keep Me</title>",
        "<meta property=\"og:image\" content=\"https://cdn.example/slow.png\">",
        "</head></html>"
    );

    run_async(async {
        let (tx, cancel) = async_channel::bounded(1);
        let cancel_on_og = ScriptedExecutor::from_steps([
            ScriptedStep::Return(Ok(HopOutcome::Ok(html.as_bytes().to_vec()))),
            ScriptedStep::CancelAndStall(tx),
        ]);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        assert_eq!(
            fetch_preview_with(
                &cancel_on_og,
                &url("https://article.example/post"),
                LinkPreviewScope::FullPage,
                &cancel,
                deadline,
            )
            .await,
            Err(LinkPreviewFetchError::Cancelled)
        );
        assert_eq!(
            cancel_on_og.recorded_urls(),
            vec![
                "https://article.example/post",
                "https://cdn.example/slow.png",
            ]
        );

        let (_tx2, open_cancel) = async_channel::bounded(1);
        let timeout_on_og = ScriptedExecutor::from_steps([
            ScriptedStep::Return(Ok(HopOutcome::Ok(html.as_bytes().to_vec()))),
            ScriptedStep::Stall,
        ]);
        let short_deadline = tokio::time::Instant::now() + Duration::from_millis(50);
        let preview = fetch_preview_with(
            &timeout_on_og,
            &url("https://article.example/post"),
            LinkPreviewScope::FullPage,
            &open_cancel,
            short_deadline,
        )
        .await
        .expect("optional image timeout preserves parsed HTML metadata");
        assert_eq!(preview.title.as_deref(), Some("Keep Me"));
        assert!(preview.og_image.is_none());
        assert!(preview.favicon.is_none());
        assert_eq!(
            timeout_on_og.recorded_urls(),
            vec![
                "https://article.example/post",
                "https://cdn.example/slow.png",
            ]
        );
    });
}

#[test]
fn full_page_fetches_signed_og_image_and_icon_and_downgrades_sensitive_initial_url() {
    let og_png = encode_image(800, 400, ImageFormat::Png);
    let icon_png = encode_image(32, 32, ImageFormat::Png);
    let html = concat!(
        "<html><head>",
        "<title>SnapMOB Docs</title>",
        "<meta name=\"description\" content=\"Local-first clipboard manager\">",
        "<meta property=\"og:image\" content=\"https://cdn.example/card.png?sig=abc123\">",
        "<link rel=\"icon\" href=\"/assets/favicon.png\">",
        "</head></html>"
    );

    run_async(async {
        let (_tx, cancel) = async_channel::bounded(1);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);

        let full_exec = ScriptedExecutor::from_results([
            Ok(HopOutcome::Ok(html.as_bytes().to_vec())),
            Ok(HopOutcome::Ok(og_png.clone())),
            Ok(HopOutcome::Ok(icon_png.clone())),
        ]);
        let preview = fetch_preview_with(
            &full_exec,
            &url("https://snapmob.example/docs"),
            LinkPreviewScope::FullPage,
            &cancel,
            deadline,
        )
        .await
        .expect("full page preview succeeds");
        assert_eq!(preview.title.as_deref(), Some("SnapMOB Docs"));
        assert_eq!(
            preview.description.as_deref(),
            Some("Local-first clipboard manager")
        );
        assert_eq!(preview.og_image.as_ref().map(RgbaImage::width), Some(640));
        assert_eq!(preview.favicon.as_ref().map(RgbaImage::width), Some(32));
        assert_eq!(
            full_exec.recorded_urls(),
            vec![
                "https://snapmob.example/docs",
                "https://cdn.example/card.png?sig=abc123",
                "https://snapmob.example/assets/favicon.png",
            ]
        );

        let downgraded_exec = ScriptedExecutor::from_results([Ok(HopOutcome::Ok(icon_png))]);
        let downgraded = fetch_preview_with(
            &downgraded_exec,
            &url("https://app.example/reset?token=secret"),
            LinkPreviewScope::FullPage,
            &cancel,
            deadline,
        )
        .await
        .expect("sensitive initial URL downgrades to host favicon");
        assert!(downgraded.title.is_none());
        assert!(downgraded.favicon.is_some());
        assert_eq!(
            downgraded_exec.recorded_urls(),
            vec!["https://app.example/favicon.ico"]
        );

        let empty_exec = ScriptedExecutor::from_results([
            Ok(HopOutcome::Ok(b"<html><head></head></html>".to_vec())),
            Err(LinkPreviewFetchError::Transient),
        ]);
        assert_eq!(
            fetch_preview_with(
                &empty_exec,
                &url("https://empty.example/blank"),
                LinkPreviewScope::FullPage,
                &cancel,
                deadline,
            )
            .await,
            Err(LinkPreviewFetchError::NoMetadata)
        );
    });
}
