use std::rc::Rc;

use anyhow::{Context as _, Result};
use crossbeam_channel::Sender;
use gpui::{
    App, AppContext, Entity, Task, WindowBounds, WindowHandle, WindowKind, WindowOptions, px, size,
};
use gpui_component::Root;
use raw_window_handle::HasWindowHandle;
use snapmob_core::{
    config::{AppearanceConfig, BackdropMode, Config, ThemeMode},
    ports::{HotkeyBackendKind, WindowController as _},
};
use snapmob_platform::{
    DEFAULT_POPUP_LOGICAL_SIZE, PlatformError, WinWindowController, WindowTarget,
};

use super::{DesktopState, show_error_async, try_desktop_state_mut};
use crate::{
    coordinator::UiCommand,
    ui::{
        theme::ThemePalette,
        views::main_popup::{CommandSender, HideCallback, MainPopupInit, MainPopupView},
    },
};

/// Serializes popup show/hide transitions and DWM appearance updates so rapid hotkey presses,
/// queued hides, or racing appearance/system-theme changes never observe stale Win32 visibility
/// or overwrite newer state.
#[derive(Default)]
pub(super) struct WindowTransitionState {
    desired_visible: bool,
    visibility_gen: u64,
    in_flight_visibility_gen: Option<u64>,
    visibility_task: Option<Task<()>>,
    appearance_task: Option<Task<()>>,
}

impl WindowTransitionState {
    /// Returns the authoritative visibility for toggle decisions: while a transition is in flight,
    /// trusts `desired_visible`; once idle, reconciles with the live Win32 window state.
    pub(super) fn effective_visible(&mut self, controller_visible: bool) -> bool {
        if self.in_flight_visibility_gen.is_none() {
            self.desired_visible = controller_visible;
        }
        self.desired_visible
    }

    pub(super) fn begin_show(&mut self) -> u64 {
        self.desired_visible = true;
        self.visibility_gen = self.visibility_gen.wrapping_add(1);
        self.in_flight_visibility_gen = Some(self.visibility_gen);
        self.visibility_task = None;
        self.visibility_gen
    }

    pub(super) fn begin_hide(&mut self) -> u64 {
        self.desired_visible = false;
        self.visibility_gen = self.visibility_gen.wrapping_add(1);
        self.in_flight_visibility_gen = Some(self.visibility_gen);
        self.visibility_task = None;
        self.visibility_gen
    }

    pub(super) fn set_visibility_task(&mut self, generation: u64, task: Task<()>) {
        if self.visibility_gen == generation {
            self.visibility_task = Some(task);
        }
    }

    pub(super) const fn is_current_visibility(&self, generation: u64) -> bool {
        self.visibility_gen == generation
    }

    pub(super) fn complete_transition(&mut self, generation: u64) {
        if self.in_flight_visibility_gen == Some(generation) {
            self.in_flight_visibility_gen = None;
        }
    }

    pub(super) fn fail_show(&mut self, generation: u64) -> bool {
        if self.visibility_gen == generation {
            self.desired_visible = false;
            self.in_flight_visibility_gen = None;
            true
        } else {
            false
        }
    }

    pub(super) fn set_appearance_task(&mut self, task: Task<()>) {
        self.appearance_task = Some(task);
    }

    pub(super) fn cancel_pending_tasks(&mut self) {
        self.visibility_task = None;
        self.appearance_task = None;
        self.in_flight_visibility_gen = None;
    }
}

pub(super) struct OpenedPopupWindow {
    pub(super) window: WindowHandle<Root>,
    pub(super) view: Entity<MainPopupView>,
    pub(super) controller: Rc<WinWindowController>,
    pub(super) system_is_dark: bool,
}

