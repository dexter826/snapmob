use std::rc::Rc;

use gpui::{
    App, ClickEvent, Entity, FontWeight, IntoElement, MouseDownEvent, ParentElement, Styled,
    Window, div, prelude::*, px,
};
use gpui_component::input::{Input, InputState};
use snapmob_core::domain::ContentType;

use crate::ui::{
    assets::{UiIcon, render_icon},
    components::{
        footer_bar::keycap,
        overlay_backdrop::{guard_overlay_card, render_overlay_backdrop},
    },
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

/// Builds the context-aware Action Panel command list synchronously from list metadata
/// per Spec Section 5.5.
#[must_use]
pub fn build_context_actions(
    content_type: ContentType,
    is_pinned: bool,
    active_app_name: &str,
) -> Vec<ActionDescriptor> {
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

    match content_type {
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

    let pin_label = if is_pinned {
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
    if pat.is_empty() {
        return Some(0);
    }
    if pat.len() > hay.len() {
        return None;
    }

    let word_starts: Vec<bool> = (0..hay.len()).map(|i| is_word_start(hay, i)).collect();
    let mut prev_dp: Vec<Option<i32>> = hay
        .iter()
        .enumerate()
        .map(|(i, &ch)| (ch == pat[0] && word_starts[i]).then_some(14))
        .collect();
    if !prev_dp.iter().any(Option::is_some) {
        return None;
    }
    let mut curr_dp: Vec<Option<i32>> = vec![None; hay.len()];

    for &pat_ch in &pat[1..] {
        curr_dp.fill(None);
        let mut best_before: Option<i32> = None;
        let mut any_match = false;

        for i in 0..hay.len() {
            if hay[i] == pat_ch {
                let mut best_here: Option<i32> = None;
                if i > 0
                    && let Some(prev_score) = prev_dp[i - 1]
                {
                    best_here = Some(prev_score.saturating_add(18));
                }
                if word_starts[i]
                    && let Some(prior_score) = best_before
                {
                    let boundary = prior_score.saturating_add(14);
                    best_here = Some(best_here.map_or(boundary, |cur| cur.max(boundary)));
                }
                if best_here.is_some() {
                    any_match = true;
                    curr_dp[i] = best_here;
                }
            }
            if let Some(prev_score) = prev_dp[i] {
                best_before = Some(best_before.map_or(prev_score, |cur| cur.max(prev_score)));
            }
        }

        if !any_match {
            return None;
        }
        std::mem::swap(&mut prev_dp, &mut curr_dp);
    }

    prev_dp.into_iter().flatten().max()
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

    let popover = guard_overlay_card(
        div()
            .id("action-panel-popover")
            .absolute()
            .bottom(px(42.0))
            .right(px(12.0))
            .w(px(300.0))
            .rounded(px(9.0))
            .bg(palette.surface_overlay)
            .border_1()
            .border_color(palette.border)
            .shadow_lg()
            .overflow_hidden()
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
    );

    render_overlay_backdrop("action-panel-backdrop", on_dismiss, popover)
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
    use snapmob_core::domain::ContentType;

    use super::{
        ActionDescriptor, ActionKind, build_context_actions, build_empty_context_actions,
        filter_actions, is_word_start, word_boundary_subsequence_score,
    };
    use crate::ui::assets::UiIcon;

    fn recursive_reference_score(hay: &[char], pat: &[char]) -> Option<i32> {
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

    #[test]
    fn test_context_actions_match_all_content_types_and_pin_state() {
        let link_actions = build_context_actions(ContentType::Link, false, "Windows Terminal");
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

        let file_actions = build_context_actions(ContentType::File, false, "VS Code");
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

        for plain_type in [
            ContentType::Text,
            ContentType::Image,
            ContentType::Email,
            ContentType::Color,
        ] {
            let unpinned = build_context_actions(plain_type, false, "Notepad");
            assert_eq!(unpinned.len(), 6, "unexpected count for {plain_type:?}");
            assert!(!unpinned.iter().any(|a| matches!(
                a.kind,
                ActionKind::PasteFilePaths
                    | ActionKind::RevealInExplorer
                    | ActionKind::OpenInBrowser
            )));
            assert!(unpinned.iter().any(|a| {
                a.kind == ActionKind::TogglePin
                    && a.label == "Pin Entry"
                    && a.shortcut == Some("Ctrl+Shift+P")
            }));
            assert!(unpinned.iter().any(|a| {
                a.kind == ActionKind::DeleteEntry
                    && a.label == "Delete Entry"
                    && a.shortcut == Some("Ctrl+Delete")
            }));
            assert!(unpinned.iter().any(|a| {
                a.kind == ActionKind::DeleteAllEntries
                    && a.label == "Delete All Entries"
                    && a.shortcut == Some("Ctrl+Shift+Delete")
            }));
            assert!(unpinned.iter().any(|a| {
                a.kind == ActionKind::OpenSettings
                    && a.label == "Settings..."
                    && a.shortcut == Some("Ctrl+,")
            }));

            let pinned = build_context_actions(plain_type, true, "   ");
            assert_eq!(pinned[0].label, "Paste");
            assert!(pinned.iter().any(|a| {
                a.kind == ActionKind::TogglePin
                    && a.label == "Unpin Entry"
                    && a.shortcut == Some("Ctrl+Shift+P")
            }));
        }

        let empty_with_items = build_empty_context_actions(true);
        assert_eq!(empty_with_items.len(), 2);
        assert_eq!(empty_with_items[0].kind, ActionKind::DeleteAllEntries);
        assert_eq!(empty_with_items[1].kind, ActionKind::OpenSettings);

        let empty_without_items = build_empty_context_actions(false);
        assert_eq!(empty_without_items.len(), 1);
        assert_eq!(empty_without_items[0].kind, ActionKind::OpenSettings);
    }

    #[test]
    fn test_action_panel_fuzzy_filter() {
        let actions = build_context_actions(ContentType::File, false, "Windows Terminal");

        let pin_matches = filter_actions(&actions, "pin");
        assert!(
            pin_matches.iter().any(|a| a.label == "Pin Entry"),
            "expected 'pin' to match Pin Entry, got {pin_matches:?}"
        );
        assert!(
            pin_matches.iter().all(|a| a.kind == ActionKind::TogglePin),
            "expected 'pin' to avoid unrelated actions, got {pin_matches:?}"
        );

        let unpin_matches = filter_actions(
            &build_context_actions(ContentType::Text, true, "Notepad"),
            "pin",
        );
        assert!(unpin_matches.iter().any(|a| a.label == "Unpin Entry"));

        let expl_matches = filter_actions(&actions, "expl");
        assert_eq!(expl_matches.len(), 1);
        assert_eq!(expl_matches[0].label, "Reveal in Explorer");

        let acronym_matches = filter_actions(&actions, "revex");
        assert_eq!(acronym_matches.len(), 1);
        assert_eq!(acronym_matches[0].label, "Reveal in Explorer");
    }

    #[test]
    fn test_word_boundary_dp_matches_reference_scoring_semantics() {
        let cases = [
            ("reveal in explorer", "revex"),
            ("a b ab", "ab"),
            ("a-b a b", "a-b"),
            ("-a -a", "-a"),
            ("paste to alpha beta gamma", "ptabg"),
            ("copy to clipboard", "ctc"),
            ("copy to clipboard", "copc"),
            ("delete all entries", "dae"),
            ("delete all entries", "xyz"),
            ("ba", "a"),
            ("b a", "a"),
            ("a b c d", ""),
            ("short", "toolongpattern"),
        ];

        for (hay_str, pat_str) in cases {
            let hay: Vec<char> = hay_str.chars().collect();
            let pat: Vec<char> = pat_str.chars().collect();
            assert_eq!(
                word_boundary_subsequence_score(&hay, &pat),
                recursive_reference_score(&hay, &pat),
                "DP diverged from reference on hay={hay_str:?}, pat={pat_str:?}"
            );
        }

        // Single-character patterns only match at word starts.
        assert_eq!(word_boundary_subsequence_score(&['b', 'a'], &['a']), None);
        assert_eq!(
            word_boundary_subsequence_score(&['b', ' ', 'a'], &['a']),
            Some(14)
        );

        // Contiguous match (+18) strictly beats separated word-start match (+14).
        let contiguous: Vec<char> = "ab x".chars().collect();
        let separated: Vec<char> = "a b".chars().collect();
        let pat: Vec<char> = "ab".chars().collect();
        assert_eq!(word_boundary_subsequence_score(&contiguous, &pat), Some(32));
        assert_eq!(word_boundary_subsequence_score(&separated, &pat), Some(28));
    }

    #[test]
    fn test_filter_actions_handles_adversarial_repeated_words_in_linear_dp() {
        let repeated = format!("Paste to {}", vec!["a"; 30].join(" "));
        let actions = vec![ActionDescriptor::standard(
            ActionKind::PasteDefault,
            UiIcon::Paste,
            repeated,
            Some("Enter"),
        )];

        // Trailing mismatch forces full DP sweep; exponential recursion would hang here.
        let misses = filter_actions(&actions, "aaaaaaaaaaaaaaaz");
        assert_eq!(misses, Vec::new());

        let hits = filter_actions(&actions, "aaaaaaaaaaaaaaa");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].kind, ActionKind::PasteDefault);
    }
}
