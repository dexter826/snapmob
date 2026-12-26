use std::{
    borrow::Borrow,
    collections::{HashMap, HashSet, VecDeque},
    hash::Hash,
    ops::Range,
    sync::Arc,
};

use gpui::{Context, RenderImage, Window};
use snapmob_core::domain::{
    BlobId, ClipId, ClipItem, ClipPayload, ContentType, HttpUrl, RgbaImage, extract_host_lowercase,
};

use super::MainPopupView;
use crate::{
    coordinator::{LinkPreviewRender, UiCommand},
    render_image::rgba_to_render_image,
    ui::components::clip_list::{LIST_ROW_HEIGHT_PX, ListRow},
};

pub(super) const MAX_CACHED_ICONS: usize = 64;
pub(super) const MAX_CACHED_THUMBNAILS: usize = 128;
pub(super) const MAX_CACHED_FAVICONS: usize = 128;
pub(super) const MAX_CACHED_LINK_PREVIEWS: usize = 48;
pub(super) const MAX_REQUESTED_TRACKING: usize = 512;

pub(super) const MAX_THUMBNAIL_REQUEST_BATCH: usize = 16;
const MAX_FAVICON_REQUEST_BATCH: usize = 24;
const MEDIA_OVERSCAN_ABOVE: usize = 8;
const MEDIA_OVERSCAN_BELOW: usize = 16;
const DEFAULT_VISIBLE_ROWS: usize = 16;
const LINK_SNIPPET_MAX_BYTES: usize = 160;

/// Bounded cache that evicts only the single least-recently-updated entry on overflow so
/// visible rows never blank-flash from a full-map drain.
pub(super) struct BoundedImageCache<K, V> {
    entries: HashMap<K, V>,
    order: VecDeque<K>,
    capacity: usize,
}

impl<K: Eq + Hash + Clone, V> BoundedImageCache<K, V> {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    pub(super) fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.entries.get(key)
    }

    pub(super) fn contains_key(&self, key: &K) -> bool {
        self.entries.contains_key(key)
    }

    pub(super) const fn as_map(&self) -> &HashMap<K, V> {
        &self.entries
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Inserts `(key, value)` and returns `(replaced_same_key, evicted_oldest)`.
    pub(super) fn insert(&mut self, key: K, value: V) -> (Option<V>, Option<(K, V)>) {
        if let Some(old) = self.entries.insert(key.clone(), value) {
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
            self.order.push_back(key);
            return (Some(old), None);
        }

        let mut evicted = None;
        while self.entries.len() > self.capacity {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(old_val) = self.entries.remove(&oldest) {
                evicted = Some((oldest, old_val));
                break;
            }
        }
        self.order.push_back(key);
        (None, evicted)
    }

    pub(super) fn retain_and_collect_removed(&mut self, keep: impl Fn(&K) -> bool) -> Vec<(K, V)> {
        let to_remove: Vec<K> = self
            .entries
            .keys()
            .filter(|key| !keep(key))
            .cloned()
            .collect();
        if to_remove.is_empty() {
            return Vec::new();
        }
        let mut removed = Vec::with_capacity(to_remove.len());
        for key in to_remove {
            if let Some(val) = self.entries.remove(&key) {
                removed.push((key, val));
            }
        }
        self.order.retain(|k| self.entries.contains_key(k));
        removed
    }

    pub(super) fn drain(&mut self) -> impl Iterator<Item = (K, V)> + '_ {
        self.order.clear();
        self.entries.drain()
    }
}

/// Bounded FIFO key set used to deduplicate in-flight/failed media requests without unbounded RAM growth.
pub(super) struct BoundedKeySet<K> {
    set: HashSet<K>,
    order: VecDeque<K>,
    capacity: usize,
}

