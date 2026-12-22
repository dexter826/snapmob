mod render;
mod sections;
mod validation;

use std::rc::Rc;

use gpui::{App, Entity, Window, prelude::*};
use gpui_component::input::InputState;
use snapmob_core::config::{BackdropMode, Config, ThemeMode};
use snapmob_core::domain::HttpUrl;

pub use render::render_settings_view;
pub use validation::{append_excluded_app, parse_positive_setting};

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsAction {
    Back,
    SetRetentionDays(u32),
    SetMaxItems(u32),
    SetMaxImageMb(u32),
    SetThemeMode(ThemeMode),
    SetBackdropMode(BackdropMode),
    ToggleLaunchAtStartup,
    ToggleFetchLinkPreviews,
    ToggleCheckForUpdates,
    CheckForUpdates,
    OpenReleasePage,
    ToggleRecordHotkey,
    ResetHotkey,
    AddExcludedApp,
    RemoveExcludedApp(usize),
    ApplyMaxItems,
    ApplyMaxImageMb,
    OpenClearHistoryConfirm,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateCheckUiState {
    Idle,
    Checking,
    UpToDate,
    Failed,
    Available { version: String, url: HttpUrl },
}

pub struct SettingsPanelState {
    pub update_status: UpdateCheckUiState,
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
            update_status: UpdateCheckUiState::Idle,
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
        self.sync_numeric_inputs_from_config(config, window, cx);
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
