use std::rc::Rc;

use anyhow::{Context as _, Result};
use crossbeam_channel::Sender;
use gpui::{
    App, AppContext, Entity, WindowBounds, WindowHandle, WindowKind, WindowOptions, px, size,
};
use gpui_component::Root;
use raw_window_handle::HasWindowHandle;
use snapmob_core::{
    config::{AppearanceConfig, BackdropMode, Config, ThemeMode},
    ports::{HotkeyBackendKind, WindowController as _},
};
use snapmob_platform::{
    DEFAULT_POPUP_LOGICAL_SIZE, PlatformError, WinWindowController, WindowTarget, show_error,
};

use super::DesktopState;
use crate::{
    coordinator::UiCommand,
    ui::{
        theme::ThemePalette,
        views::main_popup::{CommandSender, HideCallback, MainPopupInit, MainPopupView},
    },
};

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
                let controller = Rc::clone(&cx.global::<DesktopState>().window_controller);
                let tx = hide_tx.clone();
                // Run Win32 ShowWindow outside any active GPUI entity/App borrow, then
                // dispatch the post-hide command (e.g., Paste) strictly afterwards.
                cx.foreground_executor()
                    .spawn(async move {
                        if let Err(err) = controller.hide() {
                            tracing::warn!("failed to hide popup window: {err}");
                        }
                        if let Some(cmd) = after_hide
                            && let Err(err) = tx.send(cmd)
                        {
                            tracing::warn!("failed to send post-hide UI command: {err}");
                        }
                    })
                    .detach();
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

            let close_ctrl = Rc::clone(&controller);
            let close_view = popup_view.clone();
            window.on_window_should_close(cx, move |window, cx| {
                close_view.update(cx, |view, cx| {
                    view.on_popup_hidden_external(Some(window), cx);
                });
                let ctrl = Rc::clone(&close_ctrl);
                cx.foreground_executor()
                    .spawn(async move {
                        if let Err(err) = ctrl.hide() {
                            tracing::warn!("failed to hide popup window on close: {err}");
                        }
                    })
                    .detach();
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

pub(super) fn toggle_popup_with_target(target: Option<WindowTarget>, cx: &mut App) {
    let state = cx.global::<DesktopState>();
    let controller = Rc::clone(&state.window_controller);
    let popup_window = state.popup_window;
    let popup_view = state.popup_view.clone();

    if controller.is_visible() {
        popup_view.update(cx, |view, cx| view.on_popup_hidden_external(None, cx));
        cx.foreground_executor()
            .spawn(async move {
                if let Err(err) = controller.hide() {
                    tracing::warn!("failed to hide popup window on toggle: {err}");
                }
            })
            .detach();
    } else {
        let resolved_target = target.or_else(|| controller.capture_target());
        show_popup_inner(controller, popup_window, popup_view, resolved_target, cx);
    }
}

pub(super) fn show_popup_with_target(target: Option<WindowTarget>, cx: &mut App) {
    let state = cx.global::<DesktopState>();
    let controller = Rc::clone(&state.window_controller);
    let popup_window = state.popup_window;
    let popup_view = state.popup_view.clone();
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
    let _ = popup_window.update(cx, |_, window, cx| {
        popup_view.update(cx, |view, cx| view.on_popup_opened(target, window, cx));
    });

    let view_on_fail = popup_view;
    cx.spawn(async move |cx| {
        let result = controller.show(target.as_ref());
        match result {
            Ok(()) => {}
            Err(PlatformError::ForegroundDenied) => {
                let _ = cx.update(|cx| {
                    view_on_fail.update(cx, MainPopupView::on_popup_show_failed);
                });
            }
            Err(error) => {
                let _ = cx.update(|cx| {
                    view_on_fail.update(cx, MainPopupView::on_popup_show_failed);
                });
                show_error(&format!("Could not show SnapMOB:\n{error:#}"));
            }
        }
    })
    .detach();
}

fn apply_appearance_to_window(
    appearance: AppearanceConfig,
    is_dark: bool,
    mono_font: &'static str,
    controller: Rc<WinWindowController>,
    popup_window: WindowHandle<Root>,
    popup_view: Entity<MainPopupView>,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        let effective_backdrop = controller
            .apply_theme_and_backdrop(appearance)
            .unwrap_or_else(|_| controller.effective_backdrop());
        let _ = cx.update(|cx| {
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
    })
    .detach();
}

pub(super) fn apply_appearance_change(appearance: AppearanceConfig, cx: &mut App) {
    let (is_dark, mono_font, controller, popup_window, popup_view) = {
        let state = cx.global_mut::<DesktopState>();
        state.appearance = appearance;
        (
            state.system_is_dark,
            state.mono_font,
            Rc::clone(&state.window_controller),
            state.popup_window,
            state.popup_view.clone(),
        )
    };
    apply_appearance_to_window(
        appearance,
        is_dark,
        mono_font,
        controller,
        popup_window,
        popup_view,
        cx,
    );
}

pub(super) fn apply_system_theme_change(is_dark: bool, cx: &mut App) {
    let (appearance, mono_font, controller, popup_window, popup_view) = {
        let state = cx.global_mut::<DesktopState>();
        state.system_is_dark = is_dark;
        (
            state.appearance,
            state.mono_font,
            Rc::clone(&state.window_controller),
            state.popup_window,
            state.popup_view.clone(),
        )
    };

    if appearance.theme != ThemeMode::System {
        return;
    }

    apply_appearance_to_window(
        appearance,
        is_dark,
        mono_font,
        controller,
        popup_window,
        popup_view,
        cx,
    );
}
