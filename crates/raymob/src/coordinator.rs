use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use chrono::Local;
use crossbeam_channel::{Receiver, Sender, after, bounded, select};
use raymob_core::{
    config::{AppearanceConfig, Config, ConfigStore},
    domain::{BlobId, ClipId, ClipItem, ClipPayload, ContentType, HttpUrl, RgbaImage, TypeFilter},
    ports::{
        AppInfoProvider, BlobStore, ClipboardEvent, ClipboardWatcher, DeleteAllScope,
        HistoryRepository, HotkeyBackendKind, HotkeyManager as _, IconCache, InsertError,
        PasteContent, PasteEngine, PasteMode, PasteOutcome, ShellLauncher, StartupManager as _,
    },
    services::{ClipboardService, IngestError, IngestOutcome, RetentionPolicy, SearchIndex},
};
use raymob_platform::{
    SelfWriteSuppressor, WinAppInfoProvider, WinClipboardWatcher, WinDpapiSecretStore,
    WinHotkeyManager, WinPasteEngine, WinShellLauncher, WinStartupManager, WindowTarget,
};
use raymob_storage::{
    CryptoBox, DecodedImage, DiskIconCache, EncryptedBlobStore, OpenedStorage,
    SqliteHistoryRepository, StorageError, StorageRecovery, open_or_recover_storage,
};

use crate::ui::components::clip_list::{ClipListEntry, ListRow};

/// Verbatim notice shown when auto-paste cannot send input to an elevated target window.
pub const ADMIN_PASTE_NOTICE: &str =
    "Target window runs as Administrator — copied to clipboard, press Ctrl+V";

const COMMAND_CHANNEL_CAPACITY: usize = 64;
const EVENT_CHANNEL_CAPACITY: usize = 128;
const DEFAULT_RETENTION_DELAY: Duration = Duration::from_secs(2);
const DEFAULT_RETENTION_BURST_CAP: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotificationKind {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiNotification {
    pub kind: NotificationKind,
    pub message: String,
}

impl UiNotification {
    #[must_use]
    pub fn info(message: impl Into<String>) -> Self {
        Self {
            kind: NotificationKind::Info,
            message: message.into(),
        }
    }

    #[must_use]
    pub fn warning(message: impl Into<String>) -> Self {
        Self {
            kind: NotificationKind::Warning,
            message: message.into(),
        }
    }

    #[must_use]
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            kind: NotificationKind::Error,
            message: message.into(),
        }
    }
}

/// Returns whether the popup should resurface after a paste attempt so the user sees a
/// fallback or error notice instead of having it swallowed on the hidden window.
#[must_use]
pub fn should_surface_paste_notice(
    outcome: PasteOutcome,
    notification: Option<&UiNotification>,
) -> bool {
    match outcome {
        PasteOutcome::CopiedElevatedTarget | PasteOutcome::CopiedTargetGone => true,
        PasteOutcome::Pasted => false,
        PasteOutcome::CopiedOnly => notification.is_some_and(|notice| {
            matches!(
                notice.kind,
                NotificationKind::Warning | NotificationKind::Error
            )
        }),
    }
}

#[must_use]
pub fn notification_for_paste_outcome(outcome: PasteOutcome) -> Option<UiNotification> {
    match outcome {
        PasteOutcome::Pasted => None,
        PasteOutcome::CopiedOnly => Some(UiNotification::info("Copied to clipboard")),
        PasteOutcome::CopiedElevatedTarget => Some(UiNotification::warning(ADMIN_PASTE_NOTICE)),
        PasteOutcome::CopiedTargetGone => Some(UiNotification::info(
            "Target window closed — copied to clipboard",
        )),
    }
}

#[derive(Clone, Debug)]
pub struct AppStateSnapshot {
    pub rows: Vec<ListRow>,
    pub total_items: usize,
    pub is_paused: bool,
    pub appearance: AppearanceConfig,
}

#[derive(Debug)]
pub enum UiCommand {
    PopupOpened {
        target: Option<WindowTarget>,
    },
    PopupHidden,
    QueryChanged {
        query: String,
        filter: TypeFilter,
    },
    SelectItem {
        id: ClipId,
        request_id: u64,
        refresh_metadata_only: bool,
    },
    Paste {
        id: ClipId,
        mode: PasteMode,
        target: Option<WindowTarget>,
    },
    CopyOnly {
        id: ClipId,
    },
    TogglePin {
        id: ClipId,
    },
    TogglePause,
    DeleteItem {
        id: ClipId,
    },
    DeleteAll {
        scope: DeleteAllScope,
    },
    OpenUrl {
        url: HttpUrl,
    },
    RevealInExplorer {
        path: PathBuf,
    },
    UpdateConfig(Config),
    #[allow(dead_code, reason = "used by worker loop tests and explicit shutdown")]
    Shutdown,
}

#[derive(Debug)]
pub enum UiEvent {
    StateUpdated(AppStateSnapshot),
    ConfigUpdated {
        config: Config,
        active_hotkey_backend: Option<HotkeyBackendKind>,
    },
    SelectedItemLoaded {
        request_id: u64,
        item: Option<ClipItem>,
        preserve_preview: bool,
    },
    PreviewDecoded {
        request_id: u64,
        blob_id: BlobId,
        image: Arc<DecodedImage>,
    },
    PreviewFailed {
        request_id: u64,
        blob_id: BlobId,
    },
    IconResolved {
        icon_key: String,
        icon: Arc<RgbaImage>,
    },
    ActiveTargetResolved {
        target: Option<WindowTarget>,
        display_name: Option<String>,
    },
    PasteCompleted {
        notification: Option<UiNotification>,
        surface_popup: bool,
    },
    PauseChanged {
        is_paused: bool,
    },
    Notification(UiNotification),
}

pub struct CoordinatorInit {
    pub data_dir: PathBuf,
    pub config_path: PathBuf,
    pub config: Config,
    pub storage: OpenedStorage,
    pub suppressor: Arc<SelfWriteSuppressor>,
    pub paused: Arc<AtomicBool>,
    pub hotkey: Arc<Mutex<Option<WinHotkeyManager>>>,
    pub initial_notifications: Vec<UiNotification>,
}

