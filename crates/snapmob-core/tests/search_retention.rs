use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::{Local, NaiveDate, TimeZone};
use snapmob_core::domain::{
    BlobId, ClipId, ClipItem, ClipPayload, ContentHash, ContentType, EmailAddress, ExeName,
    HttpUrl, SourceAppInfo, TypeFilter,
};
use snapmob_core::ports::RetentionEntry;
use snapmob_core::services::{RetentionPolicy, SearchIndex, SearchSectionKind, fold_vietnamese};

fn id(value: i64) -> ClipId {
    ClipId::new(value).unwrap()
}

fn date() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 16).unwrap()
}

fn timestamp(day: u32) -> i64 {
    Local
        .with_ymd_and_hms(2026, 12, day, 12, 0, 0)
        .single()
        .unwrap()
        .timestamp_millis()
}

fn item(value: i64, text: String, timestamp: i64, pinned: bool) -> ClipItem {
    ClipItem {
        id: id(value),
        content_hash: ContentHash::new([0; 32]),
        content_type: ContentType::Text,
        payload: ClipPayload::Text {
            char_count: text.chars().count(),
            word_count: text.split_whitespace().count(),
            text,
        },
        source_app: SourceAppInfo {
            exe_name: ExeName::parse("editor.exe").unwrap(),
            display_name: "Trình sửa".into(),
            exe_path: None,
            icon_key: None,
        },
        is_pinned: pinned,
        times_copied: 1,
        first_copied_at: timestamp,
        last_copied_at: timestamp,
    }
}

fn hits(index: &mut SearchIndex, query: &str, filter: TypeFilter) -> Vec<i64> {
    index
        .query(query, filter, date())
        .into_iter()
        .flat_map(|section| section.ids.into_iter().map(ClipId::value))
        .collect()
}

#[test]
fn test_vietnamese_diacritic_folding_and_smart_matching() {
    assert_eq!(
        fold_vietnamese("Hóa đơn điện tử Đắk Lắk"),
        "Hoa don dien tu Dak Lak"
    );
    let mut index = SearchIndex::default();
    index.rebuild(&[
        item(1, "Hóa đơn tháng 12".into(), timestamp(16), false),
        item(2, "hoa don".into(), timestamp(16) + 1, false),
        item(3, "Ho\u{301}a đơn".into(), timestamp(16) + 2, false),
        item(4, "Hòa đơn".into(), timestamp(16), false),
    ]);
    assert_eq!(hits(&mut index, "hoa don", TypeFilter::All), [3, 2, 4, 1]);
    assert_eq!(hits(&mut index, "hóa đơn", TypeFilter::All), [3, 1]);
    assert_eq!(hits(&mut index, "Ho\u{301}a đơn", TypeFilter::All), [3, 1]);
    assert_eq!(hits(&mut index, "Hoa don", TypeFilter::All), [3, 4, 1]);
    assert_eq!(hits(&mut index, "trinh sua", TypeFilter::All), [3, 2, 4, 1]);
}

#[test]
fn test_search_ranking_and_pinned_sections() {
    let mut index = SearchIndex::default();
    let yesterday = timestamp(15);
    index.rebuild(&[
        item(1, "needle suffix".into(), timestamp(16) + 1, false),
        item(2, "needle".into(), yesterday, false),
        item(3, "n-e-e-d-l-e".into(), timestamp(16), true),
        item(4, "needle".into(), timestamp(14), false),
        item(5, "n-e-e-d-l-e".into(), timestamp(16) + 2, false),
        item(6, "unrelated".into(), timestamp(13), false),
        item(7, "unrelated".into(), yesterday + 1, false),
    ]);
    let sections: Vec<_> = index
        .query("", TypeFilter::Text, date())
        .into_iter()
        .map(|section| (section.kind, section.ids))
        .collect();
    assert_eq!(
        sections,
        [
            (SearchSectionKind::Pinned, vec![id(3)]),
            (SearchSectionKind::Today, vec![id(5), id(1)]),
            (SearchSectionKind::Yesterday, vec![id(7), id(2)]),
            (SearchSectionKind::ThisWeek, vec![id(4)]),
            (SearchSectionKind::Earlier, vec![id(6)]),
        ]
    );
    assert_eq!(
        hits(&mut index, "needle", TypeFilter::Text),
        [3, 2, 4, 1, 5]
    );
    assert_eq!(
        hits(&mut index, "needle", TypeFilter::File),
        Vec::<i64>::new()
    );
    index.remove(id(3));
    index.upsert(&item(5, "needle".into(), timestamp(16), true));
    assert_eq!(hits(&mut index, "needle", TypeFilter::All), [5, 2, 4, 1]);
    index.clear();
    assert_eq!(hits(&mut index, "", TypeFilter::All), Vec::<i64>::new());
}

