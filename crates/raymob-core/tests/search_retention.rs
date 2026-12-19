use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::{Local, NaiveDate, TimeZone};
use raymob_core::domain::{
    ClipId, ClipItem, ClipPayload, ContentHash, ContentType, ExeName, SourceAppInfo, TypeFilter,
};
use raymob_core::ports::RetentionEntry;
use raymob_core::services::{RetentionPolicy, SearchIndex, SearchSectionKind, fold_vietnamese};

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
    let _ = hits(&mut index, "hoa don", TypeFilter::All);
    let mut times: Vec<Duration> = (0..200)
        .map(|_| {
            let start = Instant::now();
            let ids = hits(&mut index, "hoa don", TypeFilter::All);
            let elapsed = start.elapsed();
            assert_eq!(ids, [30, 20, 10, 40]);
            elapsed
        })
        .collect();
    times.sort_unstable();
    println!(
        "5,000 items, 200 queries: min {:.3} ms, p50 {:.3} ms, p95 {:.3} ms, max {:.3} ms",
        times[0].as_secs_f64() * 1_000.0,
        times[99].as_secs_f64() * 1_000.0,
        times[189].as_secs_f64() * 1_000.0,
        times[199].as_secs_f64() * 1_000.0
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
