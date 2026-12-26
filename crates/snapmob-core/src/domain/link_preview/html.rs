use super::{ParsedLinkMeta, resolve_https_url};

const MAX_TITLE_CHARS: usize = 160;
const MAX_DESCRIPTION_CHARS: usize = 280;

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

#[derive(Clone, Copy)]
enum TagScanState {
    TagName,
    BeforeAttrName,
    AttrName,
    AfterAttrName,
    BeforeAttrValue,
    QuotedValue(u8),
    UnquotedValue,
}

fn find_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut state = TagScanState::TagName;
    for (offset, &byte) in bytes[start..].iter().enumerate() {
        match state {
            TagScanState::QuotedValue(quote) => {
                if byte == quote {
                    state = TagScanState::BeforeAttrName;
                }
            }
            _ if byte == b'>' => return Some(start + offset),
            TagScanState::TagName => {
                if byte.is_ascii_whitespace() || byte == b'/' {
                    state = TagScanState::BeforeAttrName;
                }
            }
            TagScanState::BeforeAttrName => {
                if !byte.is_ascii_whitespace() && byte != b'/' {
                    state = TagScanState::AttrName;
                }
            }
            TagScanState::AttrName => {
                if byte == b'=' {
                    state = TagScanState::BeforeAttrValue;
                } else if byte.is_ascii_whitespace() {
                    state = TagScanState::AfterAttrName;
                } else if byte == b'/' {
                    state = TagScanState::BeforeAttrName;
                }
            }
            TagScanState::AfterAttrName => {
                if byte == b'=' {
                    state = TagScanState::BeforeAttrValue;
                } else if byte == b'/' {
                    state = TagScanState::BeforeAttrName;
                } else if !byte.is_ascii_whitespace() {
                    state = TagScanState::AttrName;
                }
            }
            TagScanState::BeforeAttrValue => {
                if byte == b'"' || byte == b'\'' {
                    state = TagScanState::QuotedValue(byte);
                } else if !byte.is_ascii_whitespace() {
                    state = TagScanState::UnquotedValue;
                }
            }
            TagScanState::UnquotedValue => {
                if byte.is_ascii_whitespace() {
                    state = TagScanState::BeforeAttrName;
                }
            }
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

pub(super) fn decode_html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        if let Some(semi) = after_amp
            .as_bytes()
            .iter()
            .take(16)
            .position(|&byte| byte == b';')
        {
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

fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}' | '\u{200E}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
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
        if ch.is_control() || is_bidi_control(ch) {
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