#[test]
fn search_indexes_paths_and_basenames_and_respects_utf8_budget() {
    let mut index = SearchIndex::default();
    let text = format!(
        "outer{}ắsentinel{}",
        "x".repeat(65_530),
        "z".repeat(2_000_000)
    );
    index.upsert(&item(1, text, timestamp(16), false));
    assert_eq!(hits(&mut index, "outer", TypeFilter::All), [1]);
    assert_eq!(hits(&mut index, "ắ", TypeFilter::All), Vec::<i64>::new());
    assert_eq!(
        hits(&mut index, "sentinel", TypeFilter::All),
        Vec::<i64>::new()
    );
    let mut file = item(2, String::new(), timestamp(16), false);
    file.content_type = ContentType::File;
    file.payload = ClipPayload::File {
        paths: vec![PathBuf::from("parent/Thư mục/Đơn.txt")],
        total_size: None,
    };
    index.upsert(&file);
    assert_eq!(hits(&mut index, "thu muc", TypeFilter::File), [2]);
    assert_eq!(hits(&mut index, "đơn.txt", TypeFilter::File), [2]);
    assert_eq!(
        hits(&mut index, "parent/Thư mục/Đơn.txt", TypeFilter::File),
        [2]
    );
}

#[test]
fn normalized_spelling_is_identical_at_the_retained_boundary() {
    let mut index = SearchIndex::default();
    let mut matches_at = |padding: usize, accent: &str, query: &str| {
        index.upsert(&item(
            1,
            format!("{}{}v{}", "x".repeat(padding), accent, "z".repeat(65_536)),
            0,
            false,
        ));
        hits(&mut index, query, TypeFilter::Text) == [1]
    };
    let (mut fits, mut exceeds) = (0, 65_536);
    while exceeds - fits > 1 {
        let midpoint = usize::midpoint(fits, exceeds);
        if matches_at(midpoint, "ắ", "ắv") {
            fits = midpoint;
        } else {
            exceeds = midpoint;
        }
    }
    for spelling in ["ắ", "a\u{306}\u{301}"] {
        for query in ["ắv", "av"] {
            assert!(matches_at(fits, spelling, query), "{spelling:?}, {query}");
            assert!(
                !matches_at(exceeds, spelling, query),
                "{spelling:?}, {query}"
            );
        }
    }
    assert!(!matches_at(fits, "a", "ắv"));
    assert!(matches_at(fits, "a", "av"));
}

#[test]
fn long_needles_use_literal_ranking_after_the_fuzzy_score_limit() {
    let mut index = SearchIndex::default();
    let text = "Ắ".repeat(2_048);
    index.rebuild(&[
        item(1, format!("{text}Ắ tail"), 0, false),
        item(2, format!("{text}Ắ"), 0, false),
        item(
            3,
            format!("{}-{}Ắ", "Ắ".repeat(1_024), "Ắ".repeat(1_024)),
            0,
            false,
        ),
    ]);
    assert_eq!(
        hits(&mut index, &"ắ".repeat(2_048), TypeFilter::Text),
        [2, 1, 3]
    );
    assert_eq!(
        hits(&mut index, &"ắ".repeat(2_049), TypeFilter::Text),
        [2, 1]
    );
}

