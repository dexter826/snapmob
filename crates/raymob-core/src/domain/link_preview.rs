use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use super::{HttpUrl, RgbaImage};

const MAX_TITLE_CHARS: usize = 160;
const MAX_DESCRIPTION_CHARS: usize = 280;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkPreviewScope {
    FullPage,
    HostFaviconOnly,
    Blocked,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedLinkMeta {
    pub title: Option<String>,
    pub description: Option<String>,
    pub og_image_url: Option<String>,
    pub icon_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkPreviewData {
    pub host: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub og_image: Option<RgbaImage>,
    pub favicon: Option<RgbaImage>,
}

/// Extract a normalized lowercase ASCII host (without userinfo, port, or trailing dot).
#[must_use]
pub fn extract_host_lowercase(url: &HttpUrl) -> Option<String> {
    let raw = url.as_str();
    let (scheme, rest) = raw.split_once("://")?;
    if !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http")) {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty()
        || authority
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return None;
    }
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host_port)| host_port);
    if host_port.is_empty() {
        return None;
    }
    let raw_host = if host_port.starts_with('[') {
        let end = host_port.find(']')?;
        let remainder = &host_port[end + 1..];
        if !remainder.is_empty() {
            let port = remainder.strip_prefix(':')?;
            if !port.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
        }
        &host_port[..=end]
    } else if let Some((host, port)) = host_port.split_once(':') {
        if !port.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        host
    } else {
        host_port
    };
    if raw_host.is_empty() {
        return None;
    }
    // Use `url::Url` to normalize IDNA punycode and shorthand IPv4 literals (e.g. `127.1`).
    let parsed = url::Url::parse(raw).ok()?;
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

