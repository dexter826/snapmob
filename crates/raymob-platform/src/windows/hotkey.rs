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
            KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT,
            VK_LWIN, VK_MENU, VK_NONAME, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_V,
        },
        WindowsAndMessaging::{
            CallNextHookEx, DispatchMessageW, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_EXTENDED,
            LLKHF_INJECTED, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
            PeekMessageW, QS_ALLINPUT, SetWindowsHookExW, TranslateMessage, WH_KEYBOARD_LL,
            WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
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
    shortcut: ShortcutState,
    toggle: Sender<()>,
}

#[derive(Default)]
struct ShortcutState {
    held: [bool; 8],
    target_down: bool,
    target_consumed: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum KeyDisposition {
    Forward,
    Candidate,
    Consume,
}

impl ShortcutState {
    fn event(&mut self, key: &KBDLLHOOKSTRUCT, down: bool) -> KeyDisposition {
        let Ok(vk) = u16::try_from(key.vkCode) else {
            return KeyDisposition::Forward;
        };
        // Generic modifier events may carry their side in the flags or Shift scan code.
        let extended = key.flags.contains(LLKHF_EXTENDED);
        let modifier = match VIRTUAL_KEY(vk) {
            VK_CONTROL if extended => VK_RCONTROL,
            VK_CONTROL => VK_LCONTROL,
            VK_MENU if extended => VK_RMENU,
            VK_MENU => VK_LMENU,
            VK_SHIFT if key.scanCode == 0x36 => VK_RSHIFT,
            VK_SHIFT => VK_LSHIFT,
            other => other,
        };
        if let Some(index) = MODIFIER_KEYS.iter().position(|key| *key == modifier) {
            self.held[index] = down;
            return KeyDisposition::Forward;
        }
        if key.vkCode != RawKeyChord::WIN_V.vk || key.flags.contains(LLKHF_INJECTED) {
            return KeyDisposition::Forward;
        }
        if !down {
            self.target_down = false;
            return if std::mem::take(&mut self.target_consumed) {
                KeyDisposition::Consume
            } else {
                KeyDisposition::Forward
            };
        }
        if std::mem::replace(&mut self.target_down, true) {
            return if self.target_consumed {
                KeyDisposition::Consume
            } else {
                KeyDisposition::Forward
            };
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
        ] = self.held;
        let held = ModifiersState {
            win: left_win || right_win,
            ctrl: left_ctrl || right_ctrl,
            alt: left_alt || right_alt,
            shift: left_shift || right_shift,
        };
        if matches_raw_chord(key.vkCode, held, RawKeyChord::WIN_V) {
            KeyDisposition::Candidate
        } else {
            KeyDisposition::Forward
        }
    }
}

static HOOK_STATE: OnceLock<Mutex<Option<HookState>>> = OnceLock::new();
static HOOK_ACTIVE: AtomicBool = AtomicBool::new(false);

struct HookRegistration;

impl HookRegistration {
    fn claim() -> Result<Self, PlatformError> {
        if HOOK_ACTIVE.swap(true, Ordering::AcqRel) {
            return Err(PlatformError::HotkeyAlreadyRegistered);
        }
        Ok(Self)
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
            })
            .map_err(PlatformError::HotkeyThread)?;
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
    let registration = HookRegistration::claim()?;
    // SAFETY: A null module name borrows the current executable module until process exit.
    let module = unsafe { GetModuleHandleW(None) }?;
    // SAFETY: The callback has the low-level hook ABI and lives in the current executable.
    let hook = OwnedHhook(unsafe {
        SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(keyboard_hook),
            Some(HINSTANCE(module.0)),
            0,
        )
    }?);
    // Snapshot after installing: this thread delivers queued hook events once it pumps messages.
    *HOOK_STATE.get_or_init(|| Mutex::new(None)).lock() = Some(HookState {
        shortcut: ShortcutState {
            held: MODIFIER_KEYS.map(|key| key_down(u32::from(key.0))),
            target_down: key_down(RawKeyChord::WIN_V.vk),
            target_consumed: false,
        },
        toggle,
    });
    Ok((registration, hook))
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
        match u32::try_from(wparam.0) {
            Ok(WM_KEYDOWN | WM_SYSKEYDOWN) => handle_key(key, true),
            Ok(WM_KEYUP | WM_SYSKEYUP) => handle_key(key, false),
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

fn handle_key(key: &KBDLLHOOKSTRUCT, down: bool) -> bool {
    let Some(state) = HOOK_STATE.get() else {
        return false;
    };
    let toggle = {
        let mut lock = state.lock();
        let Some(hook) = lock.as_mut() else {
            return false;
        };
        match hook.shortcut.event(key, down) {
            KeyDisposition::Forward => return false,
            KeyDisposition::Consume => return true,
            KeyDisposition::Candidate => hook.toggle.clone(),
        }
    };

    if !cancel_start_menu() || toggle.send(()).is_err() {
        return false;
    }
    if let Some(hook) = state.lock().as_mut() {
        hook.shortcut.target_consumed = true;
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
    use windows::Win32::UI::WindowsAndMessaging::KBDLLHOOKSTRUCT_FLAGS;

    fn key(vk: VIRTUAL_KEY, scan_code: u32, flags: KBDLLHOOKSTRUCT_FLAGS) -> KBDLLHOOKSTRUCT {
        KBDLLHOOKSTRUCT {
            vkCode: u32::from(vk.0),
            scanCode: scan_code,
            flags,
            ..Default::default()
        }
    }

    #[test]
    fn injected_modifiers_block_the_exact_shortcut_until_released() {
        let plain = KBDLLHOOKSTRUCT_FLAGS(0);
        let win = key(VK_LWIN, 0, plain);
        let v = key(VK_V, 0, plain);
        for (press, release) in [
            (
                key(VK_LCONTROL, 0, LLKHF_INJECTED),
                key(VK_LCONTROL, 0, plain),
            ),
            (
                key(VK_CONTROL, 0, LLKHF_INJECTED | LLKHF_EXTENDED),
                key(VK_RCONTROL, 0, plain),
            ),
            (key(VK_MENU, 0, plain), key(VK_LMENU, 0, LLKHF_INJECTED)),
            (
                key(VK_SHIFT, 0x36, LLKHF_INJECTED),
                key(VK_RSHIFT, 0, plain),
            ),
        ] {
            let mut state = ShortcutState::default();
            assert_eq!(state.event(&win, true), KeyDisposition::Forward);
            assert_eq!(state.event(&press, true), KeyDisposition::Forward);
            assert_eq!(state.event(&v, true), KeyDisposition::Forward);
            assert_eq!(state.event(&v, false), KeyDisposition::Forward);
            assert_eq!(state.event(&release, false), KeyDisposition::Forward);
            assert_eq!(state.event(&v, true), KeyDisposition::Candidate);
        }
    }

    #[test]
    fn injected_v_is_forwarded_and_a_consumed_physical_press_is_paired() {
        let plain = KBDLLHOOKSTRUCT_FLAGS(0);
        let win = key(VK_RWIN, 0, plain);
        let v = key(VK_V, 0, plain);
        let injected_v = key(VK_V, 0, LLKHF_INJECTED);
        let mut state = ShortcutState::default();
        assert_eq!(state.event(&win, true), KeyDisposition::Forward);
        assert_eq!(state.event(&injected_v, true), KeyDisposition::Forward);
        assert_eq!(state.event(&injected_v, false), KeyDisposition::Forward);
        assert_eq!(state.event(&v, true), KeyDisposition::Candidate);
        state.target_consumed = true;
        assert_eq!(state.event(&injected_v, false), KeyDisposition::Forward);
        assert_eq!(state.event(&win, false), KeyDisposition::Forward);
        assert_eq!(state.event(&v, true), KeyDisposition::Consume);
        assert_eq!(state.event(&v, false), KeyDisposition::Consume);
        assert_eq!(state.event(&v, true), KeyDisposition::Forward);
    }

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