pub(super) fn open_popup_window(
    initial_config: Config,
    initial_hotkey_backend: Option<HotkeyBackendKind>,
    is_paused: bool,
    cmd_tx: &Sender<UiCommand>,
    cx: &mut App,
) -> Result<OpenedPopupWindow> {
    gpui_component::init(cx);
    let (width, height) = DEFAULT_POPUP_LOGICAL_SIZE;
    let mut popup_view_slot: Option<Entity<MainPopupView>> = None;

    #[allow(clippy::cast_precision_loss)]
    let bounds = gpui::Bounds::centered(None, size(px(width as f32), px(height as f32)), cx);

    let popup_window = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: false,
            show: false,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            ..WindowOptions::default()
        },
        |window, cx| {
            let send_tx = cmd_tx.clone();
            let send_command: CommandSender = Rc::new(move |cmd| {
                if let Err(err) = send_tx.send(cmd) {
                    tracing::warn!("failed to send UI command: {err}");
                }
            });

            let hide_tx = cmd_tx.clone();
            let hide_and_send: HideCallback = Rc::new(move |after_hide, cx| {
                schedule_hide(after_hide, Some(hide_tx.clone()), cx);
            });

            let view = cx.new(|cx| {
                MainPopupView::new(
                    MainPopupInit {
                        config: initial_config,
                        active_hotkey_backend: initial_hotkey_backend,
                        system_is_dark: true,
                        effective_backdrop: BackdropMode::Solid,
                        is_paused,
                        send_command,
                        hide_and_send,
                    },
                    window,
                    cx,
                )
            });
            popup_view_slot = Some(view.clone());
            cx.new(|cx| Root::new(view, window, cx))
        },
    )?;

    let popup_view = popup_view_slot.context("popup view was not initialized")?;

    let (controller, system_is_dark) =
        popup_window.update(cx, |_, window, cx| -> Result<_> {
            let handle = HasWindowHandle::window_handle(window)
                .map_err(|_| PlatformError::InvalidWindowHandle)?;
            let controller = Rc::new(WinWindowController::new(handle)?);
            let system_is_dark = controller.system_is_dark().unwrap_or(true);

            let close_view = popup_view.clone();
            window.on_window_should_close(cx, move |window, cx| {
                close_view.update(cx, |view, cx| {
                    view.on_popup_hidden_external(Some(window), cx);
                });
                schedule_hide(None, None, cx);
                false
            });

            Ok((controller, system_is_dark))
        })??;

    Ok(OpenedPopupWindow {
        window: popup_window,
        view: popup_view,
        controller,
        system_is_dark,
    })
}

fn schedule_hide(after_hide: Option<UiCommand>, cmd_tx: Option<Sender<UiCommand>>, cx: &mut App) {
    let Some((controller, generation)) = try_desktop_state_mut(cx).map(|state| {
        let generation = state.window_state.begin_hide();
        (Rc::clone(&state.window_controller), generation)
    }) else {
        return;
    };

    // Action commands like `Paste` / `CopyOnly` must still be delivered even if an unrelated
    // toggle/show supersedes this deferred hide before it executes.
    let preserve_command_on_supersede = matches!(
        after_hide,
        Some(UiCommand::Paste { .. } | UiCommand::CopyOnly { .. })
    );

    let task = cx.spawn(async move |cx| {
        let Ok(Some(should_hide)) = cx.update(|cx| {
            cx.try_global::<DesktopState>()
                .map(|state| state.window_state.is_current_visibility(generation))
        }) else {
            return;
        };

        // Run Win32 ShowWindow outside any active GPUI entity/App borrow, then dispatch the
        // post-hide command (e.g. Paste) strictly afterwards.
        if should_hide && let Err(err) = controller.hide() {
            tracing::warn!("failed to hide popup window: {err}");
        }

        let _ = cx.update(|cx| {
            if let Some(state) = try_desktop_state_mut(cx) {
                state.window_state.complete_transition(generation);
            }
        });

        if let Some(cmd) = after_hide
            && let Some(tx) = cmd_tx
            && let Err(err) = tx.send(cmd)
        {
            tracing::warn!("failed to send post-hide UI command: {err}");
        }
    });

    if preserve_command_on_supersede {
        task.detach();
    } else if let Some(state) = try_desktop_state_mut(cx) {
        state.window_state.set_visibility_task(generation, task);
    }
}