fn has_sensitive_query(query: &str) -> bool {
    if query.is_empty() {
        return false;
    }
    for pair in query.split('&') {
        let key = pair.split_once('=').map_or(pair, |(key, _)| key);
        if is_sensitive_identifier(key) {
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
        if is_sensitive_identifier(segment) {
            return true;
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
        || documentation
        || benchmarking
        || multicast_or_reserved)
}

fn is_public_ipv6(v6: Ipv6Addr) -> bool {
    let segments = v6.segments();
    let unique_local = (segments[0] & 0xfe00) == 0xfc00;
    let link_local = (segments[0] & 0xffc0) == 0xfe80;
    let documentation = segments[0] == 0x2001 && segments[1] == 0x0db8;
    !(v6.is_unspecified()
        || v6.is_loopback()
        || v6.is_multicast()
        || unique_local
        || link_local
        || documentation)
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

/// Scan an HTML document head for title, description, Open Graph image, and favicon URLs.
#[must_use]
pub fn parse_link_metadata(html: &str, base_url: &str) -> ParsedLinkMeta {
    let mut collector = MetaCollector::default();
    let bytes = html.as_bytes();
    let mut pos = 0;

    while pos < bytes.len() {
        let Some(rel_lt) = find_byte(bytes, b'<', pos) else {
            break;
        };
        let tag_start = rel_lt;
        if bytes[tag_start..].starts_with(b"<!--") {
            pos = find_subslice(bytes, b"-->", tag_start + 4).map_or(bytes.len(), |end| end + 3);
            continue;
        }
        let Some(tag_end) = find_tag_end(bytes, tag_start + 1) else {
            break;
        };
        let tag_body = html[tag_start + 1..tag_end].trim();
        pos = tag_end + 1;

        if tag_body.is_empty() || tag_body.starts_with(['!', '?']) {
            continue;
        }
        if let Some(closing) = tag_body.strip_prefix('/') {
            let name = closing.trim_start();
            if tag_name_eq(name, "head") {
                break;
            }
            continue;
        }

        let (tag_name, attrs_str) = split_tag_name(tag_body);
        if tag_name.eq_ignore_ascii_case("body") {
            break;
        }
        if tag_name.eq_ignore_ascii_case("script") {
            pos = skip_raw_element(html, pos, "</script");
            continue;
        }
        if tag_name.eq_ignore_ascii_case("style") {
            pos = skip_raw_element(html, pos, "</style");
            continue;
        }
        if tag_name.eq_ignore_ascii_case("title") {
            let close_start = find_ascii_case_insensitive(html, pos, "</title");
            let end = close_start.unwrap_or(bytes.len());
            if collector.html_title.is_none() {
                collector.html_title = normalize_text(&html[pos..end], MAX_TITLE_CHARS);
            }
            pos = close_start
                .and_then(|close| find_byte(bytes, b'>', close + 7).map(|gt| gt + 1))
                .unwrap_or(bytes.len());
            continue;
        }
        if tag_name.eq_ignore_ascii_case("meta") {
            collector.handle_meta(attrs_str, base_url);
        } else if tag_name.eq_ignore_ascii_case("link") {
            collector.handle_link(attrs_str, base_url);
        }
    }

    collector.finish()
}

#[derive(Default)]
struct MetaCollector {
    og_title: Option<String>,
    twitter_title: Option<String>,
    html_title: Option<String>,
    og_description: Option<String>,
    twitter_description: Option<String>,
    meta_description: Option<String>,
    og_image_url: Option<String>,
    twitter_image_url: Option<String>,
    standard_icon: Option<String>,
    apple_icon: Option<String>,
    fallback_icon: Option<String>,
}

impl MetaCollector {
    fn handle_meta(&mut self, attrs_str: &str, base_url: &str) {
        let mut key: Option<String> = None;
        let mut content: Option<String> = None;
        for (name, value) in parse_attributes(attrs_str) {
            if name.eq_ignore_ascii_case("property") || name.eq_ignore_ascii_case("name") {
                if key.is_none() || name.eq_ignore_ascii_case("property") {
                    key = Some(value.trim().to_ascii_lowercase());
                }
            } else if name.eq_ignore_ascii_case("content") {
                content = Some(value);
            }
        }
        let (Some(key), Some(raw_content)) = (key, content) else {
            return;
        };
        match key.as_str() {
            "og:title" if self.og_title.is_none() => {
                self.og_title = normalize_text(&raw_content, MAX_TITLE_CHARS);
            }
            "twitter:title" if self.twitter_title.is_none() => {
                self.twitter_title = normalize_text(&raw_content, MAX_TITLE_CHARS);
            }
            "og:description" if self.og_description.is_none() => {
                self.og_description = normalize_text(&raw_content, MAX_DESCRIPTION_CHARS);
            }
            "twitter:description" if self.twitter_description.is_none() => {
                self.twitter_description = normalize_text(&raw_content, MAX_DESCRIPTION_CHARS);
            }
            "description" if self.meta_description.is_none() => {
                self.meta_description = normalize_text(&raw_content, MAX_DESCRIPTION_CHARS);
            }
            "og:image" | "og:image:secure_url" if self.og_image_url.is_none() => {
                let decoded = decode_html_entities(&raw_content);
                if let Some(resolved) = resolve_https_url(base_url, &decoded) {
                    self.og_image_url = Some(resolved.as_str().to_owned());
                }
            }
            "twitter:image" | "twitter:image:src" if self.twitter_image_url.is_none() => {
                let decoded = decode_html_entities(&raw_content);
                if let Some(resolved) = resolve_https_url(base_url, &decoded) {
                    self.twitter_image_url = Some(resolved.as_str().to_owned());
                }
            }
            _ => {}
        }
    }

    fn handle_link(&mut self, attrs_str: &str, base_url: &str) {
        let mut rel: Option<String> = None;
        let mut href: Option<String> = None;
        let mut mime_type: Option<String> = None;
        for (name, value) in parse_attributes(attrs_str) {
            if name.eq_ignore_ascii_case("rel") {
                rel = Some(value);
            } else if name.eq_ignore_ascii_case("href") {
                href = Some(value);
            } else if name.eq_ignore_ascii_case("type") {
                mime_type = Some(value);
            }
        }
        let (Some(rel), Some(raw_href)) = (rel, href) else {
            return;
        };
        let mut is_standard = false;
        let mut is_apple = false;
        for token in rel.split_ascii_whitespace() {
            if token.eq_ignore_ascii_case("icon") {
                is_standard = true;
            } else if token.eq_ignore_ascii_case("apple-touch-icon")
                || token.eq_ignore_ascii_case("apple-touch-icon-precomposed")
            {
                is_apple = true;
            }
        }
        if !is_standard && !is_apple {
            return;
        }
        let decoded_href = decode_html_entities(&raw_href);
        let Some(resolved) = resolve_https_url(base_url, &decoded_href) else {
            return;
        };
        let url_str = resolved.as_str().to_owned();
        let is_svg = mime_type
            .as_deref()
            .is_some_and(|mime| mime.to_ascii_lowercase().contains("svg"))
            || url_str
                .split(['?', '#'])
                .next()
                .is_some_and(|path| path.to_ascii_lowercase().ends_with(".svg"));
        if is_svg {
            if self.fallback_icon.is_none() {
                self.fallback_icon = Some(url_str);
            }
            return;
        }
        if is_standard && self.standard_icon.is_none() {
            self.standard_icon = Some(url_str);
        } else if is_apple && self.apple_icon.is_none() {
            self.apple_icon = Some(url_str);
        }
    }

    fn finish(self) -> ParsedLinkMeta {
        ParsedLinkMeta {
            title: self.og_title.or(self.twitter_title).or(self.html_title),
            description: self
                .og_description
                .or(self.twitter_description)
                .or(self.meta_description),
            og_image_url: self.og_image_url.or(self.twitter_image_url),
            icon_url: self
                .standard_icon
                .or(self.apple_icon)
                .or(self.fallback_icon),
        }
    }
}

fn find_byte(bytes: &[u8], needle: u8, start: usize) -> Option<usize> {
    bytes[start..]
        .iter()
        .position(|&byte| byte == needle)
        .map(|offset| start + offset)
}

fn find_subslice(haystack: &[u8], needle: &[u8], start: usize) -> Option<usize> {
    if needle.is_empty() || start + needle.len() > haystack.len() {
        return None;
    }
    haystack[start..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| start + offset)
}

fn find_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (offset, &byte) in bytes[start..].iter().enumerate() {
        match quote {
            Some(q) if byte == q => quote = None,
            None if byte == b'"' || byte == b'\'' => quote = Some(byte),
            None if byte == b'>' => return Some(start + offset),
            Some(_) | None => {}
        }
    }
    None
}

fn find_ascii_case_insensitive(haystack: &str, start: usize, needle_lower: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() || start + n.len() > h.len() {
        return None;
    }
    for index in start..=h.len() - n.len() {
        if h[index..index + n.len()]
            .iter()
            .zip(n)
            .all(|(a, b)| a.to_ascii_lowercase() == *b)
        {
            return Some(index);
        }
    }
    None
}

fn skip_raw_element(html: &str, start: usize, closing_tag_lower: &str) -> usize {
    let bytes = html.as_bytes();
    find_ascii_case_insensitive(html, start, closing_tag_lower)
        .and_then(|close| find_byte(bytes, b'>', close + closing_tag_lower.len()).map(|gt| gt + 1))
        .unwrap_or(bytes.len())
}

fn split_tag_name(tag_body: &str) -> (&str, &str) {
    let end = tag_body
        .find(|ch: char| ch.is_ascii_whitespace() || ch == '/')
        .unwrap_or(tag_body.len());
    (&tag_body[..end], &tag_body[end..])
}

fn tag_name_eq(closing_tail: &str, expected: &str) -> bool {
    let (name, _) = split_tag_name(closing_tail);
    name.eq_ignore_ascii_case(expected)
}

fn parse_attributes(input: &str) -> Vec<(&str, String)> {
    let bytes = input.as_bytes();
    let mut attrs = Vec::new();
    let mut pos = 0;

    while pos < bytes.len() {
        while pos < bytes.len() && (bytes[pos].is_ascii_whitespace() || bytes[pos] == b'/') {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let name_start = pos;
        while pos < bytes.len()
            && !bytes[pos].is_ascii_whitespace()
            && bytes[pos] != b'='
            && bytes[pos] != b'/'
        {
            pos += 1;
        }
        let name = &input[name_start..pos];
        if name.is_empty() {
            pos += 1;
            continue;
        }
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() || bytes[pos] != b'=' {
            attrs.push((name, String::new()));
            continue;
        }
        pos += 1; // skip '='
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            attrs.push((name, String::new()));
            break;
        }
        let value = if bytes[pos] == b'"' || bytes[pos] == b'\'' {
            let quote = bytes[pos];
            pos += 1;
            let val_start = pos;
            let val_end = find_byte(bytes, quote, pos).unwrap_or(bytes.len());
            pos = if val_end < bytes.len() {
                val_end + 1
            } else {
                bytes.len()
            };
            &input[val_start..val_end]
        } else {
            let val_start = pos;
            while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            &input[val_start..pos]
        };
        attrs.push((name, value.to_owned()));
    }
    attrs
}

fn decode_html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        if let Some(semi) = after_amp.find(';') {
            let entity = &after_amp[..semi];
            if let Some(decoded) = decode_entity(entity) {
                out.push(decoded);
                rest = &after_amp[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

fn decode_entity(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "nbsp" => Some(' '),
        _ => {
            let num = entity.strip_prefix('#')?;
            let code = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                num.parse::<u32>().ok()?
            };
            let ch = char::from_u32(code)?;
            (!ch.is_control()).then_some(ch)
        }
    }
}

fn normalize_text(raw: &str, max_chars: usize) -> Option<String> {
    let decoded = decode_html_entities(raw);
    let mut out = String::new();
    let mut count = 0;
    let mut pending_space = false;
    for ch in decoded.chars() {
        if ch.is_whitespace() {
            if count > 0 {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if count + 1 >= max_chars {
                break;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count >= max_chars {
            break;
        }
        out.push(ch);
        count += 1;
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;
    use std::str::FromStr;

    use super::*;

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
            "https://nas.home.arpa/",
            "https://intranet/dashboard",
            "https://127.0.0.1/secret",
            "https://127.1/secret",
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
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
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
            "ff02::1",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "2001:db8::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::ffff:169.254.169.254",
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
        ] {
            assert_eq!(
                resolve_https_url(base, rejected),
                None,
                "expected None for {rejected:?}"
            );
        }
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
}
