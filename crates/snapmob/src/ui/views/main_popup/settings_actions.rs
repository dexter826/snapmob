use gpui::{Context, Window};
use snapmob_core::{
    config::{MAX_ALLOWED_IMAGE_MB, MAX_ALLOWED_ITEMS},
    domain::HotkeyChord,
};

use super::MainPopupView;
use crate::{
    coordinator::{ConfigPatch, UiCommand},
    ui::{
        components::confirm_dialog::ConfirmDialogKind,
        views::settings::{
            SettingsAction, UpdateCheckStatus, parse_positive_setting, validate_new_excluded_app,
        },
    },
};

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
                self.patch_config(
                    ConfigPatch::SetRetentionDays((days != 0).then_some(days)),
                    cx,
                );
            }
            SettingsAction::SetMaxItems(max_items) => {
                if max_items == self.config.history.max_items {
                    self.settings_state
                        .sync_max_items_input(max_items, window, cx);
                } else {
                    self.settings_state.max_items_error = None;
                }
                self.patch_config(ConfigPatch::SetMaxItems(max_items), cx);
            }
            SettingsAction::SetMaxImageMb(max_image_mb) => {
                if max_image_mb == self.config.history.max_image_mb {
                    self.settings_state
                        .sync_max_image_mb_input(max_image_mb, window, cx);
                } else {
                    self.settings_state.max_image_mb_error = None;
                }
                self.patch_config(ConfigPatch::SetMaxImageMb(max_image_mb), cx);
            }
            SettingsAction::SetThemeMode(theme) => {
                self.patch_config(ConfigPatch::SetThemeMode(theme), cx);
            }
            SettingsAction::SetBackdropMode(backdrop) => {
                self.patch_config(ConfigPatch::SetBackdropMode(backdrop), cx);
            }
            SettingsAction::ToggleLaunchAtStartup => {
                self.patch_config(
                    ConfigPatch::SetLaunchAtStartup(!self.config.system.launch_at_startup),
                    cx,
                );
            }
            SettingsAction::ToggleFetchLinkPreviews => {
                self.patch_config(
                    ConfigPatch::SetFetchLinkPreviews(!self.config.privacy.fetch_link_previews),
                    cx,
                );
            }
            SettingsAction::ToggleCheckForUpdates => {
                self.patch_config(
                    ConfigPatch::SetCheckForUpdates(!self.config.system.check_for_updates),
                    cx,
                );
            }
            SettingsAction::CheckForUpdates => {
                self.settings_state.updates.status = UpdateCheckStatus::Checking { manual: true };
                (self.send_command)(UiCommand::CheckForUpdates { manual: true });
                cx.notify();
            }
            SettingsAction::OpenReleasePage => {
                if let Some(release) = &self.settings_state.updates.available {
                    (self.send_command)(UiCommand::OpenUrl {
                        url: release.html_url.clone(),
                    });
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
                self.patch_config(ConfigPatch::SetHotkey(HotkeyChord::default_win_v()), cx);
            }
            SettingsAction::AddExcludedApp => self.submit_excluded_app(window, cx),
            SettingsAction::RemoveExcludedApp(exe) => {
                self.settings_state.excluded_app_error = None;
                self.patch_config(ConfigPatch::RemoveExcludedApp(exe), cx);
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
        match validate_new_excluded_app(&self.config.privacy.excluded_apps, &raw) {
            Ok(app) => {
                self.settings_state.excluded_app_error = None;
                self.settings_state
                    .excluded_app_input
                    .update(cx, |state, cx| state.set_value("", window, cx));
                self.patch_config(ConfigPatch::AddExcludedApp(app), cx);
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
                    self.patch_config(ConfigPatch::SetMaxItems(value), cx);
                }
                NumericSettingField::MaxImageMb => {
                    self.settings_state.max_image_mb_error = None;
                    self.patch_config(ConfigPatch::SetMaxImageMb(value), cx);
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

    pub(super) fn patch_config(&self, patch: ConfigPatch, cx: &mut Context<Self>) {
        (self.send_command)(UiCommand::PatchConfig(patch));
        cx.notify();
    }
}
