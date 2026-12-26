use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use snapmob_core::{
    domain::{
        ClipId, ClipItem, ClipPayload, LinkPreviewScope, TypeFilter, classify_link_preview_scope,
        extract_host_lowercase,
    },
    ports::{
        AppInfoProvider as _, BlobStore as _, ClipboardEvent, DeleteAllScope,
        HistoryRepository as _, IconCache as _, InsertError, PasteContent, PasteEngine as _,
        PasteOutcome, ShellLauncher as _,
    },
    services::{IngestError, IngestOutcome, UpdateCheckOutcome},
};
use snapmob_platform::WindowTarget;

use super::{
    catalog::RetentionScheduler,
    notification_for_paste_outcome, now_unix_ms,
    protocol::{PasteMode, UiCommand, UiEvent, UiNotification},
    should_surface_paste_notice,
    worker::{RetentionMode, WorkerBackend, WorkerBlobStore as _, WorkerPorts, WorkerState},
};

const STORAGE_UNAVAILABLE_NOTICE: &str = "Clipboard storage is temporarily unavailable";
const ITEM_UNAVAILABLE_NOTICE: &str = "Clipboard item is no longer available";

impl<P: WorkerPorts> WorkerState<'_, P> {
    fn handle_select_item(&mut self, id: ClipId, request_id: u64, refresh_metadata_only: bool) {
        if !self.ensure_storage_open() {
            self.emit(UiEvent::SelectedItemLoaded {
                request_id,
                item: None,
                preserve_preview: refresh_metadata_only,
            });
            return;
        }
        let item = {
            let Some(service) = self.storage.as_ref() else {
                self.emit(UiEvent::SelectedItemLoaded {
                    request_id,
                    item: None,
                    preserve_preview: refresh_metadata_only,
                });
                return;
            };
            match service.repository().get(id) {
                Ok(item) => item,
                Err(err) => {
                    tracing::warn!("failed to load clip {}: {err}", id.value());
                    self.emit(UiEvent::SelectedItemLoaded {
                        request_id,
                        item: None,
                        preserve_preview: refresh_metadata_only,
                    });
                    let _ = self.handle_storage_error(&err);
                    return;
                }
            }
        };

        let preview_blob_id = (!refresh_metadata_only)
            .then(|| {
                item.as_ref().and_then(|loaded| match &loaded.payload {
                    ClipPayload::Image { blob_id, .. } => Some(blob_id.clone()),
                    _ => None,
                })
            })
            .flatten();
        let icon_lookup = (!refresh_metadata_only)
            .then(|| {
                item.as_ref().and_then(|loaded| {
                    loaded
                        .source_app
                        .icon_key
                        .clone()
                        .map(|key| (key, loaded.source_app.exe_path.clone()))
                })
            })
            .flatten();
        let link_lookup = self
            .config
            .privacy
            .fetch_link_previews
            .then(|| {
                item.as_ref().and_then(|loaded| match &loaded.payload {
                    ClipPayload::Link { url } => {
                        let host = extract_host_lowercase(url)?;
                        (classify_link_preview_scope(url) != LinkPreviewScope::Blocked)
                            .then(|| (host, url.clone()))
                    }
                    _ => None,
                })
            })
            .flatten();

        self.emit(UiEvent::SelectedItemLoaded {
            request_id,
            item,
            preserve_preview: refresh_metadata_only,
        });

        if let Some(blob_id) = preview_blob_id {
            self.decode_selected_preview(request_id, blob_id);
        }

        if let Some((host, url)) = link_lookup {
            self.request_selected_link_preview(host, url);
        }

        if let Some((icon_key, exe_path)) = icon_lookup {
            self.resolve_source_icon(icon_key, exe_path.as_deref());
        }
    }

    fn write_item_to_clipboard(&mut self, id: ClipId, mode: PasteMode) -> Result<bool, String> {
        if !self.ensure_storage_open() {
            return Err(STORAGE_UNAVAILABLE_NOTICE.to_owned());
        }
        let item = {
            let Some(service) = self.storage.as_ref() else {
                return Err(STORAGE_UNAVAILABLE_NOTICE.to_owned());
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

        let write_result = match (&item.payload, mode) {
            (ClipPayload::Text { text, .. }, PasteMode::Default) => {
                self.paste_engine.write_clipboard(PasteContent::Text(text))
            }
            (ClipPayload::Link { url }, PasteMode::Default) => self
                .paste_engine
                .write_clipboard(PasteContent::Text(url.raw())),
            (ClipPayload::Email { address }, PasteMode::Default) => self
                .paste_engine
                .write_clipboard(PasteContent::Text(address.raw())),
            (ClipPayload::Color(color), PasteMode::Default) => self
                .paste_engine
                .write_clipboard(PasteContent::Text(color.raw())),
            (ClipPayload::File { paths, .. }, PasteMode::Default) => self
                .paste_engine
                .write_clipboard(PasteContent::Files(paths)),
            (ClipPayload::File { paths, .. }, PasteMode::FilePaths) => self
                .paste_engine
                .write_clipboard(PasteContent::FilePaths(paths)),
            (ClipPayload::Image { blob_id, .. }, PasteMode::Default) => {
                let Some(service) = self.storage.as_ref() else {
                    return Err(STORAGE_UNAVAILABLE_NOTICE.to_owned());
                };
                let image = service
                    .blobs()
                    .read(blob_id)
                    .map_err(|err| format!("Could not read clipboard image: {err}"))?;
                self.paste_engine
                    .write_clipboard(PasteContent::Image(&image))
            }
            (_, PasteMode::FilePaths) => {
                return Err("Paste File Paths is only available for file entries".to_owned());
            }
        };

        write_result.map_err(|err| format!("Could not write to clipboard: {err}"))?;

        if let Some(service) = self.storage.as_mut() {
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
        if let Some(service) = self.storage.as_ref() {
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
            Ok(false) => {
                self.emit(UiEvent::PasteCompleted {
                    notification: Some(UiNotification::info(ITEM_UNAVAILABLE_NOTICE)),
                    surface_popup: true,
                });
            }
            Err(message) => {
                self.emit(UiEvent::PasteCompleted {
                    notification: Some(UiNotification::error(message)),
                    surface_popup: true,
                });
            }
        }
    }

    fn handle_copy_only_command(&mut self, id: ClipId) {
        if let Some(service) = self.storage.as_ref() {
            service.blobs().shrink_cache_on_hide();
        }
        match self.write_item_to_clipboard(id, PasteMode::Default) {
            Ok(true) => {
                self.publish_state();
                self.emit(UiEvent::Notification(UiNotification::info(
                    "Copied to clipboard",
                )));
            }
            Ok(false) => {
                self.emit(UiEvent::Notification(UiNotification::info(
                    ITEM_UNAVAILABLE_NOTICE,
                )));
            }
            Err(message) => {
                self.emit(UiEvent::Notification(UiNotification::error(message)));
            }
        }
    }

    fn handle_copy_text(&self, text: &str) {
        match self.paste_engine.write_clipboard(PasteContent::Text(text)) {
            Ok(()) => {
                self.emit(UiEvent::Notification(UiNotification::info(format!(
                    "Copied {text}"
                ))));
            }
            Err(err) => {
                tracing::warn!(error = %err, "could not write text to clipboard");
                self.emit(UiEvent::Notification(UiNotification::error(format!(
                    "Could not write to clipboard: {err}"
                ))));
            }
        }
    }

    fn load_item_for_action(&mut self, id: ClipId, action_name: &str) -> Option<ClipItem> {
        if !self.ensure_storage_open() {
            self.emit(UiEvent::Notification(UiNotification::error(
                STORAGE_UNAVAILABLE_NOTICE,
            )));
            return None;
        }
        let item = {
            let service = self.storage.as_ref()?;
            match service.repository().get(id) {
                Ok(item) => item,
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        clip_id = id.value(),
                        action = action_name,
                        "failed to load clipboard item"
                    );
                    if !self.handle_storage_error(&err) {
                        self.emit(UiEvent::Notification(UiNotification::error(
                            "Could not load clipboard item",
                        )));
                    }
                    return None;
                }
            }
        };
        if item.is_none() {
            self.emit(UiEvent::Notification(UiNotification::info(
                ITEM_UNAVAILABLE_NOTICE,
            )));
        }
        item
    }

    fn handle_open_item_url(&mut self, id: ClipId) {
        let Some(item) = self.load_item_for_action(id, "OpenItemUrl") else {
            return;
        };
        match item.payload {
            ClipPayload::Link { url } => {
                if let Err(err) = self.shell_launcher.open_url(&url) {
                    tracing::warn!(error = %err, "could not open link");
                    self.emit(UiEvent::Notification(UiNotification::error(
                        "Couldn't open the link.",
                    )));
                }
            }
            _ => {
                self.emit(UiEvent::Notification(UiNotification::warning(
                    "Selected clipboard item is not a link",
                )));
            }
        }
    }

    fn handle_reveal_item_in_explorer(&mut self, id: ClipId) {
        let Some(item) = self.load_item_for_action(id, "RevealItemInExplorer") else {
            return;
        };
        match item.payload {
            ClipPayload::File { paths, .. } => {
                if let Some(first) = paths.first() {
                    if let Err(err) = self.shell_launcher.reveal_in_explorer(first) {
                        tracing::warn!(error = %err, "could not reveal file in Explorer");
                        self.emit(UiEvent::Notification(UiNotification::error(format!(
                            "Could not reveal file in Explorer: {err}"
                        ))));
                    }
                } else {
                    self.emit(UiEvent::Notification(UiNotification::info(
                        "Clipboard item has no file path to reveal",
                    )));
                }
            }
            _ => {
                self.emit(UiEvent::Notification(UiNotification::warning(
                    "Selected clipboard item is not a file entry",
                )));
            }
        }
    }

    fn handle_delete_item(&mut self, id: ClipId) {
        if !self.ensure_storage_open() {
            self.emit(UiEvent::Notification(UiNotification::error(
                STORAGE_UNAVAILABLE_NOTICE,
            )));
            return;
        }
        let Some(service) = self.storage.as_mut() else {
            self.emit(UiEvent::Notification(UiNotification::error(
                STORAGE_UNAVAILABLE_NOTICE,
            )));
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
        if !self.ensure_storage_open() {
            self.emit(UiEvent::Notification(UiNotification::error(
                STORAGE_UNAVAILABLE_NOTICE,
            )));
            return;
        }
        let Some(service) = self.storage.as_mut() else {
            self.emit(UiEvent::Notification(UiNotification::error(
                STORAGE_UNAVAILABLE_NOTICE,
            )));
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
                if let Err(err) = self.icons.clear() {
                    tracing::warn!("failed to clear icon cache during delete_all: {err}");
                }
                if let Some(link_worker) = self.link_worker.as_ref() {
                    link_worker.clear_cache();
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
        if !self.ensure_storage_open() {
            self.emit(UiEvent::Notification(UiNotification::error(
                STORAGE_UNAVAILABLE_NOTICE,
            )));
            return;
        }
        let Some(service) = self.storage.as_mut() else {
            self.emit(UiEvent::Notification(UiNotification::error(
                STORAGE_UNAVAILABLE_NOTICE,
            )));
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
                if !self.handle_storage_error(&err) {
                    self.emit(UiEvent::Notification(UiNotification::error(
                        "Could not update pin state",
                    )));
                }
            }
        }
    }
}

impl<P: WorkerPorts> WorkerBackend for WorkerState<'_, P> {
    fn retention_scheduler(&self) -> &RetentionScheduler {
        &self.retention
    }

    fn storage_retry_after(&self, now: Instant) -> Option<Duration> {
        self.storage.time_until_retry(now)
    }

    fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    fn on_command(&mut self, command: UiCommand) -> bool {
        match command {
            UiCommand::PopupOpened { target } => {
                let _ = self.ensure_storage_open();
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
                if let Some(service) = self.storage.as_ref() {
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
            UiCommand::CopyText { text } => {
                self.handle_copy_text(&text);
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
                    tracing::warn!(error = %err, "could not open link");
                    self.emit(UiEvent::Notification(UiNotification::error(
                        "Couldn't open the link.",
                    )));
                }
            }
            UiCommand::OpenItemUrl { id } => {
                self.handle_open_item_url(id);
            }
            UiCommand::RevealItemInExplorer { id } => {
                self.handle_reveal_item_in_explorer(id);
            }
            UiCommand::RequestImageThumbnails(blob_ids) => {
                self.handle_request_image_thumbnails(blob_ids);
            }
            UiCommand::RequestLinkFavicons(hosts) => {
                self.handle_request_link_favicons(hosts);
            }
            UiCommand::PatchConfig(patch) => {
                self.handle_patch_config(patch);
            }
            UiCommand::CheckForUpdates { manual } => {
                self.handle_check_for_updates(manual);
            }
            #[cfg(test)]
            UiCommand::Shutdown => {
                self.on_shutdown();
                return false;
            }
        }
        true
    }

    fn on_update_check_finished(&mut self, outcome: UpdateCheckOutcome) {
        self.handle_update_check_finished(outcome);
    }

    fn on_clipboard_event(&mut self, event: ClipboardEvent) {
        if self.paused.load(Ordering::Acquire)
            || self
                .config
                .privacy
                .excluded_apps
                .iter()
                .any(|ex| ex.matches(&event.source_app.exe_name))
        {
            return;
        }
        if !self.ensure_storage_open() {
            return;
        }
        let max_image_mb = self.config.history.max_image_mb;
        let hmac_key = *self.hmac_key;
        let Some(service) = self.storage.as_mut() else {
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
                    let _ = self.flush_retention(RetentionMode::Background);
                }
            }
            Err(IngestError::Insert {
                error: InsertError::Unknown(ref storage_err),
                ref cleanup_failure,
            }) => {
                tracing::warn!("clip insert commit state unknown: {storage_err}; refreshing state");
                if let Some(failure) = cleanup_failure {
                    tracing::warn!(
                        blob_id = failure.blob_id.as_str(),
                        error = %failure.error,
                        "blob cleanup failed after unknown insert outcome"
                    );
                }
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
                ref cleanup_failure,
            }) => {
                tracing::warn!("clip insert uncommitted: {storage_err}");
                if let Some(failure) = cleanup_failure {
                    tracing::warn!(
                        blob_id = failure.blob_id.as_str(),
                        error = %failure.error,
                        "blob cleanup failed after uncommitted insert"
                    );
                }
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

    fn on_storage_retry_due(&mut self) {
        let _ = self.ensure_storage_open();
    }

    fn on_retention_due(&mut self) {
        let _ = self.flush_retention(RetentionMode::Background);
    }

    fn on_shutdown(&mut self) {
        // Cancel background children and stop watchers/hotkeys first so network I/O unwinds
        // concurrently while dirty retention flushes.
        if let Some(link_worker) = self.link_worker.as_ref() {
            link_worker.begin_shutdown();
        }
        self.begin_shutdown_update_check();
        drop(self.watcher.take());
        drop(self.hotkey.take());

        if self.retention.is_dirty() {
            // Never publish UI events during shutdown so worker.join() cannot deadlock on a
            // full UI channel.
            let _ = self.flush_retention(RetentionMode::Shutdown);
        }

        self.finish_shutdown_update_check();
        if let Some(mut link_worker) = self.link_worker.take() {
            link_worker.shutdown();
        }
    }
}
