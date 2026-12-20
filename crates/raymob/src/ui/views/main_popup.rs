use std::{collections::HashMap, rc::Rc, sync::Arc};

use gpui::{
    App, ClickEvent, Context, Entity, Focusable, IntoElement, KeyDownEvent, ParentElement, Render,
    RenderImage, ScrollStrategy, Styled, Subscription, UniformListScrollHandle, Window, div,
    prelude::*, px, relative, uniform_list,
};
use gpui_component::input::{InputEvent, InputState};
use raymob_core::{
    config::AppearanceConfig,
    domain::{ClipId, ClipItem, ClipPayload, ContentType, TypeFilter},
    ports::PasteMode,
};
use raymob_platform::{WinWindowController, WindowTarget};

use crate::{
    coordinator::{AppStateSnapshot, UiCommand, UiEvent, UiNotification},
    ui::{
        components::{
            clip_list::{ClipListState, ListRow, render_entry_row, render_section_header},
            footer_bar::render_footer_bar,
            metadata_pane::render_metadata_pane,
            preview_pane::{ImagePreviewState, render_preview_pane},
            search_bar::{next_type_filter, render_search_bar},
        },
        rgba_to_render_image,
        theme::ThemePalette,
    },
};

const PAGE_JUMP_ROWS: usize = 10;
const MAX_CACHED_ICONS: usize = 64;

/// Tracks which in-app overlay is active (hook for Task 8 overlays and `Esc` handling).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(
    dead_code,
    reason = "overlay variants prepare Esc and focus-loss hooks for Task 8"
)]
pub enum ActiveOverlay {
    #[default]
    None,
    TypeFilterMenu,
    ActionPanel,
    ConfirmDelete,
    ConfirmDeleteAll,
    Settings,
}

pub type CommandSender = Rc<dyn Fn(UiCommand)>;
pub type HideCallback = Rc<dyn Fn(Option<UiCommand>, &mut App)>;

#[allow(
    clippy::struct_excessive_bools,
    reason = "UI view tracks independent visibility, pause, and appearance flags"
)]
pub struct MainPopupView {
    search_input: Entity<InputState>,
    list_state: ClipListState,
    list_scroll: UniformListScrollHandle,
    query: String,
    filter: TypeFilter,
    total_items: usize,
    is_paused: bool,
    popup_visible: bool,
    reset_selection_on_next_snapshot: bool,
    active_overlay: ActiveOverlay,
    active_target: Option<WindowTarget>,
    active_target_name: Option<String>,
    selected_item: Option<ClipItem>,
    selection_request_id: u64,
    image_preview: ImagePreviewState,
    icon_cache: HashMap<String, Arc<RenderImage>>,
    notification: Option<UiNotification>,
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
        appearance: AppearanceConfig,
        system_is_dark: bool,
        backdrop_active: bool,
        is_paused: bool,
        send_command: CommandSender,
        hide_and_send: HideCallback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search clipboard history..."));
        window.focus(&search_input.focus_handle(cx));

