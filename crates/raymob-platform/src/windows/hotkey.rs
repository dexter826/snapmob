// Only this private adapter calls the Win32 hook, RegisterHotKey, and input APIs.
#![allow(unsafe_code)]

use std::{
    collections::VecDeque,
    panic::catch_unwind,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use parking_lot::Mutex;
use raymob_core::{
    domain::{HotkeyChord, HotkeyKey, HotkeyModifier},
    ports::{HotkeyBackendKind, HotkeyEvent, HotkeyManager},
};
use windows::{
    Win32::{
        Foundation::{
            ERROR_HOTKEY_ALREADY_REGISTERED, HINSTANCE, HWND, LPARAM, LRESULT, WAIT_EVENT, WPARAM,
        },
        System::{LibraryLoader::GetModuleHandleW, Threading::INFINITE},
        UI::{
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, HOT_KEY_MODIFIERS, INPUT, INPUT_0, INPUT_KEYBOARD,
                KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
                MOD_SHIFT, MOD_WIN, SendInput, VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_DELETE,
                VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_HOME, VK_INSERT, VK_LCONTROL, VK_LEFT,
                VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_NEXT, VK_NONAME, VK_PRIOR, VK_RCONTROL,
                VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SPACE, VK_TAB,
                VK_UP, VK_V,
            },
            WindowsAndMessaging::{
                CallNextHookEx, CreateWindowExW, DefWindowProcW, DispatchMessageW,
                GetForegroundWindow, HC_ACTION, HWND_MESSAGE, KBDLLHOOKSTRUCT, LLKHF_EXTENDED,
                LLKHF_INJECTED, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
                PeekMessageW, PostMessageW, QS_ALLINPUT, SetWindowsHookExW, TranslateMessage,
                WH_KEYBOARD_LL, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_HOTKEY, WM_KEYDOWN,
                WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
            },
        },
    },
    core::{HSTRING, w},
};

use super::{
    PlatformError, WindowTarget,
    raii::{OwnedHandle, OwnedHhook, OwnedHotKey, OwnedHwnd, OwnedWindowClass},
};

const HOTKEY_ID: i32 = 1;
const WM_REBIND: u32 = WM_APP + 1;
const REBIND_TIMEOUT: Duration = Duration::from_secs(5);

static HOTKEY_CLASS_COUNTER: AtomicU64 = AtomicU64::new(1);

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

    fn try_from_chord(chord: &HotkeyChord) -> Result<Self, PlatformError> {
        let vk = hotkey_key_to_vk(chord.key())?;
        let mods = chord.modifiers();
        Ok(Self {
            win: mods.contains(&HotkeyModifier::Win),
            ctrl: mods.contains(&HotkeyModifier::Ctrl),
            alt: mods.contains(&HotkeyModifier::Alt),
            shift: mods.contains(&HotkeyModifier::Shift),
            vk: u32::from(vk.0),
        })
    }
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

/// Selects the Win32 hotkey backend for `chord`:
/// - Uses `WH_KEYBOARD_LL` only when the `Win` modifier is present (required to intercept `Win+V`).
/// - Uses standard `RegisterHotKey` for all non-`Win` shortcuts.
#[must_use]
pub fn select_backend(chord: &HotkeyChord) -> HotkeyBackendKind {
    if chord.modifiers().contains(&HotkeyModifier::Win) {
        HotkeyBackendKind::LowLevelHook
    } else {
        HotkeyBackendKind::RegisterHotKey
    }
}

pub(crate) fn hotkey_key_to_vk(key: &HotkeyKey) -> Result<VIRTUAL_KEY, PlatformError> {
    let raw = key.as_str();
    if let [b @ (b'A'..=b'Z' | b'0'..=b'9')] = raw.as_bytes() {
        return Ok(VIRTUAL_KEY(u16::from(*b)));
    }
    if let Some(rest) = raw.strip_prefix('F') {
        if let Ok(num) = rest.parse::<u16>() {
            if (1..=24).contains(&num) {
                return Ok(VIRTUAL_KEY(VK_F1.0 + (num - 1)));
            }
        }
    }
    let vk = match raw {
        "Space" => VK_SPACE,
        "Tab" => VK_TAB,
        "Enter" => VK_RETURN,
        "Escape" => VK_ESCAPE,
        "Backspace" => VK_BACK,
        "Delete" => VK_DELETE,
        "Insert" => VK_INSERT,
        "Home" => VK_HOME,
        "End" => VK_END,
        "PageUp" => VK_PRIOR,
        "PageDown" => VK_NEXT,
        "Up" => VK_UP,
        "Down" => VK_DOWN,
        "Left" => VK_LEFT,
        "Right" => VK_RIGHT,
        _ => return Err(PlatformError::InvalidArgument("unsupported hotkey key")),
    };
    Ok(vk)
}

