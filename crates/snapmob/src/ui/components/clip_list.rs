use std::{collections::HashMap, sync::Arc};

use gpui::{
    FontWeight, IntoElement, ObjectFit, ParentElement, RenderImage, Styled, StyledImage, div, img,
    prelude::*, px, rgba,
};
use snapmob_core::{
    domain::{BlobId, ClipId, ContentType},
    services::SearchSectionKind,
};

pub use crate::coordinator::{ClipListEntry, ListRow};
use crate::ui::{
    assets::{UiIcon, content_type_icon, render_icon},
    theme::ThemePalette,
};

/// Uniform height shared by both section headers and clip rows (required by GPUI `uniform_list`).
pub const LIST_ROW_HEIGHT_PX: f32 = 34.0;

pub struct ListMediaMaps<'a> {
    pub image_thumbnails: &'a HashMap<BlobId, Arc<RenderImage>>,
    pub favicons: &'a HashMap<String, Arc<RenderImage>>,
}

#[derive(Clone, Debug, Default)]
pub struct ClipListState {
    rows: Vec<ListRow>,
    selected_row: Option<usize>,
}

impl ClipListState {
    pub fn set_rows(&mut self, rows: Vec<ListRow>, preserve_id: Option<ClipId>) {
        self.rows = rows;
        if let Some(target_id) = preserve_id
            && let Some(idx) = self
                .rows
                .iter()
                .position(|row| row.entry_id() == Some(target_id))
        {
            self.selected_row = Some(idx);
            return;
        }
        self.selected_row = self.first_entry_index();
    }

    #[must_use]
    pub fn rows(&self) -> &[ListRow] {
        &self.rows
    }

    #[must_use]
    pub const fn selected_row_index(&self) -> Option<usize> {
        self.selected_row
    }

    #[must_use]
    pub fn selected_id(&self) -> Option<ClipId> {
        self.selected_row
            .and_then(|idx| self.rows.get(idx))
            .and_then(ListRow::entry_id)
    }

    #[must_use]
    pub fn selected_entry(&self) -> Option<&ClipListEntry> {
        self.selected_row
            .and_then(|idx| self.rows.get(idx))
            .and_then(|row| match row {
                ListRow::Entry(entry) => Some(entry),
                ListRow::SectionHeader(_) => None,
            })
    }

    pub fn select_row(&mut self, row_index: usize) -> bool {
        if self
            .rows
            .get(row_index)
            .and_then(ListRow::entry_id)
            .is_some()
            && self.selected_row != Some(row_index)
        {
            self.selected_row = Some(row_index);
            return true;
        }
        false
    }

    pub fn move_next(&mut self) -> bool {
        let Some(current) = self.selected_row else {
            return self.jump_first();
        };
        if let Some(next) = self.next_entry_after(current) {
            self.selected_row = Some(next);
            true
        } else {
            false
        }
    }

    pub fn move_prev(&mut self) -> bool {
        let Some(current) = self.selected_row else {
            return self.jump_last();
        };
        if let Some(prev) = self.prev_entry_before(current) {
            self.selected_row = Some(prev);
            true
        } else {
            false
        }
    }

    pub fn page_down(&mut self, step: usize) -> bool {
        if step == 0 {
            return false;
        }
        let Some(mut idx) = self.selected_row else {
            return self.jump_first();
        };
        let mut moved = false;
        for _ in 0..step {
            let Some(next) = self.next_entry_after(idx) else {
                break;
            };
            idx = next;
            moved = true;
        }
        if moved {
            self.selected_row = Some(idx);
        }
        moved
    }

    pub fn page_up(&mut self, step: usize) -> bool {
        if step == 0 {
            return false;
        }
        let Some(mut idx) = self.selected_row else {
            return self.jump_last();
        };
        let mut moved = false;
        for _ in 0..step {
            let Some(prev) = self.prev_entry_before(idx) else {
                break;
            };
            idx = prev;
            moved = true;
        }
        if moved {
            self.selected_row = Some(idx);
        }
        moved
    }

    pub fn jump_first(&mut self) -> bool {
        let first = self.first_entry_index();
        if first.is_some() && first != self.selected_row {
            self.selected_row = first;
            true
        } else {
            false
        }
    }

    pub fn jump_last(&mut self) -> bool {
        let last = self.last_entry_index();
        if last.is_some() && last != self.selected_row {
            self.selected_row = last;
            true
        } else {
            false
        }
    }

    fn first_entry_index(&self) -> Option<usize> {
        self.rows.iter().position(|row| row.entry_id().is_some())
    }

    fn last_entry_index(&self) -> Option<usize> {
        self.rows.iter().rposition(|row| row.entry_id().is_some())
    }

    fn next_entry_after(&self, index: usize) -> Option<usize> {
        self.rows
            .iter()
            .enumerate()
            .skip(index.saturating_add(1))
            .find_map(|(i, row)| row.entry_id().map(|_| i))
    }

    fn prev_entry_before(&self, index: usize) -> Option<usize> {
        self.rows[..index]
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, row)| row.entry_id().map(|_| i))
    }
}

