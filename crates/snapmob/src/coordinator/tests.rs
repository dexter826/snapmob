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
use snapmob_core::{
    domain::{
        BlobId, ClipId, ClipItem, ClipPayload, ClipboardSnapshot, ContentHash, ExeName, RgbaImage,
        SourceAppInfo,
    },
    ports::{
        BlobStore, BlobWrite, ClipboardEvent, DeletedClip, HistoryRepository, InsertError, NewClip,
        PasteOutcome, RetentionEntry, UpdateFetchError, UpdateReleaseFetcher,
    },
    services::{ClipboardService, IngestOutcome, RetentionPolicy, UpdateCheckOutcome},
};

use super::{
    ADMIN_PASTE_NOTICE, NotificationKind, UiCommand, UiEvent, UiNotification,
    catalog::{DEFAULT_RETENTION_BURST_CAP, IndexedCatalog, RetentionScheduler},
    config_sync::format_save_failure_message,
    notification_for_paste_outcome, now_unix_ms,
    protocol::emit_event,
    should_surface_paste_notice,
    worker::{WorkerBackend, WorkerState, run_worker_loop},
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

    fn write(&mut self, _image: &RgbaImage, _max_image_mb: u32) -> Result<BlobWrite, MockError> {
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

    fn on_clipboard_event(&mut self, event: ClipboardEvent) {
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

impl snapmob_core::ports::SecretStore for TestSecretStore {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, snapmob_core::ports::SecretStoreError> {
        Ok(plaintext.to_vec())
    }

    fn unprotect(
        &self,
        protected: &[u8],
    ) -> Result<snapmob_core::ports::Zeroizing<Vec<u8>>, snapmob_core::ports::SecretStoreError>
    {
        Ok(snapmob_core::ports::Zeroizing::new(protected.to_vec()))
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
            .unwrap()
            .clone()
            .ok_or(UpdateFetchError::Transport)
    }
}

fn build_temp_worker_state<'a>(
    data_dir: std::path::PathBuf,
    config_path: std::path::PathBuf,
    config: snapmob_core::config::Config,
    events_tx: &'a Sender<UiEvent>,
    shutdown_rx: &'a Receiver<()>,
    shutdown_flag: &'a AtomicBool,
) -> WorkerState<'a> {
    build_temp_worker_state_inner(
        data_dir,
        config_path,
        config,
        events_tx,
        shutdown_rx,
        shutdown_flag,
        Arc::new(FakeUpdateFetcher::none()),
    )
    .0
}

fn build_temp_worker_state_inner<'a>(
    data_dir: std::path::PathBuf,
    config_path: std::path::PathBuf,
    config: snapmob_core::config::Config,
    events_tx: &'a Sender<UiEvent>,
    shutdown_rx: &'a Receiver<()>,
    shutdown_flag: &'a AtomicBool,
    update_fetcher: Arc<dyn UpdateReleaseFetcher>,
) -> (WorkerState<'a>, Receiver<UiCommand>) {
    use snapmob_platform::{
        SelfWriteSuppressor, WinAppInfoProvider, WinPasteEngine, WinShellLauncher,
    };
    use snapmob_storage::open_or_recover_storage;

    let (cmd_tx, cmd_rx) = bounded(16);
    let storage = open_or_recover_storage(&data_dir, &TestSecretStore).expect("open storage");
    let suppressor = Arc::new(SelfWriteSuppressor::new());
    let state = WorkerState {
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
        hotkey: None,
        watcher: None,
        link_worker: None,
        paused: Arc::new(AtomicBool::new(false)),
        query: String::new(),
        filter: snapmob_core::domain::TypeFilter::All,
        retention: RetentionScheduler::new(Duration::from_secs(3600), DEFAULT_RETENTION_BURST_CAP),
        update_fetcher,
        update_check: None,
        cmd_tx,
        events_tx,
        shutdown_rx,
        shutdown_flag,
    };
    (state, cmd_rx)
}

