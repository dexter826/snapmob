use std::rc::Rc;

use gpui::{
    App, ClickEvent, Entity, FontWeight, IntoElement, MouseButton, MouseDownEvent, ParentElement,
    Styled, Window, div, prelude::*, px,
};
use gpui_component::input::{Input, InputState};
use snapmob_core::domain::{ClipItem, ContentType};

use crate::ui::{
    assets::{UiIcon, render_icon},
    components::footer_bar::keycap,
    theme::ThemePalette,
};

pub type ActionExecuteCallback = Rc<dyn Fn(ActionKind, &mut Window, &mut App)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    PasteDefault,
    CopyToClipboard,
    PasteFilePaths,
    OpenInBrowser,
    RevealInExplorer,
    TogglePin,
    DeleteEntry,
    DeleteAllEntries,
    OpenSettings,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionDescriptor {
    pub kind: ActionKind,
    pub icon: UiIcon,
    pub label: String,
    pub shortcut: Option<&'static str>,
    pub is_destructive: bool,
}

impl ActionDescriptor {
    fn standard(
        kind: ActionKind,
        icon: UiIcon,
        label: impl Into<String>,
        shortcut: Option<&'static str>,
    ) -> Self {
        Self {
            kind,
            icon,
            label: label.into(),
            shortcut,
            is_destructive: false,
        }
    }

    fn destructive(
        kind: ActionKind,
        icon: UiIcon,
        label: impl Into<String>,
        shortcut: Option<&'static str>,
    ) -> Self {
        Self {
            kind,
            icon,
            label: label.into(),
            shortcut,
            is_destructive: true,
        }
    }
}

/// Builds the context-aware Action Panel command list for `item` per Spec Section 5.5.
#[must_use]
pub fn build_context_actions(item: &ClipItem, active_app_name: &str) -> Vec<ActionDescriptor> {
    let paste_label = if active_app_name.trim().is_empty() {
        "Paste".to_owned()
    } else {
        format!("Paste to {}", active_app_name.trim())
    };

    let mut actions = Vec::with_capacity(8);
    actions.push(ActionDescriptor::standard(
        ActionKind::PasteDefault,
        UiIcon::Paste,
        paste_label,
        Some("Enter"),
    ));
    actions.push(ActionDescriptor::standard(
        ActionKind::CopyToClipboard,
        UiIcon::Copy,
        "Copy to Clipboard",
        Some("Ctrl+Enter"),
    ));

    match item.content_type {
        ContentType::File => {
            actions.push(ActionDescriptor::standard(
                ActionKind::PasteFilePaths,
                UiIcon::Paste,
                "Paste File Paths",
                Some("Shift+Enter"),
            ));
            actions.push(ActionDescriptor::standard(
                ActionKind::RevealInExplorer,
                UiIcon::Folder,
                "Reveal in Explorer",
                None,
            ));
        }
        ContentType::Link => {
            actions.push(ActionDescriptor::standard(
                ActionKind::OpenInBrowser,
                UiIcon::ExternalLink,
                "Open in Browser",
                None,
            ));
        }
        ContentType::Text | ContentType::Image | ContentType::Email | ContentType::Color => {}
    }

    let pin_label = if item.is_pinned {
        "Unpin Entry"
    } else {
        "Pin Entry"
    };
    actions.push(ActionDescriptor::standard(
        ActionKind::TogglePin,
        UiIcon::Pin,
        pin_label,
        Some("Ctrl+Shift+P"),
    ));
    actions.push(ActionDescriptor::destructive(
        ActionKind::DeleteEntry,
        UiIcon::Trash,
        "Delete Entry",
        Some("Ctrl+Delete"),
    ));
    actions.push(ActionDescriptor::destructive(
        ActionKind::DeleteAllEntries,
        UiIcon::Trash,
        "Delete All Entries",
        Some("Ctrl+Shift+Delete"),
    ));
    actions.push(ActionDescriptor::standard(
        ActionKind::OpenSettings,
        UiIcon::Settings,
        "Settings...",
        Some("Ctrl+,"),
    ));
    actions
}

/// Builds safe fallback actions when no clip is selected (e.g., empty or filtered-out history).
#[must_use]
pub fn build_empty_context_actions(has_any_items: bool) -> Vec<ActionDescriptor> {
    let mut actions = Vec::with_capacity(2);
    if has_any_items {
        actions.push(ActionDescriptor::destructive(
            ActionKind::DeleteAllEntries,
            UiIcon::Trash,
            "Delete All Entries",
            Some("Ctrl+Shift+Delete"),
        ));
    }
    actions.push(ActionDescriptor::standard(
        ActionKind::OpenSettings,
        UiIcon::Settings,
        "Settings...",
        Some("Ctrl+,"),
    ));
    actions
}

