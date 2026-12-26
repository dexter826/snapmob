use std::{
    collections::{HashSet, VecDeque},
    hash::Hash,
    marker::PhantomData,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
};

use anyhow::{Context as _, Result};
use crossbeam_channel::{Receiver, Sender, bounded, select, select_biased, unbounded};
use snapmob_core::{
    domain::{HttpUrl, LinkPreviewScope, RgbaImage, classify_link_preview_scope},
    ports::{CachedLinkPage, LinkPreviewCache, LinkPreviewFetchError, LinkPreviewFetcher},
};
use snapmob_storage::DiskLinkPreviewCache;

use super::protocol::{LinkPreviewRender, UiEvent, emit_event};
use crate::render_image::rgba_to_render_image;

const MAX_ATTEMPTED_ENTRIES: usize = 512;
const FAVICON_QUEUE_CAPACITY: usize = 64;

enum ControlMsg<C = DiskLinkPreviewCache> {
    ResetAttempts,
    ClearCache,
    PauseForReopen {
        ack_tx: Sender<()>,
        resume_rx: Receiver<Option<Arc<C>>>,
    },
    Shutdown,
}

struct FaviconJob {
    host: String,
    epoch: u64,
}

struct PageJob {
    url: HttpUrl,
    host: String,
    epoch: u64,
}

struct BoundedSet<T> {
    set: HashSet<T>,
    order: VecDeque<T>,
    capacity: usize,
}

impl<T: Eq + Hash + Clone> BoundedSet<T> {
    fn new(capacity: usize) -> Self {
        Self {
            set: HashSet::new(),
            order: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    fn insert(&mut self, value: T) -> bool {
        if self.set.contains(&value) {
            return false;
        }
        if self.set.len() >= self.capacity
            && let Some(oldest) = self.order.pop_front()
        {
            self.set.remove(&oldest);
        }
        self.order.push_back(value.clone());
        self.set.insert(value);
        true
    }

    fn clear(&mut self) {
        self.set.clear();
        self.order.clear();
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.set.is_empty()
    }
}

struct EpochCancel {
    epoch: u64,
    tx: smol::channel::Sender<()>,
    rx: smol::channel::Receiver<()>,
}

impl EpochCancel {
    fn new(epoch: u64) -> Self {
        let (tx, rx) = smol::channel::bounded(1);
        Self { epoch, tx, rx }
    }
}

/// RAII guard holding the link-preview worker paused with zero active cache I/O
/// while storage is reopened or recovered. Dropping without calling
/// [`Self::replace_and_resume`] resumes the worker with its previous cache handle.
pub(super) struct ReopenGuard<'a> {
    resume_tx: Option<Sender<Option<Arc<DiskLinkPreviewCache>>>>,
    _worker: PhantomData<&'a LinkPreviewWorker>,
}

impl ReopenGuard<'_> {
    pub(super) fn replace_and_resume(mut self, cache: Arc<DiskLinkPreviewCache>) {
        if let Some(tx) = self.resume_tx.take() {
            let _ = tx.send(Some(cache));
        }
    }
}

impl Drop for ReopenGuard<'_> {
    fn drop(&mut self) {
        if let Some(tx) = self.resume_tx.take() {
            let _ = tx.send(None);
        }
    }
}

/// Dedicated background worker (`"snapmob-link-preview"`) for bounded HTTPS favicon and
/// Open Graph preview fetching so network I/O never blocks `"snapmob-worker"` or GPUI.
pub(super) struct LinkPreviewWorker {
    control_tx: Sender<ControlMsg>,
    page_slot: Arc<Mutex<Option<PageJob>>>,
    page_notify_tx: Sender<()>,
    favicon_tx: Sender<FaviconJob>,
    enabled: Arc<AtomicBool>,
    shutting_down: Arc<AtomicBool>,
    media_epoch: Arc<AtomicU64>,
    epoch_cancel: Arc<Mutex<EpochCancel>>,
    shutdown_rx: Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

impl LinkPreviewWorker {
    pub(super) fn start(
        cache: Arc<DiskLinkPreviewCache>,
        fetcher: Arc<dyn LinkPreviewFetcher>,
        initial_enabled: bool,
        events_tx: Sender<UiEvent>,
        shutdown_rx: Receiver<()>,
        shutdown_flag: Arc<AtomicBool>,
    ) -> Result<Self> {
        let (control_tx, control_rx) = unbounded();
        let (page_notify_tx, page_notify_rx) = bounded(1);
        let (favicon_tx, favicon_rx) = bounded(FAVICON_QUEUE_CAPACITY);
        let page_slot = Arc::new(Mutex::new(None));
        let enabled = Arc::new(AtomicBool::new(initial_enabled));
        let shutting_down = Arc::new(AtomicBool::new(false));
        let media_epoch = Arc::new(AtomicU64::new(0));
        let epoch_cancel = Arc::new(Mutex::new(EpochCancel::new(0)));

        let worker_slot = Arc::clone(&page_slot);
        let worker_enabled = Arc::clone(&enabled);
        let worker_shutting_down = Arc::clone(&shutting_down);
        let worker_epoch = Arc::clone(&media_epoch);
        let worker_epoch_cancel = Arc::clone(&epoch_cancel);
        let worker_shutdown_rx = shutdown_rx.clone();

        let thread = thread::Builder::new()
            .name("snapmob-link-preview".into())
            .spawn(move || {
                let state = LinkWorkerState {
                    cache,
                    fetcher: fetcher.as_ref(),
                    enabled: &worker_enabled,
                    shutting_down: &worker_shutting_down,
                    media_epoch: &worker_epoch,
                    epoch_cancel: &worker_epoch_cancel,
                    control_rx: &control_rx,
                    page_slot: &worker_slot,
                    page_notify_rx: &page_notify_rx,
                    favicon_rx: &favicon_rx,
                    pending_favicons: VecDeque::new(),
                    events_tx: &events_tx,
                    shutdown_rx: &worker_shutdown_rx,
                    shutdown_flag: &shutdown_flag,
                    attempted_hosts: BoundedSet::new(MAX_ATTEMPTED_ENTRIES),
                    attempted_urls: BoundedSet::new(MAX_ATTEMPTED_ENTRIES),
                };
                state.run();
            })
            .context("could not spawn snapmob-link-preview thread")?;

        Ok(Self {
            control_tx,
            page_slot,
            page_notify_tx,
            favicon_tx,
            enabled,
            shutting_down,
            media_epoch,
            epoch_cancel,
            shutdown_rx,
            thread: Some(thread),
        })
    }

