<div align="center">

<img src="./assets/icons/snapmob.svg" alt="SnapMOB" width="84" />

# SnapMOB

**Ứng dụng quản lý lịch sử clipboard cục bộ cho Windows.**

[![CI](https://github.com/dexter826/snapmob/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/dexter826/snapmob/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg?style=flat-square)](LICENSE)
[![Platform: Windows](https://img.shields.io/badge/Platform-Windows-0078D6.svg?style=flat-square)](Cargo.toml)

</div>

---

SnapMOB là ứng dụng quản lý lịch sử clipboard viết bằng Rust và GPUI. Toàn bộ dữ liệu được lưu và mã hóa cục bộ trên máy, tra cứu và dán lại qua cửa sổ hai khung điều khiển bằng bàn phím.

<img width="1008" height="667" alt="Screenshot 2026-12-21 222056" src="https://github.com/user-attachments/assets/52ab8a5f-fee1-4f87-900a-82057120b9bd" />

## Tính năng

- **Phân loại tự động 6 định dạng**: Văn bản, hình ảnh, tệp tin, đường dẫn, email và mã màu.
- **Tìm kiếm mờ hỗ trợ tiếng Việt**: Lọc tức thì theo nội dung có dấu hoặc không dấu, mã màu, đường dẫn và tên ứng dụng nguồn.
- **Xem trước trực quan**: Hiển thị ảnh thu nhỏ và favicon ngay trên danh sách, xem trước ảnh Open Graph cho liên kết HTTPS công khai, hỗ trợ bôi đen sao chép từng đoạn văn bản và nhấn sao chép nhanh mã màu (`HEX`, `RGB`, `HSL`).
- **Lưu trữ mã hóa cục bộ**: Dữ liệu được mã hóa bằng ChaCha20-Poly1305 kết hợp khóa bảo vệ Windows DPAPI; tự bỏ qua các trình quản lý mật khẩu mặc định (`1Password`, `Bitwarden`, `KeePass`, `KeePassXC`).
- **Tùy biến giao diện & lưu trữ**: Hỗ trợ chế độ sáng/tối theo hệ thống, nền Mica/Acrylic/Solid, ghim mục quan trọng, giới hạn thời gian và số lượng lưu trữ trong Cài đặt (`Ctrl+,`).

## Cài đặt

Tải bộ cài **`SnapMOB-<version>-x64.msi`** tại [GitHub Releases](https://github.com/dexter826/snapmob/releases) và cài đặt trực tiếp (không yêu cầu quyền quản trị viên).

- **Yêu cầu hệ thống:** Windows 10 hoặc Windows 11 (64-bit). Hiệu ứng Mica/Acrylic và bo góc cửa sổ hoạt động trên Windows 11; trên Windows 10 ứng dụng dùng nền Solid.

## Phím tắt

| Phím tắt | Chức năng |
| :--- | :--- |
| `Win+V` *(tùy chỉnh được)* | Mở / ẩn cửa sổ SnapMOB |
| `↑` / `↓`, `PageUp` / `PageDown` | Di chuyển giữa các mục |
| `Enter` | Dán mục đang chọn |
| `Shift+Enter` | Dán đường dẫn tệp dạng văn bản *(mục File)* |
| `Ctrl+Enter` | Sao chép mục đang chọn mà không dán |
| `Ctrl+P` | Lọc theo loại nội dung |
| `Ctrl+K` *(hoặc chuột phải)* | Mở menu thao tác |
| `Ctrl+Shift+P` | Ghim / bỏ ghim mục đang chọn |
| `Ctrl+Delete` | Xóa mục đang chọn |
| `Ctrl+Shift+Delete` | Xóa lịch sử *(mặc định giữ các mục đã ghim)* |
| `Ctrl+,` | Mở Cài đặt |
| `Esc` / `Ctrl+W` | Đóng hộp thoại hoặc ẩn cửa sổ |

## Cấu hình và dữ liệu

Mọi tùy chọn (phím tắt, giao diện, lưu trữ, ứng dụng loại trừ, xem trước liên kết, khởi động cùng Windows) đều chỉnh trực tiếp trong **Cài đặt (`Ctrl+,`)** hoặc tệp cấu hình TOML:

SnapMOB tự kiểm tra bản mới khi khởi động, tối đa một lần mỗi ngày. Bạn có thể tắt tự kiểm tra hoặc bấm **Check for updates** trong **Cài đặt → System**. Mỗi lần kiểm tra, GitHub nhận được địa chỉ IP, thời điểm yêu cầu và phiên bản SnapMOB. Ứng dụng không gửi nội dung clipboard.

| Đường dẫn | Nội dung |
| :--- | :--- |
| `%APPDATA%\SnapMOB\config.toml` | Tệp cấu hình ứng dụng |
| `%LOCALAPPDATA%\SnapMOB\history.db` | Cơ sở dữ liệu SQLite mã hóa |
| `%LOCALAPPDATA%\SnapMOB\blobs\` | Dữ liệu ảnh và ảnh thu nhỏ mã hóa |
| `%LOCALAPPDATA%\SnapMOB\icons\` | Bộ đệm biểu tượng ứng dụng nguồn |
| `%LOCALAPPDATA%\SnapMOB\link_previews\` | Bộ đệm favicon và ảnh xem trước liên kết |
| `%LOCALAPPDATA%\SnapMOB\master.key` | Khóa mã hóa được bảo vệ bằng Windows DPAPI |

## Biên dịch từ mã nguồn

### Yêu cầu

- **Rust** `>= 1.88` (`x86_64-pc-windows-msvc`, gồm `rustfmt` và `clippy`)
- **Visual Studio 2022 Build Tools** (Desktop development with C++) kèm **Windows SDK** (`10.0.22621+`)
- **CMake**
- **WiX Toolset `5.0.2`** *(chỉ cần khi đóng gói `.msi`)*:

```powershell
dotnet tool install --global wix --version 5.0.2
wix extension add -g WixToolset.UI.wixext/5.0.2 WixToolset.Util.wixext/5.0.2
```

### Các lệnh chính

Chạy trong **x64 Visual Studio Developer PowerShell** tại thư mục gốc của repo:

```powershell
# Chạy bản phát triển
cargo run --locked -p snapmob

# Kiểm tra định dạng, clippy và chạy toàn bộ test
cargo xtask check

# Biên dịch bản release và đóng gói target/msi/SnapMOB-<version>-x64.msi
cargo xtask msi
```

### Cấu trúc mã nguồn

```text
.
├── crates/
│   ├── snapmob-core/       # Logic nghiệp vụ, phân loại, tìm kiếm, lưu trữ và cấu hình
│   ├── snapmob-storage/    # SQLite mã hóa, kho ảnh, phục hồi dữ liệu và bộ đệm
│   ├── snapmob-platform/   # Tầng tích hợp Win32 (clipboard, phím tắt, dán, DPAPI, DWM, WinHTTP)
│   └── snapmob/            # Ứng dụng desktop GPUI, khay hệ thống và các worker nền
├── assets/                 # Biểu tượng ứng dụng, icon SVG và manifest Windows
├── packaging/wix/          # Cấu hình bộ cài đặt MSI (WiX v5)
└── xtask/                  # Tác vụ kiểm tra chất lượng và đóng gói
```

## Tài liệu khác

- [CHANGELOG.md](CHANGELOG.md) — Lịch sử phiên bản
- [CONTRIBUTING.md](CONTRIBUTING.md) — Hướng dẫn đóng góp
- [SECURITY.md](SECURITY.md) — Chính sách bảo mật

## Giấy phép

Phát hành theo giấy phép [Apache License, Version 2.0](LICENSE).
