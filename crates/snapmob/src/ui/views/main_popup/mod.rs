mod events;
mod keymap;
mod media;
mod overlays;
mod render;
mod settings_actions;
#[cfg(test)]
mod tests;

use std::{rc::Rc, sync::Arc};

use gpui::{
    App, Context, Entity, FocusHandle, Focusable, RenderImage, ScrollStrategy, Subscription,
    UniformListScrollHandle, Window, prelude::*,
};
use gpui_component::input::{InputEvent, InputState};
use snapmob_core::{
    config::{AppearanceConfig, BackdropMode, Config},
    domain::{BlobId, ClipItem, TypeFilter},
    ports::HotkeyBackendKind,
};
use snapmob_platform::{WinWindowController, WindowTarget};

use events::{notification_dismiss_duration, should_clear_notification_on_hide};
use media::{
    BoundedImageCache, BoundedKeySet, MAX_CACHED_FAVICONS, MAX_CACHED_ICONS,
    MAX_CACHED_LINK_PREVIEWS, MAX_CACHED_THUMBNAILS, MAX_REQUESTED_TRACKING,
};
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
        assets::load_brand_icon_render_image,
        components::{
            action_panel::ActionPanelState, app_menu::AppMenuState, clip_list::ClipListState,
            confirm_dialog::ConfirmDialogState, preview_pane::ImagePreviewState,
            type_filter_popover::TypeFilterPopoverState,
        },
        theme::{ThemePalette, detect_mono_font},
        views::settings::SettingsPanelState,
    },
};

pub type CommandSender = Rc<dyn Fn(UiCommand)>;
pub type HideCallback = Rc<dyn Fn(Option<UiCommand>, &mut App)>;

pub struct MainPopupInit {
    pub config: Config,
    pub active_hotkey_backend: Option<HotkeyBackendKind>,
    pub system_is_dark: bool,
    pub effective_backdrop: BackdropMode,
    pub is_paused: bool,
    pub send_command: CommandSender,
    pub hide_and_send: HideCallback,
}

#[derive(Default)]
pub(super) struct OverlayState {
    pub(super) active: ActiveOverlay,
    pub(super) app_menu: AppMenuState,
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

struct MediaCacheState {
    brand_icon: Option<Arc<RenderImage>>,
    image_preview: ImagePreviewState,
    icon_cache: BoundedImageCache<String, Arc<RenderImage>>,
    image_thumbnails: BoundedImageCache<BlobId, Arc<RenderImage>>,
    requested_thumbnails: BoundedKeySet<BlobId>,
    favicons: BoundedImageCache<String, Arc<RenderImage>>,
    requested_favicon_hosts: BoundedKeySet<String>,
    link_previews: BoundedImageCache<String, LinkPreviewRender>,
    link_media_epoch: u64,
}

impl MediaCacheState {
    fn new() -> Self {
        Self {
            brand_icon: load_brand_icon_render_image(),
            image_preview: ImagePreviewState::default(),
            icon_cache: BoundedImageCache::new(MAX_CACHED_ICONS),
            image_thumbnails: BoundedImageCache::new(MAX_CACHED_THUMBNAILS),
            requested_thumbnails: BoundedKeySet::new(MAX_REQUESTED_TRACKING),
            favicons: BoundedImageCache::new(MAX_CACHED_FAVICONS),
            requested_favicon_hosts: BoundedKeySet::new(MAX_REQUESTED_TRACKING),
            link_previews: BoundedImageCache::new(MAX_CACHED_LINK_PREVIEWS),
            link_media_epoch: 0,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct AppearanceState {
    pub(super) config: AppearanceConfig,
    pub(super) system_is_dark: bool,
    pub(super) effective_backdrop: BackdropMode,
    pub(super) mono_font: &'static str,
    pub(super) palette: ThemePalette,
}

impl AppearanceState {
    fn new(
        config: AppearanceConfig,
        system_is_dark: bool,
        effective_backdrop: BackdropMode,
        mono_font: &'static str,
    ) -> Self {
        Self {
            config,
            system_is_dark,
            effective_backdrop,
            mono_font,
            palette: ThemePalette::resolve(config.theme, system_is_dark, effective_backdrop)
                .with_mono_font(mono_font),
        }
    }

    pub(super) fn update_config(&mut self, config: AppearanceConfig) {
        self.config = config;
        self.palette =
            ThemePalette::resolve(config.theme, self.system_is_dark, self.effective_backdrop)
                .with_mono_font(self.mono_font);
    }

    pub(super) fn set_all(
        &mut self,
        config: AppearanceConfig,
        system_is_dark: bool,
        effective_backdrop: BackdropMode,
    ) {
        self.config = config;
        self.system_is_dark = system_is_dark;
        self.effective_backdrop = effective_backdrop;
        self.palette = ThemePalette::resolve(config.theme, system_is_dark, effective_backdrop)
            .with_mono_font(self.mono_font);
    }
}

pub struct MainPopupView {
    pub(super) focus_handle: FocusHandle,
    pub(super) search_input: Entity<InputState>,
    pub(super) preview_input: Entity<InputState>,
    pub(super) last_preview_input_text: String,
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
    media: MediaCacheState,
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
        let preview_input =
            cx.new(|cx| InputState::new(window, cx).multi_line(true).soft_wrap(true));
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

        let mono_font = detect_mono_font(cx);
        let appearance = AppearanceState::new(
            init.config.appearance,
            init.system_is_dark,
            init.effective_backdrop,
            mono_font,
        );

        Self {
            focus_handle,
            search_input,
            preview_input,
            last_preview_input_text: String::new(),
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
            media: MediaCacheState::new(),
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
        effective_backdrop: BackdropMode,
        cx: &mut Context<Self>,
    ) {
        self.appearance
            .set_all(appearance, system_is_dark, effective_backdrop);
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
        self.sync_preview_input(Some(window), cx);
        window.focus(&self.search_input.focus_handle(cx));
        self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.request_missing_list_media();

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
        if let Some(brand_icon) = self.media.brand_icon.take() {
            cx.drop_image(brand_icon, None);
        }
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