pub(super) fn toggle_popup_with_target(target: Option<WindowTarget>, cx: &mut App) {
    let Some((controller, popup_window, popup_view, currently_visible)) = try_desktop_state_mut(cx)
        .map(|state| {
            let controller = Rc::clone(&state.window_controller);
            let currently_visible = state
                .window_state
                .effective_visible(controller.is_visible());
            (
                controller,
                state.popup_window,
                state.popup_view.clone(),
                currently_visible,
            )
        })
    else {
        return;
    };

    if currently_visible {
        if popup_window
            .update(cx, |_, window, cx| {
                popup_view.update(cx, |view, cx| {
                    view.on_popup_hidden_external(Some(window), cx);
                });
            })
            .is_err()
        {
            popup_view.update(cx, |view, cx| view.on_popup_hidden_external(None, cx));
        }
        schedule_hide(None, None, cx);
    } else {
        let resolved_target = target.or_else(|| controller.capture_target());
        show_popup_inner(controller, popup_window, popup_view, resolved_target, cx);
    }
}

pub(super) fn show_popup_with_target(target: Option<WindowTarget>, cx: &mut App) {
    let Some((controller, popup_window, popup_view)) =
        cx.try_global::<DesktopState>().map(|state| {
            (
                Rc::clone(&state.window_controller),
                state.popup_window,
                state.popup_view.clone(),
            )
        })
    else {
        return;
    };
    let resolved_target = target.or_else(|| controller.capture_target());
    show_popup_inner(controller, popup_window, popup_view, resolved_target, cx);
}

pub(super) fn show_popup_inner(
    controller: Rc<WinWindowController>,
    popup_window: WindowHandle<Root>,
    popup_view: Entity<MainPopupView>,
    target: Option<WindowTarget>,
    cx: &mut App,
) {
    let Some(generation) = try_desktop_state_mut(cx).map(|state| state.window_state.begin_show())
    else {
        return;
    };

    let _ = popup_window.update(cx, |_, window, cx| {
        popup_view.update(cx, |view, cx| view.on_popup_opened(target, window, cx));
    });

    let view_on_fail = popup_view;
    let task = cx.spawn(async move |cx| {
        let still_current = cx
            .update(|cx| {
                cx.try_global::<DesktopState>()
                    .is_some_and(|state| state.window_state.is_current_visibility(generation))
            })
            .unwrap_or(false);
        if !still_current {
            return;
        }

        let result = controller.show(target.as_ref());
        match result {
            Ok(()) => {
                let _ = cx.update(|cx| {
                    if let Some(state) = try_desktop_state_mut(cx) {
                        state.window_state.complete_transition(generation);
                    }
                });
            }
            Err(PlatformError::ForegroundDenied) => {
                let _ = cx.update(|cx| {
                    let is_current = try_desktop_state_mut(cx)
                        .is_some_and(|state| state.window_state.fail_show(generation));
                    if is_current {
                        view_on_fail.update(cx, MainPopupView::on_popup_show_failed);
                    }
                });
            }
            Err(error) => {
                let _ = cx.update(|cx| {
                    let is_current = try_desktop_state_mut(cx)
                        .is_some_and(|state| state.window_state.fail_show(generation));
                    if is_current {
                        view_on_fail.update(cx, MainPopupView::on_popup_show_failed);
                    }
                });
                show_error_async(format!("Could not show SnapMOB:\n{error:#}"));
            }
        }
    });

    if let Some(state) = try_desktop_state_mut(cx) {
        state.window_state.set_visibility_task(generation, task);
    }
}

