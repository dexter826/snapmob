use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, atomic::Ordering},
    thread::{self, JoinHandle},
};

use snapmob_core::{
    config::ConfigStore,
    ports::UpdateFetchError,
    services::{UpdateCheckOutcome, resolve_update_check},
};

use super::{
    now_unix_ms,
    protocol::UiEvent,
    worker::{WorkerPorts, WorkerState},
};

pub(super) const UPDATE_CHECK_INTERVAL_MS: i64 = 86_400_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UpdateCheckJobState {
    Running { manual: bool },
    Cancelled { restart_manual_on_finish: bool },
}

pub(super) struct UpdateCheckJob {
    cancel: smol::channel::Sender<()>,
    thread: Option<JoinHandle<()>>,
    state: UpdateCheckJobState,
}

impl UpdateCheckJob {
    fn signal_cancel(&mut self) {
        self.state = UpdateCheckJobState::Cancelled {
            restart_manual_on_finish: false,
        };
        self.cancel.close();
    }

    fn join(&mut self) {
        if let Some(handle) = self.thread.take()
            && let Err(panic_payload) = handle.join()
        {
            tracing::error!("snapmob-update-check thread panicked during join: {panic_payload:?}");
        }
    }
}

impl Drop for UpdateCheckJob {
    fn drop(&mut self) {
        self.cancel.close();
        self.join();
    }
}

impl<P: WorkerPorts> WorkerState<'_, P> {
    /// Starts a latest-release check unless one is already in flight or, for
    /// automatic checks, the toggle is off or the 24-hour throttle has not
    /// elapsed. Every started attempt records its timestamp first so failed
    /// checks (e.g. offline) do not retry on every launch.
    pub(super) fn handle_check_for_updates(&mut self, manual: bool) {
        if self.shutdown_flag.load(Ordering::Acquire) {
            return;
        }
        if let Some(job) = &mut self.update_check {
            if manual {
                match &mut job.state {
                    UpdateCheckJobState::Running { manual: is_manual } if !*is_manual => {
                        *is_manual = true;
                        self.emit(UiEvent::UpdateCheckStarted { manual: true });
                    }
                    UpdateCheckJobState::Cancelled {
                        restart_manual_on_finish,
                    } if !*restart_manual_on_finish => {
                        *restart_manual_on_finish = true;
                        self.emit(UiEvent::UpdateCheckStarted { manual: true });
                    }
                    UpdateCheckJobState::Running { .. } | UpdateCheckJobState::Cancelled { .. } => {
                    }
                }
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

        self.spawn_update_check(manual, true, true);
    }

    fn spawn_update_check(&mut self, manual: bool, emit_started: bool, record_timestamp: bool) {
        if self.shutdown_flag.load(Ordering::Acquire) {
            return;
        }
        if record_timestamp {
            self.config.system.last_update_check_unix_ms = now_unix_ms();
            self.save_update_check_state();
        }
        if emit_started {
            self.emit(UiEvent::UpdateCheckStarted { manual });
        }

        let fetcher = Arc::clone(&self.update_fetcher);
        let update_done_tx = self.update_done_tx.clone();
        let (cancel, cancellation) = smol::channel::bounded(1);
        match thread::Builder::new()
            .name("snapmob-update-check".into())
            .spawn(move || {
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    let fetch = fetcher.fetch_latest_release_json(&cancellation);
                    if let Err(error) = &fetch
                        && *error != UpdateFetchError::Cancelled
                    {
                        tracing::debug!(%error, "update check fetch failed");
                    }
                    resolve_update_check(fetch, env!("CARGO_PKG_VERSION"))
                }))
                .unwrap_or_else(|_| {
                    tracing::error!("update check panicked");
                    UpdateCheckOutcome::Failed
                });
                let _ = update_done_tx.send(outcome);
            }) {
            Ok(thread) => {
                self.update_check = Some(UpdateCheckJob {
                    cancel,
                    thread: Some(thread),
                    state: UpdateCheckJobState::Running { manual },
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
        let Some(mut job) = self.update_check.take() else {
            return;
        };
        job.join();
        let manual = match job.state {
            UpdateCheckJobState::Cancelled {
                restart_manual_on_finish: true,
            } => {
                // `UpdateCheckStarted { manual: true }` was already emitted when the manual check
                // requested restart, and `last_update_check_unix_ms` was already persisted.
                self.spawn_update_check(true, false, false);
                return;
            }
            UpdateCheckJobState::Cancelled {
                restart_manual_on_finish: false,
            } => {
                self.emit(UiEvent::UpdateCheckCompleted {
                    manual: false,
                    outcome: UpdateCheckOutcome::Failed,
                });
                return;
            }
            UpdateCheckJobState::Running { manual } => manual,
        };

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
            && matches!(job.state, UpdateCheckJobState::Running { manual: false })
        {
            job.signal_cancel();
        }
    }

    pub(super) fn begin_shutdown_update_check(&mut self) {
        if let Some(job) = &mut self.update_check {
            job.signal_cancel();
        }
    }

    pub(super) fn finish_shutdown_update_check(&mut self) {
        if let Some(mut job) = self.update_check.take() {
            job.signal_cancel();
            job.join();
        }
    }

    fn save_update_check_state(&self) {
        if let Err(err) = ConfigStore::save_atomic(&self.config_path, &self.config) {
            tracing::warn!("could not persist update-check state: {err}");
        }
    }
}
