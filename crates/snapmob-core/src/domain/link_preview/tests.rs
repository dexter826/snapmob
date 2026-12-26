use std::net::IpAddr;
use std::str::FromStr;

use super::{html::decode_html_entities, *};
use crate::domain::HttpUrl;

fn url(raw: &str) -> HttpUrl {
    HttpUrl::parse(raw).expect("valid test HttpUrl")
}

#[test]
fn extracts_lowercase_host_stripping_userinfo_port_and_trailing_dot() {
    assert_eq!(
        extract_host_lowercase(&url("https://Example.COM.:8443/path?a=1")),
        Some("example.com".to_owned())
    );
    assert_eq!(
        extract_host_lowercase(&url("https://user:pass@Sub.Example.ORG/")),
        Some("sub.example.org".to_owned())
    );
    assert_eq!(
        extract_host_lowercase(&url("http://[::1]:8080/test")),
        Some("[::1]".to_owned())
    );
    assert_eq!(
        extract_host_lowercase(&url("https://127.0.0.1:443/a")),
        Some("127.0.0.1".to_owned())
    );
    assert_eq!(
        extract_host_lowercase(&url("https://127.1/a")),
        Some("127.0.0.1".to_owned())
    );
    for malformed in [
        "https://example.com../",
        "https://127.1../",
        "https://10.1../",
        "https://169.254.43518../",
        "https://0x7f.1../",
        "https://8.8.2056../",
        "https://example..com/",
        "https://.example.com/",
    ] {
        assert_eq!(
            extract_host_lowercase(&url(malformed)),
            None,
            "expected None for {malformed}"
        );
    }
}

#[test]
fn classifies_blocked_urls() {
    let blocked = [
        "http://example.com/page",
        "https://localhost/app",
        "https://api.localhost/v1",
        "https://printer.local/status",
        "https://portal.internal/login",
        "https://router.lan/admin",
        "https://home.arpa/",
        "https://home.arpa./",
        "https://nas.home.arpa/",
        "https://1.0.0.127.in-addr.arpa/",
        "https://app.localdomain/",
        "https://intranet/dashboard",
        "https://127.0.0.1/secret",
        "https://127.1/secret",
        "https://127.1../",
        "https://10.1../",
        "https://169.254.43518../",
        "https://0x7f.1/",
        "https://0x7f.1../",
        "https://8.8.2056../",
        "https://example.com../",
        "https://example.com:0/page",
        "https://10.0.0.1/admin",
        "https://192.168.1.1/",
        "https://8.8.8.8/",
        "https://[::1]/",
        "https://[2001:4860:4860::8888]/",
    ];
    for raw in blocked {
        assert_eq!(
            classify_link_preview_scope(&url(raw)),
            LinkPreviewScope::Blocked,
            "expected Blocked for {raw}"
        );
        assert_eq!(
            parse_https_url_parts(&url(raw)),
            None,
            "expected parse_https_url_parts None for {raw}"
        );
    }

    // Numeric / hex-numeric final labels are rejected by `HttpUrl::parse` and defense-in-depth domain policy.
    for raw in ["https://foo.123/", "https://foo.0x7f/"] {
        assert!(
            HttpUrl::parse(raw).is_err(),
            "expected InvalidHttpUrl for {raw}"
        );
    }
    for domain in [
        "foo.123",
        "foo.0x7f",
        "foo.0X7F",
        "foo.0x",
        "home.arpa",
        "a.home.arpa",
        "a.arpa",
        "a.localdomain",
    ] {
        assert!(
            policy::is_blocked_domain(domain),
            "expected blocked domain for {domain}"
        );
    }
}

