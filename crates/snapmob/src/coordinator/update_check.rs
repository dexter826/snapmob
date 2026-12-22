use std::sync::{Arc, atomic::AtomicBool};

use snapmob_core::{
    config::ConfigStore,
    services::{UpdateCheckOutcome, parse_latest_release_json},
};

use super::{
    now_unix_ms,
    protocol::{UiCommand, UiEvent},
    worker::WorkerState,
};

pub(super) const UPDATE_CHECK_INTERVAL_MS: i64 = 86_400_000;

impl WorkerState<'_> {
    /// Starts a latest-release check unless one is already in flight or, for
    /// automatic checks, the toggle is off or the 24-hour throttle has not
    /// elapsed. Every started attempt records its timestamp first so failed
    /// checks (e.g. offline) do not retry on every launch.
    pub(super) fn handle_check_for_updates(&mut self, manual: bool) {
        if self.update_in_flight {
            return;
        }
        let now = now_unix_ms();
        if !manual {
            let last = self.config.system.last_update_check_unix_ms.max(0);
            if !self.config.system.check_for_updates
                || now - last < UPDATE_CHECK_INTERVAL_MS
            {
                return;
            }
        }

        self.update_in_flight = true;
        self.config.system.last_update_check_unix_ms = now;
        let candidate = self.config.clone();
        if let Err(err) = ConfigStore::save_atomic(&self.config_path, &candidate) {
            tracing::warn!("could not persist update-check timestamp: {err}");
        }

        let fetcher = Arc::clone(&self.update_fetcher);
        let cmd_tx = self.cmd_tx.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let spawned = std::thread::Builder::new()
            .name("snapmob-update-check".into())
            .spawn(move || {
                let outcome = fetcher
                    .fetch_latest_release_json(&cancel)
                    .map_or(UpdateCheckOutcome::Failed, |body| {
                        parse_latest_release_json(&body, env!("CARGO_PKG_VERSION"))
                    });
                let _ = cmd_tx.send(UiCommand::UpdateCheckFinished { manual, outcome });
            });
        if let Err(err) = spawned {
            tracing::warn!("could not spawn update-check thread: {err}");
            self.update_in_flight = false;
            self.emit(UiEvent::UpdateCheckCompleted {
                manual,
                outcome: UpdateCheckOutcome::Failed,
            });
        }
    }

    pub(super) fn handle_update_check_finished(
        &mut self,
        manual: bool,
        outcome: UpdateCheckOutcome,
    ) {
        self.update_in_flight = false;
        self.emit(UiEvent::UpdateCheckCompleted { manual, outcome });
    }
}
