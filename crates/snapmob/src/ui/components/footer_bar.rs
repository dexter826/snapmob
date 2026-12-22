use std::sync::Arc;

use gpui::{
    App, ClickEvent, FontWeight, IntoElement, ObjectFit, ParentElement, RenderImage, Styled,
    StyledImage, Window, div, img, prelude::*, px,
};

use crate::{
    coordinator::{NotificationKind, UiNotification},
    ui::theme::ThemePalette,
};

#[derive(Clone, Copy, Debug)]
pub enum FooterActionsMode {
    CloseHint,
    Actions { has_selection: bool, is_open: bool },
}

pub struct FooterBarProps<'a> {
    pub active_target_name: Option<&'a str>,
    pub is_paused: bool,
    pub is_app_menu_open: bool,
    pub actions_mode: FooterActionsMode,
    pub notification: Option<&'a UiNotification>,
    pub brand_icon: Option<&'a Arc<RenderImage>>,
}

pub fn render_footer_bar(
    props: &FooterBarProps<'_>,
    palette: &ThemePalette,
    on_brand_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_actions_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let left_status = div()
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .gap_2()
        .child(render_brand_status(
            props.brand_icon,
            props.is_paused,
            props.is_app_menu_open,
            palette,
            on_brand_click,
        ))
        .when_some(props.notification, |el, notice| {
            el.child(render_notification_pill(notice, palette))
        });

    let right_hints = match props.actions_mode {
        FooterActionsMode::Actions {
            has_selection,
            is_open,
        } => {
            let paste_label = match props.active_target_name {
                Some(name) if !name.is_empty() => format!("Paste to {name}"),
                _ => "Paste".to_owned(),
            };
            render_action_hints(
                paste_label,
                has_selection,
                is_open,
                palette,
                on_actions_click,
            )
            .into_any_element()
        }
        FooterActionsMode::CloseHint => render_close_hint(palette).into_any_element(),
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

pub fn render_update_notice(
    notice: &UiNotification,
    palette: &ThemePalette,
    on_view_update: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let hover = palette.hover_bg;
    div()
        .min_h(px(30.0))
        .px_3()
        .bg(palette.surface_elevated)
        .border_t_1()
        .border_color(palette.border)
        .flex()
        .items_center()
        .gap_3()
        .child(render_notification_pill(notice, palette))
        .child(
            div()
                .id("view-update-notice")
                .flex_shrink_0()
                .px_2()
                .py_1()
                .rounded(px(4.0))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.accent)
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .on_click(on_view_update)
                .child("View update"),
        )
        .child(
            div()
                .id("dismiss-update-notice")
                .flex_shrink_0()
                .px_2()
                .py_1()
                .rounded(px(4.0))
                .text_xs()
                .text_color(palette.text_secondary)
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .on_click(on_dismiss)
                .child("Dismiss"),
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

fn render_brand_status(
    brand_icon: Option<&Arc<RenderImage>>,
    is_paused: bool,
    is_app_menu_open: bool,
    palette: &ThemePalette,
    on_brand_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let hover = palette.hover_bg;
    let brand_mark = if let Some(brand_img) = brand_icon {
        img(Arc::clone(brand_img))
            .w(px(16.0))
            .h(px(16.0))
            .object_fit(ObjectFit::Contain)
            .flex_shrink_0()
            .when(is_paused, |el| el.opacity(0.65))
            .into_any_element()
    } else {
        div()
            .w(px(16.0))
            .h(px(16.0))
            .rounded(px(3.0))
            .bg(if is_paused {
                palette.warning
            } else {
                palette.accent
            })
            .into_any_element()
    };

    div()
        .id("footer-brand-btn")
        .flex_shrink_0()
        .px(px(6.0))
        .py(px(3.0))
        .rounded(px(5.0))
        .bg(if is_app_menu_open {
            palette.selection_bg
        } else {
            gpui::transparent_black()
        })
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .on_click(on_brand_click)
        .flex()
        .items_center()
        .gap_2()
        .child(brand_mark)
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if is_app_menu_open {
                    palette.text_primary
                } else {
                    palette.text_secondary
                })
                .child("SnapMOB"),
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
    paste_label: String,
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
                        .child(paste_label),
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
                .child(keycap("Ctrl+K", palette)),
        )
}

pub(crate) fn keycap(label: &'static str, palette: &ThemePalette) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .whitespace_nowrap()
        .px(px(5.0))
        .py(px(1.0))
        .rounded(px(4.0))
        .bg(palette.keycap_bg)
        .border_1()
        .border_color(palette.border)
        .font_family(palette.mono_font)
        .text_size(px(10.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette.text_secondary)
        .child(label)
}