#[test]
fn test_settings_retention_change_triggers_immediate_retention_flush() {
    use snapmob_core::config::{Config, ConfigStore};

    let unique = format!("snapmob-t8-ret-{}-{}", std::process::id(), now_unix_ms());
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
    worker.on_clipboard_event(make_text_event("old-unpinned", base_ms - forty_days_ms));
    worker.on_clipboard_event(make_text_event("old-pinned", base_ms - forty_days_ms + 10));
    let pinned_id = worker
        .catalog
        .query_rows("old-pinned", snapmob_core::domain::TypeFilter::All)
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
        .query_rows("old-pinned", snapmob_core::domain::TypeFilter::All)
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
    use snapmob_core::config::{Config, ThemeMode};

    let unique = format!(
        "snapmob-t8-rollback-{}-{}",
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
        worker.on_clipboard_event(make_text_event(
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
    use snapmob_core::config::{Config, ConfigStore};

    let unique = format!("snapmob-noop-cfg-{}-{}", std::process::id(), now_unix_ms());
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

#[test]
fn test_catalog_populates_image_and_link_metadata_and_decodes_thumbnails() {
    use snapmob_core::{
        config::Config,
        domain::{ClipboardSnapshot, RgbaImage, SourceAppInfo, TypeFilter},
        ports::ClipboardEvent,
    };

    let unique = format!("snapmob-s3-media-{}-{}", std::process::id(), now_unix_ms());
    let root = std::env::temp_dir().join(unique);
    let data_dir = root.join("data");
    let config_path = root.join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let mut worker = build_temp_worker_state(
        data_dir,
        config_path,
        Config::default(),
        &events_tx,
        &shutdown_rx,
        &shutdown_flag,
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
            crate::ui::components::clip_list::ListRow::Entry(entry) => Some(entry),
            crate::ui::components::clip_list::ListRow::SectionHeader(_) => None,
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
    assert!(
        public_link.can_fetch_favicon,
        "public HTTPS link must allow favicon fetch"
    );

    let blocked_link = entries
        .iter()
        .find(|e| e.link_host.as_deref() == Some("insecure.example.com"))
        .expect("http link entry");
    assert!(
        !blocked_link.can_fetch_favicon,
        "non-HTTPS link must have can_fetch_favicon = false"
    );

    worker.on_command(UiCommand::RequestImageThumbnails(vec![blob_id.clone()]));
    let event = events_rx.try_recv().expect("thumbnail loaded event");
    assert!(matches!(
        event,
        UiEvent::ImageThumbnailLoaded { blob_id: loaded_id, .. } if loaded_id == blob_id
    ));

    drop(worker);
    let _ = std::fs::remove_dir_all(&root);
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

fn feed_next_finished(worker: &mut WorkerState<'_>, cmd_rx: &Receiver<UiCommand>) {
    let finished = cmd_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("fetch thread must report its result");
    worker.on_command(finished);
}

#[test]
fn manual_check_fetches_and_reports_available() {
    use snapmob_core::config::{Config, ConfigStore};

    let unique = format!("snapmob-upd1-{}-{}", std::process::id(), now_unix_ms());
    let root = std::env::temp_dir().join(unique);
    let data_dir = root.join("data");
    let config_path = root.join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");
    let config = Config::default();
    ConfigStore::save_atomic(&config_path, &config).expect("save initial config");

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let fetcher = Arc::new(FakeUpdateFetcher::with_response(NEWER_RELEASE_JSON));
    let calls = Arc::clone(&fetcher.calls);
    let (mut worker, cmd_rx) = build_temp_worker_state_inner(
        data_dir,
        config_path.clone(),
        config,
        &events_tx,
        &shutdown_rx,
        &shutdown_flag,
        fetcher,
    );

    worker.on_command(UiCommand::CheckForUpdates { manual: true });
    feed_next_finished(&mut worker, &cmd_rx);

    let (manual, outcome) = drain_update_completed(&events_rx).expect("update completion event");
    assert!(manual);
    assert!(matches!(outcome, UpdateCheckOutcome::Available(_)));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let reloaded = ConfigStore::load_or_recover(&config_path).unwrap().config;
    assert!(reloaded.system.last_update_check_unix_ms > 0);
    assert_eq!(
        reloaded.system.available_update_version.as_deref(),
        Some("999.0.0")
    );

    drop(worker);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn automatic_check_skipped_within_interval() {
    use snapmob_core::config::{Config, ConfigStore};

    let unique = format!("snapmob-upd2-{}-{}", std::process::id(), now_unix_ms());
    let root = std::env::temp_dir().join(unique);
    let data_dir = root.join("data");
    let config_path = root.join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");
    let mut config = Config::default();
    config.system.last_update_check_unix_ms = now_unix_ms();
    ConfigStore::save_atomic(&config_path, &config).expect("save initial config");

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let fetcher = Arc::new(FakeUpdateFetcher::with_response(NEWER_RELEASE_JSON));
    let calls = Arc::clone(&fetcher.calls);
    let (mut worker, cmd_rx) = build_temp_worker_state_inner(
        data_dir,
        config_path.clone(),
        config,
        &events_tx,
        &shutdown_rx,
        &shutdown_flag,
        fetcher,
    );

    worker.on_command(UiCommand::CheckForUpdates { manual: false });

    assert!(worker.update_check.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(cmd_rx.try_recv().is_err());
    assert!(drain_update_completed(&events_rx).is_none());

    drop(worker);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn automatic_check_skipped_when_toggle_off() {
    use snapmob_core::config::{Config, ConfigStore};

    let unique = format!("snapmob-upd3-{}-{}", std::process::id(), now_unix_ms());
    let root = std::env::temp_dir().join(unique);
    let data_dir = root.join("data");
    let config_path = root.join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");
    let mut config = Config::default();
    config.system.check_for_updates = false;
    ConfigStore::save_atomic(&config_path, &config).expect("save initial config");

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let fetcher = Arc::new(FakeUpdateFetcher::with_response(NEWER_RELEASE_JSON));
    let calls = Arc::clone(&fetcher.calls);
    let (mut worker, cmd_rx) = build_temp_worker_state_inner(
        data_dir,
        config_path.clone(),
        config,
        &events_tx,
        &shutdown_rx,
        &shutdown_flag,
        fetcher,
    );

    worker.on_command(UiCommand::CheckForUpdates { manual: false });

    assert!(worker.update_check.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(cmd_rx.try_recv().is_err());
    assert!(drain_update_completed(&events_rx).is_none());

    worker.on_command(UiCommand::CheckForUpdates { manual: true });
    feed_next_finished(&mut worker, &cmd_rx);
    assert!(matches!(
        drain_update_completed(&events_rx),
        Some((true, UpdateCheckOutcome::Available(_)))
    ));

    drop(worker);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn automatic_check_recovers_after_clock_moves_back() {
    use snapmob_core::config::{Config, ConfigStore};

    let unique = format!("snapmob-upd4-{}-{}", std::process::id(), now_unix_ms());
    let root = std::env::temp_dir().join(unique);
    let data_dir = root.join("data");
    let config_path = root.join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");
    let mut config = Config::default();
    config.system.last_update_check_unix_ms = i64::MAX;
    ConfigStore::save_atomic(&config_path, &config).expect("save initial config");

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let fetcher = Arc::new(FakeUpdateFetcher::with_response(NEWER_RELEASE_JSON));
    let calls = Arc::clone(&fetcher.calls);
    let (mut worker, cmd_rx) = build_temp_worker_state_inner(
        data_dir,
        config_path.clone(),
        config,
        &events_tx,
        &shutdown_rx,
        &shutdown_flag,
        fetcher,
    );

    worker.on_command(UiCommand::CheckForUpdates { manual: false });
    feed_next_finished(&mut worker, &cmd_rx);

    let (manual, outcome) = drain_update_completed(&events_rx).expect("update completion event");
    assert!(!manual);
    assert!(matches!(outcome, UpdateCheckOutcome::Available(_)));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    drop(worker);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn manual_check_joins_an_in_flight_automatic_check() {
    use snapmob_core::config::{Config, ConfigStore};

    let unique = format!("snapmob-upd5-{}-{}", std::process::id(), now_unix_ms());
    let root = std::env::temp_dir().join(unique);
    let data_dir = root.join("data");
    let config_path = root.join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");
    let config = Config::default();
    ConfigStore::save_atomic(&config_path, &config).expect("save initial config");

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let fetcher = Arc::new(FakeUpdateFetcher::with_response(NEWER_RELEASE_JSON));
    let calls = Arc::clone(&fetcher.calls);
    let (mut worker, cmd_rx) = build_temp_worker_state_inner(
        data_dir,
        config_path.clone(),
        config,
        &events_tx,
        &shutdown_rx,
        &shutdown_flag,
        fetcher,
    );

    worker.on_command(UiCommand::CheckForUpdates { manual: false });
    worker.on_command(UiCommand::CheckForUpdates { manual: true });
    worker.on_command(UiCommand::CheckForUpdates { manual: true });
    feed_next_finished(&mut worker, &cmd_rx);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        drain_update_completed(&events_rx),
        Some((true, UpdateCheckOutcome::Available(_)))
    ));

    worker.on_command(UiCommand::CheckForUpdates { manual: true });
    feed_next_finished(&mut worker, &cmd_rx);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(drain_update_completed(&events_rx).is_some());

    drop(worker);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn failed_fetch_still_records_attempt_timestamp() {
    use snapmob_core::config::{Config, ConfigStore};

    let unique = format!("snapmob-upd6-{}-{}", std::process::id(), now_unix_ms());
    let root = std::env::temp_dir().join(unique);
    let data_dir = root.join("data");
    let config_path = root.join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");
    let mut config = Config::default();
    config.system.available_update_version = Some("999.0.0".to_owned());
    ConfigStore::save_atomic(&config_path, &config).expect("save initial config");

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let fetcher = Arc::new(FakeUpdateFetcher::none());
    let calls = Arc::clone(&fetcher.calls);
    let (mut worker, cmd_rx) = build_temp_worker_state_inner(
        data_dir,
        config_path.clone(),
        config,
        &events_tx,
        &shutdown_rx,
        &shutdown_flag,
        fetcher,
    );

    worker.on_command(UiCommand::CheckForUpdates { manual: true });
    feed_next_finished(&mut worker, &cmd_rx);

    let (manual, outcome) = drain_update_completed(&events_rx).expect("update completion event");
    assert!(manual);
    assert_eq!(outcome, UpdateCheckOutcome::Failed);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let reloaded = ConfigStore::load_or_recover(&config_path).unwrap().config;
    assert!(reloaded.system.last_update_check_unix_ms > 0);
    assert_eq!(
        reloaded.system.available_update_version.as_deref(),
        Some("999.0.0")
    );

    drop(worker);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn settings_save_after_update_check_preserves_last_check_timestamp() {
    use snapmob_core::config::{Config, ConfigStore};

    let unique = format!("snapmob-upd7-{}-{}", std::process::id(), now_unix_ms());
    let root = std::env::temp_dir().join(unique);
    let data_dir = root.join("data");
    let config_path = root.join("config.toml");
    std::fs::create_dir_all(&data_dir).expect("create temp data dir");
    let config = Config::default();
    ConfigStore::save_atomic(&config_path, &config).expect("save initial config");
    // Snapshot the config the way the UI layer holds it: timestamp still 0.
    let mut stale_ui_config = config.clone();
    stale_ui_config.history.max_items = 1234;

    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let (mut worker, cmd_rx) = build_temp_worker_state_inner(
        data_dir,
        config_path.clone(),
        config,
        &events_tx,
        &shutdown_rx,
        &shutdown_flag,
        Arc::new(FakeUpdateFetcher::none()),
    );

    worker.on_command(UiCommand::CheckForUpdates { manual: true });
    feed_next_finished(&mut worker, &cmd_rx);
    assert!(drain_update_completed(&events_rx).is_some());
    let checked_at = worker.config.system.last_update_check_unix_ms;
    assert!(checked_at > 0);

    worker.on_command(UiCommand::SetAutomaticUpdateChecks(false));

    // Any later Settings save carries the UI's stale full-config clone.
    worker.on_command(UiCommand::UpdateConfig(stale_ui_config));

    assert!(!worker.config.system.check_for_updates);
    assert_eq!(worker.config.system.last_update_check_unix_ms, checked_at);
    let reloaded = ConfigStore::load_or_recover(&config_path).unwrap().config;
    assert!(!reloaded.system.check_for_updates);
    assert_eq!(reloaded.history.max_items, 1234);
    assert_eq!(reloaded.system.last_update_check_unix_ms, checked_at);

    drop(worker);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn opting_out_cancels_an_automatic_check_without_publishing_its_release() {
    use snapmob_core::config::Config;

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

    let unique = format!(
        "snapmob-update-opt-out-{}-{}",
        std::process::id(),
        now_unix_ms()
    );
    let root = std::env::temp_dir().join(unique);
    let data_dir = root.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let (events_tx, events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let (mut worker, cmd_rx) = build_temp_worker_state_inner(
        data_dir,
        root.join("config.toml"),
        Config::default(),
        &events_tx,
        &shutdown_rx,
        &shutdown_flag,
        Arc::new(CompletesAfterCancellation),
    );

    worker.on_command(UiCommand::CheckForUpdates { manual: false });
    worker.on_command(UiCommand::SetAutomaticUpdateChecks(false));
    feed_next_finished(&mut worker, &cmd_rx);
    assert!(matches!(
        drain_update_completed(&events_rx),
        Some((false, UpdateCheckOutcome::Failed))
    ));
    assert!(worker.config.system.available_update_version.is_none());

    drop(worker);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn delete_all_clears_encrypted_icon_cache() {
    use snapmob_core::{
        config::Config,
        domain::RgbaImage,
        ports::{DeleteAllScope, IconCache},
    };

    let unique = format!(
        "snapmob-delete-all-icons-{}-{}",
        std::process::id(),
        now_unix_ms()
    );
    let root = std::env::temp_dir().join(unique);
    let data_dir = root.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let (events_tx, _events_rx) = bounded(64);
    let (_shutdown_tx, shutdown_rx) = bounded(1);
    let shutdown_flag = AtomicBool::new(false);
    let mut worker = build_temp_worker_state(
        data_dir.clone(),
        root.join("config.toml"),
        Config::default(),
        &events_tx,
        &shutdown_rx,
        &shutdown_flag,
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

    drop(worker);
    let _ = std::fs::remove_dir_all(&root);
}
