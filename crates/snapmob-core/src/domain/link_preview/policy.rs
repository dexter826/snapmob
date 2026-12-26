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

enum ParsedHost {
    Domain(String),
    Ipv4(Ipv4Addr),
    Ipv6(Ipv6Addr),
}

struct ParsedHttpUrl {
    url: url::Url,
    host: ParsedHost,
    has_userinfo: bool,
}

impl ParsedHttpUrl {
    fn parse(raw: &str) -> Option<Self> {
        if raw.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
            return None;
        }
        let url = url::Url::parse(raw).ok()?;
        if !matches!(url.scheme(), "https" | "http") {
            return None;
        }
        let host = match url.host()? {
            url::Host::Domain(domain) => ParsedHost::Domain(normalize_domain(domain)?),
            url::Host::Ipv4(v4) => ParsedHost::Ipv4(v4),
            url::Host::Ipv6(v6) => ParsedHost::Ipv6(v6),
        };
        let has_userinfo =
            !url.username().is_empty() || url.password().is_some() || authority_contains_at(raw);
        Some(Self {
            url,
            host,
            has_userinfo,
        })
    }

    fn host_lowercase(&self) -> String {
        match &self.host {
            ParsedHost::Domain(domain) => domain.clone(),
            ParsedHost::Ipv4(v4) => v4.to_string(),
            ParsedHost::Ipv6(v6) => format!("[{v6}]"),
        }
    }

    fn allowed_preview_domain(&self) -> Option<&str> {
        match &self.host {
            ParsedHost::Domain(domain) if !is_blocked_domain(domain) => Some(domain.as_str()),
            ParsedHost::Domain(_) | ParsedHost::Ipv4(_) | ParsedHost::Ipv6(_) => None,
        }
    }

    fn https_parts(&self) -> Option<HttpsUrlParts> {
        if self.url.scheme() != "https" || self.has_userinfo {
            return None;
        }
        let port = self.url.port_or_known_default()?;
        if port == 0 {
            return None;
        }
        let host = self.allowed_preview_domain()?.to_owned();
        let path = self.url.path();
        let path_and_query = match self.url.query() {
            Some(query) => format!("{path}?{query}"),
            None => path.to_owned(),
        };
        Some(HttpsUrlParts {
            host,
            port,
            path_and_query,
        })
    }

    fn preview_scope(&self) -> LinkPreviewScope {
        if self.url.scheme() != "https" {
            return LinkPreviewScope::Blocked;
        }
        if self
            .url
            .port_or_known_default()
            .is_none_or(|port| port == 0)
        {
            return LinkPreviewScope::Blocked;
        }
        if self.allowed_preview_domain().is_none() {
            return LinkPreviewScope::Blocked;
        }
        if self.has_userinfo {
            return LinkPreviewScope::HostFaviconOnly;
        }
        if has_sensitive_path(self.url.path()) || self.url.query().is_some_and(has_sensitive_query)
        {
            return LinkPreviewScope::HostFaviconOnly;
        }
        LinkPreviewScope::FullPage
    }
}

