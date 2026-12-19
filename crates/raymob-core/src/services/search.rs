use std::cmp::Reverse;
use std::collections::HashMap;

use chrono::{DateTime, Datelike, Local, NaiveDate};
use nucleo_matcher::{Config, Matcher, Utf32Str, Utf32String};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

use crate::domain::{ClipId, ClipItem, ClipPayload, ContentType, TypeFilter};

const INDEX_BYTES: usize = 64 * 1024;

#[must_use]
pub fn fold_vietnamese(input: &str) -> String {
    input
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
    canonical: Utf32String,
    folded: Option<Utf32String>,
}

impl Field {
    fn new(text: &str) -> Self {
        let text = utf8_prefix(text, INDEX_BYTES).trim();
        if text.is_ascii() {
            return Self {
                canonical: Utf32String::from(text),
                folded: None,
            };
        }
        let canonical: String = text.nfc().collect();
        let folded = fold_vietnamese(&canonical);
        Self {
            folded: (folded != canonical)
                .then(|| Utf32String::from(utf8_prefix(&folded, INDEX_BYTES))),
            canonical: Utf32String::from(utf8_prefix(&canonical, INDEX_BYTES)),
        }
    }

    fn view(&self, use_folded: bool) -> Utf32Str<'_> {
        if use_folded {
            self.folded.as_ref().unwrap_or(&self.canonical).slice(..)
        } else {
            self.canonical.slice(..)
        }
    }
}

struct Entry {
    row: SearchRow,
    date: Option<NaiveDate>,
    fields: Vec<Field>,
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
        let mut fields = vec![
            Field::new(&item.source_app.display_name),
            Field::new(item.source_app.exe_name.as_str()),
        ];
        let snippet = match &item.payload {
            ClipPayload::Text { text, .. } | ClipPayload::Color { raw: text, .. } => {
                add_text(&mut fields, text)
            }
            ClipPayload::Link { url } => add_text(&mut fields, url.raw()),
            ClipPayload::Email { address } => add_text(&mut fields, address.raw()),
            ClipPayload::Image { width, height, .. } => format!("{width} × {height}"),
            ClipPayload::File { paths, .. } => {
                for path in paths {
                    fields.push(Field::new(&path.to_string_lossy()));
                    if let Some(name) = path.file_name().filter(|name| *name != path.as_os_str()) {
                        fields.push(Field::new(&name.to_string_lossy()));
                    }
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
        };
        self.entries.insert(
            item.id,
            Entry {
                row: SearchRow {
                    content_type: item.content_type,
                    snippet,
                    is_pinned: item.is_pinned,
                    last_copied_at: item.last_copied_at,
                },
                date: DateTime::from_timestamp_millis(item.last_copied_at)
                    .and_then(|utc| {
                        let local = utc.with_timezone(&Local);
                        utc.naive_utc().checked_add_offset(*local.offset())
                    })
                    .map(|local| local.date()),
                fields,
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
    pub fn row(&self, id: ClipId) -> Option<&SearchRow> {
        self.entries.get(&id).map(|entry| &entry.row)
    }

    pub fn query(
        &mut self,
        query: &str,
        filter: TypeFilter,
        now_local_date: NaiveDate,
    ) -> Vec<SearchSection> {
        let query = query.trim();
        if query.len() > INDEX_BYTES {
            return Vec::new();
        }
        let canonical: String = query.nfc().collect();
        let use_folded = canonical.is_ascii() || fold_vietnamese(&canonical) == canonical;
        self.matcher.config.ignore_case = !canonical.chars().any(char::is_uppercase);
        let mut chars = Vec::new();
        let needle = Utf32Str::new(&canonical, &mut chars);
        let mut hits = Vec::new();
        for (&id, entry) in &self.entries {
            if !passes_filter(filter, entry.row.content_type) {
                continue;
            }
            let (kind, score) = if needle.is_empty() {
                (section_for_date(entry.date, now_local_date), (0, 0))
            } else {
                let Some(score) = entry
                    .fields
                    .iter()
                    .filter_map(|field| rank(&mut self.matcher, field.view(use_folded), needle))
                    .max()
                else {
                    continue;
                };
                (SearchSectionKind::Matches, score)
            };
            let kind = if entry.row.is_pinned {
                SearchSectionKind::Pinned
            } else {
                kind
            };
            hits.push((
                kind,
                Reverse((score, entry.row.last_copied_at, id.value())),
                id,
            ));
        }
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
}

fn add_text(fields: &mut Vec<Field>, text: &str) -> String {
    fields.push(Field::new(text));
    snippet(text)
}

fn snippet(text: &str) -> String {
    utf8_prefix(text, 160)
        .trim()
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned()
}

fn utf8_prefix(text: &str, max_bytes: usize) -> &str {
    let mut end = text.len().min(max_bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn rank(matcher: &mut Matcher, field: Utf32Str<'_>, needle: Utf32Str<'_>) -> Option<(u8, u16)> {
    if field.len() < needle.len() {
        return None;
    }
    // shortcut: over 2,048 scalars only literal prefixes are ranked, until nucleo widens its score.
    let prefix = field.slice(..needle.len());
    let matches_prefix = if needle.len() <= 2_048 {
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
    if needle.len() <= 2_048 {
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