    pub(super) fn media_epoch(&self) -> u64 {
        self.media_epoch.load(Ordering::Acquire)
    }

    pub(super) fn request_favicon(&self, host: String) {
        if !self.enabled.load(Ordering::Acquire) || self.shutting_down.load(Ordering::Acquire) {
            return;
        }
        let epoch = self.media_epoch.load(Ordering::Acquire);
        let _ = self.favicon_tx.try_send(FaviconJob { host, epoch });
    }

    fn set_page_slot(&self, job: Option<PageJob>) {
        *self
            .page_slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = job;
    }

    fn advance_epoch_cancel(&self) {
        let mut guard = self
            .epoch_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.tx.close();
        let next_epoch = guard.epoch.wrapping_add(1);
        self.media_epoch.store(next_epoch, Ordering::Release);
        if self.shutting_down.load(Ordering::Acquire) {
            guard.epoch = next_epoch;
        } else {
            *guard = EpochCancel::new(next_epoch);
        }
    }

    pub(super) fn request_page(&self, url: HttpUrl, host: String) {
        if !self.enabled.load(Ordering::Acquire) || self.shutting_down.load(Ordering::Acquire) {
            return;
        }
        let epoch = self.media_epoch.load(Ordering::Acquire);
        self.set_page_slot(Some(PageJob { url, host, epoch }));
        let _ = self.page_notify_tx.try_send(());
    }

    pub(super) fn set_enabled(&self, enabled: bool) {
        let prev = self.enabled.swap(enabled, Ordering::AcqRel);
        if prev && !enabled {
            self.advance_epoch_cancel();
            self.set_page_slot(None);
        } else if !prev && enabled {
            let _ = self.control_tx.send(ControlMsg::ResetAttempts);
        }
    }

    pub(super) fn clear_cache(&self) {
        self.advance_epoch_cancel();
        self.set_page_slot(None);
        let _ = self.control_tx.send(ControlMsg::ClearCache);
    }

    /// Synchronously cancel in-flight fetches and pause the worker until the returned
    /// [`ReopenGuard`] replaces the cache or is dropped.
    pub(super) fn pause_for_reopen(&self) -> ReopenGuard<'_> {
        self.advance_epoch_cancel();
        self.set_page_slot(None);
        if self.shutting_down.load(Ordering::Acquire) {
            return ReopenGuard {
                resume_tx: None,
                _worker: PhantomData,
            };
        }
        let (ack_tx, ack_rx) = bounded(1);
        let (resume_tx, resume_rx) = bounded(1);
        if self
            .control_tx
            .send(ControlMsg::PauseForReopen { ack_tx, resume_rx })
            .is_err()
        {
            return ReopenGuard {
                resume_tx: None,
                _worker: PhantomData,
            };
        }
        select! {
            recv(ack_rx) -> _ => {}
            recv(self.shutdown_rx) -> _ => {}
        }
        ReopenGuard {
            resume_tx: Some(resume_tx),
            _worker: PhantomData,
        }
    }

    pub(super) fn begin_shutdown(&self) {
        self.shutting_down.store(true, Ordering::Release);
        self.enabled.store(false, Ordering::Release);
        self.epoch_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .tx
            .close();
        self.set_page_slot(None);
        let _ = self.control_tx.send(ControlMsg::Shutdown);
    }

    pub(super) fn shutdown(&mut self) {
        self.begin_shutdown();
        if let Some(handle) = self.thread.take()
            && let Err(panic_payload) = handle.join()
        {
            tracing::error!(
                "snapmob-link-preview thread panicked during shutdown: {panic_payload:?}"
            );
        }
    }
}

impl Drop for LinkPreviewWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct LinkWorkerState<'a, C: LinkPreviewCache = DiskLinkPreviewCache> {
    cache: Arc<C>,
    fetcher: &'a dyn LinkPreviewFetcher,
    enabled: &'a AtomicBool,
    shutting_down: &'a AtomicBool,
    media_epoch: &'a AtomicU64,
    epoch_cancel: &'a Mutex<EpochCancel>,
    control_rx: &'a Receiver<ControlMsg<C>>,
    page_slot: &'a Mutex<Option<PageJob>>,
    page_notify_rx: &'a Receiver<()>,
    favicon_rx: &'a Receiver<FaviconJob>,
    pending_favicons: VecDeque<FaviconJob>,
    events_tx: &'a Sender<UiEvent>,
    shutdown_rx: &'a Receiver<()>,
    shutdown_flag: &'a AtomicBool,
    attempted_hosts: BoundedSet<String>,
    attempted_urls: BoundedSet<String>,
}