fn normalize_domain(raw: &str) -> Option<String> {
    let trimmed = raw.strip_suffix('.').unwrap_or(raw);
    if trimmed.is_empty()
        || !trimmed.is_ascii()
        || trimmed.starts_with('.')
        || trimmed.ends_with('.')
        || trimmed.contains("..")
        || trimmed.contains(['[', ']', ':'])
        || trimmed
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

fn strip_leading_scheme_relative(raw: &str) -> Option<&str> {
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && matches!(bytes[0], b'/' | b'\\') && matches!(bytes[1], b'/' | b'\\') {
        Some(raw[2..].trim_start_matches(['/', '\\']))
    } else {
        None
    }
}

fn authority_contains_at(raw: &str) -> bool {
    let rest = if let Some(after) = strip_leading_scheme_relative(raw) {
        after
    } else if let Some((scheme, after_colon)) = raw.split_once(':') {
        if scheme.is_empty()
            || !scheme
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
        {
            return false;
        }
        let trimmed = after_colon.trim_start_matches(['/', '\\']);
        if trimmed.len() == after_colon.len() {
            return false;
        }
        trimmed
    } else {
        return false;
    };
    let authority = rest.split(['/', '\\', '?', '#']).next().unwrap_or_default();
    authority.contains('@')
}

fn is_numeric_label(label: &str) -> bool {
    if label.is_empty() || label.bytes().all(|byte| byte.is_ascii_digit()) {
        return true;
    }
    label
        .strip_prefix("0x")
        .or_else(|| label.strip_prefix("0X"))
        .is_some_and(|hex| hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

pub(super) fn is_blocked_domain(domain: &str) -> bool {
    if !domain.contains('.')
        || domain == "home.arpa"
        || domain.ends_with(".home.arpa")
        || domain.parse::<IpAddr>().is_ok()
    {
        return true;
    }
    let Some(tld) = domain.rsplit('.').next() else {
        return true;
    };
    matches!(
        tld,
        "localhost" | "local" | "internal" | "lan" | "arpa" | "localdomain"
    ) || is_numeric_label(tld)
}

/// Extract a normalized lowercase ASCII host (without userinfo, port, or a single trailing dot).
#[must_use]
pub fn extract_host_lowercase(url: &HttpUrl) -> Option<String> {
    ParsedHttpUrl::parse(url.as_str()).map(|parsed| parsed.host_lowercase())
}

/// Parse an `https://` URL into normalized ASCII host, port, and RFC 3986 percent-encoded
/// path-and-query (without `#fragment`), rejecting non-`https`, userinfo `@`, IP literals,
/// malformed or blocked domains, and port `0`.
#[must_use]
pub fn parse_https_url_parts(url: &HttpUrl) -> Option<HttpsUrlParts> {
    ParsedHttpUrl::parse(url.as_str()).and_then(|parsed| parsed.https_parts())
}

/// Classify what level of remote preview fetching is permitted for a URL.
#[must_use]
pub fn classify_link_preview_scope(url: &HttpUrl) -> LinkPreviewScope {
    ParsedHttpUrl::parse(url.as_str())
        .map_or(LinkPreviewScope::Blocked, |parsed| parsed.preview_scope())
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_lossy(input: &str, plus_as_space: bool) -> String {
    let bytes = input.as_bytes();
    if !(bytes.contains(&b'%') || (plus_as_space && bytes.contains(&b'+'))) {
        return input.to_owned();
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if plus_as_space && bytes[index] == b'+' {
            out.push(b' ');
            index += 1;
            continue;
        }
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
    for pair in query.split(['&', ';']) {
        let key = pair.split_once('=').map_or(pair, |(key, _)| key);
        let decoded_key = percent_decode_lossy(key, true);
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
        let decoded = percent_decode_lossy(segment, false);
        for part in decoded.split('/') {
            if !part.is_empty() && is_sensitive_identifier(part) {
                return true;
            }
        }
    }
    false
}

fn is_sensitive_identifier(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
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
        .split(|ch: char| !ch.is_alphanumeric())
        .any(|part| !part.is_empty() && SENSITIVE_EXACT_KEYWORDS.contains(&part))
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

/// Resolve a candidate URL against `base_url`, accepting only non-blocked, credential-free
/// `https://` URLs with a valid non-zero port and allowed domain.
#[must_use]
pub fn resolve_https_url(base_url: &str, candidate: &str) -> Option<HttpUrl> {
    let candidate = candidate.trim();
    if candidate.is_empty()
        || candidate.chars().any(char::is_control)
        || authority_contains_at(candidate)
    {
        return None;
    }
    let mut base = url::Url::parse(base_url.trim()).ok()?;
    let _ = base.set_username("");
    let _ = base.set_password(None);
    let resolved = base.join(candidate).ok()?;
    if resolved.scheme() != "https" {
        return None;
    }
    let http_url = HttpUrl::parse(resolved.as_str()).ok()?;
    let parsed = ParsedHttpUrl::parse(http_url.as_str())?;
    if parsed.https_parts().is_none() || parsed.preview_scope() == LinkPreviewScope::Blocked {
        return None;
    }
    Some(http_url)
}
