# RayMOB Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use `superpowers:subagent-driven-development` (recommended) or `superpowers:executing-plans` to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Xây dựng ứng dụng desktop Windows 11 thuần Rust **RayMOB** (`raymob.exe`, `MOB.RayMOB`) tái tạo trọn vẹn trải nghiệm Raycast Clipboard History với kiến trúc Hexagonal, lưu trữ mã hóa cục bộ, phím tắt `Win+V` không sửa Registry và đóng gói bộ cài Windows MSI (WiX).

**Architecture:** Virtual Cargo Workspace tại `c:\MyProject\desktop-app\raymob\` theo mô hình Hexagonal (Ports & Adapters) một chiều: `raymob-core` giữ domain model, dịch vụ nghiệp vụ và toàn bộ Port traits (`#![forbid(unsafe_code)]`); `raymob-storage` (`#![forbid(unsafe_code)]`) cài đặt SQLite bundled + AEAD `chacha20poly1305` + blob/icon cache; `raymob-platform` cô lập toàn bộ Win32 API sau RAII guards và `// SAFETY:`; `raymob` là Composition Root + giao diện GPUI + `gpui-tray`, kèm `xtask` và `packaging/wix` để đóng gói MSI. Phase 1 chạy một cổng Go/No-Go kiểm chứng GPUI trên Windows 11 thật trước khi dựng giao diện đầy đủ.

**Tech Stack:** Rust (`edition = "2024"`, `rust-version = "1.85"`, `x86_64-pc-windows-msvc`), GPUI + `gpui-component` (`gpui-kit`) + `gpui-tray`, `windows` (Win32/DWM/DPAPI), `rusqlite` (`bundled`), `chacha20poly1305`, `hmac`/`sha2`, `zeroize`, `nucleo-matcher`, `unicode-normalization`, `crossbeam-channel`, `parking_lot`, `thiserror`, `anyhow`, `toml`/`serde`, `image`, WiX Toolset (v4/v5).

**Spec:** `c:\MyProject\desktop-app\raymob\docs\specs\2026-12-18-raymob-design.md`

---

## Global Constraints

- **Thư mục dự án:** `c:\MyProject\desktop-app\raymob\` (tách biệt khỏi thư mục cha `desktop-app\`).
- **Định danh thống nhất:** `APP_NAME = "RayMOB"`, `BINARY_NAME = "raymob"`, `APP_USER_MODEL_ID = "MOB.RayMOB"`, Single Instance Mutex `Local\MOB.RayMOB.SingleInstance`, cấu hình `%APPDATA%\RayMOB\config.toml`, dữ liệu `%LOCALAPPDATA%\RayMOB\` (`history.db`, `master.key`, `blobs\`, `icons\`).
- **Toolchain & Edition:** `edition = "2024"`, `rust-version = "1.85"` (hoặc tối thiểu theo GPUI), target `x86_64-pc-windows-msvc`, bắt buộc cài Visual Studio C++ Build Tools + Windows 11 SDK + `CMake` + `WiX`.
- **Workspace Lints & Kỷ luật Rust (`.agents/skills`):** `[workspace.lints.rust] unsafe_code = "warn"`, `[workspace.lints.clippy] all = "warn", pedantic = "warn"`; `#![forbid(unsafe_code)]` ở `raymob-core` và `raymob-storage`; mọi khối `unsafe` ở `raymob-platform` bắt buộc có `// SAFETY:`, cấm `static mut`, bọc `catch_unwind` ở mọi callback FFI (`WH_KEYBOARD_LL`, `WndProc`), bọc mọi Win32 handle và `OpenClipboard` bằng RAII `Drop` guard.
- **Lỗi & Quy ước:** `thiserror` ở `raymob-core`, `raymob-storage`, `raymob-platform`; `anyhow` ở `raymob` và `xtask`; không `.unwrap()` trong mã sản phẩm; không tiền tố `get_` cho getter; dùng `std::sync::OnceLock`/`LazyLock`, `crossbeam::channel`, `parking_lot::Mutex`, `Atomic*`.
- **Phạm vi sản phẩm:** 100% offline (0 kết nối mạng); UI hoàn toàn bằng **tiếng Anh** khớp thuật ngữ Raycast (không i18n) nhưng hỗ trợ hiển thị, gõ IME (UniKey/EVKey/Telex) và tìm kiếm tiếng Việt có dấu/không dấu; không lưu Rich Text/HTML/RTF (không có `prefer_plain_text`); không OCR/QR, không Edit Content/Rename Entry, không launcher/snippets/plugins.
- **Ngưỡng tài nguyên & Cổng Go/No-Go Phase 1:** RAM nền mục tiêu 20–40 MB (tối đa ~50 MB khi giữ cửa sổ ấm mở <50 ms), tìm kiếm <5 ms với 5.000 mục; nếu GPUI không vượt cổng Phase 1 (IME, không chớp trắng, không bật Start Menu, không fork/vá GPUI, RAM <= ~50 MB) thì chuyển tầng `crates/raymob` sang Slint (Phương án A).
- **Cổng chất lượng cuối mỗi task:** `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.

---

## Review Focus

Năm tình huống biên thực tế trên Windows mà spec hàm ý nhưng dễ bị bỏ sót nếu không có bài kiểm thử riêng (mỗi mục đã được gắn test cụ thể vào task sở hữu bên dưới):

1. **Vòng lặp tự bắt clipboard khi RayMOB Copy/Paste (`Task 6`):** Khi RayMOB ghi lại mục cũ lên clipboard hệ thống, Windows bắn `WM_CLIPBOARDUPDATE` bất đồng bộ; cơ chế chặn tự ghi phải bỏ qua đúng sự kiện đó để không tăng sai `times_copied` hay tạo vòng lặp.
2. **Tranh chấp khóa `OpenClipboard` khi copy liên tiếp tốc độ cao (`Task 6`):** Excel, trình duyệt và công cụ chụp màn hình thường giữ khóa clipboard trong vài chục mili-giây khi bắn `WM_CLIPBOARDUPDATE`; bộ đọc phải retry có giới hạn thời gian ngắn và luôn nhả khóa qua RAII guard thay vì làm rơi mất lượt copy.
3. **Payload quá cỡ hoặc bất thường (`Task 2`, `Task 4`):** Ảnh vượt `max_image_mb` (25 MB), đoạn text dài hàng MB (ví dụ file JSON minify 5 MB), hoặc `CF_HDROP` chứa đường dẫn rỗng/đã xóa không được làm tràn RAM, treo chỉ mục tìm kiếm (chỉ index tối đa 64 KB/mục trong RAM nhưng giữ đủ payload trong DB) hay sập ứng dụng.
4. **Hỏng file `config.toml` hoặc mất đồng bộ DPAPI `master.key` lúc khởi động (`Task 3`, `Task 4`):** Nếu file cấu hình sai cú pháp/vượt biên hoặc `master.key` không thể giải mã (đổi SID/hỏng file), ứng dụng phải sao lưu file hỏng sang `.bak`, khôi phục trạng thái an toàn mặc định và trả cảnh báo có cấu trúc thay vì panic lúc mở máy.
5. **Đa màn hình lệch DPI và cửa sổ đích `previous_hwnd` đã đóng trước khi dán (`Task 6`):** Trên hai màn hình khác DPI (ví dụ 150% và 100%), phép căn giữa phải kẹp gọn trong `rcWork` (không tràn Taskbar); nếu `previous_hwnd` đã đóng hoặc không còn hợp lệ trước lúc nhấn `Enter`, `PasteEngine` phải giữ nội dung trong clipboard và báo trạng thái thay vì bắn `Ctrl+V` mù vào một cửa sổ ngẫu nhiên.

---

## File Structure Map

```text
c:\MyProject\desktop-app\raymob\
├── Cargo.toml
├── Cargo.lock
├── rust-toolchain.toml
├── .gitignore
├── .editorconfig
├── LICENSE
├── README.md
├── assets/
│   ├── icons/
│   │   ├── raymob.ico
│   │   ├── tray_normal.png
│   │   ├── tray_paused.png
│   │   └── types/ (text.svg, link.svg, email.svg, color.svg, image.svg, file.svg)
│   └── manifest/
│       └── raymob.exe.manifest
├── crates/
│   ├── raymob-core/
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── error.rs
│   │       ├── domain/ (mod.rs, types.rs, item.rs, classifier.rs, dedup.rs)
│   │       ├── ports/ (mod.rs)
│   │       ├── services/ (mod.rs, search.rs, retention.rs, clipboard.rs)
│   │       └── config/ (mod.rs, schema.rs, store.rs)
│   ├── raymob-storage/
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── error.rs
│   │       ├── crypto.rs
│   │       ├── sqlite/ (mod.rs, migrations.rs, repo.rs)
│   │       ├── blobs.rs
│   │       └── icons.rs
│   ├── raymob-platform/
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── error.rs
│   │       └── windows/
│   │           ├── mod.rs
│   │           ├── raii.rs
│   │           ├── dpapi.rs
│   │           ├── single_instance.rs
│   │           ├── startup.rs
│   │           ├── shell.rs
│   │           ├── app_info.rs
│   │           ├── clipboard.rs
│   │           ├── hotkey.rs
│   │           ├── paste.rs
│   │           └── window_ctrl.rs
│   └── raymob/
│       ├── Cargo.toml
│       ├── build.rs
│       └── src/
│           ├── main.rs
│           ├── coordinator.rs
│           ├── tray.rs
│           └── ui/
│               ├── mod.rs
│               ├── theme.rs
│               ├── components/
│               │   ├── mod.rs
│               │   ├── search_bar.rs
│               │   ├── clip_list.rs
│               │   ├── preview_pane.rs
│               │   ├── metadata_pane.rs
│               │   ├── footer_bar.rs
│               │   ├── type_filter_popover.rs
│               │   ├── action_panel.rs
│               │   ├── confirm_dialog.rs
│               │   └── hotkey_recorder.rs
│               └── views/
│                   ├── mod.rs
│                   ├── main_popup.rs
│                   └── settings.rs
├── xtask/
│   ├── Cargo.toml
│   └── src/main.rs
└── packaging/
    └── wix/
        └── raymob.wxs
