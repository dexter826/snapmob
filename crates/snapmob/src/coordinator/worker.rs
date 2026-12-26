use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, Sender, TryRecvError, after, never, select_biased, unbounded};
use snapmob_core::{
    config::Config,
    domain::{BlobId, ExeName, RgbaImage, TypeFilter},
    ports::{
        AppInfoProvider, BlobStore, ClipboardEvent, ClipboardWatcher, HistoryRepository,
        HotkeyBackendKind, HotkeyManager, IconCache, LinkPreviewCache as _, PasteEngine,
        ShellLauncher, StartupManager, UpdateReleaseFetcher, Zeroizing,
    },
    services::{ClipboardService, RetentionPolicy, UpdateCheckOutcome},
};
use snapmob_platform::{
    HttpUpdateReleaseFetcher, WinAppInfoProvider, WinClipboardWatcher, WinDpapiSecretStore,
    WinHotkeyManager, WinLinkPreviewFetcher, WinPasteEngine, WinShellLauncher, WinStartupManager,
    WindowTarget,
};
use snapmob_storage::{
    DiskIconCache, DiskLinkPreviewCache, EncryptedBlobStore, OpenedStorage,
    SqliteHistoryRepository, StorageError, StorageRecovery, open_or_recover_storage,
};

use super::{
    catalog::{
        DEFAULT_RETENTION_BURST_CAP, DEFAULT_RETENTION_DELAY, IndexedCatalog, RetentionScheduler,
    },
    link_worker::LinkPreviewWorker,
    media::MAX_THUMBNAIL_BATCH,
    now_unix_ms,
    protocol::{AppStateSnapshot, CoordinatorInit, UiCommand, UiEvent, UiNotification, emit_event},
    update_check::UpdateCheckJob,
};

pub(super) const REOPEN_RETRY_BACKOFF: Duration = Duration::from_secs(5);
pub(super) const RETENTION_RETRY_DELAY: Duration = Duration::from_secs(10);
const MAX_COALESCE_DRAIN: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RetentionMode {
    Startup,
    SettingsChange,
    Background,
    Shutdown,
}

pub(super) enum StorageHandle<R, B> {
    Open(ClipboardService<R, B>),
    Unavailable { next_retry_at: Instant },
}

impl<R, B> StorageHandle<R, B> {
    pub(super) fn as_ref(&self) -> Option<&ClipboardService<R, B>> {
        match self {
            Self::Open(service) => Some(service),
            Self::Unavailable { .. } => None,
        }
    }

    pub(super) fn as_mut(&mut self) -> Option<&mut ClipboardService<R, B>> {
        match self {
            Self::Open(service) => Some(service),
            Self::Unavailable { .. } => None,
        }
    }

    pub(super) fn time_until_retry(&self, now: Instant) -> Option<Duration> {
        match self {
            Self::Open(_) => None,
            Self::Unavailable { next_retry_at } => {
                Some(next_retry_at.saturating_duration_since(now))
            }
        }
    }
}

pub(super) trait WorkerBlobStore: BlobStore<Error = StorageError> {
    fn decode_preview_cached(&self, id: &BlobId) -> Result<Arc<RgbaImage>, StorageError>;
    fn decode_thumbnail_cached(&self, id: &BlobId) -> Result<Arc<RgbaImage>, StorageError>;
    fn shrink_cache_on_hide(&self);
}

impl WorkerBlobStore for EncryptedBlobStore {
    fn decode_preview_cached(&self, id: &BlobId) -> Result<Arc<RgbaImage>, StorageError> {
        Self::decode_preview_cached(self, id)
    }

    fn decode_thumbnail_cached(&self, id: &BlobId) -> Result<Arc<RgbaImage>, StorageError> {
        Self::decode_thumbnail_cached(self, id)
    }

    fn shrink_cache_on_hide(&self) {
        Self::shrink_cache_on_hide(self);
    }
}

