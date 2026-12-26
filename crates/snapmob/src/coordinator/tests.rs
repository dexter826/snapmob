use std::{
    collections::{HashMap, VecDeque},
    fmt, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, Sender, bounded, never, unbounded};
use snapmob_core::{
    config::{BackdropMode, Config, ConfigStore, ThemeMode},
    domain::{
        BlobId, ClipId, ClipItem, ClipPayload, ClipboardSnapshot, ContentHash, ExeName,
        HotkeyChord, HotkeyKey, HotkeyModifier, HttpUrl, RgbaImage, SourceAppInfo, TypeFilter,
    },
    ports::{
        AppInfoProvider, BlobStore, BlobWrite, ClipboardEvent, DeleteAllScope, DeletedClip,
        HistoryRepository, HotkeyBackendKind, HotkeyEvent, HotkeyManager, IconCache, InsertError,
        LinkPreviewCache as _, NewClip, PasteContent, PasteEngine, PasteOutcome, RetentionEntry,
        ShellLauncher, StartupManager, StoredImage, UpdateFetchError, UpdateReleaseFetcher,
        Zeroizing,
    },
    services::{ClipboardService, IngestOutcome, RetentionPolicy, UpdateCheckOutcome},
};
use snapmob_platform::WindowTarget;
use snapmob_storage::{
    CryptoBox, DiskLinkPreviewCache, StorageError, StorageRecovery, open_or_recover_storage,
};
use tempfile::TempDir;

use super::{
    ADMIN_PASTE_NOTICE, ConfigPatch, ListRow, NotificationKind, PasteMode, UiCommand, UiEvent,
    UiNotification,
    catalog::{DEFAULT_RETENTION_BURST_CAP, IndexedCatalog, RetentionScheduler},
    config_sync::format_save_failure_message,
    media::MAX_THUMBNAIL_BATCH,
    notification_for_paste_outcome, now_unix_ms,
    protocol::emit_event,
    should_surface_paste_notice,
    worker::{
        ProdWorkerPorts, ReopenedStorage, RetentionMode, StorageHandle, StorageOpener,
        WorkerBackend, WorkerBlobStore, WorkerHotkeyManager, WorkerPorts, WorkerState,
        WorkerWatcherControl, drain_and_coalesce_commands, run_worker_loop,
    },
};

#[derive(Debug)]
struct MockError(&'static str);

impl fmt::Display for MockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for MockError {}

type StorageErrorSlot = Arc<Mutex<Option<fn() -> StorageError>>>;

#[derive(Clone, Default)]
struct SharedMemoryRepo {
    items: Arc<Mutex<HashMap<ClipId, ClipItem>>>,
    next_id: Arc<Mutex<i64>>,
    fail_visit: StorageErrorSlot,
    fail_retention: StorageErrorSlot,
    fail_get: StorageErrorSlot,
}

impl SharedMemoryRepo {
    fn len(&self) -> usize {
        self.items.lock().expect("lock").len()
    }

    fn seed_item(&self, item: ClipItem) {
        let mut next = self.next_id.lock().expect("lock");
        if item.id.value() > *next {
            *next = item.id.value();
        }
        self.items.lock().expect("lock").insert(item.id, item);
    }

    fn set_visit_error(&self, err_fn: Option<fn() -> StorageError>) {
        *self.fail_visit.lock().expect("lock") = err_fn;
    }

    fn set_retention_error(&self, err_fn: Option<fn() -> StorageError>) {
        *self.fail_retention.lock().expect("lock") = err_fn;
    }

    fn set_get_error(&self, err_fn: Option<fn() -> StorageError>) {
        *self.fail_get.lock().expect("lock") = err_fn;
    }
}

impl HistoryRepository for SharedMemoryRepo {
    type Error = StorageError;

    fn get(&self, id: ClipId) -> Result<Option<ClipItem>, Self::Error> {
        if let Some(err_fn) = self.fail_get.lock().expect("lock").take() {
            return Err(err_fn());
        }
        Ok(self.items.lock().expect("lock").get(&id).cloned())
    }

    fn visit(&self, visit: &mut dyn FnMut(&ClipItem)) -> Result<(), Self::Error> {
        if let Some(err_fn) = self.fail_visit.lock().expect("lock").take() {
            return Err(err_fn());
        }
        for item in self.items.lock().expect("lock").values() {
            visit(item);
        }
        Ok(())
    }

    fn retention_entries(&self) -> Result<Vec<RetentionEntry>, Self::Error> {
        if let Some(err_fn) = self.fail_retention.lock().expect("lock").take() {
            return Err(err_fn());
        }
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

#[derive(Clone, Default)]
struct MockBlobStore {
    blobs: Arc<Mutex<HashMap<BlobId, RgbaImage>>>,
    next_id: Arc<AtomicUsize>,
}

impl BlobStore for MockBlobStore {
    type Error = StorageError;

    fn write(&mut self, image: &RgbaImage, _max_image_mb: u32) -> Result<BlobWrite, StorageError> {
        let seq = self.next_id.fetch_add(1, Ordering::AcqRel) + 1;
        let id = BlobId::new(&format!("mock-blob-{seq:08}")).expect("blob id");
        let byte_size = u64::try_from(image.rgba().len()).expect("len");
        self.blobs
            .lock()
            .expect("lock")
            .insert(id.clone(), image.clone());
        Ok(BlobWrite::Stored(StoredImage { id, byte_size }))
    }

    fn read(&self, id: &BlobId) -> Result<RgbaImage, StorageError> {
        self.blobs
            .lock()
            .expect("lock")
            .get(id)
            .cloned()
            .ok_or_else(|| StorageError::Io(io::Error::new(io::ErrorKind::NotFound, "missing")))
    }

    fn delete(&mut self, id: &BlobId) -> Result<(), StorageError> {
        self.blobs.lock().expect("lock").remove(id);
        Ok(())
    }
}

impl WorkerBlobStore for MockBlobStore {
    fn decode_preview_cached(&self, id: &BlobId) -> Result<Arc<RgbaImage>, StorageError> {
        self.read(id).map(Arc::new)
    }

    fn decode_thumbnail_cached(&self, id: &BlobId) -> Result<Arc<RgbaImage>, StorageError> {
        self.read(id).map(Arc::new)
    }

    fn shrink_cache_on_hide(&self) {}
}

#[derive(Clone, Default)]
struct MockIconCache {
    entries: Arc<Mutex<HashMap<String, RgbaImage>>>,
}

impl IconCache for MockIconCache {
    type Error = StorageError;

    fn read(&self, key: &str) -> Result<Option<RgbaImage>, Self::Error> {
        Ok(self.entries.lock().expect("lock").get(key).cloned())
    }

    fn write(&mut self, key: &str, icon: &RgbaImage) -> Result<(), Self::Error> {
        self.entries
            .lock()
            .expect("lock")
            .insert(key.to_owned(), icon.clone());
        Ok(())
    }

    fn clear(&mut self) -> Result<(), Self::Error> {
        self.entries.lock().expect("lock").clear();
        Ok(())
    }
}

#[derive(Clone, Default)]
struct MockPasteEngine {
    written_texts: Arc<Mutex<Vec<String>>>,
    fail_write: Arc<AtomicBool>,
}

impl PasteEngine for MockPasteEngine {
    type Error = MockError;
    type Target = WindowTarget;

    fn write_clipboard(&self, content: PasteContent<'_>) -> Result<(), Self::Error> {
        if self.fail_write.load(Ordering::Acquire) {
            return Err(MockError("clipboard busy"));
        }
        if let PasteContent::Text(text) = content {
            self.written_texts
                .lock()
                .expect("lock")
                .push(text.to_owned());
        }
        Ok(())
    }

    fn paste_to(&self, _target: Option<&Self::Target>) -> Result<PasteOutcome, Self::Error> {
        Ok(PasteOutcome::Pasted)
    }
}

#[derive(Default)]
struct MockAppInfoProvider;

impl AppInfoProvider for MockAppInfoProvider {
    type Error = MockError;
    type Target = WindowTarget;

    fn source_app(
        &self,
        _window: Option<&Self::Target>,
    ) -> Result<Option<SourceAppInfo>, Self::Error> {
        Ok(None)
    }

    fn extract_icon_rgba_32(&self, _exe_path: &Path) -> Result<Option<RgbaImage>, Self::Error> {
        Ok(None)
    }
}

#[derive(Clone, Default)]
struct MockShellLauncher {
    opened_urls: Arc<Mutex<Vec<String>>>,
    revealed_paths: Arc<Mutex<Vec<PathBuf>>>,
    fail_open_url: Arc<AtomicBool>,
    fail_reveal: Arc<AtomicBool>,
}

impl ShellLauncher for MockShellLauncher {
    type Error = MockError;

    fn open_url(&self, url: &HttpUrl) -> Result<(), Self::Error> {
        if self.fail_open_url.load(Ordering::Acquire) {
            return Err(MockError("shell open failed"));
        }
        self.opened_urls
            .lock()
            .expect("lock")
            .push(url.as_str().to_owned());
        Ok(())
    }

    fn reveal_in_explorer(&self, path: &Path) -> Result<(), Self::Error> {
        if self.fail_reveal.load(Ordering::Acquire) {
            return Err(MockError("explorer failed"));
        }
        self.revealed_paths
            .lock()
            .expect("lock")
            .push(path.to_path_buf());
        Ok(())
    }
}

#[derive(Clone)]
struct MockStartupManager {
    live_enabled: Arc<AtomicBool>,
    calls: Arc<Mutex<Vec<bool>>>,
    outcomes: Arc<Mutex<VecDeque<Result<(), MockError>>>>,
}

impl Default for MockStartupManager {
    fn default() -> Self {
        Self {
            live_enabled: Arc::new(AtomicBool::new(false)),
            calls: Arc::new(Mutex::new(Vec::new())),
            outcomes: Arc::new(Mutex::new(VecDeque::new())),
        }
    }
}

impl StartupManager for MockStartupManager {
    type Error = MockError;

    fn is_enabled(&self) -> Result<bool, Self::Error> {
        Ok(self.live_enabled.load(Ordering::Acquire))
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), Self::Error> {
        self.calls.lock().expect("lock").push(enabled);
        if let Some(outcome) = self.outcomes.lock().expect("lock").pop_front() {
            if outcome.is_ok() {
                self.live_enabled.store(enabled, Ordering::Release);
            }
            return outcome;
        }
        self.live_enabled.store(enabled, Ordering::Release);
        Ok(())
    }
}

struct MockHotkeyManager {
    events_rx: Receiver<HotkeyEvent<WindowTarget>>,
    calls: Arc<Mutex<Vec<HotkeyChord>>>,
    outcomes: Arc<Mutex<VecDeque<Result<HotkeyBackendKind, MockError>>>>,
    dropped: Arc<AtomicBool>,
}

impl MockHotkeyManager {
    fn new(
        calls: Arc<Mutex<Vec<HotkeyChord>>>,
        outcomes: Arc<Mutex<VecDeque<Result<HotkeyBackendKind, MockError>>>>,
        dropped: Arc<AtomicBool>,
    ) -> Self {
        Self {
            events_rx: never(),
            calls,
            outcomes,
            dropped,
        }
    }
}

impl Drop for MockHotkeyManager {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Release);
    }
}

impl HotkeyManager for MockHotkeyManager {
    type Error = MockError;
    type Target = WindowTarget;

    fn events(&self) -> &Receiver<HotkeyEvent<Self::Target>> {
        &self.events_rx
    }

    fn rebind(&self, chord: &HotkeyChord) -> Result<HotkeyBackendKind, Self::Error> {
        self.calls.lock().expect("lock").push(chord.clone());
        if let Some(outcome) = self.outcomes.lock().expect("lock").pop_front() {
            return outcome;
        }
        Ok(HotkeyBackendKind::RegisterHotKey)
    }
}

impl WorkerHotkeyManager for MockHotkeyManager {
    fn active_backend(&self) -> HotkeyBackendKind {
        HotkeyBackendKind::RegisterHotKey
    }
}

struct MockWatcherControl {
    excluded_updates: Arc<Mutex<Vec<Vec<ExeName>>>>,
    dropped: Arc<AtomicBool>,
}

impl WorkerWatcherControl for MockWatcherControl {
    fn set_excluded_apps(&self, apps: Vec<ExeName>) {
        self.excluded_updates.lock().expect("lock").push(apps);
    }
}

impl Drop for MockWatcherControl {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Release);
    }
}