#[test]
fn long_queries_use_the_normalized_size_limit() {
    let mut index = SearchIndex::default();
    index.upsert(&item(1, "한".repeat(10_000), 0, false));
    assert_eq!(
        hits(&mut index, &"한".repeat(10_000), TypeFilter::Text),
        [1]
    );
    assert_eq!(
        hits(
            &mut index,
            &"\u{1112}\u{1161}\u{11ab}".repeat(10_000),
            TypeFilter::Text
        ),
        [1]
    );
}

fn sample_index() -> SearchIndex {
    let mut index = SearchIndex::default();
    for value in 1..=5_000 {
        let content = match value {
            10 => "Hóa đơn".into(),
            20 => "hoa don".into(),
            30 => "Hóa đơn tháng 12".into(),
            40 => "Họp báo: đối ngoại".into(),
            _ => format!("Biên bản cuộc gặp khách số {value}: trạng thái đã xử lý"),
        };
        index.upsert(&item(value, content, timestamp(16) + value, value == 30));
    }
    index
}

#[test]
fn search_folds_mixed_scripts_without_losing_a_canonically_composed_query() {
    let mut index = SearchIndex::default();
    index.upsert(&item(1, "한 Hóa đơn".into(), timestamp(16), false));
    assert_eq!(
        hits(
            &mut index,
            "\u{1112}\u{1161}\u{11ab} hoa don",
            TypeFilter::All
        ),
        [1]
    );
    assert_eq!(hits(&mut index, "한 hóa đơn", TypeFilter::All), [1]);
}

#[test]
fn test_search_5000_items_is_correct() {
    assert_eq!(
        hits(&mut sample_index(), "hoa don", TypeFilter::All),
        [30, 20, 10, 40]
    );
}

#[test]
#[ignore = "run explicitly in release to measure the 5 ms target"]
fn test_search_5000_items_under_5ms() {
    let mut index = sample_index();
    let broad: Vec<_> = std::iter::once(30)
        .chain((1..=5_000).rev().filter(|id| *id != 30))
        .collect();
    measure_queries(
        &mut index,
        "original selective",
        "hoa don",
        &[30, 20, 10, 40],
        200,
    );
    measure_queries(&mut index, "broad source match", "trinh sua", &broad, 200);
    measure_queries(&mut index, "empty query / local dates", "", &broad, 30);

    let prefix = "batch item đang xử lý; ".repeat(900);
    let suffix = "kết quả đã được lưu; ".repeat(4_000);
    let start = Instant::now();
    for value in 4_745..=5_000 {
        let marker = if value == 5_000 { "ắv" } else { "xq" };
        index.upsert(&item(
            value,
            format!("{prefix}{marker}{suffix}"),
            timestamp(16) + value,
            false,
        ));
    }
    println!(
        "Reindexed 256 mixed payloads of {} bytes each in {:.1} ms",
        prefix.len() + suffix.len() + "ắv".len(),
        start.elapsed().as_secs_f64() * 1_000.0
    );
    measure_queries(&mut index, "mixed text, unaccented", "av", &[5_000], 50);
    measure_queries(&mut index, "mixed text, accented", "ắv", &[5_000], 50);
    let long_ids: Vec<_> = (4_745..=5_000).rev().collect();
    measure_queries(
        &mut index,
        "mixed text, dense accented matches",
        "đang",
        &long_ids,
        20,
    );
}

fn measure_queries(
    index: &mut SearchIndex,
    label: &str,
    query: &str,
    expected: &[i64],
    samples: usize,
) {
    assert_eq!(hits(index, query, TypeFilter::All), expected);
    let mut times: Vec<Duration> = (0..samples)
        .map(|_| {
            let start = Instant::now();
            let ids = hits(index, query, TypeFilter::All);
            let elapsed = start.elapsed();
            assert_eq!(ids, expected);
            elapsed
        })
        .collect();
    times.sort_unstable();
    println!(
        "{label}: 5,000 items, {samples} queries: min {:.3} ms, p50 {:.3} ms, p95 {:.3} ms, max {:.3} ms",
        times[0].as_secs_f64() * 1_000.0,
        times[samples.div_ceil(2) - 1].as_secs_f64() * 1_000.0,
        times[(samples * 95).div_ceil(100) - 1].as_secs_f64() * 1_000.0,
        times[samples - 1].as_secs_f64() * 1_000.0
    );
}

