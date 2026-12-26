use std::rc::Rc;

use gpui::{Entity, FontWeight, IntoElement, ParentElement, Styled, div, prelude::*, px};
use gpui_component::input::{Input, InputState};
use snapmob_core::{
    config::{BackdropMode, Config, ThemeMode},
    domain::ExeName,
    ports::HotkeyBackendKind,
};

use super::{
    MAX_IMAGE_MB_PRESETS, MAX_ITEMS_PRESETS, RETENTION_DAY_PRESETS, SettingsAction,
    SettingsActionCallback, SettingsPanelState, UpdateCheckStatus,
    render::{field_label, option_chip, render_numeric_setting_row, settings_card, toggle_row},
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
        Some("Shortcut to open or hide SnapMOB from any application."),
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
        let active = config.history.retention_days == days;
        let cb = Rc::clone(on_action);
        option_chip(
            ("ret-days", days as usize),
            label,
            active,
            palette,
            move |_, window, cx| {
                cb(SettingsAction::SetRetentionDays(days), window, cx);
            },
        )
    });

    let max_items_chips = MAX_ITEMS_PRESETS.iter().map(|&(count, label)| {
        let active = config.history.max_items == count;
        let cb = Rc::clone(on_action);
        option_chip(
            ("max-items", count as usize),
            label,
            active,
            palette,
            move |_, window, cx| {
                cb(SettingsAction::SetMaxItems(count), window, cx);
            },
        )
    });

    let max_img_chips = MAX_IMAGE_MB_PRESETS.iter().map(|&(mb, label)| {
        let active = config.history.max_image_mb == mb;
        let cb = Rc::clone(on_action);
        option_chip(
            ("max-img", mb as usize),
            label,
            active,
            palette,
            move |_, window, cx| {
                cb(SettingsAction::SetMaxImageMb(mb), window, cx);
            },
        )
    });

    let apply_items = Rc::clone(on_action);
    let apply_img = Rc::clone(on_action);

    settings_card(
        "History Retention",
        Some("Pinned items stay in history."),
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
            let cb = Rc::clone(on_action);
            option_chip(
                ("theme-mode", idx),
                label,
                config.appearance.theme == mode,
                palette,
                move |_, window, cx| {
                    cb(SettingsAction::SetThemeMode(mode), window, cx);
                },
            )
        });

    let backdrop_chips = backdrop_modes
        .into_iter()
        .enumerate()
        .map(|(idx, (mode, label))| {
            let cb = Rc::clone(on_action);
            option_chip(
                ("backdrop-mode", idx),
                label,
                config.appearance.backdrop == mode,
                palette,
                move |_, window, cx| {
                    cb(SettingsAction::SetBackdropMode(mode), window, cx);
                },
            )
        });

    settings_card(
        "Appearance",
        None,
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
        .map(|(idx, exe)| render_excluded_app_row(idx, exe, palette, Rc::clone(on_action)));

    let list_el = if config.privacy.excluded_apps.is_empty() {
        div()
            .text_xs()
            .text_color(palette.text_muted)
            .child("No excluded apps")
            .into_any_element()
    } else {
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .children(app_rows)
            .into_any_element()
    };

    let toggle_previews = Rc::clone(on_action);

    settings_card(
        "Privacy",
        None,
        palette,
        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(toggle_row(
                "link-previews-toggle-row",
                "Link previews",
                None,
                config.privacy.fetch_link_previews,
                palette,
                move |_, window, cx| {
                    toggle_previews(SettingsAction::ToggleFetchLinkPreviews, window, cx);
                },
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(field_label("Excluded apps", palette))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(palette.text_muted)
                            .child("Copies from these apps stay out of clipboard history."),
                    )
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
            ),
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
                .bg(palette.surface_control)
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
                .child("Add app"),
        )
}

fn render_excluded_app_row(
    idx: usize,
    exe: &ExeName,
    palette: &ThemePalette,
    on_action: SettingsActionCallback,
) -> impl IntoElement {
    let hover = palette.hover_bg;
    let exe_to_remove = exe.clone();
    div()
        .id(("excluded-app-row", idx))
        .h(px(30.0))
        .px(px(10.0))
        .rounded(px(6.0))
        .bg(palette.surface_control)
        .border_1()
        .border_color(palette.border)
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_xs()
                .text_color(palette.text_primary)
                .child(exe.as_str().to_owned()),
        )
        .child(
            div()
                .id(("excluded-app-rm", idx))
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .on_click(move |_, window, cx| {
                    on_action(
                        SettingsAction::RemoveExcludedApp(exe_to_remove.clone()),
                        window,
                        cx,
                    );
                })
                .text_size(px(11.0))
                .text_color(palette.danger)
                .child("Remove"),
        )
}

