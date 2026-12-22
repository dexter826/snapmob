use std::time::Duration;

use gpui::{ClipboardItem, Context, ScrollStrategy, Window};
use snapmob_core::{
    config::Config,
    domain::{BlobId, ClipId, ClipItem, ClipPayload},
    ports::HotkeyBackendKind,
    services::UpdateCheckOutcome,
};

use super::MainPopupView;
use crate::{
    coordinator::{
        AppStateSnapshot, LinkPreviewRender, NotificationKind, UiCommand, UiEvent, UiNotification,
    },
    ui::components::{
        clip_list::scroll_target_for_row,
        preview_pane::{ImagePreviewState, MAX_TEXT_PREVIEW_BYTES},
    },
    ui::views::settings::UpdateCheckUiState,
};

fn truncate_utf8_preview(text: &str, max_bytes: usize) -> (&str, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

pub(super) fn preview_text_for_item(
    item: Option<&ClipItem>,
    link_preview: Option<&LinkPreviewRender>,
) -> Option<(String, bool)> {
    let item = item?;
    match &item.payload {
        ClipPayload::Text { text, .. } => {
            let (display, truncated) = truncate_utf8_preview(text, MAX_TEXT_PREVIEW_BYTES);
            Some((display.to_owned(), truncated))
        }
        ClipPayload::Link { url } => {
            if link_preview.and_then(|lp| lp.og_image.as_ref()).is_some() {
                None
            } else {
                Some((url.as_str().to_owned(), false))
            }
        }
        ClipPayload::Email { address } => Some((address.as_str().to_owned(), false)),
        ClipPayload::Color { .. } | ClipPayload::Image { .. } | ClipPayload::File { .. } => None,
    }
}

/// Maps a coordinator update-check outcome to the Settings status to store
/// plus the notification to show, if any. Automatic failures and automatic
/// up-to-date results stay silent; an available update always notifies.
#[must_use]
pub(super) fn update_ui_for_check_outcome(
    manual: bool,
    outcome: &UpdateCheckOutcome,
) -> (UpdateCheckUiState, Option<UiNotification>) {
    match outcome {
        UpdateCheckOutcome::UpToDate => (
            UpdateCheckUiState::UpToDate,
            manual.then(|| UiNotification::info("You're on the latest version.")),
        ),
        UpdateCheckOutcome::Available(release) => (
            UpdateCheckUiState::Available {
                version: release.version_text.clone(),
                url: release.html_url.clone(),
            },
            Some(UiNotification::info(format!(
                "SnapMOB {} is available — open Settings to download",
                release.version_text
            ))),
        ),
        UpdateCheckOutcome::Failed => (
            UpdateCheckUiState::Failed,
            manual.then(|| {
                UiNotification::error("Could not check for updates. Check your connection.")
            }),
        ),
    }
}

/// Returns how long a transient footer notification stays visible before auto-dismissing.
#[must_use]
pub const fn notification_dismiss_duration(kind: NotificationKind) -> Duration {
    match kind {
        NotificationKind::Info => Duration::from_secs(4),
        NotificationKind::Warning | NotificationKind::Error => Duration::from_secs(7),
    }
}

/// Returns whether hiding the popup should clear the current notification.
/// Notifications that arrived while hidden stay preserved until the user opens the popup.
#[must_use]
pub const fn should_clear_notification_on_hide(seen_while_visible: bool) -> bool {
    seen_while_visible
}

pub(super) fn should_refresh_metadata_only(
    was_reset: bool,
    prev_selected: Option<ClipId>,
    next_selected: Option<ClipId>,
    selected_item: Option<&ClipItem>,
    image_preview: &ImagePreviewState,
) -> bool {
    if was_reset || next_selected != prev_selected {
        return false;
    }
    let Some(id) = next_selected else {
        return false;
    };
    let Some(item) = selected_item else {
        return false;
    };
    if item.id != id {
        return false;
    }
    if matches!(item.payload, ClipPayload::Image { .. })
        && !matches!(image_preview, ImagePreviewState::Ready(_))
    {
        return false;
    }
    true
}

impl MainPopupView {
    pub fn handle_ui_event(&mut self, event: UiEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            UiEvent::StateUpdated(snapshot) => {
                self.apply_snapshot(snapshot, window, cx);
            }
            UiEvent::ConfigUpdated {
                config,
                active_hotkey_backend,
            } => {
                self.handle_config_updated(config, active_hotkey_backend, window, cx);
            }
            UiEvent::SelectedItemLoaded {
                request_id,
                item,
                preserve_preview,
            } => {
                if request_id != self.selection_request_id {
                    return;
                }
                self.selected_item = item;
                let should_clear_preview = self.selected_item.as_ref().is_none_or(|loaded| {
                    !preserve_preview && !matches!(loaded.payload, ClipPayload::Image { .. })
                });
                if should_clear_preview {
                    self.replace_image_preview(ImagePreviewState::Loading, Some(window), cx);
                }
                self.sync_preview_input(Some(window), cx);
                cx.notify();
            }
            UiEvent::PreviewDecoded {
                request_id,
                blob_id,
                image,
            } => {
                if !self.popup_visible || request_id != self.selection_request_id {
                    return;
                }
                if !self.selected_image_matches(&blob_id) {
                    return;
                }
                self.replace_image_preview(ImagePreviewState::Ready(image), Some(window), cx);
                cx.notify();
            }
            UiEvent::PreviewFailed {
                request_id,
                blob_id,
            } => {
                self.handle_preview_failed(request_id, &blob_id, window, cx);
            }
            UiEvent::ImageThumbnailLoaded { blob_id, image } => {
                self.cache_image_thumbnail(blob_id, image, Some(window), cx);
                cx.notify();
            }
            UiEvent::ImageThumbnailFailed { blob_id } => {
                self.media.requested_thumbnails.insert(blob_id);
            }
            UiEvent::FaviconLoaded { host, image, epoch } => {
                self.handle_favicon_loaded(host, image, epoch, window, cx);
            }
            UiEvent::LinkPreviewLoaded {
                url,
                preview,
                epoch,
            } => {
                self.handle_link_preview_loaded(url, preview, epoch, window, cx);
            }
            UiEvent::IconResolved { icon_key, icon } => {
                if self.cache_source_icon(icon_key, &icon, Some(window), cx) {
                    cx.notify();
                }
            }
            UiEvent::ActiveTargetResolved {
                target,
                display_name,
            } => {
                if self.active_target == target {
                    self.active_target_name = display_name;
                    cx.notify();
                }
            }
            UiEvent::PasteCompleted { notification, .. } => {
                if let Some(notice) = notification {
                    self.set_notification(notice, cx);
                }
            }
            UiEvent::PauseChanged { is_paused } => {
                self.is_paused = is_paused;
                cx.notify();
            }
            UiEvent::UpdateCheckCompleted { manual, outcome } => {
                self.handle_update_check_completed(manual, &outcome, cx);
            }
            UiEvent::Notification(notice) => {
                self.set_notification(notice, cx);
            }
        }
    }

    fn handle_preview_failed(
        &mut self,
        request_id: u64,
        blob_id: &BlobId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.popup_visible || request_id != self.selection_request_id {
            return;
        }
        if self.selected_image_matches(blob_id) {
            self.replace_image_preview(ImagePreviewState::Failed, Some(window), cx);
            cx.notify();
        }
    }

    fn handle_update_check_completed(
        &mut self,
        manual: bool,
        outcome: &UpdateCheckOutcome,
        cx: &mut Context<Self>,
    ) {
        let (status, notice) = update_ui_for_check_outcome(manual, outcome);
        self.settings_state.update_status = status;
        if let Some(notice) = notice {
            self.set_notification(notice, cx);
        }
        cx.notify();
    }

    fn handle_config_updated(
        &mut self,
        config: Config,
        active_hotkey_backend: Option<HotkeyBackendKind>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev_link_previews = self.config.privacy.fetch_link_previews;
        self.appearance.update_config(config.appearance);
        self.config = config;
        self.active_hotkey_backend = active_hotkey_backend;
        self.settings_state
            .sync_numeric_inputs_from_config(&self.config, window, cx);
        if prev_link_previews && !self.config.privacy.fetch_link_previews {
            self.clear_link_media(Some(window), cx);
            self.sync_preview_input(Some(window), cx);
        } else if !prev_link_previews && self.config.privacy.fetch_link_previews {
            self.media.requested_favicon_hosts.clear();
            self.request_missing_list_media();
            if self.popup_visible
                && let Some(selected_id) = self.list_state.selected_id()
            {
                self.request_selected_detail(Some(selected_id), true, Some(window), cx);
            }
        }
        cx.notify();
    }

    fn selected_image_matches(&self, blob_id: &BlobId) -> bool {
        self.selected_item.as_ref().is_some_and(|item| {
            matches!(
                &item.payload,
                ClipPayload::Image { blob_id: cur, .. } if cur == blob_id
            )
        })
    }

    pub(super) fn replace_image_preview(
        &mut self,
        next: ImagePreviewState,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if let ImagePreviewState::Ready(old) =
            std::mem::replace(&mut self.media.image_preview, next)
        {
            cx.drop_image(old, window);
        }
    }

    fn apply_snapshot(
        &mut self,
        snapshot: AppStateSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev_selected = self.list_state.selected_id();
        self.total_items = snapshot.total_items;
        self.is_paused = snapshot.is_paused;
        self.appearance.update_config(snapshot.appearance);

        let was_reset = self.reset_selection_on_next_snapshot;
        let preserve = if was_reset {
            self.reset_selection_on_next_snapshot = false;
            None
        } else {
            prev_selected
        };
        self.list_state.set_rows(snapshot.rows, preserve);

        if snapshot.link_media_epoch > self.media.link_media_epoch {
            self.media.link_media_epoch = snapshot.link_media_epoch;
            self.clear_link_media(Some(window), cx);
        }

        if self.total_items == 0 && self.list_state.rows().is_empty() {
            self.clear_image_thumbnails(Some(window), cx);
            self.clear_link_media(Some(window), cx);
        } else {
            if snapshot.is_unfiltered {
                self.prune_stale_list_media(Some(window), cx);
            }
            self.request_missing_list_media();
        }

        let next_selected = self.list_state.selected_id();
        if self.popup_visible {
            let metadata_only = should_refresh_metadata_only(
                was_reset,
                prev_selected,
                next_selected,
                self.selected_item.as_ref(),
                &self.media.image_preview,
            );
            self.request_selected_detail(next_selected, metadata_only, Some(window), cx);
        } else {
            self.selected_item = None;
            self.replace_image_preview(ImagePreviewState::Loading, Some(window), cx);
            self.sync_preview_input(Some(window), cx);
        }

        if was_reset {
            self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
        } else if next_selected != prev_selected
            && let Some(row_idx) = self.list_state.selected_row_index()
        {
            let target = scroll_target_for_row(self.list_state.rows(), row_idx);
            let strategy = if target == 0 {
                ScrollStrategy::Top
            } else {
                ScrollStrategy::Center
            };
            self.list_scroll.scroll_to_item(target, strategy);
        }

        cx.notify();
    }

    pub(super) fn request_selected_detail(
        &mut self,
        id: Option<ClipId>,
        refresh_metadata_only: bool,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.selection_request_id = self.selection_request_id.wrapping_add(1);
        if !refresh_metadata_only {
            self.replace_image_preview(ImagePreviewState::Loading, window.as_deref_mut(), cx);
        }

        let Some(id) = id else {
            self.selected_item = None;
            self.sync_preview_input(window, cx);
            return;
        };

        (self.send_command)(UiCommand::SelectItem {
            id,
            request_id: self.selection_request_id,
            refresh_metadata_only,
        });
    }

    pub(super) fn sync_preview_input(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let link_preview = self
            .selected_item
            .as_ref()
            .and_then(|item| match &item.payload {
                ClipPayload::Link { url } => self.media.link_previews.get(url.as_str()),
                _ => None,
            });
        let next_text = preview_text_for_item(self.selected_item.as_ref(), link_preview)
            .map(|(text, _)| text)
            .unwrap_or_default();
        if next_text == self.last_preview_input_text {
            return;
        }
        let Some(window) = window else {
            return;
        };
        self.last_preview_input_text.clone_from(&next_text);
        self.preview_input
            .update(cx, |state, cx| state.set_value(next_text, window, cx));
    }

    pub(super) fn copy_preview_text(&mut self, value: String, cx: &mut Context<Self>) {
        let notice = UiNotification::info(format!("Copied {value}"));
        cx.write_to_clipboard(ClipboardItem::new_string(value));
        self.set_notification(notice, cx);
    }

    pub(super) fn clear_preview_on_hide(
        &mut self,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.selection_request_id = self.selection_request_id.wrapping_add(1);
        self.selected_item = None;
        self.replace_image_preview(ImagePreviewState::Loading, window.as_deref_mut(), cx);
        self.clear_link_previews(window.as_deref_mut(), cx);
        self.sync_preview_input(window, cx);
    }

    pub(super) fn clear_notification(&mut self) {
        self.notification.current = None;
        self.notification.seen_while_visible = false;
        self.notification.generation = self.notification.generation.wrapping_add(1);
    }

    pub(super) fn set_notification(&mut self, notice: UiNotification, cx: &mut Context<Self>) {
        let duration = notification_dismiss_duration(notice.kind);
        self.notification.current = Some(notice);
        self.notification.generation = self.notification.generation.wrapping_add(1);
        if self.popup_visible {
            self.notification.seen_while_visible = true;
            Self::schedule_notification_dismiss(self.notification.generation, duration, cx);
        } else {
            self.notification.seen_while_visible = false;
        }
        cx.notify();
    }

    pub(super) fn schedule_notification_dismiss(
        generation: u64,
        duration: Duration,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(duration).await;
            let _ = this.update(cx, |view, cx| {
                if view.notification.generation == generation {
                    view.clear_notification();
                    cx.notify();
                }
            });
        })
        .detach();
    }
}
