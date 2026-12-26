#![allow(unsafe_code)]

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use snapmob_core::config::BackdropMode;

use super::{
    PlatformError, Rect, compute_centered_rect, confirm_foreground, decode_backdrop,
    encode_backdrop, read_system_is_dark, theme_watcher::ThemeWatcher,
};

#[test]
fn test_backdrop_codec_round_trips_all_modes() {
    for mode in [
        BackdropMode::Solid,
        BackdropMode::Mica,
        BackdropMode::Acrylic,
    ] {
        assert_eq!(decode_backdrop(encode_backdrop(mode)), mode);
    }
    assert_eq!(decode_backdrop(255), BackdropMode::Solid);
}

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

#[test]
fn test_theme_watcher_receives_rearmed_registry_notifications() {
    use windows::{
        Win32::System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE,
            RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW,
        },
        core::HSTRING,
    };

    use crate::windows::raii::OwnedHkey;

    struct CleanupKey(String);
    impl Drop for CleanupKey {
        fn drop(&mut self) {
            let subkey = HSTRING::from(&self.0);
            // SAFETY: Deletes the isolated HKCU test key created by this test.
            let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &subkey) };
        }
    }

    let subkey = format!(
        r"Software\MOB.SnapMOB.Test.ThemeWatcher.{}",
        std::process::id()
    );
    let _cleanup = CleanupKey(subkey.clone());

    let wide_subkey = HSTRING::from(&subkey);
    let mut raw_key = HKEY::default();
    // SAFETY: Creates an isolated HKCU test key with KEY_SET_VALUE access.
    unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            &wide_subkey,
            Some(0),
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &raw mut raw_key,
            None,
        )
    }
    .ok()
    .expect("create isolated test key");
    // SAFETY: `raw_key` was just created and is uniquely owned here.
    let key = unsafe { OwnedHkey::new(raw_key) }.expect("valid HKEY");

    let simulated_dark = Arc::new(AtomicBool::new(true));
    let reader_flag = Arc::clone(&simulated_dark);
    let watcher =
        ThemeWatcher::start_for_subkey(subkey, move || Ok(reader_flag.load(Ordering::Acquire)))
            .expect("theme watcher starts on isolated key");

    let value_name = HSTRING::from("AppsUseLightTheme");
    // Change 1: dark -> light.
    simulated_dark.store(false, Ordering::Release);
    let light_bytes = 1u32.to_le_bytes();
    // SAFETY: `key` is open with KEY_SET_VALUE and `light_bytes` is a 4-byte REG_DWORD payload.
    unsafe {
        RegSetValueExW(
            key.raw(),
            &value_name,
            Some(0),
            REG_DWORD,
            Some(&light_bytes),
        )
    }
    .ok()
    .expect("write light value");
    assert!(
        !watcher
            .changes_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("watcher notifies dark -> light")
    );

    // Change 2 (verifies RegNotifyChangeKeyValue re-armed cleanly): light -> dark.
    simulated_dark.store(true, Ordering::Release);
    let dark_bytes = 0u32.to_le_bytes();
    // SAFETY: `key` is open with KEY_SET_VALUE and `dark_bytes` is a 4-byte REG_DWORD payload.
    unsafe {
        RegSetValueExW(
            key.raw(),
            &value_name,
            Some(0),
            REG_DWORD,
            Some(&dark_bytes),
        )
    }
    .ok()
    .expect("write dark value");
    assert!(
        watcher
            .changes_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("watcher notifies light -> dark after re-arm")
    );

    drop(watcher);
    drop(key);
}
