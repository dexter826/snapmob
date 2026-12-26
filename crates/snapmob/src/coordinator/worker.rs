use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use crossbeam_channel::{Receiver, Sender, after, never, select};
use snapmob_core::{
    config::Config,
    domain::{BlobId, TypeFilter},
    ports::{
        ClipboardEvent, ClipboardWatcher, HistoryRepository, HotkeyBackendKind,
        StartupManager as _, UpdateReleaseFetcher,
    },
    services::{ClipboardService, RetentionPolicy},
};
use snapmob_platform::{
    HttpUpdateReleaseFetcher, WinAppInfoProvider, WinClipboardWatcher, WinDpapiSecretStore,
    WinHotkeyManager, WinLinkPreviewFetcher, WinPasteEngine, WinShellLauncher, WinStartupManager,
};
use snapmob_storage::{
    CryptoBox, DiskIconCache, EncryptedBlobStore, SqliteHistoryRepository, StorageError,
    StorageRecovery, open_or_recover_storage,
};

use super::{
    catalog::{
        DEFAULT_RETENTION_BURST_CAP, DEFAULT_RETENTION_DELAY, IndexedCatalog, RetentionScheduler,
    },
    link_worker::LinkPreviewWorker,
    now_unix_ms,
    protocol::{AppStateSnapshot, CoordinatorInit, UiCommand, UiEvent, UiNotification, emit_event},
    update_check::UpdateCheckJob,
};

pub(super) trait WorkerBackend {
    fn retention_scheduler(&self) -> &RetentionScheduler;
    fn on_command(&mut self, command: UiCommand) -> bool;
    fn on_clipboard_event(&mut self, event: ClipboardEvent);
    fn on_clipboard_disconnected(&mut self);
    fn on_retention_due(&mut self);
    fn on_shutdown(&mut self);
}

pub(super) struct WorkerState<'a> {
    pub(super) data_dir: PathBuf,
    pub(super) config_path: PathBuf,
    pub(super) config: Config,
    pub(super) service: Option<ClipboardService<SqliteHistoryRepository, EncryptedBlobStore>>,
    pub(super) icons: DiskIconCache,
    pub(super) crypto: Arc<CryptoBox>,
    pub(super) catalog: IndexedCatalog,
    pub(super) paste_engine: WinPasteEngine,
    pub(super) app_info: Arc<WinAppInfoProvider>,
    pub(super) shell_launcher: WinShellLauncher,
    pub(super) startup_manager: Option<WinStartupManager>,
    pub(super) hotkey: Option<WinHotkeyManager>,
    pub(super) watcher: Option<WinClipboardWatcher>,
    pub(super) link_worker: Option<LinkPreviewWorker>,
    pub(super) update_fetcher: Arc<dyn UpdateReleaseFetcher>,
    pub(super) update_check: Option<UpdateCheckJob>,
    pub(super) cmd_tx: Sender<UiCommand>,
    pub(super) paused: Arc<AtomicBool>,
    pub(super) query: String,
    pub(super) filter: TypeFilter,
    pub(super) retention: RetentionScheduler,
    pub(super) events_tx: &'a Sender<UiEvent>,
    pub(super) shutdown_rx: &'a Receiver<()>,
    pub(super) shutdown_flag: &'a AtomicBool,
}