/// Fuzzy-filters Action Panel commands by `query`, preferring contiguous and word-start matches.
#[must_use]
pub fn filter_actions(actions: &[ActionDescriptor], query: &str) -> Vec<ActionDescriptor> {
    let terms: Vec<&str> = query.split_whitespace().collect();
    if terms.is_empty() {
        return actions.to_vec();
    }

    let mut scored: Vec<(i32, usize, ActionDescriptor)> = actions
        .iter()
        .enumerate()
        .filter_map(|(idx, action)| {
            let mut total_score = 0i32;
            for term in &terms {
                let term_score = fuzzy_term_score(&action.label, term)?;
                total_score = total_score.saturating_add(term_score);
            }
            Some((total_score, idx, action.clone()))
        })
        .collect();

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, _, action)| action).collect()
}

fn fuzzy_term_score(haystack: &str, needle: &str) -> Option<i32> {
    let hay: Vec<char> = haystack.chars().map(|ch| ch.to_ascii_lowercase()).collect();
    let pat: Vec<char> = needle.chars().map(|ch| ch.to_ascii_lowercase()).collect();
    if pat.is_empty() {
        return Some(0);
    }

    if let Some(pos) = find_subslice(&hay, &pat) {
        let boundary_bonus = if is_word_start(&hay, pos) { 40 } else { 0 };
        let position_penalty = i32::try_from(pos).unwrap_or(100);
        return Some(200 + boundary_bonus - position_penalty);
    }

    word_boundary_subsequence_score(&hay, &pat)
}

fn find_subslice(hay: &[char], pat: &[char]) -> Option<usize> {
    if pat.len() > hay.len() {
        return None;
    }
    hay.windows(pat.len()).position(|window| window == pat)
}

fn is_word_start(hay: &[char], idx: usize) -> bool {
    idx == 0 || !hay[idx - 1].is_ascii_alphanumeric()
}

fn word_boundary_subsequence_score(hay: &[char], pat: &[char]) -> Option<i32> {
    fn search(
        hay: &[char],
        pat: &[char],
        hay_idx: usize,
        pat_idx: usize,
        prev_match: Option<usize>,
    ) -> Option<i32> {
        if pat_idx == pat.len() {
            return Some(0);
        }
        let mut best: Option<i32> = None;
        for idx in hay_idx..hay.len() {
            if hay[idx] != pat[pat_idx] {
                continue;
            }
            let is_contiguous = prev_match.is_some_and(|prev| idx == prev + 1);
            let at_word_start = is_word_start(hay, idx);
            if !is_contiguous && !at_word_start {
                continue;
            }
            if let Some(rest) = search(hay, pat, idx + 1, pat_idx + 1, Some(idx)) {
                let step = if is_contiguous { 18 } else { 14 };
                let total = step + rest;
                best = Some(best.map_or(total, |curr| curr.max(total)));
            }
        }
        best
    }

    search(hay, pat, 0, 0, None)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ActionPanelState {
    highlighted_index: usize,
}

impl ActionPanelState {
    pub fn reset(&mut self) {
        self.highlighted_index = 0;
    }

    pub fn clamp(&mut self, len: usize) {
        if len == 0 {
            self.highlighted_index = 0;
        } else if self.highlighted_index >= len {
            self.highlighted_index = len - 1;
        }
    }

    pub fn move_prev(&mut self, len: usize) {
        if len == 0 {
            self.highlighted_index = 0;
            return;
        }
        if self.highlighted_index == 0 {
            self.highlighted_index = len - 1;
        } else {
            self.highlighted_index -= 1;
        }
    }

    pub fn move_next(&mut self, len: usize) {
        if len == 0 {
            self.highlighted_index = 0;
            return;
        }
        self.highlighted_index = (self.highlighted_index + 1) % len;
    }

    #[must_use]
    pub const fn highlighted_index(self) -> usize {
        self.highlighted_index
    }
}

pub fn render_action_panel(
    actions: &[ActionDescriptor],
    state: ActionPanelState,
    filter_input: &Entity<InputState>,
    palette: &ThemePalette,
    on_execute: &ActionExecuteCallback,
    on_dismiss: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let list_body = if actions.is_empty() {
        div()
            .h(px(42.0))
            .px_3()
            .flex()
            .items_center()
            .justify_center()
            .text_xs()
            .text_color(palette.text_muted)
            .child("No matching actions")
            .into_any_element()
    } else {
        let rows = actions.iter().enumerate().map(|(idx, action)| {
            render_action_row(
                idx,
                action,
                idx == state.highlighted_index(),
                palette,
                Rc::clone(on_execute),
            )
        });
        div()
            .id("action-panel-list")
            .max_h(px(292.0))
            .overflow_y_scroll()
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .children(rows)
            .into_any_element()
    };

    let dismiss_left = Rc::new(on_dismiss);
    let dismiss_right = Rc::clone(&dismiss_left);

    div()
        .id("action-panel-backdrop")
        .absolute()
        .inset_0()
        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
            dismiss_left(event, window, cx);
        })
        .on_mouse_down(MouseButton::Right, move |event, window, cx| {
            dismiss_right(event, window, cx);
        })
        .child(
            div()
                .id("action-panel-popover")
                .absolute()
                .bottom(px(42.0))
                .right(px(12.0))
                .w(px(300.0))
                .rounded(px(9.0))
                .bg(palette.surface_elevated)
                .border_1()
                .border_color(palette.border)
                .shadow_lg()
                .overflow_hidden()
                .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                    cx.stop_propagation();
                })
                .on_mouse_down(MouseButton::Right, |_event, _window, cx| {
                    cx.stop_propagation();
                })
                .flex()
                .flex_col()
                .child(list_body)
                .child(div().h(px(1.0)).w_full().bg(palette.border))
                .child(
                    div()
                        .h(px(36.0))
                        .px_2()
                        .flex()
                        .items_center()
                        .gap_1()
                        .bg(palette.surface)
                        .child(div().pl_1().flex().items_center().child(render_icon(
                            UiIcon::Search,
                            13.0,
                            palette.text_muted,
                        )))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(filter_input).appearance(false).bordered(false)),
                        ),
                ),
        )
}

