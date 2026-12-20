// Window styles, DWM backdrop/theme, multi-monitor DPI positioning, and WM_SETTINGCHANGE FFI.
#![allow(unsafe_code)]

use std::{
    marker::PhantomData,
    panic::catch_unwind,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
};

use crossbeam_channel::{Receiver, Sender, bounded};
use raw_window_handle::{RawWindowHandle, WindowHandle};
use raymob_core::{
    config::{AppearanceConfig, BackdropMode, ThemeMode},
    ports::WindowController as WindowControllerPort,
};
use windows::{
    Win32::{
        Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT,
            POINT, SetLastError, WAIT_EVENT, WPARAM,
        },
        Graphics::{
            Dwm::{
                DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
                DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
                DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
            },
            Gdi::{
                GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
                MonitorFromWindow,
            },
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            Registry::{
                HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, REG_DWORD, REG_VALUE_TYPE, RegOpenKeyExW,
                RegQueryValueExW,
            },
            Threading::{GetCurrentThreadId, INFINITE},
        },
        UI::{
            Controls::MARGINS,
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
            Input::KeyboardAndMouse::{GetFocus, SetFocus},
            Shell::SetCurrentProcessExplicitAppUserModelID,
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DispatchMessageW, GWL_EXSTYLE, GWLP_USERDATA,
                GetCursorPos, GetForegroundWindow, GetWindowLongPtrW, GetWindowLongW,
                GetWindowThreadProcessId, IsWindow, IsWindowVisible, MB_ICONERROR, MB_OK, MSG,
                MWMO_INPUTAVAILABLE, MessageBoxW, MsgWaitForMultipleObjectsEx, PM_REMOVE,
                PeekMessageW, QS_ALLINPUT, SW_HIDE, SW_SHOW, SWP_FRAMECHANGED, SWP_NOACTIVATE,
                SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetForegroundWindow, SetWindowLongPtrW,
                SetWindowLongW, SetWindowPos, ShowWindow, TranslateMessage, WINDOW_STYLE, WM_QUIT,
                WM_SETTINGCHANGE, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
            },
        },
    },
    core::{BOOL, Error, HSTRING, w},
};

use super::{
    PlatformError, WindowTarget,
    raii::{OwnedHandle, OwnedHkey, OwnedHwnd, OwnedWindowClass},
};

/// Default logical size (in 96-DPI logical pixels) for the `RayMOB` popup window.
pub const DEFAULT_POPUP_LOGICAL_SIZE: (i32, i32) = (820, 540);

const PERSONALIZE_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
const DWM_ATTRIBUTE_SIZE: u32 = 4;

static THEME_CLASS_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Axis-aligned rectangle in physical screen coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    #[must_use]
    pub const fn width(self) -> i32 {
        self.right.saturating_sub(self.left)
    }

    #[must_use]
    pub const fn height(self) -> i32 {
        self.bottom.saturating_sub(self.top)
    }
}

/// Computes a physical screen rectangle centered inside `work_area`, scaling `logical_size` by
/// `dpi / 96` and clamping each dimension to at most 90% of `work_area` so it never overflows
/// into the taskbar or off-screen bounds.
#[must_use]
pub fn compute_centered_rect(work_area: Rect, dpi: u32, logical_size: (i32, i32)) -> Rect {
    compute_centered_rect_xy(work_area, dpi, dpi, logical_size)
}

fn compute_centered_rect_xy(
    work_area: Rect,
    dpi_x: u32,
    dpi_y: u32,
    logical_size: (i32, i32),
) -> Rect {
    let work_w = work_area.width().max(1);
    let work_h = work_area.height().max(1);
    let eff_dpi_x = if dpi_x == 0 { 96 } else { dpi_x };
    let eff_dpi_y = if dpi_y == 0 { 96 } else { dpi_y };

    let width = scaled_clamped_dim(logical_size.0, eff_dpi_x, work_w);
    let height = scaled_clamped_dim(logical_size.1, eff_dpi_y, work_h);

    let left = work_area.left.saturating_add((work_w - width) / 2);
    let top = work_area.top.saturating_add((work_h - height) / 2);
    Rect {
        left,
        top,
        right: left.saturating_add(width),
        bottom: top.saturating_add(height),
    }
}

