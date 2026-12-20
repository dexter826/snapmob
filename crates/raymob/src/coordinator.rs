use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use chrono::Local;
use crossbeam_channel::{Receiver, Sender, after, bounded, select};
use raymob_core::{
    config::{AppearanceConfig, Config},
    domain::{BlobId, ClipId, ClipItem, ClipPayload, ContentType, HttpUrl, RgbaImage, TypeFilter},
    ports::{
        AppInfoProvider, BlobStore, ClipboardEvent, ClipboardWatcher, DeleteAllScope,
        HistoryRepository, IconCache, InsertError, PasteContent, PasteEngine, PasteMode,
        PasteOutcome, ShellLauncher,
    },
    services::{ClipboardService, IngestError, IngestOutcome, RetentionPolicy, SearchIndex},
};
use raymob_platform::{
    SelfWriteSuppressor, WinAppInfoProvider, WinClipboardWatcher, WinDpapiSecretStore,
    WinPasteEngine, WinShellLauncher, WinStartupManager, WindowTarget,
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
#[allow(
    dead_code,
    reason = "delete, shell, and explicit pause commands are wired for Task 8 overlays"
)]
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
    SetPaused(bool),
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
    Shutdown,
}

#[derive(Debug)]
pub enum UiEvent {
    StateUpdated(AppStateSnapshot),
    SelectedItemLoaded {
        request_id: u64,
        item: Option<ClipItem>,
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
    pub initial_notifications: Vec<UiNotification>,
}

/// Owns the single background storage & clipboard worker thread (`"raymob-worker"`).
pub struct AppCoordinator {
    cmd_tx: Sender<UiCommand>,
    events_rx: Receiver<UiEvent>,
    paused: Arc<AtomicBool>,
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
        let paused = Arc::clone(&init.paused);

        let worker = thread::Builder::new()
            .name("raymob-worker".into())
            .spawn(move || {
                run_worker_thread(init, &cmd_rx, &events_tx);
            })
            .context("could not spawn raymob-worker thread")?;

