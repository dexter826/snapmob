use std::time::Duration;

use gpui::Modifiers;
use snapmob_core::{
    config::HistoryConfig,
    domain::{
        BlobId, ClipId, ClipItem, ClipPayload, ContentHash, ContentType, ExeName, HttpUrl,
        RgbaImage, SourceAppInfo, TypeFilter,
    },
    services::{LatestRelease, UpdateCheckOutcome},
};

use super::{
    ActiveOverlay, DeleteTriggerOutcome, EscapeOutcome,
    events::{preview_text_for_item, should_refresh_metadata_only, truncate_utf8_preview},
    footer_shows_actions,
    keymap::{
        ActionPanelKeyAction, AppMenuKeyAction, ConfirmKeyAction, ModifierChord,
        TypeFilterKeyAction, resolve_action_panel_key, resolve_app_menu_key, resolve_confirm_key,
        resolve_type_filter_key, should_bypass_list_navigation,
    },
    media::{
        BoundedImageCache, BoundedKeySet, MAX_THUMBNAIL_REQUEST_BATCH, MediaRequestWindow,
        collect_missing_media_requests, compute_media_request_window, list_has_link_host,
        should_cache_link_preview,
    },
    notification_dismiss_duration, resolve_delete_shortcut, resolve_overlay_dismiss,
    should_clear_notification_on_hide, should_render_settings_body,
};
use crate::{
    coordinator::{ClipListEntry, LinkPreviewRender, ListRow, NotificationKind},
    render_image::rgba_to_render_image,
    ui::{
        components::{
            action_panel::ActionPanelState,
            app_menu::AppMenuState,
            confirm_dialog::{ConfirmDialogKind, ConfirmDialogState},
            preview_pane::{ImagePreviewState, MAX_TEXT_PREVIEW_BYTES},
            type_filter_popover::TypeFilterPopoverState,
        },
        views::settings::{UpdateCheckStatus, UpdateCheckUiState, changed_numeric_fields},
    },
};

fn sample_image_item(id: i64) -> ClipItem {
    ClipItem {
        id: ClipId::new(id).expect("positive id"),
        content_hash: ContentHash::new([1u8; 32]),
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
        DeleteTriggerOutcome::ConfirmDeletePinned(pinned_id)
    );
    assert_eq!(
        resolve_delete_shortcut(None),
        DeleteTriggerOutcome::NoSelection
    );

    assert_eq!(
        resolve_overlay_dismiss(&ActiveOverlay::Confirm {
            dialog: ConfirmDialogState::new(ConfirmDialogKind::DeletePinned(pinned_id)),
            return_to_settings: false,
        }),
        (ActiveOverlay::None, EscapeOutcome::CloseOverlay)
    );
    assert_eq!(
        resolve_overlay_dismiss(&ActiveOverlay::AppMenu(AppMenuState::default())),
        (ActiveOverlay::None, EscapeOutcome::CloseOverlay)
    );
    assert_eq!(
        resolve_overlay_dismiss(&ActiveOverlay::TypeFilter(
            TypeFilterPopoverState::from_active(TypeFilter::All)
        )),
        (ActiveOverlay::None, EscapeOutcome::CloseOverlay)
    );
    assert_eq!(
        resolve_overlay_dismiss(&ActiveOverlay::ActionPanel {
            state: ActionPanelState::default(),
            cached_actions: Vec::new(),
        }),
        (ActiveOverlay::None, EscapeOutcome::CloseOverlay)
    );
    assert_eq!(
        resolve_overlay_dismiss(&ActiveOverlay::Confirm {
            dialog: ConfirmDialogState::new(ConfirmDialogKind::DeleteAll),
            return_to_settings: false,
        }),
        (ActiveOverlay::None, EscapeOutcome::CloseOverlay)
    );
    assert_eq!(
        resolve_overlay_dismiss(&ActiveOverlay::Settings),
        (ActiveOverlay::None, EscapeOutcome::CloseOverlay)
    );
    assert_eq!(
        resolve_overlay_dismiss(&ActiveOverlay::None),
        (ActiveOverlay::None, EscapeOutcome::HideWindow)
    );
}

