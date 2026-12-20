use gpui::{Context, Focusable, KeyDownEvent, Modifiers, ScrollStrategy, Window};
use raymob_core::{domain::ContentType, ports::PasteMode};

use super::{ActiveOverlay, EscapeOutcome, MainPopupView, resolve_escape_action};
use crate::{
    coordinator::UiCommand,
    ui::components::{
        clip_list::scroll_target_for_row, confirm_dialog::ConfirmDialogKind,
        hotkey_recorder::gpui_keystroke_to_chord,
    },
};

const PAGE_JUMP_ROWS: usize = 10;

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
}
