use gpui::{Context, Focusable, KeyDownEvent, Modifiers, ScrollStrategy, Window};
use snapmob_core::domain::ContentType;

use super::{ActiveOverlay, EscapeOutcome, MainPopupView, resolve_escape_action};
use crate::{
    coordinator::{ConfigPatch, PasteMode, UiCommand},
    ui::components::{
        clip_list::scroll_target_for_row, confirm_dialog::ConfirmDialogKind,
        hotkey_recorder::gpui_keystroke_to_chord,
    },
};

const PAGE_JUMP_ROWS: usize = 10;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ModifierChord {
    None,
    Shift,
    Ctrl,
    CtrlShift,
    Other,
}

pub(super) fn should_bypass_list_navigation(
    preview_focused: bool,
    key: &str,
    chord: ModifierChord,
) -> bool {
    preview_focused
        && chord == ModifierChord::None
        && matches!(key, "up" | "down" | "pageup" | "pagedown")
}

impl ModifierChord {
    const fn from_modifiers(mods: Modifiers) -> Self {
        if mods.alt || mods.platform {
            return Self::Other;
        }
        match (mods.control, mods.shift) {
            (false, false) => Self::None,
            (false, true) => Self::Shift,
            (true, false) => Self::Ctrl,
            (true, true) => Self::CtrlShift,
        }
    }

    fn is_close_chord(self, key: &str) -> bool {
        (self == Self::None && key == "escape")
            || (self == Self::Ctrl && key.eq_ignore_ascii_case("w"))
    }
}