/// Owns the single background storage & clipboard worker thread (`"raymob-worker"`).
pub struct AppCoordinator {
    cmd_tx: Sender<UiCommand>,
    events_rx: Receiver<UiEvent>,
    paused: Arc<AtomicBool>,
    shutdown_flag: Arc<AtomicBool>,
    shutdown_tx: Option<Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl AppCoordinator {
    /// Spawns the single `"raymob-worker"` thread and returns the coordinator handle.
    ///
    /// # Errors
    /// Returns an error if the worker thread cannot be spawned.
    pub fn start(init: CoordinatorInit) -> Result<Self> {
        let (cmd_tx, cmd_rx) = bounded(COMMAND_CHANNEL_CAPACITY);
        let (events_tx, events_rx) = bounded(EVENT_CHANNEL_CAPACITY);
        let (shutdown_tx, shutdown_rx) = bounded(1);
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let paused = Arc::clone(&init.paused);
        let worker_shutdown_flag = Arc::clone(&shutdown_flag);

        let worker = thread::Builder::new()
            .name("raymob-worker".into())
            .spawn(move || {
                run_worker_thread(
                    init,
                    &cmd_rx,
                    &events_tx,
                    &shutdown_rx,
                    &worker_shutdown_flag,
                );
            })
            .context("could not spawn raymob-worker thread")?;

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
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for AppCoordinator {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Sends a UI event unless shutdown has been requested, preventing quit deadlocks even when
/// the bounded UI event channel is full and no longer being drained.
fn emit_event(
    events_tx: &Sender<UiEvent>,
    shutdown_rx: &Receiver<()>,
    shutdown_flag: &AtomicBool,
    event: UiEvent,
) {
    if shutdown_flag.load(Ordering::Acquire) {
        return;
    }
    select! {
        send(events_tx, event) -> _ => {}
        recv(shutdown_rx) -> _ => {}
    }
}

/// Coalesces retention work after clipboard writes into a trailing deadline or burst cap.
#[derive(Debug)]
struct RetentionScheduler {
    dirty: bool,
    writes_since_flush: usize,
    deadline: Option<Instant>,
    delay: Duration,
    burst_cap: usize,
}

impl RetentionScheduler {
    const fn new(delay: Duration, burst_cap: usize) -> Self {
        Self {
            dirty: false,
            writes_since_flush: 0,
            deadline: None,
            delay,
            burst_cap,
        }
    }

    /// Records a write and returns `true` if the burst cap requires an immediate flush.
    fn record_write(&mut self, now: Instant) -> bool {
        self.dirty = true;
        self.writes_since_flush = self.writes_since_flush.saturating_add(1);
        if self.writes_since_flush >= self.burst_cap {
            self.deadline = None;
            true
        } else {
            self.deadline = Some(now + self.delay);
            false
        }
    }

    fn mark_flushed(&mut self) {
        self.dirty = false;
        self.writes_since_flush = 0;
        self.deadline = None;
    }

    const fn is_dirty(&self) -> bool {
        self.dirty
    }

    fn time_until_deadline(&self, now: Instant) -> Option<Duration> {
        self.deadline
            .map(|deadline| deadline.saturating_duration_since(now))
    }
}

/// In-memory search index plus O(1) indexed-item count and cached color swatches.
#[derive(Default)]
struct IndexedCatalog {
    index: SearchIndex,
    indexed_ids: HashSet<ClipId>,
    color_swatches: HashMap<ClipId, [u8; 4]>,
}

impl IndexedCatalog {
    fn upsert(&mut self, item: &ClipItem) {
        self.index.upsert(item);
        self.indexed_ids.insert(item.id);
        if let ClipPayload::Color { rgba, .. } = item.payload {
            self.color_swatches.insert(item.id, rgba);
        } else {
            self.color_swatches.remove(&item.id);
        }
    }

    fn remove(&mut self, id: ClipId) {
        self.index.remove(id);
        self.indexed_ids.remove(&id);
        self.color_swatches.remove(&id);
    }

    fn total_items(&self) -> usize {
        self.indexed_ids.len()
    }

    /// Runs ONE authenticated visit pass to rebuild the index, ID set, color swatches, and
    /// collect all referenced `BlobId`s atomically.
    fn rebuild_from_visit<E>(
        &mut self,
        visit: impl FnOnce(&mut dyn FnMut(&ClipItem)) -> Result<(), E>,
    ) -> Result<HashSet<BlobId>, E> {
        let mut next_index = SearchIndex::default();
        let mut next_ids = HashSet::new();
        let mut next_colors = HashMap::new();
        let mut referenced_blobs = HashSet::new();

        visit(&mut |item| {
            next_index.upsert(item);
            next_ids.insert(item.id);
            match &item.payload {
                ClipPayload::Color { rgba, .. } => {
                    next_colors.insert(item.id, *rgba);
                }
                ClipPayload::Image { blob_id, .. } => {
                    referenced_blobs.insert(blob_id.clone());
                }
                _ => {}
            }
        })?;

        self.index = next_index;
        self.indexed_ids = next_ids;
        self.color_swatches = next_colors;
        Ok(referenced_blobs)
    }

    fn query_rows(&mut self, query: &str, filter: TypeFilter) -> Vec<ListRow> {
        let today = Local::now().date_naive();
        let sections = self.index.query(query, filter, today);
        let mut rows = Vec::new();
        for section in sections {
            if section.ids.is_empty() {
                continue;
            }
            rows.push(ListRow::SectionHeader(section.kind));
            for id in section.ids {
                if let Some(row) = self.index.row(id) {
                    let snippet = if row.content_type == ContentType::Image {
                        format!("Image {}", row.snippet)
                    } else {
                        row.snippet.clone()
                    };
                    rows.push(ListRow::Entry(ClipListEntry {
                        id,
                        content_type: row.content_type,
                        snippet,
                        is_pinned: row.is_pinned,
                        color_rgba: self.color_swatches.get(&id).copied(),
                    }));
                }
            }
        }
        rows
    }
}

trait WorkerBackend {
    fn retention_scheduler(&self) -> &RetentionScheduler;
    fn on_command(&mut self, command: UiCommand) -> bool;
    fn on_clipboard_event(&mut self, event: &ClipboardEvent);
    fn on_clipboard_disconnected(&mut self);
    fn on_retention_due(&mut self);
    fn on_shutdown(&mut self);
}

struct WorkerState<'a> {
    data_dir: PathBuf,
    config_path: PathBuf,
    config: Config,
    service: Option<ClipboardService<SqliteHistoryRepository, EncryptedBlobStore>>,
    icons: DiskIconCache,
    crypto: Arc<CryptoBox>,
    catalog: IndexedCatalog,
    paste_engine: WinPasteEngine,
    app_info: Arc<WinAppInfoProvider>,
    shell_launcher: WinShellLauncher,
    startup_manager: Option<WinStartupManager>,
    hotkey: Arc<Mutex<Option<WinHotkeyManager>>>,
    watcher: Option<WinClipboardWatcher>,
    paused: Arc<AtomicBool>,
    query: String,
    filter: TypeFilter,
    retention: RetentionScheduler,
    events_tx: &'a Sender<UiEvent>,
    shutdown_rx: &'a Receiver<()>,
    shutdown_flag: &'a AtomicBool,
}

impl WorkerState<'_> {
    fn emit(&self, event: UiEvent) {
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
        }
    }

    fn publish_state(&mut self) {
        let snapshot = self.snapshot();
        self.emit(UiEvent::StateUpdated(snapshot));
    }

    fn active_hotkey_backend(&self) -> Option<HotkeyBackendKind> {
        self.hotkey
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(WinHotkeyManager::active_backend))
    }

    fn publish_config(&self) {
        self.emit(UiEvent::ConfigUpdated {
            config: self.config.clone(),
            active_hotkey_backend: self.active_hotkey_backend(),
        });
    }

