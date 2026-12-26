use std::{
    cell::Cell,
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
    reader::{
        RawClipboardCapture, classify_history_privacy_flag, has_valid_png_signature,
        open_clipboard_with_retry_using,
    },
    suppressor::{
        HistoryPrivacyFlag, PRIVACY_CAN_INCLUDE_HISTORY, PRIVACY_EXCLUDE_MONITOR,
        PRIVACY_VIEWER_IGNORE, PrivacyFormatFlags, is_app_excluded, is_privacy_excluded,
    },
    watcher::capture_clipboard_update_with,
};
use crate::windows::{PlatformError, WinAppInfoProvider};

fn make_source_app(exe: &str, display: &str) -> SourceAppInfo {
    SourceAppInfo {
        exe_name: ExeName::parse(exe).expect("valid exe"),
        display_name: display.to_owned(),
        exe_path: None,
        icon_key: None,
    }
}

fn make_text_capture(text: &str) -> RawClipboardCapture {
    RawClipboardCapture {
        has_hdrop: false,
        has_png: false,
        has_dib: false,
        has_unicode_text: true,
        has_office_or_rich_text_formats: false,
        hdrop_paths: Vec::new(),
        raw_png: None,
        raw_dib: None,
        unicode_text: Some(text.to_owned()),
    }
}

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
fn test_self_write_suppressor_queues_rapid_dual_writes_without_overwriting() {
    let suppressor = SelfWriteSuppressor::new();
    suppressor.suppress_next(10);
    suppressor.suppress_next(11);
    assert!(!suppressor.should_ignore(12));
    assert!(suppressor.should_ignore(10));
    assert!(!suppressor.should_ignore(10));
    assert!(suppressor.should_ignore(11));
    assert!(!suppressor.should_ignore(11));
    assert!(!suppressor.should_ignore(12));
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
        can_include_in_history: HistoryPrivacyFlag::Allowed,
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
        can_include_in_history: HistoryPrivacyFlag::ExcludedOrUnreadable,
        ..Default::default()
    }));

    // Fail-closed classification when CanIncludeInClipboardHistory is registered on the clipboard.
    assert_eq!(
        classify_history_privacy_flag(false, None),
        HistoryPrivacyFlag::Absent
    );
    assert_eq!(
        classify_history_privacy_flag(true, Some(1)),
        HistoryPrivacyFlag::Allowed
    );
    assert_eq!(
        classify_history_privacy_flag(true, Some(0)),
        HistoryPrivacyFlag::ExcludedOrUnreadable
    );
    assert_eq!(
        classify_history_privacy_flag(true, None),
        HistoryPrivacyFlag::ExcludedOrUnreadable
    );

    assert!(has_valid_png_signature(b"\x89PNG\r\n\x1a\nrest"));
    assert!(!has_valid_png_signature(b"\x89PNG\r\n"));
    assert!(!has_valid_png_signature(b"not a png"));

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
fn test_dib_to_rgba_rejects_malformed_headers_overflows_and_truncated_buffers() {
    // Empty and <40-byte slices.
    assert!(matches!(
        dib_to_rgba(&[]),
        Err(PlatformError::InvalidImageData)
    ));
    assert!(matches!(
        dib_to_rgba(&[0u8; 39]),
        Err(PlatformError::InvalidImageData)
    ));

    // biSize < 40.
    for small_size in [0u32, 12, 39] {
        let mut buf = make_dib_header(40, 1, 1, 32, 0);
        buf[0..4].copy_from_slice(&small_size.to_le_bytes());
        buf.extend_from_slice(&[0, 0, 0, 255]);
        assert!(matches!(
            dib_to_rgba(&buf),
            Err(PlatformError::InvalidImageData)
        ));
    }

    // biSize > slice.len().
    for oversized in [44u32, 124, u32::MAX] {
        let mut buf = make_dib_header(40, 1, 1, 32, 0);
        buf[0..4].copy_from_slice(&oversized.to_le_bytes());
        assert!(matches!(
            dib_to_rgba(&buf),
            Err(PlatformError::InvalidImageData)
        ));
    }

    // i32::MIN height, zero height, and non-positive width.
    for (w, h) in [(1, i32::MIN), (1, 0), (0, 1), (-1, 1)] {
        let mut buf = make_dib_header(40, w, h, 32, 0);
        buf.extend_from_slice(&[0, 0, 0, 255]);
        assert!(matches!(
            dib_to_rgba(&buf),
            Err(PlatformError::InvalidImageData)
        ));
    }

    // clr_used overflow / huge palette offset.
    for clr_used in [u32::MAX, 0x4000_0000u32, 1024] {
        let mut buf = make_dib_header(40, 1, 1, 32, 0);
        buf[32..36].copy_from_slice(&clr_used.to_le_bytes());
        buf.extend_from_slice(&[0, 0, 0, 255]);
        assert!(matches!(
            dib_to_rgba(&buf),
            Err(PlatformError::InvalidImageData)
        ));
    }

    // Dimensions exceeding 16,384 px side cap or 128 MiB RGBA byte cap.
    for (w, h) in [(16_385, 1), (1, 16_385), (8_192, 4_097), (16_384, 2_049)] {
        let buf = make_dib_header(40, w, h, 32, 0);
        assert!(matches!(
            dib_to_rgba(&buf),
            Err(PlatformError::InvalidImageData)
        ));
    }

    // Truncated pixel buffers (32bpp, 24bpp padded stride, and 40-byte BI_BITFIELDS masks/pixels).
    let mut trunc_32 = make_dib_header(40, 2, 2, 32, 0);
    trunc_32.extend_from_slice(&[0u8; 15]);
    assert!(matches!(
        dib_to_rgba(&trunc_32),
        Err(PlatformError::InvalidImageData)
    ));

    let mut trunc_24 = make_dib_header(40, 2, 2, 24, 0);
    // 2px * 3 = 6 bytes -> padded stride is 8 bytes -> 2 rows need 16 bytes; provide 14.
    trunc_24.extend_from_slice(&[0u8; 14]);
    assert!(matches!(
        dib_to_rgba(&trunc_24),
        Err(PlatformError::InvalidImageData)
    ));

    let mut trunc_bf_masks = make_dib_header(40, 1, 1, 32, 3);
    trunc_bf_masks.extend_from_slice(&[0u8; 8]); // Needs 12 bytes of masks + 4 bytes of pixel.
    assert!(matches!(
        dib_to_rgba(&trunc_bf_masks),
        Err(PlatformError::InvalidImageData)
    ));

    let mut trunc_bf_pixels = make_dib_header(40, 1, 1, 32, 3);
    trunc_bf_pixels.extend_from_slice(&0x00FF_0000u32.to_le_bytes());
    trunc_bf_pixels.extend_from_slice(&0x0000_FF00u32.to_le_bytes());
    trunc_bf_pixels.extend_from_slice(&0x0000_00FFu32.to_le_bytes());
    trunc_bf_pixels.extend_from_slice(&[0u8; 3]); // 1 byte short.
    assert!(matches!(
        dib_to_rgba(&trunc_bf_pixels),
        Err(PlatformError::InvalidImageData)
    ));

    // BI_BITFIELDS with header size between 40 and 56 is invalid.
    let mut mid_header_bf = make_dib_header(52, 1, 1, 32, 3);
    mid_header_bf.extend_from_slice(&[0u8; 16]);
    assert!(matches!(
        dib_to_rgba(&mid_header_bf),
        Err(PlatformError::InvalidImageData)
    ));
}

