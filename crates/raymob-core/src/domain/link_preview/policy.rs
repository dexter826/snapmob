use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use super::{HttpsUrlParts, LinkPreviewScope};
use crate::domain::HttpUrl;

const SENSITIVE_EXACT_KEYWORDS: &[&str] = &[
    "token",
    "code",
    "key",
    "sig",
    "signature",
    "secret",
    "auth",
    "password",
    "passwd",
    "reset",
    "verify",
    "invite",
    "magic",
    "oauth",
    "session",
    "jwt",
    "bearer",
    "apikey",
    "api_key",
    "access_token",
    "id_token",
];

const SENSITIVE_SUBSTRINGS: &[&str] = &[
    "token",
    "secret",
    "password",
    "passwd",
    "signature",
    "oauth",
    "session",
    "bearer",
    "apikey",
    "jwt",
    "magiclink",
    "resetpass",
    "verifyemail",
    "invitelink",
];

/// Extract a normalized lowercase ASCII host (without userinfo, port, or trailing dot).
#[must_use]
pub fn extract_host_lowercase(url: &HttpUrl) -> Option<String> {
    let raw = url.as_str();
    if raw.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return None;
    }
    // Use `url::Url` to normalize IDNA punycode and shorthand IPv4 literals (e.g. `127.1`).
    let parsed = url::Url::parse(raw).ok()?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return None;
    }
    let host = parsed.host_str()?;
    let trimmed = host.trim_end_matches('.');
    if trimmed.is_empty()
        || !trimmed.is_ascii()
        || trimmed
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

/// Parse an `https://` URL into normalized ASCII host, port, and RFC 3986 percent-encoded
/// path-and-query (without `#fragment`), rejecting non-`https`, userinfo `@`, empty/IPv6-literal
/// hosts, and port `0`.
#[must_use]
pub fn parse_https_url_parts(url: &HttpUrl) -> Option<HttpsUrlParts> {
    let raw = url.as_str();
    if raw.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return None;
    }
    let (_, rest) = raw.split_once("://")?;
    let raw_authority = rest.split(['/', '?', '#']).next()?;
    if raw_authority.is_empty() || raw_authority.contains('@') {
        return None;
    }

    let parsed = url::Url::parse(raw).ok()?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let port = parsed.port_or_known_default()?;
    if port == 0 {
        return None;
    }
    let host = parsed.host_str()?.trim_end_matches('.');
    if host.is_empty()
        || !host.is_ascii()
        || host.contains(['[', ']', ':'])
        || host.chars().any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return None;
    }

    let path = parsed.path();
    let path_and_query = match parsed.query() {
        Some(query) => format!("{path}?{query}"),
        None => path.to_owned(),
    };

    Some(HttpsUrlParts {
        host: host.to_ascii_lowercase(),
        port,
        path_and_query,
    })
}

/// Classify what level of remote preview fetching is permitted for a URL.
#[must_use]
pub fn classify_link_preview_scope(url: &HttpUrl) -> LinkPreviewScope {
    let raw = url.as_str();
    let Some((scheme, rest)) = raw.split_once("://") else {
        return LinkPreviewScope::Blocked;
    };
    if !scheme.eq_ignore_ascii_case("https") {
        return LinkPreviewScope::Blocked;
    }
    let Some(host) = extract_host_lowercase(url) else {
        return LinkPreviewScope::Blocked;
    };
    if is_blocked_host(&host) {
        return LinkPreviewScope::Blocked;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return LinkPreviewScope::HostFaviconOnly;
    }
    let path_and_query = &rest[authority.len()..];
    let without_fragment = path_and_query
        .split_once('#')
        .map_or(path_and_query, |(before, _)| before);
    let (path, query) = without_fragment
        .split_once('?')
        .map_or((without_fragment, ""), |(path, query)| (path, query));
    if has_sensitive_path(path) || has_sensitive_query(query) {
        return LinkPreviewScope::HostFaviconOnly;
    }
    LinkPreviewScope::FullPage
}

