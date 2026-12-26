mod bridge;
mod window;

use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, atomic::AtomicBool},
    thread,
    time::Duration,
};

use anyhow::{Context as _, Result};
use crossbeam_channel::Receiver;
use gpui::{App, Application, AsyncApp, Entity, Global, WindowHandle};
use gpui_component::Root;
use snapmob_core::{
    config::{AppearanceConfig, BackdropMode, Config, ConfigSource, ConfigStore},
    ports::{HotkeyBackendKind, HotkeyEvent, HotkeyManager as _, WindowController as _},
};
use snapmob_platform::{
    SelfWriteSuppressor, SingleInstanceGuard, WinDpapiSecretStore, WinHotkeyManager,
    WinWindowController, WindowTarget, initialize_app, show_error,
};
use snapmob_storage::{StorageRecovery, open_or_recover_storage};

use self::{
    bridge::{BridgeHandle, EventBridgeChannels},
    window::WindowTransitionState,
};
use crate::{
    coordinator::{AppCoordinator, CoordinatorInit, UiCommand, UiNotification},
    tray::{OpenPopup, OpenSettings, QuitApp, TogglePause, TogglePopup, TrayController},
    ui::{
        assets::EmbeddedAssets,
        theme::{ThemePalette, detect_mono_font},
        views::main_popup::MainPopupView,
    },
};

const APP_DIR_NAME: &str = "SnapMOB";
const QUIT_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

// Fields are ordered so implicit RAII drops follow the same shutdown sequence as `teardown_app`:
// pending UI tasks -> multiplexed bridge -> worker coordinator -> tray -> window controller ->
// single-instance mutex released last.
struct DesktopState {
    popup_window: WindowHandle<Root>,
    popup_view: Entity<MainPopupView>,
    window_state: WindowTransitionState,
    bridge: Option<BridgeHandle>,
    coordinator: AppCoordinator,
    tray: TrayController,
    window_controller: Rc<WinWindowController>,
    single_instance: Option<SingleInstanceGuard>,
    appearance: AppearanceConfig,
    system_is_dark: bool,
    mono_font: &'static str,
}

impl Global for DesktopState {}

struct BootContext {
    single_instance: SingleInstanceGuard,
    coordinator: AppCoordinator,
    hotkey_events: Option<Receiver<HotkeyEvent<WindowTarget>>>,
    initial_hotkey_backend: Option<HotkeyBackendKind>,
    initial_config: Config,
    start_minimized: bool,
}

fn try_desktop_state_mut(cx: &mut App) -> Option<&mut DesktopState> {
    cx.has_global::<DesktopState>()
        .then(|| cx.global_mut::<DesktopState>())
}

fn take_desktop_state(cx: &mut App) -> Option<DesktopState> {
    cx.has_global::<DesktopState>()
        .then(|| cx.remove_global::<DesktopState>())
}

/// Displays a native Windows error dialog on a detached background thread so `MessageBoxW`
/// never pumps a nested Win32 modal message loop on GPUI's foreground UI thread.
fn show_error_async(message: String) {
    tracing::error!("{message}");
    if let Err(err) = thread::Builder::new()
        .name("snapmob-error-dialog".into())
        .spawn(move || show_error(&message))
    {
        tracing::error!("could not spawn snapmob-error-dialog thread: {err}");
    }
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

pub(crate) fn should_quit_existing<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter()
        .skip(1)
        .any(|arg| arg.as_ref().eq_ignore_ascii_case("--quit"))
}