#[test]
fn classifies_host_favicon_only_for_userinfo_and_sensitive_paths_or_queries() {
    let favicon_only = [
        "https://user:pass@example.com/docs",
        "https://@example.com/docs",
        "https://example.com/reset-password",
        "https://example.com/auth/callback?code=abc123",
        "https://example.com/download?X-Amz-Signature=deadbeef",
        "https://example.com/api?api_key=123",
        "https://example.com/api?apikey=123",
        "https://example.com/cb?access_token=xyz",
        "https://example.com/cb?id_token=xyz",
        "https://example.com/cb?sig=abc",
        "https://example.com/cb?key=abc",
        "https://example.com/cb?secret=abc",
        "https://example.com/cb?passwd=abc",
        "https://example.com/cb?jwt=eyJ123",
        "https://example.com/cb?bearer=xyz",
        "https://example.com/cb?session_id=abc",
        "https://example.com/invite/team-42",
        "https://example.com/verify/email",
        "https://example.com/magic-link/abc",
        "https://example.com/oauth2/authorize",
        "https://example.com/reset/123",
        "https://example.com/cb?%74oken=xyz",
        "https://example.com/api?api%5Fkey=123",
        "https://example.com/reset%2Dpassword",
        "https://example.com/%61uth/callback",
        "https://example.com/v1%2Freset%2F123",
        "https://example.com/cb?a=1;code=secret",
        "https://example.com/cb?%20code=secret",
        "https://example.com/cb?sig+=abc",
        "https://example.com/cb?+token+=abc",
        "https://example.com/cb?api+key=123",
        "https://example.com/%20reset/123",
        "https://example.com/reset+/123",
        "https://example.com/cb?a=1;%09secret=1",
    ];
    for raw in favicon_only {
        assert_eq!(
            classify_link_preview_scope(&url(raw)),
            LinkPreviewScope::HostFaviconOnly,
            "expected HostFaviconOnly for {raw}"
        );
    }
}

#[test]
fn classifies_normal_public_https_urls_as_full_page() {
    let full_page = [
        "https://github.com/rust-lang/rust",
        "https://docs.rs/tokio/latest/tokio/",
        "https://en.wikipedia.org/wiki/Monkey",
        "https://example.com/blog/keyboard-shortcuts",
        "https://example.com/design/architecture?author=alice",
        "https://example.com/docs/vscode?tab=overview",
        "https://example.com/preset/dark-mode",
    ];
    for raw in full_page {
        assert_eq!(
            classify_link_preview_scope(&url(raw)),
            LinkPreviewScope::FullPage,
            "expected FullPage for {raw}"
        );
    }
}

#[test]
fn validates_public_and_non_public_ips() {
    let public_ips = [
        "1.1.1.1",
        "8.8.8.8",
        "93.184.216.34",
        "100.63.255.255",
        "100.128.0.0",
        "172.15.255.255",
        "172.32.0.1",
        "198.17.255.255",
        "198.20.0.1",
        "192.0.1.1",
        "2606:4700:4700::1111",
        "2001:4860:4860::8888",
        "2001:2:1::1",
        "3fff:1000::1",
        "::ffff:8.8.8.8",
    ];
    for ip in public_ips {
        assert!(
            is_public_ip(IpAddr::from_str(ip).unwrap()),
            "expected public IP: {ip}"
        );
    }

    let non_public_ips = [
        "0.0.0.0",
        "0.1.2.3",
        "127.0.0.1",
        "127.255.255.254",
        "10.0.0.1",
        "172.16.0.1",
        "172.31.255.255",
        "192.168.0.1",
        "192.0.0.1",
        "192.0.0.254",
        "100.64.0.1",
        "100.127.255.255",
        "169.254.169.254",
        "192.0.2.1",
        "198.51.100.1",
        "203.0.113.1",
        "198.18.0.1",
        "198.19.255.255",
        "224.0.0.1",
        "240.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "::127.0.0.1",
        "::ffff:0:127.0.0.1",
        "64:ff9b::169.254.169.254",
        "64:ff9b:1::1",
        "100::1",
        "ff02::1",
        "fc00::1",
        "fd12:3456::1",
        "fe80::1",
        "fec0::1",
        "2001:db8::1",
        "2001:2::1",
        "2001::1",
        "2001:10::1",
        "2001:1f:ffff::1",
        "2001:20::1",
        "2001:2f:ffff::1",
        "2002::1",
        "2002:7f00:1::1",
        "3fff::1",
        "3fff:0fff::1",
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.1",
        "::ffff:169.254.169.254",
        "::ffff:192.0.0.1",
    ];
    for ip in non_public_ips {
        assert!(
            !is_public_ip(IpAddr::from_str(ip).unwrap()),
            "expected non-public IP: {ip}"
        );
    }
}