#[test]
fn test_dib_to_rgba_bitfields_40_masks_and_zero_alpha_promotion() {
    // 40-byte BITMAPINFOHEADER + BI_BITFIELDS (3) with 12-byte trailing RGB masks (alpha = 255).
    let mut dib40_bf = make_dib_header(40, 1, 1, 32, 3);
    dib40_bf.extend_from_slice(&0x00FF_0000u32.to_le_bytes()); // R
    dib40_bf.extend_from_slice(&0x0000_FF00u32.to_le_bytes()); // G
    dib40_bf.extend_from_slice(&0x0000_00FFu32.to_le_bytes()); // B
    dib40_bf.extend_from_slice(&0x0012_3456u32.to_le_bytes()); // pixel
    let rgba40_bf = dib_to_rgba(&dib40_bf).expect("40-byte BI_BITFIELDS decodes");
    assert_eq!(rgba40_bf.rgba(), &[0x12, 0x34, 0x56, 255]);

    // Zero masks and non-contiguous masks must never panic or divide by zero.
    let mut zero_masks = make_dib_header(40, 1, 1, 32, 3);
    zero_masks.extend_from_slice(&[0u8; 12]);
    zero_masks.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    let zero_rgba = dib_to_rgba(&zero_masks).expect("zero masks decode safely");
    assert_eq!(zero_rgba.rgba(), &[0, 0, 0, 255]);

    let mut non_contig = make_dib_header(124, 1, 1, 32, 3);
    non_contig[40..44].copy_from_slice(&0x8000_0001u32.to_le_bytes());
    non_contig[44..48].copy_from_slice(&0x00F0_0F00u32.to_le_bytes());
    non_contig[48..52].copy_from_slice(&0x000F_00F0u32.to_le_bytes());
    non_contig[52..56].copy_from_slice(&0u32.to_le_bytes());
    non_contig.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    let non_contig_rgba = dib_to_rgba(&non_contig).expect("non-contiguous masks decode safely");
    assert_eq!(non_contig_rgba.rgba(), &[255, 255, 255, 255]);

    // 32bpp BI_RGB with all-zero alpha bytes promotes every pixel to opaque (alpha = 255).
    let mut bgrx = make_dib_header(40, 2, -1, 32, 0);
    bgrx.extend_from_slice(&[0x33, 0x22, 0x11, 0x00, 0x66, 0x55, 0x44, 0x00]);
    let promoted = dib_to_rgba(&bgrx).expect("32bpp all-zero alpha decodes");
    assert_eq!(
        promoted.rgba(),
        &[0x11, 0x22, 0x33, 255, 0x44, 0x55, 0x66, 255]
    );

    // 32bpp BI_RGB with at least one non-zero alpha preserves explicit transparent pixels.
    let mut mixed_alpha = make_dib_header(40, 2, -1, 32, 0);
    mixed_alpha.extend_from_slice(&[0x33, 0x22, 0x11, 0x00, 0x66, 0x55, 0x44, 0x80]);
    let preserved = dib_to_rgba(&mixed_alpha).expect("32bpp mixed alpha decodes");
    assert_eq!(
        preserved.rgba(),
        &[0x11, 0x22, 0x33, 0, 0x44, 0x55, 0x66, 0x80]
    );

    // 32bpp BI_BITFIELDS V5 with explicit alpha mask and all-zero alpha also promotes to opaque.
    let mut v5_zero_alpha = make_dib_header(124, 1, 1, 32, 3);
    v5_zero_alpha[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
    v5_zero_alpha[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
    v5_zero_alpha[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
    v5_zero_alpha[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes());
    v5_zero_alpha.extend_from_slice(&0x00AA_BBCCu32.to_le_bytes());
    let v5_promoted = dib_to_rgba(&v5_zero_alpha).expect("DIBV5 all-zero alpha decodes");
    assert_eq!(v5_promoted.rgba(), &[0xAA, 0xBB, 0xCC, 255]);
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
    let last_handled = Cell::new(None);
    let mut open_calls = 0usize;
    let result = capture_clipboard_update_with(
        &pause,
        &suppressor,
        &excluded,
        &last_handled,
        77,
        || (Some(make_source_app("1password.exe", "1Password")), None),
        || {
            open_calls += 1;
            Some(())
        },
        |()| 77,
        |()| unreachable!("privacy flags must not run for excluded app"),
        |()| unreachable!("payload capture must not run for excluded app"),
    );
    assert!(result.is_none());
    assert_eq!(
        open_calls, 0,
        "OpenClipboard must not be called for excluded apps"
    );

    // Also verify strict step ordering for non-excluded apps:
    // source_app -> open_clipboard -> post_open_seq -> privacy_flags -> read_capture.
    let order = std::cell::RefCell::new(Vec::new());
    let captured = capture_clipboard_update_with(
        &pause,
        &suppressor,
        &excluded,
        &last_handled,
        78,
        || {
            order.borrow_mut().push("source_app");
            (Some(make_source_app("notepad.exe", "Notepad")), None)
        },
        || {
            order.borrow_mut().push("open_clipboard");
            Some(())
        },
        |()| {
            order.borrow_mut().push("post_open_seq");
            78
        },
        |()| {
            order.borrow_mut().push("privacy_flags");
            PrivacyFormatFlags::default()
        },
        |()| {
            order.borrow_mut().push("read_capture");
            make_text_capture("hello")
        },
    );
    assert!(captured.is_some());
    assert_eq!(last_handled.get(), Some(78));
    assert_eq!(
        order.into_inner(),
        vec![
            "source_app",
            "open_clipboard",
            "post_open_seq",
            "privacy_flags",
            "read_capture"
        ]
    );

    // Duplicate WM_CLIPBOARDUPDATE for an already-handled sequence is ignored immediately.
    let duplicate = capture_clipboard_update_with(
        &pause,
        &suppressor,
        &excluded,
        &last_handled,
        78,
        || unreachable!("duplicate sequence must short-circuit before resolving app"),
        || -> Option<()> { unreachable!("duplicate sequence must not open clipboard") },
        |()| unreachable!("duplicate sequence must not read post-open sequence"),
        |()| unreachable!("duplicate sequence must not read privacy"),
        |()| unreachable!("duplicate sequence must not read capture"),
    );
    assert!(duplicate.is_none());
}

#[test]
fn test_dual_window_exclusion_blocks_when_either_owner_or_foreground_is_excluded() {
    let pause = AtomicBool::new(false);
    let suppressor = SelfWriteSuppressor::new();
    let excluded = vec![ExeName::parse("1Password.exe").expect("valid exe")];

    // Case 1: Clipboard owner is excluded even though foreground window is not (e.g., browser
    // autofill or background password-manager copy).
    let last_1 = Cell::new(None);
    let res_owner_excluded = capture_clipboard_update_with(
        &pause,
        &suppressor,
        &excluded,
        &last_1,
        101,
        || {
            (
                Some(make_source_app("1password.exe", "1Password")),
                Some(make_source_app("chrome.exe", "Chrome")),
            )
        },
        || -> Option<()> { unreachable!("excluded owner must short-circuit before OpenClipboard") },
        |()| 101,
        |()| unreachable!("must not read privacy"),
        |()| unreachable!("must not read capture"),
    );
    assert!(res_owner_excluded.is_none());

    // Case 2: Foreground window is excluded even though clipboard owner is different.
    let last_2 = Cell::new(None);
    let res_fg_excluded = capture_clipboard_update_with(
        &pause,
        &suppressor,
        &excluded,
        &last_2,
        102,
        || {
            (
                Some(make_source_app("chrome.exe", "Chrome")),
                Some(make_source_app("1Password.exe", "1Password")),
            )
        },
        || -> Option<()> {
            unreachable!("excluded foreground must short-circuit before OpenClipboard")
        },
        |()| 102,
        |()| unreachable!("must not read privacy"),
        |()| unreachable!("must not read capture"),
    );
    assert!(res_fg_excluded.is_none());
}

#[test]
fn test_post_open_sequence_mismatch_releases_lock_and_rechecks_new_owner() {
    struct DropCounter<'a>(&'a Cell<usize>);
    impl Drop for DropCounter<'_> {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    let pause = AtomicBool::new(false);
    let suppressor = SelfWriteSuppressor::new();
    let excluded = vec![ExeName::parse("1Password.exe").expect("valid exe")];
    let last_handled = Cell::new(None);
    let drops = Cell::new(0usize);
    let mut resolve_calls = 0usize;
    let mut open_calls = 0usize;

    // Sequence 200 initially looks like Notepad, but by the time OpenClipboard succeeds,
    // 1Password has overwritten the clipboard with sequence 201. The watcher must drop the lock,
    // re-resolve source apps for sequence 201, and reject capture without reading payload.
    let res = capture_clipboard_update_with(
        &pause,
        &suppressor,
        &excluded,
        &last_handled,
        200,
        || {
            resolve_calls += 1;
            if resolve_calls == 1 {
                (Some(make_source_app("notepad.exe", "Notepad")), None)
            } else {
                // Lock from attempt 1 must already have been released before re-resolving.
                assert_eq!(drops.get(), 1);
                (Some(make_source_app("1password.exe", "1Password")), None)
            }
        },
        || {
            open_calls += 1;
            Some(DropCounter(&drops))
        },
        |_| 201,
        |_| unreachable!("stale sequence must not read privacy or content"),
        |_| unreachable!("stale sequence must not read clipboard payload"),
    );

    assert!(res.is_none());
    assert_eq!(resolve_calls, 2);
    assert_eq!(open_calls, 1);
    assert_eq!(drops.get(), 1);
    assert_eq!(last_handled.get(), Some(201));

    // Also verify bounded retry drops cleanly if the clipboard never stabilizes.
    let last_mutating = Cell::new(None);
    let mut next_seq = 300u32;
    let mut mutating_opens = 0usize;
    let unstable = capture_clipboard_update_with(
        &pause,
        &suppressor,
        &excluded,
        &last_mutating,
        300,
        || (Some(make_source_app("notepad.exe", "Notepad")), None),
        || {
            mutating_opens += 1;
            Some(())
        },
        |()| {
            next_seq += 1;
            next_seq
        },
        |()| unreachable!("continuously mutating sequence must not read privacy"),
        |()| unreachable!("continuously mutating sequence must not read capture"),
    );
    assert!(unstable.is_none());
    assert_eq!(mutating_opens, 3);
}