#[test]
fn test_confirm_delete_all_from_settings_preserves_and_restores_settings() {
    let from_settings = ActiveOverlay::Confirm {
        dialog: ConfirmDialogState::new(ConfirmDialogKind::DeleteAll),
        return_to_settings: true,
    };
    // Opened from Settings Danger Zone: Settings stays mounted behind modal and Esc/Cancel returns to Settings.
    assert!(should_render_settings_body(&from_settings));
    assert_eq!(
        resolve_overlay_dismiss(&from_settings),
        (ActiveOverlay::Settings, EscapeOutcome::CloseOverlay)
    );

    let from_main = ActiveOverlay::Confirm {
        dialog: ConfirmDialogState::new(ConfirmDialogKind::DeleteAll),
        return_to_settings: false,
    };
    // Opened from main popup / ActionPanel: main list stays behind modal and Esc/Cancel returns to None.
    assert!(!should_render_settings_body(&from_main));
    assert_eq!(
        resolve_overlay_dismiss(&from_main),
        (ActiveOverlay::None, EscapeOutcome::CloseOverlay)
    );
}

#[test]
fn test_footer_shows_actions_hides_for_settings_and_confirm() {
    let pinned_id = ClipId::new(7).expect("positive id");
    assert!(footer_shows_actions(&ActiveOverlay::None));
    assert!(footer_shows_actions(&ActiveOverlay::ActionPanel {
        state: ActionPanelState::default(),
        cached_actions: Vec::new(),
    }));
    assert!(!footer_shows_actions(&ActiveOverlay::AppMenu(
        AppMenuState::default()
    )));
    assert!(!footer_shows_actions(&ActiveOverlay::TypeFilter(
        TypeFilterPopoverState::from_active(TypeFilter::All)
    )));
    assert!(!footer_shows_actions(&ActiveOverlay::Settings));
    assert!(!footer_shows_actions(&ActiveOverlay::Confirm {
        dialog: ConfirmDialogState::new(ConfirmDialogKind::DeletePinned(pinned_id)),
        return_to_settings: false,
    }));
    assert!(!footer_shows_actions(&ActiveOverlay::Confirm {
        dialog: ConfirmDialogState::new(ConfirmDialogKind::DeleteAll),
        return_to_settings: false,
    }));
    assert!(!footer_shows_actions(&ActiveOverlay::Confirm {
        dialog: ConfirmDialogState::new(ConfirmDialogKind::DeleteAll),
        return_to_settings: true,
    }));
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
    assert_eq!(
        compute_media_request_window(0, 0, 16, None),
        MediaRequestWindow {
            visible: 0..0,
            trailing: 0..0,
            leading: 0..0,
        }
    );
    assert_eq!(
        compute_media_request_window(10, 0, 16, None),
        MediaRequestWindow {
            visible: 0..10,
            trailing: 10..10,
            leading: 0..0,
        }
    );
    // Scrolled to row 50 with 16 visible rows -> visible 50..66, trailing 66..82, leading 42..50.
    assert_eq!(
        compute_media_request_window(200, 50, 16, None),
        MediaRequestWindow {
            visible: 50..66,
            trailing: 66..82,
            leading: 42..50,
        }
    );
    // Deferred scroll target overrides stale scroll_top_row (e.g., Ctrl+End).
    assert_eq!(
        compute_media_request_window(200, 0, 16, Some(195)),
        MediaRequestWindow {
            visible: 195..200,
            trailing: 200..200,
            leading: 187..195,
        }
    );
}

