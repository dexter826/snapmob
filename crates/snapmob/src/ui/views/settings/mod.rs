mod render;
mod sections;
mod validation;

use std::rc::Rc;

use gpui::{App, Entity, Window, prelude::*};
use gpui_component::input::InputState;
use snapmob_core::{
    config::{BackdropMode, Config, HistoryConfig, ThemeMode},
    domain::ExeName,
    services::{LatestRelease, UpdateCheckOutcome, cached_update_release},
};

use crate::coordinator::UiNotification;

pub use render::render_settings_view;
pub use validation::{parse_positive_setting, validate_new_excluded_app};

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

const UP_TO_DATE_MESSAGE: &str = "You're up to date.";

pub type SettingsActionCallback = Rc<dyn Fn(SettingsAction, &mut Window, &mut App)>;

#[derive(Clone, Debug, PartialEq, Eq)]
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
    RemoveExcludedApp(ExeName),
    ApplyMaxItems,
    ApplyMaxImageMb,
    OpenClearHistoryConfirm,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UpdateCheckStatus {
    #[default]
    Idle,
    Checking {
        manual: bool,
    },
    UpToDate,
    Failed(&'static str),
}

#[derive(Default)]
pub struct UpdateCheckUiState {
    pub status: UpdateCheckStatus,
    pub available: Option<LatestRelease>,
    pub release_notice: Option<UiNotification>,
}

impl UpdateCheckUiState {
    pub fn complete(
        &mut self,
        manual: bool,
        outcome: UpdateCheckOutcome,
    ) -> Option<UiNotification> {
        self.status = UpdateCheckStatus::Idle;
        let error = match outcome {
            UpdateCheckOutcome::UpToDate => {
                self.available = None;
                self.release_notice = None;
                if manual {
                    self.status = UpdateCheckStatus::UpToDate;
                }
                return manual.then(|| UiNotification::info(UP_TO_DATE_MESSAGE));
            }
            UpdateCheckOutcome::Available(release) => {
                self.release_notice = Some(UiNotification::info(format!(
                    "SnapMOB {} is available",
                    release.version_text
                )));
                self.available = Some(release);
                return None;
            }
            UpdateCheckOutcome::Failed => "Couldn't check for updates.",
            UpdateCheckOutcome::RateLimited => "Couldn't check for updates. Try again later.",
            UpdateCheckOutcome::ReleaseUnavailable => "Couldn't find update information.",
        };
        if manual {
            self.status = UpdateCheckStatus::Failed(error);
            return Some(UiNotification::error(error));
        }
        None
    }
}

/// Returns `(sync_max_items, sync_max_image_mb)` indicating which numeric Settings inputs
/// changed between `prev` and `next` so unrelated config saves never overwrite in-progress typing.
#[must_use]
pub const fn changed_numeric_fields(prev: &HistoryConfig, next: &HistoryConfig) -> (bool, bool) {
    (
        prev.max_items != next.max_items,
        prev.max_image_mb != next.max_image_mb,
    )
}

pub struct SettingsPanelState {
    pub updates: UpdateCheckUiState,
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
            updates: UpdateCheckUiState {
                available: config
                    .system
                    .available_update_version
                    .as_deref()
                    .and_then(|saved| cached_update_release(saved, env!("CARGO_PKG_VERSION"))),
                ..UpdateCheckUiState::default()
            },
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
        self.sync_max_items_input(config.history.max_items, window, cx);
        self.sync_max_image_mb_input(config.history.max_image_mb, window, cx);
    }

    pub fn sync_max_items_input(&mut self, max_items: u32, window: &mut Window, cx: &mut App) {
        self.max_items_error = None;
        let items_str = max_items.to_string();
        self.max_items_input
            .update(cx, |state, cx| state.set_value(items_str, window, cx));
    }

    pub fn sync_max_image_mb_input(
        &mut self,
        max_image_mb: u32,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.max_image_mb_error = None;
        let image_str = max_image_mb.to_string();
        self.max_image_mb_input
            .update(cx, |state, cx| state.set_value(image_str, window, cx));
    }
}
