use std::{
    collections::{HashSet, VecDeque},
    hash::Hash,
    path::PathBuf,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
};

use anyhow::{Context as _, Result};
use crossbeam_channel::{Receiver, Sender, bounded, select_biased, unbounded};
use raymob_core::{
    domain::{HttpUrl, LinkPreviewScope, RgbaImage, classify_link_preview_scope},
    ports::LinkPreviewFetcher,
};
use raymob_storage::{CachedLinkPage, DiskLinkPreviewCache};

use super::protocol::{LinkPreviewRender, UiEvent, emit_event};
use crate::ui::rgba_to_render_image;

const MAX_ATTEMPTED_ENTRIES: usize = 512;
const FAVICON_QUEUE_CAPACITY: usize = 64;

#[derive(Clone, Copy)]
enum ControlMsg {
    ResetAttempts,
    ClearCache,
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
}

/// Dedicated background worker (`"raymob-link-preview"`) for bounded HTTPS favicon and
/// Open Graph preview fetching so network I/O never blocks `"raymob-worker"` or GPUI.
pub(super) struct LinkPreviewWorker {
    control_tx: Sender<ControlMsg>,
    page_slot: Arc<Mutex<Option<PageJob>>>,
    page_notify_tx: Sender<()>,
    favicon_tx: Sender<FaviconJob>,
    fetcher: Arc<dyn LinkPreviewFetcher>,
    enabled: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    media_epoch: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

impl LinkPreviewWorker {
    pub(super) fn start(
        cache_dir: PathBuf,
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
        let cancel = Arc::new(AtomicBool::new(false));
        let media_epoch = Arc::new(AtomicU64::new(0));

        let worker_fetcher = Arc::clone(&fetcher);
        let worker_slot = Arc::clone(&page_slot);
        let worker_enabled = Arc::clone(&enabled);
        let worker_cancel = Arc::clone(&cancel);
        let worker_epoch = Arc::clone(&media_epoch);

        let thread = thread::Builder::new()
            .name("raymob-link-preview".into())
            .spawn(move || {
                let state = LinkWorkerState {
                    cache: DiskLinkPreviewCache::new(cache_dir),
                    fetcher: worker_fetcher.as_ref(),
                    enabled: &worker_enabled,
                    cancel: &worker_cancel,
                    media_epoch: &worker_epoch,
                    control_rx: &control_rx,
                    page_slot: &worker_slot,
                    page_notify_rx: &page_notify_rx,
                    favicon_rx: &favicon_rx,
                    events_tx: &events_tx,
                    shutdown_rx: &shutdown_rx,
                    shutdown_flag: &shutdown_flag,
                    attempted_hosts: BoundedSet::new(MAX_ATTEMPTED_ENTRIES),
                    attempted_urls: BoundedSet::new(MAX_ATTEMPTED_ENTRIES),
                };
                state.run();
            })
            .context("could not spawn raymob-link-preview thread")?;

        Ok(Self {
            control_tx,
            page_slot,
            page_notify_tx,
            favicon_tx,
            fetcher,
            enabled,
            cancel,
            media_epoch,
            thread: Some(thread),
        })
    }

    pub(super) fn media_epoch(&self) -> u64 {
        self.media_epoch.load(Ordering::Acquire)
    }