#[test]
fn test_media_prefetch_prioritizes_visible_rows_over_leading_overscan() {
    let image_row = |id: usize| {
        ListRow::Entry(ClipListEntry {
            id: ClipId::new(i64::try_from(id + 1).expect("id")).expect("positive id"),
            content_type: ContentType::Image,
            snippet: format!("Image {id}"),
            is_pinned: false,
            color_rgba: None,
            image_blob_id: Some(BlobId::new(&format!("blob-{id}")).expect("blob id")),
            link_host: None,
            can_fetch_favicon: false,
        })
    };
    let text_row = |id: usize| {
        ListRow::Entry(ClipListEntry {
            id: ClipId::new(i64::try_from(id + 1).expect("id")).expect("positive id"),
            content_type: ContentType::Text,
            snippet: format!("text-{id}"),
            is_pinned: false,
            color_rgba: None,
            image_blob_id: None,
            link_host: None,
            can_fetch_favicon: false,
        })
    };

    // 100 image rows scrolled to row 50: 8 off-screen rows above (42..50) must NOT starve
    // the 16 visible rows (50..66) within the 16-thumbnail batch cap.
    let all_images: Vec<ListRow> = (0..100).map(image_row).collect();
    let window = compute_media_request_window(all_images.len(), 50, 16, None);
    let thumb_cache = BoundedImageCache::new(128);
    let mut requested_thumbs = BoundedKeySet::new(512);
    let fav_cache = BoundedImageCache::new(128);
    let mut requested_favs = BoundedKeySet::new(512);

    let (thumbs, _) = collect_missing_media_requests(
        &all_images,
        &window,
        false,
        (&thumb_cache, &mut requested_thumbs),
        (&fav_cache, &mut requested_favs),
    );
    let expected_visible: Vec<BlobId> = (50..66)
        .map(|i| BlobId::new(&format!("blob-{i}")).expect("blob id"))
        .collect();
    assert_eq!(thumbs.len(), MAX_THUMBNAIL_REQUEST_BATCH);
    assert_eq!(thumbs, expected_visible);

    // Partial visible image count: fills visible first, then trailing overscan, then leading overscan.
    let mixed: Vec<ListRow> = (0..100)
        .map(|i| {
            if (42..50).contains(&i) || (50..60).contains(&i) || (66..70).contains(&i) {
                image_row(i)
            } else {
                text_row(i)
            }
        })
        .collect();
    let mut requested_mixed = BoundedKeySet::new(512);
    let (mixed_thumbs, _) = collect_missing_media_requests(
        &mixed,
        &window,
        false,
        (&thumb_cache, &mut requested_mixed),
        (&fav_cache, &mut requested_favs),
    );
    let expected_order: Vec<BlobId> = (50..60)
        .chain(66..70)
        .chain(42..44)
        .map(|i| BlobId::new(&format!("blob-{i}")).expect("blob id"))
        .collect();
    assert_eq!(mixed_thumbs, expected_order);
}