    fn handle_update_config(&mut self, next_config: Config) {
        let prev = self.config.clone();
        let mut candidate = next_config;
        let mut errors: Vec<String> = Vec::new();
        let mut warning: Option<String> = None;
        let mut rebind_succeeded = false;
        let mut startup_changed = false;

        if candidate.hotkey != prev.hotkey {
            match self.rebind_hotkey(&candidate.hotkey) {
                Ok(true) => rebind_succeeded = true,
                Ok(false) => {
                    warning = Some(
                        "Shortcut saved — restart RayMOB to activate global hotkey".to_owned(),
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

        let config_changed = candidate != prev;
        let retention_changed = candidate.history.retention_days != prev.history.retention_days
            || candidate.history.max_items != prev.history.max_items;
        self.config = candidate;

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

    fn rebind_hotkey(&self, chord: &raymob_core::domain::HotkeyChord) -> Result<bool, String> {
        let guard = self
            .hotkey
            .lock()
            .map_err(|_| "Hotkey service lock was poisoned".to_owned())?;
        let Some(manager) = guard.as_ref() else {
            return Ok(false);
        };
        manager
            .rebind(chord)
            .map(|_| true)
            .map_err(|err| format!("Could not register shortcut: {err}"))
    }

    fn apply_startup_toggle(&self, enabled: bool) -> Result<(), String> {
        let Some(manager) = self.startup_manager.as_ref() else {
            return Err("Could not locate RayMOB executable for startup registration".to_owned());
        };
        manager
            .set_enabled(enabled)
            .map_err(|err| format!("Could not update Windows startup setting: {err}"))
    }

    fn rebuild_index_and_collect_blobs(&mut self) -> Result<HashSet<BlobId>, StorageError> {
        let Some(service) = self.service.as_ref() else {
            return Err(StorageError::UncommittedTransaction);
        };
        let repo = service.repository();
        self.catalog.rebuild_from_visit(|visit| repo.visit(visit))
    }

    fn reopen_storage_and_rebuild(&mut self) {
        tracing::warn!("reopening storage cleanly after unresolved transaction");
        // Drop the old SQLite connection before reopening so locks and transactions are released.
        drop(self.service.take());
        match open_or_recover_storage(&self.data_dir, &WinDpapiSecretStore::new()) {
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

    fn handle_storage_error(&mut self, err: &StorageError) -> bool {
        if matches!(err, StorageError::UncommittedTransaction) {
            self.reopen_storage_and_rebuild();
            true
        } else {
            false
        }
    }

    fn flush_retention(&mut self, publish_to_ui: bool) {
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

    fn handle_select_item(&mut self, id: ClipId, request_id: u64, refresh_metadata_only: bool) {
        let Some(service) = self.service.as_ref() else {
            return;
        };
        let item = match service.repository().get(id) {
            Ok(item) => item,
            Err(err) => {
                tracing::warn!("failed to load clip {}: {err}", id.value());
                let _ = self.handle_storage_error(&err);
                return;
            }
        };

        self.emit(UiEvent::SelectedItemLoaded {
            request_id,
            item: item.clone(),
            preserve_preview: refresh_metadata_only,
        });

        let Some(item) = item else {
            return;
        };

        if !refresh_metadata_only
            && let ClipPayload::Image { ref blob_id, .. } = item.payload
            && let Some(service) = self.service.as_ref()
        {
            match service.blobs().decode_preview_cached(blob_id) {
                Ok(image) => {
                    self.emit(UiEvent::PreviewDecoded {
                        request_id,
                        blob_id: blob_id.clone(),
                        image,
                    });
                }
                Err(err) => {
                    tracing::warn!("failed to decode preview {}: {err}", blob_id.as_str());
                    self.emit(UiEvent::PreviewFailed {
                        request_id,
                        blob_id: blob_id.clone(),
                    });
                }
            }
        }

        if !refresh_metadata_only {
            self.resolve_source_icon(&item);
        }
    }

    fn resolve_source_icon(&mut self, item: &ClipItem) {
        let Some(icon_key) = item.source_app.icon_key.as_deref() else {
            return;
        };
        match self.icons.read(icon_key) {
            Ok(Some(icon)) => {
                self.emit(UiEvent::IconResolved {
                    icon_key: icon_key.to_owned(),
                    icon: Arc::new(icon),
                });
                return;
            }
            Ok(None) => {}
            Err(err) => {
                tracing::debug!("icon cache read failed for {icon_key}: {err}");
            }
        }

        let Some(exe_path) = item.source_app.exe_path.as_deref() else {
            return;
        };
        match self.app_info.extract_icon_rgba_32(exe_path) {
            Ok(Some(icon)) => {
                if let Err(err) = self.icons.write(icon_key, &icon) {
                    tracing::debug!("icon cache write failed for {icon_key}: {err}");
                }
                self.emit(UiEvent::IconResolved {
                    icon_key: icon_key.to_owned(),
                    icon: Arc::new(icon),
                });
            }
            Ok(None) => {}
            Err(err) => {
                tracing::debug!("icon extraction failed for {}: {err}", exe_path.display());
            }
        }
    }

    fn write_item_to_clipboard(&mut self, id: ClipId, mode: PasteMode) -> Result<bool, String> {
        let item = {
            let Some(service) = self.service.as_ref() else {
                return Err("Clipboard storage is unavailable".to_owned());
            };
            match service.repository().get(id) {
                Ok(Some(item)) => item,
                Ok(None) => return Ok(false),
                Err(err) => {
                    let msg = format!("Could not load clipboard item: {err}");
                    let _ = self.handle_storage_error(&err);
                    return Err(msg);
                }
            }
        };

        let write_result = match &item.payload {
            ClipPayload::Text { text, .. } => self
                .paste_engine
                .write_clipboard(PasteContent::Text(text), mode),
            ClipPayload::Link { url } => self
                .paste_engine
                .write_clipboard(PasteContent::Text(url.raw()), mode),
            ClipPayload::Email { address } => self
                .paste_engine
                .write_clipboard(PasteContent::Text(address.raw()), mode),
            ClipPayload::Color { raw, .. } => self
                .paste_engine
                .write_clipboard(PasteContent::Text(raw), mode),
            ClipPayload::File { paths, .. } => self
                .paste_engine
                .write_clipboard(PasteContent::Files(paths), mode),
            ClipPayload::Image { blob_id, .. } => {
                let Some(service) = self.service.as_ref() else {
                    return Err("Clipboard storage is unavailable".to_owned());
                };
                let image = service
                    .blobs()
                    .read(blob_id)
                    .map_err(|err| format!("Could not read clipboard image: {err}"))?;
                self.paste_engine
                    .write_clipboard(PasteContent::Image(&image), mode)
            }
        };

        write_result.map_err(|err| format!("Could not write to clipboard: {err}"))?;

        if let Some(service) = self.service.as_mut() {
            match service.promote_on_recall(id, now_unix_ms()) {
                Ok(Some(promoted)) => self.catalog.upsert(&promoted),
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!("promote_on_recall failed: {err}");
                    let _ = self.handle_storage_error(&err);
                }
            }
        }
        Ok(true)
    }

    fn handle_paste_command(&mut self, id: ClipId, mode: PasteMode, target: Option<WindowTarget>) {
        if let Some(service) = self.service.as_ref() {
            service.blobs().shrink_cache_on_hide();
        }
        match self.write_item_to_clipboard(id, mode) {
            Ok(true) => {
                self.publish_state();
                match self.paste_engine.paste_to(target.as_ref()) {
                    Ok(outcome) => {
                        let notification = notification_for_paste_outcome(outcome);
                        let surface_popup =
                            should_surface_paste_notice(outcome, notification.as_ref());
                        self.emit(UiEvent::PasteCompleted {
                            notification,
                            surface_popup,
                        });
                    }
                    Err(err) => {
                        tracing::warn!("paste failed: {err}");
                        let notification = Some(UiNotification::warning(
                            "Could not paste automatically — copied to clipboard",
                        ));
                        let surface_popup = should_surface_paste_notice(
                            PasteOutcome::CopiedOnly,
                            notification.as_ref(),
                        );
                        self.emit(UiEvent::PasteCompleted {
                            notification,
                            surface_popup,
                        });
                    }
                }
            }
            Ok(false) => {}
            Err(message) => {
                self.emit(UiEvent::PasteCompleted {
                    notification: Some(UiNotification::error(message)),
                    surface_popup: true,
                });
            }
        }
    }

    fn handle_copy_only_command(&mut self, id: ClipId) {
        if let Some(service) = self.service.as_ref() {
            service.blobs().shrink_cache_on_hide();
        }
        match self.write_item_to_clipboard(id, PasteMode::Default) {
            Ok(true) => {
                self.publish_state();
                self.emit(UiEvent::Notification(UiNotification::info(
                    "Copied to clipboard",
                )));
            }
            Ok(false) => {}
            Err(message) => {
                self.emit(UiEvent::Notification(UiNotification::error(message)));
            }
        }
    }

    fn handle_delete_item(&mut self, id: ClipId) {
        let Some(service) = self.service.as_mut() else {
            return;
        };
        match service.delete_item(id) {
            Ok(outcome) => {
                for failure in &outcome.cleanup_failures {
                    tracing::warn!(
                        blob_id = failure.blob_id.as_str(),
                        error = %failure.error,
                        "blob cleanup failed during delete_item"
                    );
                }
                for deleted_id in outcome.deleted {
                    self.catalog.remove(deleted_id);
                }
                self.publish_state();
            }
            Err(err) => {
                tracing::warn!("delete_item failed: {err}");
                if !self.handle_storage_error(&err) {
                    self.emit(UiEvent::Notification(UiNotification::error(
                        "Could not delete clipboard entry",
                    )));
                }
            }
        }
    }

    fn handle_delete_all(&mut self, scope: DeleteAllScope) {
        let Some(service) = self.service.as_mut() else {
            return;
        };
        match service.delete_all(scope) {
            Ok(outcome) => {
                for failure in &outcome.cleanup_failures {
                    tracing::warn!(
                        blob_id = failure.blob_id.as_str(),
                        error = %failure.error,
                        "blob cleanup failed during delete_all"
                    );
                }
                for deleted_id in outcome.deleted {
                    self.catalog.remove(deleted_id);
                }
                self.publish_state();
            }
            Err(err) => {
                tracing::warn!("delete_all failed: {err}");
                if !self.handle_storage_error(&err) {
                    self.emit(UiEvent::Notification(UiNotification::error(
                        "Could not clear clipboard history",
                    )));
                }
            }
        }
    }

    fn handle_toggle_pin(&mut self, id: ClipId) {
        let Some(service) = self.service.as_mut() else {
            return;
        };
        match service.toggle_pin(id) {
            Ok(Some(updated)) => {
                self.catalog.upsert(&updated);
                self.publish_state();
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!("toggle_pin failed: {err}");
                let _ = self.handle_storage_error(&err);
            }
        }
    }
}

impl WorkerBackend for WorkerState<'_> {
    fn retention_scheduler(&self) -> &RetentionScheduler {
        &self.retention
    }

    fn on_command(&mut self, command: UiCommand) -> bool {
        match command {
            UiCommand::PopupOpened { target } => {
                let display_name = target.as_ref().and_then(|win| {
                    self.app_info
                        .source_app(Some(win))
                        .ok()
                        .flatten()
                        .map(|info| info.display_name)
                });
                self.emit(UiEvent::ActiveTargetResolved {
                    target,
                    display_name,
                });
                self.query.clear();
                self.filter = TypeFilter::All;
                self.publish_state();
            }
            UiCommand::PopupHidden => {
                if let Some(service) = self.service.as_ref() {
                    service.blobs().shrink_cache_on_hide();
                }
            }
            UiCommand::QueryChanged { query, filter } => {
                self.query = query;
                self.filter = filter;
                self.publish_state();
            }
            UiCommand::SelectItem {
                id,
                request_id,
                refresh_metadata_only,
            } => {
                self.handle_select_item(id, request_id, refresh_metadata_only);
            }
            UiCommand::Paste { id, mode, target } => {
                self.handle_paste_command(id, mode, target);
            }
            UiCommand::CopyOnly { id } => {
                self.handle_copy_only_command(id);
            }
            UiCommand::TogglePin { id } => {
                self.handle_toggle_pin(id);
            }
            UiCommand::TogglePause => {
                let next = !self.paused.load(Ordering::Acquire);
                self.paused.store(next, Ordering::Release);
                self.emit(UiEvent::PauseChanged { is_paused: next });
                self.publish_state();
            }
            UiCommand::DeleteItem { id } => {
                self.handle_delete_item(id);
            }
            UiCommand::DeleteAll { scope } => {
                self.handle_delete_all(scope);
            }
            UiCommand::OpenUrl { url } => {
                if let Err(err) = self.shell_launcher.open_url(&url) {
                    self.emit(UiEvent::Notification(UiNotification::error(format!(
                        "Could not open URL: {err}"
                    ))));
                }
            }
            UiCommand::RevealInExplorer { path } => {
                if let Err(err) = self.shell_launcher.reveal_in_explorer(&path) {
                    self.emit(UiEvent::Notification(UiNotification::error(format!(
                        "Could not reveal file in Explorer: {err}"
                    ))));
                }
            }
            UiCommand::UpdateConfig(next_config) => {
                self.handle_update_config(next_config);
            }
            UiCommand::Shutdown => {
                self.on_shutdown();
                return false;
            }
        }
        true
    }

    fn on_clipboard_event(&mut self, event: &ClipboardEvent) {
        let max_image_mb = self.config.history.max_image_mb;
        let hmac_key = *self.crypto.hmac_key();
        let Some(service) = self.service.as_mut() else {
            return;
        };
        match service.ingest(event, &hmac_key, max_image_mb) {
            Ok(IngestOutcome::Ignored) => {}
            Ok(IngestOutcome::ImageExceedsLimit) => {
                self.emit(UiEvent::Notification(UiNotification::warning(format!(
                    "Skipped image larger than {max_image_mb} MB limit",
                ))));
            }
            Ok(IngestOutcome::Recorded { item }) => {
                self.catalog.upsert(&item);
                self.publish_state();
                if self.retention.record_write(Instant::now()) {
                    self.flush_retention(true);
                }
            }
            Err(IngestError::Insert {
                error: InsertError::Unknown(ref storage_err),
                ..
            }) => {
                tracing::warn!("clip insert commit state unknown: {storage_err}; refreshing state");
                if !self.handle_storage_error(storage_err) {
                    match self.rebuild_index_and_collect_blobs() {
                        Ok(_) => self.publish_state(),
                        Err(rebuild_err) => {
                            tracing::error!(
                                "failed to refresh clipboard index after unknown insert outcome: {rebuild_err}"
                            );
                            self.emit(UiEvent::Notification(UiNotification::error(
                                "Could not refresh clipboard history after storage error",
                            )));
                        }
                    }
                }
            }
            Err(IngestError::Insert {
                error: InsertError::Uncommitted(ref storage_err),
                ..
            }) => {
                tracing::warn!("clip insert uncommitted: {storage_err}");
                let _ = self.handle_storage_error(storage_err);
            }
            Err(IngestError::History(ref storage_err)) => {
                tracing::warn!("clipboard history lookup failed: {storage_err}");
                let _ = self.handle_storage_error(storage_err);
            }
            Err(IngestError::BlobWrite(ref storage_err)) => {
                tracing::warn!("clipboard image blob write failed: {storage_err}");
            }
        }
    }

    fn on_clipboard_disconnected(&mut self) {
        tracing::warn!("clipboard watcher channel disconnected; monitoring stopped");
        self.emit(UiEvent::Notification(UiNotification::warning(
            "Clipboard monitoring stopped unexpectedly",
        )));
    }

    fn on_retention_due(&mut self) {
        self.flush_retention(true);
    }

    fn on_shutdown(&mut self) {
        if self.retention.is_dirty() {
            // Never publish UI events during shutdown so worker.join() cannot deadlock on a
            // full UI channel.
            self.flush_retention(false);
        }
    }
}

fn run_worker_thread(
    init: CoordinatorInit,
    cmd_rx: &Receiver<UiCommand>,
    events_tx: &Sender<UiEvent>,
    shutdown_rx: &Receiver<()>,
    shutdown_flag: &AtomicBool,
) {
    let app_info = Arc::new(WinAppInfoProvider::new());
    let startup_manager = std::env::current_exe().ok().map(WinStartupManager::new);
    let mut initial_config = init.config;
    if let Some(manager) = startup_manager.as_ref()
        && let Ok(actual_enabled) = manager.is_enabled()
    {
        initial_config.system.launch_at_startup = actual_enabled;
    }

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
        paused: Arc::clone(&init.paused),
        query: String::new(),
        filter: TypeFilter::All,
        retention: RetentionScheduler::new(DEFAULT_RETENTION_DELAY, DEFAULT_RETENTION_BURST_CAP),
        events_tx,
        shutdown_rx,
        shutdown_flag,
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

    let (_never_tx, never_rx) = bounded::<ClipboardEvent>(1);
    let clip_rx = watcher
        .as_ref()
        .map_or_else(|| never_rx.clone(), |w| w.events().clone());
    state.watcher = watcher;

    run_worker_loop(&mut state, cmd_rx, &clip_rx, shutdown_rx);

    drop(state.watcher.take());
}

/// Production event/timer/shutdown loop shared directly by `"raymob-worker"` and unit tests.
fn run_worker_loop<B: WorkerBackend>(
    backend: &mut B,
    cmd_rx: &Receiver<UiCommand>,
    clip_rx: &Receiver<ClipboardEvent>,
    shutdown_rx: &Receiver<()>,
) {
    let (_never_tx, never_rx) = bounded::<ClipboardEvent>(1);
    let mut active_clip_rx = clip_rx;

    loop {
        if let Some(remaining) = backend
            .retention_scheduler()
            .time_until_deadline(Instant::now())
        {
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
                        backend.on_clipboard_event(&event);
                    } else {
                        backend.on_clipboard_disconnected();
                        active_clip_rx = &never_rx;
                    }
                }
                recv(after(remaining)) -> _ => {
                    backend.on_retention_due();
                }
            }
        } else {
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
                        backend.on_clipboard_event(&event);
                    } else {
                        backend.on_clipboard_disconnected();
                        active_clip_rx = &never_rx;
                    }
                }
            }
        }
    }
}