impl MainPopupView {
    pub(super) fn select_row_index(
        &mut self,
        row_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.list_state.select_row(row_index) {
            let id = self.list_state.selected_id();
            self.request_selected_detail(id, false, Some(window), cx);
            self.request_missing_list_media();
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
        self.request_missing_list_media();
        let id = self.list_state.selected_id();
        self.request_selected_detail(id, false, Some(window), cx);
        cx.notify();
    }

    pub(super) fn paste_selected(
        &mut self,
        mode: PasteMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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

    pub(super) fn copy_selected_only(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.list_state.selected_id() else {
            return;
        };
        self.clear_notification();
        self.hide_popup(Some(UiCommand::CopyOnly { id }), Some(window), cx);
    }

    pub(super) fn toggle_pin_selected(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.list_state.selected_id() else {
            return;
        };
        (self.send_command)(UiCommand::TogglePin { id });
        cx.notify();
    }

    pub(super) fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.overlay.active {
            ActiveOverlay::Settings => self.handle_settings_key_down(event, window, cx),
            ActiveOverlay::ConfirmDeletePinned(_) | ActiveOverlay::ConfirmDeleteAll => {
                self.handle_confirm_key_down(event, window, cx);
            }
            ActiveOverlay::AppMenu => self.handle_app_menu_key_down(event, window, cx),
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
        let chord = ModifierChord::from_modifiers(event.keystroke.modifiers);
        let key = event.keystroke.key.as_str();

        if self.settings_state.is_recording_hotkey {
            cx.stop_propagation();
            window.prevent_default();
            if chord == ModifierChord::None && key == "escape" {
                self.settings_state.is_recording_hotkey = false;
                self.settings_state.hotkey_error = None;
                cx.notify();
                return;
            }
            match gpui_keystroke_to_chord(&event.keystroke) {
                Ok(hotkey) => {
                    self.settings_state.is_recording_hotkey = false;
                    self.settings_state.hotkey_error = None;
                    self.patch_config(ConfigPatch::SetHotkey(hotkey), cx);
                }
                Err(message) => {
                    self.settings_state.hotkey_error = Some(message.to_owned());
                    cx.notify();
                }
            }
            return;
        }

        if chord.is_close_chord(key) {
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
        let chord = ModifierChord::from_modifiers(event.keystroke.modifiers);
        let key = event.keystroke.key.as_str();

        cx.stop_propagation();
        window.prevent_default();

        if chord.is_close_chord(key) {
            self.close_overlay(window, cx);
            return;
        }

        let Some(state) = self.overlay.confirm_dialog.as_mut() else {
            self.close_overlay(window, cx);
            return;
        };

        if chord == ModifierChord::None && matches!(key, "tab" | "right" | "down") {
            state.move_next();
            cx.notify();
        } else if (chord == ModifierChord::Shift && key == "tab")
            || (chord == ModifierChord::None && matches!(key, "left" | "up"))
        {
            state.move_prev();
            cx.notify();
        } else if chord == ModifierChord::None && key == "enter" {
            let action = state.selected_action();
            self.execute_confirm_action(action, window, cx);
        }
    }

    fn handle_app_menu_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chord = ModifierChord::from_modifiers(event.keystroke.modifiers);
        let key = event.keystroke.key.as_str();

        if chord == ModifierChord::None && key == "up" {
            cx.stop_propagation();
            window.prevent_default();
            self.overlay.app_menu.move_prev();
            cx.notify();
        } else if chord == ModifierChord::None && key == "down" {
            cx.stop_propagation();
            window.prevent_default();
            self.overlay.app_menu.move_next();
            cx.notify();
        } else if chord == ModifierChord::None && key == "enter" {
            cx.stop_propagation();
            window.prevent_default();
            let action = self.overlay.app_menu.highlighted_action();
            self.execute_app_menu_action(action, window, cx);
        } else if chord == ModifierChord::Ctrl && key == "," {
            cx.stop_propagation();
            window.prevent_default();
            self.open_settings(window, cx);
        } else if chord.is_close_chord(key) {
            cx.stop_propagation();
            window.prevent_default();
            self.close_overlay(window, cx);
        }
    }

    fn handle_type_filter_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chord = ModifierChord::from_modifiers(event.keystroke.modifiers);
        let key = event.keystroke.key.as_str();

        if chord == ModifierChord::None && key == "up" {
            cx.stop_propagation();
            window.prevent_default();
            self.overlay.type_filter.move_prev();
            cx.notify();
        } else if chord == ModifierChord::None && key == "down" {
            cx.stop_propagation();
            window.prevent_default();
            self.overlay.type_filter.move_next();
            cx.notify();
        } else if chord == ModifierChord::None && key == "enter" {
            cx.stop_propagation();
            window.prevent_default();
            let chosen = self.overlay.type_filter.highlighted_filter();
            self.apply_type_filter(chosen, window, cx);
        } else if chord.is_close_chord(key)
            || (chord == ModifierChord::Ctrl && key.eq_ignore_ascii_case("p"))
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
        let chord = ModifierChord::from_modifiers(event.keystroke.modifiers);
        let key = event.keystroke.key.as_str();

        if chord == ModifierChord::None && key == "up" {
            cx.stop_propagation();
            window.prevent_default();
            let len = self.current_filtered_actions().len();
            self.overlay.action_panel.move_prev(len);
            cx.notify();
        } else if chord == ModifierChord::None && key == "down" {
            cx.stop_propagation();
            window.prevent_default();
            let len = self.current_filtered_actions().len();
            self.overlay.action_panel.move_next(len);
            cx.notify();
        } else if chord == ModifierChord::None && key == "enter" {
            cx.stop_propagation();
            window.prevent_default();
            let actions = self.current_filtered_actions();
            self.overlay.action_panel.clamp(actions.len());
            if let Some(selected) = actions.get(self.overlay.action_panel.highlighted_index()) {
                self.execute_context_action(selected.kind, window, cx);
            }
        } else if chord.is_close_chord(key)
            || (chord == ModifierChord::Ctrl && key.eq_ignore_ascii_case("k"))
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
        let chord = ModifierChord::from_modifiers(event.keystroke.modifiers);
        let key = event.keystroke.key.as_str();

        if self.try_handle_list_navigation(key, chord, window, cx) {
            return;
        }
        if self.try_handle_item_action_shortcuts(key, chord, window, cx) {
            return;
        }
        if chord.is_close_chord(key) {
            cx.stop_propagation();
            window.prevent_default();
            let (next_overlay, outcome) = resolve_escape_action(self.overlay.active);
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
        chord: ModifierChord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if should_bypass_list_navigation(
            self.preview_input.focus_handle(cx).is_focused(window),
            key,
            chord,
        ) {
            return false;
        }
        // Preserve Windows text-editing keys inside Input (Ctrl+X/C/V/A, Home/End without Ctrl).
        let moved = match (chord, key) {
            (ModifierChord::None, "up") => self.list_state.move_prev(),
            (ModifierChord::None, "down") => self.list_state.move_next(),
            (ModifierChord::None, "pageup") => self.list_state.page_up(PAGE_JUMP_ROWS),
            (ModifierChord::None, "pagedown") => self.list_state.page_down(PAGE_JUMP_ROWS),
            (ModifierChord::Ctrl, "home") => self.list_state.jump_first(),
            (ModifierChord::Ctrl, "end") => self.list_state.jump_last(),
            _ => return false,
        };

        cx.stop_propagation();
        window.prevent_default();
        self.after_keyboard_navigation(moved, window, cx);
        true
    }

    fn try_handle_item_action_shortcuts(
        &mut self,
        key: &str,
        chord: ModifierChord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if chord == ModifierChord::None && key == "enter" {
            self.paste_selected(PasteMode::Default, window, cx);
        } else if chord == ModifierChord::Shift && key == "enter" {
            self.paste_selected(PasteMode::FilePaths, window, cx);
        } else if chord == ModifierChord::Ctrl && key == "enter" {
            self.copy_selected_only(window, cx);
        } else if chord == ModifierChord::CtrlShift && key.eq_ignore_ascii_case("p") {
            self.toggle_pin_selected(cx);
        } else if chord == ModifierChord::Ctrl && key.eq_ignore_ascii_case("p") {
            self.toggle_type_filter_overlay(window, cx);
        } else if chord == ModifierChord::Ctrl && key.eq_ignore_ascii_case("k") {
            self.toggle_action_panel(window, cx);
        } else if chord == ModifierChord::Ctrl && key == "delete" {
            self.trigger_delete_selected(window, cx);
        } else if chord == ModifierChord::CtrlShift && key == "delete" {
            self.open_confirm_dialog(ConfirmDialogKind::DeleteAll, false, window, cx);
        } else if chord == ModifierChord::Ctrl && key == "," {
            self.open_settings(window, cx);
        } else {
            return false;
        }

        cx.stop_propagation();
        window.prevent_default();
        true
    }
}