        Ok(Self {
            cmd_tx,
            events_rx,
            paused,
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

    pub fn shutdown(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = self.cmd_tx.send(UiCommand::Shutdown);
            let _ = worker.join();
        }
    }
}

impl Drop for AppCoordinator {
    fn drop(&mut self) {
        self.shutdown();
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

struct WorkerState {
    data_dir: PathBuf,
    _config_path: PathBuf,
    config: Config,
    service: Option<ClipboardService<SqliteHistoryRepository, EncryptedBlobStore>>,
    icons: DiskIconCache,
    crypto: Arc<CryptoBox>,
    index: SearchIndex,
    color_swatches: HashMap<ClipId, [u8; 4]>,
    paste_engine: WinPasteEngine,
    app_info: Arc<WinAppInfoProvider>,
    shell_launcher: WinShellLauncher,
    _startup_manager: Option<WinStartupManager>,
    paused: Arc<AtomicBool>,
    query: String,
    filter: TypeFilter,
    retention: RetentionScheduler,
}

impl WorkerState {
    fn current_policy(&self) -> RetentionPolicy {
        RetentionPolicy {
            retention_days: self.config.history.retention_days,
            max_items: self.config.history.max_items,
        }
    }

    fn snapshot(&mut self) -> AppStateSnapshot {
        let today = Local::now().date_naive();
        let sections = self.index.query(&self.query, self.filter, today);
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
        AppStateSnapshot {
            rows,
            total_items: self.total_indexed_count(),
            is_paused: self.paused.load(Ordering::Acquire),
            appearance: self.config.appearance,
        }
    }

    fn total_indexed_count(&mut self) -> usize {
        let today = Local::now().date_naive();
        self.index
            .query("", TypeFilter::All, today)
            .into_iter()
            .map(|section| section.ids.len())
            .sum()
    }

    fn publish_state(&mut self, events_tx: &Sender<UiEvent>) {
        let snapshot = self.snapshot();
        let _ = events_tx.send(UiEvent::StateUpdated(snapshot));
    }

    fn upsert_indexed(&mut self, item: &ClipItem) {
        self.index.upsert(item);
        if let ClipPayload::Color { rgba, .. } = item.payload {
            self.color_swatches.insert(item.id, rgba);
        } else {
            self.color_swatches.remove(&item.id);
        }
    }

    fn remove_indexed(&mut self, id: ClipId) {
        self.index.remove(id);
        self.color_swatches.remove(&id);
    }

    /// Runs ONE authenticated `repo.visit` pass to build `SearchIndex`, track color swatches,
    /// and collect all referenced `BlobId`s.
    fn rebuild_index_and_collect_blobs(&mut self) -> Result<HashSet<BlobId>, StorageError> {
        let Some(service) = self.service.as_ref() else {
            return Err(StorageError::UncommittedTransaction);
        };
        let mut next_index = SearchIndex::default();
        let mut next_colors = HashMap::new();
        let mut referenced_blobs = HashSet::new();

        service.repository().visit(&mut |item| {
            next_index.upsert(item);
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
        self.color_swatches = next_colors;
        Ok(referenced_blobs)
    }

    fn reopen_storage_and_rebuild(&mut self, events_tx: &Sender<UiEvent>) {
        tracing::warn!("reopening storage cleanly after unresolved transaction");
        // Drop the old SQLite connection before reopening so locks and transactions are released.
        drop(self.service.take());
        match open_or_recover_storage(&self.data_dir, &WinDpapiSecretStore::new()) {
            Ok(opened) => {
                if let Some(StorageRecovery::ResetFromBackup { backup_dir }) = opened.recovery {
                    let _ =
                        events_tx.send(UiEvent::Notification(UiNotification::warning(format!(
                            "History storage was reset; previous data backed up to {}",
                            backup_dir.display()
                        ))));
                }
                self.service = Some(ClipboardService::new(opened.repo, opened.blobs));
                self.icons = opened.icons;
                self.crypto = opened.crypto;
                if let Err(err) = self.rebuild_index_and_collect_blobs() {
                    tracing::error!("failed to rebuild search index after storage reopen: {err}");
                    let _ = events_tx.send(UiEvent::Notification(UiNotification::error(
                        "Could not refresh clipboard history after storage recovery",
                    )));
                } else {
                    self.publish_state(events_tx);
                }
            }
            Err(err) => {
                tracing::error!("failed to reopen storage: {err}");
                let _ = events_tx.send(UiEvent::Notification(UiNotification::error(
                    "Clipboard storage is temporarily unavailable",
                )));
            }
        }
    }

    fn handle_storage_error(&mut self, err: &StorageError, events_tx: &Sender<UiEvent>) -> bool {
        if matches!(err, StorageError::UncommittedTransaction) {
            self.reopen_storage_and_rebuild(events_tx);
            true
        } else {
            false
        }
    }

    fn flush_retention(&mut self, events_tx: &Sender<UiEvent>) {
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
                        self.remove_indexed(id);
                    }
                    self.publish_state(events_tx);
                }
            }
            Err(err) => {
                tracing::warn!("retention pass failed: {err}");
                self.retention.mark_flushed();
                let _ = self.handle_storage_error(&err, events_tx);
            }
        }
    }

    fn handle_clipboard_event(&mut self, event: &ClipboardEvent, events_tx: &Sender<UiEvent>) {
        let max_image_mb = self.config.history.max_image_mb;
        let hmac_key = *self.crypto.hmac_key();
        let Some(service) = self.service.as_mut() else {
            return;
        };
        match service.ingest(event, &hmac_key, max_image_mb) {
            Ok(IngestOutcome::Ignored) => {}
            Ok(IngestOutcome::ImageExceedsLimit) => {
                let _ = events_tx.send(UiEvent::Notification(UiNotification::warning(format!(
                    "Skipped image larger than {max_image_mb} MB limit",
                ))));
            }
            Ok(IngestOutcome::Recorded { item }) => {
                self.upsert_indexed(&item);
                self.publish_state(events_tx);
                if self.retention.record_write(Instant::now()) {
                    self.flush_retention(events_tx);
                }
            }
            Err(IngestError::Insert {
                error: InsertError::Unknown(ref storage_err),
                ..
            }) => {
                tracing::warn!("clip insert commit state unknown: {storage_err}; refreshing state");
                if !self.handle_storage_error(storage_err, events_tx)
                    && self.rebuild_index_and_collect_blobs().is_ok()
                {
                    self.publish_state(events_tx);
                }
            }
            Err(IngestError::Insert {
                error: InsertError::Uncommitted(ref storage_err),
                ..
            }) => {
                tracing::warn!("clip insert uncommitted: {storage_err}");
                let _ = self.handle_storage_error(storage_err, events_tx);
            }
            Err(IngestError::History(ref storage_err)) => {
                tracing::warn!("clipboard history lookup failed: {storage_err}");
                let _ = self.handle_storage_error(storage_err, events_tx);
            }
            Err(IngestError::BlobWrite(ref storage_err)) => {
                tracing::warn!("clipboard image blob write failed: {storage_err}");
            }
        }
    }

