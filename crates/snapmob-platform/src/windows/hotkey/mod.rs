// Win32 RegisterHotKey, message-only command window, and message pump require FFI.
#![allow(unsafe_code)]

mod keymap;
mod ll_hook;
#[cfg(test)]
mod tests;

use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded};
use parking_lot::Mutex;
use snapmob_core::{
    domain::HotkeyChord,
    ports::{HotkeyBackendKind, HotkeyEvent, HotkeyManager},
};
use windows::{
    Win32::{
        Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, HINSTANCE, HWND, LPARAM, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DispatchMessageW, GetForegroundWindow, HWND_MESSAGE, MSG,
            PostMessageW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_HOTKEY,
        },
    },
    core::w,
};

pub use self::keymap::select_backend;
use self::{
    keymap::{RawKeyChord, hotkey_modifiers_to_win32},
    ll_hook::{HookRegistration, install_ll_hook, update_ll_hook_target},
};
use super::{
    PlatformError, WindowTarget,
    raii::{OwnedEvent, OwnedHhook, OwnedHotKey, OwnedHwnd, run_message_loop_with},
};

const HOTKEY_ID_A: i32 = 1;
const HOTKEY_ID_B: i32 = 2;
const EVENT_CHANNEL_CAPACITY: usize = 16;
const WM_REBIND: u32 = WM_APP + 1;
const REBIND_TIMEOUT: Duration = Duration::from_secs(5);

static REBIND_CMD_COUNTER: AtomicU64 = AtomicU64::new(1);

struct RebindCommand {
    id: u64,
    chord: HotkeyChord,
    reply: Sender<Result<HotkeyBackendKind, PlatformError>>,
}

enum ActiveBinding {
    LowLevelHook {
        // Drop order: unhook first, then release HookRegistration/HOOK_STATE.
        _hook: OwnedHhook,
        _registration: HookRegistration,
    },
    RegisterHotKey {
        id: i32,
        _hotkey: OwnedHotKey,
    },
}

/// Dual-layer Win32 [`HotkeyManager`] supporting both `RegisterHotKey` (non-`Win` chords) and
/// `WH_KEYBOARD_LL` (`Win`-modifier chords) with atomic hot-rebind on a dedicated message thread.
pub struct WinHotkeyManager {
    stop: Arc<OwnedEvent>,
    worker: Option<JoinHandle<()>>,
    events_rx: Receiver<HotkeyEvent<WindowTarget>>,
    command_hwnd: WindowTarget,
    commands: Arc<Mutex<VecDeque<RebindCommand>>>,
    active_backend: Arc<Mutex<HotkeyBackendKind>>,
}

impl WinHotkeyManager {
    /// Starts the dedicated `"snapmob-hotkey"` thread and registers `initial_chord`.
    ///
    /// # Errors
    /// Returns a platform error if the chord is unsupported, the worker fails to start, or the
    /// shortcut cannot be registered with Windows.
    pub fn start(initial_chord: &HotkeyChord) -> Result<Self, PlatformError> {
        let _ = RawKeyChord::try_from_chord(initial_chord)?;
        let stop = Arc::new(OwnedEvent::create_manual_reset()?);
        let worker_stop = Arc::clone(&stop);
        let (events_tx, events_rx) = bounded(EVENT_CHANNEL_CAPACITY);
        let commands = Arc::new(Mutex::new(VecDeque::new()));
        let worker_commands = Arc::clone(&commands);
        let active_backend = Arc::new(Mutex::new(select_backend(initial_chord)));
        let worker_backend = Arc::clone(&active_backend);
        let (ready_tx, ready_rx) = bounded(1);
        let initial = initial_chord.clone();

        let worker = thread::Builder::new()
            .name("snapmob-hotkey".into())
            .spawn(move || {
                run_managed_hotkey_thread(
                    initial,
                    &events_tx,
                    &worker_stop,
                    &worker_commands,
                    &worker_backend,
                    &ready_tx,
                );
            })
            .map_err(PlatformError::HotkeyThread)?;

        let command_hwnd = match ready_rx
            .recv()
            .unwrap_or(Err(PlatformError::HotkeyThreadStopped))
        {
            Ok(hwnd) => hwnd,
            Err(err) => {
                let _ = stop.signal();
                let _ = worker.join();
                return Err(err);
            }
        };

        Ok(Self {
            stop,
            worker: Some(worker),
            events_rx,
            command_hwnd,
            commands,
            active_backend,
        })
    }

