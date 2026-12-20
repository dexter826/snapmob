use std::{collections::HashMap, rc::Rc, sync::Arc};

use gpui::{
    App, ClickEvent, Context, Entity, Focusable, IntoElement, KeyDownEvent, ParentElement, Render,
    RenderImage, ScrollStrategy, Styled, Subscription, UniformListScrollHandle, Window, div,
    prelude::*, px, relative, uniform_list,
};
use gpui_component::input::{InputEvent, InputState};
use raymob_core::{
    config::AppearanceConfig,
    domain::{ClipId, ClipItem, ClipPayload, ContentType, RgbaImage, TypeFilter},
    ports::PasteMode,
};
use raymob_platform::{WinWindowController, WindowTarget};

use crate::{
    coordinator::{AppStateSnapshot, UiCommand, UiEvent, UiNotification},
    ui::{
        components::{
            clip_list::{
                ClipListState, ListRow, render_entry_row, render_section_header,
                scroll_target_for_row,
            },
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
                    this.hide_popup(Some(UiCommand::PopupHidden), Some(window), cx);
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
                let matches_selected = self.selected_item.as_ref().is_some_and(|item| {
                    matches!(
                        &item.payload,
                        ClipPayload::Image { blob_id: cur, .. } if *cur == blob_id
                    )
                });
                if !matches_selected {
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
                let matches_selected = self.selected_item.as_ref().is_some_and(|item| {
                    matches!(
                        &item.payload,
                        ClipPayload::Image { blob_id: cur, .. } if *cur == blob_id
                    )
                });
                if matches_selected {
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

    fn set_overlay(&mut self, overlay: ActiveOverlay) {
        self.active_overlay = overlay;
        if let Some(controller) = &self.window_controller {
            controller.set_overlay_open(overlay != ActiveOverlay::None);
        }
    }

    fn hide_popup(
        &mut self,
        after_hide: Option<UiCommand>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.clear_preview_on_hide(window, cx);
        self.popup_visible = false;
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

    fn cycle_type_filter(&mut self, cx: &mut Context<Self>) {
        self.filter = next_type_filter(self.filter);
        (self.send_command)(UiCommand::QueryChanged {
            query: self.query.clone(),
            filter: self.filter,
        });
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
        self.notification = None;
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
        self.notification = None;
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
            self.after_keyboard_navigation(moved, window, cx);
            return;
        }
        if no_mods && key == "down" {
            cx.stop_propagation();
            window.prevent_default();
            let moved = self.list_state.move_next();
            self.after_keyboard_navigation(moved, window, cx);
            return;
        }
        if no_mods && key == "pageup" {
            cx.stop_propagation();
            window.prevent_default();
            let moved = self.list_state.page_up(PAGE_JUMP_ROWS);
            self.after_keyboard_navigation(moved, window, cx);
            return;
        }
        if no_mods && key == "pagedown" {
            cx.stop_propagation();
            window.prevent_default();
            let moved = self.list_state.page_down(PAGE_JUMP_ROWS);
            self.after_keyboard_navigation(moved, window, cx);
            return;
        }
        if ctrl_only && key == "home" {
            cx.stop_propagation();
            window.prevent_default();
            let moved = self.list_state.jump_first();
            self.after_keyboard_navigation(moved, window, cx);
            return;
        }
        if ctrl_only && key == "end" {
            cx.stop_propagation();
            window.prevent_default();
            let moved = self.list_state.jump_last();
            self.after_keyboard_navigation(moved, window, cx);
            return;
        }
        if no_mods && key == "enter" {
            cx.stop_propagation();
            window.prevent_default();
            self.paste_selected(PasteMode::Default, window, cx);
            return;
        }
        if shift_only && key == "enter" {
            cx.stop_propagation();
            window.prevent_default();
            self.paste_selected(PasteMode::FilePaths, window, cx);
            return;
        }
        if ctrl_only && key == "enter" {
            cx.stop_propagation();
            window.prevent_default();
            self.copy_selected_only(window, cx);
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
                self.hide_popup(Some(UiCommand::PopupHidden), Some(window), cx);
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

    use super::should_refresh_metadata_only;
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

        // Hide -> reopen resets selection (`was_reset = true`) and clears `selected_item` + preview:
        // must force full detail + image decode (`refresh_metadata_only == false`).
        assert!(!should_refresh_metadata_only(
            true,
            id,
            id,
            None,
            &ImagePreviewState::Loading,
        ));

        // Even if `selected_item` still held the same image while preview was cleared to Loading,
        // must force full image decode.
        assert!(!should_refresh_metadata_only(
            false,
            id,
            id,
            Some(&img),
            &ImagePreviewState::Loading,
        ));

        // Even on reopen with a Ready preview, `was_reset` forces full detail load.
        assert!(!should_refresh_metadata_only(
            true,
            id,
            id,
            Some(&img),
            &ready,
        ));

        // Live background snapshot while visible with the same Image already Ready:
        // must keep `refresh_metadata_only == true` (no flicker or redundant decode).
        assert!(should_refresh_metadata_only(
            false,
            id,
            id,
            Some(&img),
            &ready,
        ));

        // Selection changed to another item: must force full detail + decode.
        let other = Some(ClipId::new(2).expect("positive id"));
        assert!(!should_refresh_metadata_only(
            false,
            id,
            other,
            Some(&img),
            &ready,
        ));
    }
}
