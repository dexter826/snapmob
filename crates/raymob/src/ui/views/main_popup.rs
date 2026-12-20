use std::{collections::HashMap, rc::Rc, sync::Arc, time::Duration};

use gpui::{
    App, ClickEvent, Context, Entity, FocusHandle, Focusable, IntoElement, KeyDownEvent, Modifiers,
    ParentElement, Render, RenderImage, ScrollStrategy, Styled, Subscription,
    UniformListScrollHandle, Window, div, prelude::*, px, relative, uniform_list,
};
use gpui_component::input::{InputEvent, InputState};
use raymob_core::{
    config::{AppearanceConfig, Config},
    domain::{ClipId, ClipItem, ClipPayload, ContentType, RgbaImage, TypeFilter},
    ports::{HotkeyBackendKind, PasteMode},
};
use raymob_platform::{WinWindowController, WindowTarget};

use crate::{
    coordinator::{AppStateSnapshot, NotificationKind, UiCommand, UiEvent, UiNotification},
    ui::{
        components::{
            action_panel::{
                ActionDescriptor, ActionKind, ActionPanelState, build_context_actions,
                build_empty_context_actions, filter_actions, render_action_panel,
            },
            clip_list::{
                ClipListState, ListRow, render_entry_row, render_section_header,
                scroll_target_for_row,
            },
            confirm_dialog::{
                ConfirmAction, ConfirmDialogKind, ConfirmDialogState, render_confirm_dialog,
            },
            footer_bar::render_footer_bar,
            hotkey_recorder::{default_win_v_chord, gpui_keystroke_to_chord},
            metadata_pane::render_metadata_pane,
            preview_pane::{ImagePreviewState, render_preview_pane},
            search_bar::render_search_bar,
            type_filter_popover::{TypeFilterPopoverState, render_type_filter_popover},
        },
        rgba_to_render_image,
        theme::ThemePalette,
        views::settings::{
            SettingsAction, SettingsPanelState, append_excluded_app, parse_positive_setting,
            render_settings_view,
        },
    },
};

const PAGE_JUMP_ROWS: usize = 10;
const MAX_CACHED_ICONS: usize = 64;
const MAX_ALLOWED_ITEMS: u32 = 100_000;
const MAX_ALLOWED_IMAGE_MB: u32 = 500;

/// Tracks which in-app overlay is active (controls `Esc` handling and focus-loss protection).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ActiveOverlay {
    #[default]
    None,
    TypeFilter,
    ActionPanel,
    ConfirmDeletePinned(ClipId),
    ConfirmDeleteAll,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteTriggerOutcome {
    NoSelection,
    DeleteImmediately(ClipId),
    OpenOverlay(ActiveOverlay),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EscapeOutcome {
    HideWindow,
    CloseOverlay,
}

/// Resolves `Ctrl+Delete` on the selected entry: deletes unpinned entries immediately,
/// and routes pinned entries to an inline confirmation dialog.
#[must_use]
pub const fn resolve_delete_shortcut(selected: Option<(ClipId, bool)>) -> DeleteTriggerOutcome {
    match selected {
        None => DeleteTriggerOutcome::NoSelection,
        Some((id, false)) => DeleteTriggerOutcome::DeleteImmediately(id),
        Some((id, true)) => {
            DeleteTriggerOutcome::OpenOverlay(ActiveOverlay::ConfirmDeletePinned(id))
        }
    }
}

/// Resolves `Esc` / `Ctrl+W` / backdrop dismiss for the current overlay state.
#[must_use]
pub const fn resolve_overlay_dismiss(
    active_overlay: ActiveOverlay,
    confirm_return_to_settings: bool,
) -> (ActiveOverlay, EscapeOutcome) {
    match active_overlay {
        ActiveOverlay::None => (ActiveOverlay::None, EscapeOutcome::HideWindow),
        ActiveOverlay::ConfirmDeleteAll if confirm_return_to_settings => {
            (ActiveOverlay::Settings, EscapeOutcome::CloseOverlay)
        }
        ActiveOverlay::TypeFilter
        | ActiveOverlay::ActionPanel
        | ActiveOverlay::ConfirmDeletePinned(_)
        | ActiveOverlay::ConfirmDeleteAll
        | ActiveOverlay::Settings => (ActiveOverlay::None, EscapeOutcome::CloseOverlay),
    }
}

/// Returns whether the Settings page should render behind the current overlay.
#[must_use]
pub const fn should_render_settings_body(
    active_overlay: ActiveOverlay,
    confirm_return_to_settings: bool,
) -> bool {
    matches!(active_overlay, ActiveOverlay::Settings)
        || (matches!(active_overlay, ActiveOverlay::ConfirmDeleteAll) && confirm_return_to_settings)
}

/// Returns whether the footer should show the paste hint and clickable `Actions [^K]` button.
#[must_use]
pub const fn footer_shows_actions(
    active_overlay: ActiveOverlay,
    confirm_return_to_settings: bool,
) -> bool {
    !should_render_settings_body(active_overlay, confirm_return_to_settings)
        && matches!(
            active_overlay,
            ActiveOverlay::None | ActiveOverlay::ActionPanel
        )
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

/// Resolves `Esc` / `Ctrl+W`: closes any active overlay without hiding the main window,
/// and hides the window only when already on the base view.
#[must_use]
pub const fn resolve_escape_action(
    active_overlay: ActiveOverlay,
) -> (ActiveOverlay, EscapeOutcome) {
    resolve_overlay_dismiss(active_overlay, false)
}

pub type CommandSender = Rc<dyn Fn(UiCommand)>;
pub type HideCallback = Rc<dyn Fn(Option<UiCommand>, &mut App)>;

#[allow(
    clippy::struct_excessive_bools,
    reason = "UI view tracks independent visibility, pause, and appearance flags"
)]
pub struct MainPopupView {
    focus_handle: FocusHandle,
    search_input: Entity<InputState>,
    action_filter_input: Entity<InputState>,
    action_filter_query: String,
    list_state: ClipListState,
    list_scroll: UniformListScrollHandle,
    query: String,
    filter: TypeFilter,
    total_items: usize,
    is_paused: bool,
    popup_visible: bool,
    reset_selection_on_next_snapshot: bool,
    active_overlay: ActiveOverlay,
    type_filter_state: TypeFilterPopoverState,
    action_panel_state: ActionPanelState,
    confirm_dialog_state: Option<ConfirmDialogState>,
    confirm_return_to_settings: bool,
    pending_settings_input_sync: bool,
    settings_state: SettingsPanelState,
    config: Config,
    active_hotkey_backend: Option<HotkeyBackendKind>,
    active_target: Option<WindowTarget>,
    active_target_name: Option<String>,
    selected_item: Option<ClipItem>,
    selection_request_id: u64,
    image_preview: ImagePreviewState,
    icon_cache: HashMap<String, Arc<RenderImage>>,
    notification: Option<UiNotification>,
    notification_generation: u64,
    notification_seen_while_visible: bool,
    appearance: AppearanceConfig,
    system_is_dark: bool,
    backdrop_active: bool,
    palette: ThemePalette,
    send_command: CommandSender,
    hide_and_send: HideCallback,
    window_controller: Option<Rc<WinWindowController>>,
    _subscriptions: Vec<Subscription>,
}

