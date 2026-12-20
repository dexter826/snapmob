use std::rc::Rc;

use gpui::{
    App, ClickEvent, Entity, FontWeight, IntoElement, ParentElement, Styled, Window, div,
    prelude::*, px,
};
use gpui_component::input::{Input, InputState};
use raymob_core::{
    config::{BackdropMode, Config, ThemeMode},
    domain::ExeName,
    ports::HotkeyBackendKind,
};

use crate::ui::{
    components::{footer_bar::keycap, hotkey_recorder::render_hotkey_recorder},
    theme::ThemePalette,
};

pub const RETENTION_DAY_PRESETS: [(u32, &str); 5] = [
    (7, "7 days"),
    (30, "30 days"),
    (90, "90 days"),
    (365, "365 days"),
    (0, "Unlimited"),
];

pub const MAX_ITEMS_PRESETS: [(u32, &str); 4] = [
    (1_000, "1,000"),
    (2_500, "2,500"),
    (5_000, "5,000"),
    (10_000, "10,000"),
];

pub const MAX_IMAGE_MB_PRESETS: [(u32, &str); 5] = [
    (5, "5 MB"),
    (10, "10 MB"),
    (25, "25 MB"),
    (50, "50 MB"),
    (100, "100 MB"),
];

pub type SettingsActionCallback = Rc<dyn Fn(SettingsAction, &mut Window, &mut App)>;

#[derive(Clone, Debug)]
pub enum SettingsAction {
    Back,
    UpdateConfig(Config),
    ToggleRecordHotkey,
    ResetHotkey,
    AddExcludedApp,
    RemoveExcludedApp(usize),
    ApplyMaxItems,
    ApplyMaxImageMb,
    OpenClearHistoryConfirm,
}

pub struct SettingsPanelState {
    pub is_recording_hotkey: bool,
    pub hotkey_error: Option<String>,
    pub excluded_app_input: Entity<InputState>,
    pub excluded_app_error: Option<String>,
    pub max_items_input: Entity<InputState>,
    pub max_items_error: Option<String>,
    pub max_image_mb_input: Entity<InputState>,
    pub max_image_mb_error: Option<String>,
}

impl SettingsPanelState {
    pub fn new(config: &Config, window: &mut Window, cx: &mut App) -> Self {
        let excluded_app_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("e.g. KeePassXC.exe"));
        let max_items_text = config.history.max_items.to_string();
        let max_items_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("5000");
            input.set_value(max_items_text, window, cx);
            input
        });
        let max_image_text = config.history.max_image_mb.to_string();
        let max_image_mb_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("25");
            input.set_value(max_image_text, window, cx);
            input
        });

        Self {
            is_recording_hotkey: false,
            hotkey_error: None,
            excluded_app_input,
            excluded_app_error: None,
            max_items_input,
            max_items_error: None,
            max_image_mb_input,
            max_image_mb_error: None,
        }
    }

    pub fn sync_from_config(&mut self, config: &Config, window: &mut Window, cx: &mut App) {
        self.is_recording_hotkey = false;
        self.hotkey_error = None;
        self.excluded_app_error = None;
        self.max_items_error = None;
        self.max_image_mb_error = None;

        let items_str = config.history.max_items.to_string();
        self.max_items_input
            .update(cx, |state, cx| state.set_value(items_str, window, cx));
        let image_str = config.history.max_image_mb.to_string();
        self.max_image_mb_input
            .update(cx, |state, cx| state.set_value(image_str, window, cx));
    }

    pub fn sync_numeric_inputs_from_config(
        &self,
        config: &Config,
        window: &mut Window,
        cx: &mut App,
    ) {
        let items_str = config.history.max_items.to_string();
        self.max_items_input
            .update(cx, |state, cx| state.set_value(items_str, window, cx));
        let image_str = config.history.max_image_mb.to_string();
        self.max_image_mb_input
            .update(cx, |state, cx| state.set_value(image_str, window, cx));
    }
}

/// Parses a positive integer setting value from user text input.
///
/// # Errors
/// Returns a concise English validation error when empty, non-numeric, zero, or out of range.
pub fn parse_positive_setting(raw: &str, field_name: &str, max_value: u32) -> Result<u32, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{field_name} is required"));
    }
    let parsed = trimmed
        .parse::<u32>()
        .map_err(|_| format!("{field_name} must be a positive whole number"))?;
    if parsed == 0 {
        return Err(format!("{field_name} must be greater than 0"));
    }
    if parsed > max_value {
        return Err(format!("{field_name} must be at most {max_value}"));
    }
    Ok(parsed)
}

/// Validates and appends a new excluded executable basename to `apps` (case-insensitive dedupe).
///
/// # Errors
/// Returns a concise English error if the executable name is invalid or already excluded.
pub fn append_excluded_app(apps: &[ExeName], raw_input: &str) -> Result<Vec<ExeName>, String> {
    let trimmed = raw_input.trim();
    let parsed = ExeName::parse(trimmed).map_err(|_| {
        "Enter a valid executable filename ending in .exe (e.g. 1Password.exe)".to_owned()
    })?;
    if apps
        .iter()
        .any(|existing| existing.as_str().eq_ignore_ascii_case(parsed.as_str()))
    {
        return Err(format!(
            "{} is already in the excluded list",
            parsed.as_str()
        ));
    }
    let mut next = apps.to_vec();
    next.push(parsed);
    Ok(next)
}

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
                .child(render_system_section(config, palette, Rc::clone(on_action)))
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

fn settings_card(
    title: &'static str,
    subtitle: &'static str,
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
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(palette.text_muted)
                        .child(subtitle),
                ),
        )
        .child(content)
}

fn render_hotkey_section(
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

fn render_retention_section(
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

#[allow(clippy::too_many_arguments)]
fn render_numeric_setting_row(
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
                                .bg(palette.surface)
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

fn render_appearance_section(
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

fn render_privacy_section(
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

fn render_system_section(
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

fn render_danger_section(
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

fn field_label(text: &'static str, palette: &ThemePalette) -> impl IntoElement {
    div()
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette.text_secondary)
        .child(text)
}

fn option_chip(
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
            palette.surface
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

#[cfg(test)]
mod tests {
    use raymob_core::domain::ExeName;

    use super::{append_excluded_app, parse_positive_setting};

    #[test]
    fn test_settings_input_validation_for_numbers_and_exe_names() {
        assert_eq!(
            parse_positive_setting("5000", "Max items", 100_000),
            Ok(5_000)
        );
        assert!(parse_positive_setting("0", "Max items", 100_000).is_err());
        assert!(parse_positive_setting("-5", "Max items", 100_000).is_err());
        assert!(parse_positive_setting("abc", "Max items", 100_000).is_err());
        assert!(parse_positive_setting("200000", "Max items", 100_000).is_err());

        let initial = vec![ExeName::parse("1Password.exe").expect("valid exe")];
        let added = append_excluded_app(&initial, "KeePassXC.exe").expect("valid add");
        assert_eq!(added.len(), 2);
        assert!(append_excluded_app(&initial, "1password.exe").is_err());
        assert!(append_excluded_app(&initial, "not_an_exe").is_err());
        assert!(append_excluded_app(&initial, r"C:\Apps\secret.exe").is_err());
    }
}
