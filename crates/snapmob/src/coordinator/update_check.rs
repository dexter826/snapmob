use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, atomic::Ordering},
    thread::{self, JoinHandle},
};

use snapmob_core::{
    config::ConfigStore,
    ports::UpdateFetchError,
    services::{UpdateCheckOutcome, parse_latest_release_json},
};

use super::{
    now_unix_ms,
    protocol::{UiCommand, UiEvent},
    worker::WorkerState,
};

pub(super) const UPDATE_CHECK_INTERVAL_MS: i64 = 86_400_000;

pub(super) struct UpdateCheckJob {
    cancel: smol::channel::Sender<()>,
    thread: JoinHandle<()>,
    manual: bool,
    cancelled: bool,
}

impl WorkerState<'_> {
    /// Starts a latest-release check unless one is already in flight or, for
    /// automatic checks, the toggle is off or the 24-hour throttle has not
    /// elapsed. Every started attempt records its timestamp first so failed
    /// checks (e.g. offline) do not retry on every launch.
    pub(super) fn handle_check_for_updates(&mut self, manual: bool) {
        if self.shutdown_flag.load(Ordering::Acquire) {
            return;
        }
        if let Some(job) = &mut self.update_check {
            if manual && !job.manual {
                job.manual = true;
                self.emit(UiEvent::UpdateCheckStarted { manual: true });
            }
            return;
        }
        let now = now_unix_ms();
        let last = self.config.system.last_update_check_unix_ms;
        if !manual
            && (!self.config.system.check_for_updates
                || (last > 0 && last <= now && now.saturating_sub(last) < UPDATE_CHECK_INTERVAL_MS))
        {
            return;
        }

        self.config.system.last_update_check_unix_ms = now;
        self.save_update_check_state();

        let fetcher = Arc::clone(&self.update_fetcher);
        let cmd_tx = self.cmd_tx.clone();
        let (cancel, cancellation) = smol::channel::bounded(1);
        self.emit(UiEvent::UpdateCheckStarted { manual });
        match thread::Builder::new()
            .name("snapmob-update-check".into())
            .spawn(move || {
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    match fetcher.fetch_latest_release_json(&cancellation) {
                        Ok(body) => parse_latest_release_json(&body, env!("CARGO_PKG_VERSION")),
                        Err(UpdateFetchError::RateLimited) => UpdateCheckOutcome::RateLimited,
                        Err(UpdateFetchError::HttpStatus(status)) => {
                            tracing::debug!(status, "release endpoint rejected the update check");
                            UpdateCheckOutcome::ReleaseUnavailable
                        }
                        Err(error) => {
                            if error != UpdateFetchError::Cancelled {
                                tracing::debug!(%error, "update check failed");
                            }
                            UpdateCheckOutcome::Failed
                        }
                    }
                }))
                .unwrap_or_else(|_| {
                    tracing::error!("update check panicked");
                    UpdateCheckOutcome::Failed
                });
                let _ = cmd_tx.send(UiCommand::UpdateCheckFinished { outcome });
            }) {
            Ok(thread) => {
                self.update_check = Some(UpdateCheckJob {
                    cancel,
                    thread,
                    manual,
                    cancelled: false,
                });
            }
            Err(err) => {
                tracing::warn!("could not spawn update-check thread: {err}");
                self.emit(UiEvent::UpdateCheckCompleted {
                    manual,
                    outcome: UpdateCheckOutcome::Failed,
                });
            }
        }
    }

    pub(super) fn handle_update_check_finished(&mut self, outcome: UpdateCheckOutcome) {
        let Some(job) = self.update_check.take() else {
            return;
        };
        let _ = job.thread.join();
        let manual = job.manual;
        if job.cancelled {
            if manual {
                self.handle_check_for_updates(true);
            } else {
                self.emit(UiEvent::UpdateCheckCompleted {
                    manual: false,
                    outcome: UpdateCheckOutcome::Failed,
                });
            }
            return;
        }

        let previous = self.config.system.available_update_version.as_deref();
        let available = match &outcome {
            UpdateCheckOutcome::Available(release) => Some(release.version_text.as_str()),
            UpdateCheckOutcome::UpToDate => None,
            _ => previous,
        };
        if available != previous {
            self.config.system.available_update_version = available.map(str::to_owned);
            self.save_update_check_state();
        }
        self.emit(UiEvent::UpdateCheckCompleted { manual, outcome });
    }

    pub(super) fn cancel_automatic_update_check(&mut self) {
        if let Some(job) = &mut self.update_check
            && !job.manual
        {
            job.cancelled = true;
            job.cancel.close();
        }
    }

    pub(super) fn shutdown_update_check(&mut self) {
        if let Some(job) = self.update_check.take() {
            job.cancel.close();
            let _ = job.thread.join();
        }
    }

    fn save_update_check_state(&self) {
        if let Err(err) = ConfigStore::save_atomic(&self.config_path, &self.config) {
            tracing::warn!("could not persist update-check state: {err}");
        }
    }
}