impl MainPopupView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        initial_config: Config,
        active_hotkey_backend: Option<HotkeyBackendKind>,
        system_is_dark: bool,
        backdrop_active: bool,
        is_paused: bool,
        send_command: CommandSender,
        hide_and_send: HideCallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search clipboard history..."));
        let action_filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search actions..."));
        let settings_state = SettingsPanelState::new(&initial_config, window, cx);
        window.focus(&search_input.focus_handle(cx));

        let subscriptions = Self::bind_subscriptions(
            &search_input,
            &action_filter_input,
            &settings_state,
            window,
            cx,
        );

        let appearance = initial_config.appearance;
        let palette = ThemePalette::resolve(appearance.theme, system_is_dark);

        Self {
            focus_handle,
            search_input,
            action_filter_input,
            action_filter_query: String::new(),
            list_state: ClipListState::default(),
            list_scroll: UniformListScrollHandle::new(),
            query: String::new(),
            filter: TypeFilter::All,
            total_items: 0,
            is_paused,
            popup_visible: false,
            reset_selection_on_next_snapshot: true,
            active_overlay: ActiveOverlay::None,
            type_filter_state: TypeFilterPopoverState::default(),
            action_panel_state: ActionPanelState::default(),
            confirm_dialog_state: None,
            confirm_return_to_settings: false,
            pending_settings_input_sync: false,
            settings_state,
            config: initial_config,
            active_hotkey_backend,
            active_target: None,
            active_target_name: None,
            selected_item: None,
            selection_request_id: 0,
            image_preview: ImagePreviewState::Loading,
            icon_cache: HashMap::new(),
            notification: None,
            notification_generation: 0,
            notification_seen_while_visible: false,
            appearance,
            system_is_dark,
            backdrop_active,
            palette,
            send_command,
            hide_and_send,
            window_controller: None,
            _subscriptions: subscriptions,
        }
    }

    fn bind_subscriptions(
        search_input: &Entity<InputState>,
        action_filter_input: &Entity<InputState>,
        settings_state: &SettingsPanelState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Subscription> {
        let search_sub = cx.subscribe(search_input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let next_query = input.read(cx).value().to_string();
                if next_query != this.query {
                    this.query.clone_from(&next_query);
                    (this.send_command)(UiCommand::QueryChanged {
                        query: next_query,
                        filter: this.filter,
                    });
                }
            }
        });

        let action_filter_sub = cx.subscribe(
            action_filter_input,
            |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let next = input.read(cx).value().to_string();
                    if next != this.action_filter_query {
                        this.action_filter_query = next;
                        this.action_panel_state.reset();
                        cx.notify();
                    }
                }
            },
        );

        let excluded_enter_sub = cx.subscribe_in(
            &settings_state.excluded_app_input,
            window,
            |this, _input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_excluded_app(window, cx);
                }
            },
        );

        let max_items_enter_sub = cx.subscribe_in(
            &settings_state.max_items_input,
            window,
            |this, _input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_max_items(window, cx);
                }
            },
        );

        let max_image_enter_sub = cx.subscribe_in(
            &settings_state.max_image_mb_input,
            window,
            |this, _input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_max_image_mb(window, cx);
                }
            },
        );

        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active()
                && this.popup_visible
                && this.active_overlay == ActiveOverlay::None
            {
                let should_hide = this
                    .window_controller
                    .as_ref()
                    .is_none_or(|ctrl| ctrl.should_hide_on_deactivate());
                if should_hide {
                    this.hide_popup(Some(UiCommand::PopupHidden), Some(window), cx);
                }
            }
        });

        vec![
            search_sub,
            action_filter_sub,
            excluded_enter_sub,
            max_items_enter_sub,
            max_image_enter_sub,
            activation_sub,
        ]
    }

    pub fn attach_window_controller(&mut self, controller: Rc<WinWindowController>) {
        self.window_controller = Some(controller);
    }

    pub fn set_appearance(
        &mut self,
        appearance: AppearanceConfig,
        system_is_dark: bool,
        backdrop_active: bool,
        cx: &mut Context<Self>,
    ) {
        self.appearance = appearance;
        self.system_is_dark = system_is_dark;
        self.backdrop_active = backdrop_active;
        self.palette = ThemePalette::resolve(appearance.theme, system_is_dark);
        cx.notify();
    }

    pub fn on_popup_opened(
        &mut self,
        target: Option<WindowTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.popup_visible = true;
        self.reset_selection_on_next_snapshot = true;
        self.active_target = target;
        self.active_target_name = None;
        self.set_overlay(ActiveOverlay::None);
        self.clear_transient_overlay_state();
        self.query.clear();
        self.filter = TypeFilter::All;

        if let Some(kind) = self.notification.as_ref().map(|notice| notice.kind)
            && !self.notification_seen_while_visible
        {
            self.notification_seen_while_visible = true;
            self.notification_generation = self.notification_generation.wrapping_add(1);
            Self::schedule_notification_dismiss(
                self.notification_generation,
                notification_dismiss_duration(kind),
                cx,
            );
        }

        self.search_input
            .update(cx, |state, cx| state.set_value("", window, cx));
        window.focus(&self.search_input.focus_handle(cx));
        self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);

        (self.send_command)(UiCommand::PopupOpened { target });
        cx.notify();
    }

    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_state
            .sync_from_config(&self.config, window, cx);
        self.pending_settings_input_sync = false;
        self.clear_transient_overlay_state();
        self.set_overlay(ActiveOverlay::Settings);
        window.focus(&self.focus_handle);
        cx.notify();
    }

    /// Reverts visibility when Win32 `show()` fails (e.g. `ForegroundDenied`) without discarding
    /// a pending notification that the user never got to see.
    pub fn on_popup_show_failed(&mut self, cx: &mut Context<Self>) {
        if self.notification.is_some() {
            self.notification_seen_while_visible = false;
            self.notification_generation = self.notification_generation.wrapping_add(1);
        }
        self.on_popup_hidden_external(None, cx);
    }

    pub fn on_popup_hidden_external(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if !self.popup_visible {
            return;
        }
        self.clear_preview_on_hide(window, cx);
        self.popup_visible = false;
        if should_clear_notification_on_hide(self.notification_seen_while_visible) {
            self.clear_notification();
        }
        self.clear_transient_overlay_state();
        self.set_overlay(ActiveOverlay::None);
        (self.send_command)(UiCommand::PopupHidden);
        cx.notify();
    }

    /// Releases all GPU sprite-atlas textures held by this view (e.g., on app shutdown).
    pub fn release_all_gpu_images(&mut self, cx: &mut Context<Self>) {
        self.replace_image_preview(ImagePreviewState::Loading, None, cx);
        for (_, old_icon) in self.icon_cache.drain() {
            cx.drop_image(old_icon, None);
        }
    }

    pub fn handle_ui_event(&mut self, event: UiEvent, cx: &mut Context<Self>) {
        match event {
            UiEvent::StateUpdated(snapshot) => {
                self.apply_snapshot(snapshot, cx);
            }
            UiEvent::ConfigUpdated {
                config,
                active_hotkey_backend,
            } => {
                self.appearance = config.appearance;
                self.palette = ThemePalette::resolve(self.appearance.theme, self.system_is_dark);
                self.config = config;
                self.active_hotkey_backend = active_hotkey_backend;
                self.pending_settings_input_sync = true;
                cx.notify();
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
                    self.replace_image_preview(ImagePreviewState::Loading, None, cx);
                }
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
                let next_preview = rgba_to_render_image(&image)
                    .map_or(ImagePreviewState::Failed, ImagePreviewState::Ready);
                self.replace_image_preview(next_preview, None, cx);
                cx.notify();
            }
            UiEvent::PreviewFailed {
                request_id,
                blob_id,
            } => {
                if !self.popup_visible || request_id != self.selection_request_id {
                    return;
                }
                if self.selected_image_matches(&blob_id) {
                    self.replace_image_preview(ImagePreviewState::Failed, None, cx);
                    cx.notify();
                }
            }
            UiEvent::IconResolved { icon_key, icon } => {
                if self.cache_source_icon(icon_key, &icon, cx) {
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
            UiEvent::Notification(notice) => {
                self.set_notification(notice, cx);
            }
        }
    }

    fn selected_image_matches(&self, blob_id: &raymob_core::domain::BlobId) -> bool {
        self.selected_item.as_ref().is_some_and(|item| {
            matches!(
                &item.payload,
                ClipPayload::Image { blob_id: cur, .. } if cur == blob_id
            )
        })
    }

    fn replace_image_preview(
        &mut self,
        next: ImagePreviewState,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if let ImagePreviewState::Ready(old) = std::mem::replace(&mut self.image_preview, next) {
            cx.drop_image(old, window);
        }
    }

    fn cache_source_icon(
        &mut self,
        icon_key: String,
        icon: &RgbaImage,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.icon_cache.contains_key(&icon_key) {
            return false;
        }
        let Some(render_image) = rgba_to_render_image(icon) else {
            return false;
        };
        if self.icon_cache.len() >= MAX_CACHED_ICONS {
            for (_, old_icon) in self.icon_cache.drain() {
                cx.drop_image(old_icon, None);
            }
        }
        self.icon_cache.insert(icon_key, render_image);
        true
    }

    fn apply_snapshot(&mut self, snapshot: AppStateSnapshot, cx: &mut Context<Self>) {
        let prev_selected = self.list_state.selected_id();
        self.total_items = snapshot.total_items;
        self.is_paused = snapshot.is_paused;
        self.appearance = snapshot.appearance;
        self.palette = ThemePalette::resolve(self.appearance.theme, self.system_is_dark);

        let was_reset = self.reset_selection_on_next_snapshot;
        let preserve = if was_reset {
            self.reset_selection_on_next_snapshot = false;
            None
        } else {
            prev_selected
        };
        self.list_state.set_rows(snapshot.rows, preserve);

        let next_selected = self.list_state.selected_id();
        if self.popup_visible {
            let metadata_only = should_refresh_metadata_only(
                was_reset,
                prev_selected,
                next_selected,
                self.selected_item.as_ref(),
                &self.image_preview,
            );
            self.request_selected_detail(next_selected, metadata_only, None, cx);
        } else {
            self.selected_item = None;
            self.replace_image_preview(ImagePreviewState::Loading, None, cx);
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

    fn request_selected_detail(
        &mut self,
        id: Option<ClipId>,
        refresh_metadata_only: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.selection_request_id = self.selection_request_id.wrapping_add(1);
        if !refresh_metadata_only {
            self.replace_image_preview(ImagePreviewState::Loading, window, cx);
        }

        let Some(id) = id else {
            self.selected_item = None;
            return;
        };

        (self.send_command)(UiCommand::SelectItem {
            id,
            request_id: self.selection_request_id,
            refresh_metadata_only,
        });
    }

    fn clear_preview_on_hide(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.selection_request_id = self.selection_request_id.wrapping_add(1);
        self.selected_item = None;
        self.replace_image_preview(ImagePreviewState::Loading, window, cx);
    }

    fn clear_notification(&mut self) {
        self.notification = None;
        self.notification_seen_while_visible = false;
        self.notification_generation = self.notification_generation.wrapping_add(1);
    }

    fn set_notification(&mut self, notice: UiNotification, cx: &mut Context<Self>) {
        let duration = notification_dismiss_duration(notice.kind);
        self.notification = Some(notice);
        self.notification_generation = self.notification_generation.wrapping_add(1);
        if self.popup_visible {
            self.notification_seen_while_visible = true;
            Self::schedule_notification_dismiss(self.notification_generation, duration, cx);
        } else {
            self.notification_seen_while_visible = false;
        }
        cx.notify();
    }

    fn schedule_notification_dismiss(generation: u64, duration: Duration, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(duration).await;
            let _ = this.update(cx, |view, cx| {
                if view.notification_generation == generation {
                    view.clear_notification();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn clear_transient_overlay_state(&mut self) {
        self.confirm_dialog_state = None;
        self.confirm_return_to_settings = false;
        self.settings_state.is_recording_hotkey = false;
        self.settings_state.hotkey_error = None;
    }

    fn set_overlay(&mut self, overlay: ActiveOverlay) {
        self.active_overlay = overlay;
        if let Some(controller) = &self.window_controller {
            controller.set_overlay_open(overlay != ActiveOverlay::None);
        }
    }

    fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (next_overlay, _) =
            resolve_overlay_dismiss(self.active_overlay, self.confirm_return_to_settings);
        self.clear_transient_overlay_state();
        self.set_overlay(next_overlay);
        if next_overlay == ActiveOverlay::Settings {
            window.focus(&self.focus_handle);
        } else {
            window.focus(&self.search_input.focus_handle(cx));
        }
        cx.notify();
    }

    fn toggle_type_filter_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_overlay == ActiveOverlay::TypeFilter {
            self.close_overlay(window, cx);
        } else {
            self.type_filter_state = TypeFilterPopoverState::from_active(self.filter);
            self.clear_transient_overlay_state();
            self.set_overlay(ActiveOverlay::TypeFilter);
            window.focus(&self.focus_handle);
            cx.notify();
        }
    }

    fn apply_type_filter(
        &mut self,
        next_filter: TypeFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.filter != next_filter {
            self.filter = next_filter;
            (self.send_command)(UiCommand::QueryChanged {
                query: self.query.clone(),
                filter: self.filter,
            });
        }
        self.close_overlay(window, cx);
    }

    fn toggle_action_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(
            self.active_overlay,
            ActiveOverlay::Settings
                | ActiveOverlay::ConfirmDeletePinned(_)
                | ActiveOverlay::ConfirmDeleteAll
        ) {
            return;
        }
        if self.active_overlay == ActiveOverlay::ActionPanel {
            self.close_overlay(window, cx);
        } else {
            self.action_filter_query.clear();
            self.action_panel_state.reset();
            self.clear_transient_overlay_state();
            self.action_filter_input
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.set_overlay(ActiveOverlay::ActionPanel);
            window.focus(&self.action_filter_input.focus_handle(cx));
            cx.notify();
        }
    }

    fn open_confirm_dialog(
        &mut self,
        kind: ConfirmDialogKind,
        return_to_settings: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let overlay = match kind {
            ConfirmDialogKind::DeletePinned(id) => ActiveOverlay::ConfirmDeletePinned(id),
            ConfirmDialogKind::DeleteAll => ActiveOverlay::ConfirmDeleteAll,
        };
        self.clear_transient_overlay_state();
        self.confirm_return_to_settings = return_to_settings;
        self.confirm_dialog_state = Some(ConfirmDialogState::new(kind));
        self.set_overlay(overlay);
        window.focus(&self.focus_handle);
        cx.notify();
    }

    fn current_filtered_actions(&self) -> Vec<ActionDescriptor> {
        let base = if let Some(item) = self.selected_item.as_ref() {
            build_context_actions(item, self.active_target_name.as_deref().unwrap_or(""))
        } else {
            build_empty_context_actions(self.total_items > 0)
        };
        filter_actions(&base, &self.action_filter_query)
    }

    fn execute_context_action(
        &mut self,
        kind: ActionKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match kind {
            ActionKind::PasteDefault => {
                self.set_overlay(ActiveOverlay::None);
                self.paste_selected(PasteMode::Default, window, cx);
            }
            ActionKind::CopyToClipboard => {
                self.set_overlay(ActiveOverlay::None);
                self.copy_selected_only(window, cx);
            }
            ActionKind::PasteFilePaths => {
                self.set_overlay(ActiveOverlay::None);
                self.paste_selected(PasteMode::FilePaths, window, cx);
            }
            ActionKind::OpenInBrowser => {
                if let Some(item) = self.selected_item.as_ref()
                    && let ClipPayload::Link { url } = &item.payload
                {
                    (self.send_command)(UiCommand::OpenUrl { url: url.clone() });
                }
                self.close_overlay(window, cx);
            }
            ActionKind::RevealInExplorer => {
                if let Some(item) = self.selected_item.as_ref()
                    && let ClipPayload::File { paths, .. } = &item.payload
                    && let Some(first) = paths.first()
                {
                    (self.send_command)(UiCommand::RevealInExplorer {
                        path: first.clone(),
                    });
                }
                self.close_overlay(window, cx);
            }
            ActionKind::TogglePin => {
                self.toggle_pin_selected(cx);
                self.close_overlay(window, cx);
            }
            ActionKind::DeleteEntry => {
                self.set_overlay(ActiveOverlay::None);
                self.trigger_delete_selected(window, cx);
            }
            ActionKind::DeleteAllEntries => {
                self.open_confirm_dialog(ConfirmDialogKind::DeleteAll, false, window, cx);
            }
            ActionKind::OpenSettings => {
                self.open_settings(window, cx);
            }
        }
    }

    fn execute_confirm_action(
        &mut self,
        action: ConfirmAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ConfirmAction::Cancel => {}
            ConfirmAction::ConfirmDeletePinned(id) => {
                (self.send_command)(UiCommand::DeleteItem { id });
            }
            ConfirmAction::ConfirmDeleteAll(scope) => {
                (self.send_command)(UiCommand::DeleteAll { scope });
            }
        }
        self.close_overlay(window, cx);
    }

    fn trigger_delete_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self
            .list_state
            .selected_entry()
            .map(|entry| (entry.id, entry.is_pinned));
        match resolve_delete_shortcut(selected) {
            DeleteTriggerOutcome::NoSelection => {}
            DeleteTriggerOutcome::DeleteImmediately(id) => {
                (self.send_command)(UiCommand::DeleteItem { id });
                window.focus(&self.search_input.focus_handle(cx));
                cx.notify();
            }
            DeleteTriggerOutcome::OpenOverlay(ActiveOverlay::ConfirmDeletePinned(id)) => {
                self.open_confirm_dialog(ConfirmDialogKind::DeletePinned(id), false, window, cx);
            }
            DeleteTriggerOutcome::OpenOverlay(other) => {
                self.set_overlay(other);
                cx.notify();
            }
        }
    }

    fn handle_settings_action(
        &mut self,
        action: SettingsAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            SettingsAction::Back => self.close_overlay(window, cx),
            SettingsAction::UpdateConfig(next) => {
                self.settings_state.max_items_error = None;
                self.settings_state.max_image_mb_error = None;
                self.dispatch_config_update(next, cx);
            }
            SettingsAction::ToggleRecordHotkey => {
                self.settings_state.is_recording_hotkey = !self.settings_state.is_recording_hotkey;
                self.settings_state.hotkey_error = None;
                if self.settings_state.is_recording_hotkey {
                    window.focus(&self.focus_handle);
                }
                cx.notify();
            }
            SettingsAction::ResetHotkey => {
                self.settings_state.is_recording_hotkey = false;
                self.settings_state.hotkey_error = None;
                let mut next = self.config.clone();
                next.hotkey = default_win_v_chord();
                self.dispatch_config_update(next, cx);
            }
            SettingsAction::AddExcludedApp => self.submit_excluded_app(window, cx),
            SettingsAction::RemoveExcludedApp(idx) => {
                let mut next = self.config.clone();
                if idx < next.privacy.excluded_apps.len() {
                    next.privacy.excluded_apps.remove(idx);
                    self.settings_state.excluded_app_error = None;
                    self.dispatch_config_update(next, cx);
                }
            }
            SettingsAction::ApplyMaxItems => self.submit_max_items(window, cx),
            SettingsAction::ApplyMaxImageMb => self.submit_max_image_mb(window, cx),
            SettingsAction::OpenClearHistoryConfirm => {
                self.open_confirm_dialog(ConfirmDialogKind::DeleteAll, true, window, cx);
            }
        }
    }

    fn submit_excluded_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self
            .settings_state
            .excluded_app_input
            .read(cx)
            .value()
            .to_string();
        match append_excluded_app(&self.config.privacy.excluded_apps, &raw) {
            Ok(updated_apps) => {
                self.settings_state.excluded_app_error = None;
                self.settings_state
                    .excluded_app_input
                    .update(cx, |state, cx| state.set_value("", window, cx));
                let mut next = self.config.clone();
                next.privacy.excluded_apps = updated_apps;
                self.dispatch_config_update(next, cx);
            }
            Err(message) => {
                self.settings_state.excluded_app_error = Some(message);
                cx.notify();
            }
        }
    }

    fn submit_max_items(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let raw = self
            .settings_state
            .max_items_input
            .read(cx)
            .value()
            .to_string();
        match parse_positive_setting(&raw, "Maximum items", MAX_ALLOWED_ITEMS) {
            Ok(max_items) => {
                self.settings_state.max_items_error = None;
                let mut next = self.config.clone();
                next.history.max_items = max_items;
                self.dispatch_config_update(next, cx);
            }
            Err(message) => {
                self.settings_state.max_items_error = Some(message);
                cx.notify();
            }
        }
    }

    fn submit_max_image_mb(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let raw = self
            .settings_state
            .max_image_mb_input
            .read(cx)
            .value()
            .to_string();
        match parse_positive_setting(&raw, "Maximum image size", MAX_ALLOWED_IMAGE_MB) {
            Ok(max_image_mb) => {
                self.settings_state.max_image_mb_error = None;
                let mut next = self.config.clone();
                next.history.max_image_mb = max_image_mb;
                self.dispatch_config_update(next, cx);
            }
            Err(message) => {
                self.settings_state.max_image_mb_error = Some(message);
                cx.notify();
            }
        }
    }

    fn dispatch_config_update(&mut self, next: Config, cx: &mut Context<Self>) {
        (self.send_command)(UiCommand::UpdateConfig(next));
        cx.notify();
    }

    fn hide_popup(
        &mut self,
        after_hide: Option<UiCommand>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.clear_preview_on_hide(window, cx);
        self.popup_visible = false;
        if should_clear_notification_on_hide(self.notification_seen_while_visible) {
            self.clear_notification();
        }
        self.clear_transient_overlay_state();
        self.set_overlay(ActiveOverlay::None);
        let hide_cb = Rc::clone(&self.hide_and_send);
        hide_cb(after_hide, cx);
        cx.notify();
    }

    fn select_row_index(&mut self, row_index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.list_state.select_row(row_index) {
            let id = self.list_state.selected_id();
            self.request_selected_detail(id, false, Some(window), cx);
            cx.notify();
        }
    }

    fn after_keyboard_navigation(
        &mut self,
        moved: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !moved {
            return;
        }
        if let Some(row_idx) = self.list_state.selected_row_index() {
            let target = scroll_target_for_row(self.list_state.rows(), row_idx);
            let strategy = if target == 0 {
                ScrollStrategy::Top
            } else {
                ScrollStrategy::Center
            };
            self.list_scroll.scroll_to_item(target, strategy);
        }
        let id = self.list_state.selected_id();
        self.request_selected_detail(id, false, Some(window), cx);
        cx.notify();
    }

    fn paste_selected(&mut self, mode: PasteMode, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.list_state.selected_entry() else {
            return;
        };
        if mode == PasteMode::FilePaths && entry.content_type != ContentType::File {
            return;
        }
        let id = entry.id;
        let target = self.active_target;
        self.clear_notification();
        self.hide_popup(
            Some(UiCommand::Paste { id, mode, target }),
            Some(window),
            cx,
        );
    }

    fn copy_selected_only(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.list_state.selected_id() else {
            return;
        };
        self.clear_notification();
        self.hide_popup(Some(UiCommand::CopyOnly { id }), Some(window), cx);
    }

    fn toggle_pin_selected(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.list_state.selected_id() else {
            return;
        };
        (self.send_command)(UiCommand::TogglePin { id });
        cx.notify();
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.active_overlay {
            ActiveOverlay::Settings => self.handle_settings_key_down(event, window, cx),
            ActiveOverlay::ConfirmDeletePinned(_) | ActiveOverlay::ConfirmDeleteAll => {
                self.handle_confirm_key_down(event, window, cx);
            }
            ActiveOverlay::TypeFilter => self.handle_type_filter_key_down(event, window, cx),
            ActiveOverlay::ActionPanel => self.handle_action_panel_key_down(event, window, cx),
            ActiveOverlay::None => self.handle_main_list_key_down(event, window, cx),
        }
    }

    fn handle_settings_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mods = &event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        let no_mods = !mods.control && !mods.alt && !mods.shift && !mods.platform;
        let ctrl_only = mods.control && !mods.alt && !mods.shift && !mods.platform;

        if self.settings_state.is_recording_hotkey {
            cx.stop_propagation();
            window.prevent_default();
            if no_mods && key == "escape" {
                self.settings_state.is_recording_hotkey = false;
                self.settings_state.hotkey_error = None;
                cx.notify();
                return;
            }
            match gpui_keystroke_to_chord(&event.keystroke) {
                Ok(chord) => {
                    self.settings_state.is_recording_hotkey = false;
                    self.settings_state.hotkey_error = None;
                    let mut next = self.config.clone();
                    next.hotkey = chord;
                    self.dispatch_config_update(next, cx);
                }
                Err(message) => {
                    self.settings_state.hotkey_error = Some(message.to_owned());
                    cx.notify();
                }
            }
            return;
        }

        if (no_mods && key == "escape") || (ctrl_only && key.eq_ignore_ascii_case("w")) {
            cx.stop_propagation();
            window.prevent_default();
            self.close_overlay(window, cx);
        }
    }

    fn handle_confirm_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mods = &event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        let no_mods = !mods.control && !mods.alt && !mods.shift && !mods.platform;
        let shift_only = mods.shift && !mods.control && !mods.alt && !mods.platform;
        let ctrl_only = mods.control && !mods.alt && !mods.shift && !mods.platform;

        cx.stop_propagation();
        window.prevent_default();

        if (no_mods && key == "escape") || (ctrl_only && key.eq_ignore_ascii_case("w")) {
            self.close_overlay(window, cx);
            return;
        }

        let Some(state) = self.confirm_dialog_state.as_mut() else {
            self.close_overlay(window, cx);
            return;
        };

        if no_mods && matches!(key, "tab" | "right" | "down") {
            state.move_next();
            cx.notify();
        } else if (shift_only && key == "tab") || (no_mods && matches!(key, "left" | "up")) {
            state.move_prev();
            cx.notify();
        } else if no_mods && key == "enter" {
            let action = state.selected_action();
            self.execute_confirm_action(action, window, cx);
        }
    }

    fn handle_type_filter_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mods = &event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        let no_mods = !mods.control && !mods.alt && !mods.shift && !mods.platform;
        let ctrl_only = mods.control && !mods.alt && !mods.shift && !mods.platform;

        if no_mods && key == "up" {
            cx.stop_propagation();
            window.prevent_default();
            self.type_filter_state.move_prev();
            cx.notify();
        } else if no_mods && key == "down" {
            cx.stop_propagation();
            window.prevent_default();
            self.type_filter_state.move_next();
            cx.notify();
        } else if no_mods && key == "enter" {
            cx.stop_propagation();
            window.prevent_default();
            let chosen = self.type_filter_state.highlighted_filter();
            self.apply_type_filter(chosen, window, cx);
        } else if (no_mods && key == "escape")
            || (ctrl_only && (key.eq_ignore_ascii_case("p") || key.eq_ignore_ascii_case("w")))
        {
            cx.stop_propagation();
            window.prevent_default();
            self.close_overlay(window, cx);
        }
    }

    fn handle_action_panel_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mods = &event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        let no_mods = !mods.control && !mods.alt && !mods.shift && !mods.platform;
        let ctrl_only = mods.control && !mods.alt && !mods.shift && !mods.platform;

        if no_mods && key == "up" {
            cx.stop_propagation();
            window.prevent_default();
            let len = self.current_filtered_actions().len();
            self.action_panel_state.move_prev(len);
            cx.notify();
        } else if no_mods && key == "down" {
            cx.stop_propagation();
            window.prevent_default();
            let len = self.current_filtered_actions().len();
            self.action_panel_state.move_next(len);
            cx.notify();
        } else if no_mods && key == "enter" {
            cx.stop_propagation();
            window.prevent_default();
            let actions = self.current_filtered_actions();
            self.action_panel_state.clamp(actions.len());
            if let Some(selected) = actions.get(self.action_panel_state.highlighted_index()) {
                self.execute_context_action(selected.kind, window, cx);
            }
        } else if (no_mods && key == "escape")
            || (ctrl_only && (key.eq_ignore_ascii_case("k") || key.eq_ignore_ascii_case("w")))
        {
            cx.stop_propagation();
            window.prevent_default();
            self.close_overlay(window, cx);
        }
    }

    fn handle_main_list_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mods = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        let no_mods = !mods.control && !mods.alt && !mods.shift && !mods.platform;
        let ctrl_only = mods.control && !mods.alt && !mods.shift && !mods.platform;

        if self.try_handle_list_navigation(key, no_mods, ctrl_only, window, cx) {
            return;
        }
        if self.try_handle_item_action_shortcuts(key, mods, window, cx) {
            return;
        }
        if (no_mods && key == "escape") || (ctrl_only && key.eq_ignore_ascii_case("w")) {
            cx.stop_propagation();
            window.prevent_default();
            let (next_overlay, outcome) = resolve_escape_action(self.active_overlay);
            match outcome {
                EscapeOutcome::HideWindow => {
                    self.hide_popup(Some(UiCommand::PopupHidden), Some(window), cx);
                }
                EscapeOutcome::CloseOverlay => {
                    self.set_overlay(next_overlay);
                    window.focus(&self.search_input.focus_handle(cx));
                    cx.notify();
                }
            }
        }
    }

    fn try_handle_list_navigation(
        &mut self,
        key: &str,
        no_mods: bool,
        ctrl_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // Preserve Windows text-editing keys inside Input (Ctrl+X/C/V/A, Home/End without Ctrl).
        let moved = if no_mods && key == "up" {
            self.list_state.move_prev()
        } else if no_mods && key == "down" {
            self.list_state.move_next()
        } else if no_mods && key == "pageup" {
            self.list_state.page_up(PAGE_JUMP_ROWS)
        } else if no_mods && key == "pagedown" {
            self.list_state.page_down(PAGE_JUMP_ROWS)
        } else if ctrl_only && key == "home" {
            self.list_state.jump_first()
        } else if ctrl_only && key == "end" {
            self.list_state.jump_last()
        } else {
            return false;
        };

        cx.stop_propagation();
        window.prevent_default();
        self.after_keyboard_navigation(moved, window, cx);
        true
    }

    fn try_handle_item_action_shortcuts(
        &mut self,
        key: &str,
        mods: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let no_mods = !mods.control && !mods.alt && !mods.shift && !mods.platform;
        let shift_only = mods.shift && !mods.control && !mods.alt && !mods.platform;
        let ctrl_only = mods.control && !mods.alt && !mods.shift && !mods.platform;
        let ctrl_shift = mods.control && mods.shift && !mods.alt && !mods.platform;

        if no_mods && key == "enter" {
            self.paste_selected(PasteMode::Default, window, cx);
        } else if shift_only && key == "enter" {
            self.paste_selected(PasteMode::FilePaths, window, cx);
        } else if ctrl_only && key == "enter" {
            self.copy_selected_only(window, cx);
        } else if ctrl_shift && key.eq_ignore_ascii_case("p") {
            self.toggle_pin_selected(cx);
        } else if ctrl_only && key.eq_ignore_ascii_case("p") {
            self.toggle_type_filter_overlay(window, cx);
        } else if ctrl_only && key.eq_ignore_ascii_case("k") {
            self.toggle_action_panel(window, cx);
        } else if ctrl_only && key == "delete" {
            self.trigger_delete_selected(window, cx);
        } else if ctrl_shift && key == "delete" {
            self.open_confirm_dialog(ConfirmDialogKind::DeleteAll, false, window, cx);
        } else if ctrl_only && key == "," {
            self.open_settings(window, cx);
        } else {
            return false;
        }

        cx.stop_propagation();
        window.prevent_default();
        true
    }

    fn render_left_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette;
        let row_count = self.list_state.rows().len();

        let content = if row_count == 0 {
            let empty_msg = if self.total_items == 0 {
                "No clipboard items yet"
            } else {
                "No matching items"
            };
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .px_4()
                .child(
                    div()
                        .text_sm()
                        .text_color(palette.text_muted)
                        .child(empty_msg),
                )
                .into_any_element()
        } else {
            let view = cx.entity().downgrade();
            uniform_list("clip-history-list", row_count, move |range, _window, cx| {
                let Some(entity) = view.upgrade() else {
                    return Vec::new();
                };
                let this = entity.read(cx);
                let rows = this.list_state.rows();
                let selected_row = this.list_state.selected_row_index();
                let palette = this.palette;

                range
                    .filter_map(|row_index| {
                        let row = rows.get(row_index)?;
                        match row {
                            ListRow::SectionHeader(kind) => {
                                Some(render_section_header(*kind, &palette).into_any_element())
                            }
                            ListRow::Entry(entry) => {
                                let is_selected = selected_row == Some(row_index);
                                let click_view = entity.downgrade();
                                let el = render_entry_row(row_index, entry, is_selected, &palette)
                                    .on_click(move |event: &ClickEvent, window, cx| {
                                        let Some(entity) = click_view.upgrade() else {
                                            return;
                                        };
                                        entity.update(cx, |this, cx| {
                                            this.select_row_index(row_index, window, cx);
                                            if event.click_count() >= 2 {
                                                this.paste_selected(PasteMode::Default, window, cx);
                                            }
                                        });
                                    });
                                Some(el.into_any_element())
                            }
                        }
                    })
                    .collect()
            })
            .track_scroll(self.list_scroll.clone())
            .size_full()
            .into_any_element()
        };

        div()
            .w(relative(0.42))
            .h_full()
            .min_w_0()
            .overflow_hidden()
            .py_1()
            .child(content)
    }

    fn render_right_pane(&self) -> impl IntoElement {
        let palette = self.palette;
        let source_icon = self
            .selected_item
            .as_ref()
            .and_then(|item| item.source_app.icon_key.as_deref())
            .and_then(|key| self.icon_cache.get(key));

        div()
            .flex_1()
            .h_full()
            .min_w_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(render_preview_pane(
                self.selected_item.as_ref(),
                &self.image_preview,
                &palette,
            ))
            .child(div().h(px(1.0)).w_full().bg(palette.border))
            .child(render_metadata_pane(
                self.selected_item.as_ref(),
                source_icon,
                &palette,
            ))
    }

    fn render_active_overlay(&mut self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let palette = self.palette;
        let entity = cx.entity().downgrade();

        match self.active_overlay {
            ActiveOverlay::None | ActiveOverlay::Settings => None,
            ActiveOverlay::TypeFilter => {
                let on_select: crate::ui::components::type_filter_popover::FilterSelectCallback =
                    Rc::new(
                        move |filter: TypeFilter, window: &mut Window, cx: &mut App| {
                            if let Some(view) = entity.upgrade() {
                                view.update(cx, |this, cx| {
                                    this.apply_type_filter(filter, window, cx);
                                });
                            }
                        },
                    );
                Some(
                    render_type_filter_popover(
                        self.type_filter_state,
                        self.filter,
                        &palette,
                        &on_select,
                        cx.listener(|this, _event, window, cx| this.close_overlay(window, cx)),
                    )
                    .into_any_element(),
                )
            }
            ActiveOverlay::ActionPanel => {
                let actions = self.current_filtered_actions();
                self.action_panel_state.clamp(actions.len());
                let on_execute: crate::ui::components::action_panel::ActionExecuteCallback =
                    Rc::new(move |kind: ActionKind, window: &mut Window, cx: &mut App| {
                        if let Some(view) = entity.upgrade() {
                            view.update(cx, |this, cx| {
                                this.execute_context_action(kind, window, cx);
                            });
                        }
                    });
                Some(
                    render_action_panel(
                        &actions,
                        self.action_panel_state,
                        &self.action_filter_input,
                        &palette,
                        &on_execute,
                        cx.listener(|this, _event, window, cx| this.close_overlay(window, cx)),
                    )
                    .into_any_element(),
                )
            }
            ActiveOverlay::ConfirmDeletePinned(_) | ActiveOverlay::ConfirmDeleteAll => {
                let fallback_kind = match self.active_overlay {
                    ActiveOverlay::ConfirmDeletePinned(id) => ConfirmDialogKind::DeletePinned(id),
                    _ => ConfirmDialogKind::DeleteAll,
                };
                let state = self
                    .confirm_dialog_state
                    .unwrap_or_else(|| ConfirmDialogState::new(fallback_kind));
                let on_action: crate::ui::components::confirm_dialog::ConfirmActionCallback =
                    Rc::new(
                        move |action: ConfirmAction, window: &mut Window, cx: &mut App| {
                            if let Some(view) = entity.upgrade() {
                                view.update(cx, |this, cx| {
                                    this.execute_confirm_action(action, window, cx);
                                });
                            }
                        },
                    );
                Some(
                    render_confirm_dialog(
                        state,
                        &palette,
                        &on_action,
                        cx.listener(|this, _event, window, cx| this.close_overlay(window, cx)),
                    )
                    .into_any_element(),
                )
            }
        }
    }
    fn render_settings_body(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let palette = self.palette;
        let entity = cx.entity().downgrade();
        let on_action: crate::ui::views::settings::SettingsActionCallback = Rc::new(
            move |action: SettingsAction, window: &mut Window, cx: &mut App| {
                if let Some(view) = entity.upgrade() {
                    view.update(cx, |this, cx| {
                        this.handle_settings_action(action, window, cx);
                    });
                }
            },
        );
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .child(render_settings_view(
                &self.config,
                self.active_hotkey_backend,
                &self.settings_state,
                &palette,
                &on_action,
            ))
            .into_any_element()
    }

    fn render_main_body(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let palette = self.palette;
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(render_search_bar(
                &self.search_input,
                self.filter,
                self.active_overlay == ActiveOverlay::TypeFilter,
                &palette,
                cx.listener(|this, _event, window, cx| {
                    this.toggle_type_filter_overlay(window, cx);
                }),
            ))
            .child(div().h(px(1.0)).w_full().bg(palette.border))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .child(self.render_left_pane(cx))
                    .child(div().w(px(1.0)).h_full().bg(palette.border))
                    .child(self.render_right_pane()),
            )
            .into_any_element()
    }
}

