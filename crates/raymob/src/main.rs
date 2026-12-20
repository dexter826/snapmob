#![forbid(unsafe_code)]
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(windows)]
mod coordinator;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod ui;

#[cfg(windows)]
mod desktop {
    use std::{
        path::PathBuf,
        rc::Rc,
        sync::{Arc, Mutex, atomic::AtomicBool},
    };

    use anyhow::{Context as _, Result};
    use crossbeam_channel::Sender;
    use gpui::{
        App, AppContext, Application, AsyncApp, Entity, Global, WindowBounds, WindowHandle,
        WindowKind, WindowOptions, px, size,
    };
    use gpui_component::Root;
    use raw_window_handle::HasWindowHandle;
    use raymob_core::{
        config::{AppearanceConfig, Config, ConfigSource, ConfigStore, ThemeMode},
        ports::{HotkeyBackendKind, HotkeyManager as _, WindowController as _},
    };
    use raymob_platform::{
        DEFAULT_POPUP_LOGICAL_SIZE, PlatformError, SelfWriteSuppressor, SingleInstanceGuard,
        WinDpapiSecretStore, WinHotkeyManager, WinWindowController, WindowTarget, initialize_app,
        show_error,
    };
    use raymob_storage::{StorageRecovery, open_or_recover_storage};

    use crate::{
        coordinator::{AppCoordinator, CoordinatorInit, UiCommand, UiEvent, UiNotification},
        tray::{OpenPopup, OpenSettings, QuitApp, TogglePause, TogglePopup, TrayController},
        ui::{
            theme::ThemePalette,
            views::main_popup::{CommandSender, HideCallback, MainPopupView},
        },
    };

    struct OpenedPopupWindow {
        window: WindowHandle<Root>,
        view: Entity<MainPopupView>,
        controller: Rc<WinWindowController>,
        system_is_dark: bool,
    }

    struct DesktopState {
        popup_window: WindowHandle<Root>,
        popup_view: Entity<MainPopupView>,
        window_controller: Rc<WinWindowController>,
        tray: TrayController,
        coordinator: AppCoordinator,
        hotkey: Arc<Mutex<Option<WinHotkeyManager>>>,
        _single_instance: SingleInstanceGuard,
        appearance: AppearanceConfig,
        system_is_dark: bool,
    }

    impl Global for DesktopState {}

    struct BootContext {
        single_instance: SingleInstanceGuard,
        coordinator: AppCoordinator,
        hotkey: Arc<Mutex<Option<WinHotkeyManager>>>,
        hotkey_events:
            Option<crossbeam_channel::Receiver<raymob_core::ports::HotkeyEvent<WindowTarget>>>,
        initial_hotkey_backend: Option<HotkeyBackendKind>,
        initial_config: Config,
        start_minimized: bool,
    }

