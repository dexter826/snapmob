mod events;
mod keymap;
mod media;
mod overlays;
mod render;
mod settings_actions;
#[cfg(test)]
mod tests;

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
};

use gpui::{
    App, Context, Entity, FocusHandle, Focusable, RenderImage, ScrollStrategy, Subscription,
    UniformListScrollHandle, Window, prelude::*,
};
use gpui_component::input::{InputEvent, InputState};
use raymob_core::{
    config::{AppearanceConfig, Config},
    domain::{BlobId, ClipItem, TypeFilter},
    ports::HotkeyBackendKind,
};
use raymob_platform::{WinWindowController, WindowTarget};

use events::{notification_dismiss_duration, should_clear_notification_on_hide};
use overlays::{
    ActiveOverlay, EscapeOutcome, footer_shows_actions, resolve_escape_action,
    should_render_settings_body,
};
#[cfg(test)]
use overlays::{DeleteTriggerOutcome, resolve_delete_shortcut, resolve_overlay_dismiss};
use settings_actions::NumericSettingField;

use crate::{
    coordinator::{LinkPreviewRender, UiCommand, UiNotification},
    ui::{
        components::{
            action_panel::ActionPanelState, clip_list::ClipListState,
            confirm_dialog::ConfirmDialogState, preview_pane::ImagePreviewState,
            type_filter_popover::TypeFilterPopoverState,
        },
        theme::ThemePalette,
        views::settings::SettingsPanelState,
    },
};

pub type CommandSender = Rc<dyn Fn(UiCommand)>;
pub type HideCallback = Rc<dyn Fn(Option<UiCommand>, &mut App)>;

pub struct MainPopupInit {
    pub config: Config,
    pub active_hotkey_backend: Option<HotkeyBackendKind>,
    pub system_is_dark: bool,
    pub backdrop_active: bool,
    pub is_paused: bool,
    pub send_command: CommandSender,
    pub hide_and_send: HideCallback,
}

#[derive(Default)]
pub(super) struct OverlayState {
    pub(super) active: ActiveOverlay,
    pub(super) type_filter: TypeFilterPopoverState,
    pub(super) action_panel: ActionPanelState,
    pub(super) confirm_dialog: Option<ConfirmDialogState>,
    pub(super) confirm_return_to_settings: bool,
}

#[derive(Default)]
pub(super) struct NotificationState {
    pub(super) current: Option<UiNotification>,
    pub(super) generation: u64,
    pub(super) seen_while_visible: bool,
}

#[derive(Default)]
pub(super) struct MediaCacheState {
    pub(super) image_preview: ImagePreviewState,
    pub(super) icon_cache: HashMap<String, Arc<RenderImage>>,
    pub(super) image_thumbnails: HashMap<BlobId, Arc<RenderImage>>,
    pub(super) requested_thumbnails: HashSet<BlobId>,
    pub(super) favicons: HashMap<String, Arc<RenderImage>>,
    pub(super) requested_favicon_hosts: HashSet<String>,
    pub(super) link_previews: HashMap<String, LinkPreviewRender>,
}

#[derive(Clone, Copy)]
pub(super) struct AppearanceState {
    pub(super) config: AppearanceConfig,
    pub(super) system_is_dark: bool,
    pub(super) backdrop_active: bool,
    pub(super) palette: ThemePalette,
}

impl AppearanceState {
    fn new(config: AppearanceConfig, system_is_dark: bool, backdrop_active: bool) -> Self {
        Self {
            config,
            system_is_dark,
            backdrop_active,
            palette: ThemePalette::resolve(config.theme, system_is_dark),
        }
    }

    pub(super) fn update_config(&mut self, config: AppearanceConfig) {
        self.config = config;
        self.palette = ThemePalette::resolve(config.theme, self.system_is_dark);
    }

    pub(super) fn set_all(
        &mut self,
        config: AppearanceConfig,
        system_is_dark: bool,
        backdrop_active: bool,
    ) {
        self.config = config;
        self.system_is_dark = system_is_dark;
        self.backdrop_active = backdrop_active;
        self.palette = ThemePalette::resolve(config.theme, system_is_dark);
    }
}

