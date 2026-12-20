mod bridge;
mod window;

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, atomic::AtomicBool},
};

use anyhow::{Context as _, Result};
use crossbeam_channel::Receiver;
use gpui::{App, Application, AsyncApp, Entity, Global, WindowHandle};
use gpui_component::Root;
use snapmob_core::{
    config::{AppearanceConfig, Config, ConfigSource, ConfigStore},
    ports::{HotkeyBackendKind, HotkeyEvent, HotkeyManager as _, WindowController as _},
};
use snapmob_platform::{
    SelfWriteSuppressor, SingleInstanceGuard, WinDpapiSecretStore, WinHotkeyManager,
    WinWindowController, WindowTarget, initialize_app, show_error,
};
use snapmob_storage::{StorageRecovery, open_or_recover_storage};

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
const LEGACY_APP_DIR_NAME: &str = "RayMOB";

pub(super) struct DesktopState {
    pub(super) popup_window: WindowHandle<Root>,
    pub(super) popup_view: Entity<MainPopupView>,
    pub(super) window_controller: Rc<WinWindowController>,
    pub(super) tray: TrayController,
    pub(super) coordinator: AppCoordinator,
    _single_instance: SingleInstanceGuard,
    pub(super) appearance: AppearanceConfig,
    pub(super) system_is_dark: bool,
    pub(super) mono_font: &'static str,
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

    Application::new()
        .with_assets(EmbeddedAssets)
        .run(move |cx| {
            cx.spawn(async move |cx| {
                if let Err(error) = setup(boot, cx) {
                    show_error(&format!("Could not start SnapMOB:\n{error:#}"));
                    let _ = cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });

    Ok(())
}

fn migrate_legacy_dir(legacy: &Path, current: &Path) {
    if current.exists() || !legacy.exists() {
        return;
    }
    if let Err(err) = std::fs::rename(legacy, current) {
        tracing::warn!(
            "could not migrate legacy directory {} to {}: {err}",
            legacy.display(),
            current.display()
        );
    }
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

    let roaming_dir = roaming.join(APP_DIR_NAME);
    migrate_legacy_dir(&roaming.join(LEGACY_APP_DIR_NAME), &roaming_dir);

    let local_dir = local.join(APP_DIR_NAME);
    migrate_legacy_dir(&local.join(LEGACY_APP_DIR_NAME), &local_dir);

    Ok((roaming_dir.join("config.toml"), local_dir))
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
        window::open_popup_window(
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
        let mono_font = detect_mono_font(cx);
        let palette = ThemePalette::resolve(appearance.theme, opened.system_is_dark)
            .with_mono_font(mono_font);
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
            _single_instance: boot.single_instance,
            appearance,
            system_is_dark: opened.system_is_dark,
            mono_font,
        });

        cx.on_action(on_toggle_popup_action);
        cx.on_action(on_open_popup_action);
        cx.on_action(on_toggle_pause_action);
        cx.on_action(on_open_settings_action);
        cx.on_action(on_quit_action);

        Ok(())
    })??;

    bridge::spawn_event_bridges(
        coordinator_events,
        hotkey_events,
        wake_events,
        theme_changes,
        cx,
    );
    if !start_minimized {
        let _ = cx.update(|cx| window::show_popup_with_target(None, cx));
    }
    Ok(())
}

fn on_toggle_popup_action(_: &TogglePopup, cx: &mut App) {
    window::toggle_popup_with_target(None, cx);
}

fn on_open_popup_action(_: &OpenPopup, cx: &mut App) {
    window::show_popup_with_target(None, cx);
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
    let popup_view = cx.global::<DesktopState>().popup_view.clone();
    popup_view.update(cx, MainPopupView::release_all_gpu_images);
    let tray = {
        let desktop = cx.global_mut::<DesktopState>();
        desktop.coordinator.shutdown();
        desktop.tray.clone()
    };
    tray.close(cx);
    cx.quit();
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    use super::{migrate_legacy_dir, should_start_minimized};

    struct TempDirGuard(PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn unique_temp_dir(tag: &str) -> TempDirGuard {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("snapmob-app-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).expect("create test temp dir");
        TempDirGuard(dir)
    }

    #[test]
    fn test_should_start_minimized_detects_flag() {
        assert!(!should_start_minimized(["snapmob.exe"]));
        assert!(!should_start_minimized(["snapmob.exe", "--other"]));
        assert!(should_start_minimized(["snapmob.exe", "--minimized"]));
        assert!(should_start_minimized(["snapmob.exe", "--MINIMIZED"]));
        assert!(!should_start_minimized(["--minimized"]));
    }

    #[test]
    fn test_migrate_legacy_dir_moves_when_destination_absent() {
        let root = unique_temp_dir("migrate-move");
        let legacy = root.0.join("RayMOB");
        let current = root.0.join("SnapMOB");
        fs::create_dir_all(&legacy).expect("create legacy dir");
        fs::write(legacy.join("config.toml"), "schema_version = 1\n").expect("write legacy file");

        migrate_legacy_dir(&legacy, &current);

        assert!(!legacy.exists(), "legacy dir should be moved");
        assert_eq!(
            fs::read_to_string(current.join("config.toml")).expect("read migrated file"),
            "schema_version = 1\n"
        );
    }

    #[test]
    fn test_migrate_legacy_dir_leaves_both_when_destination_exists() {
        let root = unique_temp_dir("migrate-keep");
        let legacy = root.0.join("RayMOB");
        let current = root.0.join("SnapMOB");
        fs::create_dir_all(&legacy).expect("create legacy dir");
        fs::create_dir_all(&current).expect("create current dir");
        fs::write(legacy.join("marker.txt"), "legacy").expect("write legacy marker");
        fs::write(current.join("marker.txt"), "current").expect("write current marker");

        migrate_legacy_dir(&legacy, &current);

        assert_eq!(
            fs::read_to_string(legacy.join("marker.txt")).expect("read legacy marker"),
            "legacy"
        );
        assert_eq!(
            fs::read_to_string(current.join("marker.txt")).expect("read current marker"),
            "current"
        );
    }
}