    fn handle_select_item(&mut self, id: ClipId, request_id: u64, events_tx: &Sender<UiEvent>) {
        let Some(service) = self.service.as_ref() else {
            return;
        };
        let item = match service.repository().get(id) {
            Ok(item) => item,
            Err(err) => {
                tracing::warn!("failed to load clip {}: {err}", id.value());
                let _ = self.handle_storage_error(&err, events_tx);
                return;
            }
        };

        let _ = events_tx.send(UiEvent::SelectedItemLoaded {
            request_id,
            item: item.clone(),
        });

        let Some(item) = item else {
            return;
        };

        if let ClipPayload::Image { ref blob_id, .. } = item.payload
            && let Some(service) = self.service.as_ref()
        {
            match service.blobs().decode_preview_cached(blob_id) {
                Ok(image) => {
                    let _ = events_tx.send(UiEvent::PreviewDecoded {
                        request_id,
                        blob_id: blob_id.clone(),
                        image,
                    });
                }
                Err(err) => {
                    tracing::warn!("failed to decode preview {}: {err}", blob_id.as_str());
                    let _ = events_tx.send(UiEvent::PreviewFailed {
                        request_id,
                        blob_id: blob_id.clone(),
                    });
                }
            }
        }

        self.resolve_source_icon(&item, events_tx);
    }

