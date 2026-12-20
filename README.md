<div align="center">

<img src="./assets/icons/snapmob.svg" alt="SnapMOB Logo" width="88" />

# SnapMOB

**Ứng dụng quản lý lịch sử clipboard cục bộ cho Windows 11.**

[![CI](https://img.shields.io/github/actions/workflow/status/dexter826/snapmob/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/dexter826/snapmob/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/dexter826/snapmob?style=flat-square)](https://github.com/dexter826/snapmob/releases)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg?style=flat-square)](LICENSE)
[![Platform: Windows 11 x64](https://img.shields.io/badge/Platform-Windows%2011%20x64-0078D6.svg?style=flat-square)](Cargo.toml)

[Cài đặt](#cài-đặt) • [Tính năng](#tính-năng) • [Phím tắt](#phím-tắt) • [Bảo mật](#bảo-mật) • [Dành cho lập trình viên](#dành-cho-lập-trình-viên)

</div>

---

SnapMOB lưu lại những gì đã sao chép và cho phép tìm kiếm, xem trước, rồi dán lại bằng một phím tắt (`Win+V`). Toàn bộ dữ liệu được mã hóa ngay trên máy tính, hiển thị trong cửa sổ hai khung gọn nhẹ được xây dựng riêng cho Windows 11.

## Cài đặt

1. Tải file **`SnapMOB-<version>-x64.msi`** tại [GitHub Releases](https://github.com/dexter826/snapmob/releases).
2. Nhấn đúp vào file cài đặt rồi chọn **Install**. Quá trình cài đặt không yêu cầu quyền quản trị viên.
3. Giữ nguyên dấu chọn **Launch SnapMOB** và nhấn **Finish** để mở SnapMOB ngay sau khi cài xong.

> [!TIP]
> Khi đóng cửa sổ bằng phím `Esc`, SnapMOB tiếp tục chạy ngầm trong System Tray. Nhấn `Win+V` bất kỳ lúc nào để gọi cửa sổ lên màn hình đang thao tác, hoặc nhấn vào logo **SnapMOB** ở góc dưới bên trái để mở menu nhanh (**Pause Monitoring**, **Settings**, **Quit**).

## Tính năng

- **Tìm kiếm hai khung tức thì**: Lọc lịch sử clipboard ngay khi gõ, hỗ trợ tiếng Việt có dấu và không dấu.
- **Tự động phân loại 6 định dạng**: Phân tách **Text**, **Images**, **Files**, **Links**, **Emails** và **Colors**. Dữ liệu sao chép từ Excel và Office được giữ ở dạng văn bản thay vì ảnh chụp màn hình.
- **Xem trước trực quan và tương tác trực tiếp**:
  - Hiển thị ảnh thu nhỏ và biểu tượng trang web ngay trong danh sách lịch sử.
  - Kéo chuột bôi đen và sao chép từng đoạn nội dung trong khung xem trước Text, Link hoặc Email bằng `Ctrl+C`.
  - Nhấn vào từng dòng mã màu (`HEX`, `RGB`, `HSL`) để sao chép ngay mã màu đó.
  - Hiển thị ảnh xem trước Open Graph cho các đường dẫn HTTPS công khai (tùy chọn, có thể tắt trong Settings).
- **Ưu tiên bàn phím, hỗ trợ chuột đầy đủ**: Di chuyển, ghim, lọc và dán bằng bàn phím, hoặc nhấn chuột phải vào một mục bất kỳ để mở Action Menu.
- **Giao diện đồng bộ Windows 11**: Bo góc theo hệ thống, hỗ trợ giao diện **Dark / Light / System** cùng các chế độ nền **Mica**, **Acrylic** và **Solid**.
- **Ghim và tự động dọn lịch sử**: Ghim các mục quan trọng để không bị xóa theo hạn, đồng thời tùy chỉnh số lượng mục tối đa, số ngày lưu trữ và giới hạn dung lượng ảnh trong Settings (`Ctrl+,`).

## Phím tắt

| Phím tắt | Thao tác |
| :--- | :--- |
| `Win+V` *(tùy chỉnh được)* | Mở hoặc ẩn SnapMOB trên màn hình đang thao tác |
| `↑` / `↓`, `PageUp` / `PageDown` | Di chuyển giữa các mục trong lịch sử |
| `Enter` | Dán mục đang chọn vào cửa sổ trước đó |
| `Shift+Enter` | Dán đường dẫn tệp dưới dạng văn bản thuần *(cho mục File)* |
| `Ctrl+Enter` | Sao chép mục đang chọn vào clipboard mà không dán |
| `Ctrl+P` | Lọc theo loại nội dung (`All Types`, `Text`, `Images`, `Files`, `Links`, `Emails`, `Colors`) |
| `Ctrl+K` *(hoặc chuột phải vào dòng)* | Mở Action Menu |
| `Ctrl+Shift+P` | Ghim hoặc bỏ ghim mục đang chọn |
| `Ctrl+Delete` | Xóa mục đang chọn *(hỏi xác nhận nếu mục đang được ghim)* |
| `Ctrl+Shift+Delete` | Xóa toàn bộ lịch sử *(mặc định giữ lại các mục đã ghim)* |
| `Ctrl+,` | Mở phần Settings |
| `Esc` / `Ctrl+W` | Đóng hộp thoại đang mở hoặc ẩn SnapMOB xuống System Tray |

> [!NOTE]
> Các phím soạn thảo chuẩn (`Ctrl+C`, `Ctrl+V`, `Ctrl+X`, `Ctrl+A`) vẫn hoạt động bình thường trong ô tìm kiếm và khung xem trước văn bản.

## Bảo mật

- **Mã hóa cục bộ trên máy**: Lịch sử clipboard và hình ảnh được lưu tại `%LOCALAPPDATA%\SnapMOB` và mã hóa bằng khóa gắn với hồ sơ người dùng Windows. SnapMOB không gửi dữ liệu thống kê và không đồng bộ clipboard lên đám mây.
- **Loại trừ trình quản lý mật khẩu**: Tự động bỏ qua các cờ đánh dấu nội dung nhạy cảm của Windows và mặc định không ghi nhận từ các trình quản lý mật khẩu phổ biến (`1Password.exe`, `Bitwarden.exe`, `KeePass.exe`, `KeePassXC.exe`). Danh sách ứng dụng loại trừ có thể bổ sung trong Settings.
- **Tùy chọn xem trước liên kết an toàn**: Bật mặc định để tải biểu tượng trang web và ảnh xem trước cho đường dẫn HTTPS công khai. Cơ chế tải chặn địa chỉ mạng nội bộ/cục bộ, không gửi cookie và không tải trang đầy đủ với các đường dẫn chứa token hoặc tham số xác thực. Có thể tắt **Link Previews** trong **Settings → Privacy** để chuyển sang chế độ hoàn toàn không kết nối mạng.

Để báo cáo lỗ hổng bảo mật, xem [SECURITY.md](SECURITY.md).

## Dành cho lập trình viên

<details>
<summary><strong>Biên dịch từ mã nguồn, Kiến trúc Workspace &amp; Cấu trúc cấu hình</strong></summary>

### Yêu cầu môi trường (Windows 11 x64)

1. **Rust toolchain (`x86_64-pc-windows-msvc`)**: Rust `>= 1.88` kèm `rustfmt` và `clippy` ([`rust-toolchain.toml`](./rust-toolchain.toml)).
2. **Visual Studio 2022 Build Tools** (Desktop development with C++) và **Windows 11 SDK** (`10.0.22621+`) cung cấp `cl.exe`, `link.exe`, `rc.exe`, `mt.exe` và `fxc.exe`.
3. **CMake** có sẵn trong `PATH`.
4. **WiX Toolset `5.0.2`** (cần khi đóng gói MSI):

```powershell
dotnet tool install --global wix --version 5.0.2
wix extension add -g WixToolset.UI.wixext/5.0.2 WixToolset.Util.wixext/5.0.2
```

Chạy các lệnh sau trong **x64 Visual Studio Developer PowerShell** ([`.cargo/config.toml`](./.cargo/config.toml) khai báo alias `cargo xtask`):

| Lệnh | Mục đích |
| :--- | :--- |
| `cargo run --locked -p snapmob` | Chạy ở chế độ phát triển (mở cửa sổ ngay khi khởi chạy) |
| `cargo run --locked -p snapmob -- --minimized` | Khởi chạy ngầm trong System Tray |
| `cargo xtask check` | Chạy `fmt --check`, `clippy --all-targets --locked -D warnings` và toàn bộ test |
| `cargo xtask msi` | Chạy đủ `check`, build bản release, nhúng manifest `#1` và đóng gói `target/msi/SnapMOB-<version>-x64.msi` |

### Kiến trúc

SnapMOB tổ chức theo kiến trúc Hexagonal gồm 4 crate (`#![forbid(unsafe_code)]` ở mọi crate trừ `snapmob-platform`) kèm `xtask`:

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
| `snapmob-core` | [`crates/snapmob-core`](./crates/snapmob-core) | Kiểu domain thuần, bộ phân loại, khử trùng lặp, ports, tìm kiếm mờ, chính sách lưu trữ và cấu hình TOML |
| `snapmob-storage` | [`crates/snapmob-storage`](./crates/snapmob-storage) | SQLite `WAL` tích hợp sẵn, mã hóa ChaCha20-Poly1305 AEAD, cơ chế phục hồi, kho ảnh/thumbnail và bộ đệm icon/liên kết |
| `snapmob-platform` | [`crates/snapmob-platform`](./crates/snapmob-platform) | Tầng Win32 FFI cô lập: RAII guards, clipboard, phím tắt toàn cục, dán qua `SendInput`, DPAPI, nền DWM và WinHTTP |
| `snapmob` | [`crates/snapmob`](./crates/snapmob) | File thực thi (`snapmob.exe`), giao diện GPUI, khay hệ thống và hai worker chạy nền |
| `xtask` | [`xtask`](./xtask) | Cổng kiểm tra chất lượng (`check`) và quy trình đóng gói MSI bằng WiX v5 (`msi`) |

### Tệp cấu hình (`%APPDATA%\SnapMOB\config.toml`)

| Khóa | Kiểu | Mặc định | Mô tả |
| :--- | :--- | :--- | :--- |
| `schema_version` | `i64` | `1` | Phiên bản schema (bắt buộc bằng `1`) |
| `hotkey.modifiers` | `string[]` | `["Win"]` | Các phím bổ trợ (`Win`, `Ctrl`, `Alt`, `Shift`) |
| `hotkey.key` | `string` | `"V"` | Phím chính của tổ hợp phím tắt |
| `history.retention_days` | `u32` | `90` | Số ngày lưu mục chưa ghim (`0` để tắt xóa theo ngày) |
| `history.max_items` | `u32` | `5000` | Số mục chưa ghim tối đa (`>= 1`) |
| `history.max_image_mb` | `u32` | `25` | Dung lượng ảnh tối đa tính theo MiB (`>= 1`) |
| `appearance.theme` | `string` | `"dark"` | `"dark"`, `"light"` hoặc `"system"` |
| `appearance.backdrop` | `string` | `"mica"` | `"mica"`, `"acrylic"` hoặc `"solid"` |
| `privacy.excluded_apps` | `string[]` | `["1Password.exe", "Bitwarden.exe", "KeePass.exe", "KeePassXC.exe"]` | Danh sách tệp thực thi bị bỏ qua |
| `privacy.fetch_link_previews` | `bool` | `true` | Bật/tắt tải favicon và ảnh Open Graph cho liên kết HTTPS công khai |
| `system.launch_at_startup` | `bool` | `false` | Khởi động cùng Windows (`--minimized`) |

### Đường dẫn dữ liệu cục bộ

- `%APPDATA%\SnapMOB\config.toml` — tệp cấu hình
- `%LOCALAPPDATA%\SnapMOB\history.db` — cơ sở dữ liệu SQLite mã hóa (`WAL` mode)
- `%LOCALAPPDATA%\SnapMOB\blobs\` — dữ liệu ảnh mã hóa và ảnh thu nhỏ `.thumb.enc`
- `%LOCALAPPDATA%\SnapMOB\icons\` — bộ đệm icon ứng dụng nguồn 32×32
- `%LOCALAPPDATA%\SnapMOB\link_previews\` — bộ đệm favicon và ảnh xem trước Open Graph
- `%LOCALAPPDATA%\SnapMOB\master.key` — khóa chính được bảo vệ bằng Windows DPAPI

</details>

## Đóng góp & Lịch sử phiên bản

- Xem [CONTRIBUTING.md](CONTRIBUTING.md) để biết hướng dẫn đóng góp.
- Xem [CHANGELOG.md](CHANGELOG.md) để theo dõi thay đổi theo phiên bản.

## Giấy phép

Phát hành theo [Apache License, Version 2.0](LICENSE).
