use std::{
    path::Path,
    sync::{Arc, atomic::Ordering},
};

use snapmob_core::{
    domain::{BlobId, HttpUrl},
    ports::{AppInfoProvider as _, IconCache as _},
};

use super::{
    protocol::UiEvent,
    worker::{WorkerBlobStore as _, WorkerPorts, WorkerState},
};
use crate::render_image::rgba_to_render_image;

pub(super) const MAX_THUMBNAIL_BATCH: usize = 16;
const MAX_FAVICON_BATCH: usize = 32;

impl<P: WorkerPorts> WorkerState<'_, P> {
    pub(super) fn decode_selected_preview(&self, request_id: u64, blob_id: BlobId) {
        let Some(service) = self.storage.as_ref() else {
            self.emit(UiEvent::PreviewFailed {
                request_id,
                blob_id,
            });
            return;
        };
        match service.blobs().decode_preview_cached(&blob_id) {
            Ok(image) => {
                if let Some(render_image) = rgba_to_render_image(&image) {
                    self.emit(UiEvent::PreviewDecoded {
                        request_id,
                        blob_id,
                        image: render_image,
                    });
                } else {
                    tracing::warn!(
                        "failed to convert decoded preview {} to RenderImage",
                        blob_id.as_str()
                    );
                    self.emit(UiEvent::PreviewFailed {
                        request_id,
                        blob_id,
                    });
                }
            }
            Err(err) => {
                tracing::warn!("failed to decode preview {}: {err}", blob_id.as_str());
                self.emit(UiEvent::PreviewFailed {
                    request_id,
                    blob_id,
                });
            }
        }
    }

    pub(super) fn resolve_source_icon(&mut self, icon_key: String, exe_path: Option<&Path>) {
        match self.icons.read(&icon_key) {
            Ok(Some(icon)) => {
                self.emit(UiEvent::IconResolved {
                    icon_key,
                    icon: Arc::new(icon),
                });
                return;
            }
            Ok(None) => {}
            Err(err) => {
                tracing::debug!(error = %err, "icon cache read failed");
            }
        }

        let Some(exe_path) = exe_path else {
            return;
        };
        match self.app_info.extract_icon_rgba_32(exe_path) {
            Ok(Some(icon)) => {
                if let Err(err) = self.icons.write(&icon_key, &icon) {
                    tracing::debug!(error = %err, "icon cache write failed");
                }
                self.emit(UiEvent::IconResolved {
                    icon_key,
                    icon: Arc::new(icon),
                });
            }
            Ok(None) => {}
            Err(err) => {
                tracing::debug!(error = %err, "icon extraction failed");
            }
        }
    }

    pub(super) fn handle_request_image_thumbnails(&mut self, blob_ids: Vec<BlobId>) {
        if !self.ensure_storage_open() {
            return;
        }
        let Some(service) = self.storage.as_ref() else {
            return;
        };
        for blob_id in blob_ids.into_iter().take(MAX_THUMBNAIL_BATCH) {
            if self.shutdown_flag.load(Ordering::Acquire) {
                break;
            }
            match service.blobs().decode_thumbnail_cached(&blob_id) {
                Ok(thumb) => {
                    if let Some(image) = rgba_to_render_image(&thumb) {
                        self.emit(UiEvent::ImageThumbnailLoaded { blob_id, image });
                    } else {
                        tracing::warn!(
                            "failed to convert decoded thumbnail {} to RenderImage",
                            blob_id.as_str()
                        );
                        self.emit(UiEvent::ImageThumbnailFailed { blob_id });
                    }
                }
                Err(err) => {
                    tracing::debug!("failed to decode thumbnail {}: {err}", blob_id.as_str());
                    self.emit(UiEvent::ImageThumbnailFailed { blob_id });
                }
            }
        }
    }

    pub(super) fn handle_request_link_favicons(&self, hosts: Vec<String>) {
        if !self.config.privacy.fetch_link_previews {
            return;
        }
        let Some(link_worker) = self.link_worker.as_ref() else {
            return;
        };
        for host in hosts.into_iter().take(MAX_FAVICON_BATCH) {
            link_worker.request_favicon(host);
        }
    }

    pub(super) fn request_selected_link_preview(&self, host: String, url: HttpUrl) {
        if !self.config.privacy.fetch_link_previews {
            return;
        }
        if let Some(link_worker) = self.link_worker.as_ref() {
            link_worker.request_page(url, host);
        }
    }
}
