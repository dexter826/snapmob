use std::{
    io::Cursor,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::atomic::AtomicBool,
};

use image::{ImageFormat, Rgba};
use snapmob_core::{
    domain::{HttpUrl, LinkPreviewScope, is_public_ip},
    ports::LinkPreviewFetcher,
};

use super::{
    WinLinkPreviewFetcher,
    decode::{decode_favicon_32, decode_og_image_bounded},
    http::html_head_complete,
    session::parse_winhttp_ip_str,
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
fn parse_winhttp_ip_str_handles_ipv4_ipv6_brackets_and_malformed_inputs() {
    let loopback_v4 = parse_winhttp_ip_str("127.0.0.1").expect("IPv4 loopback parses");
    assert_eq!(loopback_v4, IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert!(!is_public_ip(loopback_v4));

    let public_v4 = parse_winhttp_ip_str("93.184.216.34").expect("public IPv4 parses");
    assert_eq!(public_v4, IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)));
    assert!(is_public_ip(public_v4));

    let loopback_v6 = parse_winhttp_ip_str("::1").expect("IPv6 loopback parses");
    assert_eq!(loopback_v6, IpAddr::V6(Ipv6Addr::LOCALHOST));
    assert!(!is_public_ip(loopback_v6));

    let bracketed_v6 = parse_winhttp_ip_str("[2606:2800:220:1:248:1893:25c8:1946]")
        .expect("bracketed public IPv6 parses");
    assert!(is_public_ip(bracketed_v6));

    let nat64 = parse_winhttp_ip_str("64:ff9b::169.254.169.254").expect("NAT64 parses");
    assert!(!is_public_ip(nat64));

    for malformed in ["", "   ", "not-an-ip", "[::1", "::1]", "fe80::1%12"] {
        assert_eq!(
            parse_winhttp_ip_str(malformed),
            None,
            "expected None for {malformed:?}"
        );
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
fn fetch_blocked_scope_or_cancelled_returns_none_immediately_without_network_io() {
    let fetcher = WinLinkPreviewFetcher::new();
    let not_cancelled = AtomicBool::new(false);
    let cancelled = AtomicBool::new(true);
    assert!(
        fetcher
            .fetch(
                &url("https://nonexistent.invalid/blocked"),
                LinkPreviewScope::Blocked,
                &not_cancelled,
            )
            .is_none()
    );
    assert!(
        fetcher
            .fetch(
                &url("http://127.0.0.1/admin"),
                LinkPreviewScope::FullPage,
                &not_cancelled,
            )
            .is_none()
    );
    assert!(
        fetcher
            .fetch(
                &url("https://example.com/cancelled"),
                LinkPreviewScope::FullPage,
                &cancelled,
            )
            .is_none()
    );
    fetcher.cancel_inflight();
}