pub(super) trait WorkerHotkeyManager: HotkeyManager<Target = WindowTarget> {
    fn active_backend(&self) -> HotkeyBackendKind;
}

impl WorkerHotkeyManager for WinHotkeyManager {
    fn active_backend(&self) -> HotkeyBackendKind {
        Self::active_backend(self)
    }
}

pub(super) trait WorkerWatcherControl {
    fn set_excluded_apps(&self, apps: Vec<ExeName>);
}

impl WorkerWatcherControl for WinClipboardWatcher {
    fn set_excluded_apps(&self, apps: Vec<ExeName>) {
        Self::set_excluded_apps(self, apps);
    }
}

pub(super) struct ReopenedStorage<R, B, I> {
    pub(super) repo: R,
    pub(super) blobs: B,
    pub(super) icons: I,
    pub(super) link_previews: Arc<DiskLinkPreviewCache>,
    pub(super) hmac_key: Zeroizing<[u8; 32]>,
    pub(super) recovery: Option<StorageRecovery>,
}

impl From<OpenedStorage>
    for ReopenedStorage<SqliteHistoryRepository, EncryptedBlobStore, DiskIconCache>
{
    fn from(opened: OpenedStorage) -> Self {
        Self {
            repo: opened.repo,
            blobs: opened.blobs,
            icons: opened.icons,
            link_previews: opened.link_previews,
            hmac_key: Zeroizing::new(*opened.crypto.hmac_key()),
            recovery: opened.recovery,
        }
    }
}

pub(super) trait WorkerPorts {
    type Repo: HistoryRepository<Error = StorageError>;
    type Blobs: WorkerBlobStore;
    type Icons: IconCache;
    type Paste: PasteEngine<Target = WindowTarget>;
    type AppInfo: AppInfoProvider<Target = WindowTarget>;
    type Shell: ShellLauncher;
    type Startup: StartupManager;
    type Hotkey: WorkerHotkeyManager;
    type Watcher: WorkerWatcherControl;
}

pub(super) struct ProdWorkerPorts;

impl WorkerPorts for ProdWorkerPorts {
    type Repo = SqliteHistoryRepository;
    type Blobs = EncryptedBlobStore;
    type Icons = DiskIconCache;
    type Paste = WinPasteEngine;
    type AppInfo = WinAppInfoProvider;
    type Shell = WinShellLauncher;
    type Startup = WinStartupManager;
    type Hotkey = WinHotkeyManager;
    type Watcher = WinClipboardWatcher;
}

pub(super) type StorageOpener<P> = Box<
    dyn FnMut(
        &Path,
    ) -> Result<
        ReopenedStorage<
            <P as WorkerPorts>::Repo,
            <P as WorkerPorts>::Blobs,
            <P as WorkerPorts>::Icons,
        >,
        StorageError,
    >,
>;

pub(super) trait WorkerBackend {
    fn retention_scheduler(&self) -> &RetentionScheduler;
    fn storage_retry_after(&self, _now: Instant) -> Option<Duration> {
        None
    }
    fn is_paused(&self) -> bool {
        false
    }
    fn on_command(&mut self, command: UiCommand) -> bool;
    fn on_update_check_finished(&mut self, _outcome: UpdateCheckOutcome) {}
    fn on_clipboard_event(&mut self, event: ClipboardEvent);
    fn on_clipboard_disconnected(&mut self);
    fn on_storage_retry_due(&mut self) {}
    fn on_retention_due(&mut self);
    fn on_shutdown(&mut self);
}