```

---

## Tasks

### Task 0: Cài đặt Toolchain Windows 11 & Khởi tạo Virtual Cargo Workspace

**Files:**
- Create: `Cargo.toml`
- Create: `rust-toolchain.toml`
- Create: `.gitignore`
- Create: `.editorconfig`
- Create: `LICENSE`
- Create: `crates/raymob-core/Cargo.toml`, `crates/raymob-core/src/lib.rs`
- Create: `crates/raymob-storage/Cargo.toml`, `crates/raymob-storage/src/lib.rs`
- Create: `crates/raymob-platform/Cargo.toml`, `crates/raymob-platform/src/lib.rs`
- Create: `crates/raymob/Cargo.toml`, `crates/raymob/src/main.rs`
- Create: `xtask/Cargo.toml`, `xtask/src/main.rs`

**Interfaces:**
- Consumes: Spec `docs/specs/2026-12-18-raymob-design.md`
- Produces: Workspace biên dịch sạch 5 crate (`raymob-core`, `raymob-storage`, `raymob-platform`, `raymob`, `xtask`) với lint chung (`edition = "2024"`, `unsafe_code = "warn"`, `clippy::all` + `clippy::pedantic`) và `#![forbid(unsafe_code)]` trên `raymob-core`, `raymob-storage`.

- [ ] **Step 1: Kiểm tra và cài đặt toolchain Windows 11 còn thiếu**

Kiểm tra `rustc`, `cargo`, `cmake`, `cl.exe` (VS Build Tools + Windows 11 SDK) và `wix`. Nếu thiếu trên máy phát triển, cài qua `winget` (hoặc hướng dẫn người dùng xác nhận UAC cho VS Build Tools):
- `Rustlang.Rustup` (cài target `x86_64-pc-windows-msvc`, `rustfmt`, `clippy`)
- `Microsoft.VisualStudio.2022.BuildTools` (workload `Microsoft.VisualStudio.Workload.VCTools`, gồm MSVC + Windows 11 SDK)
- `Kitware.CMake`
- `WiXToolset.WiXCLI` (WiX v4/v5)

Run: `rustc --version; cargo --version; cmake --version; wix --version`
Expected: Tất cả trả mã thoát 0, `rustc >= 1.85.0` target `x86_64-pc-windows-msvc`.

- [ ] **Step 2: Khởi tạo file gốc workspace và khung 5 crate**

Tạo `Cargo.toml` dạng virtual workspace (`resolver = "3"`), khai báo `[workspace.package]` (`edition = "2024"`, `rust-version = "1.85"`, `license = "Apache-2.0"`, `version = "0.1.0"`), `[workspace.lints.rust]` (`unsafe_code = "warn"`), `[workspace.lints.clippy]` (`all = "warn"`, `pedantic = "warn"`), và `[workspace.dependencies]` cho các phụ thuộc chung (`thiserror`, `anyhow`, `serde`, `toml`, `crossbeam-channel`, `parking_lot`, `zeroize`, `tracing`, `tracing-subscriber`).
Tạo `rust-toolchain.toml` khóa `channel = "stable"`, `components = ["rustfmt", "clippy"]`, `targets = ["x86_64-pc-windows-msvc"]`.
Tạo `.gitignore` (bỏ qua `/target/`, `*.msi`, `*.wixpdb`, nhưng **KHÔNG** bỏ qua `Cargo.lock` vì đây là ứng dụng binary; giữ nguyên `.agents/` và `skills-lock.json` theo hiện trạng repo).
Tạo `crates/raymob-core/src/lib.rs` và `crates/raymob-storage/src/lib.rs` với `#![forbid(unsafe_code)]` ở dòng đầu.

- [ ] **Step 3: Xác minh workspace biên dịch và qua cổng lint**

Run: `cargo fmt --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: Tất cả PASS, 0 warning, `Cargo.lock` được sinh ra.

- [ ] **Step 4: Commit tài liệu thiết kế và khung workspace**

Run: `git add docs/ Cargo.toml Cargo.lock rust-toolchain.toml .gitignore .editorconfig LICENSE crates/ xtask/; git commit -m "chore: bootstrap RayMOB Hexagonal Cargo workspace and spec"`
Expected: Commit sạch trên branch hiện tại.

---

### Task 1: Phase 1 Go/No-Go Gate — Vỏ GPUI + `gpui-tray` + `Win+V` + Mica + IME Tiếng Việt

**Files:**
- Create: `assets/manifest/raymob.exe.manifest`
- Create: `assets/icons/raymob.ico` (placeholder đa phân giải hợp lệ cho Phase 1, thay bản hoàn thiện ở Task 9)
- Create: `crates/raymob/build.rs`
- Create: `crates/raymob-platform/src/windows/raii.rs`
- Create: `crates/raymob-platform/src/windows/hotkey.rs` (bản lõi `WH_KEYBOARD_LL` cho `Win+V`)
- Create: `crates/raymob-platform/src/windows/window_ctrl.rs` (bản lõi `WS_EX_TOOLWINDOW`, `DWMWA_WINDOW_CORNER_PREFERENCE`, `DWMWA_SYSTEMBACKDROP_TYPE`, `ShowWindow`)
- Modify: `Cargo.toml`, `crates/raymob/Cargo.toml`, `crates/raymob-platform/Cargo.toml`
- Modify: `crates/raymob/src/main.rs`

**Interfaces:**
- Consumes: Workspace từ Task 0.
- Produces: Phiên bản GPUI + `gpui-component` (`gpui-kit`) + `gpui-tray` đã được kiểm chứng biên dịch và khóa trong `Cargo.lock`; xác nhận Go/No-Go bằng số đo thực tế trên Windows 11 trước khi dựng UI đầy đủ.

- [ ] **Step 1: Khảo sát và khóa cặp crate GPUI tương thích trên crates.io**

Chạy `cargo search` kiểm tra phiên bản ổn định mới nhất của `gpui-kit`, `gpui`, `gpui-component`, `gpui-tray` trên crates.io; chọn cặp tương thích không trùng phiên bản `gpui` kép, thêm vào `[workspace.dependencies]` và cấu hình `crates/raymob/Cargo.toml`.

- [ ] **Step 2: Tạo Windows Application Manifest (`ComCtl32 v6` + `PerMonitorV2`) và `crates/raymob/build.rs`**

Tạo `assets/manifest/raymob.exe.manifest` với định danh assembly `MOB.RayMOB`, `Microsoft.Windows.Common-Controls` v6 và `<dpiAwareness>PerMonitorV2</dpiAwareness>`.
Viết `crates/raymob/build.rs` dùng `winresource` nhúng `raymob.ico` và thông tin phiên bản (`ProductName = "RayMOB"`, `FileDescription = "RayMOB Clipboard History"`) trên target Windows. GPUI đã cung cấp manifest ID `1` khi liên kết. Dùng `mt.exe` của Windows SDK để thay tài nguyên này trên bản sao sau khi build, theo Step 5.

- [ ] **Step 3: Viết unit test cho cấu trúc khóa phím `Win+V` và RAII guard**

Trong `crates/raymob-platform/src/windows/hotkey.rs`: định nghĩa `RawKeyChord { pub win: bool, pub ctrl: bool, pub alt: bool, pub shift: bool, pub vk: u32 }` (tự chứa ở Phase 1, sẽ ánh xạ từ `raymob_core::domain::HotkeyChord` ở Task 6) và viết test `test_win_v_chord_matches_only_exact_modifiers` kiểm tra hàm thuần `matches_raw_chord(vk: u32, held: ModifiersState, target: RawKeyChord) -> bool` trả `true` với `Win+V` (`0x56`) và `false` khi giữ thêm `Ctrl`/`Shift`/`Alt` hoặc sai phím.

- [ ] **Step 4: Dựng vỏ dọc tối thiểu GPUI + `gpui-tray` + `Win+V` + Mica + 1 ô tìm kiếm**

Trong `crates/raymob-platform/src/windows/`:
- `raii.rs`: `OwnedHhook` (Drop gọi `UnhookWindowsHookEx`), `OwnedHandle` (Drop gọi `CloseHandle`).
- `hotkey.rs`: luồng message loop riêng với `WH_KEYBOARD_LL`, trạng thái đồng bộ bằng `OnceLock` + `parking_lot::Mutex` + `AtomicBool` (không `static mut`), thân callback bọc `std::panic::catch_unwind`, trả `LRESULT(1)` khi khớp `Win+V` và gửi `VK_NONAME` (`0xFF`) triệt Start Menu, đẩy tín hiệu qua `crossbeam::channel`.
- `window_ctrl.rs`: áp `WS_EX_TOOLWINDOW`, gỡ `WS_EX_APPWINDOW`, đặt `DWMWA_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND` và `DWMWA_SYSTEMBACKDROP_TYPE = DWMSBT_MAINWINDOW` (Mica), hỗ trợ `show_centered()` và `hide()`.
Trong `crates/raymob/src/main.rs`: mở cửa sổ frameless GPUI với 1 `Input` (`gpui-component`), đăng ký `gpui-tray` (`Toggle` / `Quit`), kết nối kênh `Win+V` để ẩn/hiện cửa sổ.

- [ ] **Step 5: Chạy kiểm thử tự động và đo kiểm thực tế cổng Go/No-Go trên Windows 11**

Chạy `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings` và `cargo test --workspace`; chỉ tiếp tục khi cả ba lệnh thành công.

Từ thư mục gốc repo, chạy trong Developer PowerShell x64 của Visual Studio để build theo `Cargo.lock`, nhúng và kiểm tra manifest ID `1` trên bản dùng để kiểm thử Phase 1:

```powershell
$ErrorActionPreference = 'Stop'
cargo build --locked --release -p raymob
if ($LASTEXITCODE -ne 0) { throw 'Build RayMOB thất bại.' }

