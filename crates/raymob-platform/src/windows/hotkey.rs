// Only this private adapter calls the Win32 hook and input APIs.
#![allow(unsafe_code)]

use std::{
    panic::catch_unwind,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use parking_lot::Mutex;
use windows::Win32::{
    Foundation::{HINSTANCE, LPARAM, LRESULT, WAIT_EVENT, WPARAM},
    System::{LibraryLoader::GetModuleHandleW, Threading::INFINITE},
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
            KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN,
            VK_NONAME, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_V,
        },
        WindowsAndMessaging::{
            CallNextHookEx, DispatchMessageW, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG,
            MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
            SetWindowsHookExW, TranslateMessage, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_QUIT,
            WM_SYSKEYDOWN, WM_SYSKEYUP,
        },
    },
};

use super::{
    PlatformError,
    raii::{OwnedHandle, OwnedHhook},
};

#[derive(Clone, Copy)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "The four modifier requirements are independent."
)]
struct RawKeyChord {
    pub win: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub vk: u32,
}

impl RawKeyChord {
    pub const WIN_V: Self = Self {
        win: true,
        ctrl: false,
        alt: false,
        shift: false,
        vk: VK_V.0 as u32,
    };
}

#[derive(Clone, Copy)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "The four modifiers can be held independently."
)]
struct ModifiersState {
    win: bool,
    ctrl: bool,
    alt: bool,
    shift: bool,
}

const fn matches_raw_chord(vk: u32, held: ModifiersState, target: RawKeyChord) -> bool {
    vk == target.vk
        && held.win == target.win
        && held.ctrl == target.ctrl
        && held.alt == target.alt
        && held.shift == target.shift
}

const MODIFIER_KEYS: [VIRTUAL_KEY; 8] = [
    VK_LWIN,
    VK_RWIN,
    VK_LCONTROL,
    VK_RCONTROL,
    VK_LMENU,
    VK_RMENU,
    VK_LSHIFT,
    VK_RSHIFT,
];

struct HookState {
    held: [bool; 8],
    target_down: bool,
    target_consumed: bool,
    toggle: Sender<()>,
}

static HOOK_STATE: OnceLock<Mutex<Option<HookState>>> = OnceLock::new();
static HOOK_ACTIVE: AtomicBool = AtomicBool::new(false);

struct HookRegistration;

impl HookRegistration {
    fn claim(toggle: Sender<()>) -> Result<Self, PlatformError> {
        if HOOK_ACTIVE.swap(true, Ordering::AcqRel) {
            return Err(PlatformError::HotkeyAlreadyRegistered);
        }
        let registration = Self;
        *HOOK_STATE.get_or_init(|| Mutex::new(None)).lock() = Some(HookState {
            held: MODIFIER_KEYS.map(|key| key_down(u32::from(key.0))),
            target_down: key_down(RawKeyChord::WIN_V.vk),
            target_consumed: false,
            toggle,
        });
        Ok(registration)
    }
}

impl Drop for HookRegistration {
    fn drop(&mut self) {
        if let Some(state) = HOOK_STATE.get() {
            state.lock().take();
        }
        HOOK_ACTIVE.store(false, Ordering::Release);
    }
}

fn key_down(vk: u32) -> bool {
    i32::try_from(vk).is_ok_and(|vk| {
        // SAFETY: GetAsyncKeyState accepts a virtual-key number and has no pointer arguments.
        (unsafe { GetAsyncKeyState(vk) }) < 0
    })
}

/// Owns the low-level hook worker. Dropping it wakes and joins the worker.
pub struct Hotkey {
    stop: Arc<OwnedHandle>,
    worker: Option<JoinHandle<()>>,
}

impl Hotkey {
    /// Installs the shortcut and returns a receiver of toggle notifications.
    ///
    /// # Errors
    /// Returns an error if the worker, shutdown event, or hook cannot be created.
    pub fn start() -> Result<(Self, Receiver<()>), PlatformError> {
        let stop = Arc::new(OwnedHandle::event()?);
        let worker_stop = Arc::clone(&stop);
        let (toggle, receiver) = unbounded();
        let (ready, started) = bounded(1);
        let worker = thread::Builder::new()
            .name("raymob-hotkey".into())
            .spawn(move || match install(toggle) {
                Ok((_registration, _hook)) => {
                    if ready.send(Ok(())).is_ok() {
                        run_message_loop(&worker_stop);
                    }
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                }
            })?;
        let hotkey = Self {
            stop,
            worker: Some(worker),
        };
        started
            .recv()
            .map_err(|_| PlatformError::HotkeyThreadStopped)??;
        Ok((hotkey, receiver))
    }
}

impl Drop for Hotkey {
    fn drop(&mut self) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        if self.stop.signal().is_ok() {
            let _ = worker.join();
        }
    }
}

