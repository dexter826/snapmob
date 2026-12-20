use gpui::{
    App, ClickEvent, FontWeight, IntoElement, ParentElement, Styled, Window, div, prelude::*, px,
};

use crate::{
    coordinator::{NotificationKind, UiNotification},
    ui::theme::ThemePalette,
};

#[allow(clippy::too_many_arguments, clippy::fn_params_excessive_bools)]
pub fn render_footer_bar(
    active_target_name: Option<&str>,
    has_selection: bool,
    is_paused: bool,
    is_actions_open: bool,
    show_actions: bool,
    notification: Option<&UiNotification>,
    palette: &ThemePalette,
    on_actions_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let paste_label = match active_target_name {
        Some(name) if !name.is_empty() => format!("Paste to {name}"),
        _ => "Paste".to_owned(),
    };

    let left_status = if let Some(notice) = notification {
        render_notification_pill(notice, palette).into_any_element()
    } else {
        render_brand_status(is_paused, palette).into_any_element()
    };

    let right_hints = if show_actions {
        render_action_hints(
            &paste_label,
            has_selection,
            is_actions_open,
            palette,
            on_actions_click,
        )
        .into_any_element()
    } else {
        render_close_hint(palette).into_any_element()
    };

    div()
        .h(px(36.0))
        .w_full()
        .px_3()
        .bg(palette.surface_elevated)
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(left_status)
        .child(right_hints)
}

fn render_close_hint(palette: &ThemePalette) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(keycap("Esc", palette))
        .child(
            div()
                .text_size(px(11.5))
                .text_color(palette.text_muted)
                .child("to close"),
        )
}

fn render_notification_pill(notice: &UiNotification, palette: &ThemePalette) -> impl IntoElement {
    let color = match notice.kind {
        NotificationKind::Info => palette.accent,
        NotificationKind::Warning => palette.warning,
        NotificationKind::Error => palette.danger,
    };
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .w(px(6.0))
                .h(px(6.0))
                .flex_shrink_0()
                .rounded_full()
                .bg(color),
        )
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(color)
                .child(notice.message.clone()),
        )
}

fn render_brand_status(is_paused: bool, palette: &ThemePalette) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .w(px(7.0))
                .h(px(7.0))
                .rounded(px(2.0))
                .bg(if is_paused {
                    palette.warning
                } else {
                    palette.accent
                }),
        )
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.text_secondary)
                .child("RayMOB"),
        )
        .when(is_paused, |el| {
            el.child(
                div()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(palette.warning.opacity(0.18))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.warning)
                    .child("Paused"),
            )
        })
}

fn render_action_hints(
    paste_label: &str,
    has_selection: bool,
    is_actions_open: bool,
    palette: &ThemePalette,
    on_actions_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let hover = palette.hover_bg;
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap_3()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if has_selection {
                            palette.text_primary
                        } else {
                            palette.text_muted
                        })
                        .child(paste_label.to_owned()),
                )
                .child(keycap("↵", palette)),
        )
        .child(div().w(px(1.0)).h(px(14.0)).bg(palette.border))
        .child(
            div()
                .id("footer-actions-btn")
                .px(px(6.0))
                .py(px(3.0))
                .rounded(px(5.0))
                .bg(if is_actions_open {
                    palette.selection_bg
                } else {
                    gpui::transparent_black()
                })
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .on_click(on_actions_click)
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(if is_actions_open {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if is_actions_open {
                            palette.accent
                        } else {
                            palette.text_secondary
                        })
                        .child("Actions"),
                )
                .child(keycap("^K", palette)),
        )
}

pub(crate) fn keycap(label: &str, palette: &ThemePalette) -> impl IntoElement {
    div()
        .px(px(5.0))
        .py(px(1.0))
        .rounded(px(4.0))
        .bg(palette.keycap_bg)
        .border_1()
        .border_color(palette.border)
        .text_size(px(10.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette.text_secondary)
        .child(label.to_owned())
}
