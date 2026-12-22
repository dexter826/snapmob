use gpui::{Context, Window};
use snapmob_core::config::Config;

use super::MainPopupView;
use crate::{
    coordinator::UiCommand,
    ui::{
        components::{confirm_dialog::ConfirmDialogKind, hotkey_recorder::default_win_v_chord},
        views::settings::{
            SettingsAction, UpdateCheckUiState, append_excluded_app, parse_positive_setting,
        },
    },
};

const MAX_ALLOWED_ITEMS: u32 = 100_000;
const MAX_ALLOWED_IMAGE_MB: u32 = 500;

#[derive(Clone, Copy)]
pub(super) enum NumericSettingField {
    MaxItems,
    MaxImageMb,
}

impl MainPopupView {
    pub(super) fn handle_settings_action(
        &mut self,
        action: SettingsAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            SettingsAction::Back => self.close_overlay(window, cx),
            SettingsAction::SetRetentionDays(days) => {
                self.update_config(cx, |cfg| cfg.history.retention_days = days);
            }
            SettingsAction::SetMaxItems(max_items) => {
                self.settings_state.max_items_error = None;
                self.update_config(cx, |cfg| cfg.history.max_items = max_items);
            }
            SettingsAction::SetMaxImageMb(max_image_mb) => {
                self.settings_state.max_image_mb_error = None;
                self.update_config(cx, |cfg| cfg.history.max_image_mb = max_image_mb);
            }
            SettingsAction::SetThemeMode(theme) => {
                self.update_config(cx, |cfg| cfg.appearance.theme = theme);
            }
            SettingsAction::SetBackdropMode(backdrop) => {
                self.update_config(cx, |cfg| cfg.appearance.backdrop = backdrop);
            }
            SettingsAction::ToggleLaunchAtStartup => {
                self.update_config(cx, |cfg| {
                    cfg.system.launch_at_startup = !cfg.system.launch_at_startup;
                });
            }
            SettingsAction::ToggleFetchLinkPreviews => {
                self.update_config(cx, |cfg| {
                    cfg.privacy.fetch_link_previews = !cfg.privacy.fetch_link_previews;
                });
            }
            SettingsAction::ToggleCheckForUpdates => {
                self.update_config(cx, |cfg| {
                    cfg.system.check_for_updates = !cfg.system.check_for_updates;
                });
            }
            SettingsAction::CheckForUpdates => {
                self.settings_state.update_status = UpdateCheckUiState::Checking;
                (self.send_command)(UiCommand::CheckForUpdates { manual: true });
                cx.notify();
            }
            SettingsAction::OpenReleasePage => {
                if let UpdateCheckUiState::Available { url, .. } =
                    &self.settings_state.update_status
                {
                    let url = url.clone();
                    (self.send_command)(UiCommand::OpenUrl { url });
                }
            }
            SettingsAction::ToggleRecordHotkey => {
                self.settings_state.is_recording_hotkey = !self.settings_state.is_recording_hotkey;
                self.settings_state.hotkey_error = None;
                if self.settings_state.is_recording_hotkey {
                    window.focus(&self.focus_handle);
                }
                cx.notify();
            }
            SettingsAction::ResetHotkey => {
                self.settings_state.is_recording_hotkey = false;
                self.settings_state.hotkey_error = None;
                self.update_config(cx, |cfg| cfg.hotkey = default_win_v_chord());
            }
            SettingsAction::AddExcludedApp => self.submit_excluded_app(window, cx),
            SettingsAction::RemoveExcludedApp(idx) => {
                if idx < self.config.privacy.excluded_apps.len() {
                    self.settings_state.excluded_app_error = None;
                    self.update_config(cx, |cfg| {
                        cfg.privacy.excluded_apps.remove(idx);
                    });
                }
            }
            SettingsAction::ApplyMaxItems => {
                self.submit_numeric_setting(NumericSettingField::MaxItems, cx);
            }
            SettingsAction::ApplyMaxImageMb => {
                self.submit_numeric_setting(NumericSettingField::MaxImageMb, cx);
            }
            SettingsAction::OpenClearHistoryConfirm => {
                self.open_confirm_dialog(ConfirmDialogKind::DeleteAll, true, window, cx);
            }
        }
    }

    pub(super) fn submit_excluded_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self
            .settings_state
            .excluded_app_input
            .read(cx)
            .value()
            .to_string();
        match append_excluded_app(&self.config.privacy.excluded_apps, &raw) {
            Ok(updated_apps) => {
                self.settings_state.excluded_app_error = None;
                self.settings_state
                    .excluded_app_input
                    .update(cx, |state, cx| state.set_value("", window, cx));
                self.update_config(cx, |cfg| cfg.privacy.excluded_apps = updated_apps);
            }
            Err(message) => {
                self.settings_state.excluded_app_error = Some(message);
                cx.notify();
            }
        }
    }

    pub(super) fn submit_numeric_setting(
        &mut self,
        field: NumericSettingField,
        cx: &mut Context<Self>,
    ) {
        let (input, label, max_allowed) = match field {
            NumericSettingField::MaxItems => (
                &self.settings_state.max_items_input,
                "Maximum items",
                MAX_ALLOWED_ITEMS,
            ),
            NumericSettingField::MaxImageMb => (
                &self.settings_state.max_image_mb_input,
                "Maximum image size",
                MAX_ALLOWED_IMAGE_MB,
            ),
        };
        let raw = input.read(cx).value().to_string();
        match parse_positive_setting(&raw, label, max_allowed) {
            Ok(value) => match field {
                NumericSettingField::MaxItems => {
                    self.settings_state.max_items_error = None;
                    self.update_config(cx, |cfg| cfg.history.max_items = value);
                }
                NumericSettingField::MaxImageMb => {
                    self.settings_state.max_image_mb_error = None;
                    self.update_config(cx, |cfg| cfg.history.max_image_mb = value);
                }
            },
            Err(message) => {
                match field {
                    NumericSettingField::MaxItems => {
                        self.settings_state.max_items_error = Some(message);
                    }
                    NumericSettingField::MaxImageMb => {
                        self.settings_state.max_image_mb_error = Some(message);
                    }
                }
                cx.notify();
            }
        }
    }

    pub(super) fn update_config(
        &mut self,
        cx: &mut Context<Self>,
        mutate: impl FnOnce(&mut Config),
    ) {
        let mut next = self.config.clone();
        mutate(&mut next);
        (self.send_command)(UiCommand::UpdateConfig(next));
        cx.notify();
    }
}