    #[must_use]
    pub fn active_backend(&self) -> HotkeyBackendKind {
        *self.active_backend.lock()
    }
}

impl HotkeyManager for WinHotkeyManager {
    type Error = PlatformError;
    type Target = WindowTarget;

    fn events(&self) -> &Receiver<HotkeyEvent<Self::Target>> {
        &self.events_rx
    }

    fn rebind(&self, chord: &HotkeyChord) -> Result<HotkeyBackendKind, Self::Error> {
        let _ = RawKeyChord::try_from_chord(chord)?;
        let (reply_tx, reply_rx) = bounded(1);
        let cmd_id = REBIND_CMD_COUNTER.fetch_add(1, Ordering::Relaxed);
        self.commands.lock().push_back(RebindCommand {
            id: cmd_id,
            chord: chord.clone(),
            reply: reply_tx,
        });
        // SAFETY: `command_hwnd` is the live message-only window owned by the hotkey worker thread.
        if let Err(err) = unsafe {
            PostMessageW(
                Some(self.command_hwnd.as_hwnd()),
                WM_REBIND,
                WPARAM(0),
                LPARAM(0),
            )
        } {
            self.commands.lock().retain(|cmd| cmd.id != cmd_id);
            return Err(err.into());
        }
        match reply_rx.recv_timeout(REBIND_TIMEOUT) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => {
                self.commands.lock().retain(|cmd| cmd.id != cmd_id);
                Err(PlatformError::HotkeyRebindTimeout)
            }
            Err(RecvTimeoutError::Disconnected) => Err(PlatformError::HotkeyThreadStopped),
        }
    }
}

impl Drop for WinHotkeyManager {
    fn drop(&mut self) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        if self.stop.signal().is_ok() {
            let _ = worker.join();
        }
    }
}

fn create_hotkey_message_window() -> Result<OwnedHwnd, PlatformError> {
    // SAFETY: Passing None returns the HMODULE of the current executable, valid until process exit.
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }?.0);
    // SAFETY: Creates a hidden message-only window using the built-in STATIC class for WM_HOTKEY
    // and WM_REBIND on this thread without registering a custom WndProc.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("SnapMOB.HotkeyWindow"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance),
            None,
        )
    }?;
    // SAFETY: `hwnd` was just created on this thread and drops before this worker thread exits.
    unsafe { OwnedHwnd::new(hwnd) }.ok_or(PlatformError::InvalidWindowHandle)
}

fn install_binding(
    hwnd: HWND,
    hotkey_id: i32,
    chord: &HotkeyChord,
    events_tx: &Sender<HotkeyEvent<WindowTarget>>,
) -> Result<(ActiveBinding, HotkeyBackendKind), PlatformError> {
    let raw = RawKeyChord::try_from_chord(chord)?;
    let kind = select_backend(chord);
    match kind {
        HotkeyBackendKind::LowLevelHook => {
            let (registration, hook) = install_ll_hook(raw, events_tx.clone())?;
            Ok((
                ActiveBinding::LowLevelHook {
                    _hook: hook,
                    _registration: registration,
                },
                kind,
            ))
        }
        HotkeyBackendKind::RegisterHotKey => {
            let modifiers = hotkey_modifiers_to_win32(chord.modifiers());
            let hotkey =
                OwnedHotKey::register(Some(hwnd), hotkey_id, modifiers, raw.vk).map_err(|err| {
                    if err.code() == ERROR_HOTKEY_ALREADY_REGISTERED.to_hresult() {
                        PlatformError::HotkeyAlreadyRegistered
                    } else {
                        PlatformError::Windows(err)
                    }
                })?;
            Ok((
                ActiveBinding::RegisterHotKey {
                    id: hotkey_id,
                    _hotkey: hotkey,
                },
                kind,
            ))
        }
    }
}

struct HotkeyWorkerState<'a> {
    active_chord: HotkeyChord,
    active_binding: Option<ActiveBinding>,
    commands: &'a Mutex<VecDeque<RebindCommand>>,
    active_backend: &'a Mutex<HotkeyBackendKind>,
    events_tx: &'a Sender<HotkeyEvent<WindowTarget>>,
}

