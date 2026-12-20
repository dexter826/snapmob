// Low-level WH_KEYBOARD_LL hook registration, callback, and Start-menu suppression require Win32 FFI.
#![allow(unsafe_code)]

use std::{
    panic::catch_unwind,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use crossbeam_channel::Sender;
use parking_lot::Mutex;
use snapmob_core::ports::HotkeyEvent;
use windows::Win32::{
    Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
            KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT,
            VK_MENU, VK_NONAME, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_SHIFT,
        },
        WindowsAndMessaging::{
            CallNextHookEx, GetForegroundWindow, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_EXTENDED,
            LLKHF_INJECTED, SetWindowsHookExW, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN,
            WM_SYSKEYUP,
        },
    },
};

use super::keymap::{MODIFIER_KEYS, ModifiersState, RawKeyChord, matches_raw_chord};
use crate::windows::{PlatformError, WindowTarget, raii::OwnedHhook};

struct HookState {
    shortcut: ShortcutState,
    events_tx: Sender<HotkeyEvent<WindowTarget>>,
}

pub(super) struct ShortcutState {
    target: RawKeyChord,
    held: [bool; 8],
    target_down: bool,
    pub(super) target_consumed: bool,
}

impl Default for ShortcutState {
    fn default() -> Self {
        Self::for_chord(RawKeyChord::WIN_V)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum KeyDisposition {
    Forward,
    Candidate,
    Consume,
}

impl ShortcutState {
    fn for_chord(target: RawKeyChord) -> Self {
        Self {
            target,
            held: [false; 8],
            target_down: false,
            target_consumed: false,
        }
    }

    pub(super) fn event(&mut self, key: &KBDLLHOOKSTRUCT, down: bool) -> KeyDisposition {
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
        if key.vkCode != self.target.vk || key.flags.contains(LLKHF_INJECTED) {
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
        if matches_raw_chord(key.vkCode, held, self.target) {
            KeyDisposition::Candidate
        } else {
            KeyDisposition::Forward
        }
    }
}

static HOOK_STATE: OnceLock<Mutex<Option<HookState>>> = OnceLock::new();
static HOOK_ACTIVE: AtomicBool = AtomicBool::new(false);

pub(super) struct HookRegistration;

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

pub(super) fn install_ll_hook(
    target: RawKeyChord,
    events_tx: Sender<HotkeyEvent<WindowTarget>>,
) -> Result<(HookRegistration, OwnedHhook), PlatformError> {
    let registration = HookRegistration::claim()?;
    // SAFETY: A null module name borrows the current executable module until process exit.
    let module = unsafe { GetModuleHandleW(None) }?;
    // SAFETY: The callback has the low-level hook ABI and lives in the current executable.
    let raw_hook = unsafe {
        SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(low_level_keyboard_proc),
            Some(HINSTANCE(module.0)),
            0,
        )
    }?;
    // SAFETY: `raw_hook` was just installed on this thread and drops on this same thread.
    let hook = unsafe { OwnedHhook::new(raw_hook) }
        .ok_or_else(|| PlatformError::Windows(windows::core::Error::from_win32()))?;
    // Snapshot after installing: this thread delivers queued hook events once it pumps messages.
    *HOOK_STATE.get_or_init(|| Mutex::new(None)).lock() = Some(HookState {
        shortcut: ShortcutState {
            target,
            held: MODIFIER_KEYS.map(|key| key_down(u32::from(key.0))),
            target_down: key_down(target.vk),
            target_consumed: false,
        },
        events_tx,
    });
    Ok((registration, hook))
}

unsafe extern "system" fn low_level_keyboard_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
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
    let events_tx = {
        let mut lock = state.lock();
        let Some(hook) = lock.as_mut() else {
            return false;
        };
        match hook.shortcut.event(key, down) {
            KeyDisposition::Forward => return false,
            KeyDisposition::Consume => return true,
            KeyDisposition::Candidate => hook.events_tx.clone(),
        }
    };

    // Capture foreground window immediately before cancelling Start Menu / emitting event.
    // SAFETY: GetForegroundWindow takes no parameters.
    let target = WindowTarget::from_hwnd(unsafe { GetForegroundWindow() });

    if !cancel_start_menu() {
        return false;
    }
    if events_tx.send(HotkeyEvent { target }).is_err() {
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