#[test]
fn resolves_https_urls_and_rejects_blocked_or_insecure_targets() {
    let base = "https://example.com/blog/post.html";
    assert_eq!(
        resolve_https_url(base, "https://cdn.example.com/img.png")
            .unwrap()
            .as_str(),
        "https://cdn.example.com/img.png"
    );
    assert_eq!(
        resolve_https_url(base, "//cdn.example.com/icon.png")
            .unwrap()
            .as_str(),
        "https://cdn.example.com/icon.png"
    );
    assert_eq!(
        resolve_https_url(base, "/assets/og.jpg").unwrap().as_str(),
        "https://example.com/assets/og.jpg"
    );
    assert_eq!(
        resolve_https_url(base, "images/thumb.webp")
            .unwrap()
            .as_str(),
        "https://example.com/blog/images/thumb.webp"
    );

    for rejected in [
        "",
        "   ",
        "http://example.com/img.png",
        "data:image/png;base64,AAAA",
        "javascript:alert(1)",
        "https://localhost/icon.png",
        "https://127.0.0.1/icon.png",
        "https://192.168.1.5/og.png",
        "//printer.local/favicon.ico",
        "https://user:pass@cdn.example.com/a.png",
        "//user:pass@cdn.example.com/a.png",
        "https://@cdn.example.com/a.png",
        "//@cdn.example.com/a.png",
        "///@cdn.example.com/a.png",
        r"\\/@cdn.example.com/a.png",
        "https://cdn.example.com:0/a.png",
        "https://127.1../icon.png",
        "https://0x7f.1../icon.png",
        "https://home.arpa/icon.png",
        "https://example.com../icon.png",
    ] {
        assert_eq!(
            resolve_https_url(base, rejected),
            None,
            "expected None for {rejected:?}"
        );
    }

    // Userinfo on base_url must be stripped so relative candidates never inherit credentials.
    let auth_base = "https://user:pass@example.com/blog/post.html";
    let resolved_abs_path = resolve_https_url(auth_base, "/assets/og.jpg").unwrap();
    assert_eq!(
        resolved_abs_path.as_str(),
        "https://example.com/assets/og.jpg"
    );
    assert!(!resolved_abs_path.as_str().contains('@'));

    let resolved_rel_path = resolve_https_url(auth_base, "images/thumb.webp").unwrap();
    assert_eq!(
        resolved_rel_path.as_str(),
        "https://example.com/blog/images/thumb.webp"
    );
    assert!(!resolved_rel_path.as_str().contains('@'));
    assert_eq!(
        resolve_https_url(auth_base, "https://other:pw@cdn.example.com/a.png"),
        None
    );

    // Port 0 inherited from base_url must also be rejected.
    assert_eq!(
        resolve_https_url("https://example.com:0/blog/post.html", "/assets/og.jpg"),
        None
    );
}

#[test]
fn parses_head_metadata_priorities_entities_and_caps() {
    let html = r#"
        <!doctype html>
        <html>
        <head>
            <!-- <meta property="og:title" content="Ignored Comment"> -->
            <script>const s = '<title>Ignored Script</title>';</script>
            <style>/* <meta name="description" content="Ignored Style"> */</style>
            <title>Fallback &amp; Title &#39;1&#x27;</title>
            <meta name="twitter:title" content="Twitter Title">
            <meta property="og:title" content="  Open&nbsp;Graph &quot;Title&quot; &lt;v1&gt;  ">
            <meta name="description" content="Meta Description">
            <meta property="og:description" content="A &gt; B &amp; C &#39;ok&#39;">
            <meta property="og:image" content="http://insecure.example.com/skip.png">
            <meta name="twitter:image" content="/cards/hero.webp">
            <link rel="icon" type="image/svg+xml" href="/icon.svg">
            <link rel="apple-touch-icon" href="apple.png">
            <link rel="shortcut icon" href="//cdn.example.com/favicon.ico">
        </head>
        <body>
            <meta property="og:title" content="Body Should Be Ignored">
        </body>
        </html>
    "#;
    let meta = parse_link_metadata(html, "https://example.com/docs/page");
    assert_eq!(
        meta,
        ParsedLinkMeta {
            title: Some("Open Graph \"Title\" <v1>".to_owned()),
            description: Some("A > B & C 'ok'".to_owned()),
            og_image_url: Some("https://example.com/cards/hero.webp".to_owned()),
            icon_url: Some("https://cdn.example.com/favicon.ico".to_owned()),
        }
    );
}

#[test]
fn falls_back_cleanly_and_caps_long_fields_without_panicking() {
    let long_title = "é".repeat(200);
    let long_desc = "word ".repeat(100);
    let html = format!(
        "<title>{long_title}</title>\
         <meta name='description' content='{long_desc}'>\
         <link rel='apple-touch-icon' href='/touch.png'>\
         <meta property=\"og:image\" content=\"https://cdn.example.com/a.jpg\">\
         <meta unclosed"
    );
    let meta = parse_link_metadata(&html, "https://example.com/");
    assert_eq!(meta.title.as_deref().unwrap().chars().count(), 160);
    assert!(meta.description.as_deref().unwrap().chars().count() <= 280);
    assert!(!meta.description.as_deref().unwrap().ends_with(' '));
    assert_eq!(
        meta.og_image_url.as_deref(),
        Some("https://cdn.example.com/a.jpg")
    );
    assert_eq!(
        meta.icon_url.as_deref(),
        Some("https://example.com/touch.png")
    );
    // Single-pass entity decoding: `&amp;lt;` becomes `&lt;`, not `<`.
    let entity_meta =
        parse_link_metadata("<title>&amp;lt;tag&amp;gt;</title>", "https://example.com/");
    assert_eq!(entity_meta.title.as_deref(), Some("&lt;tag&gt;"));
}