#[test]
fn test_media_live_entry_membership_checks_favicons_and_link_previews() {
    let short_url = "https://example.com/kept";
    let root_prefix_url = "https://example.com/";
    let deleted_same_host_url = "https://example.com/deleted";
    let deleted_long_same_host_url = format!("https://example.com/{}", "deleted/".repeat(25));
    let long_url = format!("https://docs.example.org/{}", "segment/".repeat(25));
    assert!(deleted_long_same_host_url.len() > 160);
    assert!(long_url.len() > 160);
    let long_snippet: String = long_url.chars().take(160).collect();

    let rows = vec![
        ListRow::Entry(ClipListEntry {
            id: ClipId::new(1).expect("id"),
            content_type: ContentType::Link,
            snippet: short_url.to_owned(),
            is_pinned: false,
            color_rgba: None,
            image_blob_id: None,
            link_host: Some("example.com".to_owned()),
            can_fetch_favicon: true,
        }),
        ListRow::Entry(ClipListEntry {
            id: ClipId::new(2).expect("id"),
            content_type: ContentType::Link,
            snippet: root_prefix_url.to_owned(),
            is_pinned: false,
            color_rgba: None,
            image_blob_id: None,
            link_host: Some("example.com".to_owned()),
            can_fetch_favicon: true,
        }),
        ListRow::Entry(ClipListEntry {
            id: ClipId::new(3).expect("id"),
            content_type: ContentType::Link,
            snippet: long_snippet,
            is_pinned: false,
            color_rgba: None,
            image_blob_id: None,
            link_host: Some("docs.example.org".to_owned()),
            can_fetch_favicon: true,
        }),
    ];

    assert!(list_has_link_host(&rows, "example.com"));
    assert!(list_has_link_host(&rows, "docs.example.org"));
    assert!(!list_has_link_host(&rows, "removed.example"));

    assert!(should_cache_link_preview(None, None, &rows, short_url));
    assert!(should_cache_link_preview(None, None, &rows, &long_url));
    // Single-item deletion of another URL on the same host must reject stale preview caching,
    // including a >160-byte deleted URL when a shorter prefix URL ("https://example.com/") remains.
    assert!(!should_cache_link_preview(
        None,
        None,
        &rows,
        deleted_same_host_url
    ));
    assert!(!should_cache_link_preview(
        None,
        None,
        &rows,
        &deleted_long_same_host_url
    ));
    // Malformed URL without an extractable host must never match a live row.
    assert!(!should_cache_link_preview(
        None,
        None,
        &rows,
        "https://example.com../bad"
    ));

    // Stale selected_item awaiting async SelectedItemLoaded after deletion must NOT cache.
    let mut stale_selected_link = sample_image_item(10);
    stale_selected_link.payload = ClipPayload::Link {
        url: HttpUrl::parse(deleted_same_host_url).expect("valid url"),
    };
    let other_selected_id = Some(ClipId::new(9).expect("id"));
    assert!(!should_cache_link_preview(
        other_selected_id,
        Some(&stale_selected_link),
        &rows,
        deleted_same_host_url
    ));
    assert!(!should_cache_link_preview(
        None,
        Some(&stale_selected_link),
        &[],
        deleted_same_host_url
    ));

    // Currently selected item whose id matches list_state.selected_id() permits caching even when filtered.
    assert!(should_cache_link_preview(
        Some(stale_selected_link.id),
        Some(&stale_selected_link),
        &[],
        deleted_same_host_url
    ));
}

#[test]
fn test_preview_text_for_item_handles_selectable_and_non_text_variants() {
    use snapmob_core::domain::{EmailAddress, HttpUrl};

    let mut item = sample_image_item(2);
    assert_eq!(preview_text_for_item(None, None), None);
    assert_eq!(preview_text_for_item(Some(&item), None), None);

    item.payload = ClipPayload::Text {
        text: "hello world".to_owned(),
        char_count: 11,
        word_count: 2,
    };
    assert_eq!(
        preview_text_for_item(Some(&item), None),
        Some(("hello world".to_owned(), false))
    );

    item.payload = ClipPayload::Email {
        address: EmailAddress::parse("dev@example.com").expect("valid email"),
    };
    assert_eq!(
        preview_text_for_item(Some(&item), None),
        Some(("dev@example.com".to_owned(), false))
    );

    item.payload = ClipPayload::Link {
        url: HttpUrl::parse("https://example.com/docs").expect("valid url"),
    };
    let title_only = LinkPreviewRender {
        title: Some("Docs".to_owned()),
        og_image: None,
    };
    assert_eq!(
        preview_text_for_item(Some(&item), Some(&title_only)),
        Some(("https://example.com/docs".to_owned(), false))
    );

    let ImagePreviewState::Ready(og_img) = ready_preview() else {
        panic!("ready preview must produce Ready image");
    };
    let with_og = LinkPreviewRender {
        title: Some("Docs".to_owned()),
        og_image: Some(og_img),
    };
    assert_eq!(preview_text_for_item(Some(&item), Some(&with_og)), None);
}

#[test]
fn test_preview_focus_bypasses_list_navigation_only_for_unmodified_vertical_keys() {
    for key in ["up", "down", "pageup", "pagedown"] {
        assert!(should_bypass_list_navigation(
            true,
            key,
            ModifierChord::None
        ));
        assert!(!should_bypass_list_navigation(
            false,
            key,
            ModifierChord::None
        ));
    }
    assert!(!should_bypass_list_navigation(
        true,
        "home",
        ModifierChord::Ctrl
    ));
    assert!(!should_bypass_list_navigation(
        true,
        "enter",
        ModifierChord::None
    ));
}