impl<C: LinkPreviewCache> LinkWorkerState<'_, C> {
    fn is_cancelled(&self) -> bool {
        self.shutting_down.load(Ordering::Acquire) || self.shutdown_flag.load(Ordering::Acquire)
    }

    fn still_valid(&self, job_epoch: u64) -> bool {
        !self.is_cancelled()
            && self.enabled.load(Ordering::Acquire)
            && self.media_epoch.load(Ordering::Acquire) == job_epoch
    }

    fn cancel_receiver_for_epoch(&self, job_epoch: u64) -> Option<smol::channel::Receiver<()>> {
        if self.is_cancelled() || !self.enabled.load(Ordering::Acquire) {
            return None;
        }
        let guard = self
            .epoch_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if guard.epoch != job_epoch || guard.rx.is_closed() {
            return None;
        }
        Some(guard.rx.clone())
    }

    fn emit(&self, event: UiEvent) {
        if self.is_cancelled() {
            return;
        }
        emit_event(self.events_tx, self.shutdown_rx, self.shutdown_flag, event);
    }

    fn take_pending_page(&self) -> Option<PageJob> {
        let _ = self.page_notify_rx.try_recv();
        self.page_slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    fn drain_stale_favicons(&mut self) {
        let current_epoch = self.media_epoch.load(Ordering::Acquire);
        self.pending_favicons
            .retain(|job| job.epoch >= current_epoch);
        while let Ok(job) = self.favicon_rx.try_recv() {
            if job.epoch >= current_epoch {
                self.pending_favicons.push_back(job);
            }
        }
    }

    fn handle_control(&mut self, msg: ControlMsg<C>) -> bool {
        match msg {
            ControlMsg::ResetAttempts => {
                self.attempted_hosts.clear();
                self.attempted_urls.clear();
                self.drain_stale_favicons();
                true
            }
            ControlMsg::ClearCache => {
                if let Err(err) = self.cache.clear() {
                    tracing::debug!(error = %err, "failed to clear link preview cache");
                }
                self.attempted_hosts.clear();
                self.attempted_urls.clear();
                self.drain_stale_favicons();
                true
            }
            ControlMsg::PauseForReopen { ack_tx, resume_rx } => {
                let _ = ack_tx.send(());
                select! {
                    recv(resume_rx) -> msg => {
                        if let Ok(Some(next_cache)) = msg {
                            self.cache = next_cache;
                            self.attempted_hosts.clear();
                            self.attempted_urls.clear();
                        }
                        self.drain_stale_favicons();
                        true
                    }
                    recv(self.shutdown_rx) -> _ => false,
                }
            }
            ControlMsg::Shutdown => false,
        }
    }

    fn emit_favicon(&self, host: String, favicon: &RgbaImage, epoch: u64) {
        if self.still_valid(epoch)
            && let Some(image) = rgba_to_render_image(favicon)
        {
            self.emit(UiEvent::FaviconLoaded { host, image, epoch });
        }
    }

    fn cache_and_emit_favicon(&self, host: String, favicon: &RgbaImage, epoch: u64) {
        if !self.still_valid(epoch) {
            return;
        }
        if let Err(err) = self.cache.write_favicon(&host, favicon) {
            tracing::debug!(error = %err, "favicon cache write failed");
        }
        self.emit_favicon(host, favicon, epoch);
    }

    fn handle_fetch_favicon(&mut self, job: FaviconJob) {
        if !self.still_valid(job.epoch) {
            return;
        }

        // Check disk cache BEFORE `attempted_hosts` so evicted UI entries always restore offline.
        match self.cache.read_favicon(&job.host) {
            Ok(Some(favicon)) => {
                self.emit_favicon(job.host, &favicon, job.epoch);
                return;
            }
            Ok(None) => {}
            Err(err) => tracing::debug!(error = %err, "favicon cache read failed"),
        }

        if !self.attempted_hosts.insert(job.host.clone()) {
            return;
        }
        let Some(url) = favicon_url_for_host(&job.host) else {
            return;
        };
        if classify_link_preview_scope(&url) == LinkPreviewScope::Blocked {
            return;
        }

        let Some(cancel_rx) = self.cancel_receiver_for_epoch(job.epoch) else {
            return;
        };
        let data = match self
            .fetcher
            .fetch(&url, LinkPreviewScope::HostFaviconOnly, &cancel_rx)
        {
            Ok(data) => data,
            Err(LinkPreviewFetchError::Cancelled) => return,
            Err(err) => {
                tracing::debug!(error = %err, "favicon fetch skipped/failed");
                return;
            }
        };
        if !self.still_valid(job.epoch) {
            return;
        }
        if let Some(favicon) = data.favicon {
            self.cache_and_emit_favicon(job.host, &favicon, job.epoch);
        }
    }

    fn handle_fetch_page(&mut self, job: PageJob) {
        if !self.still_valid(job.epoch) {
            return;
        }
        match classify_link_preview_scope(&job.url) {
            LinkPreviewScope::Blocked => return,
            LinkPreviewScope::HostFaviconOnly => {
                self.handle_fetch_favicon(FaviconJob {
                    host: job.host,
                    epoch: job.epoch,
                });
                return;
            }
            LinkPreviewScope::FullPage => {}
        }
        let url_key = job.url.as_str().to_owned();
        if self.try_serve_cached_page(&url_key, &job.host, job.epoch) {
            return;
        }
        if !self.attempted_urls.insert(url_key.clone()) {
            return;
        }
        self.fetch_and_cache_page(&job.url, url_key, job.host, job.epoch);
    }

    fn try_serve_cached_page(&self, url_key: &str, host: &str, epoch: u64) -> bool {
        let cached = match self.cache.read_page(url_key) {
            Ok(Some(cached)) => cached,
            Ok(None) => return false,
            Err(err) => {
                tracing::debug!(error = %err, "link page cache read failed");
                return false;
            }
        };
        if !self.still_valid(epoch) {
            return true;
        }
        let preview = LinkPreviewRender {
            title: cached.title.clone(),
            og_image: cached.og_image.as_ref().and_then(rgba_to_render_image),
        };
        self.emit(UiEvent::LinkPreviewLoaded {
            url: url_key.to_owned(),
            preview,
            epoch,
        });
        if let Ok(Some(favicon)) = self.cache.read_favicon(host) {
            self.emit_favicon(host.to_owned(), &favicon, epoch);
        }
        true
    }

    fn fetch_and_cache_page(&mut self, url: &HttpUrl, url_key: String, host: String, epoch: u64) {
        let Some(cancel_rx) = self.cancel_receiver_for_epoch(epoch) else {
            return;
        };
        let data = match self
            .fetcher
            .fetch(url, LinkPreviewScope::FullPage, &cancel_rx)
        {
            Ok(data) => data,
            Err(LinkPreviewFetchError::Cancelled) => return,
            Err(err) => {
                tracing::debug!(error = %err, "link preview fetch skipped/failed");
                return;
            }
        };
        if !self.still_valid(epoch) {
            return;
        }
        if let Some(favicon) = data.favicon {
            self.attempted_hosts.insert(host.clone());
            self.cache_and_emit_favicon(host, &favicon, epoch);
        }
        if data.title.is_none() && data.description.is_none() && data.og_image.is_none() {
            return;
        }
        let og_image = data.og_image.as_ref().and_then(rgba_to_render_image);
        let cached = CachedLinkPage {
            title: data.title,
            description: data.description,
            og_image: data.og_image,
        };
        if !self.still_valid(epoch) {
            return;
        }
        if let Err(err) = self.cache.write_page(&url_key, &cached) {
            tracing::debug!(error = %err, "link page cache write failed");
        }
        if self.still_valid(epoch) {
            let preview = LinkPreviewRender {
                title: cached.title,
                og_image,
            };
            self.emit(UiEvent::LinkPreviewLoaded {
                url: url_key,
                preview,
                epoch,
            });
        }
    }

    fn run(mut self) {
        while !self.is_cancelled() {
            if let Ok(ctrl) = self.control_rx.try_recv() {
                if !self.handle_control(ctrl) {
                    break;
                }
                continue;
            }
            if let Some(job) = self.take_pending_page() {
                self.handle_fetch_page(job);
                continue;
            }
            if let Some(job) = self.pending_favicons.pop_front() {
                self.handle_fetch_favicon(job);
                continue;
            }
            if let Ok(job) = self.favicon_rx.try_recv() {
                self.handle_fetch_favicon(job);
                continue;
            }
            select_biased! {
                recv(self.shutdown_rx) -> _ => break,
                recv(self.control_rx) -> msg => if !msg.is_ok_and(|c| self.handle_control(c)) { break; },
                recv(self.page_notify_rx) -> msg => match msg {
                    Ok(()) => if let Some(job) = self.take_pending_page() { self.handle_fetch_page(job); },
                    Err(_) => break,
                },
                recv(self.favicon_rx) -> msg => match msg {
                    Ok(job) => self.handle_fetch_favicon(job),
                    Err(_) => break,
                },
            }
        }
    }
}