pub(crate) fn hotkey_modifiers_to_win32(modifiers: &[HotkeyModifier]) -> HOT_KEY_MODIFIERS {
    let mut flags = MOD_NOREPEAT;
    for modifier in modifiers {
        match modifier {
            HotkeyModifier::Win => flags |= MOD_WIN,
            HotkeyModifier::Ctrl => flags |= MOD_CONTROL,
            HotkeyModifier::Alt => flags |= MOD_ALT,
            HotkeyModifier::Shift => flags |= MOD_SHIFT,
        }
    }
    flags
}

#[derive(Clone)]
enum HookAction {
    LegacyToggle(Sender<()>),
    ManagedEvent(Sender<HotkeyEvent<WindowTarget>>),
}

struct HookState {
    shortcut: ShortcutState,
    action: HookAction,
}

struct ShortcutState {
    target: RawKeyChord,
    held: [bool; 8],
    target_down: bool,
    target_consumed: bool,
}

impl Default for ShortcutState {
    fn default() -> Self {
        Self::for_chord(RawKeyChord::WIN_V)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum KeyDisposition {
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

/// Phase 1 legacy low-level `Win+V` hook worker. Dropping it wakes and joins the worker.
pub struct Hotkey {
    stop: Arc<OwnedHandle>,
    worker: Option<JoinHandle<()>>,
}

impl Hotkey {
    /// Installs the `Win+V` shortcut and returns a receiver of toggle notifications.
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
            .spawn(move || {
                match install_ll_hook(RawKeyChord::WIN_V, HookAction::LegacyToggle(toggle)) {
                    Ok((_registration, _hook)) => {
                        if ready.send(Ok(())).is_ok() {
                            run_legacy_message_loop(&worker_stop);
                        }
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                    }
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

struct RebindCommand {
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
        _hotkey: OwnedHotKey,
    },
}

/// Dual-layer Win32 [`HotkeyManager`] supporting both `RegisterHotKey` (non-`Win` chords) and
/// `WH_KEYBOARD_LL` (`Win`-modifier chords) with atomic hot-rebind on a dedicated message thread.
pub struct WinHotkeyManager {
    stop: Arc<OwnedHandle>,
    worker: Option<JoinHandle<()>>,
    events_rx: Receiver<HotkeyEvent<WindowTarget>>,
    command_hwnd: WindowTarget,
    commands: Arc<Mutex<VecDeque<RebindCommand>>>,
    active_backend: Arc<Mutex<HotkeyBackendKind>>,
}

impl WinHotkeyManager {
    /// Starts the dedicated `"raymob-hotkey"` thread and registers `initial_chord`.
    ///
    /// # Errors
    /// Returns a platform error if the chord is unsupported, the worker fails to start, or the
    /// shortcut cannot be registered with Windows.
    pub fn start(initial_chord: &HotkeyChord) -> Result<Self, PlatformError> {
        let _ = RawKeyChord::try_from_chord(initial_chord)?;
        let stop = Arc::new(OwnedHandle::event()?);
        let worker_stop = Arc::clone(&stop);
        let (events_tx, events_rx) = unbounded();
        let commands = Arc::new(Mutex::new(VecDeque::new()));
        let worker_commands = Arc::clone(&commands);
        let active_backend = Arc::new(Mutex::new(select_backend(initial_chord)));
        let worker_backend = Arc::clone(&active_backend);
        let (ready_tx, ready_rx) = bounded(1);
        let initial = initial_chord.clone();

        let worker = thread::Builder::new()
            .name("raymob-hotkey".into())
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
            .map_err(|_| PlatformError::HotkeyThreadStopped)?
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
        self.commands.lock().push_back(RebindCommand {
            chord: chord.clone(),
            reply: reply_tx,
        });
        // SAFETY: `command_hwnd` is the live message-only window owned by the hotkey worker thread.
        unsafe {
            PostMessageW(
                Some(self.command_hwnd.as_hwnd()),
                WM_REBIND,
                WPARAM(0),
                LPARAM(0),
            )
        }?;
        reply_rx
            .recv_timeout(REBIND_TIMEOUT)
            .map_err(|_| PlatformError::HotkeyThreadStopped)?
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

struct HotkeyWindowResources {
    // Drop order: destroy HWND before unregistering its window class.
    hwnd: OwnedHwnd,
    _class: OwnedWindowClass,
}

fn create_hotkey_message_window() -> Result<HotkeyWindowResources, PlatformError> {
    // SAFETY: Passing None returns the HMODULE of the current executable, valid until process exit.
    let module = unsafe { GetModuleHandleW(None) }?;
    let instance = HINSTANCE(module.0);
    let seq = HOTKEY_CLASS_COUNTER.fetch_add(1, Ordering::Relaxed);
    let class_name = HSTRING::from(format!("RayMOB.Hotkey.{}.{seq}", std::process::id()));
    let owned_class =
        OwnedWindowClass::register(class_name, instance, Some(hotkey_message_wnd_proc))?;

    // SAFETY: Creates a hidden message-only window for WM_HOTKEY and WM_REBIND on this thread.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            owned_class.class_name(),
            w!("RayMOB.HotkeyWindow"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(owned_class.instance()),
            None,
        )
    }?;
    let owned_hwnd = OwnedHwnd::new(hwnd).ok_or(PlatformError::InvalidWindowHandle)?;
    Ok(HotkeyWindowResources {
        hwnd: owned_hwnd,
        _class: owned_class,
    })
}

unsafe extern "system" fn hotkey_message_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Default window procedure safely handles all messages for our message-only window.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn install_binding(
    hwnd: HWND,
    chord: &HotkeyChord,
    events_tx: &Sender<HotkeyEvent<WindowTarget>>,
) -> Result<(ActiveBinding, HotkeyBackendKind), PlatformError> {
    let raw = RawKeyChord::try_from_chord(chord)?;
    let kind = select_backend(chord);
    match kind {
        HotkeyBackendKind::LowLevelHook => {
            let (registration, hook) =
                install_ll_hook(raw, HookAction::ManagedEvent(events_tx.clone()))?;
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
                OwnedHotKey::register(Some(hwnd), HOTKEY_ID, modifiers, raw.vk).map_err(|err| {
                    if err.code() == ERROR_HOTKEY_ALREADY_REGISTERED.to_hresult() {
                        PlatformError::HotkeyAlreadyRegistered
                    } else {
                        PlatformError::Windows(err)
                    }
                })?;
            Ok((ActiveBinding::RegisterHotKey { _hotkey: hotkey }, kind))
        }
    }
}

fn run_managed_hotkey_thread(
    mut active_chord: HotkeyChord,
    events_tx: &Sender<HotkeyEvent<WindowTarget>>,
    stop: &OwnedHandle,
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
    let Some(command_target) = WindowTarget::from_hwnd(window.hwnd.raw()) else {
        let _ = ready_tx.send(Err(PlatformError::InvalidWindowHandle));
        return;
    };

    let (initial_binding, initial_kind) =
        match install_binding(window.hwnd.raw(), &active_chord, events_tx) {
            Ok(pair) => pair,
            Err(err) => {
                let _ = ready_tx.send(Err(err));
                return;
            }
        };
    *active_backend.lock() = initial_kind;
    let mut active_binding = Some(initial_binding);

    if ready_tx.send(Ok(command_target)).is_err() {
        return;
    }

    let handles = [stop.raw()];
    let mut message = MSG::default();
    loop {
        // SAFETY: `handles` points to the live shutdown event for the duration of the wait.
        let ready = unsafe {
            MsgWaitForMultipleObjectsEx(Some(&handles), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if ready != WAIT_EVENT(1) {
            break;
        }
        // SAFETY: `message` is valid output storage and no HWND filter is used.
        while unsafe { PeekMessageW(&raw mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            if message.message == WM_QUIT {
                drop(active_binding);
                return;
            }
            if message.message == WM_HOTKEY
                && message.wParam.0 == usize::try_from(HOTKEY_ID).unwrap_or(1)
            {
                // Capture the current foreground target immediately on shortcut activation.
                // SAFETY: GetForegroundWindow takes no parameters.
                let target = WindowTarget::from_hwnd(unsafe { GetForegroundWindow() });
                let _ = events_tx.send(HotkeyEvent { target });
                continue;
            }
            if message.message == WM_REBIND {
                while let Some(cmd) = commands.lock().pop_front() {
                    // Release the previous binding before installing the new one so switching
                    // between RegisterHotKey and WH_KEYBOARD_LL (or same chord) cannot collide.
                    active_binding = None;
                    match install_binding(window.hwnd.raw(), &cmd.chord, events_tx) {
                        Ok((new_binding, new_kind)) => {
                            active_binding = Some(new_binding);
                            active_chord = cmd.chord;
                            *active_backend.lock() = new_kind;
                            let _ = cmd.reply.send(Ok(new_kind));
                        }
                        Err(err) => {
                            if let Ok((rollback_binding, rollback_kind)) =
                                install_binding(window.hwnd.raw(), &active_chord, events_tx)
                            {
                                active_binding = Some(rollback_binding);
                                *active_backend.lock() = rollback_kind;
                            }
                            let _ = cmd.reply.send(Err(err));
                        }
                    }
                }
                continue;
            }
            // SAFETY: Win32 just initialized `message` for this thread.
            unsafe {
                let _ = TranslateMessage(&raw const message);
                DispatchMessageW(&raw const message);
            }
        }
    }
    drop(active_binding);
}

fn install_ll_hook(
    target: RawKeyChord,
    action: HookAction,
) -> Result<(HookRegistration, OwnedHhook), PlatformError> {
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
            target,
            held: MODIFIER_KEYS.map(|key| key_down(u32::from(key.0))),
            target_down: key_down(target.vk),
            target_consumed: false,
        },
        action,
    });
    Ok((registration, hook))
}

fn run_legacy_message_loop(stop: &OwnedHandle) {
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
    let action = {
        let mut lock = state.lock();
        let Some(hook) = lock.as_mut() else {
            return false;
        };
        match hook.shortcut.event(key, down) {
            KeyDisposition::Forward => return false,
            KeyDisposition::Consume => return true,
            KeyDisposition::Candidate => hook.action.clone(),
        }
    };

    // Capture foreground window immediately before cancelling Start Menu / emitting event.
    // SAFETY: GetForegroundWindow takes no parameters.
    let target = WindowTarget::from_hwnd(unsafe { GetForegroundWindow() });

    if !cancel_start_menu() {
        return false;
    }
    let delivered = match action {
        HookAction::LegacyToggle(tx) => tx.send(()).is_ok(),
        HookAction::ManagedEvent(tx) => tx.send(HotkeyEvent { target }).is_ok(),
    };
    if !delivered {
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

    #[test]
    fn test_backend_selection_uses_ll_hook_only_for_win_modifier() {
        let v = HotkeyKey::parse("V").expect("valid key");
        let win_v = HotkeyChord::new(vec![HotkeyModifier::Win], v.clone()).expect("valid chord");
        let alt_v = HotkeyChord::new(vec![HotkeyModifier::Alt], v.clone()).expect("valid chord");
        let ctrl_shift_v = HotkeyChord::new(vec![HotkeyModifier::Ctrl, HotkeyModifier::Shift], v)
            .expect("valid chord");

        assert_eq!(select_backend(&win_v), HotkeyBackendKind::LowLevelHook);
        assert_eq!(select_backend(&alt_v), HotkeyBackendKind::RegisterHotKey);
        assert_eq!(
            select_backend(&ctrl_shift_v),
            HotkeyBackendKind::RegisterHotKey
        );
    }

    #[test]
    fn test_hotkey_key_mapping_covers_letters_digits_fkeys_and_named_keys() {
        assert_eq!(
            hotkey_key_to_vk(&HotkeyKey::parse("V").expect("V")).expect("vk"),
            VK_V
        );
        assert_eq!(
            hotkey_key_to_vk(&HotkeyKey::parse("0").expect("0")).expect("vk"),
            VIRTUAL_KEY(0x30)
        );
        assert_eq!(
            hotkey_key_to_vk(&HotkeyKey::parse("F1").expect("F1")).expect("vk"),
            VIRTUAL_KEY(0x70)
        );
        assert_eq!(
            hotkey_key_to_vk(&HotkeyKey::parse("F24").expect("F24")).expect("vk"),
            VIRTUAL_KEY(0x87)
        );
        for name in [
            "Space",
            "Tab",
            "Enter",
            "Escape",
            "Backspace",
            "Delete",
            "Insert",
            "Home",
            "End",
            "PageUp",
            "PageDown",
            "Up",
            "Down",
            "Left",
            "Right",
        ] {
            let key = HotkeyKey::parse(name).expect("valid named key");
            assert!(hotkey_key_to_vk(&key).is_ok(), "key {name} must map");
        }
        assert_eq!(
            hotkey_modifiers_to_win32(&[HotkeyModifier::Ctrl, HotkeyModifier::Shift]),
            MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT
        );
    }

    #[test]
    fn test_hotkey_manager_registers_rebinds_and_stops_cleanly() {
        let initial = HotkeyChord::new(
            vec![
                HotkeyModifier::Ctrl,
                HotkeyModifier::Alt,
                HotkeyModifier::Shift,
            ],
            HotkeyKey::parse("F24").expect("F24"),
        )
        .expect("valid chord");
        let rebound = HotkeyChord::new(
            vec![
                HotkeyModifier::Ctrl,
                HotkeyModifier::Alt,
                HotkeyModifier::Shift,
            ],
            HotkeyKey::parse("F23").expect("F23"),
        )
        .expect("valid chord");

        let manager = WinHotkeyManager::start(&initial).expect("start RegisterHotKey manager");
        assert_eq!(manager.active_backend(), HotkeyBackendKind::RegisterHotKey);
        let new_backend = manager.rebind(&rebound).expect("rebind hotkey");
        assert_eq!(new_backend, HotkeyBackendKind::RegisterHotKey);
        assert_eq!(manager.active_backend(), HotkeyBackendKind::RegisterHotKey);
        assert!(manager.events().try_recv().is_err());
        drop(manager);
    }
}
