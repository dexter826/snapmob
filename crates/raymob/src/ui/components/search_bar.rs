use gpui::{
    App, ClickEvent, Entity, IntoElement, ParentElement, Styled, Window, div, prelude::*, px,
};
use gpui_component::input::{Input, InputState};
use raymob_core::domain::TypeFilter;

use crate::ui::theme::ThemePalette;

#[must_use]
pub const fn type_filter_label(filter: TypeFilter) -> &'static str {
    match filter {
        TypeFilter::All => "All Types",
        TypeFilter::Text => "Text",
        TypeFilter::Image => "Images",
        TypeFilter::File => "Files",
        TypeFilter::Link => "Links",
        TypeFilter::Email => "Emails",
        TypeFilter::Color => "Colors",
    }
}

#[must_use]
pub const fn next_type_filter(filter: TypeFilter) -> TypeFilter {
    match filter {
        TypeFilter::All => TypeFilter::Text,
        TypeFilter::Text => TypeFilter::Image,
        TypeFilter::Image => TypeFilter::File,
        TypeFilter::File => TypeFilter::Link,
        TypeFilter::Link => TypeFilter::Email,
        TypeFilter::Email => TypeFilter::Color,
        TypeFilter::Color => TypeFilter::All,
    }
}

pub fn render_search_bar(
    search_input: &Entity<InputState>,
    filter: TypeFilter,
    palette: &ThemePalette,
    on_filter_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let filter_active = filter != TypeFilter::All;
    let pill_bg = if filter_active {
        palette.selection_bg
    } else {
        palette.surface_subtle
    };
    let pill_text = if filter_active {
        palette.accent
    } else {
        palette.text_secondary
    };

    div()
        .h(px(48.0))
        .w_full()
        .px_3()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .w(px(22.0))
                .h(px(22.0))
                .flex()
                .items_center()
                .justify_center()
                .text_color(palette.text_muted)
                .text_sm()
                .child("⌕"),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(search_input).appearance(false).bordered(false)),
        )
        .child(
            div()
                .id("type-filter-pill")
                .flex()
                .items_center()
                .gap(px(6.0))
                .px(px(10.0))
                .h(px(28.0))
                .rounded(px(6.0))
                .bg(pill_bg)
                .border_1()
                .border_color(palette.border)
                .cursor_pointer()
                .hover({
                    let hover = palette.hover_bg;
                    move |style| style.bg(hover)
                })
                .on_click(on_filter_click)
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(pill_text)
                        .child(format!("{} ▾", type_filter_label(filter))),
                )
                .child(
                    div()
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .bg(palette.keycap_bg)
                        .text_color(palette.text_muted)
                        .text_size(px(10.0))
                        .child("^P"),
                ),
        )
}