impl Render for MainPopupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let show_settings =
            should_render_settings_body(self.active_overlay, self.confirm_return_to_settings);
        if self.pending_settings_input_sync && show_settings {
            self.pending_settings_input_sync = false;
            self.settings_state
                .sync_numeric_inputs_from_config(&self.config, window, cx);
        }

        let palette = self.palette;
        let surface_bg = palette.window_surface(self.backdrop_active);
        let has_selection = self.list_state.selected_id().is_some();
        let show_actions =
            footer_shows_actions(self.active_overlay, self.confirm_return_to_settings);

        let body = if show_settings {
            self.render_settings_body(cx)
        } else {
            self.render_main_body(cx)
        };

        let overlay = self.render_active_overlay(cx);

        div()
            .id("raymob-main-popup")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(surface_bg)
            .text_color(palette.text_primary)
            .border_1()
            .border_color(palette.border)
            .capture_key_down(cx.listener(Self::handle_key_down))
            .child(body)
            .child(div().h(px(1.0)).w_full().bg(palette.border))
            .child(render_footer_bar(
                self.active_target_name.as_deref(),
                has_selection,
                self.is_paused,
                self.active_overlay == ActiveOverlay::ActionPanel,
                show_actions,
                self.notification.as_ref(),
                &palette,
                cx.listener(|this, _event, window, cx| {
                    this.toggle_action_panel(window, cx);
                }),
            ))
            .children(overlay)
    }
}

fn should_refresh_metadata_only(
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

#[cfg(test)]
mod tests {
    use raymob_core::domain::{
        BlobId, ClipId, ClipItem, ClipPayload, ContentHash, ContentType, ExeName, RgbaImage,
        SourceAppInfo,
    };

    use super::{
        ActiveOverlay, DeleteTriggerOutcome, EscapeOutcome, resolve_delete_shortcut,
        resolve_escape_action, should_refresh_metadata_only,
    };
    use crate::ui::{components::preview_pane::ImagePreviewState, rgba_to_render_image};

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
        use super::{resolve_overlay_dismiss, should_render_settings_body};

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
        use super::footer_shows_actions;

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
        use std::time::Duration;

        use super::{notification_dismiss_duration, should_clear_notification_on_hide};
        use crate::coordinator::NotificationKind;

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
}
