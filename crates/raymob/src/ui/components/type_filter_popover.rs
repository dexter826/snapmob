use std::rc::Rc;

use gpui::{
    App, ClickEvent, FontWeight, IntoElement, MouseButton, MouseDownEvent, ParentElement, Styled,
    Window, div, prelude::*, px,
};
use raymob_core::domain::{ContentType, TypeFilter};

use crate::ui::{components::search_bar::type_filter_label, theme::ThemePalette};

pub type FilterSelectCallback = Rc<dyn Fn(TypeFilter, &mut Window, &mut App)>;

pub const TYPE_FILTER_OPTIONS: [TypeFilter; 7] = [
    TypeFilter::All,
    TypeFilter::Text,
    TypeFilter::Image,
    TypeFilter::File,
    TypeFilter::Link,
    TypeFilter::Email,
    TypeFilter::Color,
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TypeFilterPopoverState {
    highlighted_index: usize,
}

impl TypeFilterPopoverState {
    #[must_use]
    pub fn from_active(filter: TypeFilter) -> Self {
        let idx = TYPE_FILTER_OPTIONS
            .iter()
            .position(|option| *option == filter)
            .unwrap_or(0);
        Self {
            highlighted_index: idx,
        }
    }

    pub fn move_prev(&mut self) {
        if self.highlighted_index == 0 {
            self.highlighted_index = TYPE_FILTER_OPTIONS.len() - 1;
        } else {
            self.highlighted_index -= 1;
        }
    }

    pub fn move_next(&mut self) {
        self.highlighted_index = (self.highlighted_index + 1) % TYPE_FILTER_OPTIONS.len();
    }

    #[must_use]
    pub const fn highlighted_filter(self) -> TypeFilter {
        TYPE_FILTER_OPTIONS[self.highlighted_index]
    }
}

pub fn render_type_filter_popover(
    state: TypeFilterPopoverState,
    active_filter: TypeFilter,
    palette: &ThemePalette,
    on_select: &FilterSelectCallback,
    on_dismiss: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let rows = TYPE_FILTER_OPTIONS
        .iter()
        .enumerate()
        .map(|(idx, &option)| {
            render_filter_option_row(
                idx,
                option,
                option == active_filter,
                idx == state.highlighted_index,
                palette,
                Rc::clone(on_select),
            )
        });

    div()
        .id("type-filter-backdrop")
        .absolute()
        .inset_0()
        .on_mouse_down(MouseButton::Left, on_dismiss)
        .child(
            div()
                .id("type-filter-popover")
                .absolute()
                .top(px(46.0))
                .right(px(12.0))
                .w(px(196.0))
                .p(px(6.0))
                .rounded(px(8.0))
                .bg(palette.surface_elevated)
                .border_1()
                .border_color(palette.border)
                .shadow_lg()
                .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                    cx.stop_propagation();
                })
                .flex()
                .flex_col()
                .gap(px(2.0))
                .children(rows),
        )
}

fn render_filter_option_row(
    idx: usize,
    option: TypeFilter,
    is_active: bool,
    is_highlighted: bool,
    palette: &ThemePalette,
    on_select: FilterSelectCallback,
) -> impl IntoElement {
    let row_bg = if is_highlighted {
        palette.selection_bg
    } else {
        gpui::transparent_black()
    };
    let dot_color = filter_dot_color(option, palette);
    let hover = palette.hover_bg;

    div()
        .id(("type-filter-opt", idx))
        .h(px(30.0))
        .px(px(10.0))
        .rounded(px(6.0))
        .bg(row_bg)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .on_click(move |_event: &ClickEvent, window, cx| {
            on_select(option, window, cx);
        })
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(dot_color))
                .child(
                    div()
                        .text_xs()
                        .font_weight(if is_active || is_highlighted {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if is_active || is_highlighted {
                            palette.text_primary
                        } else {
                            palette.text_secondary
                        })
                        .child(type_filter_label(option)),
                ),
        )
        .when(is_active, |el| {
            el.child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(palette.accent)
                    .child("✓"),
            )
        })
}

const fn filter_dot_color(option: TypeFilter, palette: &ThemePalette) -> gpui::Hsla {
    match option {
        TypeFilter::All => palette.accent,
        TypeFilter::Text => palette.badge_color(ContentType::Text),
        TypeFilter::Image => palette.badge_color(ContentType::Image),
        TypeFilter::File => palette.badge_color(ContentType::File),
        TypeFilter::Link => palette.badge_color(ContentType::Link),
        TypeFilter::Email => palette.badge_color(ContentType::Email),
        TypeFilter::Color => palette.badge_color(ContentType::Color),
    }
}

#[cfg(test)]
mod tests {
    use raymob_core::domain::TypeFilter;

    use super::TypeFilterPopoverState;

    #[test]
    fn test_type_filter_popover_navigation_wraps_cleanly() {
        let mut state = TypeFilterPopoverState::from_active(TypeFilter::All);
        assert_eq!(state.highlighted_filter(), TypeFilter::All);

        state.move_prev();
        assert_eq!(state.highlighted_filter(), TypeFilter::Color);

        state.move_next();
        assert_eq!(state.highlighted_filter(), TypeFilter::All);

        state.move_next();
        assert_eq!(state.highlighted_filter(), TypeFilter::Text);
    }
}
