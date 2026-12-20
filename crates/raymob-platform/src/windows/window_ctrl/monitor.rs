// Multi-monitor work area and per-monitor DPI queries require Win32 GDI/HiDpi FFI.
#![allow(unsafe_code)]

use windows::Win32::{
    Foundation::{HWND, POINT},
    Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MonitorFromWindow,
    },
    UI::{
        HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
        WindowsAndMessaging::{GetCursorPos, IsWindow},
    },
};

use crate::windows::{PlatformError, WindowTarget};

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

pub(super) fn compute_centered_rect_xy(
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

pub(super) fn query_target_monitor(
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