struct MockWorkerPorts;

impl WorkerPorts for MockWorkerPorts {
    type Repo = SharedMemoryRepo;
    type Blobs = MockBlobStore;
    type Icons = MockIconCache;
    type Paste = MockPasteEngine;
    type AppInfo = MockAppInfoProvider;
    type Shell = MockShellLauncher;
    type Startup = MockStartupManager;
    type Hotkey = MockHotkeyManager;
    type Watcher = MockWatcherControl;
}

struct MockWorkerHarness {
    repo: SharedMemoryRepo,
    paste: MockPasteEngine,
    shell: MockShellLauncher,
    startup: MockStartupManager,
    hotkey_calls: Arc<Mutex<Vec<HotkeyChord>>>,
    hotkey_outcomes: Arc<Mutex<VecDeque<Result<HotkeyBackendKind, MockError>>>>,
    hotkey_dropped: Arc<AtomicBool>,
    watcher_updates: Arc<Mutex<Vec<Vec<ExeName>>>>,
    watcher_dropped: Arc<AtomicBool>,
    update_done_rx: Receiver<UpdateCheckOutcome>,
}

fn make_disk_link_cache(root: &Path) -> Arc<DiskLinkPreviewCache> {
    let crypto = Arc::new(
        CryptoBox::open_or_init(&root.join("master.key"), &TestSecretStore)
            .expect("init test crypto"),
    );
    Arc::new(DiskLinkPreviewCache::new(
        root.join("link_previews"),
        crypto,
    ))
}

#[derive(Clone, Copy)]
struct TestChannels<'a> {
    events_tx: &'a Sender<UiEvent>,
    shutdown_rx: &'a Receiver<()>,
    shutdown_flag: &'a AtomicBool,
}

fn build_mock_worker_state(
    data_dir: PathBuf,
    config_path: PathBuf,
    config: Config,
    channels: TestChannels<'_>,
    update_fetcher: Arc<dyn UpdateReleaseFetcher>,
    storage_opener: StorageOpener<MockWorkerPorts>,
) -> (WorkerState<'_, MockWorkerPorts>, MockWorkerHarness) {
    let repo = SharedMemoryRepo::default();
    let blobs = MockBlobStore::default();
    let icons = MockIconCache::default();
    let paste = MockPasteEngine::default();
    let shell = MockShellLauncher::default();
    let startup = MockStartupManager::default();
    let hotkey_calls = Arc::new(Mutex::new(Vec::new()));
    let hotkey_outcomes = Arc::new(Mutex::new(VecDeque::new()));
    let hotkey_dropped = Arc::new(AtomicBool::new(false));
    let watcher_updates = Arc::new(Mutex::new(Vec::new()));
    let watcher_dropped = Arc::new(AtomicBool::new(false));
    let (update_done_tx, update_done_rx) = unbounded();

    let state = WorkerState {
        data_dir,
        config_path,
        config,
        storage: StorageHandle::Open(ClipboardService::new(repo.clone(), blobs)),
        icons,
        hmac_key: Zeroizing::new([42u8; 32]),
        storage_opener,
        reopen_retry_backoff: Duration::ZERO,
        catalog: IndexedCatalog::default(),
        paste_engine: paste.clone(),
        app_info: Arc::new(MockAppInfoProvider),
        shell_launcher: shell.clone(),
        startup_manager: Some(startup.clone()),
        hotkey: Some(MockHotkeyManager::new(
            Arc::clone(&hotkey_calls),
            Arc::clone(&hotkey_outcomes),
            Arc::clone(&hotkey_dropped),
        )),
        watcher: Some(MockWatcherControl {
            excluded_updates: Arc::clone(&watcher_updates),
            dropped: Arc::clone(&watcher_dropped),
        }),
        link_worker: None,
        update_fetcher,
        update_check: None,
        update_done_tx,
        paused: Arc::new(AtomicBool::new(false)),
        query: String::new(),
        filter: TypeFilter::All,
        retention: RetentionScheduler::new(Duration::from_secs(3600), DEFAULT_RETENTION_BURST_CAP),
        events_tx: channels.events_tx,
        shutdown_rx: channels.shutdown_rx,
        shutdown_flag: channels.shutdown_flag,
    };

    let harness = MockWorkerHarness {
        repo,
        paste,
        shell,
        startup,
        hotkey_calls,
        hotkey_outcomes,
        hotkey_dropped,
        watcher_updates,
        watcher_dropped,
        update_done_rx,
    };
    (state, harness)
}

fn failing_mock_opener() -> StorageOpener<MockWorkerPorts> {
    Box::new(|_| Err(StorageError::Io(io::Error::other("opener unused"))))
}