pub struct MainPopupView {
    pub(super) focus_handle: FocusHandle,
    pub(super) search_input: Entity<InputState>,
    pub(super) action_filter_input: Entity<InputState>,
    pub(super) action_filter_query: String,
    pub(super) list_state: ClipListState,
    pub(super) list_scroll: UniformListScrollHandle,
    pub(super) query: String,
    pub(super) filter: TypeFilter,
    pub(super) total_items: usize,
    pub(super) is_paused: bool,
    pub(super) popup_visible: bool,
    pub(super) reset_selection_on_next_snapshot: bool,
    pub(super) overlay: OverlayState,
    pub(super) settings_state: SettingsPanelState,
    pub(super) config: Config,
    pub(super) active_hotkey_backend: Option<HotkeyBackendKind>,
    pub(super) active_target: Option<WindowTarget>,
    pub(super) active_target_name: Option<String>,
    pub(super) selected_item: Option<ClipItem>,
    pub(super) selection_request_id: u64,
    pub(super) media: MediaCacheState,
    pub(super) notification: NotificationState,
    pub(super) appearance: AppearanceState,
    pub(super) send_command: CommandSender,
    pub(super) hide_and_send: HideCallback,
    pub(super) window_controller: Option<Rc<WinWindowController>>,
    _subscriptions: Vec<Subscription>,
}

impl MainPopupView {
    pub fn new(init: MainPopupInit, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search clipboard history..."));
        let action_filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search actions..."));
        let settings_state = SettingsPanelState::new(&init.config, window, cx);
        window.focus(&search_input.focus_handle(cx));

        let subscriptions = Self::bind_subscriptions(
            &search_input,
            &action_filter_input,
            &settings_state,
            window,
            cx,
        );

        let appearance = AppearanceState::new(
            init.config.appearance,
            init.system_is_dark,
            init.backdrop_active,
        );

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
            is_paused: init.is_paused,
            popup_visible: false,
            reset_selection_on_next_snapshot: true,
            overlay: OverlayState::default(),
            settings_state,
            config: init.config,
            active_hotkey_backend: init.active_hotkey_backend,
            active_target: None,
            active_target_name: None,
            selected_item: None,
            selection_request_id: 0,
            media: MediaCacheState::default(),
            notification: NotificationState::default(),
            appearance,
            send_command: init.send_command,
            hide_and_send: init.hide_and_send,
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
                        this.overlay.action_panel.reset();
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

        let max_items_enter_sub = cx.subscribe(
            &settings_state.max_items_input,
            |this, _input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_numeric_setting(NumericSettingField::MaxItems, cx);
                }
            },
        );

        let max_image_enter_sub = cx.subscribe(
            &settings_state.max_image_mb_input,
            |this, _input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_numeric_setting(NumericSettingField::MaxImageMb, cx);
                }
            },
        );

        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active()
                && this.popup_visible
                && this.overlay.active == ActiveOverlay::None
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
        self.appearance
            .set_all(appearance, system_is_dark, backdrop_active);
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

        if let Some(kind) = self.notification.current.as_ref().map(|notice| notice.kind)
            && !self.notification.seen_while_visible
        {
            self.notification.seen_while_visible = true;
            self.notification.generation = self.notification.generation.wrapping_add(1);
            Self::schedule_notification_dismiss(
                self.notification.generation,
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
        self.clear_transient_overlay_state();
        self.set_overlay(ActiveOverlay::Settings);
        window.focus(&self.focus_handle);
        cx.notify();
    }

    /// Reverts visibility when Win32 `show()` fails (e.g. `ForegroundDenied`) without discarding
    /// a pending notification that the user never got to see.
    pub fn on_popup_show_failed(&mut self, cx: &mut Context<Self>) {
        if self.notification.current.is_some() {
            self.notification.seen_while_visible = false;
            self.notification.generation = self.notification.generation.wrapping_add(1);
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
        if should_clear_notification_on_hide(self.notification.seen_while_visible) {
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
        for (_, old_icon) in self.media.icon_cache.drain() {
            cx.drop_image(old_icon, None);
        }
        self.clear_image_thumbnails(None, cx);
        self.clear_link_media(None, cx);
    }

    pub(super) fn hide_popup(
        &mut self,
        after_hide: Option<UiCommand>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.clear_preview_on_hide(window, cx);
        self.popup_visible = false;
        if should_clear_notification_on_hide(self.notification.seen_while_visible) {
            self.clear_notification();
        }
        self.clear_transient_overlay_state();
        self.set_overlay(ActiveOverlay::None);
        let hide_cb = Rc::clone(&self.hide_and_send);
        hide_cb(after_hide, cx);
        cx.notify();
    }
}