fn install(toggle: Sender<()>) -> Result<(HookRegistration, OwnedHhook), PlatformError> {
    let registration = HookRegistration::claim(toggle)?;
    // SAFETY: A null module name borrows the current executable module until process exit.
    let module = unsafe { GetModuleHandleW(None) }?;
    // SAFETY: The callback has the low-level hook ABI and lives in the current executable.
    let hook = unsafe {
        SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(keyboard_hook),
            Some(HINSTANCE(module.0)),
            0,
        )
    }?;
    Ok((registration, OwnedHhook(hook)))
}

fn run_message_loop(stop: &OwnedHandle) {
    let handles = [stop.raw()];
    let mut message = MSG::default();
    loop {
        // SAFETY: The shutdown event remains live throughout the wait.
        let ready = unsafe {
            MsgWaitForMultipleObjectsEx(Some(&handles), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if ready != WAIT_EVENT(1) {
            return;
        }
        // SAFETY: message is a valid output and no HWND filter is used.
        if unsafe { PeekMessageW(&raw mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            if message.message == WM_QUIT {
                return;
            }
            // SAFETY: Win32 just initialized the message for this thread.
            unsafe {
                let _ = TranslateMessage(&raw const message);
                DispatchMessageW(&raw const message);
            }
        }
    }
}

unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let handled = catch_unwind(|| {
        if u32::try_from(code) != Ok(HC_ACTION) || lparam.0 == 0 {
            return false;
        }
        // SAFETY: Win32 supplies a live KBDLLHOOKSTRUCT for HC_ACTION until the callback returns.
        let key = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if key.flags.contains(LLKHF_INJECTED) {
            return false;
        }
        match u32::try_from(wparam.0) {
            Ok(WM_KEYDOWN | WM_SYSKEYDOWN) => handle_key(key.vkCode, true),
            Ok(WM_KEYUP | WM_SYSKEYUP) => handle_key(key.vkCode, false),
            _ => false,
        }
    })
    .unwrap_or(false);
    if handled {
        return LRESULT(1);
    }
    // SAFETY: Forward the original callback arguments; the hook handle is ignored by this API.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn handle_key(vk: u32, down: bool) -> bool {
    let Some(state) = HOOK_STATE.get() else {
        return false;
    };
    let toggle = {
        let mut lock = state.lock();
        let Some(hook) = lock.as_mut() else {
            return false;
        };
        if let Some(index) = MODIFIER_KEYS.iter().position(|key| u32::from(key.0) == vk) {
            hook.held[index] = down;
            return false;
        }
        if vk != RawKeyChord::WIN_V.vk {
            return false;
        }
        if !down {
            hook.target_down = false;
            return std::mem::take(&mut hook.target_consumed);
        }
        if std::mem::replace(&mut hook.target_down, true) {
            return hook.target_consumed;
        }

        let [
            left_win,
            right_win,
            left_ctrl,
            right_ctrl,
            left_alt,
            right_alt,
            left_shift,
            right_shift,
        ] = hook.held;
        let held = ModifiersState {
            win: left_win || right_win,
            ctrl: left_ctrl || right_ctrl,
            alt: left_alt || right_alt,
            shift: left_shift || right_shift,
        };
        if !matches_raw_chord(vk, held, RawKeyChord::WIN_V) {
            return false;
        }
        hook.toggle.clone()
    };

    if !cancel_start_menu() || toggle.send(()).is_err() {
        return false;
    }
    if let Some(hook) = state.lock().as_mut() {
        hook.target_consumed = true;
    }
    true
}

fn cancel_start_menu() -> bool {
    let inputs = [KEYBD_EVENT_FLAGS(0), KEYEVENTF_KEYUP].map(|flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_NONAME,
                dwFlags: flags,
                ..Default::default()
            },
        },
    });
    let Ok(input_size) = i32::try_from(size_of::<INPUT>()) else {
        return false;
    };
    // SAFETY: Each INPUT is a keyboard record, and input_size is its checked ABI size.
    unsafe { SendInput(&inputs, input_size) == 2 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_win_v_chord_matches_only_exact_modifiers() {
        let held = ModifiersState {
            win: true,
            ctrl: false,
            alt: false,
            shift: false,
        };
        let target = RawKeyChord {
            win: true,
            ctrl: false,
            alt: false,
            shift: false,
            vk: 0x56,
        };
        assert!(matches_raw_chord(0x56, held, target));
        assert!(!matches_raw_chord(0x43, held, target));
        for different in [
            ModifiersState { win: false, ..held },
            ModifiersState { ctrl: true, ..held },
            ModifiersState { alt: true, ..held },
            ModifiersState {
                shift: true,
                ..held
            },
        ] {
            assert!(!matches_raw_chord(0x56, different, target));
        }
    }
}