/// Computes the `uniform_list` scroll target row so selecting the first entry beneath a
/// leading section header keeps that section header visible at row `0`.
#[must_use]
pub fn scroll_target_for_row(rows: &[ListRow], selected_row: usize) -> usize {
    if selected_row == 1 && matches!(rows.first(), Some(ListRow::SectionHeader(_))) {
        0
    } else {
        selected_row
    }
}

#[must_use]
pub const fn section_title(kind: SearchSectionKind) -> &'static str {
    match kind {
        SearchSectionKind::Pinned => "PINNED",
        SearchSectionKind::Today => "TODAY",
        SearchSectionKind::Yesterday => "YESTERDAY",
        SearchSectionKind::ThisWeek => "THIS WEEK",
        SearchSectionKind::Earlier => "EARLIER",
        SearchSectionKind::Matches => "MATCHES",
    }
}

pub fn render_section_header(kind: SearchSectionKind, palette: &ThemePalette) -> impl IntoElement {
    div()
        .h(px(LIST_ROW_HEIGHT_PX))
        .w_full()
        .px_3()
        .pb(px(4.0))
        .flex()
        .items_end()
        .child(
            div()
                .text_size(px(10.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.text_muted)
                .child(section_title(kind)),
        )
}

fn render_entry_icon(
    entry: &ClipListEntry,
    is_selected: bool,
    media: &ListMediaMaps<'_>,
    palette: &ThemePalette,
) -> gpui::Div {
    if entry.content_type == ContentType::Image
        && let Some(thumb) = entry
            .image_blob_id
            .as_ref()
            .and_then(|id| media.image_thumbnails.get(id))
    {
        div()
            .w(px(20.0))
            .h(px(20.0))
            .rounded(px(4.0))
            .overflow_hidden()
            .border_1()
            .border_color(palette.border)
            .flex_shrink_0()
            .child(
                img(Arc::clone(thumb))
                    .w(px(20.0))
                    .h(px(20.0))
                    .object_fit(ObjectFit::Cover),
            )
    } else if entry.content_type == ContentType::Link
        && let Some(fav) = entry
            .link_host
            .as_ref()
            .and_then(|host| media.favicons.get(host))
    {
        div()
            .w(px(20.0))
            .h(px(20.0))
            .rounded(px(4.0))
            .overflow_hidden()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(
                img(Arc::clone(fav))
                    .w(px(18.0))
                    .h(px(18.0))
                    .object_fit(ObjectFit::Contain),
            )
    } else if let Some([r, g, b, a]) = entry.color_rgba {
        div()
            .w(px(20.0))
            .h(px(20.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(18.0))
                    .h(px(18.0))
                    .rounded(px(4.0))
                    .bg(rgba(u32::from_be_bytes([r, g, b, a])))
                    .border_1()
                    .border_color(palette.border),
            )
    } else {
        let icon_color = if is_selected {
            palette.text_primary
        } else {
            palette.text_secondary
        };
        div()
            .w(px(20.0))
            .h(px(20.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(render_icon(
                content_type_icon(entry.content_type),
                16.0,
                icon_color,
            ))
    }
}

pub fn render_entry_row(
    row_index: usize,
    entry: &ClipListEntry,
    is_selected: bool,
    media: &ListMediaMaps<'_>,
    palette: &ThemePalette,
) -> gpui::Stateful<gpui::Div> {
    let badge = render_entry_icon(entry, is_selected, media, palette);

    let row_bg = if is_selected {
        palette.selection_bg
    } else {
        gpui::transparent_black()
    };

    let hover_bg = if is_selected {
        palette.selection_bg
    } else {
        palette.hover_bg
    };

    let label = if entry.snippet.is_empty() {
        "(empty)".to_owned()
    } else {
        entry.snippet.clone()
    };

    div()
        .id(("clip-row", row_index))
        .h(px(LIST_ROW_HEIGHT_PX))
        .w_full()
        .px_2()
        .py(px(2.0))
        .cursor_pointer()
        .child(
            div()
                .size_full()
                .px_2()
                .rounded(px(6.0))
                .bg(row_bg)
                .hover(move |style| style.bg(hover_bg))
                .flex()
                .items_center()
                .gap_2()
                .child(badge)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(13.0))
                        .font_weight(if is_selected {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if is_selected {
                            palette.text_primary
                        } else {
                            palette.text_secondary
                        })
                        .child(label),
                )
                .when(entry.is_pinned, |el| {
                    el.child(render_icon(UiIcon::Pin, 12.0, palette.accent))
                }),
        )
}

#[cfg(test)]
mod tests {
    use snapmob_core::{
        domain::{ClipId, ContentType},
        services::SearchSectionKind,
    };

    use super::{ClipListEntry, ClipListState, ListRow, scroll_target_for_row};

    fn entry(id: i64, pinned: bool) -> ListRow {
        ListRow::Entry(ClipListEntry {
            id: ClipId::new(id).expect("positive clip id"),
            content_type: ContentType::Text,
            snippet: format!("clip-{id}"),
            is_pinned: pinned,
            color_rgba: None,
            image_blob_id: None,
            link_host: None,
            can_fetch_favicon: false,
        })
    }

    #[test]
    fn test_list_navigation_skips_section_headers_and_clamps() {
        let mut state = ClipListState::default();
        assert_eq!(state.selected_id(), None);
        assert!(!state.move_next());
        assert!(!state.move_prev());
        assert!(!state.jump_first());
        assert!(!state.jump_last());

        let rows = vec![
            ListRow::SectionHeader(SearchSectionKind::Pinned),
            entry(1, true),
            entry(2, true),
            ListRow::SectionHeader(SearchSectionKind::Today),
            entry(3, false),
            entry(4, false),
            ListRow::SectionHeader(SearchSectionKind::Yesterday),
            entry(5, false),
        ];
        state.set_rows(rows, None);

        // Initial selection skips the PINNED section header.
        assert_eq!(state.selected_row_index(), Some(1));
        assert_eq!(state.selected_id(), Some(ClipId::new(1).expect("id")));

        // Cannot move before the first entry.
        assert!(!state.move_prev());
        assert_eq!(state.selected_id(), Some(ClipId::new(1).expect("id")));

        // Move across entries and skip TODAY / YESTERDAY headers.
        assert!(state.move_next());
        assert_eq!(state.selected_id(), Some(ClipId::new(2).expect("id")));
        assert!(state.move_next());
        assert_eq!(state.selected_row_index(), Some(4));
        assert_eq!(state.selected_id(), Some(ClipId::new(3).expect("id")));

        // Page down skips headers and clamps at last entry.
        assert!(state.page_down(10));
        assert_eq!(state.selected_row_index(), Some(7));
        assert_eq!(state.selected_id(), Some(ClipId::new(5).expect("id")));
        assert!(!state.move_next());

        // Move prev skips YESTERDAY header backwards.
        assert!(state.move_prev());
        assert_eq!(state.selected_row_index(), Some(5));
        assert_eq!(state.selected_id(), Some(ClipId::new(4).expect("id")));

        // Page up by 2 entries lands on clip 2 (skipping TODAY header).
        assert!(state.page_up(2));
        assert_eq!(state.selected_row_index(), Some(2));
        assert_eq!(state.selected_id(), Some(ClipId::new(2).expect("id")));

        // Jump first / jump last.
        assert!(state.jump_last());
        assert_eq!(state.selected_id(), Some(ClipId::new(5).expect("id")));
        assert!(state.jump_first());
        assert_eq!(state.selected_id(), Some(ClipId::new(1).expect("id")));
    }

    #[test]
    fn test_scroll_target_keeps_leading_section_header_visible() {
        let rows = vec![
            ListRow::SectionHeader(SearchSectionKind::Pinned),
            entry(1, true),
            entry(2, true),
            ListRow::SectionHeader(SearchSectionKind::Today),
            entry(3, false),
        ];

        assert_eq!(scroll_target_for_row(&rows, 1), 0);
        assert_eq!(scroll_target_for_row(&rows, 2), 2);
        assert_eq!(scroll_target_for_row(&rows, 4), 4);

        let no_header_rows = vec![entry(1, false), entry(2, false)];
        assert_eq!(scroll_target_for_row(&no_header_rows, 0), 0);
        assert_eq!(scroll_target_for_row(&no_header_rows, 1), 1);
    }

    #[test]
    fn test_set_rows_preserves_selection_across_reorder_delete_and_empty() {
        let mut state = ClipListState::default();
        let initial = vec![
            ListRow::SectionHeader(SearchSectionKind::Today),
            entry(10, false),
            entry(20, false),
            entry(30, false),
        ];
        state.set_rows(initial, None);
        assert!(state.select_row(2));
        let selected_20 = ClipId::new(20).expect("id");
        assert_eq!(state.selected_id(), Some(selected_20));

        // Reordered rows (e.g., item 20 moved to Pinned section): preserve_id follows it.
        let reordered = vec![
            ListRow::SectionHeader(SearchSectionKind::Pinned),
            entry(20, true),
            ListRow::SectionHeader(SearchSectionKind::Today),
            entry(10, false),
            entry(30, false),
        ];
        state.set_rows(reordered, Some(selected_20));
        assert_eq!(state.selected_row_index(), Some(1));
        assert_eq!(state.selected_id(), Some(selected_20));

        // Selected item deleted: falls back to the first entry in the remaining rows.
        let after_delete = vec![
            ListRow::SectionHeader(SearchSectionKind::Today),
            entry(10, false),
            entry(30, false),
        ];
        state.set_rows(after_delete, Some(selected_20));
        assert_eq!(state.selected_row_index(), Some(1));
        assert_eq!(state.selected_id(), Some(ClipId::new(10).expect("id")));

        // Empty list: selection clears cleanly.
        state.set_rows(Vec::new(), state.selected_id());
        assert_eq!(state.selected_row_index(), None);
        assert_eq!(state.selected_id(), None);
    }
}
