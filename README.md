<div align="center">

<img src="./assets/icons/snapmob.svg" alt="SnapMOB Logo" width="88" />

# SnapMOB

**Ứng dụng quản lý lịch sử clipboard cục bộ cho Windows 10 / 11 (x64).**

[![CI](https://img.shields.io/github/actions/workflow/status/dexter826/snapmob/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/dexter826/snapmob/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/dexter826/snapmob?style=flat-square)](https://github.com/dexter826/snapmob/releases)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg?style=flat-square)](LICENSE)
[![Platform: Windows 10 / 11 x64](https://img.shields.io/badge/Platform-Windows%2010%20%2F%2011%20x64-0078D6.svg?style=flat-square)](Cargo.toml)

[Cài đặt](#cài-đặt) • [Tính năng](#tính-năng) • [Phím tắt](#phím-tắt) • [Bảo mật](#bảo-mật) • [Phát triển](#phát-triển)

</div>

---

SnapMOB lưu, mã hóa và tìm kiếm lịch sử clipboard cục bộ trên Windows qua cửa sổ hai khung điều khiển bằng bàn phím (`Win+V`).

## Cài đặt

Tải **`SnapMOB-<version>-x64.msi`** tại [GitHub Releases](https://github.com/dexter826/snapmob/releases) và chạy bộ cài (cài theo người dùng, không cần quyền quản trị viên).

- **Hệ điều hành:** Windows 10 hoặc Windows 11 (64-bit). Hiệu ứng nền Mica/Acrylic và bo góc DWM hoạt động trên Windows 11; Windows 10 tự chuyển về nền Solid.

## Tính năng

- **Tìm kiếm mờ hỗ trợ tiếng Việt**: Lọc lịch sử theo thời gian thực (có dấu hoặc không dấu) trên nội dung văn bản, URL, email, mã màu, đường dẫn tệp và tên ứng dụng nguồn.
- **Phân loại 6 định dạng**: **Text**, **Images**, **Files**, **Links**, **Emails**, **Colors**.
- **Xem trước & tương tác**:
  - Ảnh thu nhỏ và favicon trang web trên cột danh sách.
  - Bôi đen, sao chép từng đoạn trong khung xem trước Text, Link, Email; nhấn trực tiếp dòng `HEX`, `RGB`, `HSL` để sao chép mã màu.
  - Ảnh xem trước Open Graph cho liên kết HTTPS công khai (tùy chọn).
- **Điều khiển bàn phím & chuột**: Thao tác đầy đủ bằng phím tắt, chuột phải mở Action Menu và quản lý nhanh qua System Tray.
- **Tùy biến & lưu trữ**: Giao diện **Dark / Light / System**, nền **Mica / Acrylic / Solid**, ghim mục quan trọng, tùy chỉnh giới hạn lưu trữ trong Settings (`Ctrl+,`).

## Phím tắt

| Phím tắt | Thao tác |
| :--- | :--- |
| `Win+V` *(tùy chỉnh)* | Mở / ẩn SnapMOB trên màn hình hiện tại |
| `↑` / `↓`, `PageUp` / `PageDown` | Di chuyển giữa các mục |
| `Enter` | Dán mục đang chọn vào cửa sổ trước đó |
| `Shift+Enter` | Dán đường dẫn tệp dạng văn bản thuần *(mục File)* |
| `Ctrl+Enter` | Sao chép mục đang chọn mà không dán |
| `Ctrl+P` | Lọc theo loại nội dung |
| `Ctrl+K` *(hoặc chuột phải)* | Mở Action Menu |
| `Ctrl+Shift+P` | Ghim / bỏ ghim mục đang chọn |
| `Ctrl+Delete` | Xóa mục đang chọn |
| `Ctrl+Shift+Delete` | Xóa lịch sử *(mặc định giữ các mục đã ghim)* |
| `Ctrl+,` | Mở Settings |
| `Esc` / `Ctrl+W` | Đóng menu đang mở hoặc ẩn cửa sổ |

## Bảo mật

- **Mã hóa cục bộ**: Dữ liệu lịch sử và hình ảnh được lưu tại `%LOCALAPPDATA%\SnapMOB`, mã hóa bằng khóa gắn với hồ sơ Windows (DPAPI). Không gửi telemetry, không đồng bộ đám mây.
- **Loại trừ nội dung nhạy cảm**: Bỏ qua cờ nhạy cảm của clipboard Windows và các trình quản lý mật khẩu mặc định (`1Password.exe`, `Bitwarden.exe`, `KeePass.exe`, `KeePassXC.exe`), có thể bổ sung trong Settings.
- **Link Previews an toàn**: Chỉ tải từ liên kết HTTPS công khai, chặn địa chỉ mạng nội bộ, không gửi cookie; có thể tắt **Link Previews** trong **Settings → Privacy**.

Báo cáo lỗ hổng bảo mật: [SECURITY.md](SECURITY.md).

## Phát triển

<details>
<summary><strong>Biên dịch từ mã nguồn, Kiến trúc &amp; Cấu hình</strong></summary>

### Yêu cầu môi trường (Windows x64)

1. **Rust (`x86_64-pc-windows-msvc`)** `>= 1.88` kèm `rustfmt`, `clippy` ([`rust-toolchain.toml`](./rust-toolchain.toml)).
2. **Visual Studio 2022 Build Tools** (Desktop development with C++) + **Windows SDK** (`10.0.22621+`) cung cấp `cl.exe`, `link.exe`, `rc.exe`, `mt.exe`, `fxc.exe`.
3. **CMake** trong `PATH`.
4. **WiX Toolset `5.0.2`** (khi đóng gói MSI):

```powershell
dotnet tool install --global wix --version 5.0.2
wix extension add -g WixToolset.UI.wixext/5.0.2 WixToolset.Util.wixext/5.0.2
```

Chạy trong **x64 Visual Studio Developer PowerShell** ([`.cargo/config.toml`](./.cargo/config.toml) khai báo alias `cargo xtask`):

| Lệnh | Mục đích |
| :--- | :--- |
| `cargo run --locked -p snapmob` | Chạy bản phát triển |
| `cargo run --locked -p snapmob -- --minimized` | Chạy ngầm trong System Tray |
| `cargo xtask check` | Chạy `fmt --check`, `clippy --all-targets --locked -D warnings` và toàn bộ test |
| `cargo xtask msi` | Chạy đủ `check`, build release, nhúng manifest `#1` và tạo `target/msi/SnapMOB-<version>-x64.msi` |

### Kiến trúc

Kiến trúc Hexagonal gồm 4 crate (`#![forbid(unsafe_code)]` ở mọi crate trừ `snapmob-platform`) và `xtask`:

```mermaid
flowchart LR
    UI["snapmob (GPUI Views & Tray)"] --> Coord["AppCoordinator (snapmob-worker)"]
    Coord --> LinkWorker["LinkPreviewWorker (snapmob-link-preview)"]
    Coord --> Core["snapmob-core (Domain, Search, Retention, Config)"]
    Coord --> Storage["snapmob-storage (Encrypted SQLite, Blobs & Caches)"]
    Coord --> Platform["snapmob-platform (Win32 FFI & WinHTTP Adapters)"]
    LinkWorker --> Storage
    LinkWorker --> Platform
    UI --> Platform
    Storage --> Core
    Platform --> Core
```

| Crate | Đường dẫn | Vai trò |
| :--- | :--- | :--- |
| `snapmob-core` | [`crates/snapmob-core`](./crates/snapmob-core) | Kiểu domain, bộ phân loại, khử trùng lặp, ports, tìm kiếm mờ, retention, cấu hình TOML |
| `snapmob-storage` | [`crates/snapmob-storage`](./crates/snapmob-storage) | SQLite `WAL`, ChaCha20-Poly1305 AEAD, phục hồi dữ liệu, kho ảnh/thumbnail, bộ đệm icon/liên kết |
| `snapmob-platform` | [`crates/snapmob-platform`](./crates/snapmob-platform) | Tầng Win32 FFI cô lập: RAII guards, clipboard, phím tắt toàn cục, `SendInput`, DPAPI, DWM, WinHTTP |
| `snapmob` | [`crates/snapmob`](./crates/snapmob) | File thực thi (`snapmob.exe`), giao diện GPUI, khay hệ thống và hai worker nền |
| `xtask` | [`xtask`](./xtask) | Cổng kiểm tra chất lượng (`check`) và đóng gói WiX v5 MSI (`msi`) |

### Tệp cấu hình (`%APPDATA%\SnapMOB\config.toml`)

| Khóa | Kiểu | Mặc định | Mô tả |
| :--- | :--- | :--- | :--- |
| `schema_version` | `i64` | `1` | Phiên bản schema (`1`) |
| `hotkey.modifiers` | `string[]` | `["Win"]` | Phím bổ trợ (`Win`, `Ctrl`, `Alt`, `Shift`) |
| `hotkey.key` | `string` | `"V"` | Phím chính |
| `history.retention_days` | `u32` | `90` | Số ngày lưu mục chưa ghim (`0` = không giới hạn ngày) |
| `history.max_items` | `u32` | `5000` | Số mục chưa ghim tối đa (`>= 1`) |
| `history.max_image_mb` | `u32` | `25` | Dung lượng ảnh tối đa theo MiB (`>= 1`) |
| `appearance.theme` | `string` | `"dark"` | `"dark"`, `"light"` hoặc `"system"` |
| `appearance.backdrop` | `string` | `"mica"` | `"mica"`, `"acrylic"` hoặc `"solid"` |
| `privacy.excluded_apps` | `string[]` | `["1Password.exe", "Bitwarden.exe", "KeePass.exe", "KeePassXC.exe"]` | Tệp thực thi bị bỏ qua |
| `privacy.fetch_link_previews` | `bool` | `true` | Tải favicon và ảnh Open Graph cho liên kết HTTPS công khai |
| `system.launch_at_startup` | `bool` | `false` | Khởi động cùng Windows (`--minimized`) |

### Đường dẫn dữ liệu

- `%APPDATA%\SnapMOB\config.toml` — cấu hình
- `%LOCALAPPDATA%\SnapMOB\history.db` — cơ sở dữ liệu SQLite mã hóa (`WAL`)
- `%LOCALAPPDATA%\SnapMOB\blobs\` — dữ liệu ảnh mã hóa và ảnh thu nhỏ `.thumb.enc`
- `%LOCALAPPDATA%\SnapMOB\icons\` — bộ đệm icon ứng dụng nguồn 32×32
- `%LOCALAPPDATA%\SnapMOB\link_previews\` — bộ đệm favicon và ảnh Open Graph
- `%LOCALAPPDATA%\SnapMOB\master.key` — khóa chính được bảo vệ bằng DPAPI

</details>

## Tham khảo & Giấy phép

- Hướng dẫn đóng góp: [CONTRIBUTING.md](CONTRIBUTING.md)
- Lịch sử phiên bản: [CHANGELOG.md](CHANGELOG.md)
- Giấy phép: [Apache License, Version 2.0](LICENSE)