impl<K: Eq + Hash + Clone> BoundedKeySet<K> {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            set: HashSet::new(),
            order: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    pub(super) fn insert(&mut self, key: K) -> bool {
        if self.set.contains(&key) {
            return false;
        }
        while self.set.len() >= self.capacity {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.set.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.set.insert(key);
        true
    }

    pub(super) fn remove(&mut self, key: &K) {
        if self.set.remove(key)
            && let Some(pos) = self.order.iter().position(|k| k == key)
        {
            self.order.remove(pos);
        }
    }

    pub(super) fn retain(&mut self, keep: impl Fn(&K) -> bool) {
        self.set.retain(&keep);
        self.order.retain(|k| self.set.contains(k));
    }

    pub(super) fn clear(&mut self) {
        self.set.clear();
        self.order.clear();
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.set.len()
    }
}

/// Prioritized index bands for list media prefetching: visible rows first, then trailing
/// overscan below the viewport, then leading overscan above the viewport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MediaRequestWindow {
    pub(super) visible: Range<usize>,
    pub(super) trailing: Range<usize>,
    pub(super) leading: Range<usize>,
}

impl MediaRequestWindow {
    pub(super) fn iter_prioritized(&self) -> impl Iterator<Item = usize> {
        self.visible
            .clone()
            .chain(self.trailing.clone())
            .chain(self.leading.clone())
    }
}

/// Computes prioritized row bands to prefetch thumbnails/favicons for based on scroll offset
/// and overscan: `[anchor..visible_end]`, then `[visible_end..end]`, then `[start..anchor]`.
pub(super) fn compute_media_request_window(
    row_count: usize,
    scroll_top_row: usize,
    visible_rows: usize,
    deferred_target: Option<usize>,
) -> MediaRequestWindow {
    if row_count == 0 {
        return MediaRequestWindow {
            visible: 0..0,
            trailing: 0..0,
            leading: 0..0,
        };
    }
    let viewport = visible_rows.max(DEFAULT_VISIBLE_ROWS);
    let anchor = deferred_target.unwrap_or(scroll_top_row).min(row_count);
    let visible_end = anchor.saturating_add(viewport).min(row_count);
    let start = anchor.saturating_sub(MEDIA_OVERSCAN_ABOVE);
    let end = visible_end
        .saturating_add(MEDIA_OVERSCAN_BELOW)
        .min(row_count);
    MediaRequestWindow {
        visible: anchor..visible_end,
        trailing: visible_end..end,
        leading: start..anchor,
    }
}

pub(super) fn list_has_link_host(rows: &[ListRow], host: &str) -> bool {
    rows.iter().any(|row| {
        matches!(
            row,
            ListRow::Entry(entry) if entry.link_host.as_deref() == Some(host)
        )
    })
}

pub(super) fn live_row_matches_link_url(rows: &[ListRow], url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Some(url_host) = HttpUrl::parse(trimmed)
        .ok()
        .and_then(|parsed| extract_host_lowercase(&parsed))
    else {
        return false;
    };
    let (prefix, _) = super::events::truncate_utf8_preview(trimmed, LINK_SNIPPET_MAX_BYTES);
    let expected_snippet = prefix.lines().next().unwrap_or_default().trim_end();
    rows.iter().any(|row| {
        let ListRow::Entry(entry) = row else {
            return false;
        };
        entry.content_type == ContentType::Link
            && entry.link_host.as_deref() == Some(url_host.as_str())
            && entry.snippet == expected_snippet
    })
}

pub(super) fn should_cache_link_preview(
    selected_id: Option<ClipId>,
    selected_item: Option<&ClipItem>,
    rows: &[ListRow],
    url: &str,
) -> bool {
    let selected_matches = selected_item.is_some_and(|item| {
        Some(item.id) == selected_id
            && matches!(
                &item.payload,
                ClipPayload::Link { url: selected } if selected.as_str() == url
            )
    });
    selected_matches || live_row_matches_link_url(rows, url)
}