struct TestWorkerBackend<'a> {
    service: ClipboardService<SharedMemoryRepo, MockBlobStore>,
    policy: RetentionPolicy,
    hmac_key: [u8; 32],
    retention: RetentionScheduler,
    paused: Arc<AtomicBool>,
    events_tx: &'a Sender<UiEvent>,
    shutdown_rx: &'a Receiver<()>,
    shutdown_flag: &'a AtomicBool,
    flushed_tx: &'a Sender<Vec<ClipId>>,
    recorded_tx: Option<Sender<()>>,
    cmd_ack_tx: Option<Sender<()>>,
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

    fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    fn on_command(&mut self, command: UiCommand) -> bool {
        self.commands_handled.fetch_add(1, Ordering::AcqRel);
        if matches!(command, UiCommand::TogglePause) {
            let next = !self.paused.load(Ordering::Acquire);
            self.paused.store(next, Ordering::Release);
        }
        if let Some(ack) = self.cmd_ack_tx.as_ref() {
            let _ = ack.try_send(());
        }
        if matches!(command, UiCommand::Shutdown) {
            self.on_shutdown();
            return false;
        }
        true
    }

    fn on_clipboard_event(&mut self, event: ClipboardEvent) {
        if self.paused.load(Ordering::Acquire) {
            return;
        }
        if matches!(
            self.service.ingest(event, &self.hmac_key, 20),
            Ok(IngestOutcome::Recorded { .. })
        ) {
            if let Some(tx) = self.recorded_tx.as_ref() {
                let _ = tx.try_send(());
            }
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
    make_text_event_from_app(label, "notepad.exe", copied_at_ms)
}

fn make_text_event_from_app(label: &str, exe: &str, copied_at_ms: i64) -> ClipboardEvent {
    ClipboardEvent {
        snapshot: ClipboardSnapshot {
            has_unicode_text: true,
            unicode_text: Some(label.to_owned()),
            ..ClipboardSnapshot::default()
        },
        source_app: SourceAppInfo {
            exe_name: ExeName::parse(exe).expect("exe"),
            display_name: exe.to_owned(),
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

fn make_link_clip(id: i64, url: &str) -> ClipItem {
    ClipItem {
        id: ClipId::new(id).expect("positive id"),
        content_hash: ContentHash::new([u8::try_from(id).expect("small id"); 32]),
        payload: ClipPayload::Link {
            url: HttpUrl::parse(url).expect("url"),
        },
        source_app: SourceAppInfo {
            exe_name: ExeName::parse("msedge.exe").expect("exe"),
            display_name: "Edge".to_owned(),
            exe_path: None,
            icon_key: None,
        },
        is_pinned: false,
        times_copied: 1,
        first_copied_at: 1_700_000_000_000 + id,
        last_copied_at: 1_700_000_000_000 + id,
    }
}

fn make_file_clip(id: i64, paths: Vec<PathBuf>) -> ClipItem {
    ClipItem {
        id: ClipId::new(id).expect("positive id"),
        content_hash: ContentHash::new([u8::try_from(id).expect("small id"); 32]),
        payload: ClipPayload::File {
            paths,
            total_size: None,
        },
        source_app: SourceAppInfo {
            exe_name: ExeName::parse("explorer.exe").expect("exe"),
            display_name: "Explorer".to_owned(),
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

    let paste_err = UiNotification::warning("Could not paste automatically — copied to clipboard");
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
            service: ClipboardService::new(repo, MockBlobStore::default()),
            policy: RetentionPolicy {
                retention_days: 30,
                max_items: 3,
            },
            hmac_key: [7u8; 32],
            retention: RetentionScheduler::new(Duration::from_millis(80), 32),
            paused: Arc::new(AtomicBool::new(false)),
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &worker_flag,
            flushed_tx: &flushed_tx,
            recorded_tx: None,
            cmd_ack_tx: None,
            commands_handled: Arc::new(AtomicUsize::new(0)),
            disconnects_seen: Arc::new(AtomicUsize::new(0)),
        };
        let update_rx = never();
        run_worker_loop(&mut backend, &cmd_rx, &update_rx, &clip_rx, &shutdown_rx);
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
            service: ClipboardService::new(repo, MockBlobStore::default()),
            policy: RetentionPolicy {
                retention_days: 30,
                max_items: 2,
            },
            hmac_key: [9u8; 32],
            retention: RetentionScheduler::new(Duration::from_secs(60), 4),
            paused: Arc::new(AtomicBool::new(false)),
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &worker_flag,
            flushed_tx: &flushed_tx,
            recorded_tx: None,
            cmd_ack_tx: None,
            commands_handled: Arc::new(AtomicUsize::new(0)),
            disconnects_seen: Arc::new(AtomicUsize::new(0)),
        };
        let update_rx = never();
        run_worker_loop(&mut backend, &cmd_rx, &update_rx, &clip_rx, &shutdown_rx);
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
    let (recorded_tx, recorded_rx) = bounded(8);
    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let worker_flag = Arc::clone(&shutdown_flag);

    let handle = thread::spawn(move || {
        let mut backend = TestWorkerBackend {
            service: ClipboardService::new(repo, MockBlobStore::default()),
            policy: RetentionPolicy {
                retention_days: 30,
                max_items: 2,
            },
            hmac_key: [11u8; 32],
            retention: RetentionScheduler::new(Duration::from_secs(60), 32),
            paused: Arc::new(AtomicBool::new(false)),
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &worker_flag,
            flushed_tx: &flushed_tx,
            recorded_tx: Some(recorded_tx),
            cmd_ack_tx: None,
            commands_handled: Arc::new(AtomicUsize::new(0)),
            disconnects_seen: Arc::new(AtomicUsize::new(0)),
        };
        let update_rx = never();
        run_worker_loop(&mut backend, &cmd_rx, &update_rx, &clip_rx, &shutdown_rx);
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
    // Wait deterministically until item #1 fills events_tx and item #2 enters emit_event.
    recorded_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("first item recorded");
    recorded_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("second item recorded and blocking on full events_tx");

    // Signal shutdown while events_rx is completely full and unconsumed.
    shutdown_flag.store(true, Ordering::Release);
    drop(shutdown_tx);

    let (done_tx, done_rx) = bounded(1);
    thread::spawn(move || {
        handle.join().expect("worker join");
        let _ = done_tx.send(());
    });
    done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("shutdown must not deadlock when events_rx is full");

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
    let (cmd_ack_tx, cmd_ack_rx) = bounded(8);
    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let worker_flag = Arc::clone(&shutdown_flag);
    let commands_handled = Arc::new(AtomicUsize::new(0));
    let disconnects_seen = Arc::new(AtomicUsize::new(0));
    let worker_cmds = Arc::clone(&commands_handled);
    let worker_disc = Arc::clone(&disconnects_seen);

    let handle = thread::spawn(move || {
        let mut backend = TestWorkerBackend {
            service: ClipboardService::new(repo, MockBlobStore::default()),
            policy: RetentionPolicy {
                retention_days: 30,
                max_items: 10,
            },
            hmac_key: [13u8; 32],
            retention: RetentionScheduler::new(Duration::from_secs(60), 32),
            paused: Arc::new(AtomicBool::new(false)),
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &worker_flag,
            flushed_tx: &flushed_tx,
            recorded_tx: None,
            cmd_ack_tx: Some(cmd_ack_tx),
            commands_handled: worker_cmds,
            disconnects_seen: worker_disc,
        };
        let update_rx = never();
        run_worker_loop(&mut backend, &cmd_rx, &update_rx, &clip_rx, &shutdown_rx);
    });

    drop(clip_tx);

    let first = events_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("disconnect notice");
    assert!(matches!(first, UiEvent::Notification(_)));

    // Deterministically prove subsequent loop turns run cleanly without re-firing disconnect.
    cmd_tx.send(UiCommand::PopupHidden).expect("send cmd");
    cmd_ack_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("popup hidden handled");
    assert_eq!(disconnects_seen.load(Ordering::Acquire), 1);

    cmd_tx.send(UiCommand::Shutdown).expect("send shutdown");
    cmd_ack_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("shutdown handled");

    let (done_tx, done_rx) = bounded(1);
    thread::spawn(move || {
        handle.join().expect("worker exit");
        let _ = done_tx.send(());
    });
    done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("worker must exit cleanly after clip_rx disconnect");
    assert_eq!(commands_handled.load(Ordering::Acquire), 2);
    assert_eq!(disconnects_seen.load(Ordering::Acquire), 1);
    drop(shutdown_tx);
}

struct TestSecretStore;

impl snapmob_core::ports::SecretStore for TestSecretStore {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, snapmob_core::ports::SecretStoreError> {
        Ok(plaintext.to_vec())
    }

    fn unprotect(
        &self,
        protected: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, snapmob_core::ports::SecretStoreError> {
        Ok(Zeroizing::new(protected.to_vec()))
    }
}

struct FakeUpdateFetcher {
    calls: Arc<AtomicUsize>,
    response: Mutex<Option<String>>,
}

impl FakeUpdateFetcher {
    fn none() -> Self {
        Self {
            calls: Arc::new(AtomicUsize::new(0)),
            response: Mutex::new(None),
        }
    }

    fn with_response(body: &str) -> Self {
        Self {
            calls: Arc::new(AtomicUsize::new(0)),
            response: Mutex::new(Some(body.to_owned())),
        }
    }
}

impl UpdateReleaseFetcher for FakeUpdateFetcher {
    fn fetch_latest_release_json(
        &self,
        _cancel: &smol::channel::Receiver<()>,
    ) -> Result<String, UpdateFetchError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.response
            .lock()
            .expect("lock")
            .clone()
            .ok_or(UpdateFetchError::Transport)
    }
}

fn build_sqlite_worker_state(
    data_dir: PathBuf,
    config_path: PathBuf,
    config: Config,
    channels: TestChannels<'_>,
    update_fetcher: Arc<dyn UpdateReleaseFetcher>,
) -> (
    WorkerState<'_, ProdWorkerPorts>,
    Receiver<UpdateCheckOutcome>,
) {
    use snapmob_platform::{
        SelfWriteSuppressor, WinAppInfoProvider, WinPasteEngine, WinShellLauncher,
    };

    let (update_done_tx, update_done_rx) = unbounded();
    let storage = open_or_recover_storage(&data_dir, &TestSecretStore).expect("open storage");
    let hmac_key = Zeroizing::new(*storage.crypto.hmac_key());
    let suppressor = Arc::new(SelfWriteSuppressor::new());
    let storage_opener: StorageOpener<ProdWorkerPorts> =
        Box::new(|dir| open_or_recover_storage(dir, &TestSecretStore).map(ReopenedStorage::from));
    let state = WorkerState {
        data_dir,
        config_path,
        config,
        storage: StorageHandle::Open(ClipboardService::new(storage.repo, storage.blobs)),
        icons: storage.icons,
        hmac_key,
        storage_opener,
        reopen_retry_backoff: Duration::ZERO,
        catalog: IndexedCatalog::default(),
        paste_engine: WinPasteEngine::new(suppressor),
        app_info: Arc::new(WinAppInfoProvider::new()),
        shell_launcher: WinShellLauncher::new(),
        startup_manager: None,
        hotkey: None,
        watcher: None,
        link_worker: None,
        paused: Arc::new(AtomicBool::new(false)),
        query: String::new(),
        filter: TypeFilter::All,
        retention: RetentionScheduler::new(Duration::from_secs(3600), DEFAULT_RETENTION_BURST_CAP),
        update_fetcher,
        update_check: None,
        update_done_tx,
        events_tx: channels.events_tx,
        shutdown_rx: channels.shutdown_rx,
        shutdown_flag: channels.shutdown_flag,
    };
    (state, update_done_rx)
}

#[test]
fn test_settings_retention_change_triggers_immediate_retention_flush() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    let config_path = root.path().join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");

    let mut config = Config::default();
    config.history.retention_days = 90;
    config.history.max_items = 100;
    ConfigStore::save_atomic(&config_path, &config).expect("save initial config");

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let (mut worker, _update_rx) = build_sqlite_worker_state(
        data_dir,
        config_path.clone(),
        config,
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        Arc::new(FakeUpdateFetcher::none()),
    );

    let base_ms = now_unix_ms();
    let forty_days_ms = 40 * 24 * 60 * 60 * 1_000i64;
    worker.on_clipboard_event(make_text_event("old-unpinned", base_ms - forty_days_ms));
    worker.on_clipboard_event(make_text_event("old-pinned", base_ms - forty_days_ms + 10));
    let pinned_id = worker
        .catalog
        .query_rows("old-pinned", TypeFilter::All)
        .into_iter()
        .find_map(|row| row.entry_id())
        .expect("pinned item id");
    worker.on_command(UiCommand::TogglePin { id: pinned_id });

    for idx in 0..3i64 {
        worker.on_clipboard_event(make_text_event(
            &format!("retention-item-{idx}"),
            base_ms + idx * 100,
        ));
    }
    assert_eq!(worker.catalog.total_items(), 5);
    while events_rx.try_recv().is_ok() {}

    worker.on_command(UiCommand::PatchConfig(ConfigPatch::SetRetentionDays(Some(
        7,
    ))));
    assert_eq!(
        worker.catalog.total_items(),
        4,
        "lowering retention_days in Settings must purge expired unpinned items immediately"
    );

    worker.on_command(UiCommand::PatchConfig(ConfigPatch::SetMaxItems(2)));
    assert_eq!(
        worker.catalog.total_items(),
        2,
        "lowering max_items to 2 must immediately retain 1 pinned + 1 newest unpinned entry"
    );
    let pinned_still_present = worker
        .catalog
        .query_rows("old-pinned", TypeFilter::All)
        .into_iter()
        .any(|row| row.entry_id() == Some(pinned_id));
    assert!(
        pinned_still_present,
        "pinned entry must survive immediate retention flush"
    );
    let persisted = ConfigStore::load_or_recover(&config_path).expect("reload config");
    assert_eq!(persisted.config.history.retention_days, 7);
    assert_eq!(persisted.config.history.max_items, 2);
}

#[test]
fn test_settings_save_failure_rolls_back_config_and_emits_error() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    let unwritable_config_path = root.path().join("config_is_a_directory");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");
    std::fs::create_dir_all(&unwritable_config_path).expect("create blocking config dir");

    let initial_config = Config::default();
    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let (mut worker, _harness) = build_mock_worker_state(
        data_dir,
        unwritable_config_path,
        initial_config.clone(),
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        Arc::new(FakeUpdateFetcher::none()),
        failing_mock_opener(),
    );

    let base_ms = now_unix_ms();
    for idx in 0..3i64 {
        worker.on_clipboard_event(make_text_event(
            &format!("keep-item-{idx}"),
            base_ms + idx * 100,
        ));
    }
    while events_rx.try_recv().is_ok() {}

    worker.on_command(UiCommand::PatchConfig(ConfigPatch::SetMaxItems(1)));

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
    assert!(saw_rolled_back_config);
    assert!(saw_error_notice);

    let msg = format_save_failure_message(
        &"disk full",
        &["could not restore previous global hotkey: access denied".to_owned()],
    );
    assert!(
        msg.contains("rollback warning")
            && msg.contains("could not restore previous global hotkey")
    );
}

#[test]
fn test_noop_patch_config_emits_no_saved_notification_or_state_refresh() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    let config_path = root.path().join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");

    let config = Config::default();
    ConfigStore::save_atomic(&config_path, &config).expect("save initial config");

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let (mut worker, _harness) = build_mock_worker_state(
        data_dir,
        config_path,
        config.clone(),
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        Arc::new(FakeUpdateFetcher::none()),
        failing_mock_opener(),
    );
    while events_rx.try_recv().is_ok() {}

    worker.on_command(UiCommand::PatchConfig(ConfigPatch::SetThemeMode(
        config.appearance.theme,
    )));

    let mut saw_config_updated = false;
    while let Ok(event) = events_rx.try_recv() {
        match event {
            UiEvent::ConfigUpdated { .. } => saw_config_updated = true,
            UiEvent::Notification(notice) => {
                panic!("no-op PatchConfig must not emit notification: {notice:?}");
            }
            UiEvent::StateUpdated(_) => {
                panic!("no-op PatchConfig must not emit redundant StateUpdated snapshot");
            }
            _ => {}
        }
    }
    assert!(saw_config_updated);
}

#[test]
fn test_catalog_populates_image_and_link_metadata_and_decodes_thumbnails() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    let config_path = root.path().join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let (mut worker, _update_rx) = build_sqlite_worker_state(
        data_dir,
        config_path,
        Config::default(),
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        Arc::new(FakeUpdateFetcher::none()),
    );

    let now = now_unix_ms();
    worker.on_clipboard_event(make_text_event("https://example.com/article", now));
    worker.on_clipboard_event(make_text_event(
        "http://insecure.example.com/page",
        now + 10,
    ));
    worker.on_clipboard_event(ClipboardEvent {
        snapshot: ClipboardSnapshot {
            has_png: true,
            png: Some(RgbaImage::new(64, 64, vec![180; 64 * 64 * 4]).expect("64x64 rgba")),
            ..ClipboardSnapshot::default()
        },
        source_app: SourceAppInfo {
            exe_name: ExeName::parse("snippingtool.exe").expect("exe"),
            display_name: "Snipping Tool".to_owned(),
            exe_path: None,
            icon_key: None,
        },
        copied_at_ms: now + 20,
    });
    while events_rx.try_recv().is_ok() {}

    let rows = worker.catalog.query_rows("", TypeFilter::All);
    let entries: Vec<_> = rows
        .into_iter()
        .filter_map(|row| match row {
            ListRow::Entry(entry) => Some(entry),
            ListRow::SectionHeader(_) => None,
        })
        .collect();
    assert_eq!(entries.len(), 3);

    let img_entry = entries
        .iter()
        .find(|e| e.image_blob_id.is_some())
        .expect("image entry with blob_id");
    let blob_id = img_entry.image_blob_id.clone().expect("blob id");

    let public_link = entries
        .iter()
        .find(|e| e.link_host.as_deref() == Some("example.com"))
        .expect("public link entry");
    assert!(public_link.can_fetch_favicon);

    let blocked_link = entries
        .iter()
        .find(|e| e.link_host.as_deref() == Some("insecure.example.com"))
        .expect("http link entry");
    assert!(!blocked_link.can_fetch_favicon);

    worker.on_command(UiCommand::RequestImageThumbnails(vec![blob_id.clone()]));
    let event = events_rx.try_recv().expect("thumbnail loaded event");
    assert!(matches!(
        event,
        UiEvent::ImageThumbnailLoaded { blob_id: loaded_id, .. } if loaded_id == blob_id
    ));
}

const NEWER_RELEASE_JSON: &str = r#"{"tag_name":"v999.0.0","html_url":"https://github.com/dexter826/snapmob/releases/tag/v999.0.0"}"#;

fn drain_update_completed(events_rx: &Receiver<UiEvent>) -> Option<(bool, UpdateCheckOutcome)> {
    let mut found = None;
    while let Ok(event) = events_rx.try_recv() {
        if let UiEvent::UpdateCheckCompleted { manual, outcome } = event {
            found = Some((manual, outcome));
        }
    }
    found
}

fn feed_next_update_finished<P: WorkerPorts>(
    worker: &mut WorkerState<'_, P>,
    update_done_rx: &Receiver<UpdateCheckOutcome>,
) {
    let outcome = update_done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("fetch thread must report its result");
    worker.on_update_check_finished(outcome);
}

#[test]
fn manual_check_fetches_and_reports_available() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    let config_path = root.path().join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");
    let config = Config::default();
    ConfigStore::save_atomic(&config_path, &config).expect("save initial config");

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let fetcher = Arc::new(FakeUpdateFetcher::with_response(NEWER_RELEASE_JSON));
    let calls = Arc::clone(&fetcher.calls);
    let (mut worker, harness) = build_mock_worker_state(
        data_dir,
        config_path.clone(),
        config,
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        fetcher,
        failing_mock_opener(),
    );

    worker.on_command(UiCommand::CheckForUpdates { manual: true });
    feed_next_update_finished(&mut worker, &harness.update_done_rx);

    let (manual, outcome) = drain_update_completed(&events_rx).expect("update completion event");
    assert!(manual);
    assert!(matches!(outcome, UpdateCheckOutcome::Available(_)));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let reloaded = ConfigStore::load_or_recover(&config_path)
        .expect("reload")
        .config;
    assert!(reloaded.system.last_update_check_unix_ms > 0);
    assert_eq!(
        reloaded.system.available_update_version.as_deref(),
        Some("999.0.0")
    );
}

#[test]
fn automatic_check_skipped_within_interval() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    let config_path = root.path().join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");
    let mut config = Config::default();
    config.system.last_update_check_unix_ms = now_unix_ms();
    ConfigStore::save_atomic(&config_path, &config).expect("save initial config");

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let fetcher = Arc::new(FakeUpdateFetcher::with_response(NEWER_RELEASE_JSON));
    let calls = Arc::clone(&fetcher.calls);
    let (mut worker, harness) = build_mock_worker_state(
        data_dir,
        config_path,
        config,
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        fetcher,
        failing_mock_opener(),
    );

    worker.on_command(UiCommand::CheckForUpdates { manual: false });

    assert!(worker.update_check.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(harness.update_done_rx.try_recv().is_err());
    assert!(drain_update_completed(&events_rx).is_none());
}

#[test]
fn automatic_check_skipped_when_toggle_off() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    let config_path = root.path().join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");
    let mut config = Config::default();
    config.system.check_for_updates = false;
    ConfigStore::save_atomic(&config_path, &config).expect("save initial config");

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let fetcher = Arc::new(FakeUpdateFetcher::with_response(NEWER_RELEASE_JSON));
    let calls = Arc::clone(&fetcher.calls);
    let (mut worker, harness) = build_mock_worker_state(
        data_dir,
        config_path,
        config,
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        fetcher,
        failing_mock_opener(),
    );

    worker.on_command(UiCommand::CheckForUpdates { manual: false });

    assert!(worker.update_check.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(harness.update_done_rx.try_recv().is_err());
    assert!(drain_update_completed(&events_rx).is_none());

    worker.on_command(UiCommand::CheckForUpdates { manual: true });
    feed_next_update_finished(&mut worker, &harness.update_done_rx);
    assert!(matches!(
        drain_update_completed(&events_rx),
        Some((true, UpdateCheckOutcome::Available(_)))
    ));
}

#[test]
fn automatic_check_recovers_after_clock_moves_back() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    let config_path = root.path().join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");
    let mut config = Config::default();
    config.system.last_update_check_unix_ms = i64::MAX;
    ConfigStore::save_atomic(&config_path, &config).expect("save initial config");

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let fetcher = Arc::new(FakeUpdateFetcher::with_response(NEWER_RELEASE_JSON));
    let calls = Arc::clone(&fetcher.calls);
    let (mut worker, harness) = build_mock_worker_state(
        data_dir,
        config_path,
        config,
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        fetcher,
        failing_mock_opener(),
    );

    worker.on_command(UiCommand::CheckForUpdates { manual: false });
    feed_next_update_finished(&mut worker, &harness.update_done_rx);

    let (manual, outcome) = drain_update_completed(&events_rx).expect("update completion event");
    assert!(!manual);
    assert!(matches!(outcome, UpdateCheckOutcome::Available(_)));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn manual_check_joins_an_in_flight_automatic_check() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    let config_path = root.path().join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");
    let config = Config::default();
    ConfigStore::save_atomic(&config_path, &config).expect("save initial config");

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let fetcher = Arc::new(FakeUpdateFetcher::with_response(NEWER_RELEASE_JSON));
    let calls = Arc::clone(&fetcher.calls);
    let (mut worker, harness) = build_mock_worker_state(
        data_dir,
        config_path,
        config,
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        fetcher,
        failing_mock_opener(),
    );

    worker.on_command(UiCommand::CheckForUpdates { manual: false });
    worker.on_command(UiCommand::CheckForUpdates { manual: true });
    worker.on_command(UiCommand::CheckForUpdates { manual: true });
    feed_next_update_finished(&mut worker, &harness.update_done_rx);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        drain_update_completed(&events_rx),
        Some((true, UpdateCheckOutcome::Available(_)))
    ));

    worker.on_command(UiCommand::CheckForUpdates { manual: true });
    feed_next_update_finished(&mut worker, &harness.update_done_rx);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(drain_update_completed(&events_rx).is_some());
}