fn favicon_url_for_host(host: &str) -> Option<HttpUrl> {
    if host.is_empty()
        || host
            .bytes()
            .any(|b| b.is_ascii_whitespace() || matches!(b, b'/' | b'\\' | b'?' | b'#' | b'@'))
    {
        return None;
    }
    HttpUrl::parse(&format!("https://{host}/favicon.ico")).ok()
}

#[cfg(test)]
mod tests {
    use std::{
        collections::{HashMap, VecDeque},
        fmt,
        path::Path,
        sync::{
            Arc, Condvar, Mutex,
            atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        },
        time::{Duration, Instant},
    };

    use crossbeam_channel::{bounded, unbounded};
    use snapmob_core::{
        domain::{HttpUrl, LinkPreviewData, LinkPreviewScope, RgbaImage},
        ports::{
            CachedLinkPage, LinkPreviewCache, LinkPreviewFetchError, LinkPreviewFetcher,
            SecretStore, SecretStoreError, Zeroizing,
        },
    };
    use snapmob_storage::{CryptoBox, DiskLinkPreviewCache};
    use tempfile::TempDir;

    use super::{
        BoundedSet, ControlMsg, EpochCancel, FAVICON_QUEUE_CAPACITY, FaviconJob, LinkPreviewWorker,
        LinkWorkerState, PageJob,
    };
    use crate::coordinator::UiEvent;

    struct TestSecretStore;

    impl SecretStore for TestSecretStore {
        fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, SecretStoreError> {
            Ok(plaintext.iter().map(|b| b ^ 0x5a).collect())
        }

        fn unprotect(&self, protected: &[u8]) -> Result<Zeroizing<Vec<u8>>, SecretStoreError> {
            Ok(Zeroizing::new(protected.iter().map(|b| b ^ 0x5a).collect()))
        }
    }

    fn make_test_cache(root: &Path) -> (Arc<CryptoBox>, Arc<DiskLinkPreviewCache>) {
        let crypto = Arc::new(
            CryptoBox::open_or_init(&root.join("master.key"), &TestSecretStore)
                .expect("init test crypto"),
        );
        let cache = Arc::new(DiskLinkPreviewCache::new(
            root.join("link_previews"),
            Arc::clone(&crypto),
        ));
        (crypto, cache)
    }

    struct MockFetcher {
        calls: AtomicUsize,
        fail_hosts: Vec<String>,
        favicon: RgbaImage,
        og_image: RgbaImage,
    }

    impl MockFetcher {
        fn new() -> Self {
            Self {
                calls: AtomicUsize::new(0),
                fail_hosts: Vec::new(),
                favicon: RgbaImage::new(32, 32, vec![120; 32 * 32 * 4]).expect("32x32"),
                og_image: RgbaImage::new(16, 16, vec![200; 16 * 16 * 4]).expect("16x16"),
            }
        }
    }

    impl LinkPreviewFetcher for MockFetcher {
        fn fetch(
            &self,
            url: &HttpUrl,
            scope: LinkPreviewScope,
            cancel: &smol::channel::Receiver<()>,
        ) -> Result<LinkPreviewData, LinkPreviewFetchError> {
            if cancel.is_closed() {
                return Err(LinkPreviewFetchError::Cancelled);
            }
            self.calls.fetch_add(1, Ordering::AcqRel);
            let host = snapmob_core::domain::extract_host_lowercase(url).unwrap_or_default();
            if self.fail_hosts.iter().any(|h| h == &host) {
                return Err(LinkPreviewFetchError::Transient);
            }
            match scope {
                LinkPreviewScope::Blocked => Err(LinkPreviewFetchError::Blocked),
                LinkPreviewScope::HostFaviconOnly => Ok(LinkPreviewData {
                    host,
                    title: None,
                    description: None,
                    og_image: None,
                    favicon: Some(self.favicon.clone()),
                }),
                LinkPreviewScope::FullPage => Ok(LinkPreviewData {
                    host,
                    title: Some(format!("Title for {}", url.as_str())),
                    description: Some("Example Description".to_owned()),
                    og_image: Some(self.og_image.clone()),
                    favicon: Some(self.favicon.clone()),
                }),
            }
        }
    }

    struct BlockingFetcher {
        started: (Mutex<bool>, Condvar),
        release_tx: Mutex<Option<smol::channel::Sender<()>>>,
        release_rx: smol::channel::Receiver<()>,
        cancelled_calls: AtomicUsize,
        order_log: Mutex<Vec<String>>,
        favicon: RgbaImage,
    }

    impl BlockingFetcher {
        fn new() -> Self {
            let (release_tx, release_rx) = smol::channel::bounded(1);
            Self {
                started: (Mutex::new(false), Condvar::new()),
                release_tx: Mutex::new(Some(release_tx)),
                release_rx,
                cancelled_calls: AtomicUsize::new(0),
                order_log: Mutex::new(Vec::new()),
                favicon: RgbaImage::new(16, 16, vec![90; 16 * 16 * 4]).expect("16x16"),
            }
        }

        fn wait_until_started(&self) {
            let (lock, cvar) = &self.started;
            let mut guard = lock.lock().expect("started lock");
            while !*guard {
                guard = cvar.wait(guard).expect("started wait");
            }
        }

        fn release(&self) {
            if let Some(tx) = self.release_tx.lock().expect("release lock").take() {
                tx.close();
            }
        }
    }