pub fn run() -> Result<()> {
    // Graceful `--quit` CLI command: signal any running instance and wait for its mutex to
    // clear before initializing shell identity, storage, or GPUI.
    if should_quit_existing(std::env::args()) {
        match SingleInstanceGuard::signal_existing_quit_and_wait(QUIT_WAIT_TIMEOUT) {
            Ok(true) => {}
            Ok(false) => {
                tracing::warn!(
                    "timed out waiting for existing SnapMOB instance to exit after {}s",
                    QUIT_WAIT_TIMEOUT.as_secs()
                );
            }
            Err(err) => {
                tracing::warn!("failed to signal existing SnapMOB instance to quit: {err}");
            }
        }
        return Ok(());
    }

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
    let loaded_config = ConfigStore::load_or_recover(&config_path)
        .with_context(|| format!("could not load configuration at {}", config_path.display()))?;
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
                "Could not register global hotkey — open SnapMOB from the system tray",
            ));
            None
        }
    };

    let hotkey_events = hotkey.as_ref().map(|hk| hk.events().clone());
    let initial_hotkey_backend = hotkey.as_ref().map(WinHotkeyManager::active_backend);

    let initial_config = config.clone();
    let coordinator = AppCoordinator::start(CoordinatorInit {
        data_dir,
        config_path,
        config,
        storage,
        suppressor,
        paused,
        hotkey,
        initial_notifications,
    })?;

    let boot = BootContext {
        single_instance,
        coordinator,
        hotkey_events,
        initial_hotkey_backend,
        initial_config,
        start_minimized,
    };

    // Capture setup errors and return them after GPUI exits so `main` can display the startup
    // error dialog synchronously without nesting `MessageBoxW` inside GPUI's event loop or
    // losing a detached dialog thread when the process exits.
    let startup_error: Rc<RefCell<Option<anyhow::Error>>> = Rc::new(RefCell::new(None));
    let startup_error_slot = Rc::clone(&startup_error);

    Application::new()
        .with_assets(EmbeddedAssets)
        .run(move |cx| {
            cx.spawn(async move |cx| {
                if let Err(error) = setup(boot, cx) {
                    *startup_error_slot.borrow_mut() = Some(error);
                    let _ = cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });

    if let Some(error) = startup_error.borrow_mut().take() {
        return Err(error);
    }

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
            std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("AppData").join("Local"))
        })
        .context("could not locate LOCALAPPDATA directory")?;

    Ok((
        roaming.join(APP_DIR_NAME).join("config.toml"),
        local.join(APP_DIR_NAME),
    ))
}

fn setup(boot: BootContext, cx: &mut AsyncApp) -> Result<()> {
    let initial_paused = boot.coordinator.is_paused();
    let paused_flag = boot.coordinator.paused_flag();
    let cmd_tx = boot.coordinator.command_sender();
    let coordinator_events = boot.coordinator.events().clone();
    let wake_events = boot.single_instance.wake_events().clone();
    let quit_events = boot.single_instance.quit_events().clone();
    let hotkey_events = boot.hotkey_events;
    let appearance = boot.initial_config.appearance;
    let initial_config = boot.initial_config;
    let initial_hotkey_backend = boot.initial_hotkey_backend;
    let start_minimized = boot.start_minimized;

    let opened = cx.update(|cx| {
        window::open_popup_window(
            initial_config,
            initial_hotkey_backend,
            initial_paused,
            &cmd_tx,
            cx,
        )
    })??;

    // Native DWM/style calls run outside cx.update to avoid re-entrant GPUI callbacks.
    let effective_backdrop = opened
        .controller
        .apply_theme_and_backdrop(appearance)
        .unwrap_or(BackdropMode::Solid);

    let theme_changes = opened.controller.system_theme_changes().clone();
    cx.update(|cx| -> Result<()> {
        let mono_font = detect_mono_font(cx);
        let palette =
            ThemePalette::resolve(appearance.theme, opened.system_is_dark, effective_backdrop)
                .with_mono_font(mono_font);
        palette.apply_to_gpui_theme(cx);

        let _ = opened.window.update(cx, |_, window, cx| {
            opened.view.update(cx, |view, cx| {
                view.set_appearance(appearance, opened.system_is_dark, effective_backdrop, cx);
            });
            window.refresh();
        });

        let tray = TrayController::new(&paused_flag, cx)?;

        // Register unified teardown before installing global state or spawning the bridge so
        // tray Quit, `--quit`, OS `WM_QUIT`, and late setup failures all clean up identically.
        cx.on_app_quit(|cx| {
            teardown_app(cx);
            async {}
        })
        .detach();

        cx.set_global(DesktopState {
            popup_window: opened.window,
            popup_view: opened.view,
            window_state: WindowTransitionState::default(),
            bridge: None,
            coordinator: boot.coordinator,
            tray,
            window_controller: opened.controller,
            single_instance: Some(boot.single_instance),
            appearance,
            system_is_dark: opened.system_is_dark,
            mono_font,
        });

        cx.on_action(on_toggle_popup_action);
        cx.on_action(on_open_popup_action);
        cx.on_action(on_toggle_pause_action);
        cx.on_action(on_open_settings_action);
        cx.on_action(on_quit_action);

        let bridge = bridge::spawn_event_bridge(
            EventBridgeChannels {
                coordinator_events,
                hotkey_events,
                wake_events,
                quit_events,
                theme_changes,
            },
            cx,
        )?;
        if let Some(state) = try_desktop_state_mut(cx) {
            state.bridge = Some(bridge);
        }

        Ok(())
    })??;

    if !start_minimized {
        let _ = cx.update(|cx| window::show_popup_with_target(None, cx));
    }
    Ok(())
}

