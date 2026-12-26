use gpui::{Context, Focusable, Window};
use snapmob_core::domain::{ClipId, TypeFilter};

use super::MainPopupView;
use crate::{
    coordinator::{PasteMode, UiCommand},
    ui::components::{
        action_panel::{
            ActionDescriptor, ActionKind, ActionPanelState, build_context_actions,
            build_empty_context_actions, filter_actions,
        },
        app_menu::{AppMenuAction, AppMenuState},
        confirm_dialog::{ConfirmAction, ConfirmDialogKind, ConfirmDialogState},
        type_filter_popover::TypeFilterPopoverState,
    },
};

/// Algebraic state of the active in-app overlay so invalid state combinations
/// (e.g., confirm overlay without dialog state or stale return-to-settings flags) are unrepresentable.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ActiveOverlay {
    #[default]
    None,
    AppMenu(AppMenuState),
    TypeFilter(TypeFilterPopoverState),
    ActionPanel {
        state: ActionPanelState,
        cached_actions: Vec<ActionDescriptor>,
    },
    Confirm {
        dialog: ConfirmDialogState,
        return_to_settings: bool,
    },
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteTriggerOutcome {
    NoSelection,
    DeleteImmediately(ClipId),
    ConfirmDeletePinned(ClipId),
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
        Some((id, true)) => DeleteTriggerOutcome::ConfirmDeletePinned(id),
    }
}

/// Resolves `Esc` / `Ctrl+W` / backdrop dismiss for the current overlay state.
#[must_use]
pub const fn resolve_overlay_dismiss(
    active_overlay: &ActiveOverlay,
) -> (ActiveOverlay, EscapeOutcome) {
    match active_overlay {
        ActiveOverlay::None => (ActiveOverlay::None, EscapeOutcome::HideWindow),
        ActiveOverlay::Confirm {
            return_to_settings: true,
            ..
        } => (ActiveOverlay::Settings, EscapeOutcome::CloseOverlay),
        ActiveOverlay::AppMenu(_)
        | ActiveOverlay::TypeFilter(_)
        | ActiveOverlay::ActionPanel { .. }
        | ActiveOverlay::Confirm {
            return_to_settings: false,
            ..
        }
        | ActiveOverlay::Settings => (ActiveOverlay::None, EscapeOutcome::CloseOverlay),
    }
}

/// Returns whether the Settings page should render behind the current overlay.
#[must_use]
pub const fn should_render_settings_body(active_overlay: &ActiveOverlay) -> bool {
    matches!(
        active_overlay,
        ActiveOverlay::Settings
            | ActiveOverlay::Confirm {
                return_to_settings: true,
                ..
            }
    )
}

/// Returns whether the footer should show the paste hint and clickable `Actions [Ctrl+K]` button.
#[must_use]
pub const fn footer_shows_actions(active_overlay: &ActiveOverlay) -> bool {
    !should_render_settings_body(active_overlay)
        && matches!(
            active_overlay,
            ActiveOverlay::None | ActiveOverlay::ActionPanel { .. }
        )
}

impl MainPopupView {
    pub(super) fn clear_hotkey_recording(&mut self) {
        self.settings_state.is_recording_hotkey = false;
        self.settings_state.hotkey_error = None;
    }

