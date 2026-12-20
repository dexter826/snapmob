use std::time::Duration;

use raymob_core::domain::{
    BlobId, ClipId, ClipItem, ClipPayload, ContentHash, ContentType, ExeName, RgbaImage,
    SourceAppInfo,
};

use super::{
    ActiveOverlay, DeleteTriggerOutcome, EscapeOutcome,
    events::should_refresh_metadata_only,
    footer_shows_actions,
    media::{BoundedImageCache, BoundedKeySet, compute_media_request_window},
    notification_dismiss_duration, resolve_delete_shortcut, resolve_escape_action,
    resolve_overlay_dismiss, should_clear_notification_on_hide, should_render_settings_body,
};
use crate::{
    coordinator::NotificationKind,
    ui::{components::preview_pane::ImagePreviewState, rgba_to_render_image},
};

fn sample_image_item(id: i64) -> ClipItem {
    ClipItem {
        id: ClipId::new(id).expect("positive id"),
        content_hash: ContentHash::new([1u8; 32]),
        content_type: ContentType::Image,
        payload: ClipPayload::Image {
            blob_id: BlobId::new("blob-img-1").expect("valid blob id"),
            width: 2,
            height: 2,
            byte_size: 16,
        },
        source_app: SourceAppInfo {
            exe_name: ExeName::parse("snippingtool.exe").expect("exe"),
            display_name: "Snipping Tool".to_owned(),
            exe_path: None,
            icon_key: None,
        },
        is_pinned: false,
        times_copied: 1,
        first_copied_at: 1_700_000_000_000,
        last_copied_at: 1_700_000_000_000,
    }
}

fn ready_preview() -> ImagePreviewState {
    let rgba = RgbaImage::new(1, 1, vec![255, 0, 0, 255]).expect("valid 1x1 rgba");
    let render_img = rgba_to_render_image(&rgba).expect("render image");
    ImagePreviewState::Ready(render_img)
}

#[test]
fn test_refresh_metadata_only_reloads_image_after_hide_reopen() {
    let img = sample_image_item(1);
    let id = Some(img.id);
    let ready = ready_preview();

    assert!(!should_refresh_metadata_only(
        true,
        id,
        id,
        None,
        &ImagePreviewState::Loading,
    ));
    assert!(!should_refresh_metadata_only(
        false,
        id,
        id,
        Some(&img),
        &ImagePreviewState::Loading,
    ));
    assert!(!should_refresh_metadata_only(
        true,
        id,
        id,
        Some(&img),
        &ready,
    ));
    assert!(should_refresh_metadata_only(
        false,
        id,
        id,
        Some(&img),
        &ready,
    ));

    let other = Some(ClipId::new(2).expect("positive id"));
    assert!(!should_refresh_metadata_only(
        false,
        id,
        other,
        Some(&img),
        &ready,
    ));
}

#[test]
fn test_overlay_escape_and_delete_pinned_requires_confirm() {
    let unpinned_id = ClipId::new(10).expect("positive id");
    let pinned_id = ClipId::new(20).expect("positive id");

    assert_eq!(
        resolve_delete_shortcut(Some((unpinned_id, false))),
        DeleteTriggerOutcome::DeleteImmediately(unpinned_id)
    );
    assert_eq!(
        resolve_delete_shortcut(Some((pinned_id, true))),
        DeleteTriggerOutcome::OpenOverlay(ActiveOverlay::ConfirmDeletePinned(pinned_id))
    );
    assert_eq!(
        resolve_delete_shortcut(None),
        DeleteTriggerOutcome::NoSelection
    );

    assert_eq!(
        resolve_escape_action(ActiveOverlay::ConfirmDeletePinned(pinned_id)),
        (ActiveOverlay::None, EscapeOutcome::CloseOverlay)
    );
    assert_eq!(
        resolve_escape_action(ActiveOverlay::TypeFilter),
        (ActiveOverlay::None, EscapeOutcome::CloseOverlay)
    );
    assert_eq!(
        resolve_escape_action(ActiveOverlay::ActionPanel),
        (ActiveOverlay::None, EscapeOutcome::CloseOverlay)
    );
    assert_eq!(
        resolve_escape_action(ActiveOverlay::ConfirmDeleteAll),
        (ActiveOverlay::None, EscapeOutcome::CloseOverlay)
    );
    assert_eq!(
        resolve_escape_action(ActiveOverlay::Settings),
        (ActiveOverlay::None, EscapeOutcome::CloseOverlay)
    );
    assert_eq!(
        resolve_escape_action(ActiveOverlay::None),
        (ActiveOverlay::None, EscapeOutcome::HideWindow)
    );
}