impl WorkerState<'_> {
    pub(super) fn emit(&self, event: UiEvent) {
        emit_event(self.events_tx, self.shutdown_rx, self.shutdown_flag, event);
    }

    fn current_policy(&self) -> RetentionPolicy {
        RetentionPolicy {
            retention_days: self.config.history.retention_days,
            max_items: self.config.history.max_items,
        }
    }

    fn snapshot(&mut self) -> AppStateSnapshot {
        let rows = self.catalog.query_rows(&self.query, self.filter);
        AppStateSnapshot {
            rows,
            total_items: self.catalog.total_items(),
            is_paused: self.paused.load(Ordering::Acquire),
            appearance: self.config.appearance,
            is_unfiltered: self.query.is_empty() && self.filter == TypeFilter::All,
            link_media_epoch: self
                .link_worker
                .as_ref()
                .map_or(0, LinkPreviewWorker::media_epoch),
        }
    }

    pub(super) fn publish_state(&mut self) {
        let snapshot = self.snapshot();
        self.emit(UiEvent::StateUpdated(snapshot));
    }

    fn active_hotkey_backend(&self) -> Option<HotkeyBackendKind> {
        self.hotkey.as_ref().map(WinHotkeyManager::active_backend)
    }

    pub(super) fn publish_config(&self) {
        self.emit(UiEvent::ConfigUpdated {
            config: self.config.clone(),
            active_hotkey_backend: self.active_hotkey_backend(),
        });
    }

    pub(super) fn rebuild_index_and_collect_blobs(
        &mut self,
    ) -> Result<HashSet<BlobId>, StorageError> {
        let Some(service) = self.service.as_ref() else {
            return Err(StorageError::UncommittedTransaction);
        };
        let repo = service.repository();
        self.catalog.rebuild_from_visit(|visit| repo.visit(visit))
    }

    fn reopen_storage_and_rebuild(&mut self) {
        tracing::warn!("reopening storage cleanly after unresolved transaction");
        let reopened = {
            // Quiesce link preview disk I/O synchronously before reopening or recovering data_dir.
            let reopen_guard = self
                .link_worker
                .as_ref()
                .map(LinkPreviewWorker::pause_for_reopen);
            // Drop the old SQLite connection before reopening so locks and transactions are released.
            drop(self.service.take());
            let result = open_or_recover_storage(&self.data_dir, &WinDpapiSecretStore::new());
            if let Ok(ref opened) = result
                && let Some(guard) = reopen_guard
            {
                guard.replace_and_resume(Arc::clone(&opened.link_previews));
            }
            result
        };
        match reopened {
            Ok(opened) => {
                if let Some(StorageRecovery::ResetFromBackup { backup_dir }) = opened.recovery {
                    self.emit(UiEvent::Notification(UiNotification::warning(format!(
                        "History storage was reset; previous data backed up to {}",
                        backup_dir.display()
                    ))));
                }
                self.service = Some(ClipboardService::new(opened.repo, opened.blobs));
                self.icons = opened.icons;
                self.crypto = opened.crypto;
                if let Err(err) = self.rebuild_index_and_collect_blobs() {
                    tracing::error!("failed to rebuild search index after storage reopen: {err}");
                    self.emit(UiEvent::Notification(UiNotification::error(
                        "Could not refresh clipboard history after storage recovery",
                    )));
                } else {
                    self.publish_state();
                }
            }
            Err(err) => {
                tracing::error!("failed to reopen storage: {err}");
                self.emit(UiEvent::Notification(UiNotification::error(
                    "Clipboard storage is temporarily unavailable",
                )));
            }
        }
    }

    pub(super) fn handle_storage_error(&mut self, err: &StorageError) -> bool {
        if matches!(err, StorageError::UncommittedTransaction) {
            self.reopen_storage_and_rebuild();
            true
        } else {
            false
        }
    }

    pub(super) fn flush_retention(&mut self, publish_to_ui: bool) {
        let policy = self.current_policy();
        let Some(service) = self.service.as_mut() else {
            self.retention.mark_flushed();
            return;
        };
        match service.run_retention(policy, now_unix_ms()) {
            Ok(outcome) => {
                self.retention.mark_flushed();
                for failure in &outcome.cleanup_failures {
                    tracing::warn!(
                        blob_id = failure.blob_id.as_str(),
                        error = %failure.error,
                        "blob cleanup failed during retention"
                    );
                }
                if !outcome.deleted.is_empty() {
                    for id in outcome.deleted {
                        self.catalog.remove(id);
                    }
                    if publish_to_ui {
                        self.publish_state();
                    }
                }
            }
            Err(err) => {
                tracing::warn!("retention pass failed: {err}");
                self.retention.mark_flushed();
                if publish_to_ui {
                    let _ = self.handle_storage_error(&err);
                }
            }
        }
    }
}

