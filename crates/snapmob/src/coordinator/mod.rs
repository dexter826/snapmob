mod catalog;
mod config_sync;
mod handlers;
mod link_worker;
mod media;
mod protocol;
#[cfg(test)]
mod tests;
mod update_check;
mod worker;

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

use anyhow::{Context as _, Result};
use crossbeam_channel::{Receiver, Sender, bounded, unbounded};

#[cfg(test)]
pub use protocol::ADMIN_PASTE_NOTICE;
pub use protocol::{
    AppStateSnapshot, CoordinatorInit, LinkPreviewRender, NotificationKind, PasteMode, UiCommand,
    UiEvent, UiNotification, notification_for_paste_outcome, now_unix_ms,
    should_surface_paste_notice,
};

const EVENT_CHANNEL_CAPACITY: usize = 128;

/// Owns the background storage & clipboard worker (`"snapmob-worker"`), which also manages the
/// dedicated HTTPS link-preview worker (`"snapmob-link-preview"`).
pub struct AppCoordinator {
    cmd_tx: Sender<UiCommand>,
    events_rx: Receiver<UiEvent>,
    paused: Arc<AtomicBool>,
    shutdown_flag: Arc<AtomicBool>,
    shutdown_tx: Option<Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl AppCoordinator {
    /// Spawns `"snapmob-worker"` (and its `"snapmob-link-preview"` child worker) and returns the
    /// coordinator handle.
    ///
    /// # Errors
    /// Returns an error if the worker thread cannot be spawned.
    pub fn start(init: CoordinatorInit) -> Result<Self> {
        let (cmd_tx, cmd_rx) = unbounded();
        let (events_tx, events_rx) = bounded(EVENT_CHANNEL_CAPACITY);
        let (shutdown_tx, shutdown_rx) = bounded(1);
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let paused = Arc::clone(&init.paused);
        let worker_shutdown_flag = Arc::clone(&shutdown_flag);
        let worker_cmd_tx = cmd_tx.clone();

        let worker = thread::Builder::new()
            .name("snapmob-worker".into())
            .spawn(move || {
                worker::run_worker_thread(
                    init,
                    &cmd_rx,
                    &worker_cmd_tx,
                    &events_tx,
                    &shutdown_rx,
                    &worker_shutdown_flag,
                );
            })
            .context("could not spawn snapmob-worker thread")?;

        Ok(Self {
            cmd_tx,
            events_rx,
            paused,
            shutdown_flag,
            shutdown_tx: Some(shutdown_tx),
            worker: Some(worker),
        })
    }

    #[must_use]
    pub fn events(&self) -> &Receiver<UiEvent> {
        &self.events_rx
    }

    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn paused_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.paused)
    }

    #[must_use]
    pub fn command_sender(&self) -> Sender<UiCommand> {
        self.cmd_tx.clone()
    }

    pub fn send(&self, command: UiCommand) {
        if let Err(err) = self.cmd_tx.send(command) {
            tracing::warn!("failed to deliver coordinator command: {err}");
        }
    }

    /// Signals shutdown via a dedicated channel so the worker never deadlocks on a full
    /// `cmd_tx` or `events_tx`, flushes any pending retention silently, and joins cleanly.
    pub fn shutdown(&mut self) {
        self.shutdown_flag.store(true, Ordering::Release);
        drop(self.shutdown_tx.take());
        if let Some(worker) = self.worker.take()
            && let Err(panic_payload) = worker.join()
        {
            tracing::error!("snapmob-worker thread panicked during shutdown: {panic_payload:?}");
        }
    }
}

impl Drop for AppCoordinator {
    fn drop(&mut self) {
        self.shutdown();
    }
}
