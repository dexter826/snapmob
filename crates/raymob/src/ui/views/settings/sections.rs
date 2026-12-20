use std::rc::Rc;

use gpui::{Entity, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px};
use gpui_component::input::{Input, InputState};
use raymob_core::{
    config::{BackdropMode, Config, ThemeMode},
    ports::HotkeyBackendKind,
};

use super::{
    MAX_IMAGE_MB_PRESETS, MAX_ITEMS_PRESETS, RETENTION_DAY_PRESETS, SettingsAction,
    SettingsActionCallback, SettingsPanelState,
    render::{field_label, option_chip, render_numeric_setting_row, settings_card},
};
use crate::ui::{components::hotkey_recorder::render_hotkey_recorder, theme::ThemePalette};

pub(super) fn render_hotkey_section(
    config: &Config,
    active_hotkey_backend: Option<HotkeyBackendKind>,
    state: &SettingsPanelState,
    palette: &ThemePalette,
    on_action: &SettingsActionCallback,
) -> impl IntoElement {
    let toggle_action = Rc::clone(on_action);
    let reset_action = Rc::clone(on_action);

    settings_card(
        "Global Hotkey",
        "Shortcut to open or hide RayMOB from any application. Win-key shortcuts use WH_KEYBOARD_LL; others use RegisterHotKey.",
        palette,
        render_hotkey_recorder(
            &config.hotkey,
            active_hotkey_backend,
            state.is_recording_hotkey,
            state.hotkey_error.as_deref(),
            palette,
            move |_event, window, cx| toggle_action(SettingsAction::ToggleRecordHotkey, window, cx),
            move |_event, window, cx| reset_action(SettingsAction::ResetHotkey, window, cx),
        ),
    )
}

pub(super) fn render_retention_section(
    config: &Config,
    state: &SettingsPanelState,
    palette: &ThemePalette,
    on_action: &SettingsActionCallback,
) -> impl IntoElement {
    let day_buttons = RETENTION_DAY_PRESETS.iter().map(|&(days, label)| {
        let mut next = config.clone();
        next.history.retention_days = days;
        let active = config.history.retention_days == days;
        let cb = Rc::clone(on_action);
        option_chip(
            ("ret-days", days as usize),
            label,
            active,
            palette,
            move |_, window, cx| {
                cb(SettingsAction::UpdateConfig(next.clone()), window, cx);
            },
        )
    });

    let max_items_chips = MAX_ITEMS_PRESETS.iter().map(|&(count, label)| {
        let mut next = config.clone();
        next.history.max_items = count;
        let active = config.history.max_items == count;
        let cb = Rc::clone(on_action);
        option_chip(
            ("max-items", count as usize),
            label,
            active,
            palette,
            move |_, window, cx| {
                cb(SettingsAction::UpdateConfig(next.clone()), window, cx);
            },
        )
    });

    let max_img_chips = MAX_IMAGE_MB_PRESETS.iter().map(|&(mb, label)| {
        let mut next = config.clone();
        next.history.max_image_mb = mb;
        let active = config.history.max_image_mb == mb;
        let cb = Rc::clone(on_action);
        option_chip(
            ("max-img", mb as usize),
            label,
            active,
            palette,
            move |_, window, cx| {
                cb(SettingsAction::UpdateConfig(next.clone()), window, cx);
            },
        )
    });

    let apply_items = Rc::clone(on_action);
    let apply_img = Rc::clone(on_action);

    settings_card(
        "History Retention",
        "Pinned entries are never removed by retention rules. Changes to retention limits apply immediately.",
        palette,
        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(field_label("Keep history for", palette))
                    .child(div().flex().flex_wrap().gap(px(6.0)).children(day_buttons)),
            )
            .child(render_numeric_setting_row(
                "Maximum items",
                max_items_chips,
                &state.max_items_input,
                state.max_items_error.as_deref(),
                "max-items-apply-btn",
                palette,
                move |_, window, cx| apply_items(SettingsAction::ApplyMaxItems, window, cx),
            ))
            .child(render_numeric_setting_row(
                "Maximum image size (MB)",
                max_img_chips,
                &state.max_image_mb_input,
                state.max_image_mb_error.as_deref(),
                "max-img-apply-btn",
                palette,
                move |_, window, cx| apply_img(SettingsAction::ApplyMaxImageMb, window, cx),
            )),
    )
}

pub(super) fn render_appearance_section(
    config: &Config,
    palette: &ThemePalette,
    on_action: &SettingsActionCallback,
) -> impl IntoElement {
    let theme_modes = [
        (ThemeMode::Dark, "Dark"),
        (ThemeMode::Light, "Light"),
        (ThemeMode::System, "System"),
    ];
    let backdrop_modes = [
        (BackdropMode::Mica, "Mica"),
        (BackdropMode::Acrylic, "Acrylic"),
        (BackdropMode::Solid, "Solid"),
    ];

    let theme_chips = theme_modes
        .into_iter()
        .enumerate()
        .map(|(idx, (mode, label))| {
            let mut next = config.clone();
            next.appearance.theme = mode;
            let cb = Rc::clone(on_action);
            option_chip(
                ("theme-mode", idx),
                label,
                config.appearance.theme == mode,
                palette,
                move |_, window, cx| {
                    cb(SettingsAction::UpdateConfig(next.clone()), window, cx);
                },
            )
        });

    let backdrop_chips = backdrop_modes
        .into_iter()
        .enumerate()
        .map(|(idx, (mode, label))| {
            let mut next = config.clone();
            next.appearance.backdrop = mode;
            let cb = Rc::clone(on_action);
            option_chip(
                ("backdrop-mode", idx),
                label,
                config.appearance.backdrop == mode,
                palette,
                move |_, window, cx| {
                    cb(SettingsAction::UpdateConfig(next.clone()), window, cx);
                },
            )
        });

    settings_card(
        "Appearance",
        "Choose RayMOB's color theme and Windows 11 window backdrop. Changes apply immediately.",
        palette,
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(field_label("Theme", palette))
                    .child(div().flex().gap(px(6.0)).children(theme_chips)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(field_label("Backdrop", palette))
                    .child(div().flex().gap(px(6.0)).children(backdrop_chips)),
            ),
    )
}

