// Win32 clipboard writing, UIPI elevation check, and synthetic Ctrl+V paste engine.
#![allow(unsafe_code)]

use std::{
    os::windows::ffi::OsStrExt,
    path::PathBuf,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
use snapmob_core::{
    domain::RgbaImage,
    ports::{PasteContent, PasteEngine, PasteOutcome},
};
use windows::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, HANDLE},
    Graphics::Gdi::BI_RGB,
    Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
    System::{
        DataExchange::{EmptyClipboard, GetClipboardSequenceNumber},
        Threading::{
            GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
            KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MapVirtualKeyW, SendInput, VIRTUAL_KEY, VK_CONTROL,
            VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN,
            VK_V,
        },
        Shell::DROPFILES,
        WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId, IsWindow, SetForegroundWindow,
        },
    },
};

use super::{
    PlatformError, WindowTarget,
    clipboard::{
        CF_DIB, CF_HDROP, CF_UNICODETEXT, SelfWriteSuppressor, open_clipboard_with_retry,
        register_clipboard_format,
    },
    raii::{OwnedGlobalMem, OwnedHandle},
};

const FOCUS_TIMEOUT: Duration = Duration::from_millis(120);
const MODIFIER_RELEASE_TIMEOUT: Duration = Duration::from_millis(250);
const POLL_INTERVAL: Duration = Duration::from_millis(10);

const MODIFIER_VKS: [VIRTUAL_KEY; 8] = [
    VK_LWIN,
    VK_RWIN,
    VK_LCONTROL,
    VK_RCONTROL,
    VK_LMENU,
    VK_RMENU,
    VK_LSHIFT,
    VK_RSHIFT,
];

/// Win32 [`PasteEngine`] handling self-write suppression, UIPI elevation detection,
/// target window liveness validation, modifier release polling, and `SendInput` `Ctrl+V`.
pub struct WinPasteEngine {
    suppressor: Arc<SelfWriteSuppressor>,
}

impl WinPasteEngine {
    #[must_use]
    pub fn new(suppressor: Arc<SelfWriteSuppressor>) -> Self {
        Self { suppressor }
    }
}

pub(crate) fn format_file_paths_crlf(paths: &[PathBuf]) -> Result<String, PlatformError> {
    if paths.is_empty() {
        return Err(PlatformError::InvalidArgument(
            "file paste requires at least one path",
        ));
    }
    let mut parts = Vec::with_capacity(paths.len());
    for path in paths {
        let raw = path.as_os_str();
        if raw.is_empty() || raw.encode_wide().any(|unit| unit == 0) {
            return Err(PlatformError::InvalidArgument(
                "file path must be non-empty without NUL characters",
            ));
        }
        parts.push(path.to_string_lossy().into_owned());
    }
    Ok(parts.join("\r\n"))
}