fn scaled_clamped_dim(logical: i32, dpi: u32, work_dim: i32) -> i32 {
    let physical = (i64::from(logical.max(1)) * i64::from(dpi) + 48) / 96;
    let limit = (i64::from(work_dim) * 9) / 10;
    let max_allowed = limit.max(1).min(i64::from(work_dim));
    i32::try_from(physical.clamp(1, max_allowed)).unwrap_or(1)
}

/// Sets the Windows shell identity before the application creates its windows.
///
/// # Errors
/// Returns the Win32 error if the shell rejects the application ID.
pub fn initialize_app() -> Result<(), PlatformError> {
    // SAFETY: The ID is a null-terminated static wide string.
    unsafe { SetCurrentProcessExplicitAppUserModelID(w!("MOB.RayMOB")) }?;
    Ok(())
}

/// Displays an error even when the Windows GUI application has no console.
pub fn show_error(message: &str) {
    let message = HSTRING::from(message);
    // SAFETY: Both strings are null-terminated and valid until the call returns.
    unsafe { MessageBoxW(None, &message, w!("RayMOB"), MB_OK | MB_ICONERROR) };
}

fn apply_tool_window_style(hwnd: HWND) -> Result<(), PlatformError> {
    // SAFETY: The HWND is live on this UI thread. Zero can be a valid previous style.
    unsafe {
        SetLastError(ERROR_SUCCESS);
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        if style == 0 && GetLastError() != ERROR_SUCCESS {
            return Err(Error::from_win32().into());
        }
        let style =
            (u32::from_ne_bytes(style.to_ne_bytes()) | WS_EX_TOOLWINDOW.0) & !WS_EX_APPWINDOW.0;
        SetLastError(ERROR_SUCCESS);
        if SetWindowLongW(hwnd, GWL_EXSTYLE, i32::from_ne_bytes(style.to_ne_bytes())) == 0
            && GetLastError() != ERROR_SUCCESS
        {
            return Err(Error::from_win32().into());
        }
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOSIZE | SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        )?;
    }
    Ok(())
}

/// Phase 1 non-owning, UI-thread-only reference to a window managed by the caller.
#[derive(Clone, Copy)]
pub struct WindowController {
    hwnd: HWND,
}

impl WindowController {
    /// # Errors
    /// Returns an error if the handle does not name a Win32 window on this thread.
    pub fn new(handle: WindowHandle<'_>) -> Result<Self, PlatformError> {
        let RawWindowHandle::Win32(raw) = handle.as_raw() else {
            return Err(PlatformError::InvalidWindowHandle);
        };
        let controller = Self {
            hwnd: HWND(raw.hwnd.get() as *mut _),
        };
        controller.live_hwnd()?;
        Ok(controller)
    }

    fn live_hwnd(self) -> Result<HWND, PlatformError> {
        // SAFETY: Win32 validates the window value, and no process ID output is requested.
        if unsafe { GetWindowThreadProcessId(self.hwnd, None) == GetCurrentThreadId() } {
            Ok(self.hwnd)
        } else {
            Err(PlatformError::InvalidWindowHandle)
        }
    }