pub(super) fn run_worker_thread(
    init: CoordinatorInit,
    cmd_rx: &Receiver<UiCommand>,
    cmd_tx: &Sender<UiCommand>,
    events_tx: &Sender<UiEvent>,
    shutdown_rx: &Receiver<()>,
    shutdown_flag: &Arc<AtomicBool>,
) {
    let app_info = Arc::new(WinAppInfoProvider::new());
    let startup_manager = std::env::current_exe().ok().map(WinStartupManager::new);
    let mut initial_config = init.config;
    if let Some(manager) = startup_manager.as_ref()
        && let Ok(actual_enabled) = manager.is_enabled()
    {
        initial_config.system.launch_at_startup = actual_enabled;
    }

    let link_worker = match LinkPreviewWorker::start(
        init.storage.link_previews,
        Arc::new(WinLinkPreviewFetcher::new()),
        initial_config.privacy.fetch_link_previews,
        events_tx.clone(),
        shutdown_rx.clone(),
        Arc::clone(shutdown_flag),
    ) {
        Ok(worker) => Some(worker),
        Err(err) => {
            tracing::error!("could not start LinkPreviewWorker: {err}");
            None
        }
    };

    let mut state = WorkerState {
        data_dir: init.data_dir,
        config_path: init.config_path,
        config: initial_config,
        service: Some(ClipboardService::new(init.storage.repo, init.storage.blobs)),
        icons: init.storage.icons,
        crypto: init.storage.crypto,
        catalog: IndexedCatalog::default(),
        paste_engine: WinPasteEngine::new(Arc::clone(&init.suppressor)),
        app_info: Arc::clone(&app_info),
        shell_launcher: WinShellLauncher::new(),
        startup_manager,
        hotkey: init.hotkey,
        watcher: None,
        link_worker,
        update_fetcher: Arc::new(HttpUpdateReleaseFetcher),
        update_check: None,
        cmd_tx: cmd_tx.clone(),
        paused: Arc::clone(&init.paused),
        query: String::new(),
        filter: TypeFilter::All,
        retention: RetentionScheduler::new(DEFAULT_RETENTION_DELAY, DEFAULT_RETENTION_BURST_CAP),
        events_tx,
        shutdown_rx,
        shutdown_flag: shutdown_flag.as_ref(),
    };

    for notification in init.initial_notifications {
        state.emit(UiEvent::Notification(notification));
    }

    // Startup step 4: ONE authenticated repo.visit pass BEFORE starting the clipboard watcher.
    match state.rebuild_index_and_collect_blobs() {
        Ok(referenced_blobs) => {
            if let Some(service) = state.service.as_ref()
                && let Err(err) = service.blobs().sweep_orphans(&referenced_blobs)
            {
                tracing::warn!("startup orphan blob sweep failed: {err}");
            }
            state.flush_retention(false);
            state.publish_config();
            state.publish_state();
        }
        Err(err) => {
            tracing::error!("startup history visit failed: {err}");
            state.emit(UiEvent::Notification(UiNotification::error(
                "Could not load clipboard history on startup",
            )));
            state.publish_config();
            state.publish_state();
        }
    }

    // Start WinClipboardWatcher strictly AFTER the startup visit + orphan sweep + initial retention.
    let watcher = match WinClipboardWatcher::start(
        Arc::clone(&init.paused),
        init.suppressor,
        state.config.privacy.excluded_apps.clone(),
        app_info,
    ) {
        Ok(watcher) => Some(watcher),
        Err(err) => {
            tracing::error!("could not start WinClipboardWatcher: {err}");
            state.emit(UiEvent::Notification(UiNotification::error(
                "Clipboard monitoring could not start",
            )));
            None
        }
    };

    let clip_rx = watcher.as_ref().map_or_else(never, |w| w.events().clone());
    state.watcher = watcher;

    state.handle_check_for_updates(false);

    run_worker_loop(&mut state, cmd_rx, &clip_rx, shutdown_rx);

    if let Some(mut link_worker) = state.link_worker.take() {
        link_worker.shutdown();
    }
    drop(state.watcher.take());
    drop(state.hotkey.take());
}

/// Production event/timer/shutdown loop shared directly by `"snapmob-worker"` and unit tests.
pub(super) fn run_worker_loop<B: WorkerBackend>(
    backend: &mut B,
    cmd_rx: &Receiver<UiCommand>,
    clip_rx: &Receiver<ClipboardEvent>,
    shutdown_rx: &Receiver<()>,
) {
    let never_clip_rx = never::<ClipboardEvent>();
    let mut active_clip_rx = clip_rx;

    loop {
        let retention_rx = backend
            .retention_scheduler()
            .time_until_deadline(Instant::now())
            .map_or_else(never, after);
        select! {
            recv(shutdown_rx) -> _ => {
                backend.on_shutdown();
                break;
            }
            recv(cmd_rx) -> msg => {
                if let Ok(command) = msg {
                    if !backend.on_command(command) {
                        break;
                    }
                } else {
                    backend.on_shutdown();
                    break;
                }
            }
            recv(active_clip_rx) -> msg => {
                if let Ok(event) = msg {
                    backend.on_clipboard_event(event);
                } else {
                    backend.on_clipboard_disconnected();
                    active_clip_rx = &never_clip_rx;
                }
            }
            recv(retention_rx) -> _ => {
                backend.on_retention_due();
            }
        }
    }
}
