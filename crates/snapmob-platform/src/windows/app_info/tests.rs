// Creating a message-only test window requires Win32 CreateWindowExW FFI.
#![allow(unsafe_code)]

use std::{ffi::OsStr, fs, path::Path};

use image::{ImageBuffer, Rgba};
use snapmob_core::ports::AppInfoProvider;
use windows::{
    Win32::{
        Foundation::HINSTANCE,
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{CreateWindowExW, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE},
    },
    core::w,
};

use super::{
    WinAppInfoProvider, source_app_from_exe_path,
    uwp::{
        MAX_MANIFEST_BYTES, parse_appx_logo_from_manifest_xml, resolve_appx_logo_variant_in_dir,
        score_appx_logo_qualifiers,
    },
};
use crate::windows::{WindowTarget, raii::OwnedHwnd};

#[test]
fn test_parse_appx_logo_from_manifest_xml() {
    let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
         xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10">
  <!-- <uap:VisualElements Square44x44Logo="Assets\CommentedOut.png" /> -->
  <Applications>
    <Application Id="App" Executable="CalculatorApp.exe">
      <uap:VisualElements
          DisplayName="ms-resource:AppName"
          Square150x150Logo="Assets\CalculatorMedTile.png"
          Square44x44Logo="Assets\CalculatorAppList.png">
      </uap:VisualElements>
    </Application>
  </Applications>
</Package>"#;
    assert_eq!(
        parse_appx_logo_from_manifest_xml(xml).as_deref(),
        Some(r"Assets\CalculatorAppList.png")
    );

    let single_quoted = r"<uap:VisualElements Square44x44Logo = 'Assets\App.png' />";
    assert_eq!(
        parse_appx_logo_from_manifest_xml(single_quoted).as_deref(),
        Some(r"Assets\App.png")
    );

    for unsafe_xml in [
        r#"<uap:VisualElements Square44x44Logo="..\outside.png" />"#,
        r#"<uap:VisualElements Square44x44Logo="C:\abs.png" />"#,
        r#"<uap:VisualElements Square44x44Logo="\root.png" />"#,
    ] {
        assert_eq!(
            parse_appx_logo_from_manifest_xml(unsafe_xml),
            None,
            "unsafe manifest path must be rejected: {unsafe_xml}"
        );
    }
}

#[test]
fn test_appx_manifest_scaled_logo_fallback_extracts_32x32_rgba() {
    let temp = tempfile::tempdir().expect("tempdir");
    let assets = temp.path().join("Assets");
    fs::create_dir_all(&assets).expect("create Assets dir");
    fs::write(
        temp.path().join("AppxManifest.xml"),
        r#"<Package><Applications><Application><uap:VisualElements Square44x44Logo="Assets\Logo.png" /></Application></Applications></Package>"#,
    )
    .expect("write AppxManifest.xml");
    // Dummy exe file with no embedded Win32 icon so AppxManifest fallback runs.
    let fake_exe = temp.path().join("DemoUwp.exe");
    fs::write(&fake_exe, b"not-a-pe-executable").expect("write dummy exe");

    // Write two MRT variants: contrast-black and targetsize-32_altform-unplated.
    let contrast_img: ImageBuffer<Rgba<u8>, Vec<u8>> =
        ImageBuffer::from_pixel(44, 44, Rgba([0, 0, 0, 255]));
    contrast_img
        .save(assets.join("Logo.scale-100_contrast-black.png"))
        .expect("save contrast variant");

    let unplated_img: ImageBuffer<Rgba<u8>, Vec<u8>> =
        ImageBuffer::from_pixel(44, 44, Rgba([10, 200, 120, 255]));
    unplated_img
        .save(assets.join("Logo.targetsize-32_altform-unplated.png"))
        .expect("save targetsize variant");

    let provider = WinAppInfoProvider::new();
    let extracted = provider
        .extract_icon_rgba_32(&fake_exe)
        .expect("AppxManifest fallback succeeds")
        .expect("returns 32x32 RGBA icon");
    assert_eq!((extracted.width(), extracted.height()), (32, 32));
    // Should pick the green unplated variant over the contrast-black variant.
    assert_eq!(&extracted.rgba()[..4], &[10, 200, 120, 255]);
}

#[test]
fn test_resolve_appx_logo_variant_does_not_panic_on_exact_stem_dot_ext() {
    let temp = tempfile::tempdir().expect("tempdir");
    let assets = temp.path().join("Assets");
    fs::create_dir_all(&assets).expect("create Assets dir");
    // Simulates a case-sensitive folder or TOCTOU where `logo.png` is visited by read_dir.
    fs::write(assets.join("logo.png"), b"not-empty").expect("write lowercase exact file");
    fs::write(assets.join("Logo.scale-100.png"), b"not-empty").expect("write scaled variant");

    let chosen = resolve_appx_logo_variant_in_dir(&assets, "Logo", "png")
        .expect("should select valid qualified variant without panicking");
    assert_eq!(
        chosen.file_name().and_then(OsStr::to_str),
        Some("Logo.scale-100.png")
    );

    let only_exact = tempfile::tempdir().expect("tempdir");
    fs::write(only_exact.path().join("logo.png"), b"not-empty").expect("write exact file");
    assert_eq!(
        resolve_appx_logo_variant_in_dir(only_exact.path(), "Logo", "png"),
        None
    );
}

