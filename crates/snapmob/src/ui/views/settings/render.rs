use std::rc::Rc;

use gpui::{
    App, ClickEvent, Entity, FontWeight, IntoElement, ParentElement, Styled, Window, div,
    prelude::*, px,
};
use gpui_component::input::{Input, InputState};
use snapmob_core::{config::Config, ports::HotkeyBackendKind};

use super::{
    SettingsAction, SettingsActionCallback, SettingsPanelState,
    sections::{
        render_appearance_section, render_danger_section, render_hotkey_section,
        render_privacy_section, render_retention_section, render_system_section,
    },
};
use crate::ui::{components::footer_bar::keycap, theme::ThemePalette};

pub fn render_settings_view(
    config: &Config,
    active_hotkey_backend: Option<HotkeyBackendKind>,
    state: &SettingsPanelState,
    palette: &ThemePalette,
    on_action: &SettingsActionCallback,
) -> impl IntoElement {
    div()
        .id("settings-view-root")
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(render_settings_header(palette, Rc::clone(on_action)))
        .child(div().h(px(1.0)).w_full().bg(palette.border))
        .child(
            div()
                .id("settings-scroll-body")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(px(20.0))
                .py(px(16.0))
                .flex()
                .flex_col()
                .gap(px(16.0))
                .child(render_hotkey_section(
                    config,
                    active_hotkey_backend,
                    state,
                    palette,
                    on_action,
                ))
                .child(render_retention_section(config, state, palette, on_action))
                .child(render_appearance_section(config, palette, on_action))
                .child(render_privacy_section(config, state, palette, on_action))
                .child(render_system_section(
                    config,
                    state,
                    palette,
                    Rc::clone(on_action),
                ))
                .child(render_danger_section(palette, Rc::clone(on_action))),
        )
}

fn render_settings_header(
    palette: &ThemePalette,
    on_action: SettingsActionCallback,
) -> impl IntoElement {
    let hover = palette.hover_bg;
    div()
        .h(px(48.0))
        .w_full()
        .px_4()
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .id("settings-back-btn")
                        .h(px(28.0))
                        .px(px(10.0))
                        .rounded(px(6.0))
                        .bg(palette.surface_subtle)
                        .border_1()
                        .border_color(palette.border)
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .on_click(move |_event: &ClickEvent, window, cx| {
                            on_action(SettingsAction::Back, window, cx);
                        })
                        .flex()
                        .items_center()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .child("← Back"),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child("Settings"),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(palette.text_muted)
                        .child("Close"),
                )
                .child(keycap("Esc", palette)),
        )
}

pub(super) fn settings_card(
    title: &'static str,
    subtitle: Option<&'static str>,
    palette: &ThemePalette,
    content: impl IntoElement,
) -> impl IntoElement {
    div()
        .p(px(14.0))
        .rounded(px(8.0))
        .bg(palette.surface_elevated)
        .border_1()
        .border_color(palette.border)
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(title),
                )
                .when_some(subtitle, |el, text| {
                    el.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(palette.text_muted)
                            .child(text),
                    )
                }),
        )
        .child(content)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_numeric_setting_row(
    label: &'static str,
    chips: impl IntoIterator<Item = impl IntoElement>,
    input: &Entity<InputState>,
    error: Option<&str>,
    apply_btn_id: &'static str,
    palette: &ThemePalette,
    on_apply: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let hover = palette.hover_bg;
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(field_label(label, palette))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(div().flex().flex_wrap().gap(px(6.0)).children(chips))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .w(px(86.0))
                                .h(px(28.0))
                                .px(px(6.0))
                                .rounded(px(6.0))
                                .bg(palette.surface_control)
                                .border_1()
                                .border_color(palette.border)
                                .flex()
                                .items_center()
                                .child(Input::new(input).appearance(false).bordered(false)),
                        )
                        .child(
                            div()
                                .id(apply_btn_id)
                                .h(px(28.0))
                                .px(px(10.0))
                                .rounded(px(6.0))
                                .bg(palette.surface_subtle)
                                .border_1()
                                .border_color(palette.border)
                                .cursor_pointer()
                                .hover(move |style| style.bg(hover))
                                .on_click(on_apply)
                                .flex()
                                .items_center()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text_primary)
                                .child("Apply"),
                        ),
                ),
        )
        .when_some(error, |el, msg| {
            el.child(
                div()
                    .text_size(px(11.0))
                    .text_color(palette.danger)
                    .child(msg.to_owned()),
            )
        })
}

pub(super) fn field_label(text: &'static str, palette: &ThemePalette) -> impl IntoElement {
    div()
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette.text_secondary)
        .child(text)
}

pub(super) fn option_chip(
    id: (&'static str, usize),
    label: &'static str,
    is_active: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let hover = palette.hover_bg;
    div()
        .id(id)
        .h(px(28.0))
        .px(px(10.0))
        .rounded(px(6.0))
        .bg(if is_active {
            palette.selection_bg
        } else {
            palette.surface_control
        })
        .border_1()
        .border_color(if is_active {
            palette.accent
        } else {
            palette.border
        })
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .on_click(on_click)
        .flex()
        .items_center()
        .text_xs()
        .font_weight(if is_active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(if is_active {
            palette.accent
        } else {
            palette.text_secondary
        })
        .child(label)
}

pub(super) fn toggle_row(
    id: &'static str,
    title: &'static str,
    subtitle: Option<&'static str>,
    enabled: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let hover = palette.hover_bg;
    div()
        .id(id)
        .min_h(px(34.0))
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(6.0))
        .bg(palette.surface_control)
        .border_1()
        .border_color(palette.border)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .on_click(on_click)
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .child(title),
                )
                .when_some(subtitle, |el, text| {
                    el.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(palette.text_muted)
                            .child(text),
                    )
                }),
        )
        .child(
            div()
                .flex_shrink_0()
                .px(px(10.0))
                .py(px(3.0))
                .rounded(px(999.0))
                .bg(if enabled {
                    palette.accent.opacity(0.24)
                } else {
                    palette.surface_subtle
                })
                .border_1()
                .border_color(if enabled {
                    palette.accent
                } else {
                    palette.border
                })
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if enabled {
                    palette.accent
                } else {
                    palette.text_muted
                })
                .child(if enabled { "On" } else { "Off" }),
        )
}