fn format_save_failure_message(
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

#[must_use]
pub fn now_unix_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        fmt,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        thread,
        time::{Duration, Instant},
    };

    use crossbeam_channel::{Receiver, Sender, bounded};
    use raymob_core::{
        domain::{
            BlobId, ClipId, ClipItem, ClipPayload, ClipboardSnapshot, ContentHash, ContentType,
            ExeName, RgbaImage, SourceAppInfo,
        },
        ports::{
            BlobStore, BlobWrite, ClipboardEvent, DeletedClip, HistoryRepository, InsertError,
            NewClip, PasteOutcome, RetentionEntry,
        },
        services::{ClipboardService, IngestOutcome, RetentionPolicy},
    };

    use super::{
        ADMIN_PASTE_NOTICE, IndexedCatalog, NotificationKind, RetentionScheduler, UiCommand,
        UiEvent, UiNotification, WorkerBackend, emit_event, notification_for_paste_outcome,
        now_unix_ms, run_worker_loop, should_surface_paste_notice,
    };

    #[derive(Debug)]
    struct MockError;

    impl fmt::Display for MockError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("mock error")
        }
    }

    impl std::error::Error for MockError {}

    #[derive(Clone, Default)]
    struct SharedMemoryRepo {
        items: Arc<Mutex<HashMap<ClipId, ClipItem>>>,
        next_id: Arc<Mutex<i64>>,
    }

    impl SharedMemoryRepo {
        fn len(&self) -> usize {
            self.items.lock().expect("lock").len()
        }
    }

    impl HistoryRepository for SharedMemoryRepo {
        type Error = MockError;

        fn get(&self, id: ClipId) -> Result<Option<ClipItem>, Self::Error> {
            Ok(self.items.lock().expect("lock").get(&id).cloned())
        }

        fn visit(&self, visit: &mut dyn FnMut(&ClipItem)) -> Result<(), Self::Error> {
            for item in self.items.lock().expect("lock").values() {
                visit(item);
            }
            Ok(())
        }

        fn retention_entries(&self) -> Result<Vec<RetentionEntry>, Self::Error> {
            Ok(self
                .items
                .lock()
                .expect("lock")
                .values()
                .map(RetentionEntry::from)
                .collect())
        }

        fn insert(&mut self, clip: NewClip) -> Result<ClipItem, InsertError<Self::Error>> {
            let mut next = self.next_id.lock().expect("lock");
            *next += 1;
            let id = ClipId::new(*next).expect("positive id");
            let item = clip.with_id(id);
            self.items.lock().expect("lock").insert(id, item.clone());
            Ok(item)
        }

        fn record_duplicate(
            &mut self,
            _hash: &ContentHash,
            _source_app: &SourceAppInfo,
            _copied_at_ms: i64,
        ) -> Result<Option<ClipItem>, Self::Error> {
            Ok(None)
        }

        fn toggle_pin(&mut self, id: ClipId) -> Result<Option<ClipItem>, Self::Error> {
            let mut items = self.items.lock().expect("lock");
            if let Some(item) = items.get_mut(&id) {
                item.is_pinned = !item.is_pinned;
                return Ok(Some(item.clone()));
            }
            Ok(None)
        }

        fn promote_on_recall(
            &mut self,
            id: ClipId,
            recalled_at_ms: i64,
        ) -> Result<Option<ClipItem>, Self::Error> {
            let mut items = self.items.lock().expect("lock");
            if let Some(item) = items.get_mut(&id) {
                item.last_copied_at = recalled_at_ms;
                return Ok(Some(item.clone()));
            }
            Ok(None)
        }

        fn delete(&mut self, ids: &[ClipId]) -> Result<Vec<DeletedClip>, Self::Error> {
            let mut items = self.items.lock().expect("lock");
            let mut deleted = Vec::new();
            for &id in ids {
                if items.remove(&id).is_some() {
                    deleted.push(DeletedClip {
                        id,
                        unreferenced_blob: None,
                    });
                }
            }
            Ok(deleted)
        }
    }

    struct NoopBlobs;

    impl BlobStore for NoopBlobs {
        type Error = MockError;

        fn write(
            &mut self,
            _image: &RgbaImage,
            _max_image_mb: u32,
        ) -> Result<BlobWrite, MockError> {
            Err(MockError)
        }

        fn read(&self, _id: &BlobId) -> Result<RgbaImage, MockError> {
            Err(MockError)
        }

        fn delete(&mut self, _id: &BlobId) -> Result<(), MockError> {
            Ok(())
        }
    }

    struct TestWorkerBackend<'a> {
        service: ClipboardService<SharedMemoryRepo, NoopBlobs>,
        policy: RetentionPolicy,
        hmac_key: [u8; 32],
        retention: RetentionScheduler,
        events_tx: &'a Sender<UiEvent>,
        shutdown_rx: &'a Receiver<()>,
        shutdown_flag: &'a AtomicBool,
        flushed_tx: &'a Sender<Vec<ClipId>>,
        commands_handled: Arc<AtomicUsize>,
        disconnects_seen: Arc<AtomicUsize>,
    }

    impl TestWorkerBackend<'_> {
        fn flush_retention(&mut self, publish_to_ui: bool) {
            if let Ok(outcome) = self.service.run_retention(self.policy, now_unix_ms()) {
                self.retention.mark_flushed();
                let _ = self.flushed_tx.try_send(outcome.deleted);
                if publish_to_ui {
                    emit_event(
                        self.events_tx,
                        self.shutdown_rx,
                        self.shutdown_flag,
                        UiEvent::Notification(UiNotification::info("retention flushed")),
                    );
                }
            }
        }
    }

    impl WorkerBackend for TestWorkerBackend<'_> {
        fn retention_scheduler(&self) -> &RetentionScheduler {
            &self.retention
        }

        fn on_command(&mut self, command: UiCommand) -> bool {
            self.commands_handled.fetch_add(1, Ordering::AcqRel);
            if matches!(command, UiCommand::Shutdown) {
                self.on_shutdown();
                return false;
            }
            true
        }

        fn on_clipboard_event(&mut self, event: &ClipboardEvent) {
            if matches!(
                self.service.ingest(event, &self.hmac_key, 20),
                Ok(IngestOutcome::Recorded { .. })
            ) {
                emit_event(
                    self.events_tx,
                    self.shutdown_rx,
                    self.shutdown_flag,
                    UiEvent::Notification(UiNotification::info("recorded")),
                );
                if self.retention.record_write(Instant::now()) {
                    self.flush_retention(true);
                }
            }
        }

        fn on_clipboard_disconnected(&mut self) {
            self.disconnects_seen.fetch_add(1, Ordering::AcqRel);
            emit_event(
                self.events_tx,
                self.shutdown_rx,
                self.shutdown_flag,
                UiEvent::Notification(UiNotification::warning(
                    "Clipboard monitoring stopped unexpectedly",
                )),
            );
        }

        fn on_retention_due(&mut self) {
            self.flush_retention(true);
        }

        fn on_shutdown(&mut self) {
            if self.retention.is_dirty() {
                self.flush_retention(false);
            }
        }
    }

    fn make_text_event(label: &str, copied_at_ms: i64) -> ClipboardEvent {
        ClipboardEvent {
            snapshot: ClipboardSnapshot {
                has_unicode_text: true,
                unicode_text: Some(label.to_owned()),
                ..ClipboardSnapshot::default()
            },
            source_app: SourceAppInfo {
                exe_name: ExeName::parse("notepad.exe").expect("exe"),
                display_name: "Notepad".to_owned(),
                exe_path: None,
                icon_key: None,
            },
            copied_at_ms,
        }
    }

    fn make_clip_item(id: i64, text: &str) -> ClipItem {
        ClipItem {
            id: ClipId::new(id).expect("positive id"),
            content_hash: ContentHash::new([u8::try_from(id).expect("small id"); 32]),
            content_type: ContentType::Text,
            payload: ClipPayload::Text {
                text: text.to_owned(),
                char_count: text.chars().count(),
                word_count: text.split_whitespace().count(),
            },
            source_app: SourceAppInfo {
                exe_name: ExeName::parse("notepad.exe").expect("exe"),
                display_name: "Notepad".to_owned(),
                exe_path: None,
                icon_key: None,
            },
            is_pinned: false,
            times_copied: 1,
            first_copied_at: 1_700_000_000_000 + id,
            last_copied_at: 1_700_000_000_000 + id,
        }
    }

    #[test]
    fn test_admin_paste_notice_copy() {
        let expected = "Target window runs as Administrator — copied to clipboard, press Ctrl+V";
        assert_eq!(ADMIN_PASTE_NOTICE, expected);

        let notice = notification_for_paste_outcome(PasteOutcome::CopiedElevatedTarget)
            .expect("elevated target must produce a user notice");
        assert_eq!(notice.kind, NotificationKind::Warning);
        assert_eq!(notice.message, expected);
    }

    #[test]
    fn test_paste_notice_resurface_policy() {
        let admin_notice = notification_for_paste_outcome(PasteOutcome::CopiedElevatedTarget);
        assert!(should_surface_paste_notice(
            PasteOutcome::CopiedElevatedTarget,
            admin_notice.as_ref()
        ));

        let gone_notice = notification_for_paste_outcome(PasteOutcome::CopiedTargetGone);
        assert!(should_surface_paste_notice(
            PasteOutcome::CopiedTargetGone,
            gone_notice.as_ref()
        ));

        assert!(!should_surface_paste_notice(PasteOutcome::Pasted, None));

        let copied_info = notification_for_paste_outcome(PasteOutcome::CopiedOnly);
        assert!(!should_surface_paste_notice(
            PasteOutcome::CopiedOnly,
            copied_info.as_ref()
        ));

        let paste_err =
            UiNotification::warning("Could not paste automatically — copied to clipboard");
        assert!(should_surface_paste_notice(
            PasteOutcome::CopiedOnly,
            Some(&paste_err)
        ));
    }

    #[test]
    fn test_indexed_catalog_tracks_total_items_in_o1() {
        let mut catalog = IndexedCatalog::default();
        assert_eq!(catalog.total_items(), 0);

        let item1 = make_clip_item(1, "hello world");
        let item2 = make_clip_item(2, "rust gpui");
        catalog.upsert(&item1);
        catalog.upsert(&item2);
        assert_eq!(catalog.total_items(), 2);

        // Updating an existing ClipId (duplicate or pin toggle) must not inflate total_items.
        let mut item1_dup = item1.clone();
        item1_dup.times_copied = 2;
        catalog.upsert(&item1_dup);
        assert_eq!(catalog.total_items(), 2);

        // Removing an entry decrements total_items; removing a missing ID is a no-op.
        catalog.remove(item1.id);
        catalog.remove(item1.id);
        assert_eq!(catalog.total_items(), 1);

        // Rebuilding resets total_items accurately.
        let rebuilt = [
            make_clip_item(10, "a"),
            make_clip_item(11, "b"),
            make_clip_item(12, "c"),
        ];
        catalog
            .rebuild_from_visit::<MockError>(|visit| {
                for item in &rebuilt {
                    visit(item);
                }
                Ok(())
            })
            .expect("rebuild");
        assert_eq!(catalog.total_items(), 3);
    }

    #[test]
    fn test_coordinator_trailing_retention_flush_runs_after_burst() {
        let repo = SharedMemoryRepo::default();
        let repo_probe = repo.clone();
        let (cmd_tx, cmd_rx) = bounded(16);
        let (clip_tx, clip_rx) = bounded(16);
        let (events_tx, _events_rx) = bounded(64);
        let (shutdown_tx, shutdown_rx) = bounded(1);
        let (flushed_tx, flushed_rx) = bounded(4);
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let worker_flag = Arc::clone(&shutdown_flag);

        let handle = thread::spawn(move || {
            let mut backend = TestWorkerBackend {
                service: ClipboardService::new(repo, NoopBlobs),
                policy: RetentionPolicy {
                    retention_days: 30,
                    max_items: 3,
                },
                hmac_key: [7u8; 32],
                retention: RetentionScheduler::new(Duration::from_millis(80), 32),
                events_tx: &events_tx,
                shutdown_rx: &shutdown_rx,
                shutdown_flag: &worker_flag,
                flushed_tx: &flushed_tx,
                commands_handled: Arc::new(AtomicUsize::new(0)),
                disconnects_seen: Arc::new(AtomicUsize::new(0)),
            };
            run_worker_loop(&mut backend, &cmd_rx, &clip_rx, &shutdown_rx);
        });

        let base_ms = now_unix_ms();
        for idx in 0..5i64 {
            clip_tx
                .send(make_text_event(
                    &format!("burst-item-{idx}"),
                    base_ms + idx * 10,
                ))
                .expect("send clip");
        }

        // No further clipboard event is sent; the trailing timer must flush automatically.
        let deleted = flushed_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("trailing retention flush must fire without another clipboard event");
        assert_eq!(deleted.len(), 2);
        assert_eq!(repo_probe.len(), 3);

        shutdown_flag.store(true, Ordering::Release);
        drop(shutdown_tx);
        drop(cmd_tx);
        handle.join().expect("worker exit");
    }

    #[test]
    fn test_worker_loop_burst_cap_flushes_immediately() {
        let repo = SharedMemoryRepo::default();
        let repo_probe = repo.clone();
        let (_cmd_tx, cmd_rx) = bounded(16);
        let (clip_tx, clip_rx) = bounded(16);
        let (events_tx, _events_rx) = bounded(64);
        let (shutdown_tx, shutdown_rx) = bounded(1);
        let (flushed_tx, flushed_rx) = bounded(4);
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let worker_flag = Arc::clone(&shutdown_flag);

        let handle = thread::spawn(move || {
            let mut backend = TestWorkerBackend {
                service: ClipboardService::new(repo, NoopBlobs),
                policy: RetentionPolicy {
                    retention_days: 30,
                    max_items: 2,
                },
                hmac_key: [9u8; 32],
                // Very long trailing delay (60s), tiny burst cap (4) -> must flush immediately!
                retention: RetentionScheduler::new(Duration::from_secs(60), 4),
                events_tx: &events_tx,
                shutdown_rx: &shutdown_rx,
                shutdown_flag: &worker_flag,
                flushed_tx: &flushed_tx,
                commands_handled: Arc::new(AtomicUsize::new(0)),
                disconnects_seen: Arc::new(AtomicUsize::new(0)),
            };
            run_worker_loop(&mut backend, &cmd_rx, &clip_rx, &shutdown_rx);
        });

        let base_ms = now_unix_ms();
        for idx in 0..4i64 {
            clip_tx
                .send(make_text_event(
                    &format!("cap-item-{idx}"),
                    base_ms + idx * 10,
                ))
                .expect("send clip");
        }

        let deleted = flushed_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("burst cap must flush immediately without waiting for 60s delay");
        assert_eq!(deleted.len(), 2);
        assert_eq!(repo_probe.len(), 2);

        shutdown_flag.store(true, Ordering::Release);
        drop(shutdown_tx);
        handle.join().expect("worker exit");
    }

    #[test]
    fn test_worker_loop_shutdown_flushes_dirty_retention_without_deadlocking_on_full_events() {
        let repo = SharedMemoryRepo::default();
        let repo_probe = repo.clone();
        let (_cmd_tx, cmd_rx) = bounded(1);
        let (clip_tx, clip_rx) = bounded(16);
        // Tiny 1-slot event channel that is NEVER drained to reproduce the quit deadlock scenario.
        let (events_tx, _events_rx) = bounded(1);
        let (shutdown_tx, shutdown_rx) = bounded(1);
        let (flushed_tx, flushed_rx) = bounded(4);
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let worker_flag = Arc::clone(&shutdown_flag);

        let handle = thread::spawn(move || {
            let mut backend = TestWorkerBackend {
                service: ClipboardService::new(repo, NoopBlobs),
                policy: RetentionPolicy {
                    retention_days: 30,
                    max_items: 2,
                },
                hmac_key: [11u8; 32],
                retention: RetentionScheduler::new(Duration::from_secs(60), 32),
                events_tx: &events_tx,
                shutdown_rx: &shutdown_rx,
                shutdown_flag: &worker_flag,
                flushed_tx: &flushed_tx,
                commands_handled: Arc::new(AtomicUsize::new(0)),
                disconnects_seen: Arc::new(AtomicUsize::new(0)),
            };
            run_worker_loop(&mut backend, &cmd_rx, &clip_rx, &shutdown_rx);
        });

        let base_ms = now_unix_ms();
        for idx in 0..4i64 {
            clip_tx
                .send(make_text_event(
                    &format!("full-item-{idx}"),
                    base_ms + idx * 10,
                ))
                .expect("send clip");
        }
        // Give the worker a brief moment to fill events_tx and block on emit_event.
        thread::sleep(Duration::from_millis(50));

        // Signal shutdown while events_rx is completely full and unconsumed.
        shutdown_flag.store(true, Ordering::Release);
        drop(shutdown_tx);

        // Worker must unblock immediately, flush dirty retention silently, and exit.
        let (done_tx, done_rx) = bounded(1);
        thread::spawn(move || {
            handle.join().expect("worker join");
            let _ = done_tx.send(());
        });
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("shutdown must not deadlock when events_rx is full");

        // Dirty retention was flushed on shutdown (at least the ingested items above max_items).
        assert!(repo_probe.len() <= 2);
        let _ = flushed_rx.try_recv();
    }

    #[test]
    fn test_worker_loop_handles_disconnected_clip_rx_without_spinning() {
        let repo = SharedMemoryRepo::default();
        let (cmd_tx, cmd_rx) = bounded(16);
        let (clip_tx, clip_rx) = bounded::<ClipboardEvent>(4);
        let (events_tx, events_rx) = bounded(16);
        let (shutdown_tx, shutdown_rx) = bounded(1);
        let (flushed_tx, _flushed_rx) = bounded(4);
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let worker_flag = Arc::clone(&shutdown_flag);
        let commands_handled = Arc::new(AtomicUsize::new(0));
        let disconnects_seen = Arc::new(AtomicUsize::new(0));
        let worker_cmds = Arc::clone(&commands_handled);
        let worker_disc = Arc::clone(&disconnects_seen);

        let handle = thread::spawn(move || {
            let mut backend = TestWorkerBackend {
                service: ClipboardService::new(repo, NoopBlobs),
                policy: RetentionPolicy {
                    retention_days: 30,
                    max_items: 10,
                },
                hmac_key: [13u8; 32],
                retention: RetentionScheduler::new(Duration::from_secs(60), 32),
                events_tx: &events_tx,
                shutdown_rx: &shutdown_rx,
                shutdown_flag: &worker_flag,
                flushed_tx: &flushed_tx,
                commands_handled: worker_cmds,
                disconnects_seen: worker_disc,
            };
            run_worker_loop(&mut backend, &cmd_rx, &clip_rx, &shutdown_rx);
        });

        // Disconnect the clipboard watcher channel.
        drop(clip_tx);

        // Expect exactly one disconnect warning notification (not a spin storm).
        let first = events_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("disconnect notice");
        assert!(matches!(first, UiEvent::Notification(_)));

        // Wait briefly and verify disconnect callback fired ONLY ONCE (proving zero busy-spin).
        thread::sleep(Duration::from_millis(60));
        assert_eq!(disconnects_seen.load(Ordering::Acquire), 1);

        // Subsequent commands and shutdown still execute cleanly.
        cmd_tx.send(UiCommand::PopupHidden).expect("send cmd");
        cmd_tx.send(UiCommand::Shutdown).expect("send shutdown");

        let (done_tx, done_rx) = bounded(1);
        thread::spawn(move || {
            handle.join().expect("worker exit");
            let _ = done_tx.send(());
        });
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker must exit cleanly after clip_rx disconnect");
        assert_eq!(commands_handled.load(Ordering::Acquire), 2);
        drop(shutdown_tx);
    }

    struct TestSecretStore;

    impl raymob_core::ports::SecretStore for TestSecretStore {
        fn protect(
            &self,
            plaintext: &[u8],
        ) -> Result<Vec<u8>, raymob_core::ports::SecretStoreError> {
            Ok(plaintext.to_vec())
        }

        fn unprotect(
            &self,
            protected: &[u8],
        ) -> Result<Vec<u8>, raymob_core::ports::SecretStoreError> {
            Ok(protected.to_vec())
        }
    }

    fn build_temp_worker_state<'a>(
        data_dir: std::path::PathBuf,
        config_path: std::path::PathBuf,
        config: raymob_core::config::Config,
        events_tx: &'a Sender<UiEvent>,
        shutdown_rx: &'a Receiver<()>,
        shutdown_flag: &'a AtomicBool,
    ) -> super::WorkerState<'a> {
        use raymob_platform::{
            SelfWriteSuppressor, WinAppInfoProvider, WinPasteEngine, WinShellLauncher,
        };
        use raymob_storage::open_or_recover_storage;

        let storage = open_or_recover_storage(&data_dir, &TestSecretStore).expect("open storage");
        let suppressor = Arc::new(SelfWriteSuppressor::new());
        super::WorkerState {
            data_dir,
            config_path,
            config,
            service: Some(ClipboardService::new(storage.repo, storage.blobs)),
            icons: storage.icons,
            crypto: storage.crypto,
            catalog: IndexedCatalog::default(),
            paste_engine: WinPasteEngine::new(suppressor),
            app_info: Arc::new(WinAppInfoProvider::new()),
            shell_launcher: WinShellLauncher::new(),
            startup_manager: None,
            hotkey: Arc::new(Mutex::new(None)),
            watcher: None,
            paused: Arc::new(AtomicBool::new(false)),
            query: String::new(),
            filter: raymob_core::domain::TypeFilter::All,
            retention: RetentionScheduler::new(
                Duration::from_secs(3600),
                super::DEFAULT_RETENTION_BURST_CAP,
            ),
            events_tx,
            shutdown_rx,
            shutdown_flag,
        }
    }

    #[test]
    fn test_settings_retention_change_triggers_immediate_retention_flush() {
        use raymob_core::config::{Config, ConfigStore};

        let unique = format!("raymob-t8-ret-{}-{}", std::process::id(), now_unix_ms());
        let root = std::env::temp_dir().join(unique);
        let data_dir = root.join("data");
        let config_path = root.join("config.toml");
        std::fs::create_dir_all(&data_dir).expect("create temp data dir");

        let mut config = Config::default();
        config.history.retention_days = 90;
        config.history.max_items = 100;
        ConfigStore::save_atomic(&config_path, &config).expect("save initial config");

        let (events_tx, events_rx) = bounded(64);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let shutdown_flag = AtomicBool::new(false);
        let mut worker = build_temp_worker_state(
            data_dir,
            config_path.clone(),
            config.clone(),
            &events_tx,
            &shutdown_rx,
            &shutdown_flag,
        );

        let base_ms = now_unix_ms();
        let forty_days_ms = 40 * 24 * 60 * 60 * 1_000i64;
        worker.on_clipboard_event(&make_text_event("old-unpinned", base_ms - forty_days_ms));
        worker.on_clipboard_event(&make_text_event("old-pinned", base_ms - forty_days_ms + 10));
        let pinned_id = worker
            .catalog
            .query_rows("old-pinned", raymob_core::domain::TypeFilter::All)
            .into_iter()
            .find_map(|row| row.entry_id())
            .expect("pinned item id");
        worker.on_command(UiCommand::TogglePin { id: pinned_id });

        for idx in 0..3i64 {
            worker.on_clipboard_event(&make_text_event(
                &format!("retention-item-{idx}"),
                base_ms + idx * 100,
            ));
        }
        assert_eq!(worker.catalog.total_items(), 5);
        while events_rx.try_recv().is_ok() {}

        let mut updated_days = config;
        updated_days.history.retention_days = 7;
        worker.on_command(UiCommand::UpdateConfig(updated_days.clone()));
        assert_eq!(
            worker.catalog.total_items(),
            4,
            "lowering retention_days in Settings must purge expired unpinned items immediately"
        );

        let mut updated_max = updated_days;
        updated_max.history.max_items = 2;
        worker.on_command(UiCommand::UpdateConfig(updated_max));
        assert_eq!(
            worker.catalog.total_items(),
            2,
            "lowering max_items to 2 must immediately retain 1 pinned + 1 newest unpinned entry"
        );
        let pinned_still_present = worker
            .catalog
            .query_rows("old-pinned", raymob_core::domain::TypeFilter::All)
            .into_iter()
            .any(|row| row.entry_id() == Some(pinned_id));
        assert!(
            pinned_still_present,
            "pinned entry must survive immediate retention flush"
        );
        let persisted = ConfigStore::load_or_recover(&config_path).expect("reload config");
        assert_eq!(persisted.config.history.retention_days, 7);
        assert_eq!(persisted.config.history.max_items, 2);

        drop(worker);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_settings_save_failure_rolls_back_config_and_emits_error() {
        use raymob_core::config::{Config, ThemeMode};

        use super::format_save_failure_message;

        let unique = format!(
            "raymob-t8-rollback-{}-{}",
            std::process::id(),
            now_unix_ms()
        );
        let root = std::env::temp_dir().join(unique);
        let data_dir = root.join("data");
        // Point config_path at an existing directory so ConfigStore::save_atomic fails deterministically.
        let unwritable_config_path = root.join("config_is_a_directory");
        std::fs::create_dir_all(&data_dir).expect("create temp data dir");
        std::fs::create_dir_all(&unwritable_config_path).expect("create blocking config dir");

        let initial_config = Config::default();
        let (events_tx, events_rx) = bounded(64);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let shutdown_flag = AtomicBool::new(false);
        let mut worker = build_temp_worker_state(
            data_dir,
            unwritable_config_path,
            initial_config.clone(),
            &events_tx,
            &shutdown_rx,
            &shutdown_flag,
        );

        let base_ms = now_unix_ms();
        for idx in 0..3i64 {
            worker.on_clipboard_event(&make_text_event(
                &format!("keep-item-{idx}"),
                base_ms + idx * 100,
            ));
        }
        while events_rx.try_recv().is_ok() {}

        let mut attempted = initial_config.clone();
        attempted.appearance.theme = ThemeMode::Light;
        attempted.history.max_items = 1;
        worker.on_command(UiCommand::UpdateConfig(attempted));

        // Config and history must remain unchanged after save failure.
        assert_eq!(worker.config, initial_config);
        assert_eq!(
            worker.catalog.total_items(),
            3,
            "failed config save must not run retention with unsaved max_items"
        );

        let mut saw_rolled_back_config = false;
        let mut saw_error_notice = false;
        while let Ok(event) = events_rx.try_recv() {
            match event {
                UiEvent::ConfigUpdated { config, .. } => {
                    assert_eq!(config, initial_config);
                    saw_rolled_back_config = true;
                }
                UiEvent::Notification(notice) => {
                    assert_eq!(notice.kind, NotificationKind::Error);
                    assert!(notice.message.starts_with("Could not save settings:"));
                    saw_error_notice = true;
                }
                _ => {}
            }
        }
        assert!(
            saw_rolled_back_config,
            "worker must emit UiEvent::ConfigUpdated with rolled-back config"
        );
        assert!(
            saw_error_notice,
            "worker must emit an error notification on save_atomic failure"
        );

        // Verify rollback error details are surfaced when rollback itself fails.
        let msg = format_save_failure_message(
            &"disk full",
            &["could not restore previous global hotkey: access denied".to_owned()],
        );
        assert!(
            msg.contains("rollback warning")
                && msg.contains("could not restore previous global hotkey"),
            "rollback failure must be surfaced in error message, got: {msg}"
        );

        drop(worker);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_noop_update_config_emits_no_saved_notification_or_state_refresh() {
        use raymob_core::config::{Config, ConfigStore};

        let unique = format!("raymob-noop-cfg-{}-{}", std::process::id(), now_unix_ms());
        let root = std::env::temp_dir().join(unique);
        let data_dir = root.join("data");
        let config_path = root.join("config.toml");
        std::fs::create_dir_all(&data_dir).expect("create temp data dir");

        let config = Config::default();
        ConfigStore::save_atomic(&config_path, &config).expect("save initial config");

        let (events_tx, events_rx) = bounded(64);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let shutdown_flag = AtomicBool::new(false);
        let mut worker = build_temp_worker_state(
            data_dir,
            config_path,
            config.clone(),
            &events_tx,
            &shutdown_rx,
            &shutdown_flag,
        );
        while events_rx.try_recv().is_ok() {}

        worker.on_command(UiCommand::UpdateConfig(config));

        let mut saw_config_updated = false;
        while let Ok(event) = events_rx.try_recv() {
            match event {
                UiEvent::ConfigUpdated { .. } => saw_config_updated = true,
                UiEvent::Notification(notice) => {
                    panic!("no-op UpdateConfig must not emit notification: {notice:?}");
                }
                UiEvent::StateUpdated(_) => {
                    panic!("no-op UpdateConfig must not emit redundant StateUpdated snapshot");
                }
                _ => {}
            }
        }
        assert!(
            saw_config_updated,
            "no-op UpdateConfig still emits ConfigUpdated to keep Settings inputs synced"
        );

        drop(worker);
        let _ = std::fs::remove_dir_all(&root);
    }
}
