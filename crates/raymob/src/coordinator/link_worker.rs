use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

use anyhow::{Context as _, Result};
use crossbeam_channel::{Receiver, Sender, select, unbounded};
use raymob_core::{
    domain::{HttpUrl, LinkPreviewScope, classify_link_preview_scope},
    ports::LinkPreviewFetcher,
};
use raymob_storage::{CachedLinkPage, DiskLinkPreviewCache};

use super::protocol::{LinkPreviewRender, UiEvent, emit_event};
use crate::ui::rgba_to_render_image;

enum LinkJob {
    FetchFavicon { url: HttpUrl, host: String },
    FetchPage { url: HttpUrl, host: String },
    ResetAttempts,
    ClearCache,
    Shutdown,
}

/// Dedicated background worker (`"raymob-link-preview"`) for bounded HTTPS favicon and
/// Open Graph preview fetching so network I/O never blocks `"raymob-worker"` or GPUI.
pub(super) struct LinkPreviewWorker {
    tx: Sender<LinkJob>,
    enabled: Arc<AtomicBool>,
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
        let (tx, rx) = unbounded();
        let enabled = Arc::new(AtomicBool::new(initial_enabled));
        let worker_enabled = Arc::clone(&enabled);

        let thread = thread::Builder::new()
            .name("raymob-link-preview".into())
            .spawn(move || {
                run_link_worker_loop(
                    cache_dir,
                    &fetcher,
                    &worker_enabled,
                    &rx,
                    &events_tx,
                    &shutdown_rx,
                    &shutdown_flag,
                );
            })
            .context("could not spawn raymob-link-preview thread")?;