    /// Configures the initially hidden window and returns whether Mica was enabled.
    ///
    /// # Errors
    /// Returns an error if the taskbar/window style could not be applied.
    pub fn configure(&self) -> Result<bool, PlatformError> {
        let hwnd = self.live_hwnd()?;
        apply_tool_window_style(hwnd)?;

        let dark = BOOL(1);
        let corners = DWMWCP_ROUND;
        let backdrop = DWMSBT_MAINWINDOW;
        let margins = MARGINS {
            cxLeftWidth: -1,
            ..Default::default()
        };
        // SAFETY: The HWND is live and all attributes point to their documented 4-byte types.
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&raw const dark).cast(),
                DWM_ATTRIBUTE_SIZE,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&raw const corners).cast(),
                DWM_ATTRIBUTE_SIZE,
            );
            Ok(
                DwmExtendFrameIntoClientArea(hwnd, &raw const margins).is_ok()
                    && DwmSetWindowAttribute(
                        hwnd,
                        DWMWA_SYSTEMBACKDROP_TYPE,
                        (&raw const backdrop).cast(),
                        DWM_ATTRIBUTE_SIZE,
                    )
                    .is_ok(),
            )
        }
    }

    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.live_hwnd().is_ok_and(|hwnd| {
            // SAFETY: Win32 has just validated the HWND on this thread.
            unsafe { IsWindowVisible(hwnd) }.as_bool()
        })
    }

    /// Centers on the foreground window's monitor, falling back to the pointer monitor.
    ///
    /// # Errors
    /// Returns an error if Windows cannot position the window or refuses keyboard focus.
    pub fn show_centered(&self, width: i32, height: i32) -> Result<(), PlatformError> {
        let hwnd = self.live_hwnd()?;
        // SAFETY: GetForegroundWindow takes no parameters.
        let foreground = unsafe { GetForegroundWindow() };
        let target = (!foreground.0.is_null() && foreground != hwnd)
            .then(|| WindowTarget::from_hwnd(foreground))
            .flatten();
        let (work_area, dpi_x, dpi_y) = query_target_monitor(hwnd, target.as_ref())?;
        let rect = compute_centered_rect_xy(work_area, dpi_x, dpi_y, (width, height));

        // SAFETY: The HWND is live on this thread and the dimensions fit the selected work area.
        let focused = unsafe {
            SetWindowPos(
                hwnd,
                None,
                rect.left,
                rect.top,
                rect.width(),
                rect.height(),
                SWP_NOACTIVATE | SWP_NOZORDER,
            )?;
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            if GetForegroundWindow() == hwnd {
                let _ = SetFocus(Some(hwnd));
            }
            GetForegroundWindow() == hwnd && GetFocus() == hwnd
        };
        confirm_foreground(focused, || self.hide())
    }

    pub fn hide(&self) {
        if let Ok(hwnd) = self.live_hwnd() {
            // SAFETY: Win32 has just validated the HWND on this thread.
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
    }
}

fn query_target_monitor(
    self_hwnd: HWND,
    target: Option<&WindowTarget>,
) -> Result<(Rect, u32, u32), PlatformError> {
    const _: () = assert!(size_of::<MONITORINFO>() == 40);
    let mut info = MONITORINFO {
        cbSize: 40,
        ..Default::default()
    };
    let (mut dpi_x, mut dpi_y) = (96u32, 96u32);

    // SAFETY: Output structures are initialized and monitor handles are borrowed from Windows.
    unsafe {
        let monitor = if let Some(target_hwnd) = target
            .map(|t| t.as_hwnd())
            .filter(|&h| h != self_hwnd && IsWindow(Some(h)).as_bool())
        {
            MonitorFromWindow(target_hwnd, MONITOR_DEFAULTTONEAREST)
        } else {
            let mut cursor = POINT::default();
            if GetCursorPos(&raw mut cursor).is_ok() {
                MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST)
            } else {
                MonitorFromWindow(self_hwnd, MONITOR_DEFAULTTONEAREST)
            }
        };
        GetMonitorInfoW(monitor, &raw mut info).ok()?;
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &raw mut dpi_x, &raw mut dpi_y);
    }

    let area = Rect {
        left: info.rcWork.left,
        top: info.rcWork.top,
        right: info.rcWork.right,
        bottom: info.rcWork.bottom,
    };
    Ok((area, dpi_x, dpi_y))
}

fn confirm_foreground(focused: bool, hide: impl FnOnce()) -> Result<(), PlatformError> {
    if focused {
        Ok(())
    } else {
        hide();
        Err(PlatformError::ForegroundDenied)
    }
}