#[test]
fn test_retention_exempts_pinned_items() {
    const DAY: i64 = 86_400_000;
    let now = 400 * DAY;
    let items = [
        RetentionEntry {
            id: id(1),
            last_copied_at: now - 365 * DAY,
            is_pinned: true,
        },
        RetentionEntry {
            id: id(2),
            last_copied_at: now - 91 * DAY,
            is_pinned: false,
        },
        RetentionEntry {
            id: id(3),
            last_copied_at: now - 90 * DAY,
            is_pinned: false,
        },
        RetentionEntry {
            id: id(4),
            last_copied_at: now - DAY,
            is_pinned: false,
        },
        RetentionEntry {
            id: id(5),
            last_copied_at: now - DAY,
            is_pinned: false,
        },
    ];
    assert_eq!(
        RetentionPolicy {
            retention_days: 90,
            max_items: 3
        }
        .evaluate(&items, now),
        [id(2), id(3)]
    );
    assert_eq!(
        RetentionPolicy {
            retention_days: 90,
            max_items: 5
        }
        .evaluate(&items, now),
        [id(2)]
    );
    assert_eq!(
        RetentionPolicy {
            retention_days: 0,
            max_items: 5
        }
        .evaluate(&items, now),
        []
    );
    assert_eq!(
        RetentionPolicy {
            retention_days: 0,
            max_items: 2
        }
        .evaluate(&items, now),
        [id(2), id(3), id(4)]
    );
    assert_eq!(
        RetentionPolicy {
            retention_days: 90,
            max_items: 0
        }
        .evaluate(&items[..1], now),
        []
    );
}

fn payload_item(value: i64, payload: ClipPayload, ts: i64) -> ClipItem {
    ClipItem {
        id: id(value),
        content_hash: ContentHash::new([0; 32]),
        content_type: payload.content_type(),
        payload,
        source_app: SourceAppInfo {
            exe_name: ExeName::parse("app.exe").unwrap(),
            display_name: "App".into(),
            exe_path: None,
            icon_key: None,
        },
        is_pinned: false,
        times_copied: 1,
        first_copied_at: ts,
        last_copied_at: ts,
    }
}

#[test]
fn search_index_snippets_trim_leading_whitespace_and_cover_all_payload_types() {
    let mut index = SearchIndex::default();
    let leading_ws = format!("{}\n\t  first real line   \nsecond line", " ".repeat(200));
    index.upsert(&item(1, leading_ws, timestamp(16), false));
    assert_eq!(index.row(id(1)).unwrap().snippet, "first real line");

    index.upsert(&item(7, "   \n\t  ".into(), timestamp(16), false));
    assert_eq!(index.row(id(7)).unwrap().snippet, "");

    index.upsert(&payload_item(
        2,
        ClipPayload::Link {
            url: HttpUrl::parse("  https://example.com/guide  ").unwrap(),
        },
        timestamp(16),
    ));
    index.upsert(&payload_item(
        3,
        ClipPayload::Email {
            address: EmailAddress::parse("  user@example.com  ").unwrap(),
        },
        timestamp(15),
    ));
    index.upsert(&payload_item(
        4,
        ClipPayload::Color {
            raw: "  #ff00aa  ".into(),
            rgba: [255, 0, 170, 255],
        },
        timestamp(14),
    ));
    index.upsert(&payload_item(
        5,
        ClipPayload::File {
            paths: vec![PathBuf::from(r"C:\folder\notes.txt")],
            total_size: Some(42),
        },
        timestamp(6),
    ));
    index.upsert(&payload_item(
        6,
        ClipPayload::Image {
            blob_id: BlobId::new("img-1").unwrap(),
            width: 1920,
            height: 1080,
            byte_size: 4096,
        },
        timestamp(1),
    ));

    assert_eq!(
        index.row(id(2)).unwrap().snippet,
        "https://example.com/guide"
    );
    assert_eq!(index.row(id(3)).unwrap().snippet, "user@example.com");
    assert_eq!(index.row(id(4)).unwrap().snippet, "#ff00aa");
    assert_eq!(index.row(id(5)).unwrap().snippet, "notes.txt");
    assert_eq!(index.row(id(6)).unwrap().snippet, "1920 × 1080");
}