pub(super) fn render_system_section(
    config: &Config,
    state: &SettingsPanelState,
    palette: &ThemePalette,
    on_action: SettingsActionCallback,
) -> impl IntoElement {
    let startup_action = Rc::clone(&on_action);
    let updates_toggle_action = Rc::clone(&on_action);
    let check_action = Rc::clone(&on_action);

    let available_version = state
        .updates
        .available
        .as_ref()
        .map(|release| release.version_text.as_str());

    settings_card(
        "System",
        None,
        palette,
        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(toggle_row(
                "startup-toggle-row",
                "Start with Windows",
                None,
                config.system.launch_at_startup,
                palette,
                move |_, window, cx| {
                    startup_action(SettingsAction::ToggleLaunchAtStartup, window, cx);
                },
            ))
            .child(div().h(px(1.0)).bg(palette.border))
            .child(field_label("Updates", palette))
            .child(render_check_updates_row(state, palette, check_action))
            .child(toggle_row(
                "updates-toggle-row",
                "Automatically check for updates",
                None,
                config.system.check_for_updates,
                palette,
                move |_, window, cx| {
                    updates_toggle_action(SettingsAction::ToggleCheckForUpdates, window, cx);
                },
            ))
            .when_some(available_version, move |el, version| {
                el.child(render_update_available_row(version, palette, on_action))
            }),
    )
}

fn render_check_updates_row(
    state: &SettingsPanelState,
    palette: &ThemePalette,
    on_action: SettingsActionCallback,
) -> impl IntoElement {
    let hover = palette.hover_bg;
    let checking = matches!(
        state.updates.status,
        UpdateCheckStatus::Checking { manual: true }
    );
    let (status_text, status_danger) = match state.updates.status {
        UpdateCheckStatus::Idle | UpdateCheckStatus::Checking { manual: true } => (None, false),
        UpdateCheckStatus::Checking { manual: false } => (Some("Checking…"), false),
        UpdateCheckStatus::UpToDate => (Some(super::UP_TO_DATE_MESSAGE), false),
        UpdateCheckStatus::Failed(message) => (Some(message), true),
    };

    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.text_secondary)
                        .child(concat!("Version ", env!("CARGO_PKG_VERSION"))),
                )
                .child(
                    div()
                        .id("check-updates-btn")
                        .h(px(28.0))
                        .px(px(10.0))
                        .rounded(px(6.0))
                        .bg(palette.surface_subtle)
                        .border_1()
                        .border_color(palette.border)
                        .flex()
                        .items_center()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if checking {
                            palette.text_muted
                        } else {
                            palette.text_primary
                        })
                        .when(!checking, |el| {
                            el.cursor_pointer()
                                .hover(move |style| style.bg(hover))
                                .on_click(move |_, window, cx| {
                                    on_action(SettingsAction::CheckForUpdates, window, cx);
                                })
                        })
                        .child(if checking {
                            "Checking…"
                        } else {
                            "Check for updates"
                        }),
                ),
        )
        .when_some(status_text, |el, text| {
            el.child(
                div()
                    .text_size(px(11.0))
                    .text_color(if status_danger {
                        palette.danger
                    } else {
                        palette.text_secondary
                    })
                    .child(text),
            )
        })
}

fn render_update_available_row(
    version: &str,
    palette: &ThemePalette,
    on_action: SettingsActionCallback,
) -> impl IntoElement {
    let hover = palette.hover_bg;

    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_primary)
                .child(format!("SnapMOB {version} is available")),
        )
        .child(
            div()
                .id("update-download-btn")
                .h(px(28.0))
                .px(px(10.0))
                .rounded(px(6.0))
                .bg(palette.surface_subtle)
                .border_1()
                .border_color(palette.border)
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .on_click(move |_, window, cx| {
                    on_action(SettingsAction::OpenReleasePage, window, cx);
                })
                .flex()
                .items_center()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text_primary)
                .child("View update"),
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