    fn resolve_source_icon(&mut self, item: &ClipItem, events_tx: &Sender<UiEvent>) {
        let Some(icon_key) = item.source_app.icon_key.as_deref() else {
            return;
        };
        match self.icons.read(icon_key) {
            Ok(Some(icon)) => {
                let _ = events_tx.send(UiEvent::IconResolved {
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
                let _ = events_tx.send(UiEvent::IconResolved {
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

    fn write_item_to_clipboard(
        &mut self,
        id: ClipId,
        mode: PasteMode,
        events_tx: &Sender<UiEvent>,
    ) -> Result<bool, String> {
        let item = {
            let Some(service) = self.service.as_ref() else {
                return Err("Clipboard storage is unavailable".to_owned());
            };
            match service.repository().get(id) {
                Ok(Some(item)) => item,
                Ok(None) => return Ok(false),
                Err(err) => {
                    let msg = format!("Could not load clipboard item: {err}");
                    let _ = self.handle_storage_error(&err, events_tx);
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
                Ok(Some(promoted)) => self.upsert_indexed(&promoted),
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!("promote_on_recall failed: {err}");
                    let _ = self.handle_storage_error(&err, events_tx);
                }
            }
        }
        Ok(true)
    }

    fn handle_paste_command(
        &mut self,
        id: ClipId,
        mode: PasteMode,
        target: Option<WindowTarget>,
        events_tx: &Sender<UiEvent>,
    ) {
        if let Some(service) = self.service.as_ref() {
            service.blobs().shrink_cache_on_hide();
        }
        match self.write_item_to_clipboard(id, mode, events_tx) {
            Ok(true) => {
                self.publish_state(events_tx);
                match self.paste_engine.paste_to(target.as_ref()) {
                    Ok(outcome) => {
                        let notification = notification_for_paste_outcome(outcome);
                        let _ = events_tx.send(UiEvent::PasteCompleted { notification });
                    }
                    Err(err) => {
                        tracing::warn!("paste failed: {err}");
                        let _ = events_tx.send(UiEvent::PasteCompleted {
                            notification: Some(UiNotification::warning(
                                "Could not paste automatically — copied to clipboard",
                            )),
                        });
                    }
                }
            }
            Ok(false) => {}
            Err(message) => {
                let _ = events_tx.send(UiEvent::Notification(UiNotification::error(message)));
            }
        }
    }

    fn handle_copy_only_command(&mut self, id: ClipId, events_tx: &Sender<UiEvent>) {
        if let Some(service) = self.service.as_ref() {
            service.blobs().shrink_cache_on_hide();
        }
        match self.write_item_to_clipboard(id, PasteMode::Default, events_tx) {
            Ok(true) => {
                self.publish_state(events_tx);
                let _ = events_tx.send(UiEvent::Notification(UiNotification::info(
                    "Copied to clipboard",
                )));
            }
            Ok(false) => {}
            Err(message) => {
                let _ = events_tx.send(UiEvent::Notification(UiNotification::error(message)));
            }
        }
    }

    fn handle_delete_item(&mut self, id: ClipId, events_tx: &Sender<UiEvent>) {
        let Some(service) = self.service.as_mut() else {
            return;
        };
        match service.delete_item(id) {
            Ok(outcome) => {
                for deleted_id in outcome.deleted {
                    self.remove_indexed(deleted_id);
                }
                self.publish_state(events_tx);
            }
            Err(err) => {
                tracing::warn!("delete_item failed: {err}");
                let _ = self.handle_storage_error(&err, events_tx);
            }
        }
    }

    fn handle_delete_all(&mut self, scope: DeleteAllScope, events_tx: &Sender<UiEvent>) {
        let Some(service) = self.service.as_mut() else {
            return;
        };
        match service.delete_all(scope) {
            Ok(outcome) => {
                for deleted_id in outcome.deleted {
                    self.remove_indexed(deleted_id);
                }
                self.publish_state(events_tx);
            }
            Err(err) => {
                tracing::warn!("delete_all failed: {err}");
                let _ = self.handle_storage_error(&err, events_tx);
            }
        }
    }

    fn handle_toggle_pin(&mut self, id: ClipId, events_tx: &Sender<UiEvent>) {
        let Some(service) = self.service.as_mut() else {
            return;
        };
        match service.toggle_pin(id) {
            Ok(Some(updated)) => {
                self.upsert_indexed(&updated);
                self.publish_state(events_tx);
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!("toggle_pin failed: {err}");
                let _ = self.handle_storage_error(&err, events_tx);
            }
        }
    }

    fn handle_command(&mut self, command: UiCommand, events_tx: &Sender<UiEvent>) -> bool {
        match command {
            UiCommand::PopupOpened { target } => {
                let display_name = target.as_ref().and_then(|win| {
                    self.app_info
                        .source_app(Some(win))
                        .ok()
                        .flatten()
                        .map(|info| info.display_name)
                });
                let _ = events_tx.send(UiEvent::ActiveTargetResolved {
                    target,
                    display_name,
                });
                self.query.clear();
                self.filter = TypeFilter::All;
                self.publish_state(events_tx);
            }
            UiCommand::PopupHidden => {
                if let Some(service) = self.service.as_ref() {
                    service.blobs().shrink_cache_on_hide();
                }
            }
            UiCommand::QueryChanged { query, filter } => {
                self.query = query;
                self.filter = filter;
                self.publish_state(events_tx);
            }
            UiCommand::SelectItem { id, request_id } => {
                self.handle_select_item(id, request_id, events_tx);
            }
            UiCommand::Paste { id, mode, target } => {
                self.handle_paste_command(id, mode, target, events_tx);
            }
            UiCommand::CopyOnly { id } => {
                self.handle_copy_only_command(id, events_tx);
            }
            UiCommand::TogglePin { id } => {
                self.handle_toggle_pin(id, events_tx);
            }
            UiCommand::TogglePause => {
                let next = !self.paused.load(Ordering::Acquire);
                self.paused.store(next, Ordering::Release);
                let _ = events_tx.send(UiEvent::PauseChanged { is_paused: next });
                self.publish_state(events_tx);
            }
            UiCommand::SetPaused(paused) => {
                self.paused.store(paused, Ordering::Release);
                let _ = events_tx.send(UiEvent::PauseChanged { is_paused: paused });
                self.publish_state(events_tx);
            }
            UiCommand::DeleteItem { id } => {
                self.handle_delete_item(id, events_tx);
            }
            UiCommand::DeleteAll { scope } => {
                self.handle_delete_all(scope, events_tx);
            }
            UiCommand::OpenUrl { url } => {
                if let Err(err) = self.shell_launcher.open_url(&url) {
                    let _ = events_tx.send(UiEvent::Notification(UiNotification::error(format!(
                        "Could not open URL: {err}"
                    ))));
                }
            }
            UiCommand::RevealInExplorer { path } => {
                if let Err(err) = self.shell_launcher.reveal_in_explorer(&path) {
                    let _ = events_tx.send(UiEvent::Notification(UiNotification::error(format!(
                        "Could not reveal file in Explorer: {err}"
                    ))));
                }
            }
            UiCommand::Shutdown => {
                if self.retention.is_dirty() {
                    self.flush_retention(events_tx);
                }
                return false;
            }
        }
        true
    }
}

fn run_worker_thread(
    init: CoordinatorInit,
    cmd_rx: &Receiver<UiCommand>,
    events_tx: &Sender<UiEvent>,
) {
    let app_info = Arc::new(WinAppInfoProvider::new());
    let startup_manager = std::env::current_exe().ok().map(WinStartupManager::new);

    let mut state = WorkerState {
        data_dir: init.data_dir,
        _config_path: init.config_path,
        config: init.config,
        service: Some(ClipboardService::new(init.storage.repo, init.storage.blobs)),
        icons: init.storage.icons,
        crypto: init.storage.crypto,
        index: SearchIndex::default(),
        color_swatches: HashMap::new(),
        paste_engine: WinPasteEngine::new(Arc::clone(&init.suppressor)),
        app_info: Arc::clone(&app_info),
        shell_launcher: WinShellLauncher::new(),
        _startup_manager: startup_manager,
        paused: Arc::clone(&init.paused),
        query: String::new(),
        filter: TypeFilter::All,
        retention: RetentionScheduler::new(DEFAULT_RETENTION_DELAY, DEFAULT_RETENTION_BURST_CAP),
    };

    for notification in init.initial_notifications {
        let _ = events_tx.send(UiEvent::Notification(notification));
    }

    // Startup step 4: ONE authenticated repo.visit pass BEFORE starting the clipboard watcher.
    match state.rebuild_index_and_collect_blobs() {
        Ok(referenced_blobs) => {
            if let Some(service) = state.service.as_ref()
                && let Err(err) = service.blobs().sweep_orphans(&referenced_blobs)
            {
                tracing::warn!("startup orphan blob sweep failed: {err}");
            }
            state.flush_retention(events_tx);
            state.publish_state(events_tx);
        }
        Err(err) => {
            tracing::error!("startup history visit failed: {err}");
            let _ = events_tx.send(UiEvent::Notification(UiNotification::error(
                "Could not load clipboard history on startup",
            )));
            state.publish_state(events_tx);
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
            let _ = events_tx.send(UiEvent::Notification(UiNotification::error(
                "Clipboard monitoring could not start",
            )));
            None
        }
    };

    let (_never_tx, never_rx) = bounded::<ClipboardEvent>(1);
    let clip_rx = watcher.as_ref().map_or(&never_rx, ClipboardWatcher::events);

    run_worker_loop(&mut state, cmd_rx, clip_rx, events_tx);

    drop(watcher);
}

fn run_worker_loop(
    state: &mut WorkerState,
    cmd_rx: &Receiver<UiCommand>,
    clip_rx: &Receiver<ClipboardEvent>,
    events_tx: &Sender<UiEvent>,
) {
    loop {
        if let Some(remaining) = state.retention.time_until_deadline(Instant::now()) {
            select! {
                recv(cmd_rx) -> msg => {
                    if let Ok(command) = msg {
                        if !state.handle_command(command, events_tx) {
                            break;
                        }
                    } else {
                        if state.retention.is_dirty() {
                            state.flush_retention(events_tx);
                        }
                        break;
                    }
                }
                recv(clip_rx) -> msg => {
                    if let Ok(event) = msg {
                        state.handle_clipboard_event(&event, events_tx);
                    }
                }
                recv(after(remaining)) -> _ => {
                    state.flush_retention(events_tx);
                }
            }
        } else {
            select! {
                recv(cmd_rx) -> msg => {
                    if let Ok(command) = msg {
                        if !state.handle_command(command, events_tx) {
                            break;
                        }
                    } else {
                        if state.retention.is_dirty() {
                            state.flush_retention(events_tx);
                        }
                        break;
                    }
                }
                recv(clip_rx) -> msg => {
                    if let Ok(event) = msg {
                        state.handle_clipboard_event(&event, events_tx);
                    }
                }
            }
        }
    }
}

#[must_use]
pub fn now_unix_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[cfg(test)]
#[derive(Clone, Copy)]
struct RetentionWorkerConfig {
    policy: RetentionPolicy,
    hmac_key: [u8; 32],
    delay: Duration,
    burst_cap: usize,
}

/// Generic coalesced ingestion/retention worker loop used by tests to verify the
/// trailing retention timer without touching Win32 clipboard or SQLite.
#[cfg(test)]
fn run_coalesced_retention_worker<R, B>(
    mut service: ClipboardService<R, B>,
    config: RetentionWorkerConfig,
    clip_rx: &Receiver<ClipboardEvent>,
    stop_rx: &Receiver<()>,
    flushed_tx: &Sender<Vec<ClipId>>,
) where
    R: HistoryRepository,
    B: BlobStore,
{
    let mut scheduler = RetentionScheduler::new(config.delay, config.burst_cap);

    let flush = |service: &mut ClipboardService<R, B>, scheduler: &mut RetentionScheduler| {
        if let Ok(outcome) = service.run_retention(config.policy, now_unix_ms()) {
            scheduler.mark_flushed();
            let _ = flushed_tx.send(outcome.deleted);
        }
    };

    loop {
        if let Some(remaining) = scheduler.time_until_deadline(Instant::now()) {
            select! {
                recv(stop_rx) -> _ => break,
                recv(clip_rx) -> msg => {
                    let Ok(event) = msg else { break };
                    if matches!(service.ingest(&event, &config.hmac_key, 20), Ok(IngestOutcome::Recorded { .. }))
                        && scheduler.record_write(Instant::now())
                    {
                        flush(&mut service, &mut scheduler);
                    }
                }
                recv(after(remaining)) -> _ => {
                    flush(&mut service, &mut scheduler);
                }
            }
        } else {
            select! {
                recv(stop_rx) -> _ => break,
                recv(clip_rx) -> msg => {
                    let Ok(event) = msg else { break };
                    if matches!(service.ingest(&event, &config.hmac_key, 20), Ok(IngestOutcome::Recorded { .. }))
                        && scheduler.record_write(Instant::now())
                    {
                        flush(&mut service, &mut scheduler);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
        thread,
        time::Duration,
    };

    use crossbeam_channel::bounded;
    use raymob_core::{
        domain::{
            BlobId, ClipId, ClipItem, ClipboardSnapshot, ContentHash, ExeName, RgbaImage,
            SourceAppInfo,
        },
        ports::{
            BlobStore, BlobWrite, ClipboardEvent, DeletedClip, HistoryRepository, InsertError,
            NewClip, PasteOutcome, RetentionEntry,
        },
        services::{ClipboardService, RetentionPolicy},
    };
    use std::fmt;

    use super::{
        ADMIN_PASTE_NOTICE, NotificationKind, RetentionWorkerConfig,
        notification_for_paste_outcome, run_coalesced_retention_worker,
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
    fn test_coordinator_trailing_retention_flush_runs_after_burst() {
        let repo = SharedMemoryRepo::default();
        let repo_probe = repo.clone();
        let service = ClipboardService::new(repo, NoopBlobs);
        let policy = RetentionPolicy {
            retention_days: 30,
            max_items: 3,
        };
        let (clip_tx, clip_rx) = bounded(16);
        let (stop_tx, stop_rx) = bounded(1);
        let (flushed_tx, flushed_rx) = bounded(4);

        let handle = thread::spawn(move || {
            run_coalesced_retention_worker(
                service,
                RetentionWorkerConfig {
                    policy,
                    hmac_key: [7u8; 32],
                    delay: Duration::from_millis(80),
                    burst_cap: 32,
                },
                &clip_rx,
                &stop_rx,
                &flushed_tx,
            );
        });

        let base_ms = chrono::Utc::now().timestamp_millis();
        for idx in 0..5i64 {
            let event = ClipboardEvent {
                snapshot: ClipboardSnapshot {
                    has_unicode_text: true,
                    unicode_text: Some(format!("burst-item-{idx}")),
                    ..ClipboardSnapshot::default()
                },
                source_app: SourceAppInfo {
                    exe_name: ExeName::parse("notepad.exe").expect("exe"),
                    display_name: "Notepad".to_owned(),
                    exe_path: None,
                    icon_key: None,
                },
                copied_at_ms: base_ms + idx * 10,
            };
            clip_tx.send(event).expect("send clip");
        }

        // No further clipboard event is sent; the trailing timer must flush automatically.
        let deleted = flushed_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("trailing retention flush must fire without another clipboard event");
        assert_eq!(deleted.len(), 2);
        assert_eq!(repo_probe.len(), 3);

        let _ = stop_tx.send(());
        handle.join().expect("worker exit");
    }
}
