use crate::domain::{HttpUrl, extract_host_lowercase};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LatestRelease {
    pub version_text: String,
    pub html_url: HttpUrl,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    UpToDate,
    Available(LatestRelease),
    Failed,
}

/// Parses a `v<x>.<y>.<z>` release tag (leading `v` optional) into numeric
/// segments. Returns `None` for any other shape, including prerelease
/// suffixes and non-numeric segments.
#[must_use]
pub fn parse_version_tag(tag: &str) -> Option<(u32, u32, u32)> {
    let text = tag.trim();
    let text = text
        .strip_prefix('v')
        .or_else(|| text.strip_prefix('V'))
        .unwrap_or(text);
    let mut segments = text.split('.');
    let major = parse_segment(segments.next()?)?;
    let minor = parse_segment(segments.next()?)?;
    let patch = parse_segment(segments.next()?)?;
    if segments.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn parse_segment(segment: &str) -> Option<u32> {
    if segment.is_empty() || !segment.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    segment.parse().ok()
}

/// Parses a GitHub latest-release JSON body and compares its `tag_name`
/// against `current_version`. Any malformed input, missing field, or
/// non-GitHub `html_url` host yields [`UpdateCheckOutcome::Failed`].
#[must_use]
pub fn parse_latest_release_json(body: &str, current_version: &str) -> UpdateCheckOutcome {
    parse_latest_release_json_inner(body, current_version).unwrap_or(UpdateCheckOutcome::Failed)
}

fn parse_latest_release_json_inner(
    body: &str,
    current_version: &str,
) -> Option<UpdateCheckOutcome> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let tag = value.get("tag_name")?.as_str()?;
    let url_text = value.get("html_url")?.as_str()?;
    let tag_version = parse_version_tag(tag)?;
    let current = parse_version_tag(current_version)?;
    let html_url = HttpUrl::parse(url_text).ok()?;
    if extract_host_lowercase(&html_url).as_deref() != Some("github.com") {
        return None;
    }
    if tag_version > current {
        let (major, minor, patch) = tag_version;
        Some(UpdateCheckOutcome::Available(LatestRelease {
            version_text: format!("{major}.{minor}.{patch}"),
            html_url,
        }))
    } else {
        Some(UpdateCheckOutcome::UpToDate)
    }
}
