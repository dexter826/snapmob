use std::{
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use snapmob_core::{
    domain::{ExeName, SourceAppInfo},
    ports::ClipboardWatcher,
};

use super::{
    SelfWriteSuppressor, WinClipboardWatcher,
    dib::dib_to_rgba,
    reader::{RawClipboardCapture, open_clipboard_with_retry_using},
    suppressor::{
        PRIVACY_CAN_INCLUDE_HISTORY, PRIVACY_EXCLUDE_MONITOR, PRIVACY_VIEWER_IGNORE,
        PrivacyFormatFlags, is_app_excluded, is_privacy_excluded,
    },
    watcher::capture_clipboard_update_with,
};
use crate::windows::WinAppInfoProvider;

#[test]
fn test_self_write_suppressor_ignores_own_sequence_once() {
    let suppressor = SelfWriteSuppressor::new();
    suppressor.suppress_next(42);
    // Non-matching external sequences are never swallowed and do not consume our pending slot.
    assert!(!suppressor.should_ignore(41));
    assert!(!suppressor.should_ignore(43));
    // Exact sequence is ignored once, then cleared.
    assert!(suppressor.should_ignore(42));
    assert!(!suppressor.should_ignore(42));
    assert!(!suppressor.should_ignore(43));
}

#[test]
fn test_open_clipboard_retry_backoff_succeeds_after_transient_lock() {
    let mut attempts = 0usize;
    let mut sleeps = Vec::new();
    let ok: Result<&str, u32> = open_clipboard_with_retry_using(
        5,
        Duration::from_millis(15),
        || {
            attempts += 1;
            if attempts < 3 {
                Err(5u32) // ERROR_ACCESS_DENIED
            } else {
                Ok("acquired")
            }
        },
        |delay| sleeps.push(delay),
    );
    assert_eq!(ok, Ok("acquired"));
    assert_eq!(attempts, 3);
    assert_eq!(
        sleeps,
        vec![Duration::from_millis(15), Duration::from_millis(15)]
    );

    let mut fail_attempts = 0usize;
    let mut fail_sleeps = 0usize;
    let err: Result<(), u32> = open_clipboard_with_retry_using(
        5,
        Duration::from_millis(15),
        || {
            fail_attempts += 1;
            Err(5u32)
        },
        |_| fail_sleeps += 1,
    );
    assert_eq!(err, Err(5u32));
    assert_eq!(fail_attempts, 5);
    assert_eq!(fail_sleeps, 4);
}

#[test]
fn test_privacy_format_names_and_excluded_apps_filter() {
    assert_eq!(
        PRIVACY_EXCLUDE_MONITOR,
        "ExcludeClipboardContentFromMonitorProcessing"
    );
    assert_eq!(PRIVACY_VIEWER_IGNORE, "Clipboard Viewer Ignore");
    assert_eq!(PRIVACY_CAN_INCLUDE_HISTORY, "CanIncludeInClipboardHistory");

    assert!(!is_privacy_excluded(PrivacyFormatFlags::default()));
    assert!(!is_privacy_excluded(PrivacyFormatFlags {
        can_include_in_history: Some(1),
        ..Default::default()
    }));
    assert!(is_privacy_excluded(PrivacyFormatFlags {
        exclude_from_monitor: true,
        ..Default::default()
    }));
    assert!(is_privacy_excluded(PrivacyFormatFlags {
        viewer_ignore: true,
        ..Default::default()
    }));
    assert!(is_privacy_excluded(PrivacyFormatFlags {
        can_include_in_history: Some(0),
        ..Default::default()
    }));

    let excluded = vec![
        ExeName::parse("1Password.exe").expect("valid exe"),
        ExeName::parse("Bitwarden.exe").expect("valid exe"),
    ];
    assert!(is_app_excluded(
        &ExeName::parse("1password.exe").expect("valid exe"),
        &excluded
    ));
    assert!(is_app_excluded(
        &ExeName::parse("BITWARDEN.EXE").expect("valid exe"),
        &excluded
    ));
    assert!(!is_app_excluded(
        &ExeName::parse("notepad.exe").expect("valid exe"),
        &excluded
    ));
}

fn make_dib_header(size: u32, width: i32, height: i32, bpp: u16, compression: u32) -> Vec<u8> {
    let mut buf = vec![0u8; size as usize];
    buf[0..4].copy_from_slice(&size.to_le_bytes());
    buf[4..8].copy_from_slice(&width.to_le_bytes());
    buf[8..12].copy_from_slice(&height.to_le_bytes());
    buf[12..14].copy_from_slice(&1u16.to_le_bytes()); // planes
    buf[14..16].copy_from_slice(&bpp.to_le_bytes());
    buf[16..20].copy_from_slice(&compression.to_le_bytes());
    buf
}

#[test]
fn test_dib_v5_and_dib_to_rgba_conversion() {
    // 2x2 32-bit bottom-up BITMAPINFOHEADER (BI_RGB = 0):
    // Bottom row (y=1): Blue, Green
    // Top row    (y=0): Red, White(alpha=128)
    let mut dib32 = make_dib_header(40, 2, 2, 32, 0);
    // Stored bottom-up in BGRA order:
    // Row 0 in memory = bottom row (y=1): Blue (255,0,0,255), Green (0,255,0,255)
    dib32.extend_from_slice(&[255, 0, 0, 255, 0, 255, 0, 255]);
    // Row 1 in memory = top row (y=0): Red (0,0,255,255), White (255,255,255,128)
    dib32.extend_from_slice(&[0, 0, 255, 255, 255, 255, 255, 128]);

    let rgba = dib_to_rgba(&dib32).expect("32-bit bottom-up DIB decodes");
    assert_eq!(rgba.width(), 2);
    assert_eq!(rgba.height(), 2);
    assert_eq!(
        rgba.rgba(),
        &[
            // Top row (y=0): Red, White(128)
            255, 0, 0, 255, 255, 255, 255, 128, // Bottom row (y=1): Blue, Green
            0, 0, 255, 255, 0, 255, 0, 255,
        ]
    );

    // 2x2 24-bit top-down BITMAPINFOHEADER (negative height = -2, stride padded to 8 bytes):
    let mut dib24 = make_dib_header(40, 2, -2, 24, 0);
    // Row 0 (top): Red (BGR: 0,0,255), Green (BGR: 0,255,0) + 2 padding bytes
    dib24.extend_from_slice(&[0, 0, 255, 0, 255, 0, 0, 0]);
    // Row 1 (bottom): Blue (BGR: 255,0,0), Gray (BGR: 10,20,30) + 2 padding bytes
    dib24.extend_from_slice(&[255, 0, 0, 10, 20, 30, 0, 0]);

    let rgba24 = dib_to_rgba(&dib24).expect("24-bit top-down DIB decodes");
    assert_eq!(rgba24.width(), 2);
    assert_eq!(rgba24.height(), 2);
    assert_eq!(
        rgba24.rgba(),
        &[
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 30, 20, 10, 255,
        ]
    );

    // 1x1 BITMAPV5HEADER (124 bytes) with BI_BITFIELDS = 3 (BGRA masks):
    let mut dib_v5 = make_dib_header(124, 1, 1, 32, 3);
    dib_v5[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes()); // R mask
    dib_v5[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes()); // G mask
    dib_v5[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes()); // B mask
    dib_v5[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes()); // A mask
    // Pixel: 0x80_11_22_33 -> A=0x80, R=0x11, G=0x22, B=0x33
    dib_v5.extend_from_slice(&0x8011_2233u32.to_le_bytes());

    let rgba_v5 = dib_to_rgba(&dib_v5).expect("DIBV5 bitfields decodes");
    assert_eq!(rgba_v5.width(), 1);
    assert_eq!(rgba_v5.height(), 1);
    assert_eq!(rgba_v5.rgba(), &[0x11, 0x22, 0x33, 0x80]);
}

#[test]
fn test_clipboard_watcher_starts_updates_exclusions_and_stops_cleanly() {
    let pause = Arc::new(AtomicBool::new(true));
    let suppressor = Arc::new(SelfWriteSuppressor::new());
    let app_info = Arc::new(WinAppInfoProvider::new());
    let watcher = WinClipboardWatcher::start(pause, suppressor, Vec::new(), app_info)
        .expect("clipboard watcher starts");
    watcher.set_excluded_apps(vec![ExeName::parse("1Password.exe").expect("valid exe")]);
    assert!(watcher.events().try_recv().is_err());
    drop(watcher);
}

#[test]
fn test_excluded_app_short_circuits_before_opening_clipboard() {
    let pause = AtomicBool::new(false);
    let suppressor = SelfWriteSuppressor::new();
    let excluded = vec![ExeName::parse("1Password.exe").expect("valid exe")];
    let mut open_calls = 0usize;
    let result = capture_clipboard_update_with(
        &pause,
        &suppressor,
        &excluded,
        77,
        || {
            Some(SourceAppInfo {
                exe_name: ExeName::parse("1password.exe").expect("valid exe"),
                display_name: "1Password".to_owned(),
                exe_path: None,
                icon_key: None,
            })
        },
        || {
            open_calls += 1;
            Some(())
        },
        |()| unreachable!("privacy flags must not run for excluded app"),
        |()| unreachable!("payload capture must not run for excluded app"),
    );
    assert!(result.is_none());
    assert_eq!(
        open_calls, 0,
        "OpenClipboard must not be called for excluded apps"
    );

    // Also verify strict step ordering for non-excluded apps:
    // source_app -> open_clipboard -> privacy_flags -> read_capture.
    let order = std::cell::RefCell::new(Vec::new());
    let captured = capture_clipboard_update_with(
        &pause,
        &suppressor,
        &excluded,
        78,
        || {
            order.borrow_mut().push("source_app");
            Some(SourceAppInfo {
                exe_name: ExeName::parse("notepad.exe").expect("valid exe"),
                display_name: "Notepad".to_owned(),
                exe_path: None,
                icon_key: None,
            })
        },
        || {
            order.borrow_mut().push("open_clipboard");
            Some(())
        },
        |()| {
            order.borrow_mut().push("privacy_flags");
            PrivacyFormatFlags::default()
        },
        |()| {
            order.borrow_mut().push("read_capture");
            RawClipboardCapture {
                has_hdrop: false,
                has_png: false,
                has_dib: false,
                has_unicode_text: true,
                has_office_or_rich_text_formats: false,
                hdrop_paths: Vec::new(),
                raw_png: None,
                raw_dib: None,
                unicode_text: Some("hello".to_owned()),
            }
        },
    );
    assert!(captured.is_some());
    assert_eq!(
        order.into_inner(),
        vec![
            "source_app",
            "open_clipboard",
            "privacy_flags",
            "read_capture"
        ]
    );
}