    pub(super) fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (next_overlay, outcome) = resolve_overlay_dismiss(&self.active_overlay);
        match outcome {
            EscapeOutcome::HideWindow => {
                self.hide_popup(Some(UiCommand::PopupHidden), Some(window), cx);
            }
            EscapeOutcome::CloseOverlay => {
                self.clear_hotkey_recording();
                self.active_overlay = next_overlay;
                if matches!(self.active_overlay, ActiveOverlay::Settings) {
                    window.focus(&self.focus_handle);
                } else {
                    window.focus(&self.search_input.focus_handle(cx));
                }
                cx.notify();
            }
        }
    }

    pub(super) fn toggle_app_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.active_overlay, ActiveOverlay::Confirm { .. }) {
            return;
        }
        if matches!(self.active_overlay, ActiveOverlay::AppMenu(_)) {
            self.close_overlay(window, cx);
        } else {
            self.clear_hotkey_recording();
            self.active_overlay = ActiveOverlay::AppMenu(AppMenuState::default());
            window.focus(&self.focus_handle);
            cx.notify();
        }
    }

    pub(super) fn execute_app_menu_action(
        &mut self,
        action: AppMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            AppMenuAction::TogglePause => {
                self.close_overlay(window, cx);
                (self.send_command)(UiCommand::TogglePause);
            }
            AppMenuAction::OpenSettings => {
                self.open_settings(window, cx);
            }
            AppMenuAction::Quit => {
                self.close_overlay(window, cx);
                window.dispatch_action(Box::new(crate::tray::QuitApp), cx);
            }
        }
    }

    pub(super) fn toggle_type_filter_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.active_overlay, ActiveOverlay::TypeFilter(_)) {
            self.close_overlay(window, cx);
        } else {
            self.clear_hotkey_recording();
            self.active_overlay =
                ActiveOverlay::TypeFilter(TypeFilterPopoverState::from_active(self.filter));
            window.focus(&self.focus_handle);
            cx.notify();
        }
    }

    pub(super) fn apply_type_filter(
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

    pub(super) fn open_action_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(
            self.active_overlay,
            ActiveOverlay::Settings | ActiveOverlay::Confirm { .. }
        ) {
            return;
        }
        self.action_filter_query.clear();
        self.clear_hotkey_recording();
        self.action_filter_input
            .update(cx, |state, cx| state.set_value("", window, cx));
        let cached_actions = self.compute_filtered_actions();
        self.active_overlay = ActiveOverlay::ActionPanel {
            state: ActionPanelState::default(),
            cached_actions,
        };
        window.focus(&self.action_filter_input.focus_handle(cx));
        cx.notify();
    }

    pub(super) fn toggle_action_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(
            self.active_overlay,
            ActiveOverlay::Settings | ActiveOverlay::Confirm { .. }
        ) {
            return;
        }
        if matches!(self.active_overlay, ActiveOverlay::ActionPanel { .. }) {
            self.close_overlay(window, cx);
        } else {
            self.open_action_panel(window, cx);
        }
    }

    pub(super) fn open_confirm_dialog(
        &mut self,
        kind: ConfirmDialogKind,
        return_to_settings: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_hotkey_recording();
        self.active_overlay = ActiveOverlay::Confirm {
            dialog: ConfirmDialogState::new(kind),
            return_to_settings,
        };
        window.focus(&self.focus_handle);
        cx.notify();
    }

    /// Recomputes and caches filtered Action Panel items when the panel is open and its
    /// inputs (filter query, active target window name, list selection, or total items) change.
    pub(super) fn refresh_action_panel_cache(&mut self) {
        if !matches!(self.active_overlay, ActiveOverlay::ActionPanel { .. }) {
            return;
        }
        let actions = self.compute_filtered_actions();
        if let ActiveOverlay::ActionPanel {
            state,
            cached_actions,
        } = &mut self.active_overlay
        {
            state.clamp(actions.len());
            *cached_actions = actions;
        }
    }

    fn compute_filtered_actions(&self) -> Vec<ActionDescriptor> {
        let base = if let Some(entry) = self.list_state.selected_entry() {
            build_context_actions(
                entry.content_type,
                entry.is_pinned,
                self.active_target_name.as_deref().unwrap_or(""),
            )
        } else {
            build_empty_context_actions(self.total_items > 0)
        };
        filter_actions(&base, &self.action_filter_query)
    }

    pub(super) fn execute_context_action(
        &mut self,
        kind: ActionKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match kind {
            ActionKind::PasteDefault => {
                self.active_overlay = ActiveOverlay::None;
                self.paste_selected(PasteMode::Default, window, cx);
            }
            ActionKind::CopyToClipboard => {
                self.active_overlay = ActiveOverlay::None;
                self.copy_selected_only(window, cx);
            }
            ActionKind::PasteFilePaths => {
                self.active_overlay = ActiveOverlay::None;
                self.paste_selected(PasteMode::FilePaths, window, cx);
            }
            ActionKind::OpenInBrowser => {
                if let Some(id) = self.list_state.selected_id() {
                    (self.send_command)(UiCommand::OpenItemUrl { id });
                }
                self.close_overlay(window, cx);
            }
            ActionKind::RevealInExplorer => {
                if let Some(id) = self.list_state.selected_id() {
                    (self.send_command)(UiCommand::RevealItemInExplorer { id });
                }
                self.close_overlay(window, cx);
            }
            ActionKind::TogglePin => {
                self.toggle_pin_selected(cx);
                self.close_overlay(window, cx);
            }
            ActionKind::DeleteEntry => {
                self.active_overlay = ActiveOverlay::None;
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

    pub(super) fn execute_confirm_action(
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

    pub(super) fn trigger_delete_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
            DeleteTriggerOutcome::ConfirmDeletePinned(id) => {
                self.open_confirm_dialog(ConfirmDialogKind::DeletePinned(id), false, window, cx);
            }
        }
    }
}