fn apply_appearance_to_window(
    controller: Rc<WinWindowController>,
    popup_window: WindowHandle<Root>,
    popup_view: Entity<MainPopupView>,
    cx: &mut App,
) {
    let task = cx.spawn(async move |cx| {
        let Ok(Some(latest_appearance)) = cx.update(|cx| {
            cx.try_global::<DesktopState>()
                .map(|state| state.appearance)
        }) else {
            return;
        };

        let effective_backdrop = controller
            .apply_theme_and_backdrop(latest_appearance)
            .unwrap_or_else(|_| controller.effective_backdrop());

        let _ = cx.update(|cx| {
            let Some((appearance, is_dark, mono_font)) = cx
                .try_global::<DesktopState>()
                .map(|state| (state.appearance, state.system_is_dark, state.mono_font))
            else {
                return;
            };
            let palette = ThemePalette::resolve(appearance.theme, is_dark, effective_backdrop)
                .with_mono_font(mono_font);
            palette.apply_to_gpui_theme(cx);
            let _ = popup_window.update(cx, |_, window, cx| {
                popup_view.update(cx, |view, cx| {
                    view.set_appearance(appearance, is_dark, effective_backdrop, cx);
                });
                window.refresh();
            });
        });
    });

    if let Some(state) = try_desktop_state_mut(cx) {
        state.window_state.set_appearance_task(task);
    }
}

pub(super) fn apply_appearance_change(appearance: AppearanceConfig, cx: &mut App) {
    let Some((controller, popup_window, popup_view)) = try_desktop_state_mut(cx).map(|state| {
        state.appearance = appearance;
        (
            Rc::clone(&state.window_controller),
            state.popup_window,
            state.popup_view.clone(),
        )
    }) else {
        return;
    };
    apply_appearance_to_window(controller, popup_window, popup_view, cx);
}

pub(super) fn apply_system_theme_change(is_dark: bool, cx: &mut App) {
    let Some((appearance, controller, popup_window, popup_view)) =
        try_desktop_state_mut(cx).map(|state| {
            state.system_is_dark = is_dark;
            (
                state.appearance,
                Rc::clone(&state.window_controller),
                state.popup_window,
                state.popup_view.clone(),
            )
        })
    else {
        return;
    };

    if appearance.theme != ThemeMode::System {
        return;
    }

    apply_appearance_to_window(controller, popup_window, popup_view, cx);
}

#[cfg(test)]
mod tests {
    use super::WindowTransitionState;

    #[test]
    fn test_window_transition_state_serializes_rapid_toggles_and_show_failures() {
        let mut state = WindowTransitionState::default();

        // Idle reconciles with live Win32 visibility.
        assert!(!state.effective_visible(false));
        assert!(state.effective_visible(true));
        assert!(!state.effective_visible(false));

        // First hotkey starts a show: while in flight, stale `controller.is_visible() == false`
        // must not trigger a duplicate show.
        let show_gen = state.begin_show();
        assert!(state.is_current_visibility(show_gen));
        assert!(state.effective_visible(false));

        // Rapid second hotkey supersedes show with hide: while hide is in flight, stale
        // `controller.is_visible() == true` must not trigger a duplicate hide.
        let hide_gen = state.begin_hide();
        assert!(!state.is_current_visibility(show_gen));
        assert!(state.is_current_visibility(hide_gen));
        assert!(!state.effective_visible(true));

        // Stale completion / show failure from `show_gen` must be ignored.
        assert!(!state.fail_show(show_gen));
        state.complete_transition(show_gen);
        assert!(!state.effective_visible(true));

        // Completing `hide_gen` returns to idle so live Win32 state is observed again.
        state.complete_transition(hide_gen);
        assert!(state.effective_visible(true));
        assert!(!state.effective_visible(false));

        // Current show failure reverts `desired_visible` to false and returns to idle.
        let failed_show_gen = state.begin_show();
        assert!(state.effective_visible(false));
        assert!(state.fail_show(failed_show_gen));
        assert!(!state.effective_visible(false));
    }
}