    pub(crate) fn should_start_minimized<I, S>(args: I) -> bool
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        args.into_iter()
            .skip(1)
            .any(|arg| arg.as_ref().eq_ignore_ascii_case("--minimized"))
    }

    pub fn run() -> Result<()> {
        let start_minimized = should_start_minimized(std::env::args());
        initialize_app().context("could not initialize Windows platform")?;

        // Step 1: Single-instance check before opening config/storage or creating windows.
        let Some(single_instance) = SingleInstanceGuard::acquire_or_notify()
            .context("could not initialize single-instance guard")?
        else {
            return Ok(());
        };

        let (config_path, data_dir) = resolve_app_paths()?;
        let mut initial_notifications = Vec::new();

        // Step 2: Load or recover config.toml.
        let loaded_config = ConfigStore::load_or_recover(&config_path).with_context(|| {
            format!("could not load configuration at {}", config_path.display())
        })?;
        if let ConfigSource::Recovered { backup_path, .. } = &loaded_config.source {
            initial_notifications.push(UiNotification::warning(format!(
                "Configuration was reset to defaults; backup saved at {}",
                backup_path.display()
            )));
        }
        let config = loaded_config.config;

        // Step 3: Open or recover encrypted storage.
        let storage = open_or_recover_storage(&data_dir, &WinDpapiSecretStore::new())
            .with_context(|| format!("could not open storage at {}", data_dir.display()))?;
        if let Some(StorageRecovery::ResetFromBackup { backup_dir }) = &storage.recovery {
            initial_notifications.push(UiNotification::warning(format!(
                "History database was recovered; previous data backed up to {}",
                backup_dir.display()
            )));
        }

        // Step 4: Start hotkey manager and background worker coordinator.
        let suppressor = Arc::new(SelfWriteSuppressor::new());
        let paused = Arc::new(AtomicBool::new(false));
        let hotkey = match WinHotkeyManager::start(&config.hotkey) {
            Ok(manager) => Some(manager),
            Err(err) => {
                tracing::warn!("could not register global hotkey: {err}");
                initial_notifications.push(UiNotification::warning(
                    "Could not register global hotkey — open RayMOB from the system tray",
                ));
                None
            }
        };

        let hotkey_events = hotkey.as_ref().map(|hk| hk.events().clone());
        let initial_hotkey_backend = hotkey.as_ref().map(WinHotkeyManager::active_backend);
        let shared_hotkey = Arc::new(Mutex::new(hotkey));

        let initial_config = config.clone();
        let coordinator = AppCoordinator::start(CoordinatorInit {
            data_dir,
            config_path,
            config,
            storage,
            suppressor,
            paused,
            hotkey: Arc::clone(&shared_hotkey),
            initial_notifications,
        })?;

        let boot = BootContext {
            single_instance,
            coordinator,
            hotkey: shared_hotkey,
            hotkey_events,
            initial_hotkey_backend,
            initial_config,
            start_minimized,
        };

        Application::new().run(move |cx| {
            cx.spawn(async move |cx| {
                if let Err(error) = setup(boot, cx) {
                    show_error(&format!("Could not start RayMOB:\n{error:#}"));
                    let _ = cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });

        Ok(())
    }

    fn resolve_app_paths() -> Result<(PathBuf, PathBuf)> {
        let roaming = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .map(|p| PathBuf::from(p).join("AppData").join("Roaming"))
            })
            .context("could not locate APPDATA directory")?;
        let local = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .map(|p| PathBuf::from(p).join("AppData").join("Local"))
            })
            .context("could not locate LOCALAPPDATA directory")?;

        Ok((
            roaming.join("RayMOB").join("config.toml"),
            local.join("RayMOB"),
        ))
    }

    fn open_popup_window(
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
                            let _ = controller.hide();
                            if let Some(cmd) = after_hide {
                                let _ = tx.send(cmd);
                            }
                        })
                        .detach();
                });

                let view = cx.new(|cx| {
                    MainPopupView::new(
                        initial_config,
                        initial_hotkey_backend,
                        true,
                        false,
                        is_paused,
                        send_command,
                        hide_and_send,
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
                            let _ = ctrl.hide();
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

    fn setup(boot: BootContext, cx: &mut AsyncApp) -> Result<()> {
        let initial_paused = boot.coordinator.is_paused();
        let paused_flag = boot.coordinator.paused_flag();
        let cmd_tx = boot.coordinator.command_sender();
        let coordinator_events = boot.coordinator.events().clone();
        let wake_events = boot.single_instance.wake_events().clone();
        let hotkey_events = boot.hotkey_events;
        let appearance = boot.initial_config.appearance;
        let initial_config = boot.initial_config;
        let initial_hotkey_backend = boot.initial_hotkey_backend;
        let start_minimized = boot.start_minimized;

        let opened = cx.update(|cx| {
            open_popup_window(
                initial_config,
                initial_hotkey_backend,
                initial_paused,
                &cmd_tx,
                cx,
            )
        })??;

        // Native DWM/style calls run outside cx.update to avoid re-entrant GPUI callbacks.
        let backdrop_active = opened
            .controller
            .apply_theme_and_backdrop(appearance)
            .unwrap_or(false);

        let theme_changes = opened.controller.system_theme_changes().clone();
        cx.update(|cx| -> Result<()> {
            let palette = ThemePalette::resolve(appearance.theme, opened.system_is_dark);
            palette.apply_to_gpui_theme(backdrop_active, cx);

            let _ = opened.window.update(cx, |_, window, cx| {
                opened.view.update(cx, |view, cx| {
                    view.attach_window_controller(Rc::clone(&opened.controller));
                    view.set_appearance(appearance, opened.system_is_dark, backdrop_active, cx);
                });
                window.refresh();
            });

            let tray = TrayController::new(&paused_flag, cx)?;

            cx.set_global(DesktopState {
                popup_window: opened.window,
                popup_view: opened.view,
                window_controller: opened.controller,
                tray,
                coordinator: boot.coordinator,
                hotkey: boot.hotkey,
                _single_instance: boot.single_instance,
                appearance,
                system_is_dark: opened.system_is_dark,
            });

            cx.on_action(on_toggle_popup_action);
            cx.on_action(on_open_popup_action);
            cx.on_action(on_toggle_pause_action);
            cx.on_action(on_open_settings_action);
            cx.on_action(on_quit_action);

            Ok(())
        })??;

        spawn_event_bridges(
            coordinator_events,
            hotkey_events,
            wake_events,
            theme_changes,
            cx,
        );
        if !start_minimized {
            let _ = cx.update(|cx| show_popup_with_target(None, cx));
        }
        Ok(())
    }

    fn spawn_event_bridges(
        coordinator_events: crossbeam_channel::Receiver<UiEvent>,
        hotkey_events: Option<
            crossbeam_channel::Receiver<raymob_core::ports::HotkeyEvent<WindowTarget>>,
        >,
        wake_events: crossbeam_channel::Receiver<()>,
        theme_changes: crossbeam_channel::Receiver<bool>,
        cx: &mut AsyncApp,
    ) {
        cx.spawn(async move |cx| {
            loop {
                let rx = coordinator_events.clone();
                let Ok(first) = smol::unblock(move || rx.recv()).await else {
                    break;
                };
                let mut batch = vec![first];
                while let Ok(next) = coordinator_events.try_recv() {
                    batch.push(next);
                }
                if cx
                    .update(|cx| handle_coordinator_events(batch, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        if let Some(hotkey_rx) = hotkey_events {
            cx.spawn(async move |cx| {
                loop {
                    let rx = hotkey_rx.clone();
                    let Ok(event) = smol::unblock(move || rx.recv()).await else {
                        break;
                    };
                    if cx
                        .update(|cx| toggle_popup_with_target(event.target, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }

        cx.spawn(async move |cx| {
            loop {
                let rx = wake_events.clone();
                if smol::unblock(move || rx.recv()).await.is_err() {
                    break;
                }
                if cx.update(|cx| show_popup_with_target(None, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        cx.spawn(async move |cx| {
            loop {
                let rx = theme_changes.clone();
                let Ok(is_dark) = smol::unblock(move || rx.recv()).await else {
                    break;
                };
                if cx
                    .update(|cx| apply_system_theme_change(is_dark, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn handle_coordinator_events(events: Vec<UiEvent>, cx: &mut App) {
        let popup_view = cx.global::<DesktopState>().popup_view.clone();
        let mut pause_update = None;
        let mut appearance_update = None;
        let mut resurface_popup = false;

        for event in events {
            match &event {
                UiEvent::PauseChanged { is_paused } => {
                    pause_update = Some(*is_paused);
                }
                UiEvent::ConfigUpdated { config, .. } => {
                    if config.appearance != cx.global::<DesktopState>().appearance {
                        appearance_update = Some(config.appearance);
                    }
                }
                UiEvent::PasteCompleted {
                    surface_popup: true,
                    ..
                } => {
                    resurface_popup = true;
                }
                _ => {}
            }
            popup_view.update(cx, |view, cx| view.handle_ui_event(event, cx));
        }

        if let Some(is_paused) = pause_update {
            let tray = cx.global::<DesktopState>().tray.clone();
            tray.set_paused(is_paused, cx);
        }

        if let Some(appearance) = appearance_update {
            apply_appearance_change(appearance, cx);
        }

        if resurface_popup {
            show_popup_with_target(None, cx);
        }
    }

    fn toggle_popup_with_target(target: Option<WindowTarget>, cx: &mut App) {
        let state = cx.global::<DesktopState>();
        let controller = Rc::clone(&state.window_controller);
        let popup_window = state.popup_window;
        let popup_view = state.popup_view.clone();

        if controller.is_visible() {
            popup_view.update(cx, |view, cx| view.on_popup_hidden_external(None, cx));
            cx.foreground_executor()
                .spawn(async move {
                    let _ = controller.hide();
                })
                .detach();
        } else {
            let resolved_target = target.or_else(|| controller.capture_target());
            show_popup_inner(controller, popup_window, popup_view, resolved_target, cx);
        }
    }

    fn show_popup_with_target(target: Option<WindowTarget>, cx: &mut App) {
        let state = cx.global::<DesktopState>();
        let controller = Rc::clone(&state.window_controller);
        let popup_window = state.popup_window;
        let popup_view = state.popup_view.clone();
        let resolved_target = target.or_else(|| controller.capture_target());
        show_popup_inner(controller, popup_window, popup_view, resolved_target, cx);
    }

    fn show_popup_inner(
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
                    show_error(&format!("Could not show RayMOB:\n{error:#}"));
                }
            }
        })
        .detach();
    }

    fn apply_appearance_to_window(
        appearance: AppearanceConfig,
        is_dark: bool,
        controller: Rc<WinWindowController>,
        popup_window: WindowHandle<Root>,
        popup_view: Entity<MainPopupView>,
        cx: &mut App,
    ) {
        cx.spawn(async move |cx| {
            let backdrop_active = controller
                .apply_theme_and_backdrop(appearance)
                .unwrap_or_else(|_| controller.backdrop_active());
            let _ = cx.update(|cx| {
                let palette = ThemePalette::resolve(appearance.theme, is_dark);
                palette.apply_to_gpui_theme(backdrop_active, cx);
                let _ = popup_window.update(cx, |_, window, cx| {
                    popup_view.update(cx, |view, cx| {
                        view.set_appearance(appearance, is_dark, backdrop_active, cx);
                    });
                    window.refresh();
                });
            });
        })
        .detach();
    }

    fn apply_appearance_change(appearance: AppearanceConfig, cx: &mut App) {
        let (is_dark, controller, popup_window, popup_view) = {
            let state = cx.global_mut::<DesktopState>();
            state.appearance = appearance;
            (
                state.system_is_dark,
                Rc::clone(&state.window_controller),
                state.popup_window,
                state.popup_view.clone(),
            )
        };
        apply_appearance_to_window(
            appearance,
            is_dark,
            controller,
            popup_window,
            popup_view,
            cx,
        );
    }

    fn apply_system_theme_change(is_dark: bool, cx: &mut App) {
        let (appearance, controller, popup_window, popup_view) = {
            let state = cx.global_mut::<DesktopState>();
            state.system_is_dark = is_dark;
            (
                state.appearance,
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
            controller,
            popup_window,
            popup_view,
            cx,
        );
    }

    fn on_toggle_popup_action(_: &TogglePopup, cx: &mut App) {
        toggle_popup_with_target(None, cx);
    }

    fn on_open_popup_action(_: &OpenPopup, cx: &mut App) {
        show_popup_with_target(None, cx);
    }

    fn on_toggle_pause_action(_: &TogglePause, cx: &mut App) {
        cx.global::<DesktopState>()
            .coordinator
            .send(UiCommand::TogglePause);
    }

    fn on_open_settings_action(_: &OpenSettings, cx: &mut App) {
        let state = cx.global::<DesktopState>();
        let controller = Rc::clone(&state.window_controller);
        let popup_window = state.popup_window;
        let popup_view = state.popup_view.clone();
        let resolved_target = controller.capture_target();

        show_popup_inner(
            controller,
            popup_window,
            popup_view.clone(),
            resolved_target,
            cx,
        );

        let _ = popup_window.update(cx, |_, window, cx| {
            popup_view.update(cx, |view, cx| view.open_settings(window, cx));
        });
    }

    fn on_quit_action(_: &QuitApp, cx: &mut App) {
        let popup_view = cx.global::<DesktopState>().popup_view.clone();
        popup_view.update(cx, MainPopupView::release_all_gpu_images);
        let tray = {
            let desktop = cx.global_mut::<DesktopState>();
            // Shut down worker BEFORE releasing the shared WinHotkeyManager handle.
            desktop.coordinator.shutdown();
            if let Ok(mut guard) = desktop.hotkey.lock() {
                drop(guard.take());
            }
            desktop.tray.clone()
        };
        tray.close(cx);
        cx.quit();
    }

    #[cfg(test)]
    mod tests {
        use super::should_start_minimized;

        #[test]
        fn test_should_start_minimized_detects_flag() {
            assert!(!should_start_minimized(["raymob.exe"]));
            assert!(!should_start_minimized(["raymob.exe", "--other"]));
            assert!(should_start_minimized(["raymob.exe", "--minimized"]));
            assert!(should_start_minimized(["raymob.exe", "--MINIMIZED"]));
            assert!(!should_start_minimized(["--minimized"]));
        }
    }
}

#[cfg(windows)]
fn main() {
    if let Err(error) = desktop::run() {
        raymob_platform::show_error(&format!("Could not start RayMOB:\n{error:#}"));
    }
}

#[cfg(not(windows))]
fn main() {}
