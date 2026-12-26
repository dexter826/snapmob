use snapmob_core::ports::UpdateFetchError;
use snapmob_core::services::{
    LatestRelease, UpdateCheckOutcome, cached_update_release, parse_latest_release_json,
    parse_version_tag, resolve_update_check,
};

fn release_json(tag: &str, html_url: &str) -> String {
    format!(r#"{{"tag_name":"{tag}","html_url":"{html_url}"}}"#)
}

#[test]
fn cached_release_is_only_restored_while_newer_than_the_installed_version() {
    let release = cached_update_release("0.2.0", "0.1.0").unwrap();
    assert_eq!(release.html_url.as_str(), RELEASE_URL);
    assert!(cached_update_release("0.2.0", "0.2.0").is_none());
    assert!(cached_update_release("0.2.0", "0.3.0").is_none());
    assert!(cached_update_release("0.2.0/anything", "0.1.0").is_none());
}

const RELEASE_URL: &str = "https://github.com/dexter826/snapmob/releases/tag/v0.2.0";

#[test]
fn parse_version_tag_accepts_valid_tags() {
    assert_eq!(parse_version_tag("v1.2.3"), Some((1, 2, 3)));
    assert_eq!(parse_version_tag("1.2.3"), Some((1, 2, 3)));
    assert_eq!(parse_version_tag("  v0.10.0 "), Some((0, 10, 0)));
    assert_eq!(parse_version_tag("V2.0.0"), Some((2, 0, 0)));
}

#[test]
fn parse_version_tag_rejects_malformed_tags() {
    assert_eq!(parse_version_tag("v1.2"), None);
    assert_eq!(parse_version_tag("v1.2.3.4"), None);
    assert_eq!(parse_version_tag("v1.2.x"), None);
    assert_eq!(parse_version_tag("v1.2.3-alpha"), None);
    assert_eq!(parse_version_tag(""), None);
    assert_eq!(parse_version_tag("v"), None);
    assert_eq!(parse_version_tag("v1..3"), None);
    assert_eq!(parse_version_tag("v01.2.3"), None);
    assert_eq!(parse_version_tag("v1.02.3"), None);
    assert_eq!(parse_version_tag("v1.2.03"), None);
    assert_eq!(parse_version_tag("v00.1.0"), None);
    assert_eq!(parse_version_tag("01.0.0"), None);
    assert_eq!(parse_version_tag("v99999999999999999999.0.0"), None);
}

#[test]
fn newer_tag_reports_available() {
    let body = release_json("v0.2.0", RELEASE_URL);
    match parse_latest_release_json(&body, "0.1.0") {
        UpdateCheckOutcome::Available(LatestRelease {
            version_text,
            html_url,
        }) => {
            assert_eq!(version_text, "0.2.0");
            assert_eq!(html_url.as_str(), RELEASE_URL);
        }
        other => panic!("expected Available, got {other:?}"),
    }
}

#[test]
fn equal_or_older_tag_reports_up_to_date() {
    let body = release_json("v0.2.0", RELEASE_URL);
    assert_eq!(
        parse_latest_release_json(&body, "0.2.0"),
        UpdateCheckOutcome::UpToDate
    );
    assert_eq!(
        parse_latest_release_json(&body, "0.3.0"),
        UpdateCheckOutcome::UpToDate
    );
}

#[test]
fn rate_limit_body_reports_failed() {
    assert_eq!(
        parse_latest_release_json(r#"{"message":"API rate limit exceeded"}"#, "0.1.0"),
        UpdateCheckOutcome::Failed
    );
}

#[test]
fn malformed_bodies_report_failed() {
    assert_eq!(
        parse_latest_release_json("", "0.1.0"),
        UpdateCheckOutcome::Failed
    );
    assert_eq!(
        parse_latest_release_json("[]", "0.1.0"),
        UpdateCheckOutcome::Failed
    );
    assert_eq!(
        parse_latest_release_json(&release_json("", RELEASE_URL), "0.1.0"),
        UpdateCheckOutcome::Failed
    );
    assert_eq!(
        parse_latest_release_json(r#"{"tag_name":"v0.2.0"}"#, "0.1.0"),
        UpdateCheckOutcome::Failed
    );
    assert_eq!(
        parse_latest_release_json(&release_json("v0.2.x", RELEASE_URL), "0.1.0"),
        UpdateCheckOutcome::Failed
    );
    assert_eq!(
        parse_latest_release_json(&release_json("v9.9.9", RELEASE_URL), "not-a-version"),
        UpdateCheckOutcome::Failed
    );
}

#[test]
fn non_github_html_url_reports_failed() {
    for url in [
        "https://evil.example.com/x",
        "https://github.com.evil.example.com/x",
        "https://www.github.com/x",
        "https://github.com@evil.example.com/x",
        "http://github.com/dexter826/snapmob/releases/tag/v0.2.0",
        "https://github.com/another-owner/snapmob/releases/tag/v0.2.0",
        "https://github.com/dexter826/snapmob/releases/tag/v0.3.0",
        "not a url",
    ] {
        assert_eq!(
            parse_latest_release_json(&release_json("v0.2.0", url), "0.1.0"),
            UpdateCheckOutcome::Failed,
            "url: {url}"
        );
    }
}

#[test]
fn draft_and_prerelease_flags_are_rejected() {
    for body in [
        format!(
            r#"{{"tag_name":"v0.2.0","html_url":"{RELEASE_URL}","draft":true,"prerelease":false}}"#
        ),
        format!(
            r#"{{"tag_name":"v0.2.0","html_url":"{RELEASE_URL}","draft":false,"prerelease":true}}"#
        ),
        format!(r#"{{"tag_name":"v0.2.0","html_url":"{RELEASE_URL}","draft":"false"}}"#),
        format!(r#"{{"tag_name":"v0.2.0","html_url":"{RELEASE_URL}","prerelease":null}}"#),
    ] {
        assert_eq!(
            parse_latest_release_json(&body, "0.1.0"),
            UpdateCheckOutcome::Failed,
            "body: {body}"
        );
    }

    let stable = format!(
        r#"{{"tag_name":"v0.2.0","html_url":"{RELEASE_URL}","draft":false,"prerelease":false}}"#
    );
    assert!(matches!(
        parse_latest_release_json(&stable, "0.1.0"),
        UpdateCheckOutcome::Available(_)
    ));
}

#[test]
fn resolve_update_check_maps_ok_and_every_fetch_error_variant() {
    let body = release_json("v0.2.0", RELEASE_URL);
    assert!(matches!(
        resolve_update_check(Ok(body.clone()), "0.1.0"),
        UpdateCheckOutcome::Available(LatestRelease { ref version_text, .. })
            if version_text == "0.2.0"
    ));
    assert_eq!(
        resolve_update_check(Ok(body), "0.2.0"),
        UpdateCheckOutcome::UpToDate
    );
    assert_eq!(
        resolve_update_check(Ok("not-json".to_owned()), "0.1.0"),
        UpdateCheckOutcome::Failed
    );
    assert_eq!(
        resolve_update_check(Err(UpdateFetchError::RateLimited), "0.1.0"),
        UpdateCheckOutcome::RateLimited
    );
    assert_eq!(
        resolve_update_check(Err(UpdateFetchError::HttpStatus(404)), "0.1.0"),
        UpdateCheckOutcome::ReleaseUnavailable
    );
    for failed in [
        UpdateFetchError::Cancelled,
        UpdateFetchError::TimedOut,
        UpdateFetchError::Transport,
        UpdateFetchError::HttpStatus(403),
        UpdateFetchError::HttpStatus(500),
        UpdateFetchError::HttpStatus(503),
        UpdateFetchError::InvalidResponse,
    ] {
        assert_eq!(
            resolve_update_check(Err(failed), "0.1.0"),
            UpdateCheckOutcome::Failed,
            "error={failed:?}"
        );
    }
}