#[test]
fn failed_fetch_still_records_attempt_timestamp() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    let config_path = root.path().join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");
    let mut config = Config::default();
    config.system.available_update_version = Some("999.0.0".to_owned());
    ConfigStore::save_atomic(&config_path, &config).expect("save initial config");

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let fetcher = Arc::new(FakeUpdateFetcher::none());
    let calls = Arc::clone(&fetcher.calls);
    let (mut worker, harness) = build_mock_worker_state(
        data_dir,
        config_path.clone(),
        config,
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        fetcher,
        failing_mock_opener(),
    );

    worker.on_command(UiCommand::CheckForUpdates { manual: true });
    feed_next_update_finished(&mut worker, &harness.update_done_rx);

    let (manual, outcome) = drain_update_completed(&events_rx).expect("update completion event");
    assert!(manual);
    assert_eq!(outcome, UpdateCheckOutcome::Failed);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let reloaded = ConfigStore::load_or_recover(&config_path)
        .expect("reload")
        .config;
    assert!(reloaded.system.last_update_check_unix_ms > 0);
    assert_eq!(
        reloaded.system.available_update_version.as_deref(),
        Some("999.0.0")
    );
}

#[test]
fn settings_patch_after_update_check_preserves_last_check_timestamp() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    let config_path = root.path().join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");
    let config = Config::default();
    ConfigStore::save_atomic(&config_path, &config).expect("save initial config");

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let (mut worker, harness) = build_mock_worker_state(
        data_dir,
        config_path.clone(),
        config,
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        Arc::new(FakeUpdateFetcher::none()),
        failing_mock_opener(),
    );

    worker.on_command(UiCommand::CheckForUpdates { manual: true });
    feed_next_update_finished(&mut worker, &harness.update_done_rx);
    assert!(drain_update_completed(&events_rx).is_some());
    let checked_at = worker.config.system.last_update_check_unix_ms;
    assert!(checked_at > 0);

    worker.on_command(UiCommand::PatchConfig(ConfigPatch::SetCheckForUpdates(
        false,
    )));
    worker.on_command(UiCommand::PatchConfig(ConfigPatch::SetMaxItems(1234)));

    assert!(!worker.config.system.check_for_updates);
    assert_eq!(worker.config.system.last_update_check_unix_ms, checked_at);
    let reloaded = ConfigStore::load_or_recover(&config_path)
        .expect("reload")
        .config;
    assert!(!reloaded.system.check_for_updates);
    assert_eq!(reloaded.history.max_items, 1234);
    assert_eq!(reloaded.system.last_update_check_unix_ms, checked_at);
}