/// Unified, idempotent shutdown invoked via `App::on_app_quit`.
///
/// In GPUI 0.2.2 on Windows, `App::shutdown` runs after `GetMessageW` has exited, invokes
/// `quit_observers` synchronously BEFORE clearing `App::windows`, and then bounds returned
/// futures to `SHUTDOWN_TIMEOUT` (100 ms) while holding `&mut App`. Running all five steps
/// synchronously here ensures SQLite retention flushes and worker joins are never truncated at
/// 100 ms, and GPU sprite-atlas images are dropped strictly after all event producers stop and
/// strictly before GPUI clears its window map.
fn teardown_app(cx: &mut App) {
    let Some(mut state) = take_desktop_state(cx) else {
        return;
    };

    state.window_state.cancel_pending_tasks();

    // 1. Stop the multiplexed bridge first so zero further media/state events can reach the UI.
    if let Some(mut bridge) = state.bridge.take() {
        bridge.shutdown();
    }

    // 2. Shut down and join the background worker & link-preview threads cleanly.
    state.coordinator.shutdown();

    // 3. Release all GPU sprite-atlas textures strictly after bridge and coordinator stop.
    state
        .popup_view
        .update(cx, MainPopupView::release_all_gpu_images);

    // 4. Close the system tray icon cleanly.
    state.tray.close(cx);

    // 5. Release the single-instance mutex explicitly so `snapmob.exe --quit` unblocks promptly.
    drop(state.single_instance.take());
}

fn on_toggle_popup_action(_: &TogglePopup, cx: &mut App) {
    window::toggle_popup_with_target(None, cx);
}

fn on_open_popup_action(_: &OpenPopup, cx: &mut App) {
    window::show_popup_with_target(None, cx);
}

fn on_toggle_pause_action(_: &TogglePause, cx: &mut App) {
    if let Some(state) = cx.try_global::<DesktopState>() {
        state.coordinator.send(UiCommand::TogglePause);
    }
}

fn on_open_settings_action(_: &OpenSettings, cx: &mut App) {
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
    let resolved_target = controller.capture_target();

    window::show_popup_inner(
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
    cx.quit();
}

#[cfg(test)]
mod tests {
    use super::{should_quit_existing, should_start_minimized};

    #[test]
    fn test_should_start_minimized_detects_flag() {
        assert!(!should_start_minimized(["snapmob.exe"]));
        assert!(!should_start_minimized(["snapmob.exe", "--other"]));
        assert!(should_start_minimized(["snapmob.exe", "--minimized"]));
        assert!(should_start_minimized(["snapmob.exe", "--MINIMIZED"]));
        assert!(!should_start_minimized(["--minimized"]));
    }

    #[test]
    fn test_should_quit_existing_detects_flag() {
        assert!(!should_quit_existing(["snapmob.exe"]));
        assert!(!should_quit_existing(["snapmob.exe", "--minimized"]));
        assert!(should_quit_existing(["snapmob.exe", "--quit"]));
        assert!(should_quit_existing(["snapmob.exe", "--QUIT"]));
        assert!(should_quit_existing([
            "snapmob.exe",
            "--minimized",
            "--Quit",
        ]));
        assert!(!should_quit_existing(["--quit"]));
    }
}