fn read_hkcu_personalize_dword(value_name: &HSTRING) -> Result<Option<u32>, PlatformError> {
    let subkey = HSTRING::from(PERSONALIZE_SUBKEY);
    let mut raw_key = HKEY::default();
    // SAFETY: `subkey` is valid UTF-16 and `raw_key` is valid output storage.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &subkey,
            Some(0),
            KEY_QUERY_VALUE,
            &raw mut raw_key,
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    status.ok()?;
    let Some(key) = OwnedHkey::new(raw_key) else {
        return Ok(None);
    };

    let mut value_type = REG_VALUE_TYPE::default();
    let mut data = [0u8; 4];
    let mut data_len = 4u32;
    // SAFETY: `key` is open with KEY_QUERY_VALUE and `data` has 4 writable bytes for REG_DWORD.
    let status = unsafe {
        RegQueryValueExW(
            key.raw(),
            value_name,
            None,
            Some(&raw mut value_type),
            Some(data.as_mut_ptr()),
            Some(&raw mut data_len),
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    status.ok()?;
    if value_type != REG_DWORD || data_len < 4 {
        return Ok(None);
    }
    Ok(Some(u32::from_le_bytes(data)))
}

/// Reads `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\AppsUseLightTheme`.
/// Returns `true` for dark mode (`0` or missing key/value) and `false` for light mode.
pub(crate) fn read_system_is_dark() -> Result<bool, PlatformError> {
    match read_hkcu_personalize_dword(&HSTRING::from("AppsUseLightTheme"))? {
        Some(0) | None => Ok(true),
        Some(_) => Ok(false),
    }
}

fn read_system_transparency_enabled() -> Result<bool, PlatformError> {
    match read_hkcu_personalize_dword(&HSTRING::from("EnableTransparency"))? {
        Some(0) => Ok(false),
        Some(_) | None => Ok(true),
    }
}

/// Thread-safe overlay focus-loss guard blocking `WA_INACTIVE` auto-hide while an in-app modal or
/// popover (such as the Settings overlay or Clear History confirmation) is open.
#[derive(Default)]
pub(crate) struct OverlayGuard(AtomicBool);

impl OverlayGuard {
    pub(crate) fn set_open(&self, open: bool) {
        self.0.store(open, Ordering::Release);
    }

    pub(crate) fn should_hide_on_deactivate(&self) -> bool {
        !self.0.load(Ordering::Acquire)
    }
}

struct ThemeWatcherState {
    last_is_dark: AtomicBool,
    changes_tx: Sender<bool>,
}

struct ThemeUserDataGuard<'a>(HWND, PhantomData<&'a ThemeWatcherState>);

impl Drop for ThemeUserDataGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: Clears GWLP_USERDATA on the window's owning thread before state or HWND drops.
        let _ = unsafe { SetWindowLongPtrW(self.0, GWLP_USERDATA, 0) };
    }
}

struct ThemeWindowResources<'a> {
    // Drop order: clear GWLP_USERDATA first (`dropck` enforces `'a`), then DestroyWindow, then UnregisterClassW.
    _user_data: ThemeUserDataGuard<'a>,
    _hwnd: OwnedHwnd,
    _class: OwnedWindowClass,
}

struct ThemeWatcher {
    stop: Arc<OwnedHandle>,
    worker: Option<JoinHandle<()>>,
    changes_rx: Receiver<bool>,
}

