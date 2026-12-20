use gpui::{Context, Focusable, Window};
use snapmob_core::{
    domain::{ClipId, ClipPayload, TypeFilter},
    ports::PasteMode,
};

use super::MainPopupView;
use crate::{
    coordinator::UiCommand,
    ui::components::{
        action_panel::{
            ActionDescriptor, ActionKind, build_context_actions, build_empty_context_actions,
            filter_actions,
        },
        app_menu::AppMenuAction,
        confirm_dialog::{ConfirmAction, ConfirmDialogKind, ConfirmDialogState},
        type_filter_popover::TypeFilterPopoverState,
    },
};

/// Tracks which in-app overlay is active (controls `Esc` handling and focus-loss protection).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ActiveOverlay {
    #[default]
    None,
    AppMenu,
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
        ActiveOverlay::AppMenu
        | ActiveOverlay::TypeFilter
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

/// Returns whether the footer should show the paste hint and clickable `Actions [Ctrl+K]` button.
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

/// Resolves `Esc` / `Ctrl+W`: closes any active overlay without hiding the main window,
/// and hides the window only when already on the base view.
#[must_use]
pub const fn resolve_escape_action(
    active_overlay: ActiveOverlay,
) -> (ActiveOverlay, EscapeOutcome) {
    resolve_overlay_dismiss(active_overlay, false)
}

impl MainPopupView {
    pub(super) fn clear_transient_overlay_state(&mut self) {
        self.overlay.confirm_dialog = None;
        self.overlay.confirm_return_to_settings = false;
        self.settings_state.is_recording_hotkey = false;
        self.settings_state.hotkey_error = None;
    }

    pub(super) fn set_overlay(&mut self, overlay: ActiveOverlay) {
        self.overlay.active = overlay;
        if let Some(controller) = &self.window_controller {
            controller.set_overlay_open(overlay != ActiveOverlay::None);
        }
    }

    pub(super) fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (next_overlay, _) =
            resolve_overlay_dismiss(self.overlay.active, self.overlay.confirm_return_to_settings);
        self.clear_transient_overlay_state();
        self.set_overlay(next_overlay);
        if next_overlay == ActiveOverlay::Settings {
            window.focus(&self.focus_handle);
        } else {
            window.focus(&self.search_input.focus_handle(cx));
        }
        cx.notify();
    }

    pub(super) fn toggle_app_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(
            self.overlay.active,
            ActiveOverlay::ConfirmDeletePinned(_) | ActiveOverlay::ConfirmDeleteAll
        ) {
            return;
        }
        if self.overlay.active == ActiveOverlay::AppMenu {
            self.close_overlay(window, cx);
        } else {
            self.overlay.app_menu.reset();
            self.clear_transient_overlay_state();
            self.set_overlay(ActiveOverlay::AppMenu);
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
        if self.overlay.active == ActiveOverlay::TypeFilter {
            self.close_overlay(window, cx);
        } else {
            self.overlay.type_filter = TypeFilterPopoverState::from_active(self.filter);
            self.clear_transient_overlay_state();
            self.set_overlay(ActiveOverlay::TypeFilter);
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
            self.overlay.active,
            ActiveOverlay::Settings
                | ActiveOverlay::ConfirmDeletePinned(_)
                | ActiveOverlay::ConfirmDeleteAll
        ) {
            return;
        }
        self.action_filter_query.clear();
        self.overlay.action_panel.reset();
        self.clear_transient_overlay_state();
        self.action_filter_input
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.set_overlay(ActiveOverlay::ActionPanel);
        window.focus(&self.action_filter_input.focus_handle(cx));
        cx.notify();
    }

    pub(super) fn toggle_action_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(
            self.overlay.active,
            ActiveOverlay::Settings
                | ActiveOverlay::ConfirmDeletePinned(_)
                | ActiveOverlay::ConfirmDeleteAll
        ) {
            return;
        }
        if self.overlay.active == ActiveOverlay::ActionPanel {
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
        let overlay = match kind {
            ConfirmDialogKind::DeletePinned(id) => ActiveOverlay::ConfirmDeletePinned(id),
            ConfirmDialogKind::DeleteAll => ActiveOverlay::ConfirmDeleteAll,
        };
        self.clear_transient_overlay_state();
        self.overlay.confirm_return_to_settings = return_to_settings;
        self.overlay.confirm_dialog = Some(ConfirmDialogState::new(kind));
        self.set_overlay(overlay);
        window.focus(&self.focus_handle);
        cx.notify();
    }

    pub(super) fn current_filtered_actions(&self) -> Vec<ActionDescriptor> {
        let matched_item = self
            .selected_item
            .as_ref()
            .filter(|item| Some(item.id) == self.list_state.selected_id());
        let base = if let Some(item) = matched_item {
            build_context_actions(item, self.active_target_name.as_deref().unwrap_or(""))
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
            DeleteTriggerOutcome::OpenOverlay(ActiveOverlay::ConfirmDeletePinned(id)) => {
                self.open_confirm_dialog(ConfirmDialogKind::DeletePinned(id), false, window, cx);
            }
            DeleteTriggerOutcome::OpenOverlay(other) => {
                self.set_overlay(other);
                cx.notify();
            }
        }
    }
}