#[test]
fn test_modifier_chord_and_close_chords() {
    assert_eq!(
        ModifierChord::from_modifiers(Modifiers::default()),
        ModifierChord::None
    );
    assert_eq!(
        ModifierChord::from_modifiers(Modifiers {
            shift: true,
            ..Modifiers::default()
        }),
        ModifierChord::Shift
    );
    assert_eq!(
        ModifierChord::from_modifiers(Modifiers {
            control: true,
            ..Modifiers::default()
        }),
        ModifierChord::Ctrl
    );
    assert_eq!(
        ModifierChord::from_modifiers(Modifiers {
            control: true,
            shift: true,
            ..Modifiers::default()
        }),
        ModifierChord::CtrlShift
    );
    assert_eq!(
        ModifierChord::from_modifiers(Modifiers {
            alt: true,
            ..Modifiers::default()
        }),
        ModifierChord::Other
    );
    assert_eq!(
        ModifierChord::from_modifiers(Modifiers {
            platform: true,
            ..Modifiers::default()
        }),
        ModifierChord::Other
    );

    assert!(ModifierChord::None.is_close_chord("escape"));
    assert!(ModifierChord::Ctrl.is_close_chord("w"));
    assert!(ModifierChord::Ctrl.is_close_chord("W"));
    assert!(!ModifierChord::Shift.is_close_chord("escape"));
    assert!(!ModifierChord::CtrlShift.is_close_chord("w"));
    assert!(!ModifierChord::None.is_close_chord("w"));
}

#[test]
fn test_non_text_popovers_trap_tab_and_swallow_unhandled_keys() {
    // AppMenu traps Tab/Shift+Tab and swallows stray typing.
    assert_eq!(
        resolve_app_menu_key("tab", ModifierChord::None),
        AppMenuKeyAction::Swallow
    );
    assert_eq!(
        resolve_app_menu_key("tab", ModifierChord::Shift),
        AppMenuKeyAction::Swallow
    );
    assert_eq!(
        resolve_app_menu_key("a", ModifierChord::None),
        AppMenuKeyAction::Swallow
    );
    assert_eq!(
        resolve_app_menu_key("backspace", ModifierChord::None),
        AppMenuKeyAction::Swallow
    );
    assert_eq!(
        resolve_app_menu_key("up", ModifierChord::None),
        AppMenuKeyAction::MovePrev
    );
    assert_eq!(
        resolve_app_menu_key("down", ModifierChord::None),
        AppMenuKeyAction::MoveNext
    );
    assert_eq!(
        resolve_app_menu_key("enter", ModifierChord::None),
        AppMenuKeyAction::ExecuteHighlighted
    );
    assert_eq!(
        resolve_app_menu_key(",", ModifierChord::Ctrl),
        AppMenuKeyAction::OpenSettings
    );
    assert_eq!(
        resolve_app_menu_key("escape", ModifierChord::None),
        AppMenuKeyAction::Close
    );

    // TypeFilter traps Tab/Shift+Tab and swallows stray typing.
    assert_eq!(
        resolve_type_filter_key("tab", ModifierChord::None),
        TypeFilterKeyAction::Swallow
    );
    assert_eq!(
        resolve_type_filter_key("tab", ModifierChord::Shift),
        TypeFilterKeyAction::Swallow
    );
    assert_eq!(
        resolve_type_filter_key("x", ModifierChord::None),
        TypeFilterKeyAction::Swallow
    );
    assert_eq!(
        resolve_type_filter_key("p", ModifierChord::Ctrl),
        TypeFilterKeyAction::Close
    );
    assert_eq!(
        resolve_type_filter_key("enter", ModifierChord::None),
        TypeFilterKeyAction::ApplyHighlighted
    );
}

