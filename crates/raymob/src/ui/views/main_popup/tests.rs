use std::time::Duration;

use raymob_core::domain::{
    BlobId, ClipId, ClipItem, ClipPayload, ContentHash, ContentType, ExeName, RgbaImage,
    SourceAppInfo,
};

use super::{
    ActiveOverlay, DeleteTriggerOutcome, EscapeOutcome, events::should_refresh_metadata_only,
    footer_shows_actions, notification_dismiss_duration, resolve_delete_shortcut,
    resolve_escape_action, resolve_overlay_dismiss, should_clear_notification_on_hide,
    should_render_settings_body,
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
