use std::sync::Arc;

use chrono::{Datelike, Local, TimeZone, Timelike};
use gpui::{
    FontWeight, IntoElement, ObjectFit, ParentElement, RenderImage, Styled, StyledImage, div, img,
    prelude::*, px,
};
use snapmob_core::domain::{ClipItem, ClipPayload, ContentType, extract_host_lowercase};

use crate::ui::theme::ThemePalette;

const ENGLISH_MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

#[must_use]
pub fn format_relative_timestamp(timestamp_ms: i64) -> String {
    let now_ms = chrono::Utc::now().timestamp_millis();
    format_relative_timestamp_in_zone(timestamp_ms, now_ms, &Local)
}

#[must_use]
pub fn format_relative_timestamp_in_zone<Tz: TimeZone>(
    timestamp_ms: i64,
    now_ms: i64,
    tz: &Tz,
) -> String {
    let Some(target) = tz.timestamp_millis_opt(timestamp_ms).single() else {
        return "Unknown".to_owned();
    };
    let Some(now) = tz.timestamp_millis_opt(now_ms).single() else {
        return format!(
            "{} {:02} at {:02}:{:02}",
            month_abbrev(target.month()),
            target.day(),
            target.hour(),
            target.minute()
        );
    };

    let target_date = target.date_naive();
    let today = now.date_naive();
    let hour = target.hour();
    let minute = target.minute();

    if target_date == today {
        format!("Today at {hour:02}:{minute:02}")
    } else if today.pred_opt() == Some(target_date) {
        format!("Yesterday at {hour:02}:{minute:02}")
    } else {
        format!(
            "{} {:02} at {hour:02}:{minute:02}",
            month_abbrev(target.month()),
            target.day()
        )
    }
}

const fn month_abbrev(month_1_based: u32) -> &'static str {
    let idx = month_1_based.saturating_sub(1) as usize;
    if idx < ENGLISH_MONTHS.len() {
        ENGLISH_MONTHS[idx]
    } else {
        "Jan"
    }
}

#[must_use]
pub fn format_byte_size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;

    if bytes >= MIB {
        #[allow(clippy::cast_precision_loss)]
        let mib = bytes as f64 / MIB as f64;
        format!("{mib:.1} MB")
    } else if bytes >= KIB {
        let kib = bytes.div_ceil(KIB);
        format!("{kib} KB")
    } else {
        format!("{bytes} B")
    }
}

#[must_use]
const fn content_type_label(content_type: ContentType) -> &'static str {
    match content_type {
        ContentType::Text => "Text",
        ContentType::Link => "Link",
        ContentType::Email => "Email",
        ContentType::Color => "Color",
        ContentType::Image => "Image",
        ContentType::File => "File",
    }
}

pub fn render_metadata_pane(
    item: Option<&ClipItem>,
    source_icon: Option<&Arc<RenderImage>>,
    palette: &ThemePalette,
) -> impl IntoElement {
    let Some(item) = item else {
        return div().h(px(152.0)).w_full().bg(palette.surface_elevated);
    };

    let mut rows = div()
        .w_full()
        .px_4()
        .py(px(10.0))
        .bg(palette.surface_elevated)
        .flex()
        .flex_col()
        .gap(px(5.0));

    // Row 1: Copied From (with real 32x32 app icon rendered at 16x16)
    rows = rows.child(render_copied_from_row(item, source_icon, palette));

    // Row 2: Content Type
    rows = rows.child(metadata_kv_row(
        "Content Type",
        content_type_label(item.content_type()),
        false,
        palette,
    ));

    // Row 3: Type-specific details
    if let Some((label, value)) = type_specific_row(&item.payload) {
        rows = rows.child(metadata_kv_row(
            label,
            value,
            type_specific_uses_mono(&item.payload),
            palette,
        ));
    }

    // Row 4: Times Copied
    rows = rows.child(metadata_kv_row(
        "Times Copied",
        item.times_copied.to_string(),
        true,
        palette,
    ));

    // Row 5 & 6: Last Copied & First Copied
    rows = rows.child(metadata_kv_row(
        "Last Copied",
        format_relative_timestamp(item.last_copied_at),
        true,
        palette,
    ));
    rows = rows.child(metadata_kv_row(
        "First Copied",
        format_relative_timestamp(item.first_copied_at),
        true,
        palette,
    ));

    rows
}

fn render_copied_from_row(
    item: &ClipItem,
    source_icon: Option<&Arc<RenderImage>>,
    palette: &ThemePalette,
) -> impl IntoElement {
    div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .text_size(px(11.5))
                .text_color(palette.text_muted)
                .child("Copied From"),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .min_w_0()
                .when_some(source_icon.cloned(), |el, icon| {
                    el.child(
                        img(icon)
                            .w(px(16.0))
                            .h(px(16.0))
                            .rounded(px(3.0))
                            .object_fit(ObjectFit::Contain),
                    )
                })
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(item.source_app.display_name.clone()),
                ),
        )
}