pub(super) struct WorkerState<'a, P: WorkerPorts = ProdWorkerPorts> {
    pub(super) data_dir: PathBuf,
    pub(super) config_path: PathBuf,
    pub(super) config: Config,
    pub(super) storage: StorageHandle<P::Repo, P::Blobs>,
    pub(super) icons: P::Icons,
    pub(super) hmac_key: Zeroizing<[u8; 32]>,
    pub(super) storage_opener: StorageOpener<P>,
    pub(super) reopen_retry_backoff: Duration,
    pub(super) catalog: IndexedCatalog,
    pub(super) paste_engine: P::Paste,
    pub(super) app_info: Arc<P::AppInfo>,
    pub(super) shell_launcher: P::Shell,
    pub(super) startup_manager: Option<P::Startup>,
    pub(super) hotkey: Option<P::Hotkey>,
    pub(super) watcher: Option<P::Watcher>,
    pub(super) link_worker: Option<LinkPreviewWorker>,
    pub(super) update_fetcher: Arc<dyn UpdateReleaseFetcher>,
    pub(super) update_check: Option<UpdateCheckJob>,
    pub(super) update_done_tx: Sender<UpdateCheckOutcome>,
    pub(super) paused: Arc<AtomicBool>,
    pub(super) query: String,
    pub(super) filter: TypeFilter,
    pub(super) retention: RetentionScheduler,
    pub(super) events_tx: &'a Sender<UiEvent>,
    pub(super) shutdown_rx: &'a Receiver<()>,
    pub(super) shutdown_flag: &'a AtomicBool,
}

impl<P: WorkerPorts> WorkerState<'_, P> {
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
        self.hotkey
            .as_ref()
            .map(WorkerHotkeyManager::active_backend)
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
        let Some(service) = self.storage.as_ref() else {
            return Err(StorageError::UncommittedTransaction);
        };
        let repo = service.repository();
        self.catalog.rebuild_from_visit(|visit| repo.visit(visit))
    }

    pub(super) fn ensure_storage_open(&mut self) -> bool {
        match self.storage {
            StorageHandle::Open(_) => true,
            StorageHandle::Unavailable { next_retry_at } => {
                if Instant::now() >= next_retry_at {
                    self.reopen_storage_and_rebuild();
                }
                matches!(self.storage, StorageHandle::Open(_))
            }
        }
    }

    pub(super) fn reopen_storage_and_rebuild(&mut self) {
        tracing::warn!("reopening storage cleanly");
        let was_open = matches!(self.storage, StorageHandle::Open(_));
        let reopened = {
            // Quiesce link preview disk I/O synchronously before reopening or recovering data_dir.
            let reopen_guard = self
                .link_worker
                .as_ref()
                .map(LinkPreviewWorker::pause_for_reopen);
            // Drop the old storage handle before reopening so locks and transactions are released.
            self.storage = StorageHandle::Unavailable {
                next_retry_at: Instant::now() + self.reopen_retry_backoff,
            };
            let result = (self.storage_opener)(&self.data_dir);
            if let Ok(ref opened) = result {
                if matches!(
                    opened.recovery,
                    Some(StorageRecovery::ResetFromBackup { .. })
                ) && let Err(err) = opened.link_previews.clear()
                {
                    tracing::debug!(
                        error = %err,
                        "failed to clear link preview cache after storage reset"
                    );
                }
                if let Some(guard) = reopen_guard {
                    guard.replace_and_resume(Arc::clone(&opened.link_previews));
                }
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
                self.storage =
                    StorageHandle::Open(ClipboardService::new(opened.repo, opened.blobs));
                self.icons = opened.icons;
                self.hmac_key = opened.hmac_key;
                if let Err(err) = self.rebuild_index_and_collect_blobs() {
                    tracing::error!("failed to rebuild search index after storage reopen: {err}");
                    let transient = err.is_transient();
                    if transient {
                        self.storage = StorageHandle::Unavailable {
                            next_retry_at: Instant::now() + self.reopen_retry_backoff,
                        };
                    }
                    self.catalog = IndexedCatalog::default();
                    self.publish_state();
                    if was_open || !transient {
                        self.emit(UiEvent::Notification(UiNotification::error(
                            "Could not refresh clipboard history after storage recovery",
                        )));
                    }
                } else {
                    self.publish_state();
                }
            }
            Err(err) => {
                tracing::error!("failed to reopen storage: {err}");
                self.storage = StorageHandle::Unavailable {
                    next_retry_at: Instant::now() + self.reopen_retry_backoff,
                };
                if was_open {
                    self.emit(UiEvent::Notification(UiNotification::error(
                        "Clipboard storage is temporarily unavailable",
                    )));
                }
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

    pub(super) fn flush_retention(&mut self, mode: RetentionMode) -> Result<(), StorageError> {
        let policy = self.current_policy();
        if mode != RetentionMode::Shutdown {
            let _ = self.ensure_storage_open();
        }
        let Some(service) = self.storage.as_mut() else {
            if mode != RetentionMode::Shutdown {
                self.retention
                    .reschedule_after(Instant::now(), RETENTION_RETRY_DELAY);
            }
            return Err(StorageError::UncommittedTransaction);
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
                    if mode == RetentionMode::Background {
                        self.publish_state();
                    }
                }
                Ok(())
            }
            Err(err) => {
                tracing::warn!("retention pass failed: {err}");
                if mode != RetentionMode::Shutdown {
                    self.retention
                        .reschedule_after(Instant::now(), RETENTION_RETRY_DELAY);
                    let _ = self.handle_storage_error(&err);
                }
                Err(err)
            }
        }
    }
}