#[test]
fn opting_out_cancels_an_automatic_check_without_publishing_its_release() {
    struct CompletesAfterCancellation;
    impl UpdateReleaseFetcher for CompletesAfterCancellation {
        fn fetch_latest_release_json(
            &self,
            cancel: &smol::channel::Receiver<()>,
        ) -> Result<String, UpdateFetchError> {
            assert!(cancel.recv_blocking().is_err());
            Ok(NEWER_RELEASE_JSON.to_owned())
        }
    }

    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");
    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let (mut worker, harness) = build_mock_worker_state(
        data_dir,
        root.path().join("config.toml"),
        Config::default(),
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        Arc::new(CompletesAfterCancellation),
        failing_mock_opener(),
    );

    worker.on_command(UiCommand::CheckForUpdates { manual: false });
    worker.on_command(UiCommand::PatchConfig(ConfigPatch::SetCheckForUpdates(
        false,
    )));
    feed_next_update_finished(&mut worker, &harness.update_done_rx);
    assert!(matches!(
        drain_update_completed(&events_rx),
        Some((false, UpdateCheckOutcome::Failed))
    ));
    assert!(worker.config.system.available_update_version.is_none());
}

#[test]
fn delete_all_clears_encrypted_icon_cache() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");
    let (events_tx, _events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let (mut worker, _update_rx) = build_sqlite_worker_state(
        data_dir.clone(),
        root.path().join("config.toml"),
        Config::default(),
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        Arc::new(FakeUpdateFetcher::none()),
    );

    let icon = RgbaImage::new(32, 32, vec![180; 32 * 32 * 4]).expect("32x32");
    worker.icons.write("app.exe", &icon).expect("write icon");
    assert!(worker.icons.read("app.exe").expect("read icon").is_some());

    worker.on_command(UiCommand::DeleteAll {
        scope: DeleteAllScope::All,
    });
    assert!(
        worker
            .icons
            .read("app.exe")
            .expect("read after clear")
            .is_none()
    );
    assert!(!data_dir.join("icons").exists());
}

// =========================================================================
// Wave 4a Tests: PatchConfig, Pre-OS Validation, Rollback Reconciliation
// =========================================================================

#[test]
fn test_patch_config_sequential_edits_preserve_all_changes_and_unicode_exclusions() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    let config_path = root.path().join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("data dir");

    let (events_tx, _events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let (mut worker, harness) = build_mock_worker_state(
        data_dir,
        config_path.clone(),
        Config::default(),
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        Arc::new(FakeUpdateFetcher::none()),
        failing_mock_opener(),
    );

    let custom_app = ExeName::parse("ÜmlautVault.exe").expect("unicode exe");
    let custom_app_lower = ExeName::parse("ümlautvault.exe").expect("unicode exe lower");

    worker.on_command(UiCommand::PatchConfig(ConfigPatch::SetRetentionDays(None)));
    worker.on_command(UiCommand::PatchConfig(ConfigPatch::SetMaxItems(2500)));
    worker.on_command(UiCommand::PatchConfig(ConfigPatch::SetMaxImageMb(50)));
    worker.on_command(UiCommand::PatchConfig(ConfigPatch::SetThemeMode(
        ThemeMode::Light,
    )));
    worker.on_command(UiCommand::PatchConfig(ConfigPatch::SetBackdropMode(
        BackdropMode::Acrylic,
    )));
    worker.on_command(UiCommand::PatchConfig(ConfigPatch::SetFetchLinkPreviews(
        false,
    )));
    worker.on_command(UiCommand::PatchConfig(ConfigPatch::AddExcludedApp(
        custom_app.clone(),
    )));
    // Duplicate differing only by Unicode case must be ignored.
    worker.on_command(UiCommand::PatchConfig(ConfigPatch::AddExcludedApp(
        custom_app_lower.clone(),
    )));

    assert_eq!(worker.config.history.retention_days, 0);
    assert_eq!(worker.config.history.max_items, 2500);
    assert_eq!(worker.config.history.max_image_mb, 50);
    assert_eq!(worker.config.appearance.theme, ThemeMode::Light);
    assert_eq!(worker.config.appearance.backdrop, BackdropMode::Acrylic);
    assert!(!worker.config.privacy.fetch_link_previews);
    assert_eq!(
        worker
            .config
            .privacy
            .excluded_apps
            .iter()
            .filter(|e| e.matches(&custom_app))
            .count(),
        1
    );
    assert_eq!(harness.watcher_updates.lock().expect("lock").len(), 1);

    // Removing by case-insensitive Unicode ExeName removes it without fragile index lookup.
    worker.on_command(UiCommand::PatchConfig(ConfigPatch::RemoveExcludedApp(
        custom_app_lower,
    )));
    assert!(
        !worker
            .config
            .privacy
            .excluded_apps
            .iter()
            .any(|e| e.matches(&custom_app))
    );
    assert_eq!(harness.watcher_updates.lock().expect("lock").len(), 2);

    let reloaded = ConfigStore::load_or_recover(&config_path)
        .expect("reload")
        .config;
    assert_eq!(reloaded, worker.config);
}

#[test]
fn test_patch_config_rejects_invalid_before_os_mutations() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    let config_path = root.path().join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("data dir");

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let (mut worker, harness) = build_mock_worker_state(
        data_dir,
        config_path,
        Config::default(),
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        Arc::new(FakeUpdateFetcher::none()),
        failing_mock_opener(),
    );

    worker.on_command(UiCommand::PatchConfig(ConfigPatch::SetMaxItems(0)));
    worker.on_command(UiCommand::PatchConfig(ConfigPatch::SetMaxImageMb(999)));

    assert!(harness.hotkey_calls.lock().expect("lock").is_empty());
    assert!(harness.startup.calls.lock().expect("lock").is_empty());
    assert_eq!(worker.config, Config::default());

    let error_count = std::iter::from_fn(|| events_rx.try_recv().ok())
        .filter(|e| {
            matches!(
                e,
                UiEvent::Notification(UiNotification {
                    kind: NotificationKind::Error,
                    ..
                })
            )
        })
        .count();
    assert_eq!(error_count, 2);
}

#[test]
fn test_patch_config_failed_rollback_reconciles_live_os_state() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    let unwritable_config_path = root.path().join("blocked_config_dir");
    std::fs::create_dir_all(&data_dir).expect("data dir");
    std::fs::create_dir_all(&unwritable_config_path).expect("blocking dir");

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let (mut worker, harness) = build_mock_worker_state(
        data_dir,
        unwritable_config_path,
        Config::default(),
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        Arc::new(FakeUpdateFetcher::none()),
        failing_mock_opener(),
    );

    // Part A: Hotkey rebind succeeds, save fails, hotkey rollback FAILS -> config keeps live candidate hotkey.
    {
        let mut outcomes = harness.hotkey_outcomes.lock().expect("lock");
        outcomes.push_back(Ok(HotkeyBackendKind::RegisterHotKey));
        outcomes.push_back(Err(MockError("rollback hotkey busy")));
    }
    let new_chord = HotkeyChord::new(
        vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift],
        HotkeyKey::parse("K").expect("key"),
    )
    .expect("chord");
    worker.on_command(UiCommand::PatchConfig(ConfigPatch::SetHotkey(
        new_chord.clone(),
    )));
    assert_eq!(
        worker.config.hotkey, new_chord,
        "when hotkey rollback fails, worker.config must reflect live OS chord"
    );

    let mut published_hotkey = None;
    let mut saw_rollback_warning = false;
    while let Ok(event) = events_rx.try_recv() {
        match event {
            UiEvent::ConfigUpdated { config, .. } => published_hotkey = Some(config.hotkey),
            UiEvent::Notification(notice)
                if notice.kind == NotificationKind::Error
                    && notice.message.contains("rollback warning") =>
            {
                saw_rollback_warning = true;
            }
            _ => {}
        }
    }
    assert_eq!(published_hotkey, Some(new_chord));
    assert!(saw_rollback_warning);

    // Part B: Startup toggle succeeds, save fails, startup rollback FAILS -> config reflects live is_enabled().
    {
        let mut outcomes = harness.startup.outcomes.lock().expect("lock");
        outcomes.push_back(Ok(()));
        outcomes.push_back(Err(MockError("registry denied")));
    }
    worker.on_command(UiCommand::PatchConfig(ConfigPatch::SetLaunchAtStartup(
        true,
    )));
    assert!(
        worker.config.system.launch_at_startup,
        "when startup rollback fails, worker.config must match live OS startup state"
    );
    assert!(harness.startup.live_enabled.load(Ordering::Acquire));
}

// =========================================================================
// Wave 4a Tests: Defense-in-Depth Pause & Excluded Apps Gate
// =========================================================================

