// Registry change notification watching for Windows dark/light theme changes requires Win32 FFI.
#![allow(unsafe_code)]

use std::{
    sync::Arc,
    thread::{self, JoinHandle},
};

use crossbeam_channel::{Receiver, Sender, bounded};
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, WAIT_EVENT, WAIT_OBJECT_0},
        System::{
            Registry::{
                HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, REG_NOTIFY_CHANGE_LAST_SET,
                REG_NOTIFY_CHANGE_NAME, RegNotifyChangeKeyValue, RegOpenKeyExW,
            },
            Threading::{INFINITE, WaitForMultipleObjects},
        },
    },
    core::HSTRING,
};

use super::backdrop::{PERSONALIZE_SUBKEY, read_system_is_dark};
use crate::windows::{
    PlatformError,
    raii::{OwnedEvent, OwnedHkey},
};

const THEMES_FALLBACK_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes";
const WAIT_REG_EVENT: WAIT_EVENT = WAIT_EVENT(WAIT_OBJECT_0.0 + 1);

pub(super) struct ThemeWatcher {
    stop: Arc<OwnedEvent>,
    worker: Option<JoinHandle<()>>,
    pub(super) changes_rx: Receiver<bool>,
}

impl ThemeWatcher {
    pub(super) fn start() -> Result<Self, PlatformError> {
        Self::start_watching(
            PERSONALIZE_SUBKEY.to_owned(),
            Some(THEMES_FALLBACK_SUBKEY.to_owned()),
            read_system_is_dark,
        )
    }

    #[cfg(test)]
    pub(super) fn start_for_subkey(
        subkey: String,
        read_is_dark: impl Fn() -> Result<bool, PlatformError> + Send + 'static,
    ) -> Result<Self, PlatformError> {
        Self::start_watching(subkey, None, read_is_dark)
    }

    fn start_watching<F>(
        primary_subkey: String,
        fallback_subkey: Option<String>,
        read_is_dark: F,
    ) -> Result<Self, PlatformError>
    where
        F: Fn() -> Result<bool, PlatformError> + Send + 'static,
    {
        let stop = Arc::new(OwnedEvent::create_manual_reset()?);
        let worker_stop = Arc::clone(&stop);
        let (changes_tx, changes_rx) = bounded(16);
        let (ready_tx, ready_rx) = bounded(1);
        let initial_dark = read_is_dark().unwrap_or(true);

        let worker = thread::Builder::new()
            .name("snapmob-theme".into())
            .spawn(move || {
                run_theme_watcher_thread(
                    &primary_subkey,
                    fallback_subkey.as_deref(),
                    initial_dark,
                    read_is_dark,
                    &changes_tx,
                    &worker_stop,
                    &ready_tx,
                );
            })
            .map_err(PlatformError::ThemeThread)?;

        let watcher = Self {
            stop,
            worker: Some(worker),
            changes_rx,
        };

        ready_rx
            .recv()
            .map_err(|_| PlatformError::ThemeThreadStopped)??;

        Ok(watcher)
    }
}

impl Drop for ThemeWatcher {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            if self.stop.signal().is_ok() {
                let _ = worker.join();
            }
        }
    }
}

fn open_notify_key(subkey: &str) -> Result<Option<OwnedHkey>, PlatformError> {
    let wide_subkey = HSTRING::from(subkey);
    let mut raw_key = HKEY::default();
    // SAFETY: `wide_subkey` is valid null-terminated UTF-16 and `raw_key` is valid output storage.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &wide_subkey,
            Some(0),
            KEY_NOTIFY,
            &raw mut raw_key,
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    status.ok()?;
    // SAFETY: `raw_key` was just opened by `RegOpenKeyExW` and is uniquely owned here.
    let key = unsafe { OwnedHkey::new(raw_key) }
        .ok_or(PlatformError::Internal("RegOpenKeyExW returned null HKEY"))?;
    Ok(Some(key))
}

fn open_theme_notify_key(
    primary_subkey: &str,
    fallback_subkey: Option<&str>,
) -> Result<(OwnedHkey, bool), PlatformError> {
    if let Some(key) = open_notify_key(primary_subkey)? {
        return Ok((key, false));
    }
    if let Some(fallback) = fallback_subkey
        && let Some(key) = open_notify_key(fallback)?
    {
        return Ok((key, true));
    }
    Err(PlatformError::Windows(ERROR_FILE_NOT_FOUND.into()))
}

fn arm_reg_notify(
    key: &OwnedHkey,
    watch_subtree: bool,
    reg_event: &OwnedEvent,
) -> Result<(), PlatformError> {
    let filter = if watch_subtree {
        REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET
    } else {
        REG_NOTIFY_CHANGE_LAST_SET
    };
    // SAFETY: `key` is a live HKEY opened with KEY_NOTIFY and `reg_event` is a live auto-reset
    // event that strictly outlives `key` on this same thread, so `RegCloseKey` cancels pending
    // asynchronous notifications before `reg_event` is closed or the thread exits.
    unsafe {
        RegNotifyChangeKeyValue(
            key.raw(),
            watch_subtree,
            filter,
            Some(reg_event.raw()),
            true,
        )
    }
    .ok()?;
    Ok(())
}

fn run_theme_watcher_thread<F>(
    primary_subkey: &str,
    fallback_subkey: Option<&str>,
    mut last_is_dark: bool,
    read_is_dark: F,
    changes_tx: &Sender<bool>,
    stop: &OwnedEvent,
    ready_tx: &Sender<Result<(), PlatformError>>,
) where
    F: Fn() -> Result<bool, PlatformError>,
{
    // Declare `reg_event` before `key` so `key` (`RegCloseKey`) always drops before `reg_event`.
    let reg_event = match OwnedEvent::create_auto_reset() {
        Ok(event) => event,
        Err(err) => {
            let _ = ready_tx.send(Err(err.into()));
            return;
        }
    };
    let (key, watch_subtree) = match open_theme_notify_key(primary_subkey, fallback_subkey) {
        Ok(pair) => pair,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };
    if let Err(err) = arm_reg_notify(&key, watch_subtree, &reg_event) {
        let _ = ready_tx.send(Err(err));
        return;
    }
    if ready_tx.send(Ok(())).is_err() {
        return;
    }

    let handles = [stop.raw(), reg_event.raw()];
    loop {
        if let Ok(is_dark) = read_is_dark()
            && is_dark != last_is_dark
        {
            last_is_dark = is_dark;
            let _ = changes_tx.try_send(is_dark);
        }

        // SAFETY: Both handles in `handles` (`stop` and `reg_event`) remain valid for the entire wait.
        let ready = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
        if ready == WAIT_OBJECT_0 {
            break;
        }
        if ready != WAIT_REG_EVENT {
            break;
        }
        if arm_reg_notify(&key, watch_subtree, &reg_event).is_err() {
            if let Ok(is_dark) = read_is_dark()
                && is_dark != last_is_dark
            {
                let _ = changes_tx.try_send(is_dark);
            }
            break;
        }
    }

    // Explicitly close the registry key before closing the notification event handle.
    drop(key);
    drop(reg_event);
}