#[test]
fn test_action_panel_and_confirm_trap_tab_appropriately() {
    // ActionPanel traps Tab/Shift+Tab/Ctrl+Tab while letting filter typing reach its Input.
    assert_eq!(
        resolve_action_panel_key("tab", ModifierChord::None),
        ActionPanelKeyAction::TrapFocus
    );
    assert_eq!(
        resolve_action_panel_key("tab", ModifierChord::Shift),
        ActionPanelKeyAction::TrapFocus
    );
    assert_eq!(
        resolve_action_panel_key("tab", ModifierChord::Ctrl),
        ActionPanelKeyAction::TrapFocus
    );
    assert_eq!(
        resolve_action_panel_key("p", ModifierChord::None),
        ActionPanelKeyAction::PassToInput
    );
    assert_eq!(
        resolve_action_panel_key("backspace", ModifierChord::None),
        ActionPanelKeyAction::PassToInput
    );
    assert_eq!(
        resolve_action_panel_key("k", ModifierChord::Ctrl),
        ActionPanelKeyAction::Close
    );
    assert_eq!(
        resolve_action_panel_key("down", ModifierChord::None),
        ActionPanelKeyAction::MoveNext
    );

    // Confirm dialog keeps Tab/Shift+Tab inside buttons and swallows stray keys.
    assert_eq!(
        resolve_confirm_key("tab", ModifierChord::None),
        ConfirmKeyAction::MoveNext
    );
    assert_eq!(
        resolve_confirm_key("tab", ModifierChord::Shift),
        ConfirmKeyAction::MovePrev
    );
    assert_eq!(
        resolve_confirm_key("tab", ModifierChord::Ctrl),
        ConfirmKeyAction::Swallow
    );
    assert_eq!(
        resolve_confirm_key("a", ModifierChord::None),
        ConfirmKeyAction::Swallow
    );
    assert_eq!(
        resolve_confirm_key("enter", ModifierChord::None),
        ConfirmKeyAction::Confirm
    );
    assert_eq!(
        resolve_confirm_key("w", ModifierChord::Ctrl),
        ConfirmKeyAction::Close
    );
}

#[test]
fn test_changed_numeric_fields_syncs_only_modified_setting() {
    let base = HistoryConfig::default();
    assert_eq!(changed_numeric_fields(&base, &base), (false, false));

    let mut only_items = base;
    only_items.max_items += 1;
    assert_eq!(changed_numeric_fields(&base, &only_items), (true, false));

    let mut only_image = base;
    only_image.max_image_mb += 5;
    assert_eq!(changed_numeric_fields(&base, &only_image), (false, true));

    let mut both = only_items;
    both.max_image_mb += 5;
    assert_eq!(changed_numeric_fields(&base, &both), (true, true));
}

#[test]
fn test_truncate_utf8_preview_respects_multibyte_boundaries() {
    let ascii_exact = "a".repeat(MAX_TEXT_PREVIEW_BYTES);
    assert_eq!(
        truncate_utf8_preview(&ascii_exact, MAX_TEXT_PREVIEW_BYTES),
        (ascii_exact.as_str(), false)
    );

    let ascii_over = "a".repeat(MAX_TEXT_PREVIEW_BYTES + 10);
    let (out, truncated) = truncate_utf8_preview(&ascii_over, MAX_TEXT_PREVIEW_BYTES);
    assert!(truncated);
    assert_eq!(out.len(), MAX_TEXT_PREVIEW_BYTES);

    // 2-byte UTF-8 char ('é') straddling the byte limit.
    let two_byte = format!("{}\u{00e9}z", "a".repeat(MAX_TEXT_PREVIEW_BYTES - 1));
    let (out, truncated) = truncate_utf8_preview(&two_byte, MAX_TEXT_PREVIEW_BYTES);
    assert!(truncated);
    assert_eq!(out.len(), MAX_TEXT_PREVIEW_BYTES - 1);

    // 3-byte UTF-8 chars (Vietnamese 'ệ' and CJK '漢') straddling the byte limit.
    for ch in ['\u{1ec7}', '\u{6f22}'] {
        for pad in [1usize, 2usize] {
            let text = format!("{}{ch}tail", "a".repeat(MAX_TEXT_PREVIEW_BYTES - pad));
            let (out, truncated) = truncate_utf8_preview(&text, MAX_TEXT_PREVIEW_BYTES);
            assert!(truncated);
            assert_eq!(out.len(), MAX_TEXT_PREVIEW_BYTES - pad);
            assert!(out.is_ascii());
        }
    }

    // 4-byte UTF-8 char (emoji '🦀') straddling the byte limit at offsets 1, 2, and 3.
    for pad in [1usize, 2usize, 3usize] {
        let text = format!("{}\u{1f980}tail", "a".repeat(MAX_TEXT_PREVIEW_BYTES - pad));
        let (out, truncated) = truncate_utf8_preview(&text, MAX_TEXT_PREVIEW_BYTES);
        assert!(truncated);
        assert_eq!(out.len(), MAX_TEXT_PREVIEW_BYTES - pad);
        assert!(out.is_ascii());
    }
}