    impl LinkPreviewFetcher for BlockingFetcher {
        fn fetch(
            &self,
            url: &HttpUrl,
            scope: LinkPreviewScope,
            cancel: &smol::channel::Receiver<()>,
        ) -> Result<LinkPreviewData, LinkPreviewFetchError> {
            let label = match scope {
                LinkPreviewScope::FullPage => format!("page:{}", url.as_str()),
                LinkPreviewScope::HostFaviconOnly => format!("fav:{}", url.as_str()),
                LinkPreviewScope::Blocked => return Err(LinkPreviewFetchError::Blocked),
            };
            let is_first = {
                let mut log = self.order_log.lock().expect("log lock");
                let first = log.is_empty();
                log.push(label);
                first
            };
            if is_first {
                let (slock, scvar) = &self.started;
                *slock.lock().expect("started lock") = true;
                scvar.notify_all();

                let cancelled = smol::block_on(smol::future::or(
                    async {
                        let _ = cancel.recv().await;
                        true
                    },
                    async {
                        let _ = self.release_rx.recv().await;
                        false
                    },
                ));
                if cancelled || cancel.is_closed() {
                    self.cancelled_calls.fetch_add(1, Ordering::AcqRel);
                    return Err(LinkPreviewFetchError::Cancelled);
                }
            }
            Ok(LinkPreviewData {
                host: snapmob_core::domain::extract_host_lowercase(url).unwrap_or_default(),
                title: Some("Loaded".to_owned()),
                description: None,
                og_image: None,
                favicon: Some(self.favicon.clone()),
            })
        }
    }

    #[test]
    fn test_bounded_set_caps_entries_fifo() {
        let mut set = BoundedSet::new(3);
        assert!(set.insert("a".to_owned()));
        assert!(set.insert("b".to_owned()));
        assert!(set.insert("c".to_owned()));
        assert!(!set.insert("a".to_owned()));
        // Evicts "a" on 4th distinct insert.
        assert!(set.insert("d".to_owned()));
        assert!(set.insert("a".to_owned()));
    }

    #[test]
    fn test_link_worker_disk_cache_first_dedup_toggle_and_clear() {
        let temp_dir = TempDir::new().expect("temp dir");
        let (_crypto, cache) = make_test_cache(temp_dir.path());
        let mut mock = MockFetcher::new();
        mock.fail_hosts.push("missing.example".to_owned());
        let fetcher = Arc::new(mock);
        let fetcher_dyn: Arc<dyn LinkPreviewFetcher> = fetcher.clone();
        let (events_tx, events_rx) = bounded(16);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let shutdown_flag = Arc::new(AtomicBool::new(false));

        let mut worker = LinkPreviewWorker::start(
            cache,
            fetcher_dyn,
            false,
            events_tx,
            shutdown_rx,
            shutdown_flag,
        )
        .expect("start link worker");

        let public_url = HttpUrl::parse("https://example.com/docs").expect("public url");
        // Disabled initially -> no fetches.
        worker.request_page(public_url.clone(), "example.com".to_owned());
        assert!(events_rx.recv_timeout(Duration::from_millis(80)).is_err());
        assert_eq!(fetcher.calls.load(Ordering::Acquire), 0);

        // Toggle on -> fetches page + favicon once.
        worker.set_enabled(true);
        worker.request_page(public_url.clone(), "example.com".to_owned());
        let first = events_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("first event");
        let second = events_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("second event");
        assert!(
            matches!(first, UiEvent::FaviconLoaded { ref host, epoch: 0, .. } if host == "example.com")
        );
        assert!(matches!(
            second,
            UiEvent::LinkPreviewLoaded { ref url, ref preview, epoch: 0 }
                if url == "https://example.com/docs"
                    && preview.title.as_deref() == Some("Title for https://example.com/docs")
                    && preview.og_image.is_some()
        ));
        assert_eq!(fetcher.calls.load(Ordering::Acquire), 1);

        // R2-C2: Re-requesting an already-cached host/page restores from DiskLinkPreviewCache
        // WITHOUT toggling or hitting the network again!
        worker.request_favicon("example.com".to_owned());
        let restored_fav = events_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("restored favicon from disk");
        assert!(
            matches!(restored_fav, UiEvent::FaviconLoaded { ref host, .. } if host == "example.com")
        );
        assert_eq!(fetcher.calls.load(Ordering::Acquire), 1);

        // Failed network lookup is deduplicated (only 1 network call across 2 requests).
        worker.request_favicon("missing.example".to_owned());
        worker.request_favicon("missing.example".to_owned());
        assert!(events_rx.recv_timeout(Duration::from_millis(80)).is_err());
        assert_eq!(fetcher.calls.load(Ordering::Acquire), 2);

        // Clear cache bumps epoch, wipes disk cache & attempts -> next request refetches.
        worker.clear_cache();
        assert_eq!(worker.media_epoch(), 1);
        worker.request_favicon("example.com".to_owned());
        let refetched = events_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("refetched favicon");
        assert!(matches!(refetched, UiEvent::FaviconLoaded { epoch: 1, .. }));
        assert_eq!(fetcher.calls.load(Ordering::Acquire), 3);

        worker.shutdown();
    }

    #[test]
    fn test_link_worker_prioritizes_latest_page_over_queued_favicons() {
        let temp_dir = TempDir::new().expect("temp dir");
        let (_crypto, cache) = make_test_cache(temp_dir.path());
        let fetcher = Arc::new(BlockingFetcher::new());
        let fetcher_dyn: Arc<dyn LinkPreviewFetcher> = fetcher.clone();
        let (events_tx, events_rx) = bounded(32);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let shutdown_flag = Arc::new(AtomicBool::new(false));

        let mut worker = LinkPreviewWorker::start(
            cache,
            fetcher_dyn,
            true,
            events_tx,
            shutdown_rx,
            shutdown_flag,
        )
        .expect("start link worker");

        // Block worker on first favicon fetch.
        worker.request_favicon("first.example".to_owned());
        fetcher.wait_until_started();

        // Enqueue bulk favicons AND two page requests (second page must overwrite first).
        worker.request_favicon("bulk1.example".to_owned());
        worker.request_favicon("bulk2.example".to_owned());
        worker.request_page(
            HttpUrl::parse("https://stale.example/a").expect("url"),
            "stale.example".to_owned(),
        );
        worker.request_page(
            HttpUrl::parse("https://latest.example/b").expect("url"),
            "latest.example".to_owned(),
        );

        fetcher.release();
        // Wait for all 4 jobs (first fav + latest page + 2 bulk favs) to complete.
        let deadline = Instant::now() + Duration::from_secs(3);
        while fetcher.order_log.lock().expect("log").len() < 4 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        while events_rx.try_recv().is_ok() {}

        let log = fetcher.order_log.lock().expect("log").clone();
        assert_eq!(log.len(), 4);
        assert_eq!(log[0], "fav:https://first.example/favicon.ico");
        assert_eq!(
            log[1], "page:https://latest.example/b",
            "interactive latest page must preempt bulk favicons and overwrite stale page"
        );

        worker.shutdown();
    }

