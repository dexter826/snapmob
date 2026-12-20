use gpui::{
    App, ClickEvent, Entity, IntoElement, ParentElement, Styled, Window, div, prelude::*, px,
};
use gpui_component::input::{Input, InputState};
use snapmob_core::domain::TypeFilter;

use crate::ui::{
    assets::{UiIcon, render_icon, type_filter_icon},
    components::footer_bar::keycap,
    theme::ThemePalette,
};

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

pub fn render_search_bar(
    search_input: &Entity<InputState>,
    filter: TypeFilter,
    is_filter_open: bool,
    palette: &ThemePalette,
    on_filter_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let filter_active = filter != TypeFilter::All || is_filter_open;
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
                .child(render_icon(UiIcon::Search, 15.0, palette.text_muted)),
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
                .child(render_icon(type_filter_icon(filter), 13.5, pill_text))
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(pill_text)
                        .child(type_filter_label(filter)),
                )
                .child(render_icon(UiIcon::ChevronDown, 12.0, palette.text_muted))
                .child(keycap("Ctrl+P", palette)),
        )
}
