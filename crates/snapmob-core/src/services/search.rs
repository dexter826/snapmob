use std::cmp::Reverse;
use std::collections::HashMap;
use std::path::PathBuf;

use chrono::{DateTime, Datelike, Days, FixedOffset, Local, NaiveDate, TimeZone};
use nucleo_matcher::{Config, Matcher, Utf32Str, chars::to_lower_case};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

use crate::domain::{ClipId, ClipItem, ClipPayload, ContentType, TypeFilter};

const INDEX_BYTES: usize = 64 * 1024;
const SOURCE_FIELD_BYTES: usize = 512;
const FILE_FIELD_BYTES: usize = 1024;
const MAX_FUZZY_SCALARS: usize = 2_048;

#[must_use]
pub fn fold_vietnamese(input: &str) -> String {
    input
        .stream_safe()
        .nfd()
        .filter(|&ch| !is_combining_mark(ch))
        .map(|ch| match ch {
            'đ' => 'd',
            'Đ' => 'D',
            _ => ch,
        })
        .nfc()
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SearchSectionKind {
    Pinned,
    Today,
    Yesterday,
    ThisWeek,
    Earlier,
    Matches,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SearchSection {
    pub kind: SearchSectionKind,
    pub ids: Vec<ClipId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchRow {
    pub content_type: ContentType,
    pub snippet: String,
    pub is_pinned: bool,
    pub last_copied_at: i64,
}

struct Field {
    canonical: Box<str>,
    folded: Option<Box<str>>,
    canonical_chars: u64,
}

impl Field {
    fn new(text: &str, limit: usize) -> Self {
        let (mut canonical, _) = normalized_prefix(text.trim_start(), limit);
        canonical.truncate(canonical.trim_end().len());
        let mut folded = None;
        if !canonical.is_ascii() {
            let half_end = utf8_prefix(&canonical, limit / 2).trim_end().len();
            let (head, tail) = canonical.split_at(half_end);
            let mut plain = if head.is_ascii() {
                head.to_owned()
            } else {
                fold_vietnamese(head)
            };
            let head_plain_len = plain.len();
            let head_differs = plain != head;
            if head_differs && canonical.len() + head_plain_len > limit {
                // Reserve room for both spellings of the prefix without folding twice.
                canonical.truncate(half_end);
                plain.truncate(utf8_prefix(&plain, limit - canonical.len()).len());
            } else if !tail.is_empty() {
                if tail.is_ascii() {
                    plain.push_str(tail);
                } else {
                    plain.push_str(&fold_vietnamese(tail));
                }
                if plain != canonical && canonical.len() + plain.len() > limit {
                    canonical.truncate(half_end);
                    plain.truncate(head_plain_len);
                    plain.truncate(utf8_prefix(&plain, limit - canonical.len()).len());
                }
            }
            if plain != canonical {
                folded = Some(plain.into_boxed_str());
            }
        }
        let canonical_chars = if canonical.len() > 1024 && !canonical.is_ascii() {
            character_mask(&canonical)
        } else {
            u64::MAX
        };
        Self {
            canonical: canonical.into_boxed_str(),
            folded,
            canonical_chars,
        }
    }

    fn text(&self, use_folded: bool) -> &str {
        if use_folded {
            self.folded.as_deref().unwrap_or(&self.canonical)
        } else {
            &self.canonical
        }
    }

    fn retained_bytes(&self) -> usize {
        size_of::<Self>() + self.canonical.len() + self.folded.as_deref().map_or(0, str::len)
    }
}

struct Entry {
    row: SearchRow,
    fields: Box<[Field]>,
}

pub struct SearchIndex {
    entries: HashMap<ClipId, Entry>,
    matcher: Matcher,
}

impl Default for SearchIndex {
    fn default() -> Self {
        let mut config = Config::DEFAULT;
        config.normalize = false;
        Self {
            entries: HashMap::new(),
            matcher: Matcher::new(config),
        }
    }
}

impl SearchIndex {
    pub fn rebuild<'a>(&mut self, items: impl IntoIterator<Item = &'a ClipItem>) {
        self.clear();
        for item in items {
            self.upsert(item);
        }
    }

    pub fn upsert(&mut self, item: &ClipItem) {
        let mut fields = Vec::new();
        let mut remaining = INDEX_BYTES;
        add_field(
            &mut fields,
            &mut remaining,
            &item.source_app.display_name,
            SOURCE_FIELD_BYTES,
        );
        add_field(
            &mut fields,
            &mut remaining,
            item.source_app.exe_name.as_str(),
            SOURCE_FIELD_BYTES,
        );
        let snippet = index_payload(&item.payload, &mut fields, &mut remaining);
        self.entries.insert(
            item.id,
            Entry {
                row: SearchRow {
                    content_type: item.content_type(),
                    snippet,
                    is_pinned: item.is_pinned,
                    last_copied_at: item.last_copied_at,
                },
                fields: fields.into_boxed_slice(),
            },
        );
    }

    pub fn remove(&mut self, id: ClipId) {
        self.entries.remove(&id);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub fn row(&self, id: ClipId) -> Option<&SearchRow> {
        self.entries.get(&id).map(|entry| &entry.row)
    }

    pub fn query(
        &mut self,
        query: &str,
        filter: TypeFilter,
        now_local_date: NaiveDate,
    ) -> Vec<SearchSection> {
        self.query_with_date(query, filter, now_local_date, &Local)
    }

    fn query_with_date(
        &mut self,
        query: &str,
        filter: TypeFilter,
        now_local_date: NaiveDate,
        zone: &impl TimeZone<Offset = FixedOffset>,
    ) -> Vec<SearchSection> {
        let (canonical, overflowed) = normalized_prefix(query.trim(), INDEX_BYTES);
        if overflowed {
            return Vec::new();
        }
        let use_folded = canonical.is_ascii() || fold_vietnamese(&canonical) == canonical;
        self.matcher.config.ignore_case = !canonical.chars().any(char::is_uppercase);
        let mut chars = Vec::new();
        let needle = Utf32Str::new(&canonical, &mut chars);
        let required_chars = if !use_folded && needle.len() <= MAX_FUZZY_SCALARS {
            character_mask(&canonical)
        } else {
            0
        };
        let query_spec = QuerySpec {
            needle,
            use_folded,
            required_chars,
        };
        let earlier_cutoff_ms = needle
            .is_empty()
            .then(|| earlier_cutoff_utc_ms(now_local_date))
            .flatten();
        let mut field_chars = Vec::new();
        let mut hits = Vec::new();
        for (&id, entry) in &self.entries {
            if !passes_filter(filter, entry.row.content_type) {
                continue;
            }
            let Some(score) = score_entry(
                &mut self.matcher,
                &entry.fields,
                query_spec,
                &mut field_chars,
            ) else {
                continue;
            };
            let kind = section_for_entry(
                &entry.row,
                needle.is_empty(),
                now_local_date,
                earlier_cutoff_ms,
                zone,
            );
            hits.push((
                kind,
                Reverse((score, entry.row.last_copied_at, id.value())),
                id,
            ));
        }
        group_sections(hits)
    }
}

#[derive(Clone, Copy)]
struct QuerySpec<'a> {
    needle: Utf32Str<'a>,
    use_folded: bool,
    required_chars: u64,
}

fn index_payload(payload: &ClipPayload, fields: &mut Vec<Field>, remaining: &mut usize) -> String {
    match payload {
        ClipPayload::Image { width, height, .. } => format!("{width} × {height}"),
        ClipPayload::File { paths, .. } => index_file_paths(paths, fields, remaining),
        ClipPayload::Text { text, .. } => add_text(fields, remaining, text),
        ClipPayload::Color(color) => add_text(fields, remaining, color.raw()),
        ClipPayload::Link { url } => add_text(fields, remaining, url.raw()),
        ClipPayload::Email { address } => add_text(fields, remaining, address.raw()),
    }
}

fn index_file_paths(paths: &[PathBuf], fields: &mut Vec<Field>, remaining: &mut usize) -> String {
    for path in paths {
        if *remaining <= size_of::<Field>() {
            break;
        }
        if let Some(name) = path.file_name().filter(|name| *name != path.as_os_str()) {
            add_field(fields, remaining, &name.to_string_lossy(), FILE_FIELD_BYTES);
        }
        add_field(fields, remaining, &path.to_string_lossy(), FILE_FIELD_BYTES);
    }
    paths.first().map_or_else(String::new, |path| {
        snippet(
            &path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy(),
        )
    })
}

fn score_entry(
    matcher: &mut Matcher,
    fields: &[Field],
    query: QuerySpec<'_>,
    field_chars: &mut Vec<char>,
) -> Option<(u8, u16)> {
    if query.needle.is_empty() {
        return Some((0, 0));
    }
    fields
        .iter()
        .filter(|field| field.canonical_chars & query.required_chars == query.required_chars)
        .filter_map(|field| {
            let haystack = matcher_text(field.text(query.use_folded), field_chars);
            rank(matcher, haystack, query.needle)
        })
        .max()
}

fn section_for_entry(
    row: &SearchRow,
    empty_query: bool,
    now_local_date: NaiveDate,
    earlier_cutoff_ms: Option<i64>,
    zone: &impl TimeZone<Offset = FixedOffset>,
) -> SearchSectionKind {
    if row.is_pinned {
        SearchSectionKind::Pinned
    } else if empty_query {
        if earlier_cutoff_ms.is_some_and(|cutoff| row.last_copied_at < cutoff) {
            SearchSectionKind::Earlier
        } else {
            section_for_date(local_date(row.last_copied_at, zone), now_local_date)
        }
    } else {
        SearchSectionKind::Matches
    }
}

fn earlier_cutoff_utc_ms(now_local_date: NaiveDate) -> Option<i64> {
    // Any UTC timestamp before `(earliest_recent_local_date - 1 day) 00:00:00 UTC` falls strictly
    // before `earliest_recent_local_date` under every valid `FixedOffset` (within ±24h, covering
    // all real UTC±14h offsets and DST shifts).
    let lookback_days = u64::from(now_local_date.weekday().num_days_from_monday().max(1)) + 1;
    let cutoff_date = now_local_date.checked_sub_days(Days::new(lookback_days))?;
    Some(
        cutoff_date
            .and_hms_opt(0, 0, 0)?
            .and_utc()
            .timestamp_millis(),
    )
}

type SearchHit = (SearchSectionKind, Reverse<((u8, u16), i64, i64)>, ClipId);

fn group_sections(mut hits: Vec<SearchHit>) -> Vec<SearchSection> {
    hits.sort_unstable();
    let mut sections: Vec<SearchSection> = Vec::new();
    for (kind, _, id) in hits {
        if let Some(section) = sections.last_mut().filter(|section| section.kind == kind) {
            section.ids.push(id);
        } else {
            sections.push(SearchSection {
                kind,
                ids: vec![id],
            });
        }
    }
    sections
}

fn add_field(fields: &mut Vec<Field>, remaining: &mut usize, text: &str, field_limit: usize) {
    let limit = remaining
        .saturating_sub(size_of::<Field>())
        .min(field_limit);
    if limit == 0 {
        return;
    }
    let field = Field::new(text, limit);
    if !field.canonical.is_empty() {
        *remaining -= field.retained_bytes();
        fields.push(field);
    }
}

fn add_text(fields: &mut Vec<Field>, remaining: &mut usize, text: &str) -> String {
    add_field(fields, remaining, text, INDEX_BYTES);
    snippet(text)
}

fn snippet(text: &str) -> String {
    utf8_prefix(text.trim_start(), 160)
        .lines()
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_owned()
}

fn normalized_prefix(text: &str, limit: usize) -> (String, bool) {
    if text.len() <= limit && text.is_ascii() {
        return (text.to_owned(), false);
    }
    normalized_chars_prefix(text.chars(), limit)
}

fn normalized_chars_prefix(chars: impl Iterator<Item = char>, limit: usize) -> (String, bool) {
    // shortcut: split runs past 30 non-starters, until NFC can preserve them with bounded lookahead.
    let mut prefix = String::new();
    for ch in chars.stream_safe().nfc() {
        if prefix.len() + ch.len_utf8() > limit {
            return (prefix, true);
        }
        prefix.push(ch);
    }
    (prefix, false)
}

fn matcher_text<'a>(text: &'a str, scratch: &'a mut Vec<char>) -> Utf32Str<'a> {
    if text.is_ascii() {
        return Utf32Str::Ascii(text.as_bytes());
    }
    // Reuse initialized slots to decode scalars without pushing them one at a time.
    scratch.resize(scratch.len().max(text.len()), '\0');
    let mut len = 0;
    for (slot, ch) in scratch.iter_mut().zip(text.chars()) {
        *slot = ch;
        len += 1;
    }
    Utf32Str::Unicode(&scratch[..len])
}

fn utf8_prefix(text: &str, max_bytes: usize) -> &str {
    let mut end = text.len().min(max_bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

// Match the nucleo case fold; bucket collisions only defer to the matcher.
fn character_mask(text: &str) -> u64 {
    text.chars().fold(0, |mask, ch| {
        mask | 1 << (u32::from(to_lower_case(ch)) % u64::BITS)
    })
}

fn rank(matcher: &mut Matcher, field: Utf32Str<'_>, needle: Utf32Str<'_>) -> Option<(u8, u16)> {
    if field.len() < needle.len() {
        return None;
    }
    // shortcut: over 2,048 scalars only literal prefixes are ranked, until nucleo widens its score.
    let prefix = field.slice(..needle.len());
    let matches_prefix = if needle.len() <= MAX_FUZZY_SCALARS {
        matcher.exact_match(prefix, needle).is_some()
    } else if matcher.config.ignore_case {
        prefix
            .chars()
            .flat_map(char::to_lowercase)
            .eq(needle.chars().flat_map(char::to_lowercase))
    } else {
        prefix.chars().eq(needle.chars())
    };
    if matches_prefix {
        return Some((if field.len() == needle.len() { 3 } else { 2 }, 0));
    }
    if needle.len() <= MAX_FUZZY_SCALARS {
        matcher.fuzzy_match(field, needle).map(|score| (1, score))
    } else {
        None
    }
}

fn passes_filter(filter: TypeFilter, content_type: ContentType) -> bool {
    matches!(
        (filter, content_type),
        (TypeFilter::All, _)
            | (TypeFilter::Text, ContentType::Text)
            | (TypeFilter::Link, ContentType::Link)
            | (TypeFilter::Email, ContentType::Email)
            | (TypeFilter::Color, ContentType::Color)
            | (TypeFilter::Image, ContentType::Image)
            | (TypeFilter::File, ContentType::File)
    )
}

fn section_for_date(date: Option<NaiveDate>, now: NaiveDate) -> SearchSectionKind {
    let Some(date) = date else {
        return SearchSectionKind::Earlier;
    };
    match now.signed_duration_since(date).num_days() {
        days if days <= 0 => SearchSectionKind::Today,
        1 => SearchSectionKind::Yesterday,
        days if days <= i64::from(now.weekday().num_days_from_monday()) => {
            SearchSectionKind::ThisWeek
        }
        _ => SearchSectionKind::Earlier,
    }
}

fn local_date(timestamp_ms: i64, zone: &impl TimeZone<Offset = FixedOffset>) -> Option<NaiveDate> {
    let utc = DateTime::from_timestamp_millis(timestamp_ms)?.naive_utc();
    Some(
        utc.checked_add_offset(zone.offset_from_utc_datetime(&utc))?
            .date(),
    )
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::path::PathBuf;

    use chrono::Utc;

    use super::*;
    use crate::domain::{ContentHash, ExeName, SourceAppInfo};
    use crate::ports::NewClip;

    fn item(payload: ClipPayload, copied_at_ms: i64) -> ClipItem {
        NewClip {
            content_hash: ContentHash::new([0; 32]),
            payload,
            source_app: SourceAppInfo {
                exe_name: ExeName::parse("editor.exe").unwrap(),
                display_name: "Trình sửa".into(),
                exe_path: None,
                icon_key: None,
            },
            copied_at_ms,
        }
        .with_id(ClipId::new(1).unwrap())
    }

    fn text(text: String) -> ClipPayload {
        ClipPayload::Text {
            char_count: text.chars().count(),
            word_count: 1,
            text,
        }
    }

    fn assert_budget(index: &SearchIndex) {
        let entry = index.entries.values().next().unwrap();
        let retained = size_of_val(entry.fields.as_ref())
            + entry
                .fields
                .iter()
                .map(|field| field.canonical.len() + field.folded.as_deref().map_or(0, str::len))
                .sum::<usize>();
        assert!(retained <= 65_536, "search fields retain {retained} bytes");
        assert!(entry.row.snippet.capacity() <= 160);
    }

    #[test]
    fn nfc_prefix_stops_reading_inside_a_pathological_combining_run() {
        let input = format!("a{}\u{323}", "\u{301}".repeat(1_048_576));
        let read = Cell::new(0);
        let chars = input.chars().inspect(|_| read.set(read.get() + 1));
        let prefix = normalized_chars_prefix(chars, 2);
        assert!(
            read.get() <= 64,
            "read {} scalars for a two-byte prefix",
            read.get()
        );
        assert_eq!(prefix, ("á".into(), true));
    }

    #[test]
    fn folding_pathological_combining_runs_preserves_base_text() {
        let input = format!("a{}\u{323} Đắk", "\u{301}".repeat(1_048_576));
        assert_eq!(fold_vietnamese(&input), "a Dak");
    }

    #[test]
    fn matcher_scratch_exposes_only_the_current_fields_scalars() {
        let mut scratch = Vec::new();
        let mut reference = Vec::new();
        for text in ["Hóa đơn \u{1f9fe} \u{301}", "mixed ASCII", "ắ", ""] {
            assert_eq!(
                matcher_text(text, &mut scratch),
                Utf32Str::new(text, &mut reference)
            );
        }
    }

    #[test]
    fn mixed_text_has_one_retained_search_budget() {
        let mut index = SearchIndex::default();
        index.upsert(&item(
            text(format!(
                "HÓA ĐƠN {}{}",
                "x".repeat(50_000),
                "ắ".repeat(100_000)
            )),
            0,
        ));
        assert_budget(&index);
        assert_eq!(
            index.query("hóa đơn", TypeFilter::Text, NaiveDate::MIN)[0].ids,
            [ClipId::new(1).unwrap()]
        );
    }

    #[test]
    fn many_files_share_one_retained_search_budget() {
        let mut index = SearchIndex::default();
        let mut paths = vec![PathBuf::from("special-folder/Chứng từ.pdf")];
        paths.extend((0..2_000).map(|i| PathBuf::from(format!("Thư mục {i}/Biên bản {i}.pdf"))));
        index.upsert(&item(
            ClipPayload::File {
                paths,
                total_size: None,
            },
            0,
        ));
        assert_budget(&index);
        for query in [
            "trinh sua",
            "Chứng từ.pdf",
            "special-folder",
            "Biên bản 60.pdf",
        ] {
            assert_eq!(
                index.query(query, TypeFilter::File, NaiveDate::MIN)[0].ids,
                [ClipId::new(1).unwrap()]
            );
        }
    }

    #[test]
    fn empty_search_regroups_existing_rows_when_local_timezone_changes() {
        let mut index = SearchIndex::default();
        let timestamp = Utc
            .with_ymd_and_hms(2026, 12, 16, 0, 30, 0)
            .unwrap()
            .timestamp_millis();
        index.upsert(&item(text("example".into()), timestamp));
        let today = NaiveDate::from_ymd_opt(2026, 12, 16).unwrap();
        for (offset, expected) in [
            (3_600, SearchSectionKind::Today),
            (-3_600, SearchSectionKind::Yesterday),
        ] {
            let zone = FixedOffset::east_opt(offset).unwrap();
            let sections = index.query_with_date("", TypeFilter::All, today, &zone);
            assert_eq!(sections[0].kind, expected);
        }
        let zone = FixedOffset::east_opt(3_600).unwrap();
        let end_of_calendar = NaiveDate::MAX.and_hms_opt(23, 59, 0).unwrap().and_utc();
        assert_eq!(local_date(end_of_calendar.timestamp_millis(), &zone), None);
        assert_eq!(local_date(i64::MAX, &zone), None);
    }

    #[derive(Clone)]
    struct CountingZone<'a> {
        offset: FixedOffset,
        calls: &'a Cell<usize>,
    }

    impl TimeZone for CountingZone<'_> {
        type Offset = FixedOffset;

        fn from_offset(offset: &Self::Offset) -> Self {
            unreachable!("unused in tests: {offset}")
        }

        fn offset_from_local_date(
            &self,
            local: &NaiveDate,
        ) -> chrono::MappedLocalTime<Self::Offset> {
            self.offset.offset_from_local_date(local)
        }

        fn offset_from_local_datetime(
            &self,
            local: &chrono::NaiveDateTime,
        ) -> chrono::MappedLocalTime<Self::Offset> {
            self.offset.offset_from_local_datetime(local)
        }

        fn offset_from_utc_date(&self, utc: &NaiveDate) -> Self::Offset {
            self.calls.set(self.calls.get() + 1);
            self.offset.offset_from_utc_date(utc)
        }

        fn offset_from_utc_datetime(&self, utc: &chrono::NaiveDateTime) -> Self::Offset {
            self.calls.set(self.calls.get() + 1);
            self.offset.offset_from_utc_datetime(utc)
        }
    }

    #[test]
    fn earlier_cutoff_skips_timezone_lookup_and_matches_exact_grouping() {
        let mut index = SearchIndex::default();
        let today = NaiveDate::from_ymd_opt(2026, 12, 16).unwrap();
        let recent_ts = Utc
            .with_ymd_and_hms(2026, 12, 16, 12, 0, 0)
            .unwrap()
            .timestamp_millis();
        let old_ts = Utc
            .with_ymd_and_hms(2026, 12, 5, 12, 0, 0)
            .unwrap()
            .timestamp_millis();
        let mut recent = item(text("recent".into()), recent_ts);
        recent.id = ClipId::new(1).unwrap();
        let mut old = item(text("old".into()), old_ts);
        old.id = ClipId::new(2).unwrap();
        index.upsert(&recent);
        index.upsert(&old);

        let calls = Cell::new(0);
        let zone = CountingZone {
            offset: FixedOffset::east_opt(7 * 3_600).unwrap(),
            calls: &calls,
        };
        let sections = index.query_with_date("", TypeFilter::All, today, &zone);
        assert_eq!(calls.get(), 1, "only recent items should query timezone");
        assert_eq!(
            sections,
            vec![
                SearchSection {
                    kind: SearchSectionKind::Today,
                    ids: vec![ClipId::new(1).unwrap()],
                },
                SearchSection {
                    kind: SearchSectionKind::Earlier,
                    ids: vec![ClipId::new(2).unwrap()],
                },
            ]
        );

        // Exhaustively verify equivalence against exact `local_date` across all 7 weekdays
        // and extreme UTC offsets (including ±14h and ±23:59:59).
        for day_offset in 0..7 {
            let now = NaiveDate::from_ymd_opt(2026, 12, 14 + day_offset).unwrap();
            let cutoff = earlier_cutoff_utc_ms(now);
            let base_utc = now
                .and_hms_opt(0, 0, 0)
                .unwrap()
                .and_utc()
                .timestamp_millis();
            for offset_secs in [
                -86_399,
                -12 * 3_600,
                -5 * 3_600,
                0,
                7 * 3_600,
                14 * 3_600,
                86_399,
            ] {
                let tz = FixedOffset::east_opt(offset_secs).unwrap();
                for hour in -240_i64..=48 {
                    let ts = base_utc + hour * 3_600 * 1_000;
                    let row = SearchRow {
                        content_type: ContentType::Text,
                        snippet: String::new(),
                        is_pinned: false,
                        last_copied_at: ts,
                    };
                    let fast = section_for_entry(&row, true, now, cutoff, &tz);
                    let exact = section_for_date(local_date(ts, &tz), now);
                    assert_eq!(fast, exact, "now={now} offset={offset_secs} hour={hour}");
                }
            }
        }
        assert_eq!(earlier_cutoff_utc_ms(NaiveDate::MIN), None);
    }
}