pub(super) fn render_privacy_section(
    config: &Config,
    state: &SettingsPanelState,
    palette: &ThemePalette,
    on_action: &SettingsActionCallback,
) -> impl IntoElement {
    let app_rows = config
        .privacy
        .excluded_apps
        .iter()
        .enumerate()
        .map(|(idx, exe)| {
            render_excluded_app_row(idx, exe.as_str(), palette, Rc::clone(on_action))
        });

    let list_el = if config.privacy.excluded_apps.is_empty() {
        div()
            .text_xs()
            .text_color(palette.text_muted)
            .child("No excluded applications configured")
            .into_any_element()
    } else {
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .children(app_rows)
            .into_any_element()
    };

    settings_card(
        "Privacy / Excluded Apps",
        "Clipboard copies originating from these executables are never recorded.",
        palette,
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(render_excluded_app_input_bar(
                &state.excluded_app_input,
                palette,
                Rc::clone(on_action),
            ))
            .when_some(state.excluded_app_error.as_deref(), |el, msg| {
                el.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(palette.danger)
                        .child(msg.to_owned()),
                )
            })
            .child(list_el),
    )
}

fn render_excluded_app_input_bar(
    input: &Entity<InputState>,
    palette: &ThemePalette,
    on_action: SettingsActionCallback,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .flex_1()
                .h(px(30.0))
                .px(px(8.0))
                .rounded(px(6.0))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .flex()
                .items_center()
                .child(Input::new(input).appearance(false).bordered(false)),
        )
        .child(
            div()
                .id("excluded-app-add-btn")
                .h(px(30.0))
                .px(px(12.0))
                .rounded(px(6.0))
                .bg(palette.accent.opacity(0.20))
                .border_1()
                .border_color(palette.accent.opacity(0.5))
                .cursor_pointer()
                .on_click(move |_, window, cx| {
                    on_action(SettingsAction::AddExcludedApp, window, cx);
                })
                .flex()
                .items_center()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.accent)
                .child("Add .exe"),
        )
}

fn render_excluded_app_row(
    idx: usize,
    exe_name: &str,
    palette: &ThemePalette,
    on_action: SettingsActionCallback,
) -> impl IntoElement {
    let hover = palette.hover_bg;
    div()
        .id(("excluded-app-row", idx))
        .h(px(30.0))
        .px(px(10.0))
        .rounded(px(6.0))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_xs()
                .text_color(palette.text_primary)
                .child(exe_name.to_owned()),
        )
        .child(
            div()
                .id(("excluded-app-rm", idx))
                .px(px(8.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .on_click(move |_, window, cx| {
                    on_action(SettingsAction::RemoveExcludedApp(idx), window, cx);
                })
                .text_size(px(11.0))
                .text_color(palette.danger)
                .child("Remove"),
        )
}

pub(super) fn render_system_section(
    config: &Config,
    palette: &ThemePalette,
    on_action: SettingsActionCallback,
) -> impl IntoElement {
    let enabled = config.system.launch_at_startup;
    let mut toggled = config.clone();
    toggled.system.launch_at_startup = !enabled;

    settings_card(
        "System",
        "Control whether RayMOB launches automatically when you sign in to Windows.",
        palette,
        div()
            .id("startup-toggle-row")
            .h(px(34.0))
            .px(px(10.0))
            .rounded(px(6.0))
            .bg(palette.surface)
            .border_1()
            .border_color(palette.border)
            .cursor_pointer()
            .on_click(move |_, window, cx| {
                on_action(SettingsAction::UpdateConfig(toggled.clone()), window, cx);
            })
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text_primary)
                    .child("Launch RayMOB at Windows Startup"),
            )
            .child(
                div()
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
            ),
    )
}

pub(super) fn render_danger_section(
    palette: &ThemePalette,
    on_action: SettingsActionCallback,
) -> impl IntoElement {
    div()
        .p(px(14.0))
        .rounded(px(8.0))
        .bg(palette.danger.opacity(0.08))
        .border_1()
        .border_color(palette.danger.opacity(0.35))
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.danger)
                        .child("Danger Zone"),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(palette.text_secondary)
                        .child("Permanently remove stored clipboard entries from this device."),
                ),
        )
        .child(
            div()
                .id("settings-clear-all-btn")
                .h(px(32.0))
                .px(px(12.0))
                .rounded(px(6.0))
                .bg(palette.danger.opacity(0.20))
                .border_1()
                .border_color(palette.danger.opacity(0.55))
                .cursor_pointer()
                .on_click(move |_, window, cx| {
                    on_action(SettingsAction::OpenClearHistoryConfirm, window, cx);
                })
                .flex()
                .items_center()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.danger)
                .child("Clear All History"),
        )
}
