use snapmob_core::{
    config::{Config, ConfigStore},
    domain::HotkeyChord,
    ports::{HotkeyManager as _, StartupManager as _},
};

use super::{
    protocol::{UiEvent, UiNotification},
    worker::WorkerState,
};

impl WorkerState<'_> {
    pub(super) fn set_automatic_update_checks(&mut self, enabled: bool) {
        let mut candidate = self.config.clone();
        candidate.system.check_for_updates = enabled;
        self.apply_config(candidate);
    }

    pub(super) fn handle_update_config(&mut self, next_config: Config) {
        let mut candidate = next_config;
        // A queued Settings snapshot must not replace worker-owned update settings.
        candidate.system.check_for_updates = self.config.system.check_for_updates;
        candidate.system.last_update_check_unix_ms = self.config.system.last_update_check_unix_ms;
        candidate
            .system
            .available_update_version
            .clone_from(&self.config.system.available_update_version);
        self.apply_config(candidate);
    }

    fn apply_config(&mut self, mut candidate: Config) {
        let prev = self.config.clone();
        let mut errors: Vec<String> = Vec::new();
        let mut warning: Option<String> = None;
        let mut rebind_succeeded = false;
        let mut startup_changed = false;

        if candidate.hotkey != prev.hotkey {
            match self.rebind_hotkey(&candidate.hotkey) {
                Ok(true) => rebind_succeeded = true,
                Ok(false) => {
                    warning = Some(
                        "Shortcut saved — restart SnapMOB to activate global hotkey".to_owned(),
                    );
                }
                Err(message) => {
                    candidate.hotkey.clone_from(&prev.hotkey);
                    errors.push(message);
                }
            }
        }

        if candidate.system.launch_at_startup != prev.system.launch_at_startup {
            match self.apply_startup_toggle(candidate.system.launch_at_startup) {
                Ok(()) => startup_changed = true,
                Err(message) => {
                    candidate.system.launch_at_startup = prev.system.launch_at_startup;
                    errors.push(message);
                }
            }
        }

        if candidate != prev
            && let Err(err) = ConfigStore::save_atomic(&self.config_path, &candidate)
        {
            let rollback_errors =
                self.rollback_config_side_effects(&prev, rebind_succeeded, startup_changed);
            self.publish_config();
            self.emit(UiEvent::Notification(UiNotification::error(
                format_save_failure_message(&err, &rollback_errors),
            )));
            return;
        }

        if candidate.privacy.excluded_apps != prev.privacy.excluded_apps
            && let Some(watcher) = &self.watcher
        {
            watcher.set_excluded_apps(candidate.privacy.excluded_apps.clone());
        }

        if candidate.privacy.fetch_link_previews != prev.privacy.fetch_link_previews
            && let Some(link_worker) = &self.link_worker
        {
            link_worker.set_enabled(candidate.privacy.fetch_link_previews);
        }

        let config_changed = candidate != prev;
        let retention_changed = candidate.history.retention_days != prev.history.retention_days
            || candidate.history.max_items != prev.history.max_items;
        self.config = candidate;
        if prev.system.check_for_updates && !self.config.system.check_for_updates {
            self.cancel_automatic_update_check();
        }

        if retention_changed {
            // Task 3 ruling: retention changes in Settings must flush immediately.
            self.flush_retention(false);
        }

        self.publish_config();
        if config_changed {
            self.publish_state();
        }

        if !errors.is_empty() {
            self.emit(UiEvent::Notification(UiNotification::error(
                errors.join("; "),
            )));
        } else if let Some(msg) = warning {
            self.emit(UiEvent::Notification(UiNotification::warning(msg)));
        } else if config_changed {
            self.emit(UiEvent::Notification(UiNotification::info(
                "Settings saved",
            )));
        }
    }

    fn rollback_config_side_effects(
        &self,
        prev: &Config,
        rebind_succeeded: bool,
        startup_changed: bool,
    ) -> Vec<String> {
        let mut rollback_errors = Vec::new();
        if rebind_succeeded && let Err(rollback_err) = self.rebind_hotkey(&prev.hotkey) {
            tracing::warn!(
                "failed to roll back global hotkey after config save error: {rollback_err}"
            );
            rollback_errors.push(format!(
                "could not restore previous global hotkey: {rollback_err}"
            ));
        }
        if startup_changed
            && let Err(rollback_err) = self.apply_startup_toggle(prev.system.launch_at_startup)
        {
            tracing::warn!(
                "failed to roll back Windows startup setting after config save error: {rollback_err}"
            );
            rollback_errors.push(format!(
                "could not restore previous startup setting: {rollback_err}"
            ));
        }
        rollback_errors
    }

    fn rebind_hotkey(&self, chord: &HotkeyChord) -> Result<bool, String> {
        let Some(manager) = self.hotkey.as_ref() else {
            return Ok(false);
        };
        manager
            .rebind(chord)
            .map(|_| true)
            .map_err(|err| format!("Could not register shortcut: {err}"))
    }

    fn apply_startup_toggle(&self, enabled: bool) -> Result<(), String> {
        let Some(manager) = self.startup_manager.as_ref() else {
            return Err("Could not locate SnapMOB executable for startup registration".to_owned());
        };
        manager
            .set_enabled(enabled)
            .map_err(|err| format!("Could not update Windows startup setting: {err}"))
    }
}

pub(super) fn format_save_failure_message(
    save_err: &dyn std::fmt::Display,
    rollback_errors: &[String],
) -> String {
    if rollback_errors.is_empty() {
        format!("Could not save settings: {save_err}")
    } else {
        format!(
            "Could not save settings: {save_err} (rollback warning: {})",
            rollback_errors.join("; ")
        )
    }
}