fn encode_utf16_nul(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity((text.len() + 1) * 2);
    for unit in text.encode_utf16().chain(std::iter::once(0u16)) {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

fn encode_hdrop(paths: &[PathBuf]) -> Result<Vec<u8>, PlatformError> {
    const _: () = assert!(size_of::<DROPFILES>() == 20);
    if paths.is_empty() {
        return Err(PlatformError::InvalidArgument(
            "CF_HDROP requires at least one file path",
        ));
    }

    let mut wide_units = Vec::new();
    for path in paths {
        let raw = path.as_os_str();
        if raw.is_empty() {
            return Err(PlatformError::InvalidArgument(
                "CF_HDROP file path must be non-empty",
            ));
        }
        let start_len = wide_units.len();
        for unit in raw.encode_wide() {
            if unit == 0 {
                return Err(PlatformError::InvalidArgument(
                    "CF_HDROP file path must not contain NUL characters",
                ));
            }
            wide_units.push(unit);
        }
        if wide_units.len() == start_len {
            return Err(PlatformError::InvalidArgument(
                "CF_HDROP file path must be non-empty",
            ));
        }
        wide_units.push(0);
    }
    // Double-NUL termination required by DROPFILES.
    wide_units.push(0);

    let header_size = u32::try_from(size_of::<DROPFILES>())
        .map_err(|_| PlatformError::InvalidArgument("DROPFILES header overflow"))?;
    let mut bytes = Vec::with_capacity(size_of::<DROPFILES>() + wide_units.len() * 2);
    bytes.extend_from_slice(&header_size.to_le_bytes()); // pFiles
    bytes.extend_from_slice(&0i32.to_le_bytes()); // pt.x
    bytes.extend_from_slice(&0i32.to_le_bytes()); // pt.y
    bytes.extend_from_slice(&0i32.to_le_bytes()); // fNC = FALSE
    bytes.extend_from_slice(&1i32.to_le_bytes()); // fWide = TRUE
    for unit in wide_units {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    Ok(bytes)
}

fn encode_png_rgba(image: &RgbaImage) -> Result<Vec<u8>, PlatformError> {
    let mut buf = Vec::new();
    let encoder = PngEncoder::new(&mut buf);
    encoder
        .write_image(
            image.rgba(),
            image.width(),
            image.height(),
            ExtendedColorType::Rgba8,
        )
        .map_err(|_| PlatformError::InvalidImageData)?;
    Ok(buf)
}

pub(crate) fn rgba_to_dib(image: &RgbaImage) -> Result<Vec<u8>, PlatformError> {
    let width = i32::try_from(image.width()).map_err(|_| PlatformError::InvalidImageData)?;
    let height = i32::try_from(image.height()).map_err(|_| PlatformError::InvalidImageData)?;
    let width_usize =
        usize::try_from(image.width()).map_err(|_| PlatformError::InvalidImageData)?;
    let height_usize =
        usize::try_from(image.height()).map_err(|_| PlatformError::InvalidImageData)?;
    let image_size_bytes = width_usize
        .checked_mul(height_usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or(PlatformError::InvalidImageData)?;
    let bi_size_image =
        u32::try_from(image_size_bytes).map_err(|_| PlatformError::InvalidImageData)?;

    let mut bytes = Vec::with_capacity(40 + image_size_bytes);
    bytes.extend_from_slice(&40u32.to_le_bytes()); // biSize
    bytes.extend_from_slice(&width.to_le_bytes()); // biWidth
    bytes.extend_from_slice(&height.to_le_bytes()); // biHeight (positive = bottom-up)
    bytes.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    bytes.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    bytes.extend_from_slice(&BI_RGB.0.to_le_bytes()); // biCompression
    bytes.extend_from_slice(&bi_size_image.to_le_bytes()); // biSizeImage
    bytes.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    bytes.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    bytes.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    bytes.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

    let row_bytes = width_usize * 4;
    let src = image.rgba();
    for src_y in (0..height_usize).rev() {
        let row = &src[src_y * row_bytes..(src_y + 1) * row_bytes];
        for px in row.chunks_exact(4) {
            bytes.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
    }
    Ok(bytes)
}

enum PreparedPayload {
    Single(u32, Vec<u8>),
    Image { png: Vec<u8>, dib: Vec<u8> },
}

fn execute_clipboard_write_with<G, OpenCb, EmptyCb, WriteCb, SeqFn>(
    suppressor: &SelfWriteSuppressor,
    open_clipboard: OpenCb,
    empty_clipboard: EmptyCb,
    write_payload: WriteCb,
    get_sequence: SeqFn,
) -> Result<(), PlatformError>
where
    OpenCb: FnOnce() -> Result<G, PlatformError>,
    EmptyCb: FnOnce(&G) -> Result<(), PlatformError>,
    WriteCb: FnOnce(&G) -> Result<(), PlatformError>,
    SeqFn: FnOnce() -> u32,
{
    let clipboard = open_clipboard()?;
    empty_clipboard(&clipboard)?;
    let write_result = write_payload(&clipboard);
    // Once `empty_clipboard` succeeds, Windows has mutated the clipboard and will post
    // WM_CLIPBOARDUPDATE when `clipboard` drops (CloseClipboard) — even if a subsequent
    // SetClipboardData call failed partway through. Record and arm the exact sequence number
    // while `clipboard` is STILL locked so no external update is ever swallowed and no
    // self-capture can slip through.
    let sequence = get_sequence();
    suppressor.suppress_next(sequence);
    drop(clipboard);
    write_result
}

#[allow(
    clippy::too_many_arguments,
    reason = "injectable Win32 steps keep focus/modifier/input ordering deterministically unit-testable"
)]
pub(crate) fn execute_paste_to<IsValid, IsElevated, Focus, WaitMods, StillFocused, SendPaste>(
    target: Option<WindowTarget>,
    is_window_valid: IsValid,
    is_target_elevated_above_self: IsElevated,
    focus_target: Focus,
    wait_modifiers_released: WaitMods,
    is_still_focused: StillFocused,
    send_ctrl_v: SendPaste,
) -> Result<PasteOutcome, PlatformError>
where
    IsValid: FnOnce(WindowTarget) -> bool,
    IsElevated: FnOnce(WindowTarget) -> bool,
    Focus: FnOnce(WindowTarget) -> bool,
    WaitMods: FnOnce() -> bool,
    StillFocused: FnOnce(WindowTarget) -> bool,
    SendPaste: FnOnce() -> Result<(), PlatformError>,
{
    let Some(target) = target else {
        return Ok(PasteOutcome::CopiedTargetGone);
    };
    if !is_window_valid(target) {
        return Ok(PasteOutcome::CopiedTargetGone);
    }
    if is_target_elevated_above_self(target) {
        return Ok(PasteOutcome::CopiedElevatedTarget);
    }
    if !focus_target(target) {
        return Ok(PasteOutcome::CopiedOnly);
    }
    if !wait_modifiers_released() {
        return Ok(PasteOutcome::CopiedOnly);
    }
    if !is_still_focused(target) {
        return Ok(PasteOutcome::CopiedOnly);
    }
    send_ctrl_v()?;
    Ok(PasteOutcome::Pasted)
}

impl PasteEngine for WinPasteEngine {
    type Error = PlatformError;
    type Target = WindowTarget;

    fn write_clipboard(&self, content: PasteContent<'_>) -> Result<(), Self::Error> {
        // Prepare payload buffers before opening the clipboard to minimize lock duration.
        let prepared = match content {
            PasteContent::Text(text) => {
                PreparedPayload::Single(CF_UNICODETEXT, encode_utf16_nul(text))
            }
            PasteContent::Image(rgba) => PreparedPayload::Image {
                png: encode_png_rgba(rgba)?,
                dib: rgba_to_dib(rgba)?,
            },
            PasteContent::Files(paths) => PreparedPayload::Single(CF_HDROP, encode_hdrop(paths)?),
            PasteContent::FilePaths(paths) => {
                let text = format_file_paths_crlf(paths)?;
                PreparedPayload::Single(CF_UNICODETEXT, encode_utf16_nul(&text))
            }
        };

        execute_clipboard_write_with(
            &self.suppressor,
            || open_clipboard_with_retry(None),
            |_clipboard| {
                // SAFETY: `_clipboard` proves the clipboard is open on this thread.
                unsafe { EmptyClipboard() }.map_err(PlatformError::from)
            },
            |clipboard| match prepared {
                PreparedPayload::Single(format, bytes) => OwnedGlobalMem::from_bytes(&bytes)?
                    .set_clipboard_data(format, clipboard)
                    .map_err(PlatformError::from),
                PreparedPayload::Image { png, dib } => {
                    let png_format = register_clipboard_format("PNG");
                    if png_format != 0 {
                        OwnedGlobalMem::from_bytes(&png)?
                            .set_clipboard_data(png_format, clipboard)?;
                    }
                    OwnedGlobalMem::from_bytes(&dib)?
                        .set_clipboard_data(CF_DIB, clipboard)
                        .map_err(PlatformError::from)
                }
            },
            || {
                // SAFETY: GetClipboardSequenceNumber has no preconditions or pointer arguments.
                unsafe { GetClipboardSequenceNumber() }
            },
        )
    }

    fn paste_to(&self, target: Option<&Self::Target>) -> Result<PasteOutcome, Self::Error> {
        execute_paste_to(
            target.copied(),
            is_window_live,
            is_target_elevated_above_self,
            restore_foreground_focus,
            wait_for_modifiers_release,
            is_window_foreground,
            send_ctrl_v,
        )
    }
}

fn is_window_live(target: WindowTarget) -> bool {
    // SAFETY: Win32 validates the HWND value safely even if it was destroyed.
    unsafe { IsWindow(Some(target.as_hwnd())) }.as_bool()
}

fn is_process_token_elevated(process: HANDLE) -> Result<bool, PlatformError> {
    let mut raw_token = HANDLE::default();
    // SAFETY: `process` is a valid process handle and `raw_token` is valid output storage.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut raw_token) }?;
    // SAFETY: `raw_token` was just opened by `OpenProcessToken` and is uniquely owned here.
    let token = unsafe { OwnedHandle::from_raw(raw_token) }.ok_or(
        PlatformError::InvalidArgument("OpenProcessToken returned invalid handle"),
    )?;

    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned_len: u32 = 0;
    let info_size = u32::try_from(size_of::<TOKEN_ELEVATION>())
        .map_err(|_| PlatformError::InvalidArgument("TOKEN_ELEVATION size overflow"))?;
    // SAFETY: `token` is open with TOKEN_QUERY and `elevation` has `info_size` writable bytes.
    unsafe {
        GetTokenInformation(
            token.raw(),
            TokenElevation,
            Some((&raw mut elevation).cast()),
            info_size,
            &raw mut returned_len,
        )
    }?;
    Ok(elevation.TokenIsElevated != 0)
}

fn is_target_elevated_above_self(target: WindowTarget) -> bool {
    // SAFETY: GetCurrentProcess returns a valid pseudo-handle requiring no CloseHandle.
    let self_elevated = is_process_token_elevated(unsafe { GetCurrentProcess() }).unwrap_or(false);
    if self_elevated {
        return false;
    }

    let mut pid: u32 = 0;
    // SAFETY: Win32 validates the HWND and writes the owning process ID into `pid`.
    let _ = unsafe { GetWindowThreadProcessId(target.as_hwnd(), Some(&raw mut pid)) };
    if pid == 0 {
        return false;
    }

    // SAFETY: Requesting minimal read-only permission to query the target's token elevation.
    let raw_process = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(handle) => handle,
        Err(err) if err.code() == ERROR_ACCESS_DENIED.to_hresult() => {
            // An unelevated process receiving ERROR_ACCESS_DENIED cannot send input across UIPI.
            return true;
        }
        Err(_) => return false,
    };
    // SAFETY: `raw_process` was just opened by `OpenProcess` and is uniquely owned here.
    let Some(process) = (unsafe { OwnedHandle::from_raw(raw_process) }) else {
        return false;
    };

    match is_process_token_elevated(process.raw()) {
        Ok(elevated) => elevated,
        Err(PlatformError::Windows(err)) if err.code() == ERROR_ACCESS_DENIED.to_hresult() => true,
        Err(_) => false,
    }
}

fn restore_foreground_focus(target: WindowTarget) -> bool {
    let hwnd = target.as_hwnd();
    // SAFETY: Win32 validates `hwnd` and attempts to bring it back to the foreground.
    let _ = unsafe { SetForegroundWindow(hwnd) };
    let deadline = Instant::now() + FOCUS_TIMEOUT;
    loop {
        // SAFETY: GetForegroundWindow takes no parameters.
        if unsafe { GetForegroundWindow() } == hwnd {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn is_window_foreground(target: WindowTarget) -> bool {
    // SAFETY: GetForegroundWindow takes no parameters and returns either null or the active HWND.
    let foreground = unsafe { GetForegroundWindow() };
    foreground == target.as_hwnd()
}

fn any_modifier_held() -> bool {
    MODIFIER_VKS.iter().any(|&vk| {
        // SAFETY: GetAsyncKeyState takes a virtual-key code and has no pointer arguments.
        (unsafe { GetAsyncKeyState(i32::from(vk.0)) }) < 0
    })
}

fn wait_for_modifiers_release() -> bool {
    let deadline = Instant::now() + MODIFIER_RELEASE_TIMEOUT;
    loop {
        if !any_modifier_held() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn keyboard_input(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    // SAFETY: MapVirtualKeyW takes integer key/map constants and has no pointer arguments.
    let scan_code = unsafe { MapVirtualKeyW(u32::from(vk.0), MAPVK_VK_TO_VSC) };
    let w_scan = u16::try_from(scan_code & 0xFFFF).unwrap_or(0);
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: w_scan,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

fn send_ctrl_v() -> Result<(), PlatformError> {
    let inputs = [
        keyboard_input(VK_CONTROL, KEYBD_EVENT_FLAGS(0)),
        keyboard_input(VK_V, KEYBD_EVENT_FLAGS(0)),
        keyboard_input(VK_V, KEYEVENTF_KEYUP),
        keyboard_input(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    let input_size = i32::try_from(size_of::<INPUT>())
        .map_err(|_| PlatformError::InvalidArgument("INPUT size overflow"))?;
    // SAFETY: `inputs` contains 4 valid keyboard INPUT records and `input_size` matches `size_of::<INPUT>()`.
    let sent = unsafe { SendInput(&inputs, input_size) };
    if sent != 4 {
        if (1..=3).contains(&sent) {
            // Partial SendInput delivery may have pressed VK_CONTROL without releasing it;
            // best-effort emit a single VK_CONTROL key-up so Control does not stay stuck down.
            let ctrl_up = [keyboard_input(VK_CONTROL, KEYEVENTF_KEYUP)];
            // SAFETY: `ctrl_up` contains 1 valid keyboard INPUT record and `input_size` matches `size_of::<INPUT>()`.
            let _ = unsafe { SendInput(&ctrl_up, input_size) };
        }
        return Err(PlatformError::PasteSendInputFailed);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroIsize;

    use super::*;
    use crate::windows::clipboard::dib_to_rgba;

    #[test]
    fn test_format_file_paths_crlf() {
        let paths = vec![
            PathBuf::from(r"C:\Users\dev\a.txt"),
            PathBuf::from(r"D:\Work Space\b.png"),
        ];
        let formatted = format_file_paths_crlf(&paths).expect("formats file paths");
        assert_eq!(formatted, "C:\\Users\\dev\\a.txt\r\nD:\\Work Space\\b.png");
    }

    #[test]
    fn test_invalid_target_hwnd_returns_copied_target_gone() {
        let target = WindowTarget::new(NonZeroIsize::new(0x1234).expect("nonzero"));
        let mut send_called = false;
        let outcome = execute_paste_to(
            Some(target),
            |_| false,
            |_| unreachable!("elevation check must not run on dead window"),
            |_| unreachable!("focus must not run on dead window"),
            || unreachable!("modifier wait must not run on dead window"),
            |_| unreachable!("foreground re-check must not run on dead window"),
            || {
                send_called = true;
                Ok(())
            },
        )
        .expect("returns CopiedTargetGone");
        assert_eq!(outcome, PasteOutcome::CopiedTargetGone);
        assert!(!send_called);

        let none_outcome = execute_paste_to(
            None,
            |_| unreachable!("no target"),
            |_| unreachable!("no target"),
            |_| unreachable!("no target"),
            || unreachable!("no target"),
            |_| unreachable!("no target"),
            || unreachable!("no target"),
        )
        .expect("None target returns CopiedTargetGone");
        assert_eq!(none_outcome, PasteOutcome::CopiedTargetGone);
    }

    #[test]
    fn test_elevated_target_returns_copied_elevated_target_without_sending_ctrl_v() {
        let target = WindowTarget::new(NonZeroIsize::new(0x5678).expect("nonzero"));
        let mut send_called = false;
        let outcome = execute_paste_to(
            Some(target),
            |_| true,
            |_| true,
            |_| unreachable!("focus must not run on elevated target"),
            || unreachable!("modifier wait must not run on elevated target"),
            |_| unreachable!("foreground re-check must not run on elevated target"),
            || {
                send_called = true;
                Ok(())
            },
        )
        .expect("returns CopiedElevatedTarget");
        assert_eq!(outcome, PasteOutcome::CopiedElevatedTarget);
        assert!(!send_called);
    }

    #[test]
    fn test_modifier_release_timeout_returns_copied_only_without_sending_ctrl_v() {
        let target = WindowTarget::new(NonZeroIsize::new(0x1111).expect("nonzero"));
        let mut send_called = false;
        let outcome = execute_paste_to(
            Some(target),
            |_| true,
            |_| false,
            |_| true,
            || false,
            |_| unreachable!("foreground re-check must not run after modifier timeout"),
            || {
                send_called = true;
                Ok(())
            },
        )
        .expect("returns CopiedOnly on modifier timeout");
        assert_eq!(outcome, PasteOutcome::CopiedOnly);
        assert!(!send_called);
    }

    #[test]
    fn test_focus_loss_after_modifier_wait_returns_copied_only_without_sending_ctrl_v() {
        let target = WindowTarget::new(NonZeroIsize::new(0x2222).expect("nonzero"));
        let mut send_called = false;
        let outcome = execute_paste_to(
            Some(target),
            |_| true,
            |_| false,
            |_| true,
            || true,
            |t| {
                assert_eq!(t, target);
                false
            },
            || {
                send_called = true;
                Ok(())
            },
        )
        .expect("returns CopiedOnly when foreground changed during modifier wait");
        assert_eq!(outcome, PasteOutcome::CopiedOnly);
        assert!(!send_called);
    }

    #[test]
    fn test_execute_paste_to_succeeds_in_strict_order_when_focus_and_modifiers_hold() {
        let target = WindowTarget::new(NonZeroIsize::new(0x3333).expect("nonzero"));
        let order = std::cell::RefCell::new(Vec::new());
        let outcome = execute_paste_to(
            Some(target),
            |_| {
                order.borrow_mut().push("is_valid");
                true
            },
            |_| {
                order.borrow_mut().push("is_elevated");
                false
            },
            |_| {
                order.borrow_mut().push("focus");
                true
            },
            || {
                order.borrow_mut().push("wait_modifiers");
                true
            },
            |t| {
                assert_eq!(t, target);
                order.borrow_mut().push("is_still_focused");
                true
            },
            || {
                order.borrow_mut().push("send_ctrl_v");
                Ok(())
            },
        )
        .expect("paste succeeds");
        assert_eq!(outcome, PasteOutcome::Pasted);
        assert_eq!(
            order.into_inner(),
            vec![
                "is_valid",
                "is_elevated",
                "focus",
                "wait_modifiers",
                "is_still_focused",
                "send_ctrl_v",
            ]
        );
    }

    #[test]
    fn test_paste_file_paths_rejects_empty_paths() {
        let engine = WinPasteEngine::new(Arc::new(SelfWriteSuppressor::new()));
        let err = engine
            .write_clipboard(PasteContent::FilePaths(&[]))
            .expect_err("FilePaths with empty slice must error");
        assert!(matches!(err, PlatformError::InvalidArgument(_)));
    }

    #[test]
    fn test_rgba_to_dib_roundtrips_through_dib_to_rgba() {
        let src = RgbaImage::new(
            2,
            2,
            vec![
                255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 255, 10, 20, 30, 200,
            ],
        )
        .expect("valid 2x2 image");
        let dib = rgba_to_dib(&src).expect("encode DIB");
        let decoded = dib_to_rgba(&dib).expect("decode DIB");
        assert_eq!(decoded, src);
    }

    #[test]
    fn test_write_clipboard_does_not_swallow_external_updates_during_contention_or_after_write() {
        struct CloseWitness<'a> {
            suppressor: &'a SelfWriteSuppressor,
            armed_before_close: &'a mut bool,
        }
        impl Drop for CloseWitness<'_> {
            fn drop(&mut self) {
                // Simulates WM_CLIPBOARDUPDATE firing immediately inside CloseClipboard:
                // suppression for 501 must ALREADY be armed before drop runs, and external 502
                // must NOT be swallowed.
                assert!(!self.suppressor.should_ignore(502));
                *self.armed_before_close = self.suppressor.should_ignore(501);
            }
        }

        let suppressor = SelfWriteSuppressor::new();
        let mut observed_external_during_open = false;
        let mut armed_before_close = false;

        let res = execute_clipboard_write_with(
            &suppressor,
            || {
                // External clipboard update arrives while OpenClipboard is retrying/contending.
                observed_external_during_open = !suppressor.should_ignore(500);
                Ok(CloseWitness {
                    suppressor: &suppressor,
                    armed_before_close: &mut armed_before_close,
                })
            },
            |_| Ok(()),
            |_| Ok(()),
            || 501,
        );
        assert!(res.is_ok());
        assert!(
            observed_external_during_open,
            "external clipboard updates during OpenClipboard retry must NOT be swallowed"
        );
        assert!(
            armed_before_close,
            "suppression must be armed before CloseClipboard drops the clipboard lock"
        );
        // Already consumed once during CloseClipboard; must not suppress again or external 502.
        assert!(!suppressor.should_ignore(501));
        assert!(!suppressor.should_ignore(502));
    }

    #[test]
    fn test_partial_write_after_empty_clipboard_still_suppresses_mutated_sequence_once() {
        let suppressor = SelfWriteSuppressor::new();
        let res = execute_clipboard_write_with(
            &suppressor,
            || Ok(()),
            |()| Ok(()), // EmptyClipboard succeeded and mutated clipboard!
            |()| Err(PlatformError::InvalidImageData), // Subsequent SetClipboardData failed!
            || 777,
        );
        assert!(matches!(res, Err(PlatformError::InvalidImageData)));
        // Even though SetClipboardData failed, EmptyClipboard mutated the clipboard and
        // CloseClipboard fires WM_CLIPBOARDUPDATE for sequence 777 -> must be suppressed once.
        assert!(suppressor.should_ignore(777));
        assert!(!suppressor.should_ignore(777));
        assert!(!suppressor.should_ignore(778));
    }
}