fn type_specific_row(payload: &ClipPayload) -> Option<(&'static str, String)> {
    match payload {
        ClipPayload::Text {
            char_count,
            word_count,
            ..
        } => Some(("Characters", format!("{char_count} · {word_count} words"))),
        ClipPayload::Image {
            width,
            height,
            byte_size,
            ..
        } => Some((
            "Dimensions",
            format!("{width} × {height} ({})", format_byte_size(*byte_size)),
        )),
        ClipPayload::File { paths, .. } => {
            let label = if paths.len() == 1 {
                "1 file".to_owned()
            } else {
                format!("{} files", paths.len())
            };
            Some(("Files", label))
        }
        ClipPayload::Color(color) => Some(("Color", color.raw().trim().to_owned())),
        ClipPayload::Link { url } => extract_host_lowercase(url).map(|host| ("Domain", host)),
        ClipPayload::Email { address } => address
            .as_str()
            .split_once('@')
            .map(|(_, domain)| ("Domain", domain.to_owned())),
    }
}

const fn type_specific_uses_mono(payload: &ClipPayload) -> bool {
    matches!(
        payload,
        ClipPayload::Text { .. }
            | ClipPayload::Image { .. }
            | ClipPayload::File { .. }
            | ClipPayload::Color(_)
    )
}

fn metadata_kv_row(
    label: &'static str,
    value: impl IntoElement,
    use_mono: bool,
    palette: &ThemePalette,
) -> impl IntoElement {
    div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(11.5))
                .text_color(palette.text_muted)
                .child(label),
        )
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .when(use_mono, |el| el.font_family(palette.mono_font))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_secondary)
                .child(value),
        )
}

#[cfg(test)]
mod tests {
    use chrono::{FixedOffset, TimeZone};

    use super::{format_byte_size, format_relative_timestamp_in_zone};

    #[test]
    fn test_relative_timestamp_english_format() {
        let tz = FixedOffset::east_opt(7 * 3600).expect("UTC+7");
        let now = tz
            .with_ymd_and_hms(2026, 12, 20, 23, 0, 0)
            .single()
            .expect("valid datetime")
            .timestamp_millis();
        let today = tz
            .with_ymd_and_hms(2026, 12, 20, 22, 45, 0)
            .single()
            .expect("valid datetime")
            .timestamp_millis();
        let yesterday = tz
            .with_ymd_and_hms(2026, 12, 19, 9, 5, 0)
            .single()
            .expect("valid datetime")
            .timestamp_millis();
        let earlier = tz
            .with_ymd_and_hms(2026, 12, 5, 8, 3, 0)
            .single()
            .expect("valid datetime")
            .timestamp_millis();

        assert_eq!(
            format_relative_timestamp_in_zone(today, now, &tz),
            "Today at 22:45"
        );
        assert_eq!(
            format_relative_timestamp_in_zone(yesterday, now, &tz),
            "Yesterday at 09:05"
        );
        assert_eq!(
            format_relative_timestamp_in_zone(earlier, now, &tz),
            "Dec 05 at 08:03"
        );
        assert_eq!(format_byte_size(412 * 1024), "412 KB");
        assert_eq!(format_byte_size(2 * 1024 * 1024), "2.0 MB");
    }

    #[test]
    fn test_link_domain_extraction_strips_path_query_and_fragment() {
        use snapmob_core::domain::{ClipPayload, HttpUrl};

        use super::type_specific_row;

        for raw in [
            "https://example.com",
            "https://example.com/docs/guide?ref=1#top",
            "https://example.com?ref=1",
            "https://example.com#section",
        ] {
            let payload = ClipPayload::Link {
                url: HttpUrl::parse(raw).expect("valid http url"),
            };
            assert_eq!(
                type_specific_row(&payload),
                Some(("Domain", "example.com".to_owned())),
                "unexpected domain extracted from {raw}"
            );
        }
    }

    #[test]
    fn test_link_domain_extraction_sanitizes_userinfo_port_trailing_dot_and_idn() {
        use snapmob_core::domain::{ClipPayload, HttpUrl};

        use super::type_specific_row;

        let cases = [
            (
                "https://user:pass@Sub.Example.ORG:8443/secret?token=1",
                Some("sub.example.org"),
            ),
            ("https://Example.COM.:443/path", Some("example.com")),
            (
                "https://trusted-bank.com-verify@evil.example/",
                Some("evil.example"),
            ),
            (
                "https://b\u{00fc}cher.example/catalog",
                Some("xn--bcher-kva.example"),
            ),
            ("https://example.com../malformed", None),
        ];

        for (raw, expected_host) in cases {
            let payload = ClipPayload::Link {
                url: HttpUrl::parse(raw).expect("valid http url"),
            };
            assert_eq!(
                type_specific_row(&payload),
                expected_host.map(|host| ("Domain", host.to_owned())),
                "unexpected sanitized domain for {raw}"
            );
        }
    }
}
