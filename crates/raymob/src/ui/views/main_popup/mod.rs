mod events;
mod keymap;
mod overlays;
mod render;
#[cfg(test)]
mod tests;

use std::{collections::HashMap, rc::Rc, sync::Arc};

use gpui::{
    App, Context, Entity, FocusHandle, Focusable, RenderImage, ScrollStrategy, Subscription,
    UniformListScrollHandle, Window, prelude::*,
};
use gpui_component::input::{InputEvent, InputState};
use raymob_core::{
    config::{AppearanceConfig, Config},
    domain::{ClipItem, TypeFilter},
    ports::HotkeyBackendKind,
};
use raymob_platform::{WinWindowController, WindowTarget};

pub use events::{notification_dismiss_duration, should_clear_notification_on_hide};
pub use overlays::{
    ActiveOverlay, EscapeOutcome, footer_shows_actions, resolve_escape_action,
    should_render_settings_body,
};
#[allow(
    unused_imports,
    reason = "re-exported to preserve main_popup module public API"
)]
pub use overlays::{DeleteTriggerOutcome, resolve_delete_shortcut, resolve_overlay_dismiss};

use crate::{
    coordinator::{UiCommand, UiNotification},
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

#[allow(
    clippy::struct_excessive_bools,
    reason = "UI view tracks independent visibility, pause, and appearance flags"
)]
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
    pub(super) active_overlay: ActiveOverlay,
    pub(super) type_filter_state: TypeFilterPopoverState,
    pub(super) action_panel_state: ActionPanelState,
    pub(super) confirm_dialog_state: Option<ConfirmDialogState>,
    pub(super) confirm_return_to_settings: bool,
    pub(super) pending_settings_input_sync: bool,
    pub(super) settings_state: SettingsPanelState,
    pub(super) config: Config,
    pub(super) active_hotkey_backend: Option<HotkeyBackendKind>,
    pub(super) active_target: Option<WindowTarget>,
    pub(super) active_target_name: Option<String>,
    pub(super) selected_item: Option<ClipItem>,
    pub(super) selection_request_id: u64,
    pub(super) image_preview: ImagePreviewState,
    pub(super) icon_cache: HashMap<String, Arc<RenderImage>>,
    pub(super) notification: Option<UiNotification>,
    pub(super) notification_generation: u64,
    pub(super) notification_seen_while_visible: bool,
    pub(super) appearance: AppearanceConfig,
    pub(super) system_is_dark: bool,
    pub(super) backdrop_active: bool,
    pub(super) palette: ThemePalette,
    pub(super) send_command: CommandSender,
    pub(super) hide_and_send: HideCallback,
    pub(super) window_controller: Option<Rc<WinWindowController>>,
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

    pub(super) fn hide_popup(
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
}