#[test]
fn test_clipboard_event_rejected_when_paused_or_excluded_app() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("data dir");

    let (events_tx, _events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let (mut worker, harness) = build_mock_worker_state(
        data_dir,
        root.path().join("config.toml"),
        Config::default(),
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        Arc::new(FakeUpdateFetcher::none()),
        failing_mock_opener(),
    );

    let now = now_unix_ms();
    // Case-insensitive match against built-in excluded app "1Password.exe" must be dropped.
    worker.on_clipboard_event(make_text_event_from_app("secret-pw", "1PASSWORD.EXE", now));
    assert_eq!(harness.repo.len(), 0);
    assert_eq!(worker.catalog.total_items(), 0);

    // Pause monitoring -> normal app clipboard events must be dropped.
    worker.on_command(UiCommand::TogglePause);
    worker.on_clipboard_event(make_text_event_from_app(
        "while-paused",
        "notepad.exe",
        now + 10,
    ));
    assert_eq!(harness.repo.len(), 0);

    // Unpause -> normal app event is captured.
    worker.on_command(UiCommand::TogglePause);
    worker.on_clipboard_event(make_text_event_from_app(
        "after-unpause",
        "notepad.exe",
        now + 20,
    ));
    assert_eq!(harness.repo.len(), 1);
    assert_eq!(worker.catalog.total_items(), 1);
}

// =========================================================================
// Wave 4a Tests: Self-Healing Storage, ResetFromBackup, Rebuild Failure
// =========================================================================

fn assert_unavailable_actions_emit_errors(
    worker: &mut WorkerState<'_, MockWorkerPorts>,
    events_rx: &Receiver<UiEvent>,
    id: ClipId,
) {
    worker.on_command(UiCommand::SelectItem {
        id,
        request_id: 8,
        refresh_metadata_only: true,
    });
    worker.on_command(UiCommand::TogglePin { id });
    worker.on_command(UiCommand::DeleteItem { id });
    worker.on_command(UiCommand::DeleteAll {
        scope: DeleteAllScope::UnpinnedOnly,
    });
    worker.on_command(UiCommand::CopyOnly { id });
    worker.on_command(UiCommand::Paste {
        id,
        mode: PasteMode::Default,
        target: None,
    });

    let events: Vec<_> = std::iter::from_fn(|| events_rx.try_recv().ok()).collect();
    assert!(events.iter().any(|ev| matches!(
        ev,
        UiEvent::SelectedItemLoaded {
            request_id: 8,
            item: None,
            preserve_preview: true
        }
    )));
    assert_eq!(
        events
            .iter()
            .filter(|ev| matches!(
                ev,
                UiEvent::Notification(UiNotification {
                    kind: NotificationKind::Error,
                    ..
                })
            ))
            .count(),
        4
    );
    assert!(events.iter().any(|ev| matches!(
        ev,
        UiEvent::PasteCompleted {
            notification: Some(UiNotification {
                kind: NotificationKind::Error,
                ..
            }),
            surface_popup: true,
        }
    )));
}

#[test]
fn test_reopen_storage_unavailable_blocks_safely_and_recovers_with_reset() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("data dir");

    let link_cache = make_disk_link_cache(root.path());
    let sample_icon = RgbaImage::new(32, 32, vec![77; 32 * 32 * 4]).expect("32x32");
    link_cache
        .write_favicon("pre-reset.example", &sample_icon)
        .expect("seed favicon");

    let reopened_repo = SharedMemoryRepo::default();
    reopened_repo.seed_item(make_clip_item(42, "recovered item"));

    let attempt = Arc::new(AtomicUsize::new(0));
    let attempt_opener = Arc::clone(&attempt);
    let link_cache_opener = Arc::clone(&link_cache);
    let backup_dir = root.path().join("backup-2026");

    let opener: StorageOpener<MockWorkerPorts> = Box::new(move |_| {
        if attempt_opener.fetch_add(1, Ordering::AcqRel) < 2 {
            Err(StorageError::Io(io::Error::other("transient lock")))
        } else {
            Ok(ReopenedStorage {
                repo: reopened_repo.clone(),
                blobs: MockBlobStore::default(),
                icons: MockIconCache::default(),
                link_previews: Arc::clone(&link_cache_opener),
                hmac_key: Zeroizing::new([9u8; 32]),
                recovery: Some(StorageRecovery::ResetFromBackup {
                    backup_dir: backup_dir.clone(),
                }),
            })
        }
    });

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let (mut worker, harness) = build_mock_worker_state(
        data_dir,
        root.path().join("config.toml"),
        Config::default(),
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        Arc::new(FakeUpdateFetcher::none()),
        opener,
    );

    worker.on_clipboard_event(make_text_event("before-fault", now_unix_ms()));
    let id = ClipId::new(1).expect("id");
    worker.reopen_retry_backoff = Duration::from_secs(60);
    harness
        .repo
        .set_get_error(Some(|| StorageError::UncommittedTransaction));
    while events_rx.try_recv().is_ok() {}

    // Attempt 0 fails transiently -> Unavailable; SelectItem still replies with None.
    worker.on_command(UiCommand::SelectItem {
        id,
        request_id: 7,
        refresh_metadata_only: false,
    });
    assert!(matches!(worker.storage, StorageHandle::Unavailable { .. }));
    let initial_events: Vec<_> = std::iter::from_fn(|| events_rx.try_recv().ok()).collect();
    assert!(initial_events.iter().any(|ev| matches!(
        ev,
        UiEvent::SelectedItemLoaded {
            request_id: 7,
            item: None,
            preserve_preview: false
        }
    )));
    assert!(initial_events.iter().any(|ev| matches!(
        ev,
        UiEvent::Notification(UiNotification {
            kind: NotificationKind::Error,
            ..
        })
    )));

    assert_unavailable_actions_emit_errors(&mut worker, &events_rx, id);

    // Attempt 1 (background retry while still Unavailable) fails silently with zero toast spam.
    worker.storage = StorageHandle::Unavailable {
        next_retry_at: Instant::now(),
    };
    worker.on_storage_retry_due();
    assert!(matches!(worker.storage, StorageHandle::Unavailable { .. }));
    assert!(
        events_rx.try_recv().is_err(),
        "repeated background reopen retries must not spam duplicate error toasts"
    );

    // Attempt 2: once backoff elapses, retry succeeds with ResetFromBackup and clears link previews.
    worker.storage = StorageHandle::Unavailable {
        next_retry_at: Instant::now(),
    };
    worker.on_storage_retry_due();
    assert!(matches!(worker.storage, StorageHandle::Open(_)));
    assert_eq!(worker.catalog.total_items(), 1);
    assert!(
        link_cache
            .read_favicon("pre-reset.example")
            .expect("read cache")
            .is_none(),
        "ResetFromBackup must wipe pre-reset link previews"
    );
}

#[test]
fn test_reopen_storage_post_rebuild_failure_clears_stale_catalog() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("data dir");

    let link_cache = make_disk_link_cache(root.path());
    let broken_repo = SharedMemoryRepo::default();
    broken_repo.set_visit_error(Some(|| StorageError::InvalidRow));
    let opener: StorageOpener<MockWorkerPorts> = Box::new(move |_| {
        Ok(ReopenedStorage {
            repo: broken_repo.clone(),
            blobs: MockBlobStore::default(),
            icons: MockIconCache::default(),
            link_previews: Arc::clone(&link_cache),
            hmac_key: Zeroizing::new([9u8; 32]),
            recovery: None,
        })
    });

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let (mut worker, _harness) = build_mock_worker_state(
        data_dir,
        root.path().join("config.toml"),
        Config::default(),
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        Arc::new(FakeUpdateFetcher::none()),
        opener,
    );

    worker.on_clipboard_event(make_text_event("stale-item", now_unix_ms()));
    assert_eq!(worker.catalog.total_items(), 1);
    while events_rx.try_recv().is_ok() {}

    worker.reopen_storage_and_rebuild();
    assert_eq!(worker.catalog.total_items(), 0);
    // Permanent error like InvalidRow stays Open (non-retrying) rather than looping forever.
    assert!(matches!(worker.storage, StorageHandle::Open(_)));
    let events: Vec<_> = std::iter::from_fn(|| events_rx.try_recv().ok()).collect();
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, UiEvent::StateUpdated(snap) if snap.total_items == 0 && snap.rows.is_empty()))
    );
    assert!(events.iter().any(|ev| matches!(
        ev,
        UiEvent::Notification(UiNotification {
            kind: NotificationKind::Error,
            ..
        })
    )));
}

#[test]
fn test_reopen_storage_transient_rebuild_error_retries_and_heals_catalog() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("data dir");

    let link_cache = make_disk_link_cache(root.path());
    let busy_repo = SharedMemoryRepo::default();
    busy_repo.seed_item(make_clip_item(77, "healed after transient busy"));
    busy_repo.set_visit_error(Some(|| {
        StorageError::Io(io::Error::other("transient busy"))
    }));

    let opener: StorageOpener<MockWorkerPorts> = Box::new(move |_| {
        Ok(ReopenedStorage {
            repo: busy_repo.clone(),
            blobs: MockBlobStore::default(),
            icons: MockIconCache::default(),
            link_previews: Arc::clone(&link_cache),
            hmac_key: Zeroizing::new([9u8; 32]),
            recovery: None,
        })
    });

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let (mut worker, _harness) = build_mock_worker_state(
        data_dir,
        root.path().join("config.toml"),
        Config::default(),
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        Arc::new(FakeUpdateFetcher::none()),
        opener,
    );

    worker.on_clipboard_event(make_text_event("stale-item", now_unix_ms()));
    while events_rx.try_recv().is_ok() {}

    // First reopen hits transient I/O error during rebuild -> clears catalog AND schedules retry.
    worker.reopen_storage_and_rebuild();
    assert_eq!(worker.catalog.total_items(), 0);
    assert!(matches!(worker.storage, StorageHandle::Unavailable { .. }));

    // Next backoff retry succeeds and restores the full catalog.
    worker.storage = StorageHandle::Unavailable {
        next_retry_at: Instant::now(),
    };
    worker.on_storage_retry_due();
    assert!(matches!(worker.storage, StorageHandle::Open(_)));
    assert_eq!(worker.catalog.total_items(), 1);
}

// =========================================================================
// Wave 4a Tests: RetentionMode Recovery & Retry Scheduling
// =========================================================================