impl ThemeWatcher {
    fn start() -> Result<Self, PlatformError> {
        let stop = Arc::new(OwnedHandle::event()?);
        let worker_stop = Arc::clone(&stop);
        let (changes_tx, changes_rx) = bounded(16);
        let (ready_tx, ready_rx) = bounded(1);
        let initial_dark = read_system_is_dark().unwrap_or(true);

        let worker = thread::Builder::new()
            .name("raymob-theme-watcher".into())
            .spawn(move || {
                run_theme_watcher_thread(initial_dark, changes_tx, &worker_stop, &ready_tx);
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

fn run_theme_watcher_thread(
    initial_dark: bool,
    changes_tx: Sender<bool>,
    stop: &OwnedHandle,
    ready_tx: &Sender<Result<(), PlatformError>>,
) {
    let state = Box::new(ThemeWatcherState {
        last_is_dark: AtomicBool::new(initial_dark),
        changes_tx,
    });

    let _resources = match create_theme_listener_window(&state) {
        Ok(resources) => {
            if ready_tx.send(Ok(())).is_err() {
                return;
            }
            resources
        }
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    let handles = [stop.raw()];
    let mut msg = MSG::default();
    loop {
        // SAFETY: `handles` points to the live shutdown event for the duration of the wait.
        let ready = unsafe {
            MsgWaitForMultipleObjectsEx(Some(&handles), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if ready != WAIT_EVENT(1) {
            return;
        }
        // SAFETY: `msg` is valid output storage and no HWND filter is applied.
        while unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                return;
            }
            // SAFETY: Win32 just populated `msg` for this thread's message queue.
            unsafe {
                let _ = TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }
        }
    }
}

fn create_theme_listener_window(
    state: &ThemeWatcherState,
) -> Result<ThemeWindowResources<'_>, PlatformError> {
    // SAFETY: Passing None returns the HMODULE of the current executable, valid until process exit.
    let module = unsafe { GetModuleHandleW(None) }?;
    let instance = HINSTANCE(module.0);

    let seq = THEME_CLASS_COUNTER.fetch_add(1, Ordering::Relaxed);
    let class_name = HSTRING::from(format!("RayMOB.ThemeWatcher.{}.{seq}", std::process::id()));
    let owned_class = OwnedWindowClass::register(class_name, instance, Some(theme_wnd_proc))?;

    // Note: Windows does NOT deliver HWND_BROADCAST messages (including WM_SETTINGCHANGE) to
    // HWND_MESSAGE windows. We create an unshown 0x0 top-level tool window (parent = None) so
    // it remains completely hidden while still receiving broadcast WM_SETTINGCHANGE events.
    // SAFETY: Creates a hidden top-level window with the class just registered on this thread.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            owned_class.class_name(),
            w!("RayMOB.ThemeWatcher"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(owned_class.instance()),
            None,
        )
    }?;
    let owned_hwnd = OwnedHwnd::new(hwnd).ok_or(PlatformError::InvalidWindowHandle)?;

    // SAFETY: Clears thread error before SetWindowLongPtrW.
    unsafe { SetLastError(ERROR_SUCCESS) };
    let state_ptr = std::ptr::from_ref(state) as isize;
    // SAFETY: `owned_hwnd` is live on this thread; `ThemeUserDataGuard` clears GWLP_USERDATA before drop.
    let prev = unsafe { SetWindowLongPtrW(owned_hwnd.raw(), GWLP_USERDATA, state_ptr) };
    // SAFETY: Reads the Win32 error status recorded by SetWindowLongPtrW.
    if prev == 0 && unsafe { GetLastError() } != ERROR_SUCCESS {
        return Err(Error::from_win32().into());
    }
    let user_data = ThemeUserDataGuard(owned_hwnd.raw(), PhantomData);

    Ok(ThemeWindowResources {
        _user_data: user_data,
        _hwnd: owned_hwnd,
        _class: owned_class,
    })
}

fn lparam_is_immersive_color_set(lparam: LPARAM) -> bool {
    if lparam.0 == 0 {
        return true;
    }
    let ptr = lparam.0 as *const u16;
    let mut units = [0u16; 32];
    let mut len = 0usize;
    while len < units.len() {
        // SAFETY: For WM_SETTINGCHANGE with non-null LPARAM, Win32 guarantees `ptr` points to a
        // NUL-terminated UTF-16 setting name string for the duration of the WndProc call.
        let unit = unsafe { *ptr.add(len) };
        if unit == 0 {
            break;
        }
        units[len] = unit;
        len += 1;
    }
    String::from_utf16_lossy(&units[..len]).eq_ignore_ascii_case("ImmersiveColorSet")
}

unsafe extern "system" fn theme_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let _ = catch_unwind(|| {
        if msg != WM_SETTINGCHANGE || !lparam_is_immersive_color_set(lparam) {
            return;
        }
        // SAFETY: `hwnd` is a live window owned by this thread.
        let raw_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const ThemeWatcherState;
        // SAFETY: GWLP_USERDATA is either null or points to `ThemeWatcherState` owned by
        // `run_theme_watcher_thread`; `ThemeUserDataGuard<'a>` clears it before drop.
        let Some(state) = (unsafe { raw_ptr.as_ref() }) else {
            return;
        };
        if let Ok(is_dark) = read_system_is_dark() {
            let prev = state.last_is_dark.swap(is_dark, Ordering::AcqRel);
            if prev != is_dark {
                let _ = state.changes_tx.try_send(is_dark);
            }
        }
    });
    // SAFETY: Always forward WM_SETTINGCHANGE and other messages to DefWindowProcW.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Full Task 6 multi-monitor, DPI-aware, DWM backdrop and system-theme [`WindowControllerPort`]
/// implementation for the `RayMOB` popup window.
pub struct WinWindowController {
    hwnd: HWND,
    logical_size: (i32, i32),
    backdrop_active: AtomicBool,
    overlay_guard: OverlayGuard,
    theme_watcher: ThemeWatcher,
}

impl WinWindowController {
    /// Creates a controller with [`DEFAULT_POPUP_LOGICAL_SIZE`] (`820x540`).
    ///
    /// # Errors
    /// Returns an error if `handle` is not a Win32 window on this thread, tool-window styling
    /// fails, or the theme watcher thread cannot start.
    pub fn new(handle: WindowHandle<'_>) -> Result<Self, PlatformError> {
        Self::with_logical_size(handle, DEFAULT_POPUP_LOGICAL_SIZE)
    }

    /// Creates a controller with a custom logical popup size (in 96-DPI logical pixels).
    ///
    /// # Errors
    /// Returns an error if `handle` is not a Win32 window on this thread, tool-window styling
    /// fails, or the theme watcher thread cannot start.
    pub fn with_logical_size(
        handle: WindowHandle<'_>,
        logical_size: (i32, i32),
    ) -> Result<Self, PlatformError> {
        let RawWindowHandle::Win32(raw) = handle.as_raw() else {
            return Err(PlatformError::InvalidWindowHandle);
        };
        let hwnd = HWND(raw.hwnd.get() as *mut _);
        // SAFETY: Win32 validates the window value and no process ID output is requested.
        if unsafe { GetWindowThreadProcessId(hwnd, None) != GetCurrentThreadId() } {
            return Err(PlatformError::InvalidWindowHandle);
        }
        apply_tool_window_style(hwnd)?;
        let theme_watcher = ThemeWatcher::start()?;
        Ok(Self {
            hwnd,
            logical_size,
            backdrop_active: AtomicBool::new(false),
            overlay_guard: OverlayGuard::default(),
            theme_watcher,
        })
    }

    fn live_hwnd(&self) -> Result<HWND, PlatformError> {
        // SAFETY: Win32 validates the window value, and no process ID output is requested.
        if unsafe { GetWindowThreadProcessId(self.hwnd, None) == GetCurrentThreadId() } {
            Ok(self.hwnd)
        } else {
            Err(PlatformError::InvalidWindowHandle)
        }
    }

    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.live_hwnd().is_ok_and(|hwnd| {
            // SAFETY: Win32 has just validated the HWND on this thread.
            unsafe { IsWindowVisible(hwnd) }.as_bool()
        })
    }

    /// Returns whether DWM Mica/Acrylic backdrop is currently active (used by GPUI to choose
    /// transparent vs solid window background alpha).
    #[must_use]
    pub fn backdrop_active(&self) -> bool {
        self.backdrop_active.load(Ordering::Acquire)
    }

    /// Marks an in-app overlay (Settings / confirmation modal) as open or closed to guard
    /// against `WA_INACTIVE` auto-hide.
    pub fn set_overlay_open(&self, open: bool) {
        self.overlay_guard.set_open(open);
    }

    /// Returns `true` if `WA_INACTIVE` focus loss should auto-hide the popup window.
    #[must_use]
    pub fn should_hide_on_deactivate(&self) -> bool {
        self.overlay_guard.should_hide_on_deactivate()
    }

    /// Applies DWM dark/light frame, rounded corners, and system backdrop according to
    /// `appearance`, falling back gracefully to solid if DWM backdrop or Windows transparency
    /// is unavailable. Returns whether a translucent DWM backdrop is active.
    ///
    /// # Errors
    /// Returns [`PlatformError::InvalidWindowHandle`] if the window is no longer valid on this thread.
    pub fn apply_theme_and_backdrop(
        &self,
        appearance: AppearanceConfig,
    ) -> Result<bool, PlatformError> {
        let hwnd = self.live_hwnd()?;
        let is_dark = match appearance.theme {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::System => read_system_is_dark().unwrap_or(true),
        };
        let dark_attr = BOOL::from(is_dark);
        let corners = DWMWCP_ROUND;

        // SAFETY: `hwnd` is live on this thread and each DWM attribute points to a 4-byte value.
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&raw const dark_attr).cast(),
                DWM_ATTRIBUTE_SIZE,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&raw const corners).cast(),
                DWM_ATTRIBUTE_SIZE,
            );
        }

        let transparency_enabled = read_system_transparency_enabled().unwrap_or(true);
        let desired_backdrop = if transparency_enabled {
            match appearance.backdrop {
                BackdropMode::Mica => Some(DWMSBT_MAINWINDOW),
                BackdropMode::Acrylic => Some(DWMSBT_TRANSIENTWINDOW),
                BackdropMode::Solid => None,
            }
        } else {
            None
        };

        let active = if let Some(backdrop) = desired_backdrop {
            let margins = MARGINS {
                cxLeftWidth: -1,
                ..Default::default()
            };
            // SAFETY: `hwnd` is live on this thread; fallback resets backdrop to DWMSBT_NONE.
            let ok = unsafe {
                DwmExtendFrameIntoClientArea(hwnd, &raw const margins).is_ok()
                    && DwmSetWindowAttribute(
                        hwnd,
                        DWMWA_SYSTEMBACKDROP_TYPE,
                        (&raw const backdrop).cast(),
                        DWM_ATTRIBUTE_SIZE,
                    )
                    .is_ok()
            };
            if !ok {
                reset_solid_backdrop(hwnd);
            }
            ok
        } else {
            reset_solid_backdrop(hwnd);
            false
        };

        self.backdrop_active.store(active, Ordering::Release);
        Ok(active)
    }
}