impl HotkeyWorkerState<'_> {
    fn rebind_to(
        &mut self,
        hwnd: HWND,
        chord: HotkeyChord,
    ) -> Result<HotkeyBackendKind, PlatformError> {
        let new_kind = select_backend(&chord);
        if self.active_binding.is_some() && chord == self.active_chord {
            *self.active_backend.lock() = new_kind;
            return Ok(new_kind);
        }

        let raw = RawKeyChord::try_from_chord(&chord)?;
        if matches!(
            self.active_binding,
            Some(ActiveBinding::LowLevelHook { .. })
        ) && new_kind == HotkeyBackendKind::LowLevelHook
            && update_ll_hook_target(raw)
        {
            self.active_chord = chord;
            *self.active_backend.lock() = HotkeyBackendKind::LowLevelHook;
            return Ok(HotkeyBackendKind::LowLevelHook);
        }

        // Install the replacement binding BEFORE dropping the existing one so there is zero
        // unbind gap and any registration failure leaves the previous hotkey 100% intact.
        // Alternating IDs prevent RegisterHotKey -> RegisterHotKey ID collision.
        let next_id = match self.active_binding {
            Some(ActiveBinding::RegisterHotKey {
                id: HOTKEY_ID_A, ..
            }) => HOTKEY_ID_B,
            _ => HOTKEY_ID_A,
        };
        let (new_binding, installed_kind) = install_binding(hwnd, next_id, &chord, self.events_tx)?;
        self.active_binding = Some(new_binding);
        self.active_chord = chord;
        *self.active_backend.lock() = installed_kind;
        Ok(installed_kind)
    }

    fn process_rebind_commands(&mut self, hwnd: HWND) {
        loop {
            let Some(cmd) = self.commands.lock().pop_front() else {
                break;
            };
            let result = self.rebind_to(hwnd, cmd.chord);
            let _ = cmd.reply.send(result);
        }
    }

    fn handle_message(&mut self, message: &MSG, hwnd: HWND) {
        if message.message == WM_HOTKEY {
            let expected_id = match self.active_binding {
                Some(ActiveBinding::RegisterHotKey { id, .. }) => usize::try_from(id).ok(),
                _ => None,
            };
            if expected_id == Some(message.wParam.0) {
                // SAFETY: GetForegroundWindow takes no parameters.
                let target = WindowTarget::from_hwnd(unsafe { GetForegroundWindow() });
                let _ = self.events_tx.try_send(HotkeyEvent { target });
            }
            return;
        }
        if message.message == WM_REBIND {
            self.process_rebind_commands(hwnd);
            return;
        }
        // SAFETY: Win32 just initialized `message` for this thread.
        unsafe {
            let _ = TranslateMessage(message);
            DispatchMessageW(message);
        }
    }
}

fn run_managed_hotkey_thread(
    active_chord: HotkeyChord,
    events_tx: &Sender<HotkeyEvent<WindowTarget>>,
    stop: &OwnedEvent,
    commands: &Mutex<VecDeque<RebindCommand>>,
    active_backend: &Mutex<HotkeyBackendKind>,
    ready_tx: &Sender<Result<WindowTarget, PlatformError>>,
) {
    let window = match create_hotkey_message_window() {
        Ok(window) => window,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };
    let Some(command_target) = WindowTarget::from_hwnd(window.raw()) else {
        let _ = ready_tx.send(Err(PlatformError::InvalidWindowHandle));
        return;
    };
    let (initial_binding, initial_kind) =
        match install_binding(window.raw(), HOTKEY_ID_A, &active_chord, events_tx) {
            Ok(pair) => pair,
            Err(err) => {
                let _ = ready_tx.send(Err(err));
                return;
            }
        };
    *active_backend.lock() = initial_kind;
    let mut state = HotkeyWorkerState {
        active_chord,
        active_binding: Some(initial_binding),
        commands,
        active_backend,
        events_tx,
    };
    if ready_tx.send(Ok(command_target)).is_err() {
        return;
    }

    run_message_loop_with(stop, |message| state.handle_message(message, window.raw()));
    drop(state.active_binding);
}