$stage = Join-Path (Get-Location).Path 'target\phase1'
New-Item -ItemType Directory -Path $stage -Force | Out-Null
$exe = Join-Path $stage 'raymob.exe'
Copy-Item -LiteralPath 'target\release\raymob.exe' -Destination $exe -Force
mt.exe -nologo -manifest assets/manifest/raymob.exe.manifest "-outputresource:$exe;#1"
if ($LASTEXITCODE -ne 0) { throw 'Không nhúng được manifest vào bản Phase 1.' }

$extracted = Join-Path $stage 'embedded.manifest'
mt.exe -nologo "-inputresource:$exe;#1" "-out:$extracted"
if ($LASTEXITCODE -ne 0) { throw 'Không đọc được manifest ID 1.' }
[xml]$manifest = Get-Content -LiteralPath $extracted -Raw
$assembly = $manifest.SelectSingleNode("/*[local-name()='assembly']/*[local-name()='assemblyIdentity']")
$controls = $manifest.SelectSingleNode("//*[local-name()='assemblyIdentity'][@name='Microsoft.Windows.Common-Controls']")
$dpi = $manifest.SelectSingleNode("//*[local-name()='dpiAwareness']")
if ($assembly.name -ne 'MOB.RayMOB' -or $controls.version -ne '6.0.0.0' -or $dpi.InnerText -ne 'PerMonitorV2') {
    throw 'Manifest Phase 1 sai định danh, phiên bản Common Controls hoặc cấu hình DPI.'
}
```

Sau khi kiểm tra thành công, giữ nguyên `target\release\raymob.exe` và chạy `.\target\phase1\raymob.exe` để đo trực tiếp 4 tiêu chí bắt buộc của Spec Mục 6.1:
1. Gõ tiếng Việt qua UniKey / EVKey / Windows Telex trong ô Input: không lặp chữ, không mất dấu.
2. Bấm `Win+V` nhiều lần: hiện cửa sổ <50 ms, không chớp nền trắng, không hiện Taskbar/`Alt+Tab`, không bật Start Menu; thoát app là `Win+V` Windows hoạt động lại ngay.
3. Không cần fork hay vá mã nguồn crate GPUI.
4. Đo Working Set RAM khi ẩn về tray (Task Manager / PowerShell `(Get-Process raymob).WorkingSet64 / 1MB`): mục tiêu <= 50 MB.

> **Cổng Go/No-Go:** Nếu chỉ riêng Acrylic lỗi -> ghi nhận hạ về Mica/Solid. Nếu bất kỳ 1 trong 4 tiêu chí bắt buộc trên thất bại -> DỪNG kế hoạch GPUI tại đây, báo kết quả đo cho người dùng để chuyển tầng `crates/raymob` sang **Slint (Phương án A)** trước khi tiếp tục Task 7–8.

- [ ] **Step 6: Commit mốc Phase 1 đã qua cổng**

Run: `git add assets/ Cargo.toml Cargo.lock crates/; git commit -m "feat: pass Phase 1 GPUI Windows 11 vertical slice Go/No-Go gate"`
Expected: Commit sạch.

---

### Task 2: `raymob-core` Domain Types, Validated Newtypes, Content Classifier & HMAC Deduplication

**Files:**
- Create: `crates/raymob-core/src/error.rs`
- Create: `crates/raymob-core/src/domain/mod.rs`
- Create: `crates/raymob-core/src/domain/types.rs`
- Create: `crates/raymob-core/src/domain/item.rs`
- Create: `crates/raymob-core/src/domain/classifier.rs`
- Create: `crates/raymob-core/src/domain/dedup.rs`
- Modify: `crates/raymob-core/src/lib.rs`, `crates/raymob-core/Cargo.toml`

**Interfaces:**
- Consumes: Workspace lints từ Task 0.
- Produces:
  - `CoreError` (`thiserror` enum)
  - Newtypes: `ClipId(i64)`, `ContentHash([u8; 32])`, `BlobId(String)`, `EmailAddress(String)`, `HttpUrl(String)`, `ColorValue { raw: String, rgba: [u8; 4] }`, `HotkeyChord { modifiers: Vec<HotkeyModifier>, key: HotkeyKey }`, `ExeName(String)`
  - `ContentType` (`Text`, `Link`, `Email`, `Color`, `Image`, `File`), `TypeFilter` (`All` + 6 loại), `ClipPayload`, `SourceAppInfo`, `ClipItem`, `ClipboardSnapshot`, `ClassifiedClip`
  - `classify_snapshot(snapshot: &ClipboardSnapshot) -> Option<ClassifiedClip>`
  - `compute_content_hash(hmac_key: &[u8; 32], payload: &ClassifiedClip) -> ContentHash`
  - `ClipItem::promote_duplicate(&mut self, source_app: SourceAppInfo, copied_at_ms: i64)`

- [ ] **Step 1: Viết các unit test thất bại cho Newtypes, Classifier 6 bước (gồm ma trận Excel/Office + Review Focus #3) và Dedup**

Trong `crates/raymob-core/src/domain/classifier.rs` (`#[cfg(test)] mod tests`) và `dedup.rs`:
- `test_color_parsing_hex_rgb_hsl`: kiểm tra `#fff`, `#1e1e2e`, `#1e1e2ecc`, `rgb(255, 0, 128)`, `rgba(10, 20, 30, 0.5)`, `hsl(120, 100%, 50%)` -> `ContentType::Color` với `rgba` chính xác; từ chối `#12345`, `rgb(300, 0, 0)`.
- `test_link_and_email_classification`: kiểm tra `https://docs.rs/gpui` -> `Link`, `dev@example.com` -> `Email`, chuỗi có khoảng trắng hoặc nhiều dòng -> `Text`, chuỗi rỗng / toàn khoảng trắng `"\r\n  \t"` -> `None`.
- `test_excel_office_coexistence_prefers_text_over_dib`: `ClipboardSnapshot` có đồng thời `has_unicode_text = true`, `has_dib = true`, `has_office_or_rich_text_formats = true` -> phân loại thành `Text`, không thành `Image`.
- `test_browser_explicit_png_classifies_as_image`: `has_png = true` + `has_unicode_text = false` -> `Image`; `has_hdrop = true` với 3 file -> 1 mục `File` chứa đủ 3 đường dẫn (bỏ đường dẫn rỗng).
- `test_oversized_text_counts_accurately_and_empty_paths_skipped` *(Review Focus #3)*: văn bản 2 MB không panic và đếm chính xác `char_count`/`word_count`; `CF_HDROP` chỉ gồm đường dẫn rỗng trả `None`.
- `test_hmac_dedup_normalization_and_promotion`: cùng 2 file khác thứ tự cho cùng `ContentHash`; khác `ContentType` cùng chuỗi không trùng hash; `promote_duplicate` tăng `times_copied`, cập nhật `last_copied_at` và `source_app`, giữ nguyên `first_copied_at` và `is_pinned`.

- [ ] **Step 2: Chạy test xác nhận chưa biên dịch / thất bại**

Run: `cargo test -p raymob-core`
Expected: FAIL (chưa có các module/hàm).

- [ ] **Step 3: Cài đặt `error.rs` và các module `domain/*`**

- `types.rs`: cài đặt toàn bộ validated newtypes (constructor `parse`/`new` kiểm chứng bất biến, không tiền tố `get_`).
- `item.rs`: `ClipItem` (so sánh `PartialEq` theo `id`), `ClipPayload`, `SourceAppInfo`, `ClipboardSnapshot`, `promote_duplicate`.
- `classifier.rs`: thực thi đúng bảng ưu tiên 6 bước từ Spec Mục 5.2 (bước 1 `CF_HDROP` -> bước 2 `CF_UNICODETEXT` + Office/RichText -> bước 3 `PNG` -> bước 4 `CF_DIB` -> bước 5 `Color` -> `Link` -> `Email` -> `Text` -> bước 6 `None`).
- `dedup.rs`: dùng `hmac` + `sha2` (`Hmac<Sha256>`) với tiền tố phân biệt loại nội dung và đường dẫn file chuẩn hóa đã sắp xếp.

- [ ] **Step 4: Chạy test và clippy pedantic**

Run: `cargo fmt --check; cargo clippy -p raymob-core --all-targets -- -D warnings; cargo test -p raymob-core`
Expected: Tất cả PASS, 0 warning.

- [ ] **Step 5: Commit**

Run: `git add crates/raymob-core/; git commit -m "feat(core): add domain newtypes, 6-type classifier, and HMAC dedup"`
Expected: Commit sạch.

---

### Task 3: `raymob-core` Ports, Tìm kiếm `nucleo` + Tiếng Việt không dấu, Retention, Config TOML & `ClipboardService`

**Files:**
- Create: `crates/raymob-core/src/ports/mod.rs`
- Create: `crates/raymob-core/src/config/mod.rs`
- Create: `crates/raymob-core/src/config/schema.rs`
- Create: `crates/raymob-core/src/config/store.rs`
- Create: `crates/raymob-core/src/services/mod.rs`
- Create: `crates/raymob-core/src/services/search.rs`
- Create: `crates/raymob-core/src/services/retention.rs`
- Create: `crates/raymob-core/src/services/clipboard.rs`
- Modify: `crates/raymob-core/src/lib.rs`, `crates/raymob-core/Cargo.toml`

**Interfaces:**
- Consumes: Toàn bộ kiểu từ Task 2 (`raymob_core::domain::*`, `CoreError`).
- Produces:
  - Port traits trong `raymob_core::ports`: `HistoryRepository`, `BlobStore`, `IconCache`, `SecretStore`, `ClipboardWatcher`, `HotkeyManager`, `PasteEngine`, `AppInfoProvider`, `WindowController`, `StartupManager`, `ShellLauncher` (`open_url(&self, url: &HttpUrl)`, `reveal_in_explorer(&self, path: &Path)`) cùng các enum sự kiện/kết quả (`ClipboardEvent`, `HotkeyEvent`, `PasteMode::{Default, FilePaths}`, `PasteOutcome::{Pasted, CopiedOnly, CopiedElevatedTarget, CopiedTargetGone}`, `DeleteAllScope::{UnpinnedOnly, All}`).
  - `Config` (schema v1 đúng Spec Mục 5.2, không có `prefer_plain_text`), `ThemeMode::{Dark, Light, System}`, `BackdropMode::{Mica, Acrylic, Solid}`, `ConfigStore::load_or_recover(path: &Path) -> Result<LoadedConfig, CoreError>`, `ConfigStore::save_atomic(path: &Path, config: &Config) -> Result<(), CoreError>`.
  - `fold_vietnamese(input: &str) -> String`, `SearchIndex` (`rebuild`, `upsert`, `remove`, `clear`, `query(query: &str, filter: TypeFilter, now_local_date: NaiveDate) -> Vec<SearchSection>`).
  - `RetentionPolicy::evaluate(...) -> Vec<ClipId>` và `ClipboardService<R, B>` (các nghiệp vụ `ingest`, `toggle_pin`, `delete_item`, `delete_all`, `promote_on_recall`, `run_retention`).

- [ ] **Step 1: Viết unit test thất bại cho Search, Retention, Config recovery *(Review Focus #4)* và `ClipboardService`**

- `search.rs` tests:
  - `test_vietnamese_diacritic_folding_and_smart_matching`: `fold_vietnamese("Hóa đơn điện tử Đắk Lắk")` == `"Hoa don dien tu Dak Lak"`; query `"hoa don"` khớp `"Hóa đơn tháng 12"`, query `"hóa đơn"` chỉ khớp bản có dấu (không khớp `"hoa don"`).
  - `test_search_ranking_and_pinned_sections`: query rỗng trả `Pinned` trên cùng rồi `Today`/`Yesterday`/`This Week`/`Earlier` theo `last_copied_at DESC`; query có chữ giữ `Pinned` khớp trên nhóm thường, mỗi nhóm theo điểm khớp giảm dần; `TypeFilter` lọc chính xác; text 2 MB chỉ lưu tối đa 64 KB vào `SearchIndex` *(Review Focus #3)*.
  - `test_search_5000_items_under_5ms`: tạo 5.000 mục mẫu, đo thời gian `query("hoa don", TypeFilter::All, ...)` ở release/test hợp lý (khẳng định trả kết quả đúng và không O(n²)).
- `retention.rs` tests:
  - `test_retention_exempts_pinned_items`: với `max_items = 3` và `retention_days = 90`, mục đã `Pin` cũ 365 ngày không bao giờ bị trả trong danh sách xóa; `retention_days = 0` không xóa theo tuổi.
- `config/store.rs` tests:
  - `test_config_atomic_roundtrip_and_defaults`: mặc định là `Win+V`, 90 ngày, 5.000 mục, 25 MB, `dark`, `mica`, 4 app mật khẩu mặc định, `launch_at_startup = false`, không có `prefer_plain_text`.
  - `test_corrupted_config_backs_up_and_recovers_defaults` *(Review Focus #4)*: ghi TOML lỗi vào `config.toml`, gọi `load_or_recover` -> tạo file `config.toml.bak`, trả về `Config::default()` kèm `recovered_from_backup = true`.
- `clipboard.rs` tests (dùng in-memory mock `HistoryRepository` & `BlobStore`):
  - `test_ingest_dedup_and_retention_cleans_blobs`: nạp ảnh trùng -> tăng `times_copied` không ghi blob mới; nạp vượt `max_items` -> xóa mục cũ nhất chưa Pin và gọi `BlobStore::delete` đúng `BlobId`.

- [ ] **Step 2: Chạy test xác nhận thất bại**

Run: `cargo test -p raymob-core`
Expected: FAIL.

- [ ] **Step 3: Cài đặt `ports/`, `config/`, `services/`**

- `ports/mod.rs`: định nghĩa các trait hẹp, rõ ràng, không lộ kiểu Win32 hay GPUI.
- `services/search.rs`: dùng `unicode-normalization` (NFD bỏ combining marks + map `đ`/`Đ` thành `d`/`D`) và `nucleo-matcher` (`Config::DEFAULT`), cắt chuỗi index text tối đa 64 KB ở biên ký tự UTF-8 hợp lệ.
- `services/retention.rs` & `services/clipboard.rs`: thực thi đúng quy tắc bảo vệ Pin và dọn blob.
- `config/store.rs`: ghi file tạm cùng thư mục rồi `std::fs::rename` (hoặc thay thế nguyên tử trên Windows) và cơ chế sao lưu `.bak` khi parse lỗi.

- [ ] **Step 4: Chạy test và clippy pedantic**

Run: `cargo fmt --check; cargo clippy -p raymob-core --all-targets -- -D warnings; cargo test -p raymob-core`
Expected: Tất cả PASS, 0 warning.

- [ ] **Step 5: Commit**

Run: `git add crates/raymob-core/; git commit -m "feat(core): add Hexagonal ports, Vietnamese fuzzy search, retention, and atomic TOML config"`
Expected: Commit sạch.

---

### Task 4: `raymob-storage` Mã hóa AEAD Thuần Rust, SQLite Bundled, Blob Ảnh Mã hóa & Icon/Thumbnail Cache

**Files:**
- Create: `crates/raymob-storage/src/error.rs`
- Create: `crates/raymob-storage/src/crypto.rs`
- Create: `crates/raymob-storage/src/sqlite/mod.rs`
- Create: `crates/raymob-storage/src/sqlite/migrations.rs`
- Create: `crates/raymob-storage/src/sqlite/repo.rs`
- Create: `crates/raymob-storage/src/blobs.rs`
- Create: `crates/raymob-storage/src/icons.rs`
- Modify: `crates/raymob-storage/src/lib.rs`, `crates/raymob-storage/Cargo.toml`

**Interfaces:**
- Consumes: `raymob_core::domain::*`, `raymob_core::ports::{HistoryRepository, BlobStore, IconCache, SecretStore}`.
- Produces:
  - `StorageError` (`thiserror` enum, có biến thể riêng cho `MasterKeyUnreadable` / `CiphertextTampered` / `ImageExceedsLimit`)
  - `CryptoBox::open_or_init(key_path: &Path, secret_store: &dyn SecretStore) -> Result<CryptoBox, StorageError>` (với `hmac_key() -> &[u8; 32]`, `encrypt(aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, StorageError>`, `decrypt(aad: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, StorageError>`, `ZeroizeOnDrop`)
  - `SqliteHistoryRepository::open(db_path: &Path, crypto: Arc<CryptoBox>) -> Result<Self, StorageError>` (cài đặt `HistoryRepository`, cộng hàm khôi phục `recover_corrupted_store` sao lưu `.bak`)
  - `EncryptedBlobStore::new(blobs_dir: PathBuf, crypto: Arc<CryptoBox>, max_image_mb: u32)` (cài đặt `BlobStore`, `decode_preview_cached(&self, blob_id: &BlobId) -> Result<Arc<DecodedImage>, StorageError>`, `shrink_cache_on_hide(&self)`, `sweep_orphans(&self, referenced: &HashSet<BlobId>) -> Result<usize, StorageError>`)
  - `DiskIconCache::new(icons_dir: PathBuf)` (cài đặt `IconCache`).
  - `open_or_recover_storage(data_dir: &Path, secret_store: &dyn SecretStore, max_image_mb: u32) -> Result<OpenedStorage, StorageError>` (gom `repo`, `blobs`, `icons`, `crypto` và `recovery: Option<StorageRecovery>`).

- [ ] **Step 1: Viết integration tests thất bại trong `crates/raymob-storage/tests/storage_integration.rs`**

Dùng `tempfile::TempDir` và một `FakeSecretStore` (XOR/prefix trong bộ nhớ cho test):
- `test_aead_roundtrip_and_tamper_detection`: mã hóa rồi giải mã đúng; sửa 1 byte ciphertext hoặc đổi AAD -> trả `Err(StorageError::CiphertextTampered)`.
- `test_sqlite_encrypted_payload_and_migrations`: mở DB tạo `schema_migrations`, lưu `ClipItem` đủ 6 loại, đọc raw cột `payload_ciphertext` bằng SQL thuần xác nhận không chứa plaintext (`"secret-token-123"`), load lại qua `HistoryRepository` khớp 100% nguyên vẹn; kiểm tra `upsert` dedup, `toggle_pin`, `delete`, `delete_all(UnpinnedOnly)` giữ nguyên mục Pin.
- `test_corrupted_master_key_backs_up_db_and_reinitializes` *(Review Focus #4)*: ghi dữ liệu hỏng vào `master.key` khi đã có `history.db` -> hàm khởi tạo an toàn sao lưu `history.db` sang `history.db.bak` (và `master.key.bak`), sinh khóa mới sạch và trả cờ cảnh báo `StorageRecovery::ResetFromBackup`.
- `test_image_blob_cap_lru_shrink_and_orphan_sweep` *(Review Focus #3)*: ảnh vượt `max_image_mb` trả `Err(StorageError::ImageExceedsLimit)`; ghi 30 ảnh nhỏ kiểm tra LRU không giữ quá 24 ảnh trong RAM và `shrink_cache_on_hide()` đưa số ảnh trong cache về 0; tạo file `orphan.enc` rồi gọi `sweep_orphans` xác nhận file mồ côi bị xóa.

- [ ] **Step 2: Chạy test xác nhận thất bại**

Run: `cargo test -p raymob-storage`
Expected: FAIL.

- [ ] **Step 3: Cài đặt `crypto.rs`, `sqlite/*`, `blobs.rs`, `icons.rs`**

- Giữ `#![forbid(unsafe_code)]` ở `crates/raymob-storage/src/lib.rs`.
- `crypto.rs`: dùng `rand::rngs::OsRng`, `hkdf` + `sha2` tách 2 khóa con (`aead_key`, `hmac_key`) từ master key 32 byte, bọc bằng `zeroize::Zeroizing<[u8; 32]>`; định dạng ciphertext `[nonce: 12B][chacha20poly1305_ciphertext_and_tag]`.
- `sqlite/`: dùng `rusqlite` (`features = ["bundled"]`), `PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;`, bảng `schema_migrations` và `clip_items` (chỉ mục trên `content_hash`, `(is_pinned, last_copied_at DESC)`).
- `blobs.rs`: nén PNG bằng crate `image`, mã hóa ghi nguyên tử vào `blobs/<blob_id>.enc`, cache LRU dùng `lru::LruCache` bọc `parking_lot::Mutex` giới hạn đồng thời 24 mục và trần ~32 MB.
- `icons.rs`: lưu PNG 32x32 tại `icons/<exe_hash>.png` + `LruCache` nhỏ (tối đa 64 icon).

- [ ] **Step 4: Chạy test và clippy pedantic**

Run: `cargo fmt --check; cargo clippy -p raymob-storage --all-targets -- -D warnings; cargo test -p raymob-storage`
Expected: Tất cả PASS, 0 warning.

- [ ] **Step 5: Commit**

Run: `git add crates/raymob-storage/; git commit -m "feat(storage): implement AEAD encrypted SQLite repository, blob store, and icon cache"`
Expected: Commit sạch.

---

### Task 5: `raymob-platform` RAII Guards, DPAPI `SecretStore`, Single Instance, Startup, Shell Launcher & Source App Info/Icons

**Files:**
- Create: `crates/raymob-platform/src/error.rs`
- Modify: `crates/raymob-platform/src/windows/raii.rs` (bổ sung `OwnedHwnd`, `OwnedHicon`, `ClipboardGuard`, `DpapiBuffer`, `OwnedMutex`)
- Create: `crates/raymob-platform/src/windows/dpapi.rs`
- Create: `crates/raymob-platform/src/windows/single_instance.rs`
- Create: `crates/raymob-platform/src/windows/startup.rs`
- Create: `crates/raymob-platform/src/windows/shell.rs`
- Create: `crates/raymob-platform/src/windows/app_info.rs`
- Modify: `crates/raymob-platform/src/lib.rs`, `crates/raymob-platform/src/windows/mod.rs`

**Interfaces:**
- Consumes: `raymob_core::domain::{ExeName, HttpUrl, SourceAppInfo}`, `raymob_core::ports::{SecretStore, StartupManager, ShellLauncher, AppInfoProvider}`.
- Produces:
  - `PlatformError` (`thiserror` enum)
  - `WinDpapiSecretStore` (`impl SecretStore`)
  - `SingleInstanceGuard::acquire_or_notify() -> Result<Option<SingleInstanceGuard>, PlatformError>` (trả `Ok(None)` nếu tiến trình cũ đã chạy và đã gửi thông điệp đánh thức)
  - `WinStartupManager::new(app_exe_path: PathBuf)` (`impl StartupManager`, quản lý `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\RayMOB`)
  - `WinShellLauncher` (`impl ShellLauncher`: `ShellExecuteW` chỉ chấp nhận `http://`/`https://` và `explorer.exe /select,<path>`)
  - `WinAppInfoProvider` (`impl AppInfoProvider`, lấy `SourceAppInfo` + `extract_icon_rgba_32(&self, exe_path: &Path) -> Result<Option<Vec<u8>>, PlatformError>` hỗ trợ Win32 PE và UWP/MSIX `ApplicationFrameHost`).

- [ ] **Step 1: Viết unit & Windows integration test thất bại**

- `dpapi.rs`: `test_dpapi_protect_unprotect_roundtrip` — gọi thật `WinDpapiSecretStore::protect` rồi `unprotect` trên Windows 11, xác nhận dữ liệu bọc khác plaintext và giải bọc khớp 100%; dữ liệu bị sửa byte trả `Err`.
- `single_instance.rs`: `test_single_instance_mutex_blocks_second_acquire` (dùng tên mutex riêng cho test để không đụng app đang chạy) — lần 1 trả `Some(guard)`, lần 2 khi guard còn sống trả `None`, sau khi `drop(guard)` lần 3 lại trả `Some`.
- `shell.rs`: `test_explorer_select_arg_formatting` — đường dẫn chứa khoảng trắng tạo đúng đối số `/select,"C:\My Folder\doc.txt"`.
- `app_info.rs`: `test_parse_appx_logo_from_manifest_xml` (test thuần parse đường dẫn logo `Square44x44Logo` trong `AppxManifest.xml`) và `test_current_process_info_and_icon` (lấy thông tin `explorer.exe` hoặc tiến trình hiện tại, xác nhận trả `ExeName` và `display_name` không rỗng).
- `startup.rs`: `test_startup_command_line_quoting` — đường dẫn chứa khoảng trắng được bọc dấu ngoặc kép đúng chuẩn `"C:\Path With Space\raymob.exe" --minimized`.

- [ ] **Step 2: Chạy test xác nhận thất bại**

Run: `cargo test -p raymob-platform`
Expected: FAIL.

- [ ] **Step 3: Cài đặt `raii.rs`, `dpapi.rs`, `single_instance.rs`, `startup.rs`, `app_info.rs`**

- Kiểm tra kỹ mọi khối `unsafe` đều có `// SAFETY:` tường minh (`unsafe-checker`).
- `dpapi.rs`: `CryptProtectData` / `CryptUnprotectData` với `CRYPTPROTECT_UI_FORBIDDEN`, bộ đệm kết quả bọc trong `DpapiBuffer` (Drop gọi `LocalFree` và zeroize trước khi giải phóng).
- `app_info.rs`: giải bọc `ApplicationFrameHost.exe` qua `EnumChildWindows` tìm lớp `Windows.UI.Core.CoreWindow` có PID khác host; đọc `GetFileVersionInfoW` lấy `FileDescription`/`ProductName`; lấy icon bằng `PrivateExtractIconsW` / `SHGetFileInfoW` chuyển `HICON` sang 32x32 RGBA (giải phóng `HICON` và `HBITMAP`/`HDC` bằng RAII guard) + dự phòng đọc logo từ `AppxManifest.xml`.

- [ ] **Step 4: Chạy test và clippy pedantic**

Run: `cargo fmt --check; cargo clippy -p raymob-platform --all-targets -- -D warnings; cargo test -p raymob-platform`
Expected: Tất cả PASS, 0 warning.

- [ ] **Step 5: Commit**

Run: `git add crates/raymob-platform/; git commit -m "feat(platform): implement Win32 RAII guards, DPAPI secret store, single-instance, startup, and app info"`
Expected: Commit sạch.

---

### Task 6: `raymob-platform` Clipboard Watcher, Dual-Layer Hotkey Manager, UIPI Paste Engine & Multi-Monitor Window Controller

**Files:**
- Create: `crates/raymob-platform/src/windows/clipboard.rs`
- Create: `crates/raymob-platform/src/windows/paste.rs`
- Modify: `crates/raymob-platform/src/windows/hotkey.rs` (hoàn thiện 2 tầng `RegisterHotKey` + `WH_KEYBOARD_LL` và hot-rebind)
- Modify: `crates/raymob-platform/src/windows/window_ctrl.rs` (hoàn thiện đa màn hình lệch DPI, `WM_SETTINGCHANGE` dark/light, `WA_INACTIVE` guard)
- Modify: `crates/raymob-platform/src/lib.rs`, `crates/raymob-platform/src/windows/mod.rs`

**Interfaces:**
- Consumes: `raymob_core::domain::*`, `raymob_core::ports::{ClipboardWatcher, HotkeyManager, PasteEngine, WindowController, PasteMode, PasteOutcome}`, các RAII guard từ Task 5.
- Produces:
  - `WinClipboardWatcher` (`impl ClipboardWatcher`, nhận `Arc<AtomicBool>` pause flag + `SelfWriteSuppressor` chia sẻ với `WinPasteEngine`, phát `ClipboardSnapshot` kèm `SourceAppInfo` qua `crossbeam::channel::Receiver`)
  - `WinHotkeyManager` (`impl HotkeyManager`, hỗ trợ `rebind(&self, chord: &HotkeyChord) -> Result<HotkeyBackendKind, PlatformError>` đổi nóng giữa `RegisterHotKey` và `WH_KEYBOARD_LL`)
  - `WinPasteEngine` (`impl PasteEngine`, ghi 6 loại + `PasteMode::FilePaths`, kiểm tra `TokenElevation` UIPI, kiểm tra `IsWindow(previous_hwnd)` *(Review Focus #5)*, đợi nhả modifier, gửi `SendInput` `Ctrl+V`)
  - `WinWindowController` (`impl WindowController`, `compute_centered_rect(work_area: Rect, dpi: u32, logical_size: (i32, i32)) -> Rect`, `apply_theme_and_backdrop`, `watch_system_theme`).

- [ ] **Step 1: Viết unit test thất bại cho các logic biên cốt lõi *(Review Focus #1, #2, #5)***

- `clipboard.rs` tests:
  - `test_self_write_suppressor_ignores_own_sequence_once` *(Review Focus #1)*: đăng ký `suppress_next(seq)` -> kiểm tra `should_ignore(seq)` trả `true` đúng 1 lần rồi tự xóa, sequence mới tiếp theo trả `false`.
  - `test_open_clipboard_retry_backoff_succeeds_after_transient_lock` *(Review Focus #2)*: tiêm hàm `open_fn` giả lập thất bại `ERROR_ACCESS_DENIED` 2 lần rồi thành công ở lần 3 -> trả `Ok`, thất bại cả 5 lần trả `Err` mà không treo vô hạn.
  - `test_privacy_format_names_and_excluded_apps_filter`: xác nhận nhận diện đúng `ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory == 0`, `Clipboard Viewer Ignore`, và so khớp `excluded_apps` không phân biệt hoa thường (`1password.exe` == `1Password.exe`).
  - `test_dib_v5_and_dib_to_rgba_conversion`: parse buffer `BITMAPINFOHEADER` 32-bit bottom-up thành RGBA đúng chiều top-down.
- `paste.rs` tests:
  - `test_format_file_paths_crlf`: `PasteMode::FilePaths` nối danh sách đường dẫn bằng `\r\n`.
  - `test_invalid_target_hwnd_returns_copied_target_gone` *(Review Focus #5)*: khi `is_window_valid` trả `false`, `WinPasteEngine` trả `PasteOutcome::CopiedTargetGone` và không gọi `send_ctrl_v`.
- `window_ctrl.rs` tests:
  - `test_compute_centered_rect_clamps_within_mixed_dpi_work_area` *(Review Focus #5)*: kiểm tra màn hình 1080p ở 150% DPI (cửa sổ `820x540` logical -> `1230x810` physical) và màn hình nhỏ 1366x768 có Taskbar -> cửa sổ căn giữa và bị kẹp <= 90% `rcWork`, không bao giờ tràn biên.
- `hotkey.rs` tests:
  - `test_backend_selection_uses_ll_hook_only_for_win_modifier`: `Win+V` chọn `HotkeyBackendKind::LowLevelHook`; `Alt+V` và `Ctrl+Shift+V` chọn `HotkeyBackendKind::RegisterHotKey`.

- [ ] **Step 2: Chạy test xác nhận thất bại**

Run: `cargo test -p raymob-platform`
Expected: FAIL.

- [ ] **Step 3: Cài đặt `clipboard.rs`, `paste.rs`, hoàn thiện `hotkey.rs` và `window_ctrl.rs`**

- Mọi `WndProc` và `LowLevelKeyboardProc` bọc `std::panic::catch_unwind`; mọi khối `unsafe` có `// SAFETY:`; không `static mut`.
- `clipboard.rs`: cửa sổ `HWND_MESSAGE` + `AddClipboardFormatListener`, kiểm tra privacy flags **trước** khi đọc nội dung, retry `OpenClipboard` tối đa 5 lần (15 ms/lần) bằng `ClipboardGuard` RAII, trích xuất `ClipboardSnapshot` đầy đủ cờ định dạng cho `raymob-core`.
- `hotkey.rs`: quản lý thay đổi phím tắt nóng qua custom message gửi tới luồng message loop riêng (gỡ hook cũ hoặc `UnregisterHotKey` cũ trước khi gắn mới).
- `paste.rs`: đọc `TokenElevation` của quá trình đích so với RayMOB; đợi modifier nhả có timeout tối đa 250 ms; gửi `SendInput` 4 sự kiện (`VK_CONTROL` down, `VK_V` down, `VK_V` up, `VK_CONTROL` up).
- `window_ctrl.rs`: dùng `MonitorFromWindow(previous_hwnd, MONITOR_DEFAULTTONEAREST)` fallback `MonitorFromPoint(cursor)`, `GetDpiForMonitor`, áp `DWMWA_SYSTEMBACKDROP_TYPE` theo `BackdropMode` và lắng nghe `WM_SETTINGCHANGE` (`ImmersiveColorSet`) cho `ThemeMode::System`.

- [ ] **Step 4: Chạy test và clippy pedantic**

Run: `cargo fmt --check; cargo clippy -p raymob-platform --all-targets -- -D warnings; cargo test -p raymob-platform`
Expected: Tất cả PASS, 0 warning.

- [ ] **Step 5: Commit**

Run: `git add crates/raymob-platform/; git commit -m "feat(platform): implement Win32 clipboard watcher, dual-layer hotkey, UIPI paste, and multi-monitor window control"`
Expected: Commit sạch.

---

### Task 7: `raymob` Coordinator, Theme Token, System Tray & Màn hình chính 2 cột kiểu Raycast (GPUI)

**Files:**
- Create: `crates/raymob/src/coordinator.rs`
- Create: `crates/raymob/src/tray.rs`
- Create: `crates/raymob/src/ui/mod.rs`
- Create: `crates/raymob/src/ui/theme.rs`
- Create: `crates/raymob/src/ui/components/mod.rs`
- Create: `crates/raymob/src/ui/components/search_bar.rs`
- Create: `crates/raymob/src/ui/components/clip_list.rs`
- Create: `crates/raymob/src/ui/components/preview_pane.rs`
- Create: `crates/raymob/src/ui/components/metadata_pane.rs`
- Create: `crates/raymob/src/ui/components/footer_bar.rs`
- Create: `crates/raymob/src/ui/views/mod.rs`
- Create: `crates/raymob/src/ui/views/main_popup.rs`
- Modify: `crates/raymob/src/main.rs`

**Interfaces:**
- Consumes: `raymob-core`, `raymob-storage`, `raymob-platform` (toàn bộ các task 2–6).
- Produces:
  - `AppCoordinator`: điều phối toàn bộ luồng nền (`ClipboardWatcher`, `HotkeyManager`, worker `raymob-storage`, `TrayEvent`) và trạng thái chia sẻ (`AppStateSnapshot`, `UiCommand`, `UiNotification`) cho GPUI UI.
  - `ThemePalette::resolve(mode: ThemeMode, system_is_dark: bool) -> ThemePalette` (Dark / Light).
  - `MainPopupView`: giao diện 2 cột (42% / 58%) hoàn chỉnh theo phác thảo Spec Mục 5.5, hỗ trợ đủ 6 loại preview, metadata kèm icon app thật, `UniformList` ảo hóa, điều hướng `↑`/`↓`/`PageUp`/`PageDown`/`Ctrl+Home`/`Ctrl+End` trong khi giữ `Ctrl+X`/`Home`/`End` chuẩn soạn thảo ô tìm kiếm, `Enter`, `Shift+Enter` (`File` only), `Ctrl+Enter`, `Ctrl+Shift+P`, `Esc`/`Ctrl+W`, tự ẩn khi mất focus và thu gọn cache ảnh khi ẩn.

- [ ] **Step 1: Viết unit test thất bại cho `ThemePalette`, trình định dạng metadata/thời gian tiếng Anh và máy trạng thái điều hướng danh sách**

Trong `crates/raymob/src/ui/theme.rs` và `crates/raymob/src/ui/components/clip_list.rs` (`#[cfg(test)] mod tests`):
- `test_theme_resolution_dark_light_system`: kiểm tra `ThemePalette::resolve` chọn đúng bảng màu theo `ThemeMode` và cờ `system_is_dark`.
- `test_list_navigation_skips_section_headers_and_clamps`: `move_next`, `move_prev`, `page_down`, `page_up`, `jump_first` (`Ctrl+Home`), `jump_last` (`Ctrl+End`) bỏ qua các hàng tiêu đề nhóm (`PINNED`, `TODAY`, ...) và không vượt biên.
- `test_relative_timestamp_english_format`: kiểm tra định dạng `"Today at HH:MM"`, `"Yesterday at HH:MM"`, `"MMM DD at HH:MM"` nhất quán bằng tiếng Anh.
- `test_admin_paste_notice_copy`: xác nhận chuỗi thông báo cho `PasteOutcome::CopiedElevatedTarget` khớp nguyên văn `"Target window runs as Administrator — copied to clipboard, press Ctrl+V"`.

- [ ] **Step 2: Chạy test xác nhận thất bại**

Run: `cargo test -p raymob`
Expected: FAIL.

- [ ] **Step 3: Cài đặt `coordinator.rs`, `tray.rs`, `ui/theme.rs`, các component màn chính và `main_popup.rs`**

- `main.rs`: kiểm tra `SingleInstanceGuard::acquire_or_notify()`, đọc `ConfigStore::load_or_recover()`, gọi `open_or_recover_storage()` khởi tạo `repo`/`blobs`/`icons`/`crypto` (chạy `sweep_orphans` ở nền và đẩy thông báo phục hồi nếu có `.bak`), khởi động `AppCoordinator` và vòng chạy GPUI (`QuitMode::Explicit`).
- `tray.rs`: cài đặt `gpui-tray` với 2 icon (`normal` / `paused`), click trái toggle cửa sổ, menu chuột phải tiếng Anh (`Open RayMOB`, `Pause Monitoring`, `Settings...`, separator, `Quit RayMOB`).
- `coordinator.rs`: xử lý các sự kiện từ `crossbeam::channel` trên luồng nền riêng (không chặn UI thread), khi ẩn cửa sổ gọi `EncryptedBlobStore::shrink_cache_on_hide()`, khi mở cửa sổ ghi nhận tên app đang active cho nhãn footer `Paste to <Active App>`.
- `ui/views/main_popup.rs` & components: dựng đúng bố cục 2 cột (42% / 58%), `UniformList` ảo hóa, lazy load ảnh preview từ worker thread, hiện icon app nguồn 32x32 cạnh tên app ở `MetadataPane`, giữ nguyên phím `Ctrl+X`/`Home`/`End` của `gpui-component` `Input`.

- [ ] **Step 4: Chạy test, clippy và chạy thử trên Windows 11**

Run: `cargo fmt --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace; cargo run -p raymob`
Expected: Biên dịch sạch, test PASS; bật `Win+V` hiển thị đủ 2 cột, copy text/link/email/color/image/multi-file xuất hiện ngay trong danh sách, gõ tiếng Việt lọc tức thì và `Enter` dán thẳng vào ứng dụng trước đó.

- [ ] **Step 5: Commit**

Run: `git add crates/raymob/; git commit -m "feat(app): build coordinator, system tray, theme system, and 2-pane Raycast clipboard UI"`
Expected: Commit sạch.

---

### Task 8: `raymob` Lớp phủ tương tác (`Ctrl+P`, `Ctrl+K`, Xác nhận) & Trang Settings (`Ctrl+,`)

**Files:**
- Create: `crates/raymob/src/ui/components/type_filter_popover.rs`
- Create: `crates/raymob/src/ui/components/action_panel.rs`
- Create: `crates/raymob/src/ui/components/confirm_dialog.rs`
- Create: `crates/raymob/src/ui/components/hotkey_recorder.rs`
- Create: `crates/raymob/src/ui/views/settings.rs`
- Modify: `crates/raymob/src/ui/components/mod.rs`, `crates/raymob/src/ui/views/mod.rs`, `crates/raymob/src/ui/views/main_popup.rs`, `crates/raymob/src/coordinator.rs`

**Interfaces:**
- Consumes: `MainPopupView`, `AppCoordinator`, `ThemePalette` (Task 7); `Config`, `HotkeyChord`, `DeleteAllScope` (Task 3).
- Produces:
  - `ActiveOverlay` enum (`None`, `TypeFilter`, `ActionPanel`, `ConfirmDeletePinned(ClipId)`, `ConfirmDeleteAll`, `Settings`) — khi `ActiveOverlay != None`, `Esc` đóng lớp phủ thay vì ẩn cửa sổ và `WA_INACTIVE` không ẩn mất hộp thoại nội bộ.
  - `build_context_actions(item: &ClipItem, active_app_name: &str) -> Vec<ActionDescriptor>` (sinh danh sách lệnh theo ngữ cảnh đúng Spec Mục 5.5).
  - `SettingsView` đọc/ghi nguyên tử `config.toml`, gọi nóng `HotkeyManager::rebind`, `StartupManager::set_enabled`, đổi `Theme`/`Backdrop` tức thì.

- [ ] **Step 1: Viết unit test thất bại cho `build_context_actions`, lọc lệnh Action Panel và máy trạng thái `ActiveOverlay`**

- `test_context_actions_match_content_type`:
  - Mục `Link`: có `Open in Browser`, không có `Paste File Paths` hay `Reveal in Explorer`.
  - Mục `File`: có `Paste File Paths` (`Shift+Enter`) và `Reveal in Explorer`, không có `Open in Browser`.
  - Mục `Text` đã Pin: hiện `Unpin Entry` (`Ctrl+Shift+P`); chưa Pin hiện `Pin Entry`; phím xóa là `Ctrl+Delete` và `Ctrl+Shift+Delete`.
- `test_action_panel_fuzzy_filter`: gõ `"pin"` lọc ra `Pin Entry`/`Unpin Entry`; gõ `"expl"` lọc ra `Reveal in Explorer`.
- `test_overlay_escape_and_delete_pinned_requires_confirm`: `Ctrl+Delete` trên mục thường xóa ngay; `Ctrl+Delete` trên mục đã Pin chuyển `ActiveOverlay` sang `ConfirmDeletePinned(id)`; `Esc` đưa về `ActiveOverlay::None` mà không ẩn cửa sổ chính.

- [ ] **Step 2: Chạy test xác nhận thất bại**

Run: `cargo test -p raymob`
Expected: FAIL.

- [ ] **Step 3: Cài đặt 4 component lớp phủ và `views/settings.rs`**

- `type_filter_popover.rs`: neo góc trên phải, điều hướng `↑`/`↓`, `Enter` chọn `TypeFilter` và trả focus về ô tìm kiếm.
- `action_panel.rs`: neo góc dưới phải ngay trên nút `Actions`, có ô gõ lọc lệnh tiếng Anh, hỗ trợ thực thi `Open in Browser` và `Reveal in Explorer` qua port `ShellLauncher`, Pin/Unpin, Delete, Delete All, Settings.
- `confirm_dialog.rs`: hộp xác nhận nội tuyến cho `ConfirmDeletePinned` và `ConfirmDeleteAll` (mặc định chọn an toàn `UnpinnedOnly`, có nút riêng `Delete All (Including Pinned)`).
- `hotkey_recorder.rs` & `views/settings.rs`: trang cuộn duy nhất tiếng Anh gồm Hotkey Recorder (hiển thị backend `WH_KEYBOARD_LL` vs `RegisterHotKey` + nút `Reset to Win+V`), Retention (`7`/`30`/`90`/`365`/`Unlimited`, max items, max image MB), Appearance (`Theme` + `Backdrop` áp dụng tức thì), Privacy (`Excluded Apps` thêm/xóa `.exe`), System (`Launch RayMOB at Windows Startup`), và Danger Zone (`Clear All History`).

- [ ] **Step 4: Chạy test, clippy và kiểm chứng tương tác đầy đủ**

Run: `cargo fmt --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: Tất cả PASS, 0 warning; mở `Ctrl+P`, `Ctrl+K`, `Ctrl+Delete` (mục Pin & thường), `Ctrl+Shift+Delete` và `Ctrl+,` hoạt động 100% bằng bàn phím.

- [ ] **Step 5: Commit**

Run: `git add crates/raymob/; git commit -m "feat(app): add TypeFilter, ActionPanel, confirmation dialogs, and Settings view"`
Expected: Commit sạch.

---

### Task 9: Bộ Icon hoàn chỉnh, `xtask` Đóng gói MSI (WiX) & Kiểm chứng End-to-End

**Files:**
- Modify/Create: `assets/icons/raymob.ico`, `assets/icons/tray_normal.png`, `assets/icons/tray_paused.png`, `assets/icons/types/*.svg`
- Create: `packaging/wix/raymob.wxs`
- Modify: `xtask/Cargo.toml`, `xtask/src/main.rs`
- Create: `README.md`

**Interfaces:**
- Consumes: Release binary `target/release/raymob.exe` (từ Task 7–8), `assets/manifest/raymob.exe.manifest`, `assets/icons/raymob.ico`. WiX nhận bản sao của release mới nhất tại `target/msi/stage/raymob.exe` sau khi đã nhúng và kiểm tra manifest như ở Phase 1.
- Produces:
  - Lệnh chuẩn `cargo xtask msi` sinh gói cài `target/msi/RayMOB-<version>-x64.msi` (WiX v4/v5, `perUser`, `%LocalAppData%\Programs\RayMOB`, Start Menu shortcut có `System.AppUserModel.ID = MOB.RayMOB`, đăng ký Add/Remove Programs, `MajorUpgrade` bảo toàn `%APPDATA%\RayMOB` và `%LOCALAPPDATA%\RayMOB`, gỡ cài đặt sạch sẽ dừng tiến trình và dọn khóa `HKCU\...\Run\RayMOB`).
  - Tài liệu `README.md` (yêu cầu toolchain, cách build/test, cách đóng gói MSI).

- [ ] **Step 1: Hoàn thiện bộ icon đa phân giải và SVG nội dung**

Tạo `assets/icons/raymob.ico` đủ kích thước `16`, `24`, `32`, `48`, `256` px, `tray_normal.png`, `tray_paused.png` (có chấm/gạch báo đang Pause), và 6 icon SVG sạch cho 6 loại nội dung (`text`, `link`, `email`, `color`, `image`, `file`). Đảm bảo `crates/raymob/build.rs` nhúng đúng `raymob.ico` và version metadata.

- [ ] **Step 2: Viết `packaging/wix/raymob.wxs` và lệnh `cargo xtask msi`**

- `packaging/wix/raymob.wxs` (chuẩn WiX v4/v5):
  - `Scope="perUser"`, cài vào `LocalAppDataFolder\Programs\RayMOB`.
  - `<MajorUpgrade AllowSameVersionUpgrades="yes" DowngradeErrorMessage="..." />` với `UpgradeCode` GUID cố định.
  - Shortcut Start Menu gắn `<ShortcutProperty Key="System.AppUserModel.ID" Value="MOB.RayMOB" />`.
  - `ARPPRODUCTICON` trỏ `raymob.ico`, đăng ký đầy đủ `Manufacturer="MOB"`, `Name="RayMOB"`.
  - `<RemoveRegistryValue Root="HKCU" Key="Software\Microsoft\Windows\CurrentVersion\Run" Name="RayMOB" />` khi gỡ cài đặt; không xóa dữ liệu người dùng khi nâng cấp đè.
- `xtask/src/main.rs`: hỗ trợ `cargo xtask check` (fmt + clippy + test) và `cargo xtask msi`. Lệnh MSI chạy `check` và `cargo build --locked --release -p raymob`, sao chép binary vừa build sang `target/msi/stage/raymob.exe`, rồi dùng `mt.exe` nhúng và kiểm tra manifest ID `1` trên bản sao theo Task 1, Step 5. Dừng nếu bước nào thất bại. Kiểm tra `wix` trên `PATH`, sau đó chạy `wix build packaging/wix/raymob.wxs -d Version=... -d BinaryPath=target/msi/stage/raymob.exe -o target/msi/RayMOB-<version>-x64.msi`.
- Viết unit test trong `xtask` kiểm tra đọc đúng version từ root `Cargo.toml` và dựng đúng tham số dòng lệnh WiX.

- [ ] **Step 3: Chạy toàn bộ cổng chất lượng và đóng gói file MSI**

Run: `cargo xtask msi`
Expected: `fmt`, `clippy -D warnings`, `test --workspace`, `build --release`, nhúng và kiểm tra manifest trên bản dùng cho WiX, và `wix build` đều PASS; sinh ra `target\msi\RayMOB-0.1.0-x64.msi`.

- [ ] **Step 4: Kiểm chứng End-to-End chu trình cài đặt và sử dụng thật trên Windows 11**

1. Cài `target\msi\RayMOB-0.1.0-x64.msi` (không đòi UAC), kiểm tra Start Menu và Windows *Installed Apps* hiển thị đúng tên `RayMOB` + icon.
2. Chạy RayMOB: kiểm tra không hiện Taskbar/`Alt+Tab`, bật `Win+V` trên màn hình active, kiểm tra đủ 6 loại dữ liệu (gồm copy ô Excel ra `Text`, copy từ app loại trừ bị bỏ qua), tìm tiếng Việt không dấu, `Ctrl+P`, `Ctrl+K`, `Ctrl+Delete` trên mục Pin/thường, `Ctrl+,` Settings, dán vào cửa sổ thường và thông báo tiếng Anh khi cửa sổ đích chạy Admin.
3. Đo RAM nền sau khi ẩn cửa sổ (`(Get-Process raymob).WorkingSet64 / 1MB`) xác nhận nằm trong mục tiêu ~20–40 MB (<= 50 MB).
4. Thử cài đè nâng cấp MSI (tăng version patch thử nghiệm hoặc cài lại) xác nhận giữ nguyên lịch sử và `config.toml`; sau đó gỡ cài đặt qua *Installed Apps* xác nhận đóng tiến trình, xóa shortcut và dọn sạch khóa `Run\RayMOB`.

- [ ] **Step 5: Viết `README.md` và commit hoàn thiện**

Run: `git add assets/ packaging/ xtask/ crates/raymob/build.rs README.md; git commit -m "feat(packaging): add app assets, xtask pipeline, and WiX per-user MSI installer"`
Expected: Workspace sạch (`git status` sạch), mọi cổng chất lượng PASS.