fn reset_solid_backdrop(hwnd: HWND) {
    let none_backdrop = DWMSBT_NONE;
    let zero_margins = MARGINS::default();
    // SAFETY: `hwnd` is live on this thread; restoring solid frame ignores unsupported DWM codes.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&raw const none_backdrop).cast(),
            DWM_ATTRIBUTE_SIZE,
        );
        let _ = DwmExtendFrameIntoClientArea(hwnd, &raw const zero_margins);
    }
}

impl WindowControllerPort for WinWindowController {
    type Error = PlatformError;
    type Target = WindowTarget;

    fn capture_target(&self) -> Option<Self::Target> {
        // SAFETY: GetForegroundWindow takes no parameters.
        let fg = unsafe { GetForegroundWindow() };
        if fg.0.is_null() || fg == self.hwnd {
            return None;
        }
        WindowTarget::from_hwnd(fg)
    }

    fn show(&self, target: Option<&Self::Target>) -> Result<(), Self::Error> {
        let hwnd = self.live_hwnd()?;
        let (work_area, dpi_x, dpi_y) = query_target_monitor(hwnd, target)?;
        let rect = compute_centered_rect_xy(work_area, dpi_x, dpi_y, self.logical_size);

        // SAFETY: `hwnd` is live on this thread and `rect` is clamped strictly inside `work_area`.
        let focused = unsafe {
            SetWindowPos(
                hwnd,
                None,
                rect.left,
                rect.top,
                rect.width(),
                rect.height(),
                SWP_NOACTIVATE | SWP_NOZORDER,
            )?;
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            if GetForegroundWindow() == hwnd {
                let _ = SetFocus(Some(hwnd));
            }
            GetForegroundWindow() == hwnd && GetFocus() == hwnd
        };
        confirm_foreground(focused, || {
            let _ = self.hide();
        })
    }