pub(super) fn collect_missing_media_requests(
    rows: &[ListRow],
    window: &MediaRequestWindow,
    fetch_links: bool,
    thumbs: (
        &BoundedImageCache<BlobId, Arc<RenderImage>>,
        &mut BoundedKeySet<BlobId>,
    ),
    favicons: (
        &BoundedImageCache<String, Arc<RenderImage>>,
        &mut BoundedKeySet<String>,
    ),
) -> (Vec<BlobId>, Vec<String>) {
    let (image_thumbnails, requested_thumbnails) = thumbs;
    let (favicon_cache, requested_favicon_hosts) = favicons;
    let mut missing_thumbs = Vec::new();
    let mut missing_favicons = Vec::new();

    for row_idx in window.iter_prioritized() {
        if missing_thumbs.len() >= MAX_THUMBNAIL_REQUEST_BATCH
            && (!fetch_links || missing_favicons.len() >= MAX_FAVICON_REQUEST_BATCH)
        {
            break;
        }
        let Some(ListRow::Entry(entry)) = rows.get(row_idx) else {
            continue;
        };
        if missing_thumbs.len() < MAX_THUMBNAIL_REQUEST_BATCH
            && let Some(blob_id) = entry.image_blob_id.as_ref()
            && !image_thumbnails.contains_key(blob_id)
            && requested_thumbnails.insert(blob_id.clone())
        {
            missing_thumbs.push(blob_id.clone());
        }
        if fetch_links
            && missing_favicons.len() < MAX_FAVICON_REQUEST_BATCH
            && entry.can_fetch_favicon
            && let Some(host) = entry.link_host.as_ref()
            && !favicon_cache.contains_key(host)
            && requested_favicon_hosts.insert(host.clone())
        {
            missing_favicons.push(host.clone());
        }
    }

    (missing_thumbs, missing_favicons)
}

impl MainPopupView {
    pub(super) fn cache_source_icon(
        &mut self,
        icon_key: String,
        icon: &RgbaImage,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.media.icon_cache.contains_key(&icon_key) {
            return false;
        }
        let Some(render_image) = rgba_to_render_image(icon) else {
            return false;
        };
        let (replaced, evicted) = self.media.icon_cache.insert(icon_key, render_image);
        if let Some(old_icon) = replaced {
            cx.drop_image(old_icon, window.as_deref_mut());
        }
        if let Some((_, evicted_icon)) = evicted {
            cx.drop_image(evicted_icon, window);
        }
        true
    }

    pub(super) fn handle_favicon_loaded(
        &mut self,
        host: String,
        image: Arc<RenderImage>,
        epoch: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.config.privacy.fetch_link_previews || epoch < self.media.link_media_epoch {
            cx.drop_image(image, Some(window));
            return;
        }
        if !list_has_link_host(self.list_state.rows(), &host) {
            self.media.requested_favicon_hosts.remove(&host);
            cx.drop_image(image, Some(window));
            return;
        }
        self.cache_favicon(host, image, Some(window), cx);
        cx.notify();
    }

    pub(super) fn handle_link_preview_loaded(
        &mut self,
        url: String,
        preview: LinkPreviewRender,
        epoch: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.config.privacy.fetch_link_previews
            || !self.popup_visible
            || epoch < self.media.link_media_epoch
            || !should_cache_link_preview(
                self.list_state.selected_id(),
                self.selected_item.as_ref(),
                self.list_state.rows(),
                &url,
            )
        {
            if let Some(og) = preview.og_image {
                cx.drop_image(og, Some(window));
            }
            return;
        }
        self.cache_link_preview(url, preview, Some(window), cx);
        self.sync_preview_input(Some(window), cx);
        cx.notify();
    }

    pub(super) fn cache_image_thumbnail(
        &mut self,
        blob_id: BlobId,
        image: Arc<RenderImage>,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let (replaced, evicted) = self.media.image_thumbnails.insert(blob_id, image);
        if let Some(old_img) = replaced {
            cx.drop_image(old_img, window.as_deref_mut());
        }
        if let Some((evicted_id, evicted_img)) = evicted {
            self.media.requested_thumbnails.remove(&evicted_id);
            cx.drop_image(evicted_img, window);
        }
    }

    pub(super) fn cache_favicon(
        &mut self,
        host: String,
        image: Arc<RenderImage>,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let (replaced, evicted) = self.media.favicons.insert(host, image);
        if let Some(old_img) = replaced {
            cx.drop_image(old_img, window.as_deref_mut());
        }
        if let Some((evicted_host, evicted_img)) = evicted {
            self.media.requested_favicon_hosts.remove(&evicted_host);
            cx.drop_image(evicted_img, window);
        }
    }

    pub(super) fn cache_link_preview(
        &mut self,
        url: String,
        preview: LinkPreviewRender,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let (replaced, evicted) = self.media.link_previews.insert(url, preview);
        if let Some(old_preview) = replaced
            && let Some(og) = old_preview.og_image
        {
            cx.drop_image(og, window.as_deref_mut());
        }
        if let Some((_, evicted_preview)) = evicted
            && let Some(og) = evicted_preview.og_image
        {
            cx.drop_image(og, window);
        }
    }