#[test]
fn decode_html_entities_handles_large_ampersand_runs_in_linear_time() {
    let payload = "&".repeat(64 * 1024);
    let decoded = decode_html_entities(&payload);
    assert_eq!(decoded.len(), payload.len());
    assert!(decoded.bytes().all(|byte| byte == b'&'));

    let html = format!("<title>{payload}</title>");
    let meta = parse_link_metadata(&html, "https://example.com/");
    assert_eq!(meta.title.as_deref().unwrap().len(), 160);
}

#[test]
fn parse_https_url_parts_normalizes_ports_fragments_and_unicode_paths() {
    assert_eq!(
        parse_https_url_parts(&url("https://Example.COM")),
        Some(HttpsUrlParts {
            host: String::from("example.com"),
            port: 443,
            path_and_query: String::from("/"),
        })
    );
    assert_eq!(
        parse_https_url_parts(&url(
            "https://docs.example.com:8443/guide/page?lang=en&v=2#top"
        )),
        Some(HttpsUrlParts {
            host: String::from("docs.example.com"),
            port: 8443,
            path_and_query: String::from("/guide/page?lang=en&v=2"),
        })
    );
    assert_eq!(
        parse_https_url_parts(&url("https://example.com?q=rust#section")),
        Some(HttpsUrlParts {
            host: String::from("example.com"),
            port: 443,
            path_and_query: String::from("/?q=rust"),
        })
    );
    assert_eq!(
        parse_https_url_parts(&url("https://vi.wikipedia.org/wiki/Phở?lang=vi#Lịch_sử")),
        Some(HttpsUrlParts {
            host: String::from("vi.wikipedia.org"),
            port: 443,
            path_and_query: String::from("/wiki/Ph%E1%BB%9F?lang=vi"),
        })
    );
}

#[test]
fn parse_https_url_parts_rejects_http_userinfo_ipv6_and_port_zero() {
    assert_eq!(parse_https_url_parts(&url("http://example.com/page")), None);
    assert_eq!(
        parse_https_url_parts(&url("https://user@example.com/page")),
        None
    );
    assert_eq!(
        parse_https_url_parts(&url("https://@example.com/page")),
        None
    );
    assert_eq!(
        parse_https_url_parts(&url("https://user:pass@example.com:443/page")),
        None
    );
    assert_eq!(
        parse_https_url_parts(&url("https://example.com:0/page")),
        None
    );
    assert_eq!(parse_https_url_parts(&url("https://[::1]/page")), None);
}

#[test]
fn parses_head_past_unquoted_apostrophe_and_quoted_gt() {
    let html = r#"
        <html><head>
            <meta name=description content=Bob's Blog>
            <meta property="og:title" content="A > B's Guide">
            <meta property="og:image" content="/hero.png">
            <link rel="icon" href="/favicon.png">
        </head><body></body></html>
    "#;
    let meta = parse_link_metadata(html, "https://example.com/posts/1");
    assert_eq!(
        meta,
        ParsedLinkMeta {
            title: Some("A > B's Guide".to_owned()),
            description: Some("Bob's".to_owned()),
            og_image_url: Some("https://example.com/hero.png".to_owned()),
            icon_url: Some("https://example.com/favicon.png".to_owned()),
        }
    );
}

#[test]
fn strips_control_and_bidi_format_characters_from_metadata_text() {
    let html = concat!(
        "<head>",
        "<title>Safe\x00\x1b\x7f\u{0080}\u{009F}\n  \u{202E}Title\u{2066}\u{2069}&#x202E;</title>",
        "<meta name=\"description\" content=\"\u{061C}\u{200E}Hello\u{200F}\t\u{202A}World\x1b[31m\u{2066}!\">",
        "</head>"
    );
    let meta = parse_link_metadata(html, "https://example.com/");
    assert_eq!(meta.title.as_deref(), Some("Safe Title"));
    assert_eq!(meta.description.as_deref(), Some("Hello World[31m!"));

    let only_controls = "<head><title>\x00\x1b\u{202E}\u{2066}</title></head>";
    assert_eq!(
        parse_link_metadata(only_controls, "https://example.com/").title,
        None
    );
}