#[test]
fn test_confirm_delete_all_from_settings_preserves_and_restores_settings() {
    // Opened from Settings Danger Zone: Settings stays mounted behind modal and Esc/Cancel returns to Settings.
    assert!(should_render_settings_body(
        ActiveOverlay::ConfirmDeleteAll,
        true
    ));
    assert_eq!(
        resolve_overlay_dismiss(ActiveOverlay::ConfirmDeleteAll, true),
        (ActiveOverlay::Settings, EscapeOutcome::CloseOverlay)
    );

    // Opened from main popup / ActionPanel: main list stays behind modal and Esc/Cancel returns to None.
    assert!(!should_render_settings_body(
        ActiveOverlay::ConfirmDeleteAll,
        false
    ));
    assert_eq!(
        resolve_overlay_dismiss(ActiveOverlay::ConfirmDeleteAll, false),
        (ActiveOverlay::None, EscapeOutcome::CloseOverlay)
    );
}

#[test]
fn test_footer_shows_actions_hides_for_settings_and_confirm() {
    let pinned_id = ClipId::new(7).expect("positive id");
    assert!(footer_shows_actions(ActiveOverlay::None, false));
    assert!(footer_shows_actions(ActiveOverlay::ActionPanel, false));
    assert!(!footer_shows_actions(ActiveOverlay::TypeFilter, false));
    assert!(!footer_shows_actions(ActiveOverlay::Settings, false));
    assert!(!footer_shows_actions(
        ActiveOverlay::ConfirmDeletePinned(pinned_id),
        false
    ));
    assert!(!footer_shows_actions(
        ActiveOverlay::ConfirmDeleteAll,
        false
    ));
    assert!(!footer_shows_actions(ActiveOverlay::ConfirmDeleteAll, true));
}

#[test]
fn test_notification_dismiss_duration_and_hide_policy() {
    assert_eq!(
        notification_dismiss_duration(NotificationKind::Info),
        Duration::from_secs(4)
    );
    assert_eq!(
        notification_dismiss_duration(NotificationKind::Warning),
        Duration::from_secs(7)
    );
    assert_eq!(
        notification_dismiss_duration(NotificationKind::Error),
        Duration::from_secs(7)
    );
    assert!(!should_clear_notification_on_hide(false));
    assert!(should_clear_notification_on_hide(true));
}

#[test]
fn test_bounded_image_cache_evicts_single_oldest_and_supports_retain() {
    let mut cache = BoundedImageCache::new(3);
    assert_eq!(cache.insert("a", 1), (None, None));
    assert_eq!(cache.insert("b", 2), (None, None));
    assert_eq!(cache.insert("c", 3), (None, None));
    // Updating "a" refreshes its recency without evicting anything.
    assert_eq!(cache.insert("a", 10), (Some(1), None));
    assert_eq!(cache.len(), 3);
    // Overflow evicts ONLY the single oldest ("b"), keeping "c" and "a" intact.
    assert_eq!(cache.insert("d", 4), (None, Some(("b", 2))));
    assert_eq!(cache.len(), 3);
    assert_eq!(cache.get(&"a"), Some(&10));
    assert_eq!(cache.get(&"c"), Some(&3));
    assert_eq!(cache.get(&"d"), Some(&4));
    assert!(!cache.contains_key(&"b"));

    let removed = cache.retain_and_collect_removed(|k| *k == "a");
    assert_eq!(removed.len(), 2);
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.get(&"a"), Some(&10));
}

#[test]
fn test_bounded_key_set_caps_and_retains() {
    let mut set = BoundedKeySet::new(3);
    assert!(set.insert("k1"));
    assert!(set.insert("k2"));
    assert!(set.insert("k3"));
    assert!(!set.insert("k1"));
    // 4th distinct insert evicts "k1".
    assert!(set.insert("k4"));
    assert_eq!(set.len(), 3);
    assert!(set.insert("k1"));
    set.remove(&"k1");
    assert_eq!(set.len(), 2);
    set.retain(|k| *k == "k4");
    assert_eq!(set.len(), 1);
}

#[test]
fn test_compute_media_request_window_tracks_scroll_and_deferred_target() {
    assert_eq!(compute_media_request_window(0, 0, 16, None), 0..0);
    assert_eq!(compute_media_request_window(10, 0, 16, None), 0..10);
    // Scrolled to row 50 with 16 visible rows -> overscan 8 above, 16 below.
    assert_eq!(compute_media_request_window(200, 50, 16, None), 42..82);
    // Deferred scroll target overrides stale scroll_top_row (e.g., Ctrl+End).
    assert_eq!(
        compute_media_request_window(200, 0, 16, Some(195)),
        187..200
    );
}