    pub(super) fn clear_image_thumbnails(
        &mut self,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        for (_, old_img) in self.media.image_thumbnails.drain() {
            cx.drop_image(old_img, window.as_deref_mut());
        }
        self.media.requested_thumbnails.clear();
    }

    pub(super) fn clear_link_previews(
        &mut self,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        for (_, old_preview) in self.media.link_previews.drain() {
            if let Some(og) = old_preview.og_image {
                cx.drop_image(og, window.as_deref_mut());
            }
        }
    }

    pub(super) fn clear_link_media(
        &mut self,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        for (_, old_img) in self.media.favicons.drain() {
            cx.drop_image(old_img, window.as_deref_mut());
        }
        self.clear_link_previews(window, cx);
        self.media.requested_favicon_hosts.clear();
    }

    /// Releases GPU textures for items removed by single delete, partial clear, or retention.
    pub(super) fn prune_stale_list_media(
        &mut self,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let mut live_blobs: HashSet<&BlobId> = HashSet::new();
        let mut live_hosts: HashSet<&str> = HashSet::new();
        for row in self.list_state.rows() {
            let ListRow::Entry(entry) = row else {
                continue;
            };
            if let Some(blob_id) = entry.image_blob_id.as_ref() {
                live_blobs.insert(blob_id);
            }
            if let Some(host) = entry.link_host.as_deref() {
                live_hosts.insert(host);
            }
        }

        for (_, stale_thumb) in self
            .media
            .image_thumbnails
            .retain_and_collect_removed(|id| live_blobs.contains(id))
        {
            cx.drop_image(stale_thumb, window.as_deref_mut());
        }
        self.media
            .requested_thumbnails
            .retain(|id| live_blobs.contains(id));

        for (_, stale_fav) in self
            .media
            .favicons
            .retain_and_collect_removed(|host| live_hosts.contains(host.as_str()))
        {
            cx.drop_image(stale_fav, window.as_deref_mut());
        }
        self.media
            .requested_favicon_hosts
            .retain(|host| live_hosts.contains(host.as_str()));

        let rows = self.list_state.rows();
        for (_, stale_preview) in self
            .media
            .link_previews
            .retain_and_collect_removed(|url| live_row_matches_link_url(rows, url))
        {
            if let Some(og) = stale_preview.og_image {
                cx.drop_image(og, window.as_deref_mut());
            }
        }
    }

    pub(super) fn request_missing_list_media(&mut self) {
        if !self.popup_visible {
            return;
        }
        let rows = self.list_state.rows();
        if rows.is_empty() {
            return;
        }

        let (scroll_top_row, visible_rows, deferred_target) = {
            let scroll_state = std::cell::RefCell::borrow(&self.list_scroll.0);
            let scroll_y = (-f32::from(scroll_state.base_handle.offset().y)).max(0.0);
            let row_height = LIST_ROW_HEIGHT_PX.max(1.0);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let top_row = (scroll_y / row_height).floor() as usize;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let visible = scroll_state
                .last_item_size
                .map_or(DEFAULT_VISIBLE_ROWS, |sz| {
                    ((f32::from(sz.item.height) / row_height).ceil() as usize).max(1)
                });
            let deferred = scroll_state
                .deferred_scroll_to_item
                .map(|target| target.item_index);
            (top_row, visible, deferred)
        };

        let window_bands =
            compute_media_request_window(rows.len(), scroll_top_row, visible_rows, deferred_target);
        let (missing_thumbs, missing_favicons) = collect_missing_media_requests(
            rows,
            &window_bands,
            self.config.privacy.fetch_link_previews,
            (
                &self.media.image_thumbnails,
                &mut self.media.requested_thumbnails,
            ),
            (
                &self.media.favicons,
                &mut self.media.requested_favicon_hosts,
            ),
        );

        if !missing_thumbs.is_empty() {
            (self.send_command)(UiCommand::RequestImageThumbnails(missing_thumbs));
        }
        if !missing_favicons.is_empty() {
            (self.send_command)(UiCommand::RequestLinkFavicons(missing_favicons));
        }
    }
}