fn render_action_row(
    idx: usize,
    action: &ActionDescriptor,
    is_highlighted: bool,
    palette: &ThemePalette,
    on_execute: ActionExecuteCallback,
) -> impl IntoElement {
    let kind = action.kind;
    let row_bg = if is_highlighted {
        palette.selection_bg
    } else {
        gpui::transparent_black()
    };
    let text_color = if action.is_destructive {
        palette.danger
    } else if is_highlighted {
        palette.text_primary
    } else {
        palette.text_secondary
    };
    let hover = palette.hover_bg;

    div()
        .id(("action-panel-row", idx))
        .h(px(32.0))
        .px(px(10.0))
        .rounded(px(6.0))
        .bg(row_bg)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .on_click(move |_event: &ClickEvent, window, cx| {
            on_execute(kind, window, cx);
        })
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(render_icon(action.icon, 14.0, text_color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_xs()
                        .font_weight(if is_highlighted {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(text_color)
                        .child(action.label.clone()),
                ),
        )
        .when_some(action.shortcut, |el, shortcut| {
            el.child(keycap(shortcut, palette))
        })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use snapmob_core::domain::{
        ClipId, ClipItem, ClipPayload, ContentHash, ContentType, ExeName, HttpUrl, SourceAppInfo,
    };

    use super::{ActionKind, build_context_actions, filter_actions};

    fn source_app() -> SourceAppInfo {
        SourceAppInfo {
            exe_name: ExeName::parse("wt.exe").expect("valid exe"),
            display_name: "Windows Terminal".to_owned(),
            exe_path: None,
            icon_key: None,
        }
    }

    fn make_item(content_type: ContentType, payload: ClipPayload, is_pinned: bool) -> ClipItem {
        ClipItem {
            id: ClipId::new(1).expect("positive id"),
            content_hash: ContentHash::new([1u8; 32]),
            content_type,
            payload,
            source_app: source_app(),
            is_pinned,
            times_copied: 1,
            first_copied_at: 1_700_000_000_000,
            last_copied_at: 1_700_000_000_000,
        }
    }

    #[test]
    fn test_context_actions_match_content_type() {
        let link_item = make_item(
            ContentType::Link,
            ClipPayload::Link {
                url: HttpUrl::parse("https://docs.rs/gpui").expect("valid url"),
            },
            false,
        );
        let link_actions = build_context_actions(&link_item, "Windows Terminal");
        assert!(
            link_actions
                .iter()
                .any(|a| a.kind == ActionKind::OpenInBrowser && a.label == "Open in Browser")
        );
        assert!(
            !link_actions
                .iter()
                .any(|a| a.kind == ActionKind::PasteFilePaths)
        );
        assert!(
            !link_actions
                .iter()
                .any(|a| a.kind == ActionKind::RevealInExplorer)
        );
        assert_eq!(link_actions[0].label, "Paste to Windows Terminal");
        assert_eq!(link_actions[0].shortcut, Some("Enter"));

        let file_item = make_item(
            ContentType::File,
            ClipPayload::File {
                paths: vec![PathBuf::from(r"C:\Temp\spec.md")],
                total_size: Some(42),
            },
            false,
        );
        let file_actions = build_context_actions(&file_item, "VS Code");
        assert!(file_actions.iter().any(|a| {
            a.kind == ActionKind::PasteFilePaths
                && a.label == "Paste File Paths"
                && a.shortcut == Some("Shift+Enter")
        }));
        assert!(file_actions.iter().any(|a| {
            a.kind == ActionKind::RevealInExplorer && a.label == "Reveal in Explorer"
        }));
        assert!(
            !file_actions
                .iter()
                .any(|a| a.kind == ActionKind::OpenInBrowser)
        );

        let unpinned_text = make_item(
            ContentType::Text,
            ClipPayload::Text {
                text: "hello".to_owned(),
                char_count: 5,
                word_count: 1,
            },
            false,
        );
        let unpinned_actions = build_context_actions(&unpinned_text, "Notepad");
        assert!(unpinned_actions.iter().any(|a| {
            a.kind == ActionKind::TogglePin
                && a.label == "Pin Entry"
                && a.shortcut == Some("Ctrl+Shift+P")
        }));
        assert!(unpinned_actions.iter().any(|a| {
            a.kind == ActionKind::DeleteEntry
                && a.label == "Delete Entry"
                && a.shortcut == Some("Ctrl+Delete")
        }));
        assert!(unpinned_actions.iter().any(|a| {
            a.kind == ActionKind::DeleteAllEntries
                && a.label == "Delete All Entries"
                && a.shortcut == Some("Ctrl+Shift+Delete")
        }));
        assert!(unpinned_actions.iter().any(|a| {
            a.kind == ActionKind::OpenSettings
                && a.label == "Settings..."
                && a.shortcut == Some("Ctrl+,")
        }));

        let pinned_text = make_item(
            ContentType::Text,
            ClipPayload::Text {
                text: "pinned".to_owned(),
                char_count: 6,
                word_count: 1,
            },
            true,
        );
        let pinned_actions = build_context_actions(&pinned_text, "Notepad");
        assert!(pinned_actions.iter().any(|a| {
            a.kind == ActionKind::TogglePin
                && a.label == "Unpin Entry"
                && a.shortcut == Some("Ctrl+Shift+P")
        }));
    }

    #[test]
    fn test_action_panel_fuzzy_filter() {
        let file_item = make_item(
            ContentType::File,
            ClipPayload::File {
                paths: vec![PathBuf::from(r"C:\Temp\spec.md")],
                total_size: Some(42),
            },
            false,
        );
        let actions = build_context_actions(&file_item, "Windows Terminal");

        let pin_matches = filter_actions(&actions, "pin");
        assert!(
            pin_matches.iter().any(|a| a.label == "Pin Entry"),
            "expected 'pin' to match Pin Entry, got {pin_matches:?}"
        );
        assert!(
            pin_matches.iter().all(|a| a.kind == ActionKind::TogglePin),
            "expected 'pin' to avoid unrelated actions, got {pin_matches:?}"
        );

        let pinned_item = make_item(
            ContentType::Text,
            ClipPayload::Text {
                text: "pinned".to_owned(),
                char_count: 6,
                word_count: 1,
            },
            true,
        );
        let unpin_matches = filter_actions(&build_context_actions(&pinned_item, "Notepad"), "pin");
        assert!(unpin_matches.iter().any(|a| a.label == "Unpin Entry"));

        let expl_matches = filter_actions(&actions, "expl");
        assert_eq!(expl_matches.len(), 1);
        assert_eq!(expl_matches[0].label, "Reveal in Explorer");

        let acronym_matches = filter_actions(&actions, "revex");
        assert_eq!(acronym_matches.len(), 1);
        assert_eq!(acronym_matches[0].label, "Reveal in Explorer");
    }
}