#[test]
fn test_score_appx_logo_qualifiers_saturates_large_values() {
    let huge_scale = score_appx_logo_qualifiers("scale-100000000");
    let normal_scale = score_appx_logo_qualifiers("scale-100");
    assert!(
        normal_scale < huge_scale,
        "normal scale-100 ({normal_scale}) must rank better than huge scale ({huge_scale})"
    );

    let huge_target = score_appx_logo_qualifiers("targetsize-2147483647");
    let exact_target = score_appx_logo_qualifiers("targetsize-32_altform-unplated");
    assert!(exact_target < huge_target);

    let temp = tempfile::tempdir().expect("tempdir");
    fs::write(temp.path().join("Logo.scale-100000000.png"), b"a").expect("write huge scale");
    fs::write(temp.path().join("Logo.scale-100.png"), b"b").expect("write normal scale");
    let chosen = resolve_appx_logo_variant_in_dir(temp.path(), "Logo", "png")
        .expect("selects variant without overflowing");
    assert_eq!(
        chosen.file_name().and_then(OsStr::to_str),
        Some("Logo.scale-100.png")
    );
}

#[test]
fn test_extract_icon_falls_through_on_non_png_or_unreadable_appx_logo() {
    let temp = tempfile::tempdir().expect("tempdir");
    let assets = temp.path().join("Assets");
    fs::create_dir_all(&assets).expect("create Assets dir");
    fs::write(
        temp.path().join("AppxManifest.xml"),
        r#"<Package><Applications><Application><uap:VisualElements Square44x44Logo="Assets\Logo.jpg" /></Application></Applications></Package>"#,
    )
    .expect("write AppxManifest.xml");
    // Non-PNG bytes cause Tier 2 (AppxManifest) PNG decode to fail; Tier 3 (SHGetFileInfoW)
    // must still succeed rather than aborting with Err.
    fs::write(assets.join("Logo.jpg"), b"\xFF\xD8\xFF\xE0not-a-png").expect("write jpg");
    let fake_exe = temp.path().join("DemoNonPng.exe");
    fs::write(&fake_exe, b"not-a-pe-executable").expect("write dummy exe");

    let provider = WinAppInfoProvider::new();
    let extracted = provider
        .extract_icon_rgba_32(&fake_exe)
        .expect("non-PNG Appx logo must fall through to shell icon tier")
        .expect("shell icon fallback returns 32x32 RGBA icon");
    assert_eq!((extracted.width(), extracted.height()), (32, 32));

    // Also test an oversized AppxManifest.xml (> 512 KiB) falling through cleanly.
    let oversized = tempfile::tempdir().expect("tempdir");
    fs::write(
        oversized.path().join("AppxManifest.xml"),
        vec![b' '; usize::try_from(MAX_MANIFEST_BYTES + 64).expect("fits usize")],
    )
    .expect("write oversized manifest");
    let exe2 = oversized.path().join("DemoBigManifest.exe");
    fs::write(&exe2, b"not-a-pe-executable").expect("write dummy exe");
    let extracted2 = provider
        .extract_icon_rgba_32(&exe2)
        .expect("oversized AppxManifest must fall through to shell icon tier")
        .expect("shell icon fallback returns 32x32 RGBA icon");
    assert_eq!((extracted2.width(), extracted2.height()), (32, 32));
}

#[test]
fn test_current_process_info_and_icon() {
    let provider = WinAppInfoProvider::new();
    let current = provider
        .source_app_for_pid(std::process::id())
        .expect("current process lookup succeeds")
        .expect("current process returns SourceAppInfo");
    assert!(
        current
            .exe_name
            .as_str()
            .to_ascii_lowercase()
            .ends_with(".exe")
    );
    assert_ne!(current.display_name.trim(), "");
    assert!(current.exe_path.is_some());
    assert!(current.icon_key.as_deref().is_some_and(|k| !k.is_empty()));

    // Also test source_app(Some(&WindowTarget)) with a live message-only window owned by this process.
    // SAFETY: Current module handle and built-in STATIC class are valid for a message-only window.
    let hwnd = unsafe {
        let module = GetModuleHandleW(None).expect("module handle");
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("SnapMOBTestWindow"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(HINSTANCE(module.0)),
            None,
        )
        .expect("create message-only test window")
    };
    // SAFETY: `hwnd` was just created on this test thread and is dropped before thread exit.
    let owned_hwnd = unsafe { OwnedHwnd::new(hwnd) }.expect("non-null test HWND");
    let target = WindowTarget::from_hwnd(owned_hwnd.raw()).expect("WindowTarget from HWND");
    let via_window = provider
        .source_app(Some(&target))
        .expect("source_app(Some(&target)) succeeds")
        .expect("source_app resolves current process");
    assert_eq!(via_window.exe_name, current.exe_name);
    drop(owned_hwnd);

    let explorer = Path::new(r"C:\Windows\explorer.exe");
    if explorer.exists() {
        let explorer_info =
            source_app_from_exe_path(explorer.to_path_buf()).expect("explorer SourceAppInfo");
        assert_eq!(explorer_info.exe_name.as_str(), "explorer.exe");
        assert_ne!(explorer_info.display_name.trim(), "");

        let icon = provider
            .extract_icon_rgba_32(explorer)
            .expect("explorer icon extraction succeeds")
            .expect("explorer.exe has an icon");
        assert_eq!((icon.width(), icon.height()), (32, 32));
        assert!(
            icon.rgba().chunks_exact(4).any(|px| px[3] > 0),
            "extracted icon must contain visible pixels"
        );
    }
}