        let input_sub = cx.subscribe(&search_input, |this, input, event: &InputEvent, cx| {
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
                    this.hide_popup(Some(UiCommand::PopupHidden), cx);
                }
            }
        });

        let palette = ThemePalette::resolve(appearance.theme, system_is_dark);

        Self {
            search_input,
            list_state: ClipListState::default(),
            list_scroll: UniformListScrollHandle::new(),
            query: String::new(),
            filter: TypeFilter::All,
            total_items: 0,
            is_paused,
            popup_visible: false,
            reset_selection_on_next_snapshot: true,
            active_overlay: ActiveOverlay::None,
            active_target: None,
            active_target_name: None,
            selected_item: None,
            selection_request_id: 0,
            image_preview: ImagePreviewState::Loading,
            icon_cache: HashMap::new(),
            notification: None,
            appearance,
            system_is_dark,
            backdrop_active,
            palette,
            send_command,
            hide_and_send,
            window_controller: None,
            _subscriptions: vec![input_sub, activation_sub],
        }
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
        self.query.clear();
        self.filter = TypeFilter::All;

        self.search_input
            .update(cx, |state, cx| state.set_value("", window, cx));
        window.focus(&self.search_input.focus_handle(cx));
        self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);

        (self.send_command)(UiCommand::PopupOpened { target });
        cx.notify();
    }

    pub fn on_popup_hidden_external(&mut self, cx: &mut Context<Self>) {
        if !self.popup_visible {
            return;
        }
        self.clear_preview_on_hide();
        self.popup_visible = false;
        self.set_overlay(ActiveOverlay::None);
        (self.send_command)(UiCommand::PopupHidden);
        cx.notify();
    }

    pub fn handle_ui_event(&mut self, event: UiEvent, cx: &mut Context<Self>) {
        match event {
            UiEvent::StateUpdated(snapshot) => {
                self.apply_snapshot(snapshot, cx);
            }
            UiEvent::SelectedItemLoaded { request_id, item } => {
                if request_id != self.selection_request_id {
                    return;
                }
                self.selected_item = item;
                if let Some(item) = &self.selected_item
                    && !matches!(item.payload, ClipPayload::Image { .. })
                {
                    self.image_preview = ImagePreviewState::Loading;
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
                let matches_selected = self.selected_item.as_ref().is_some_and(|item| {
                    matches!(
                        &item.payload,
                        ClipPayload::Image { blob_id: cur, .. } if *cur == blob_id
                    )
                });
                if !matches_selected {
                    return;
                }
                self.image_preview = rgba_to_render_image(&image)
                    .map_or(ImagePreviewState::Failed, ImagePreviewState::Ready);
                cx.notify();
            }
            UiEvent::PreviewFailed {
                request_id,
                blob_id,
            } => {
                if !self.popup_visible || request_id != self.selection_request_id {
                    return;
                }
                let matches_selected = self.selected_item.as_ref().is_some_and(|item| {
                    matches!(
                        &item.payload,
                        ClipPayload::Image { blob_id: cur, .. } if *cur == blob_id
                    )
                });
                if matches_selected {
                    self.image_preview = ImagePreviewState::Failed;
                    cx.notify();
                }
            }
            UiEvent::IconResolved { icon_key, icon } => {
                if let Some(render_image) = rgba_to_render_image(&icon) {
                    if self.icon_cache.len() >= MAX_CACHED_ICONS {
                        self.icon_cache.clear();
                    }
                    self.icon_cache.insert(icon_key, render_image);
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
                    self.notification = Some(notice);
                    cx.notify();
                }
            }
            UiEvent::PauseChanged { is_paused } => {
                self.is_paused = is_paused;
                cx.notify();
            }
            UiEvent::Notification(notice) => {
                self.notification = Some(notice);
                cx.notify();
            }
        }
    }

    pub fn set_notification(&mut self, notice: UiNotification, cx: &mut Context<Self>) {
        self.notification = Some(notice);
        cx.notify();
    }

    fn apply_snapshot(&mut self, snapshot: AppStateSnapshot, cx: &mut Context<Self>) {
        let prev_selected = self.list_state.selected_id();
        self.total_items = snapshot.total_items;
        self.is_paused = snapshot.is_paused;
        self.appearance = snapshot.appearance;
        self.palette = ThemePalette::resolve(self.appearance.theme, self.system_is_dark);

        let preserve = if self.reset_selection_on_next_snapshot {
            self.reset_selection_on_next_snapshot = false;
            None
        } else {
            prev_selected
        };
        self.list_state.set_rows(snapshot.rows, preserve);

        let next_selected = self.list_state.selected_id();
        if self.popup_visible {
            if next_selected != prev_selected
                || self.selected_item.as_ref().map(|item| item.id) != next_selected
                || next_selected.is_some()
            {
                self.request_selected_detail(next_selected);
            }
        } else {
            self.selected_item = None;
            self.image_preview = ImagePreviewState::Loading;
        }

        if let Some(row_idx) = self.list_state.selected_row_index() {
            self.list_scroll
                .scroll_to_item(row_idx, ScrollStrategy::Top);
        }

        cx.notify();
    }

    fn request_selected_detail(&mut self, id: Option<ClipId>) {
        self.selection_request_id = self.selection_request_id.wrapping_add(1);
        self.image_preview = ImagePreviewState::Loading;

        let Some(id) = id else {
            self.selected_item = None;
            return;
        };

        (self.send_command)(UiCommand::SelectItem {
            id,
            request_id: self.selection_request_id,
        });
    }

    fn clear_preview_on_hide(&mut self) {
        self.selection_request_id = self.selection_request_id.wrapping_add(1);
        self.image_preview = ImagePreviewState::Loading;
    }

    fn set_overlay(&mut self, overlay: ActiveOverlay) {
        self.active_overlay = overlay;
        if let Some(controller) = &self.window_controller {
            controller.set_overlay_open(overlay != ActiveOverlay::None);
        }
    }

    fn hide_popup(&mut self, after_hide: Option<UiCommand>, cx: &mut Context<Self>) {
        self.clear_preview_on_hide();
        self.popup_visible = false;
        self.set_overlay(ActiveOverlay::None);
        let hide_cb = Rc::clone(&self.hide_and_send);
        hide_cb(after_hide, cx);
        cx.notify();
    }

    fn select_row_index(&mut self, row_index: usize, cx: &mut Context<Self>) {
        if self.list_state.select_row(row_index) {
            let id = self.list_state.selected_id();
            self.request_selected_detail(id);
            cx.notify();
        }
    }

    fn after_keyboard_navigation(&mut self, moved: bool, cx: &mut Context<Self>) {
        if !moved {
            return;
        }
        if let Some(row_idx) = self.list_state.selected_row_index() {
            self.list_scroll
                .scroll_to_item(row_idx, ScrollStrategy::Center);
        }
        let id = self.list_state.selected_id();
        self.request_selected_detail(id);
        cx.notify();
    }

    fn cycle_type_filter(&mut self, cx: &mut Context<Self>) {
        self.filter = next_type_filter(self.filter);
        (self.send_command)(UiCommand::QueryChanged {
            query: self.query.clone(),
            filter: self.filter,
        });
        cx.notify();
    }

    fn paste_selected(&mut self, mode: PasteMode, cx: &mut Context<Self>) {
        let Some(entry) = self.list_state.selected_entry() else {
            return;
        };
        if mode == PasteMode::FilePaths && entry.content_type != ContentType::File {
            return;
        }
        let id = entry.id;
        let target = self.active_target;
        self.notification = None;
        self.hide_popup(Some(UiCommand::Paste { id, mode, target }), cx);
    }

    fn copy_selected_only(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.list_state.selected_id() else {
            return;
        };
        self.notification = None;
        self.hide_popup(Some(UiCommand::CopyOnly { id }), cx);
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
        let ks = &event.keystroke;
        let mods = &ks.modifiers;
        let key = ks.key.as_str();
        let no_mods = !mods.control && !mods.alt && !mods.shift && !mods.platform;
        let ctrl_only = mods.control && !mods.alt && !mods.shift && !mods.platform;
        let shift_only = mods.shift && !mods.control && !mods.alt && !mods.platform;
        let ctrl_shift = mods.control && mods.shift && !mods.alt && !mods.platform;

        // Preserve Windows text-editing keys inside Input (Ctrl+X/C/V/A, Home/End without Ctrl).
        if no_mods && key == "up" {
            cx.stop_propagation();
            window.prevent_default();
            let moved = self.list_state.move_prev();
            self.after_keyboard_navigation(moved, cx);
            return;
        }
        if no_mods && key == "down" {
            cx.stop_propagation();
            window.prevent_default();
            let moved = self.list_state.move_next();
            self.after_keyboard_navigation(moved, cx);
            return;
        }
        if no_mods && key == "pageup" {
            cx.stop_propagation();
            window.prevent_default();
            let moved = self.list_state.page_up(PAGE_JUMP_ROWS);
            self.after_keyboard_navigation(moved, cx);
            return;
        }
        if no_mods && key == "pagedown" {
            cx.stop_propagation();
            window.prevent_default();
            let moved = self.list_state.page_down(PAGE_JUMP_ROWS);
            self.after_keyboard_navigation(moved, cx);
            return;
        }
        if ctrl_only && key == "home" {
            cx.stop_propagation();
            window.prevent_default();
            let moved = self.list_state.jump_first();
            self.after_keyboard_navigation(moved, cx);
            return;
        }
        if ctrl_only && key == "end" {
            cx.stop_propagation();
            window.prevent_default();
            let moved = self.list_state.jump_last();
            self.after_keyboard_navigation(moved, cx);
            return;
        }
        if no_mods && key == "enter" {
            cx.stop_propagation();
            window.prevent_default();
            self.paste_selected(PasteMode::Default, cx);
            return;
        }
        if shift_only && key == "enter" {
            cx.stop_propagation();
            window.prevent_default();
            self.paste_selected(PasteMode::FilePaths, cx);
            return;
        }
        if ctrl_only && key == "enter" {
            cx.stop_propagation();
            window.prevent_default();
            self.copy_selected_only(cx);
            return;
        }
        if ctrl_shift && key.eq_ignore_ascii_case("p") {
            cx.stop_propagation();
            window.prevent_default();
            self.toggle_pin_selected(cx);
            return;
        }
        if ctrl_only && key.eq_ignore_ascii_case("p") {
            cx.stop_propagation();
            window.prevent_default();
            self.cycle_type_filter(cx);
            return;
        }
        if (no_mods && key == "escape") || (ctrl_only && key.eq_ignore_ascii_case("w")) {
            cx.stop_propagation();
            window.prevent_default();
            if self.active_overlay == ActiveOverlay::None {
                self.hide_popup(Some(UiCommand::PopupHidden), cx);
            } else {
                self.set_overlay(ActiveOverlay::None);
                cx.notify();
            }
        }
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
                                    .on_click(move |event: &ClickEvent, _window, cx| {
                                        let Some(entity) = click_view.upgrade() else {
                                            return;
                                        };
                                        entity.update(cx, |this, cx| {
                                            this.select_row_index(row_index, cx);
                                            if event.click_count() >= 2 {
                                                this.paste_selected(PasteMode::Default, cx);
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
}

impl Render for MainPopupView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette;
        let surface_bg = palette.window_surface(self.backdrop_active);
        let has_selection = self.list_state.selected_id().is_some();

        div()
            .id("raymob-main-popup")
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(surface_bg)
            .text_color(palette.text_primary)
            .border_1()
            .border_color(palette.border)
            .capture_key_down(cx.listener(Self::handle_key_down))
            .child(render_search_bar(
                &self.search_input,
                self.filter,
                &palette,
                cx.listener(|this, _event, _window, cx| {
                    this.cycle_type_filter(cx);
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
            .child(div().h(px(1.0)).w_full().bg(palette.border))
            .child(render_footer_bar(
                self.active_target_name.as_deref(),
                has_selection,
                self.is_paused,
                self.notification.as_ref(),
                &palette,
            ))
    }
}
