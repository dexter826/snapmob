use crate::{domain::HttpUrl, ports::UpdateFetchError};

const RELEASE_PAGE: &str = "https://github.com/dexter826/snapmob/releases/tag/";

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
    RateLimited,
    ReleaseUnavailable,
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
    if segment.is_empty()
        || (segment.len() > 1 && segment.starts_with('0'))
        || !segment.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    segment.parse().ok()
}

/// Parses a GitHub latest-release JSON body and compares its `tag_name`
/// against `current_version`. Any malformed input, missing field, or
/// mismatched release URL yields [`UpdateCheckOutcome::Failed`].
#[must_use]
pub fn parse_latest_release_json(body: &str, current_version: &str) -> UpdateCheckOutcome {
    parse_latest_release_json_inner(body, current_version).unwrap_or(UpdateCheckOutcome::Failed)
}

fn parse_latest_release_json_inner(
    body: &str,
    current_version: &str,
) -> Option<UpdateCheckOutcome> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    if value
        .get("draft")
        .is_some_and(|field| field.as_bool() != Some(false))
        || value
            .get("prerelease")
            .is_some_and(|field| field.as_bool() != Some(false))
    {
        return None;
    }
    let tag = value.get("tag_name")?.as_str()?;
    let url_text = value.get("html_url")?.as_str()?;
    let tag_version = parse_version_tag(tag.strip_prefix('v')?)?;
    let (major, minor, patch) = tag_version;
    let version_text = format!("{major}.{minor}.{patch}");
    if tag != format!("v{version_text}") || url_text != format!("{RELEASE_PAGE}{tag}") {
        return None;
    }
    let current = parse_version_tag(current_version)?;
    if tag_version > current {
        Some(UpdateCheckOutcome::Available(LatestRelease {
            version_text,
            html_url: HttpUrl::parse(url_text).ok()?,
        }))
    } else {
        Some(UpdateCheckOutcome::UpToDate)
    }
}

/// Maps a release fetch result into a domain [`UpdateCheckOutcome`].
#[must_use]
pub fn resolve_update_check(
    fetch: Result<String, UpdateFetchError>,
    current_version: &str,
) -> UpdateCheckOutcome {
    match fetch {
        Ok(body) => parse_latest_release_json(&body, current_version),
        Err(UpdateFetchError::RateLimited) => UpdateCheckOutcome::RateLimited,
        Err(UpdateFetchError::HttpStatus(404)) => UpdateCheckOutcome::ReleaseUnavailable,
        Err(
            UpdateFetchError::Cancelled
            | UpdateFetchError::TimedOut
            | UpdateFetchError::Transport
            | UpdateFetchError::HttpStatus(_)
            | UpdateFetchError::InvalidResponse,
        ) => UpdateCheckOutcome::Failed,
    }
}

/// Restores a previously confirmed release only if it is still newer.
#[must_use]
pub fn cached_update_release(version: &str, current_version: &str) -> Option<LatestRelease> {
    let (major, minor, patch) = parse_version_tag(version)?;
    let version_text = format!("{major}.{minor}.{patch}");
    if version != version_text || (major, minor, patch) <= parse_version_tag(current_version)? {
        return None;
    }
    Some(LatestRelease {
        html_url: HttpUrl::parse(&format!("{RELEASE_PAGE}v{version_text}")).ok()?,
        version_text,
    })
}