    pub(super) fn request_favicon(&self, host: String) {
        if !self.enabled.load(Ordering::Acquire) || self.cancel.load(Ordering::Acquire) {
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

    pub(super) fn request_page(&self, url: HttpUrl, host: String) {
        if !self.enabled.load(Ordering::Acquire) || self.cancel.load(Ordering::Acquire) {
            return;
        }
        let epoch = self.media_epoch.load(Ordering::Acquire);
        self.set_page_slot(Some(PageJob { url, host, epoch }));
        let _ = self.page_notify_tx.try_send(());
    }

    pub(super) fn set_enabled(&self, enabled: bool) {
        let prev = self.enabled.swap(enabled, Ordering::AcqRel);
        if prev && !enabled {
            self.media_epoch.fetch_add(1, Ordering::AcqRel);
            self.fetcher.cancel_inflight();
            self.set_page_slot(None);
        } else if !prev && enabled {
            let _ = self.control_tx.send(ControlMsg::ResetAttempts);
        }
    }

    pub(super) fn clear_cache(&self) {
        self.media_epoch.fetch_add(1, Ordering::AcqRel);
        self.fetcher.cancel_inflight();
        self.set_page_slot(None);
        let _ = self.control_tx.send(ControlMsg::ClearCache);
    }

    pub(super) fn shutdown(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.enabled.store(false, Ordering::Release);
        self.fetcher.cancel_inflight();
        let _ = self.control_tx.send(ControlMsg::Shutdown);
        if let Some(handle) = self.thread.take()
            && let Err(panic_payload) = handle.join()
        {
            tracing::error!(
                "raymob-link-preview thread panicked during shutdown: {panic_payload:?}"
            );
        }
    }
}

impl Drop for LinkPreviewWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct LinkWorkerState<'a> {
    cache: DiskLinkPreviewCache,
    fetcher: &'a dyn LinkPreviewFetcher,
    enabled: &'a AtomicBool,
    cancel: &'a AtomicBool,
    media_epoch: &'a AtomicU64,
    control_rx: &'a Receiver<ControlMsg>,
    page_slot: &'a Mutex<Option<PageJob>>,
    page_notify_rx: &'a Receiver<()>,
    favicon_rx: &'a Receiver<FaviconJob>,
    events_tx: &'a Sender<UiEvent>,
    shutdown_rx: &'a Receiver<()>,
    shutdown_flag: &'a AtomicBool,
    attempted_hosts: BoundedSet<String>,
    attempted_urls: BoundedSet<String>,
}

impl LinkWorkerState<'_> {
    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire) || self.shutdown_flag.load(Ordering::Acquire)
    }

    fn still_valid(&self, job_epoch: u64) -> bool {
        !self.is_cancelled()
            && self.enabled.load(Ordering::Acquire)
            && self.media_epoch.load(Ordering::Acquire) == job_epoch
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

    fn handle_control(&mut self, msg: ControlMsg) -> bool {
        match msg {
            ControlMsg::ResetAttempts => {
                self.attempted_hosts.clear();
                self.attempted_urls.clear();
                true
            }
            ControlMsg::ClearCache => {
                if let Err(err) = self.cache.clear() {
                    tracing::debug!("failed to clear link preview cache: {err}");
                }
                self.attempted_hosts.clear();
                self.attempted_urls.clear();
                true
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
        if let Err(err) = self.cache.write_favicon(&host, favicon) {
            tracing::debug!("favicon cache write failed for {host}: {err}");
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
            Err(err) => tracing::debug!("favicon cache read failed for {}: {err}", job.host),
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

        let Some(data) = self
            .fetcher
            .fetch(&url, LinkPreviewScope::HostFaviconOnly, self.cancel)
        else {
            return;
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
                tracing::debug!("link page cache read failed for {url_key}: {err}");
                return false;
            }
        };
        if !self.still_valid(epoch) {
            return true;
        }
        let preview = LinkPreviewRender {
            title: cached.title.clone(),
            description: cached.description.clone(),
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
        let scope = classify_link_preview_scope(url);
        if scope == LinkPreviewScope::Blocked {
            return;
        }
        let Some(data) = self.fetcher.fetch(url, scope, self.cancel) else {
            return;
        };
        if !self.still_valid(epoch) {
            return;
        }
        if let Some(favicon) = data.favicon {
            self.attempted_hosts.insert(host.clone());
            self.cache_and_emit_favicon(host, &favicon, epoch);
        }
        if scope != LinkPreviewScope::FullPage
            || (data.title.is_none() && data.description.is_none() && data.og_image.is_none())
        {
            return;
        }
        let og_image = data.og_image.as_ref().and_then(rgba_to_render_image);
        let cached = CachedLinkPage {
            title: data.title,
            description: data.description,
            og_image: data.og_image,
        };
        if let Err(err) = self.cache.write_page(&url_key, &cached) {
            tracing::debug!("link page cache write failed for {url_key}: {err}");
        }
        if self.still_valid(epoch) {
            let preview = LinkPreviewRender {
                title: cached.title,
                description: cached.description,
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
        sync::{
            Arc, Condvar, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        time::{Duration, Instant},
    };

    use crossbeam_channel::bounded;
    use raymob_core::{
        domain::{HttpUrl, LinkPreviewData, LinkPreviewScope, RgbaImage},
        ports::LinkPreviewFetcher,
    };
    use raymob_storage::DiskLinkPreviewCache;

    use super::{BoundedSet, LinkPreviewWorker};
    use crate::coordinator::{UiEvent, now_unix_ms};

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
            _cancel: &AtomicBool,
        ) -> Option<LinkPreviewData> {
            self.calls.fetch_add(1, Ordering::AcqRel);
            let host = raymob_core::domain::extract_host_lowercase(url).unwrap_or_default();
            if self.fail_hosts.iter().any(|h| h == &host) {
                return None;
            }
            match scope {
                LinkPreviewScope::Blocked => None,
                LinkPreviewScope::HostFaviconOnly => Some(LinkPreviewData {
                    host,
                    title: None,
                    description: None,
                    og_image: None,
                    favicon: Some(self.favicon.clone()),
                }),
                LinkPreviewScope::FullPage => Some(LinkPreviewData {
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
        unblocked: (Mutex<bool>, Condvar),
        cancel_inflight_calls: AtomicUsize,
        order_log: Mutex<Vec<String>>,
        favicon: RgbaImage,
    }

    impl BlockingFetcher {
        fn new() -> Self {
            Self {
                started: (Mutex::new(false), Condvar::new()),
                unblocked: (Mutex::new(false), Condvar::new()),
                cancel_inflight_calls: AtomicUsize::new(0),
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
            let (lock, cvar) = &self.unblocked;
            *lock.lock().expect("unblocked lock") = true;
            cvar.notify_all();
        }
    }

    impl LinkPreviewFetcher for BlockingFetcher {
        fn fetch(
            &self,
            url: &HttpUrl,
            scope: LinkPreviewScope,
            cancel: &AtomicBool,
        ) -> Option<LinkPreviewData> {
            let label = match scope {
                LinkPreviewScope::FullPage => format!("page:{}", url.as_str()),
                LinkPreviewScope::HostFaviconOnly => format!("fav:{}", url.as_str()),
                LinkPreviewScope::Blocked => return None,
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

                let (ulock, ucvar) = &self.unblocked;
                let mut guard = ulock.lock().expect("unblocked lock");
                while !*guard && !cancel.load(Ordering::Acquire) {
                    let (next, _) = ucvar
                        .wait_timeout(guard, Duration::from_millis(20))
                        .expect("wait");
                    guard = next;
                }
                if cancel.load(Ordering::Acquire) {
                    return None;
                }
            }
            Some(LinkPreviewData {
                host: raymob_core::domain::extract_host_lowercase(url).unwrap_or_default(),
                title: Some("Loaded".to_owned()),
                description: None,
                og_image: None,
                favicon: Some(self.favicon.clone()),
            })
        }

        fn cancel_inflight(&self) {
            self.cancel_inflight_calls.fetch_add(1, Ordering::AcqRel);
            self.release();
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
        let unique = format!("raymob-lw-{}-{}", std::process::id(), now_unix_ms());
        let cache_dir = std::env::temp_dir().join(unique);
        let mut mock = MockFetcher::new();
        mock.fail_hosts.push("missing.example".to_owned());
        let fetcher = Arc::new(mock);
        let fetcher_dyn: Arc<dyn LinkPreviewFetcher> = fetcher.clone();
        let (events_tx, events_rx) = bounded(16);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let shutdown_flag = Arc::new(AtomicBool::new(false));

        let mut worker = LinkPreviewWorker::start(
            cache_dir.clone(),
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
        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn test_link_worker_prioritizes_latest_page_over_queued_favicons() {
        let unique = format!("raymob-lw-prio-{}-{}", std::process::id(), now_unix_ms());
        let cache_dir = std::env::temp_dir().join(unique);
        let fetcher = Arc::new(BlockingFetcher::new());
        let fetcher_dyn: Arc<dyn LinkPreviewFetcher> = fetcher.clone();
        let (events_tx, events_rx) = bounded(32);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let shutdown_flag = Arc::new(AtomicBool::new(false));

        let mut worker = LinkPreviewWorker::start(
            cache_dir.clone(),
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
        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn test_link_worker_epoch_prevents_stale_disk_write_and_instant_shutdown() {
        let unique = format!("raymob-lw-cancel-{}-{}", std::process::id(), now_unix_ms());
        let cache_dir = std::env::temp_dir().join(unique);
        let fetcher = Arc::new(BlockingFetcher::new());
        let fetcher_dyn: Arc<dyn LinkPreviewFetcher> = fetcher.clone();
        let (events_tx, events_rx) = bounded(16);
        let (_shutdown_tx, shutdown_rx) = bounded(1);
        let shutdown_flag = Arc::new(AtomicBool::new(false));

        let mut worker = LinkPreviewWorker::start(
            cache_dir.clone(),
            fetcher_dyn,
            true,
            events_tx,
            shutdown_rx,
            shutdown_flag,
        )
        .expect("start link worker");

        worker.request_favicon("inflight.example".to_owned());
        fetcher.wait_until_started();

        // Disabling mid-flight bumps epoch and aborts -> must neither write disk cache nor emit.
        worker.set_enabled(false);
        assert_eq!(worker.media_epoch(), 1);
        assert!(fetcher.cancel_inflight_calls.load(Ordering::Acquire) >= 1);
        assert!(events_rx.recv_timeout(Duration::from_millis(100)).is_err());
        let disk = DiskLinkPreviewCache::new(cache_dir.clone());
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
        let _ = std::fs::remove_dir_all(&cache_dir);
    }
}
