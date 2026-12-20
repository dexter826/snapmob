use std::sync::Arc;

use gpui::{Context, RenderImage, Window};
use raymob_core::domain::{BlobId, HttpUrl, RgbaImage};

use super::MainPopupView;
use crate::{
    coordinator::{LinkPreviewRender, UiCommand},
    ui::{components::clip_list::ListRow, rgba_to_render_image},
};

const MAX_CACHED_ICONS: usize = 64;
const MAX_CACHED_THUMBNAILS: usize = 128;
const MAX_CACHED_FAVICONS: usize = 128;
const MAX_CACHED_LINK_PREVIEWS: usize = 48;
const MAX_THUMBNAIL_REQUEST_BATCH: usize = 32;
const MAX_FAVICON_REQUEST_BATCH: usize = 24;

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
        if self.media.icon_cache.len() >= MAX_CACHED_ICONS {
            for (_, old_icon) in self.media.icon_cache.drain() {
                cx.drop_image(old_icon, window.as_deref_mut());
            }
        }
        self.media.icon_cache.insert(icon_key, render_image);
        true
    }

    pub(super) fn handle_favicon_loaded(
        &mut self,
        host: String,
        image: Arc<RenderImage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.config.privacy.fetch_link_previews {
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.config.privacy.fetch_link_previews {
            if let Some(og) = preview.og_image {
                cx.drop_image(og, Some(window));
            }
            return;
        }
        self.cache_link_preview(url, preview, Some(window), cx);
        cx.notify();
    }

    pub(super) fn cache_image_thumbnail(
        &mut self,
        blob_id: BlobId,
        image: Arc<RenderImage>,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if self.media.image_thumbnails.len() >= MAX_CACHED_THUMBNAILS
            && !self.media.image_thumbnails.contains_key(&blob_id)
        {
            for (old_id, old_img) in self.media.image_thumbnails.drain() {
                self.media.requested_thumbnails.remove(&old_id);
                cx.drop_image(old_img, window.as_deref_mut());
            }
        }
        if let Some(old_img) = self.media.image_thumbnails.insert(blob_id, image) {
            cx.drop_image(old_img, window);
        }
    }

    pub(super) fn cache_favicon(
        &mut self,
        host: String,
        image: Arc<RenderImage>,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if self.media.favicons.len() >= MAX_CACHED_FAVICONS
            && !self.media.favicons.contains_key(&host)
        {
            for (old_host, old_img) in self.media.favicons.drain() {
                self.media.requested_favicon_hosts.remove(&old_host);
                cx.drop_image(old_img, window.as_deref_mut());
            }
        }
        if let Some(old_img) = self.media.favicons.insert(host, image) {
            cx.drop_image(old_img, window);
        }
    }

    pub(super) fn cache_link_preview(
        &mut self,
        url: String,
        preview: LinkPreviewRender,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if self.media.link_previews.len() >= MAX_CACHED_LINK_PREVIEWS
            && !self.media.link_previews.contains_key(&url)
        {
            for (_, old_preview) in self.media.link_previews.drain() {
                if let Some(og) = old_preview.og_image {
                    cx.drop_image(og, window.as_deref_mut());
                }
            }
        }
        if let Some(old_preview) = self.media.link_previews.insert(url, preview)
            && let Some(og) = old_preview.og_image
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

    pub(super) fn clear_link_media(
        &mut self,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        for (_, old_img) in self.media.favicons.drain() {
            cx.drop_image(old_img, window.as_deref_mut());
        }
        for (_, old_preview) in self.media.link_previews.drain() {
            if let Some(og) = old_preview.og_image {
                cx.drop_image(og, window.as_deref_mut());
            }
        }
        self.media.requested_favicon_hosts.clear();
    }

    pub(super) fn request_missing_list_media(&mut self) {
        let mut missing_thumbs: Vec<BlobId> = Vec::new();
        let mut missing_favicons: Vec<(String, HttpUrl)> = Vec::new();
        let fetch_links = self.config.privacy.fetch_link_previews;

        for row in self.list_state.rows() {
            let ListRow::Entry(entry) = row else {
                continue;
            };
            if missing_thumbs.len() < MAX_THUMBNAIL_REQUEST_BATCH
                && let Some(blob_id) = entry.image_blob_id.as_ref()
                && !self.media.image_thumbnails.contains_key(blob_id)
                && self.media.requested_thumbnails.insert(blob_id.clone())
            {
                missing_thumbs.push(blob_id.clone());
            }
            if fetch_links
                && missing_favicons.len() < MAX_FAVICON_REQUEST_BATCH
                && let (Some(host), Some(url)) = (entry.link_host.as_ref(), entry.link_url.as_ref())
                && !self.media.favicons.contains_key(host)
                && self.media.requested_favicon_hosts.insert(host.clone())
            {
                missing_favicons.push((host.clone(), url.clone()));
            }
        }

        if !missing_thumbs.is_empty() {
            (self.send_command)(UiCommand::RequestImageThumbnails(missing_thumbs));
        }
        if !missing_favicons.is_empty() {
            (self.send_command)(UiCommand::RequestLinkFavicons(missing_favicons));
        }
    }
}