pub(super) fn run_worker_thread(
    init: CoordinatorInit,
    cmd_rx: &Receiver<UiCommand>,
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

    let (update_done_tx, update_done_rx) = unbounded();
    let hmac_key = Zeroizing::new(*init.storage.crypto.hmac_key());
    let storage_opener: StorageOpener<ProdWorkerPorts> = Box::new(|dir| {
        open_or_recover_storage(dir, &WinDpapiSecretStore::new()).map(ReopenedStorage::from)
    });

    let mut state: WorkerState<'_, ProdWorkerPorts> = WorkerState {
        data_dir: init.data_dir,
        config_path: init.config_path,
        config: initial_config,
        storage: StorageHandle::Open(ClipboardService::new(init.storage.repo, init.storage.blobs)),
        icons: init.storage.icons,
        hmac_key,
        storage_opener,
        reopen_retry_backoff: REOPEN_RETRY_BACKOFF,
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
        update_done_tx,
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
            if let Some(service) = state.storage.as_ref()
                && let Err(err) = service.blobs().sweep_orphans(&referenced_blobs)
            {
                tracing::warn!("startup orphan blob sweep failed: {err}");
            }
            let _ = state.flush_retention(RetentionMode::Startup);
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

    run_worker_loop(&mut state, cmd_rx, &update_done_rx, &clip_rx, shutdown_rx);
}

pub(super) fn push_coalesced(batch: &mut Vec<UiCommand>, next: UiCommand) {
    match (batch.last_mut(), next) {
        (
            Some(UiCommand::QueryChanged {
                query: prev_query,
                filter: prev_filter,
            }),
            UiCommand::QueryChanged { query, filter },
        ) => {
            *prev_query = query;
            *prev_filter = filter;
        }
        (
            Some(UiCommand::SelectItem {
                id: prev_id,
                request_id: prev_request_id,
                refresh_metadata_only: prev_refresh_only,
            }),
            UiCommand::SelectItem {
                id,
                request_id,
                refresh_metadata_only,
            },
        ) => {
            let merged_refresh_only = if *prev_id == id && !*prev_refresh_only {
                false
            } else {
                refresh_metadata_only
            };
            *prev_id = id;
            *prev_request_id = request_id;
            *prev_refresh_only = merged_refresh_only;
        }
        (
            Some(UiCommand::RequestImageThumbnails(prev_blobs)),
            UiCommand::RequestImageThumbnails(mut blobs),
        ) => {
            for id in prev_blobs.drain(..) {
                if blobs.len() >= MAX_THUMBNAIL_BATCH {
                    break;
                }
                if !blobs.contains(&id) {
                    blobs.push(id);
                }
            }
            blobs.truncate(MAX_THUMBNAIL_BATCH);
            *prev_blobs = blobs;
        }
        (_, cmd) => {
            batch.push(cmd);
        }
    }
}