#[test]
fn test_retention_settings_change_recovers_and_keeps_dirty_on_error() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    let config_path = root.path().join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("data dir");

    let reopened = SharedMemoryRepo::default();
    let reopened_clone = reopened.clone();
    let link_cache = make_disk_link_cache(root.path());
    let reopen_calls = Arc::new(AtomicUsize::new(0));
    let reopen_calls_opener = Arc::clone(&reopen_calls);
    let opener: StorageOpener<MockWorkerPorts> = Box::new(move |_| {
        reopen_calls_opener.fetch_add(1, Ordering::AcqRel);
        Ok(ReopenedStorage {
            repo: reopened_clone.clone(),
            blobs: MockBlobStore::default(),
            icons: MockIconCache::default(),
            link_previews: Arc::clone(&link_cache),
            hmac_key: Zeroizing::new([3u8; 32]),
            recovery: None,
        })
    });

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let (mut worker, harness) = build_mock_worker_state(
        data_dir,
        config_path,
        Config::default(),
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        Arc::new(FakeUpdateFetcher::none()),
        opener,
    );

    // Part A: UncommittedTransaction during SettingsChange triggers reopen, keeps dirty scheduled,
    // and emits Warning (NOT misleading "Settings saved").
    harness
        .repo
        .set_retention_error(Some(|| StorageError::UncommittedTransaction));
    worker.on_command(UiCommand::PatchConfig(ConfigPatch::SetMaxItems(100)));

    assert_eq!(reopen_calls.load(Ordering::Acquire), 1);
    assert!(worker.retention.is_dirty());
    assert!(
        worker
            .retention
            .time_until_deadline(Instant::now())
            .is_some()
    );
    let notices: Vec<_> = std::iter::from_fn(|| events_rx.try_recv().ok())
        .filter_map(|e| match e {
            UiEvent::Notification(n) => Some(n),
            _ => None,
        })
        .collect();
    assert!(
        notices.iter().any(|n| n.kind == NotificationKind::Warning),
        "failed immediate retention must surface a warning, got: {notices:?}"
    );
    assert!(
        !notices.iter().any(|n| n.message == "Settings saved"),
        "failed immediate retention must not claim clean 'Settings saved'"
    );

    // Part B: Transient I/O error during Background retention keeps dirty + retry deadline.
    reopened.set_retention_error(Some(|| StorageError::Io(io::Error::other("transient"))));
    let res = worker.flush_retention(RetentionMode::Background);
    assert!(res.is_err());
    assert!(worker.retention.is_dirty());
    assert!(
        worker
            .retention
            .time_until_deadline(Instant::now())
            .is_some()
    );
}

// =========================================================================
// Wave 4a Tests: CopyText, OpenItemUrl, RevealItemInExplorer, Vanished Clip
// =========================================================================

#[test]
fn test_copy_text_and_vanished_clip_notifications() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("data dir");

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let (mut worker, harness) = build_mock_worker_state(
        data_dir,
        root.path().join("config.toml"),
        Config::default(),
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        Arc::new(FakeUpdateFetcher::none()),
        failing_mock_opener(),
    );

    worker.on_command(UiCommand::CopyText {
        text: "#112233".to_owned(),
    });
    assert_eq!(
        *harness.paste.written_texts.lock().expect("lock"),
        vec!["#112233".to_owned()]
    );
    assert!(matches!(
        events_rx.try_recv(),
        Ok(UiEvent::Notification(UiNotification {
            kind: NotificationKind::Info,
            ref message,
        })) if message == "Copied #112233"
    ));

    harness.paste.fail_write.store(true, Ordering::Release);
    worker.on_command(UiCommand::CopyText {
        text: "fail".to_owned(),
    });
    assert!(matches!(
        events_rx.try_recv(),
        Ok(UiEvent::Notification(UiNotification {
            kind: NotificationKind::Error,
            ..
        }))
    ));
    harness.paste.fail_write.store(false, Ordering::Release);

    let missing_id = ClipId::new(999).expect("id");
    worker.on_command(UiCommand::Paste {
        id: missing_id,
        mode: PasteMode::Default,
        target: None,
    });
    assert!(matches!(
        events_rx.try_recv(),
        Ok(UiEvent::PasteCompleted {
            notification: Some(UiNotification {
                kind: NotificationKind::Info,
                ref message,
            }),
            surface_popup: true,
        }) if message == "Clipboard item is no longer available"
    ));

    worker.on_command(UiCommand::CopyOnly { id: missing_id });
    assert!(matches!(
        events_rx.try_recv(),
        Ok(UiEvent::Notification(UiNotification {
            kind: NotificationKind::Info,
            ref message,
        })) if message == "Clipboard item is no longer available"
    ));
}

#[test]
fn test_open_item_url_and_reveal_item_in_explorer_by_clip_id() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("data dir");

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let (mut worker, harness) = build_mock_worker_state(
        data_dir,
        root.path().join("config.toml"),
        Config::default(),
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        Arc::new(FakeUpdateFetcher::none()),
        failing_mock_opener(),
    );

    let link_id = ClipId::new(10).expect("id");
    let file_id = ClipId::new(11).expect("id");
    let missing_id = ClipId::new(999).expect("id");
    harness
        .repo
        .seed_item(make_link_clip(10, "https://example.com/release"));
    harness
        .repo
        .seed_item(make_file_clip(11, vec![PathBuf::from(r"C:\docs\a.txt")]));

    worker.on_command(UiCommand::OpenItemUrl { id: link_id });
    assert_eq!(
        *harness.shell.opened_urls.lock().expect("lock"),
        vec!["https://example.com/release".to_owned()]
    );
    worker.on_command(UiCommand::OpenItemUrl { id: missing_id });
    assert!(matches!(
        events_rx.try_recv(),
        Ok(UiEvent::Notification(UiNotification {
            kind: NotificationKind::Info,
            ref message,
        })) if message == "Clipboard item is no longer available"
    ));

    worker.on_command(UiCommand::RevealItemInExplorer { id: file_id });
    assert_eq!(
        *harness.shell.revealed_paths.lock().expect("lock"),
        vec![PathBuf::from(r"C:\docs\a.txt")]
    );
    harness.shell.fail_reveal.store(true, Ordering::Release);
    worker.on_command(UiCommand::RevealItemInExplorer { id: file_id });
    assert!(matches!(
        events_rx.try_recv(),
        Ok(UiEvent::Notification(UiNotification {
            kind: NotificationKind::Error,
            ..
        }))
    ));
}

// =========================================================================
// Wave 4a Tests: UpdateCheckJob Opt-Out -> Manual Single Start & Drop Join
// =========================================================================

struct BarrierUpdateFetcher {
    calls: AtomicUsize,
    first_started: (Mutex<bool>, Condvar),
    first_release_rx: smol::channel::Receiver<()>,
    first_release_tx: Mutex<Option<smol::channel::Sender<()>>>,
    second_exited: Arc<AtomicBool>,
    block_second_until_cancel: AtomicBool,
}

impl BarrierUpdateFetcher {
    fn new() -> Self {
        let (tx, rx) = smol::channel::bounded(1);
        Self {
            calls: AtomicUsize::new(0),
            first_started: (Mutex::new(false), Condvar::new()),
            first_release_rx: rx,
            first_release_tx: Mutex::new(Some(tx)),
            second_exited: Arc::new(AtomicBool::new(false)),
            block_second_until_cancel: AtomicBool::new(false),
        }
    }

    fn wait_first_started(&self) {
        let (lock, cvar) = &self.first_started;
        let mut started = lock.lock().expect("lock");
        while !*started {
            started = cvar.wait(started).expect("wait");
        }
    }

    fn release_first(&self) {
        if let Some(tx) = self.first_release_tx.lock().expect("lock").take() {
            tx.close();
        }
    }
}

impl UpdateReleaseFetcher for BarrierUpdateFetcher {
    fn fetch_latest_release_json(
        &self,
        cancel: &smol::channel::Receiver<()>,
    ) -> Result<String, UpdateFetchError> {
        let call = self.calls.fetch_add(1, Ordering::AcqRel);
        if call == 0 {
            let (lock, cvar) = &self.first_started;
            *lock.lock().expect("lock") = true;
            cvar.notify_all();
            let _ = self.first_release_rx.recv_blocking();
            if cancel.is_closed() {
                return Err(UpdateFetchError::Cancelled);
            }
            return Ok(NEWER_RELEASE_JSON.to_owned());
        }
        if self.block_second_until_cancel.load(Ordering::Acquire) {
            let _ = cancel.recv_blocking();
            self.second_exited.store(true, Ordering::Release);
            return Err(UpdateFetchError::Cancelled);
        }
        Ok(NEWER_RELEASE_JSON.to_owned())
    }
}

#[test]
fn test_update_check_opt_out_to_manual_emits_single_start_and_drop_joins() {
    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    let config_path = root.path().join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("data dir");

    let fetcher = Arc::new(BarrierUpdateFetcher::new());
    let second_exited = Arc::clone(&fetcher.second_exited);
    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let (mut worker, harness) = build_mock_worker_state(
        data_dir,
        config_path,
        Config::default(),
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        Arc::clone(&fetcher) as Arc<dyn UpdateReleaseFetcher>,
        failing_mock_opener(),
    );

    // 1. Start automatic check and wait until its thread is blocked inside fetcher.
    worker.on_command(UiCommand::CheckForUpdates { manual: false });
    fetcher.wait_first_started();
    let initial_timestamp = worker.config.system.last_update_check_unix_ms;
    assert!(initial_timestamp > 0);
    while events_rx.try_recv().is_ok() {}

    // 2. Opt out -> cancels in-flight automatic check.
    worker.on_command(UiCommand::PatchConfig(ConfigPatch::SetCheckForUpdates(
        false,
    )));

    // 3. Click manual check TWICE while cancelled automatic check is still finishing.
    worker.on_command(UiCommand::CheckForUpdates { manual: true });
    worker.on_command(UiCommand::CheckForUpdates { manual: true });

    // 4. Release cancelled check -> worker launches follow-up manual check without duplicate start.
    fetcher.release_first();
    feed_next_update_finished(&mut worker, &harness.update_done_rx);
    feed_next_update_finished(&mut worker, &harness.update_done_rx);

    let mut manual_starts = 0usize;
    let mut manual_completed = false;
    while let Ok(ev) = events_rx.try_recv() {
        match ev {
            UiEvent::UpdateCheckStarted { manual: true } => manual_starts += 1,
            UiEvent::UpdateCheckCompleted {
                manual: true,
                outcome: UpdateCheckOutcome::Available(_),
            } => manual_completed = true,
            _ => {}
        }
    }
    assert_eq!(manual_starts, 1, "must emit UpdateCheckStarted once");
    assert!(manual_completed);
    assert_eq!(
        worker.config.system.last_update_check_unix_ms, initial_timestamp,
        "follow-up manual check must not double-save last_update_check_unix_ms"
    );

    // 5. Drop safety: start another blocking check and drop WorkerState directly without on_shutdown.
    fetcher
        .block_second_until_cancel
        .store(true, Ordering::Release);
    worker.on_command(UiCommand::CheckForUpdates { manual: true });
    drop(worker);
    assert!(
        second_exited.load(Ordering::Acquire),
        "UpdateCheckJob::drop must close cancel channel and join thread before returning"
    );
}