    fn hide(&self) -> Result<(), Self::Error> {
        let hwnd = self.live_hwnd()?;
        // SAFETY: `hwnd` has just been validated on this thread.
        let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        Ok(())
    }

    fn apply_appearance(&self, appearance: AppearanceConfig) -> Result<(), Self::Error> {
        self.apply_theme_and_backdrop(appearance).map(|_| ())
    }

    fn system_is_dark(&self) -> Result<bool, Self::Error> {
        read_system_is_dark()
    }

    fn system_theme_changes(&self) -> &Receiver<bool> {
        &self.theme_watcher.changes_rx
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denied_foreground_hides_the_popup_and_returns_an_error() {
        let mut hidden = false;
        let result = confirm_foreground(false, || hidden = true);
        assert!(matches!(result, Err(PlatformError::ForegroundDenied)));
        assert!(hidden);
    }

    #[test]
    fn confirmed_foreground_keeps_the_popup_open() {
        let mut hidden = false;
        assert!(confirm_foreground(true, || hidden = true).is_ok());
        assert!(!hidden);
    }

    #[test]
    fn test_compute_centered_rect_clamps_within_mixed_dpi_work_area() {
        // 1920x1080 at 150% DPI (144): logical 820x540 -> physical 1230x810, centered.
        let fhd = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let rect = compute_centered_rect(fhd, 144, (820, 540));
        assert_eq!(rect.width(), 1230);
        assert_eq!(rect.height(), 810);
        assert_eq!(rect.left, (1920 - 1230) / 2);
        assert_eq!(rect.top, (1080 - 810) / 2);
        assert!(rect.left >= fhd.left && rect.right <= fhd.right);
        assert!(rect.top >= fhd.top && rect.bottom <= fhd.bottom);

        // 1366x768 with taskbar (rcWork = 1366x728) at 100% and 150% DPI:
        let small = Rect {
            left: 0,
            top: 0,
            right: 1366,
            bottom: 728,
        };
        let at_100 = compute_centered_rect(small, 96, (820, 540));
        assert_eq!(at_100.width(), 820);
        assert_eq!(at_100.height(), 540);
        assert!(at_100.left >= small.left && at_100.right <= small.right);
        assert!(at_100.top >= small.top && at_100.bottom <= small.bottom);

        let at_150 = compute_centered_rect(small, 144, (820, 540));
        assert!(at_150.width() <= small.width() * 9 / 10);
        assert!(at_150.height() <= small.height() * 9 / 10);
        assert!(at_150.left >= small.left && at_150.right <= small.right);
        assert!(at_150.top >= small.top && at_150.bottom <= small.bottom);

        // Negative-origin secondary monitor (left of primary) at 125% DPI:
        let left_monitor = Rect {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1040,
        };
        let on_left = compute_centered_rect(left_monitor, 120, (820, 540));
        assert_eq!(on_left.width(), 1025);
        assert_eq!(on_left.height(), 675);
        assert!(on_left.left >= left_monitor.left && on_left.right <= left_monitor.right);
        assert!(on_left.top >= left_monitor.top && on_left.bottom <= left_monitor.bottom);
    }

    #[test]
    fn test_overlay_guard_blocks_auto_hide_when_overlay_open() {
        let guard = OverlayGuard::default();
        assert!(guard.should_hide_on_deactivate());
        guard.set_open(true);
        assert!(!guard.should_hide_on_deactivate());
        guard.set_open(false);
        assert!(guard.should_hide_on_deactivate());
    }

    #[test]
    fn test_system_is_dark_reads_registry_without_error() {
        let result = read_system_is_dark();
        assert!(
            result.is_ok(),
            "reading Windows theme registry should succeed: {result:?}"
        );
    }

    #[test]
    fn test_theme_watcher_starts_and_stops_cleanly() {
        let watcher = ThemeWatcher::start().expect("theme watcher starts");
        assert!(watcher.changes_rx.try_recv().is_err());
        drop(watcher);
    }
}