fn available_outcome() -> UpdateCheckOutcome {
    UpdateCheckOutcome::Available(LatestRelease {
        version_text: "0.2.0".to_owned(),
        html_url: HttpUrl::parse("https://github.com/dexter826/snapmob/releases/tag/v0.2.0")
            .unwrap(),
    })
}

#[test]
fn update_outcome_mapping_manual_up_to_date_notifies() {
    let mut state = UpdateCheckUiState::default();
    let notice = state.complete(true, UpdateCheckOutcome::UpToDate);
    assert_eq!(state.status, UpdateCheckStatus::UpToDate);
    let notice = notice.expect("manual up-to-date must notify");
    assert_eq!(notice.kind, NotificationKind::Info);
    assert_eq!(notice.message, "You're up to date.");
}

#[test]
fn update_outcome_mapping_automatic_up_to_date_is_silent() {
    let mut state = UpdateCheckUiState::default();
    state.complete(false, available_outcome());
    assert!(
        state
            .complete(false, UpdateCheckOutcome::UpToDate)
            .is_none()
    );
    assert!(state.release_notice.is_none());
    assert!(state.available.is_none());
}

#[test]
fn available_update_uses_a_separate_notice_for_both_check_modes() {
    let expected_url =
        HttpUrl::parse("https://github.com/dexter826/snapmob/releases/tag/v0.2.0").unwrap();
    for manual in [true, false] {
        let mut state = UpdateCheckUiState::default();
        assert!(state.complete(manual, available_outcome()).is_none());
        assert_eq!(
            state.available.as_ref().map(|release| &release.html_url),
            Some(&expected_url)
        );
        let notice = state.release_notice.expect("available must always notify");
        assert_eq!(notice.kind, NotificationKind::Info);
        assert_eq!(notice.message, "SnapMOB 0.2.0 is available");
    }
}

#[test]
fn update_outcome_mapping_manual_failed_notifies_error() {
    let mut state = UpdateCheckUiState::default();
    let notice = state.complete(true, UpdateCheckOutcome::Failed);
    let notice = notice.expect("manual failure must notify");
    assert_eq!(notice.kind, NotificationKind::Error);
    assert_eq!(notice.message, "Couldn't check for updates.");
    assert_eq!(
        state.status,
        UpdateCheckStatus::Failed("Couldn't check for updates.")
    );
}

#[test]
fn automatic_update_notice_survives_a_failed_retry() {
    let mut state = UpdateCheckUiState::default();
    assert!(state.complete(false, available_outcome()).is_none());
    assert!(state.complete(false, UpdateCheckOutcome::Failed).is_none());
    assert_eq!(state.status, UpdateCheckStatus::Idle);
    assert_eq!(
        state
            .available
            .as_ref()
            .map(|release| release.version_text.as_str()),
        Some("0.2.0")
    );
    let notice = state
        .complete(true, UpdateCheckOutcome::RateLimited)
        .unwrap();
    assert_eq!(
        notice.message,
        "Couldn't check for updates. Try again later."
    );
    assert!(state.available.is_some());
    assert_eq!(state.release_notice.unwrap().kind, NotificationKind::Info);
}