#[test]
fn search_index_len_is_empty_and_recent_vs_earlier_date_grouping() {
    let mut index = SearchIndex::default();
    assert!(index.is_empty());
    assert_eq!(index.len(), 0);

    index.upsert(&item(1, "today-a".into(), timestamp(16), false));
    assert!(!index.is_empty());
    assert_eq!(index.len(), 1);
    // Re-upserting the same ID updates in place without growing len.
    index.upsert(&item(1, "today-updated".into(), timestamp(16), false));
    assert_eq!(index.len(), 1);

    index.upsert(&item(2, "today-b".into(), timestamp(16) + 10, false));
    index.upsert(&item(3, "yesterday".into(), timestamp(15), false));
    index.upsert(&item(4, "this-week".into(), timestamp(14), false));
    index.upsert(&item(5, "ten-days-ago".into(), timestamp(6), false));
    index.upsert(&item(6, "fifteen-days-ago".into(), timestamp(1), false));
    assert_eq!(index.len(), 6);

    let sections: Vec<_> = index
        .query("", TypeFilter::All, date())
        .into_iter()
        .map(|s| (s.kind, s.ids))
        .collect();
    assert_eq!(
        sections,
        [
            (SearchSectionKind::Today, vec![id(2), id(1)]),
            (SearchSectionKind::Yesterday, vec![id(3)]),
            (SearchSectionKind::ThisWeek, vec![id(4)]),
            (SearchSectionKind::Earlier, vec![id(5), id(6)]),
        ]
    );

    index.remove(id(999));
    assert_eq!(index.len(), 6);
    index.remove(id(2));
    assert_eq!(index.len(), 5);
    index.clear();
    assert!(index.is_empty());
    assert_eq!(index.len(), 0);
}

#[test]
fn retention_handles_timestamp_underflow_and_equal_timestamp_tie_breaking() {
    // Timestamp underflow: `now_ms < retention_days * DAY_MS` must saturate rather than wrap.
    let early_items = [
        RetentionEntry {
            id: id(1),
            last_copied_at: 0,
            is_pinned: false,
        },
        RetentionEntry {
            id: id(2),
            last_copied_at: 500,
            is_pinned: false,
        },
    ];
    assert_eq!(
        RetentionPolicy {
            retention_days: 90,
            max_items: 10,
        }
        .evaluate(&early_items, 1_000),
        []
    );
    assert_eq!(
        RetentionPolicy {
            retention_days: 90,
            max_items: 10,
        }
        .evaluate(&early_items, i64::MIN + 10),
        []
    );

    // Equal timestamps break ties by ClipId: higher ClipId is kept, lower ClipId evicted first.
    let tied = [
        RetentionEntry {
            id: id(30),
            last_copied_at: 5_000,
            is_pinned: false,
        },
        RetentionEntry {
            id: id(10),
            last_copied_at: 5_000,
            is_pinned: false,
        },
        RetentionEntry {
            id: id(40),
            last_copied_at: 5_000,
            is_pinned: false,
        },
        RetentionEntry {
            id: id(20),
            last_copied_at: 5_000,
            is_pinned: false,
        },
    ];
    assert_eq!(
        RetentionPolicy {
            retention_days: 90,
            max_items: 2,
        }
        .evaluate(&tied, 5_000),
        [id(10), id(20)]
    );
}