        Ok(Self {
            tx,
            enabled,
            thread: Some(thread),
        })
    }

    pub(super) fn request_favicon(&self, url: HttpUrl, host: String) {
        if !self.enabled.load(Ordering::Acquire) {
            return;
        }
        let _ = self.tx.send(LinkJob::FetchFavicon { url, host });
    }

    pub(super) fn request_page(&self, url: HttpUrl, host: String) {
        if !self.enabled.load(Ordering::Acquire) {
            return;
        }
        let _ = self.tx.send(LinkJob::FetchPage { url, host });
    }

    pub(super) fn set_enabled(&self, enabled: bool) {
        let prev = self.enabled.swap(enabled, Ordering::AcqRel);
        if !prev && enabled {
            let _ = self.tx.send(LinkJob::ResetAttempts);
        }
    }

    pub(super) fn clear_cache(&self) {
        let _ = self.tx.send(LinkJob::ClearCache);
    }

    pub(super) fn shutdown(&mut self) {
        let _ = self.tx.send(LinkJob::Shutdown);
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

fn run_link_worker_loop(
    cache_dir: PathBuf,
    fetcher: &Arc<dyn LinkPreviewFetcher>,
    enabled: &AtomicBool,
    rx: &Receiver<LinkJob>,
    events_tx: &Sender<UiEvent>,
    shutdown_rx: &Receiver<()>,
    shutdown_flag: &AtomicBool,
) {
    let cache = DiskLinkPreviewCache::new(cache_dir);
    let mut attempted_hosts: HashSet<String> = HashSet::new();
    let mut attempted_urls: HashSet<String> = HashSet::new();

    loop {
        if shutdown_flag.load(Ordering::Acquire) {
            break;
        }
        let job = select! {
            recv(shutdown_rx) -> _ => break,
            recv(rx) -> msg => match msg {
                Ok(job) => job,
                Err(_) => break,
            },
        };

        match job {
            LinkJob::FetchFavicon { url, host } => {
                handle_fetch_favicon(
                    &cache,
                    fetcher.as_ref(),
                    enabled,
                    &mut attempted_hosts,
                    &url,
                    host,
                    events_tx,
                    shutdown_rx,
                    shutdown_flag,
                );
            }
            LinkJob::FetchPage { url, host } => {
                handle_fetch_page(
                    &cache,
                    fetcher.as_ref(),
                    enabled,
                    &mut attempted_hosts,
                    &mut attempted_urls,
                    &url,
                    host,
                    events_tx,
                    shutdown_rx,
                    shutdown_flag,
                );
            }
            LinkJob::ResetAttempts => {
                attempted_hosts.clear();
                attempted_urls.clear();
            }
            LinkJob::ClearCache => {
                if let Err(err) = cache.clear() {
                    tracing::debug!("failed to clear link preview cache: {err}");
                }
                attempted_hosts.clear();
                attempted_urls.clear();
            }
            LinkJob::Shutdown => break,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_fetch_favicon(
    cache: &DiskLinkPreviewCache,
    fetcher: &dyn LinkPreviewFetcher,
    enabled: &AtomicBool,
    attempted_hosts: &mut HashSet<String>,
    url: &HttpUrl,
    host: String,
    events_tx: &Sender<UiEvent>,
    shutdown_rx: &Receiver<()>,
    shutdown_flag: &AtomicBool,
) {
    if !enabled.load(Ordering::Acquire) || !attempted_hosts.insert(host.clone()) {
        return;
    }

    match cache.read_favicon(&host) {
        Ok(Some(favicon)) => {
            if let Some(image) = rgba_to_render_image(&favicon) {
                emit_event(
                    events_tx,
                    shutdown_rx,
                    shutdown_flag,
                    UiEvent::FaviconLoaded { host, image },
                );
            }
            return;
        }
        Ok(None) => {}
        Err(err) => {
            tracing::debug!("favicon cache read failed for {host}: {err}");
        }
    }

    if classify_link_preview_scope(url) == LinkPreviewScope::Blocked {
        return;
    }

    if let Some(data) = fetcher.fetch(url, LinkPreviewScope::HostFaviconOnly)
        && let Some(favicon) = data.favicon
    {
        if let Err(err) = cache.write_favicon(&host, &favicon) {
            tracing::debug!("favicon cache write failed for {host}: {err}");
        }
        if enabled.load(Ordering::Acquire)
            && let Some(image) = rgba_to_render_image(&favicon)
        {
            emit_event(
                events_tx,
                shutdown_rx,
                shutdown_flag,
                UiEvent::FaviconLoaded { host, image },
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_fetch_page(
    cache: &DiskLinkPreviewCache,
    fetcher: &dyn LinkPreviewFetcher,
    enabled: &AtomicBool,
    attempted_hosts: &mut HashSet<String>,
    attempted_urls: &mut HashSet<String>,
    url: &HttpUrl,
    host: String,
    events_tx: &Sender<UiEvent>,
    shutdown_rx: &Receiver<()>,
    shutdown_flag: &AtomicBool,
) {
    let url_key = url.as_str().to_owned();
    if !enabled.load(Ordering::Acquire) || !attempted_urls.insert(url_key.clone()) {
        return;
    }

    match cache.read_page(&url_key) {
        Ok(Some(cached)) => {
            let preview = LinkPreviewRender {
                title: cached.title,
                description: cached.description,
                og_image: cached.og_image.as_ref().and_then(rgba_to_render_image),
            };
            emit_event(
                events_tx,
                shutdown_rx,
                shutdown_flag,
                UiEvent::LinkPreviewLoaded {
                    url: url_key,
                    preview,
                },
            );
            if !attempted_hosts.contains(&host)
                && let Ok(Some(favicon)) = cache.read_favicon(&host)
            {
                attempted_hosts.insert(host.clone());
                if let Some(image) = rgba_to_render_image(&favicon) {
                    emit_event(
                        events_tx,
                        shutdown_rx,
                        shutdown_flag,
                        UiEvent::FaviconLoaded { host, image },
                    );
                }
            }
            return;
        }
        Ok(None) => {}
        Err(err) => {
            tracing::debug!("link page cache read failed for {url_key}: {err}");
        }
    }

    let scope = classify_link_preview_scope(url);
    if scope == LinkPreviewScope::Blocked {
        return;
    }

    let Some(data) = fetcher.fetch(url, scope) else {
        return;
    };

    if let Some(favicon) = data.favicon {
        if let Err(err) = cache.write_favicon(&host, &favicon) {
            tracing::debug!("favicon cache write failed for {host}: {err}");
        }
        attempted_hosts.insert(host.clone());
        if enabled.load(Ordering::Acquire)
            && let Some(image) = rgba_to_render_image(&favicon)
        {
            emit_event(
                events_tx,
                shutdown_rx,
                shutdown_flag,
                UiEvent::FaviconLoaded { host, image },
            );
        }
    }

    if scope == LinkPreviewScope::FullPage
        && (data.title.is_some() || data.description.is_some() || data.og_image.is_some())
    {
        let og_image_render = data.og_image.as_ref().and_then(rgba_to_render_image);
        let cached = CachedLinkPage {
            title: data.title,
            description: data.description,
            og_image: data.og_image,
        };
        if let Err(err) = cache.write_page(&url_key, &cached) {
            tracing::debug!("link page cache write failed for {url_key}: {err}");
        }
        if enabled.load(Ordering::Acquire) {
            let preview = LinkPreviewRender {
                title: cached.title,
                description: cached.description,
                og_image: og_image_render,
            };
            emit_event(
                events_tx,
                shutdown_rx,
                shutdown_flag,
                UiEvent::LinkPreviewLoaded {
                    url: url_key,
                    preview,
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use crossbeam_channel::bounded;
    use raymob_core::{
        domain::{HttpUrl, LinkPreviewData, LinkPreviewScope, RgbaImage},
        ports::LinkPreviewFetcher,
    };

    use super::LinkPreviewWorker;
    use crate::coordinator::{UiEvent, now_unix_ms};

    struct MockFetcher {
        calls: AtomicUsize,
        favicon: RgbaImage,
        og_image: RgbaImage,
    }

    impl MockFetcher {
        fn new() -> Self {
            Self {
                calls: AtomicUsize::new(0),
                favicon: RgbaImage::new(32, 32, vec![120; 32 * 32 * 4]).expect("32x32"),
                og_image: RgbaImage::new(16, 16, vec![200; 16 * 16 * 4]).expect("16x16"),
            }
        }
    }

    impl LinkPreviewFetcher for MockFetcher {
        fn fetch(&self, _url: &HttpUrl, scope: LinkPreviewScope) -> Option<LinkPreviewData> {
            self.calls.fetch_add(1, Ordering::AcqRel);
            match scope {
                LinkPreviewScope::Blocked => None,
                LinkPreviewScope::HostFaviconOnly => Some(LinkPreviewData {
                    host: "example.com".to_owned(),
                    title: None,
                    description: None,
                    og_image: None,
                    favicon: Some(self.favicon.clone()),
                }),
                LinkPreviewScope::FullPage => Some(LinkPreviewData {
                    host: "example.com".to_owned(),
                    title: Some("Example Title".to_owned()),
                    description: Some("Example Description".to_owned()),
                    og_image: Some(self.og_image.clone()),
                    favicon: Some(self.favicon.clone()),
                }),
            }
        }
    }

    #[test]
    fn test_link_worker_fetches_caches_and_respects_toggle_and_clear() {
        let unique = format!("raymob-lw-{}-{}", std::process::id(), now_unix_ms());
        let cache_dir = std::env::temp_dir().join(unique);
        let fetcher = Arc::new(MockFetcher::new());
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
        assert!(matches!(first, UiEvent::FaviconLoaded { ref host, .. } if host == "example.com"));
        assert!(matches!(
            second,
            UiEvent::LinkPreviewLoaded { ref url, ref preview }
                if url == "https://example.com/docs"
                    && preview.title.as_deref() == Some("Example Title")
                    && preview.og_image.is_some()
        ));
        assert_eq!(fetcher.calls.load(Ordering::Acquire), 1);

        // Duplicate request is deduplicated.
        worker.request_page(public_url.clone(), "example.com".to_owned());
        assert!(events_rx.recv_timeout(Duration::from_millis(80)).is_err());
        assert_eq!(fetcher.calls.load(Ordering::Acquire), 1);

        // Toggling off then on resets attempts and serves from disk cache without calling fetcher.
        worker.set_enabled(false);
        worker.set_enabled(true);
        worker.request_page(public_url.clone(), "example.com".to_owned());
        let cached_page = events_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("cached page event");
        let cached_fav = events_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("cached fav event");
        assert!(matches!(cached_page, UiEvent::LinkPreviewLoaded { .. }));
        assert!(matches!(cached_fav, UiEvent::FaviconLoaded { .. }));
        assert_eq!(fetcher.calls.load(Ordering::Acquire), 1);

        // Clear cache removes disk cache and resets attempts -> next request calls fetcher again.
        worker.clear_cache();
        worker.request_favicon(public_url, "example.com".to_owned());
        let refetched = events_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("refetched favicon");
        assert!(matches!(refetched, UiEvent::FaviconLoaded { .. }));
        assert_eq!(fetcher.calls.load(Ordering::Acquire), 2);

        worker.shutdown();
        let _ = std::fs::remove_dir_all(&cache_dir);
    }
}