// =========================================================================
// Wave 4a Tests: Command Coalescing, Biased Loop & Concurrent Shutdown
// =========================================================================

#[test]
fn test_command_coalescing_preserves_ordering_and_full_preview_loads() {
    let (tx, rx) = unbounded();
    let id1 = ClipId::new(1).expect("id1");
    let id2 = ClipId::new(2).expect("id2");
    let old_blobs: Vec<BlobId> = (0..12)
        .map(|i| BlobId::new(&format!("blob-old-{i:02}")).expect("blob id"))
        .collect();
    let shared_blob = old_blobs[0].clone();
    let mut new_blobs = vec![shared_blob.clone()];
    new_blobs.extend((0..9).map(|i| BlobId::new(&format!("blob-new-{i:02}")).expect("blob id")));

    // 1. Consecutive QueryChanged -> keep latest only.
    tx.send(UiCommand::QueryChanged {
        query: "a".to_owned(),
        filter: TypeFilter::All,
    })
    .expect("send");
    tx.send(UiCommand::QueryChanged {
        query: "ab".to_owned(),
        filter: TypeFilter::Text,
    })
    .expect("send");
    // 2. Consecutive SelectItem for same ID (false then true) -> preserve false with latest req.
    tx.send(UiCommand::SelectItem {
        id: id1,
        request_id: 1,
        refresh_metadata_only: false,
    })
    .expect("send");
    tx.send(UiCommand::SelectItem {
        id: id1,
        request_id: 2,
        refresh_metadata_only: true,
    })
    .expect("send");
    // 3. Mutating command acts as an ordering barrier.
    tx.send(UiCommand::DeleteItem { id: id1 }).expect("send");
    // 4. Consecutive SelectItem for different IDs -> keep latest.
    tx.send(UiCommand::SelectItem {
        id: id1,
        request_id: 3,
        refresh_metadata_only: false,
    })
    .expect("send");
    tx.send(UiCommand::SelectItem {
        id: id2,
        request_id: 4,
        refresh_metadata_only: true,
    })
    .expect("send");
    // 5. Consecutive RequestImageThumbnails -> merge newest-first, deduplicated, capped to MAX_THUMBNAIL_BATCH.
    tx.send(UiCommand::RequestImageThumbnails(old_blobs.clone()))
        .expect("send");
    tx.send(UiCommand::RequestImageThumbnails(new_blobs.clone()))
        .expect("send");

    let first = rx.recv().expect("first");
    let (batch, disconnected) = drain_and_coalesce_commands(first, &rx);
    assert!(!disconnected);
    assert_eq!(batch.len(), 5);
    assert!(matches!(
        &batch[0],
        UiCommand::QueryChanged { query, filter: TypeFilter::Text } if query == "ab"
    ));
    assert!(matches!(
        batch[1],
        UiCommand::SelectItem {
            id,
            request_id: 2,
            refresh_metadata_only: false
        } if id == id1
    ));
    assert!(matches!(batch[2], UiCommand::DeleteItem { id } if id == id1));
    assert!(matches!(
        batch[3],
        UiCommand::SelectItem {
            id,
            request_id: 4,
            refresh_metadata_only: true
        } if id == id2
    ));
    let UiCommand::RequestImageThumbnails(merged) = &batch[4] else {
        panic!("expected merged RequestImageThumbnails");
    };
    assert_eq!(merged.len(), MAX_THUMBNAIL_BATCH);
    assert_eq!(&merged[..new_blobs.len()], &new_blobs[..]);
    assert_eq!(
        merged.iter().filter(|id| **id == shared_blob).count(),
        1,
        "shared blob id must be deduplicated"
    );
    assert_eq!(
        &merged[new_blobs.len()..],
        &old_blobs[1..=MAX_THUMBNAIL_BATCH - new_blobs.len()]
    );
}

#[test]
fn test_biased_worker_loop_drains_buffered_clips_before_unpause() {
    let repo = SharedMemoryRepo::default();
    let repo_probe = repo.clone();
    let (cmd_tx, cmd_rx) = bounded(8);
    let (clip_tx, clip_rx) = bounded(8);
    let (events_tx, _events_rx) = bounded(32);
    let (shutdown_tx, shutdown_rx) = bounded(1);
    let (flushed_tx, _flushed_rx) = bounded(4);
    let (cmd_ack_tx, cmd_ack_rx) = bounded(8);
    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let worker_flag = Arc::clone(&shutdown_flag);

    // Start PAUSED with a clipboard event already buffered in clip_rx, then send TogglePause
    // (unpausing) ahead of clip_rx under select_biased!.
    clip_tx
        .send(make_text_event("captured-while-paused", now_unix_ms()))
        .expect("send clip");
    cmd_tx.send(UiCommand::TogglePause).expect("send unpause");
    cmd_tx.send(UiCommand::Shutdown).expect("send shutdown");

    let handle = thread::spawn(move || {
        let mut backend = TestWorkerBackend {
            service: ClipboardService::new(repo, MockBlobStore::default()),
            policy: RetentionPolicy {
                retention_days: 30,
                max_items: 10,
            },
            hmac_key: [19u8; 32],
            retention: RetentionScheduler::new(Duration::from_secs(60), 32),
            paused: Arc::new(AtomicBool::new(true)),
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &worker_flag,
            flushed_tx: &flushed_tx,
            recorded_tx: None,
            cmd_ack_tx: Some(cmd_ack_tx),
            commands_handled: Arc::new(AtomicUsize::new(0)),
            disconnects_seen: Arc::new(AtomicUsize::new(0)),
        };
        let update_rx = never();
        run_worker_loop(&mut backend, &cmd_rx, &update_rx, &clip_rx, &shutdown_rx);
    });

    cmd_ack_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("unpause handled");
    handle.join().expect("worker exit");
    assert_eq!(
        repo_probe.len(),
        0,
        "clipboard event buffered while paused must be drained before TogglePause unpauses"
    );
    drop(shutdown_tx);
}

#[test]
fn test_biased_worker_loop_prioritizes_toggle_pause_and_drains_buffered_clips() {
    let repo = SharedMemoryRepo::default();
    let repo_probe = repo.clone();
    let (cmd_tx, cmd_rx) = bounded(8);
    let (clip_tx, clip_rx) = bounded(8);
    let (events_tx, _events_rx) = bounded(32);
    let (shutdown_tx, shutdown_rx) = bounded(1);
    let (flushed_tx, _flushed_rx) = bounded(4);
    let (cmd_ack_tx, cmd_ack_rx) = bounded(8);
    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let worker_flag = Arc::clone(&shutdown_flag);

    // Pre-fill BOTH cmd_rx (TogglePause) and clip_rx before the loop starts.
    cmd_tx.send(UiCommand::TogglePause).expect("send pause");
    clip_tx
        .send(make_text_event("must-not-capture", now_unix_ms()))
        .expect("send clip");
    cmd_tx.send(UiCommand::Shutdown).expect("send shutdown");

    let handle = thread::spawn(move || {
        let mut backend = TestWorkerBackend {
            service: ClipboardService::new(repo, MockBlobStore::default()),
            policy: RetentionPolicy {
                retention_days: 30,
                max_items: 10,
            },
            hmac_key: [17u8; 32],
            retention: RetentionScheduler::new(Duration::from_secs(60), 32),
            paused: Arc::new(AtomicBool::new(false)),
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &worker_flag,
            flushed_tx: &flushed_tx,
            recorded_tx: None,
            cmd_ack_tx: Some(cmd_ack_tx),
            commands_handled: Arc::new(AtomicUsize::new(0)),
            disconnects_seen: Arc::new(AtomicUsize::new(0)),
        };
        let update_rx = never();
        run_worker_loop(&mut backend, &cmd_rx, &update_rx, &clip_rx, &shutdown_rx);
    });

    cmd_ack_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("pause handled");
    handle.join().expect("worker exit");
    assert_eq!(
        repo_probe.len(),
        0,
        "select_biased! must process TogglePause before buffered clipboard events"
    );
    drop(shutdown_tx);
}

#[test]
fn test_on_shutdown_drops_watcher_and_hotkey_and_cancels_children() {
    struct CancelBlockingUpdateFetcher {
        started: (Mutex<bool>, Condvar),
        cancelled: AtomicBool,
    }

    impl CancelBlockingUpdateFetcher {
        fn new() -> Self {
            Self {
                started: (Mutex::new(false), Condvar::new()),
                cancelled: AtomicBool::new(false),
            }
        }

        fn wait_started(&self) {
            let (lock, cvar) = &self.started;
            let mut started = lock.lock().expect("lock");
            while !*started {
                started = cvar.wait(started).expect("wait");
            }
        }
    }

    impl UpdateReleaseFetcher for CancelBlockingUpdateFetcher {
        fn fetch_latest_release_json(
            &self,
            cancel: &smol::channel::Receiver<()>,
        ) -> Result<String, UpdateFetchError> {
            let (lock, cvar) = &self.started;
            *lock.lock().expect("lock") = true;
            cvar.notify_all();
            let _ = cancel.recv_blocking();
            self.cancelled.store(true, Ordering::Release);
            Err(UpdateFetchError::Cancelled)
        }
    }

    let root = TempDir::new().expect("temp dir");
    let data_dir = root.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("data dir");

    let fetcher = Arc::new(CancelBlockingUpdateFetcher::new());
    let (events_tx, _events_rx) = bounded(16);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let (mut worker, harness) = build_mock_worker_state(
        data_dir,
        root.path().join("config.toml"),
        Config::default(),
        TestChannels {
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
        },
        Arc::clone(&fetcher) as Arc<dyn UpdateReleaseFetcher>,
        failing_mock_opener(),
    );

    worker.on_command(UiCommand::CheckForUpdates { manual: true });
    fetcher.wait_started();

    worker.on_shutdown();
    assert!(
        fetcher.cancelled.load(Ordering::Acquire),
        "on_shutdown must actively cancel and join a blocked update-check thread"
    );
    assert!(harness.watcher_dropped.load(Ordering::Acquire));
    assert!(harness.hotkey_dropped.load(Ordering::Acquire));
    assert!(worker.update_check.is_none());
}