fn is_blocked_host(host: &str) -> bool {
    let unbracketed = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host);
    let blocked_tld = matches!(
        host.rsplit('.').next(),
        Some("localhost" | "local" | "internal" | "lan")
    );
    host.starts_with('[')
        || host.ends_with(']')
        || unbracketed.parse::<IpAddr>().is_ok()
        || blocked_tld
        || host.ends_with(".home.arpa")
        || !host.contains('.')
        || host.starts_with('.')
        || host.contains("..")
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_lossy(input: &str) -> String {
    let bytes = input.as_bytes();
    if !bytes.contains(&b'%') {
        return input.to_owned();
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(hi), Some(lo)) =
                (hex_nibble(bytes[index + 1]), hex_nibble(bytes[index + 2]))
        {
            out.push((hi << 4) | lo);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn has_sensitive_query(query: &str) -> bool {
    if query.is_empty() {
        return false;
    }
    for pair in query.split('&') {
        let key = pair.split_once('=').map_or(pair, |(key, _)| key);
        let decoded_key = percent_decode_lossy(key);
        if is_sensitive_identifier(&decoded_key) {
            return true;
        }
    }
    false
}

fn has_sensitive_path(path: &str) -> bool {
    for segment in path.split('/') {
        if segment.is_empty() {
            continue;
        }
        let decoded = percent_decode_lossy(segment);
        for part in decoded.split('/') {
            if !part.is_empty() && is_sensitive_identifier(part) {
                return true;
            }
        }
    }
    false
}

fn is_sensitive_identifier(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    if SENSITIVE_EXACT_KEYWORDS.contains(&lower.as_str()) {
        return true;
    }
    if SENSITIVE_SUBSTRINGS
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return true;
    }
    lower
        .split(['-', '_', '.'])
        .any(|part| SENSITIVE_EXACT_KEYWORDS.contains(&part))
}

/// Return `true` only for globally routable public IP addresses.
#[must_use]
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_ipv4(v4);
            }
            is_public_ipv6(v6)
        }
    }
}

fn is_public_ipv4(v4: Ipv4Addr) -> bool {
    let [a, b, c, _] = v4.octets();
    let unspecified = a == 0;
    let loopback = a == 127;
    let private = a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168);
    let cgnat = a == 100 && (64..=127).contains(&b);
    let link_local = a == 169 && b == 254;
    let ietf_protocol = a == 192 && b == 0 && c == 0;
    let documentation = (a == 192 && b == 0 && c == 2)
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113);
    let benchmarking = a == 198 && (b == 18 || b == 19);
    let multicast_or_reserved = a >= 224;
    !(unspecified
        || loopback
        || private
        || cgnat
        || link_local
        || ietf_protocol
        || documentation
        || benchmarking
        || multicast_or_reserved)
}

fn is_public_ipv6(v6: Ipv6Addr) -> bool {
    let s = v6.segments();
    // Allowlist strictly to Global Unicast `2000::/3`, rejecting NAT64, IPv4-compatible/translated,
    // ULA, link-local, deprecated site-local, discard, loopback, unspecified, and multicast.
    if (s[0] & 0xe000) != 0x2000 {
        return false;
    }
    let documentation = s[0] == 0x2001 && s[1] == 0x0db8;
    let benchmarking = s[0] == 0x2001 && s[1] == 0x0002 && s[2] == 0x0000;
    let teredo = s[0] == 0x2001 && s[1] == 0x0000;
    let orchid = s[0] == 0x2001 && (s[1] & 0xfff0) == 0x0010;
    let orchid_v2 = s[0] == 0x2001 && (s[1] & 0xfff0) == 0x0020;
    let six_to_four = s[0] == 0x2002;
    let rfc9637_doc = s[0] == 0x3fff && (s[1] & 0xf000) == 0x0000;
    !(documentation || benchmarking || teredo || orchid || orchid_v2 || six_to_four || rfc9637_doc)
}

/// Resolve a candidate URL against `base_url`, accepting only non-blocked `https://` URLs.
#[must_use]
pub fn resolve_https_url(base_url: &str, candidate: &str) -> Option<HttpUrl> {
    let candidate = candidate.trim();
    if candidate.is_empty() {
        return None;
    }
    let base = url::Url::parse(base_url.trim()).ok()?;
    let resolved = base.join(candidate).ok()?;
    if resolved.scheme() != "https" {
        return None;
    }
    let http_url = HttpUrl::parse(resolved.as_str()).ok()?;
    if classify_link_preview_scope(&http_url) == LinkPreviewScope::Blocked {
        return None;
    }
    Some(http_url)
}