pub(super) fn drain_and_coalesce_commands(
    first: UiCommand,
    cmd_rx: &Receiver<UiCommand>,
) -> (Vec<UiCommand>, bool) {
    let mut batch = vec![first];
    let mut disconnected = false;
    for _ in 0..MAX_COALESCE_DRAIN {
        match cmd_rx.try_recv() {
            Ok(next) => push_coalesced(&mut batch, next),
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => {
                disconnected = true;
                break;
            }
        }
    }
    (batch, disconnected)
}

fn drain_paused_clip_events<'a, B: WorkerBackend>(
    active_clip_rx: &mut &'a Receiver<ClipboardEvent>,
    never_clip_rx: &'a Receiver<ClipboardEvent>,
    backend: &mut B,
) {
    if std::ptr::eq(*active_clip_rx, never_clip_rx) {
        return;
    }
    loop {
        match active_clip_rx.try_recv() {
            Ok(_) => {}
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => {
                backend.on_clipboard_disconnected();
                *active_clip_rx = never_clip_rx;
                break;
            }
        }
    }
}

fn run_coalesced_command_batch<'a, B: WorkerBackend>(
    backend: &mut B,
    first: UiCommand,
    cmd_rx: &Receiver<UiCommand>,
    shutdown_rx: &Receiver<()>,
    active_clip_rx: &mut &'a Receiver<ClipboardEvent>,
    never_clip_rx: &'a Receiver<ClipboardEvent>,
) -> bool {
    let (batch, disconnected) = drain_and_coalesce_commands(first, cmd_rx);
    for command in batch {
        if !matches!(shutdown_rx.try_recv(), Err(TryRecvError::Empty)) {
            backend.on_shutdown();
            return false;
        }
        if backend.is_paused() {
            drain_paused_clip_events(active_clip_rx, never_clip_rx, backend);
        }
        if !backend.on_command(command) {
            return false;
        }
        if backend.is_paused() {
            drain_paused_clip_events(active_clip_rx, never_clip_rx, backend);
        }
    }
    if disconnected {
        backend.on_shutdown();
        return false;
    }
    true
}

/// Production event/timer/shutdown loop shared directly by `"snapmob-worker"` and unit tests.
pub(super) fn run_worker_loop<B: WorkerBackend>(
    backend: &mut B,
    cmd_rx: &Receiver<UiCommand>,
    update_done_rx: &Receiver<UpdateCheckOutcome>,
    clip_rx: &Receiver<ClipboardEvent>,
    shutdown_rx: &Receiver<()>,
) {
    let never_clip_rx = never::<ClipboardEvent>();
    let never_update_rx = never::<UpdateCheckOutcome>();
    let mut active_clip_rx = clip_rx;
    let mut active_update_rx = update_done_rx;

    loop {
        let now = Instant::now();
        let storage_retry_rx = backend.storage_retry_after(now).map_or_else(never, after);
        let retention_rx = backend
            .retention_scheduler()
            .time_until_deadline(now)
            .map_or_else(never, after);
        select_biased! {
            recv(shutdown_rx) -> _ => {
                backend.on_shutdown();
                break;
            }
            recv(active_update_rx) -> msg => {
                if let Ok(outcome) = msg {
                    backend.on_update_check_finished(outcome);
                } else {
                    active_update_rx = &never_update_rx;
                }
            }
            recv(cmd_rx) -> msg => {
                if let Ok(first) = msg {
                    if !run_coalesced_command_batch(
                        backend,
                        first,
                        cmd_rx,
                        shutdown_rx,
                        &mut active_clip_rx,
                        &never_clip_rx,
                    ) {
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
            recv(storage_retry_rx) -> _ => {
                backend.on_storage_retry_due();
            }
            recv(retention_rx) -> _ => {
                backend.on_retention_due();
            }
        }
    }
}