    #[test]
    fn test_link_worker_epoch_prevents_stale_disk_write_and_instant_shutdown() {
        let temp_dir = TempDir::new().expect("temp dir");
        let (crypto, cache) = make_test_cache(temp_dir.path());
        let fetcher = Arc::new(BlockingFetcher::new());
        let fetcher_dyn: Arc<dyn LinkPreviewFetcher> = fetcher.clone();
        let (events_tx, events_rx) = bounded(16);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let shutdown_flag = Arc::new(AtomicBool::new(false));

        let mut worker = LinkPreviewWorker::start(
            cache,
            fetcher_dyn,
            true,
            events_tx,
            shutdown_rx,
            shutdown_flag,
        )
        .expect("start link worker");

        worker.request_favicon("inflight.example".to_owned());
        fetcher.wait_until_started();

        // Disabling mid-flight bumps epoch and closes the epoch cancel channel -> must neither write disk cache nor emit.
        worker.set_enabled(false);
        assert_eq!(worker.media_epoch(), 1);
        let cancel_deadline = Instant::now() + Duration::from_secs(1);
        while fetcher.cancelled_calls.load(Ordering::Acquire) == 0
            && Instant::now() < cancel_deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(fetcher.cancelled_calls.load(Ordering::Acquire) >= 1);
        assert!(events_rx.recv_timeout(Duration::from_millis(100)).is_err());
        let disk = DiskLinkPreviewCache::new(temp_dir.path().join("link_previews"), crypto);
        assert!(
            disk.read_favicon("inflight.example")
                .expect("read cache")
                .is_none(),
            "stale fetch after disable must not pollute disk cache"
        );

        // Instant hang-free shutdown while another fetch is blocked.
        let started = Instant::now();
        worker.shutdown();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "shutdown must complete immediately"
        );
    }

    #[test]
    fn test_link_worker_pause_for_reopen_quiesces_resumes_and_swaps_cache() {
        let temp_dir = TempDir::new().expect("temp dir");
        let root = temp_dir.path();
        let (_crypto1, cache1) = make_test_cache(&root.join("store1"));
        let (_crypto2, cache2) = make_test_cache(&root.join("store2"));

        // Part A: Synchronously quiesce an in-flight blocking fetch, then drop guard without replacing.
        let blocking = Arc::new(BlockingFetcher::new());
        let blocking_dyn: Arc<dyn LinkPreviewFetcher> = blocking.clone();
        let (events_tx, events_rx) = bounded(16);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let mut blocking_worker = LinkPreviewWorker::start(
            Arc::clone(&cache1),
            blocking_dyn,
            true,
            events_tx,
            shutdown_rx,
            shutdown_flag,
        )
        .expect("start blocking worker");

        blocking_worker.request_favicon("inflight-reopen.example".to_owned());
        blocking.wait_until_started();
        let guard = blocking_worker.pause_for_reopen();
        // Returning from pause_for_reopen guarantees the in-flight fetch was already cancelled and exited.
        assert!(blocking.cancelled_calls.load(Ordering::Acquire) >= 1);
        assert_eq!(blocking_worker.media_epoch(), 1);
        // Dropping guard without replace_and_resume resumes cleanly without hanging.
        drop(guard);
        blocking_worker.request_favicon("after-drop.example".to_owned());
        let resumed_event = events_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker must resume after ReopenGuard drop");
        assert!(
            matches!(resumed_event, UiEvent::FaviconLoaded { ref host, epoch: 1, .. } if host == "after-drop.example")
        );
        blocking_worker.shutdown();

        // Part B: pause_for_reopen + replace_and_resume swaps to new encrypted cache & clears attempts.
        let fetcher = Arc::new(MockFetcher::new());
        let fetcher_dyn: Arc<dyn LinkPreviewFetcher> = fetcher.clone();
        let (events_tx, events_rx) = bounded(16);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let mut worker = LinkPreviewWorker::start(
            cache1,
            fetcher_dyn,
            true,
            events_tx,
            shutdown_rx,
            shutdown_flag,
        )
        .expect("start mock worker");

        worker.request_favicon("example.com".to_owned());
        let first = events_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("first favicon");
        assert!(matches!(first, UiEvent::FaviconLoaded { epoch: 0, .. }));
        assert_eq!(fetcher.calls.load(Ordering::Acquire), 1);

        let guard = worker.pause_for_reopen();
        assert_eq!(worker.media_epoch(), 1);
        guard.replace_and_resume(Arc::clone(&cache2));

        worker.request_favicon("example.com".to_owned());
        let second = events_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("second favicon");
        assert!(matches!(second, UiEvent::FaviconLoaded { epoch: 1, .. }));
        assert_eq!(fetcher.calls.load(Ordering::Acquire), 2);
        assert!(
            cache2
                .read_favicon("example.com")
                .expect("read new cache")
                .is_some()
        );

        worker.shutdown();
    }

    #[derive(Debug)]
    struct SpyCacheError;

    impl fmt::Display for SpyCacheError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("spy cache error")
        }
    }

    impl std::error::Error for SpyCacheError {}

    #[derive(Default)]
    struct SpyLinkPreviewCache {
        favicons: Mutex<HashMap<String, RgbaImage>>,
        read_page_calls: AtomicUsize,
        write_page_calls: AtomicUsize,
    }

    impl LinkPreviewCache for SpyLinkPreviewCache {
        type Error = SpyCacheError;

        fn read_favicon(&self, host: &str) -> Result<Option<RgbaImage>, Self::Error> {
            Ok(self.favicons.lock().expect("lock").get(host).cloned())
        }

        fn write_favicon(&self, host: &str, icon: &RgbaImage) -> Result<(), Self::Error> {
            self.favicons
                .lock()
                .expect("lock")
                .insert(host.to_owned(), icon.clone());
            Ok(())
        }

        fn read_page(&self, _url: &str) -> Result<Option<Arc<CachedLinkPage>>, Self::Error> {
            self.read_page_calls.fetch_add(1, Ordering::AcqRel);
            Ok(None)
        }

        fn write_page(&self, _url: &str, _page: &CachedLinkPage) -> Result<(), Self::Error> {
            self.write_page_calls.fetch_add(1, Ordering::AcqRel);
            Ok(())
        }

        fn clear(&self) -> Result<(), Self::Error> {
            self.favicons.lock().expect("lock").clear();
            Ok(())
        }
    }

    struct ScopeRecordingFetcher {
        recorded: Mutex<Vec<(String, LinkPreviewScope)>>,
        favicon: RgbaImage,
    }

    impl ScopeRecordingFetcher {
        fn new() -> Self {
            Self {
                recorded: Mutex::new(Vec::new()),
                favicon: RgbaImage::new(32, 32, vec![120; 32 * 32 * 4]).expect("32x32"),
            }
        }
    }

    impl LinkPreviewFetcher for ScopeRecordingFetcher {
        fn fetch(
            &self,
            url: &HttpUrl,
            scope: LinkPreviewScope,
            _cancel: &smol::channel::Receiver<()>,
        ) -> Result<LinkPreviewData, LinkPreviewFetchError> {
            self.recorded
                .lock()
                .expect("lock")
                .push((url.as_str().to_owned(), scope));
            Ok(LinkPreviewData {
                host: snapmob_core::domain::extract_host_lowercase(url).unwrap_or_default(),
                title: None,
                description: None,
                og_image: None,
                favicon: Some(self.favicon.clone()),
            })
        }
    }

    #[test]
    fn test_host_favicon_only_never_reads_page_cache_or_records_sensitive_url() {
        let cache = Arc::new(SpyLinkPreviewCache::default());
        let fetcher = ScopeRecordingFetcher::new();
        let enabled = AtomicBool::new(true);
        let shutting_down = AtomicBool::new(false);
        let media_epoch = AtomicU64::new(0);
        let epoch_cancel = Mutex::new(EpochCancel::new(0));
        let (_control_tx, control_rx) = unbounded::<ControlMsg<SpyLinkPreviewCache>>();
        let page_slot = Mutex::new(None);
        let (_page_notify_tx, page_notify_rx) = bounded(1);
        let (_favicon_tx, favicon_rx) = bounded(FAVICON_QUEUE_CAPACITY);
        let (events_tx, events_rx) = bounded(16);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let shutdown_flag = AtomicBool::new(false);

        let mut state = LinkWorkerState {
            cache: Arc::clone(&cache),
            fetcher: &fetcher,
            enabled: &enabled,
            shutting_down: &shutting_down,
            media_epoch: &media_epoch,
            epoch_cancel: &epoch_cancel,
            control_rx: &control_rx,
            page_slot: &page_slot,
            page_notify_rx: &page_notify_rx,
            favicon_rx: &favicon_rx,
            pending_favicons: VecDeque::new(),
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
            attempted_hosts: BoundedSet::new(16),
            attempted_urls: BoundedSet::new(16),
        };

        let sensitive_url =
            HttpUrl::parse("https://example.com/reset?token=secret").expect("sensitive url");
        state.handle_fetch_page(PageJob {
            url: sensitive_url.clone(),
            host: "example.com".to_owned(),
            epoch: 0,
        });

        assert_eq!(cache.read_page_calls.load(Ordering::Acquire), 0);
        assert_eq!(cache.write_page_calls.load(Ordering::Acquire), 0);
        assert!(
            state.attempted_urls.is_empty(),
            "HostFaviconOnly URL must never be retained in attempted_urls"
        );
        let recorded = fetcher.recorded.lock().expect("lock").clone();
        assert_eq!(
            recorded,
            vec![(
                "https://example.com/favicon.ico".to_owned(),
                LinkPreviewScope::HostFaviconOnly
            )]
        );
        let first_event = events_rx.try_recv().expect("favicon event");
        assert!(
            matches!(first_event, UiEvent::FaviconLoaded { ref host, epoch: 0, .. } if host == "example.com")
        );
        assert!(events_rx.try_recv().is_err());

        // Second request with another sensitive URL on the same host reuses cached disk favicon
        // without calling the fetcher or touching read_page / attempted_urls.
        let second_sensitive =
            HttpUrl::parse("https://example.com/auth?code=another-secret").expect("url");
        state.handle_fetch_page(PageJob {
            url: second_sensitive,
            host: "example.com".to_owned(),
            epoch: 0,
        });
        assert_eq!(fetcher.recorded.lock().expect("lock").len(), 1);
        assert_eq!(cache.read_page_calls.load(Ordering::Acquire), 0);
        assert!(state.attempted_urls.is_empty());
        let second_event = events_rx.try_recv().expect("cached favicon event");
        assert!(
            matches!(second_event, UiEvent::FaviconLoaded { ref host, epoch: 0, .. } if host == "example.com")
        );
    }

    #[test]
    fn test_set_enabled_false_and_shutdown_cancel_inflight_page_with_zero_stale_writes() {
        let temp_dir = TempDir::new().expect("temp dir");

        // Part A: set_enabled(false) cancels active mid-flight FullPage fetch with zero disk writes.
        {
            let (crypto, cache) = make_test_cache(&temp_dir.path().join("disable"));
            let fetcher = Arc::new(BlockingFetcher::new());
            let fetcher_dyn: Arc<dyn LinkPreviewFetcher> = fetcher.clone();
            let (events_tx, events_rx) = bounded(16);
            let (_shutdown_tx, shutdown_rx) = bounded(1);
            let shutdown_flag = Arc::new(AtomicBool::new(false));
            let mut worker = LinkPreviewWorker::start(
                cache,
                fetcher_dyn,
                true,
                events_tx,
                shutdown_rx,
                shutdown_flag,
            )
            .expect("start worker");

            let url = HttpUrl::parse("https://disable.example/post").expect("url");
            worker.request_page(url, "disable.example".to_owned());
            fetcher.wait_until_started();

            worker.set_enabled(false);
            let deadline = Instant::now() + Duration::from_secs(2);
            while fetcher.cancelled_calls.load(Ordering::Acquire) == 0 && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(fetcher.cancelled_calls.load(Ordering::Acquire), 1);
            assert!(events_rx.recv_timeout(Duration::from_millis(80)).is_err());

            worker.shutdown();
            let disk = DiskLinkPreviewCache::new(
                temp_dir.path().join("disable").join("link_previews"),
                crypto,
            );
            assert!(
                disk.read_page("https://disable.example/post")
                    .expect("read page")
                    .is_none()
            );
            assert!(
                disk.read_favicon("disable.example")
                    .expect("read favicon")
                    .is_none()
            );
        }

        // Part B: shutdown() cancels active mid-flight FullPage fetch immediately with zero disk writes.
        {
            let (crypto, cache) = make_test_cache(&temp_dir.path().join("shutdown"));
            let fetcher = Arc::new(BlockingFetcher::new());
            let fetcher_dyn: Arc<dyn LinkPreviewFetcher> = fetcher.clone();
            let (events_tx, events_rx) = bounded(16);
            let (_shutdown_tx, shutdown_rx) = bounded(1);
            let shutdown_flag = Arc::new(AtomicBool::new(false));
            let mut worker = LinkPreviewWorker::start(
                cache,
                fetcher_dyn,
                true,
                events_tx,
                shutdown_rx,
                shutdown_flag,
            )
            .expect("start worker");

            let url = HttpUrl::parse("https://shutdown.example/post").expect("url");
            worker.request_page(url, "shutdown.example".to_owned());
            fetcher.wait_until_started();

            let started = Instant::now();
            worker.shutdown();
            assert!(started.elapsed() < Duration::from_secs(1));
            assert_eq!(fetcher.cancelled_calls.load(Ordering::Acquire), 1);
            assert!(events_rx.try_recv().is_err());

            let disk = DiskLinkPreviewCache::new(
                temp_dir.path().join("shutdown").join("link_previews"),
                crypto,
            );
            assert!(
                disk.read_page("https://shutdown.example/post")
                    .expect("read page")
                    .is_none()
            );
            assert!(
                disk.read_favicon("shutdown.example")
                    .expect("read favicon")
                    .is_none()
            );
        }
    }

    #[test]
    fn test_clear_cache_drains_stale_favicons_so_fresh_requests_succeed() {
        let temp_dir = TempDir::new().expect("temp dir");
        let (_crypto, cache) = make_test_cache(temp_dir.path());
        let fetcher = Arc::new(BlockingFetcher::new());
        let fetcher_dyn: Arc<dyn LinkPreviewFetcher> = fetcher.clone();
        let (events_tx, events_rx) = bounded(32);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let shutdown_flag = Arc::new(AtomicBool::new(false));

        let mut worker = LinkPreviewWorker::start(
            cache,
            fetcher_dyn,
            true,
            events_tx,
            shutdown_rx,
            shutdown_flag,
        )
        .expect("start worker");

        // Block worker on initial fetch and fill the bounded favicon queue with stale epoch-0 jobs.
        worker.request_favicon("blocking.example".to_owned());
        fetcher.wait_until_started();
        for idx in 0..FAVICON_QUEUE_CAPACITY {
            worker.request_favicon(format!("stale-{idx}.example"));
        }

        // Clearing cache cancels the in-flight fetch, bumps epoch to 1, and drains stale jobs.
        worker.clear_cache();
        assert_eq!(worker.media_epoch(), 1);
        let deadline = Instant::now() + Duration::from_secs(2);
        while fetcher.cancelled_calls.load(Ordering::Acquire) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }

        // Wait until worker processes ControlMsg::ClearCache and drains stale epoch-0 entries,
        // then request a fresh epoch-1 favicon and confirm it loads without stale hosts running.
        let mut loaded = false;
        let retry_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < retry_deadline {
            worker.request_favicon("fresh.example".to_owned());
            if let Ok(UiEvent::FaviconLoaded { host, epoch, .. }) =
                events_rx.recv_timeout(Duration::from_millis(50))
            {
                assert_eq!(host, "fresh.example");
                assert_eq!(epoch, 1);
                loaded = true;
                break;
            }
        }
        assert!(loaded, "fresh epoch-1 favicon must load after clear_cache");
        let log = fetcher.order_log.lock().expect("log").clone();
        assert!(
            log.iter().all(|entry| !entry.contains("stale-")),
            "stale epoch-0 favicon jobs must never be fetched after clear_cache: {log:?}"
        );

        worker.shutdown();
    }

    #[test]
    fn test_handle_control_clear_cache_drops_stale_and_preserves_current_epoch_favicons() {
        let cache = Arc::new(SpyLinkPreviewCache::default());
        let fetcher = ScopeRecordingFetcher::new();
        let enabled = AtomicBool::new(true);
        let shutting_down = AtomicBool::new(false);
        let media_epoch = AtomicU64::new(1);
        let epoch_cancel = Mutex::new(EpochCancel::new(1));
        let (_control_tx, control_rx) = unbounded::<ControlMsg<SpyLinkPreviewCache>>();
        let page_slot = Mutex::new(None);
        let (_page_notify_tx, page_notify_rx) = bounded(1);
        let (favicon_tx, favicon_rx) = bounded(FAVICON_QUEUE_CAPACITY);
        let (events_tx, _events_rx) = bounded(16);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let shutdown_flag = AtomicBool::new(false);

        favicon_tx
            .send(FaviconJob {
                host: "stale-0.example".to_owned(),
                epoch: 0,
            })
            .expect("send stale");
        favicon_tx
            .send(FaviconJob {
                host: "fresh-1.example".to_owned(),
                epoch: 1,
            })
            .expect("send fresh");
        favicon_tx
            .send(FaviconJob {
                host: "stale-0b.example".to_owned(),
                epoch: 0,
            })
            .expect("send second stale");

        let mut state = LinkWorkerState {
            cache,
            fetcher: &fetcher,
            enabled: &enabled,
            shutting_down: &shutting_down,
            media_epoch: &media_epoch,
            epoch_cancel: &epoch_cancel,
            control_rx: &control_rx,
            page_slot: &page_slot,
            page_notify_rx: &page_notify_rx,
            favicon_rx: &favicon_rx,
            pending_favicons: VecDeque::from([FaviconJob {
                host: "pending-stale.example".to_owned(),
                epoch: 0,
            }]),
            events_tx: &events_tx,
            shutdown_rx: &shutdown_rx,
            shutdown_flag: &shutdown_flag,
            attempted_hosts: BoundedSet::new(16),
            attempted_urls: BoundedSet::new(16),
        };

        assert!(state.handle_control(ControlMsg::ClearCache));
        assert!(favicon_rx.try_recv().is_err());
        assert_eq!(state.pending_favicons.len(), 1);
        assert_eq!(state.pending_favicons[0].host, "fresh-1.example");
        assert_eq!(state.pending_favicons[0].epoch, 1);
    }
}
