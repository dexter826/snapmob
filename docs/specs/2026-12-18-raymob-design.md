# Tài liệu thiết kế kỹ thuật — RayMOB

**Ngày:** 2026-12-18  
**Trạng thái:** Sẵn sàng phê duyệt (Đã hoàn tất Builder Check & chuẩn hóa theo bộ Rust skills của dự án)  
**Tên ứng dụng:** RayMOB  
**Binary / AppID:** `raymob.exe` / `MOB.RayMOB`  
**Thư mục dự án:** `c:\MyProject\desktop-app\raymob\`  
**Nền tảng mục tiêu:** Windows 11 (x64, bản dựng 22H2+ / `10.0.22621+`)  

---

## 1. Bối cảnh và mục tiêu cốt lõi

Người dùng hiện sử dụng Raycast trên Windows chủ yếu cho tính năng **Clipboard History**, nhưng toàn bộ bộ công cụ Raycast tiêu tốn nhiều tài nguyên và dư thừa các tính năng không dùng tới. Các ứng dụng clipboard khác trên Windows chưa tái tạo được bố cục 2 cột trực quan và luồng thao tác ưu tiên bàn phím đặc trưng của Raycast.

**RayMOB** là ứng dụng desktop Windows 11 thuần Rust, gọn nhẹ, hoàn toàn offline, tái tạo trọn vẹn trải nghiệm **Clipboard History** của Raycast cả về thẩm mỹ lẫn thao tác, được xây dựng theo tiêu chuẩn ứng dụng hoàn chỉnh (kiến trúc Hexagonal sạch, tách lớp bền vững, tuân thủ chuẩn mã nguồn Rust trong `.agents/skills`, đóng gói cài đặt MSI chính quy) mà không nhồi nhét tính năng phụ ngoài luồng copy-paste cốt lõi.

### Nguyên tắc kỹ thuật
- Không chắp vá tạm thời, không chấp nhận giải pháp đường tắt khó bảo trì.
- Ưu tiên cấu trúc module đúng chuẩn (Hexagonal / Ports & Adapters), ranh giới phụ thuộc một chiều rõ ràng giữa nghiệp vụ, lưu trữ, tầng hệ điều hành và giao diện.
- Không nhồi nhét tính năng phụ (anti-over-engineering), dồn toàn bộ độ hoàn thiện vào vòng lặp cốt lõi: bắt clipboard, tìm kiếm tức thì, xem trước rõ ràng, dán tin cậy và chạy nền siêu nhẹ.

---

## 2. Mục tiêu, Phi mục tiêu và Phản mục tiêu

### Mục tiêu (Goals)
1. **Nhẹ và phản hồi tức thì**: 100% native Rust (không nhúng WebView2/Electron/Chromium), mục tiêu RAM khi chạy nền khoảng 20–40 MB (ngưỡng tối đa chấp nhận được ~50 MB khi giữ cửa sổ ấm để mở dưới 50 ms), lọc tìm kiếm dưới 5 ms với 5.000 mục.
2. **Trải nghiệm chuẩn Raycast Clipboard**: cửa sổ nổi 2 cột (danh sách trái, preview + metadata phải), điều hướng 100% bằng bàn phím, lọc loại (`Ctrl+P`), Action Panel (`Ctrl+K`), Settings (`Ctrl+,`), phím tắt toàn cục hỗ trợ **`Win+V`**, và nhấn `Enter` dán thẳng vào ứng dụng đang làm việc trước đó.
3. **Đủ 6 loại dữ liệu clipboard**: Plain Text, Link, Email, Color, Image và File (gộp nhiều file copy cùng lúc thành 1 mục).
4. **Ngôn ngữ giao diện đồng nhất**: toàn bộ giao diện (nhãn, Action Panel, Settings, Tray, thông báo, mốc thời gian) bằng **tiếng Anh** khớp thuật ngữ Raycast (không dựng tầng i18n), đồng thời hỗ trợ đầy đủ hiển thị, bộ gõ tiếng Việt (UniKey/EVKey/Windows Telex) và tìm kiếm tiếng Việt có dấu lẫn không dấu.
5. **An toàn dữ liệu cục bộ và hoàn toàn offline**: lưu trữ bền vững cục bộ được mã hóa (SQLite bundled + AEAD thuần Rust + Windows DPAPI), tôn trọng cờ bảo mật clipboard của Windows, hỗ trợ danh sách ứng dụng loại trừ, tuyệt đối không gọi mạng ra ngoài.
6. **Hoàn thiện ở mức ứng dụng Windows chính quy**: icon thật của ứng dụng nguồn (Win32 & UWP/MSIX), Theme Dark/Light/System, bo góc và nền Mica/Acrylic bằng DWM API chính thức, System Tray, khởi động cùng Windows, và đóng gói bằng bộ cài Windows MSI chuẩn (WiX).

### Phi mục tiêu (Non-Goals)
- Không làm ứng dụng launcher tìm app, trình chạy script, hệ thống plugin hay trình quản lý Snippets.
- Không làm OCR đọc chữ từ ảnh và không làm đọc mã QR.
- Không làm chỉnh sửa nội dung inline (`Edit Content`) hoặc đổi tên mục (`Rename Entry`).
- Không lưu giữ và tái tạo định dạng Rich Text / HTML / RTF (mọi văn bản giàu định dạng được chuẩn hóa về Plain Text ngay khi bắt, nên cũng không có công tắc `prefer_plain_text` thừa).
- Không hỗ trợ đa ngôn ngữ giao diện (i18n); UI giữ duy nhất tiếng Anh.
- Không đồng bộ đám mây, không thu thập telemetry, không tự gọi mạng kiểm tra bản cập nhật.
- Không hỗ trợ macOS hay Linux ở phiên bản này (nhưng tầng OS đặt sau các Port trait sạch trong `raymob-core` để kiểm thử đơn vị và mở rộng về sau).

### Phản mục tiêu (Anti-Goals — thất bại dù chạy được)
- Kéo WebView2/Chromium hoặc làm rò rỉ bộ nhớ khiến tiến trình nền phình vượt mức một ứng dụng native nhỏ gọn.
- Hiện nút trên Taskbar hoặc `Alt+Tab`, chớp nền trắng khi mở cửa sổ, hoặc làm bật Start Menu khi nhấn `Win+V`.
- Sửa Registry hệ thống để cướp `Win+V` dẫn tới hỏng phím tắt Windows khi thoát hoặc gỡ ứng dụng.
- Dán thất bại im lặng khi cửa sổ đích chạy quyền Administrator.
- Ghi lại mật khẩu từ các trình quản lý mật khẩu đã gắn cờ bảo mật clipboard của Windows.
- Để kiểu dữ liệu GPUI lọt xuống `raymob-core`, `raymob-storage` hoặc `raymob-platform`, hoặc để `unsafe` Win32 rò rỉ ra ngoài lớp bọc an toàn của `raymob-platform`.

---

## 3. Ràng buộc môi trường và hệ thống

- **Hệ điều hành**: Windows 11 x64 (`10.0.22621+` cho `DWMWA_SYSTEMBACKDROP_TYPE`; tự động hạ về nền đặc theo theme nếu hệ thống tắt hiệu ứng trong suốt).
- **Chuỗi công cụ build (cần cài đặt trước khi biên dịch)**:
  - Rust toolchain `x86_64-pc-windows-msvc` qua `rustup` (khóa bằng `rust-toolchain.toml`, tối thiểu Rust `1.85` / `edition = "2024"`).
  - Visual Studio Build Tools với workload *Desktop development with C++* và Windows 11 SDK.
  - `CMake` (yêu cầu biên dịch một số phụ thuộc native của GPUI trên Windows).
  - `WiX Toolset` (v4/v5) để đóng gói file `.msi`.
- **Chính sách mạng**: 0 kết nối mạng ở runtime.
- **Định danh thống nhất (Single Source of Truth)**:
  - Tên hiển thị: `RayMOB`
  - Tên binary: `raymob.exe`
  - `AppUserModelID`: `MOB.RayMOB`
  - Thư mục cấu hình: `%APPDATA%\RayMOB\config.toml`
  - Thư mục dữ liệu cục bộ: `%LOCALAPPDATA%\RayMOB\` (`history.db`, `master.key`, `blobs\`, `icons\`)
- **Đơn tiến trình (Single Instance)**: sử dụng Windows Named Mutex (`Local\MOB.RayMOB.SingleInstance`). Khởi chạy lần thứ hai sẽ gửi tín hiệu mở popup của tiến trình đang chạy rồi thoát sạch.
- **Windows Application Manifest**: bản chạy kiểm thử Phase 1 và bản đưa vào MSI phải nhúng `assets/manifest/raymob.exe.manifest` vào tài nguyên ID `1` sau khi liên kết. Manifest khai báo định danh assembly `MOB.RayMOB`, `Microsoft.Windows.Common-Controls` v6 và DPI awareness `PerMonitorV2` để GPUI và hộp thoại/tray hiển thị sắc nét trên màn hình HiDPI.

---

## 4. Các phương án kiến trúc UI đã cân nhắc

### Các hướng đã loại bỏ sớm
- **Tauri / WebView2**: vi phạm yêu cầu thuần native Rust và mục tiêu tối ưu RAM không nhúng nhân trình duyệt.
- **`egui`**: thiên về giao diện công cụ kỹ thuật; typography, IME tiếng Việt và thẩm mỹ kính mờ kiểu Raycast khó đạt chuẩn.
- **Win32 + Direct2D thuần hoặc WinUI 3**: tự xây layout/text-input engine từ đầu hoặc vướng hệ sinh thái binding C++/XAML phức tạp, chi phí bảo trì cao.

### 3 phương án thuần Rust đã so sánh

| Tiêu chí | Phương án A: Slint (`1.19`) | Phương án B: GPUI + `gpui-component` (`gpui-kit`) **[Đã chọn]** | Phương án C: Iced (`daemon` + `tray-icon`) |
| :--- | :--- | :--- | :--- |
| **Chất lượng hiển thị & cảm giác Raycast** | Cao, tách file `.slint` sạch | **Sát Raycast/Zed nhất**: DirectX 11 + DirectWrite, layout kiểu flexbox/Tailwind, `UniformList` mượt 120fps | Khá, cần tự xây nhiều widget tùy biến |
| **Độ ổn định API** | Hậu 1.0, ổn định | Tiền 1.0, API đổi nhanh — cần khóa version và cô lập tầng UI | Tiền 1.0, API đổi giữa các bản 0.x |
| **RAM nền ước tính** | ~15–25 MB | ~20–40 MB | ~15–30 MB |
| **Tray & cửa sổ popup ẩn/hiện** | Tích hợp sẵn (`SystemTrayIcon`, `PopupWindow`, `no-frame`) | Dùng `gpui-tray` + module `HWND` Win32 kiểm soát `ShowWindow`, `WS_EX_TOOLWINDOW` và DWM | Tự ghép `tray-icon` + `muda` + overlay tùy biến |
| **Giấy phép** | Kép (GPLv3 / Royalty-free kèm dòng ghi nhận Slint) | **Apache-2.0** (thoáng hoàn toàn) | **MIT** (thoáng hoàn toàn) |

### Lý do chọn Phương án B (GPUI) và biện pháp giảm rủi ro
Người dùng chọn **Phương án B (GPUI)** để đạt cảm giác giao diện và độ phản hồi sát Raycast nhất trên nền 100% Rust và giấy phép Apache-2.0. Để triệt tiêu rủi ro của framework tiền 1.0 trên Windows, thiết kế áp dụng 3 nguyên tắc bắt buộc:
1. **Cô lập tuyệt đối**: chỉ `crates/raymob` biết tới GPUI; `raymob-core`, `raymob-storage` và `raymob-platform` hoàn toàn độc lập với GPUI.
2. **Khóa phiên bản đồng bộ**: sử dụng bộ phụ thuộc tương thích đồng nhất (`gpui-kit` hoặc cặp `gpui` + `gpui-component` khóa chặt trong `Cargo.lock`).
3. **Kiểm soát Win32 bằng API chính thức**: sử dụng `MicaBackdrop` / `DWMWA_SYSTEMBACKDROP_TYPE` của Windows 11 thay vì `WindowBackgroundAppearance::Blurred` cũ (`SetWindowCompositionAttribute` dễ tắt blur trên DirectComposition), kết hợp module `WindowController` quản lý `HWND` trực tiếp.

---

## 5. Kiến trúc hệ thống chi tiết

### 5.1 Cấu trúc Cargo Workspace (Hexagonal / Ports & Adapters)

```text
c:\MyProject\desktop-app\raymob\
├── Cargo.toml                         # Virtual workspace, shared dependencies & lints
├── Cargo.lock                         # Commit cố định bản build (chuẩn app binary Rust)
├── rust-toolchain.toml                # Khóa Rust channel, rustfmt, clippy, target MSVC
├── .gitignore
├── .editorconfig
├── LICENSE                            # Apache-2.0
├── README.md
├── crates/
│   ├── raymob-core/                   # Domain thuần + Use-case + Port traits (0 Win32, 0 GPUI)
│   │   └── src/
│   │       ├── domain/                # ClipItem, ContentType, ColorValue, Classifier, Dedup
│   │       ├── ports/                 # Traits: HistoryRepository, BlobStore, IconCache,
│   │       │                          #   SecretStore, ClipboardWatcher, HotkeyManager,
│   │       │                          #   PasteEngine, AppInfoProvider, WindowController,
│   │       │                          #   StartupManager
│   │       ├── services/              # ClipboardService, SearchEngine, RetentionService
│   │       └── config/                # Config schema, validation, TOML atomic store
│   ├── raymob-storage/                # Adapter lưu trữ (chỉ phụ thuộc raymob-core)
│   │   └── src/
│   │       ├── crypto/                # ChaCha20-Poly1305 AEAD + HMAC-SHA256
│   │       ├── sqlite/                # rusqlite bundled, migrations, HistoryRepository impl
│   │       ├── blobs/                 # Encrypted image blobs + on-demand LRU thumbnail cache
│   │       └── icons/                 # Source app 32x32 PNG icon disk/memory cache
│   ├── raymob-platform/               # Adapter Windows 11 Win32 (chỉ phụ thuộc raymob-core)
│   │   └── src/
│   │       └── windows/               # clipboard, hotkey, paste, app_info, window_ctrl,
│   │                                  #   dpapi, startup, single_instance, raii_guards
│   └── raymob/                        # Binary crate (raymob.exe): Composition Root + GPUI UI
│       ├── build.rs                   # Nhúng raymob.ico và version info
│       └── src/
│           ├── main.rs                # Single-instance check, wire adapters, boot app
│           ├── coordinator/           # Điều phối luồng nền (Win32 thread, storage worker, UI)
│           ├── tray/                  # System Tray menu & icon state
│           └── ui/
│               ├── theme/             # ThemePalette (Dark/Light/System)
│               ├── components/        # SearchBar, TypeFilter, ActionPanel, MetadataPane, Preview
│               └── views/             # MainPopupView, SettingsView, ConfirmDialog
├── xtask/                             # Chuẩn Rust build automation (vd: cargo xtask msi)
├── assets/
│   ├── icons/                         # raymob.ico, tray icons (normal/paused), SVG type icons
│   └── manifest/
│       └── raymob.exe.manifest        # ComCtl32 v6 + PerMonitorV2 DPI awareness
├── packaging/
│   └── wix/                           # Định nghĩa bộ cài Windows MSI (WiX v4/v5)
└── docs/
    └── specs/
        └── 2026-12-18-raymob-design.md
```

Ranh giới phụ thuộc một chiều (Dependency Inversion):
- `raymob-core` không phụ thuộc bất kỳ crate nội bộ nào; sở hữu toàn bộ domain model, dịch vụ nghiệp vụ và **Port traits** (`src/ports/`).
- `raymob-storage` chỉ phụ thuộc `raymob-core` (cài đặt `HistoryRepository`, `BlobStore`, `IconCache`, nhận `SecretStore` qua trait từ `raymob-core`).
- `raymob-platform` chỉ phụ thuộc `raymob-core` (cài đặt toàn bộ các port hệ điều hành và `SecretStore` bằng Windows 11 Win32).
- `raymob` (binary crate) là **Composition Root** duy nhất kết nối `raymob-core`, `raymob-storage` và `raymob-platform`, chứa toàn bộ mã GPUI, System Tray và vòng đời ứng dụng.

---

### 5.2 Tầng nghiệp vụ và Ports (`crates/raymob-core`)

#### Mô hình dữ liệu chính (Domain Entities & Value Objects)
- Validated Newtypes (`m05-type-driven` / `m09-domain`): `ClipId`, `ContentHash([u8; 32])`, `BlobId`, `EmailAddress`, `HttpUrl`, `ColorValue`, `HotkeyChord`, `ExeName`.
- `ClipItem` (Entity, so sánh định danh theo `ClipId`):
  - `id: ClipId`
  - `content_hash: ContentHash` (HMAC-SHA256 dùng để chống trùng)
  - `content_type: ContentType` (`Text`, `Link`, `Email`, `Color`, `Image`, `File`)
  - `payload: ClipPayload`:
    - `Text { text: String, char_count: usize, word_count: usize }`
    - `Link { url: HttpUrl }`
    - `Email { address: EmailAddress }`
    - `Color { raw: String, rgba: [u8; 4] }`
    - `Image { blob_id: BlobId, width: u32, height: u32, byte_size: u64 }`
    - `File { paths: Vec<PathBuf>, total_size: Option<u64> }`
  - `source_app: SourceAppInfo` (`exe_name: ExeName`, `display_name: String`, `exe_path: Option<PathBuf>`, `icon_key: Option<String>`)
  - `is_pinned: bool`
  - `times_copied: u32`
  - `first_copied_at: i64` (UTC Unix ms)
  - `last_copied_at: i64` (UTC Unix ms)

#### Quy tắc phân loại nội dung (Content Classifier)
`raymob-platform` truyền một `ClipboardSnapshot` đầy đủ cờ hiện diện định dạng (`has_hdrop`, `has_png`, `has_dib`, `has_unicode_text`, `has_office_or_rich_text_formats` gồm `XML Spreadsheet`, `Biff12`, `Csv`, `Rich Text Format`, `HTML Format`) cùng dữ liệu đã trích xuất vào `raymob_core::domain::classifier` để xử lý sạch trường hợp nhiều định dạng đồng tồn tại trên Windows.

*Quyết định thiết kế (Designer call — xử lý đa định dạng Excel/Office)*: áp dụng bảng ưu tiên 6 bước để copy ô từ Excel/Word/LibreOffice không bị biến nhầm thành ảnh không tìm kiếm được, trong khi copy ảnh từ trình duyệt hoặc phần mềm đồ họa vẫn giữ nguyên là `Image`:
1. `has_hdrop` hợp lệ -> `File` (nhiều file copy cùng lúc gom chung vào `paths: Vec<PathBuf>`).
2. `has_unicode_text` và `has_office_or_rich_text_formats` (ví dụ bảng tính Excel/Word đi kèm bitmap `CF_DIB`) -> phân nhánh văn bản ở bước 5.
3. `has_png` (định dạng ảnh `PNG` tường minh) -> `Image`.
4. `has_dib` (`CF_DIBV5`/`CF_DIB`) -> `Image`.
5. `has_unicode_text` -> phân loại chuỗi văn bản:
   - *Quyết định thiết kế (Designer call)*: bỏ qua chuỗi rỗng hoặc chỉ toàn khoảng trắng/xuống dòng để tránh rác lịch sử.
   - Kiểm tra bản `trim()` một dòng theo thứ tự ưu tiên chặt:
     1. **Color**: khớp mã hex `#RGB`, `#RGBA`, `#RRGGBB`, `#RRGGBBAA`, hoặc hàm CSS `rgb(...)`, `rgba(...)`, `hsl(...)`, `hsla(...)` hợp lệ -> `Color` (lưu `raw` nguyên bản và `rgba` đã chuẩn hóa để dựng ô màu).
     2. **Link**: khớp URL hợp lệ có scheme `http://` hoặc `https://` không chứa khoảng trắng -> `Link`.
     3. **Email**: khớp địa chỉ email chuẩn đơn lẻ không chứa khoảng trắng -> `Email`.
     4. Mặc định -> `Text`.
6. Không khớp định dạng nào được hỗ trợ -> bỏ qua.

#### Quy tắc chống trùng (Deduplication)
- Tính HMAC-SHA256 (khóa suy xuất từ `master.key`) trên payload chuẩn hóa:
  - Văn bản (`Text`/`Link`/`Email`/`Color`): hash theo byte UTF-8 nguyên bản kèm thẻ phân loại để không gộp nhầm khác loại.
  - Ảnh: hash theo byte ảnh RGBA chuẩn hóa (hoặc PNG chuẩn hóa) để cùng một ảnh copy lại từ hai app khác nhau vẫn nhận ra trùng.
  - File: hash theo danh sách đường dẫn chuẩn hóa đã sắp xếp.
- Khi trùng `content_hash` với một mục đã có: **không tạo bản ghi mới**; cập nhật `times_copied += 1`, `last_copied_at = now`, cập nhật `source_app` sang app vừa copy, giữ nguyên `first_copied_at` và trạng thái `is_pinned`, đồng thời đẩy mục lên đầu nhóm tương ứng.

#### Bộ máy tìm kiếm tức thì (Search Engine)
- Giữ một chỉ mục nhẹ duy nhất trong RAM (`SearchIndex`), chỉ chứa metadata và chuỗi tìm kiếm cho mỗi mục (với `Text` giới hạn chuỗi index hợp lý, ví dụ tối đa 64 KB/mục, **không giữ dữ liệu ảnh trong RAM**).
- Chuẩn hóa tìm tiếng Việt: song song với văn bản gốc, lưu sẵn bản đã bỏ dấu (Unicode NFD loại bỏ combining marks + chuyển `đ/Đ` thành `d/D`). Khi người dùng gõ không dấu (`hoa don`) sẽ khớp cả `hóa đơn` lẫn `hoa don`; khi người dùng gõ có dấu (`hóa đơn`) sẽ so khớp chính xác có dấu.
- Thuật toán khớp: dùng `nucleo-matcher` (smart-case, ưu tiên khớp chính xác và tiền tố trước khớp mờ), tìm trên nội dung text, đường dẫn/tên file, giá trị màu và tên ứng dụng nguồn.
- Lọc theo loại (`TypeFilter`: `All`, `Text`, `Image`, `File`, `Link`, `Email`, `Color`) áp dụng trước khi chấm điểm.
- Thứ tự hiển thị:
  - Khi ô tìm kiếm trống: nhóm `Pinned` ở trên cùng (`last_copied_at DESC`), tiếp theo là các mục chưa Pin gom nhóm theo mốc ngày địa phương (`Today`, `Yesterday`, `This Week`, `Earlier`), mỗi nhóm sắp xếp `last_copied_at DESC`.
  - *Quyết định thiết kế (Designer call)*: khi ô tìm kiếm có từ khóa, giữ mục `Pinned` khớp kết quả trong nhóm `Pinned` phía trên nhóm kết quả thường; bên trong mỗi nhóm sắp theo điểm khớp giảm dần, hòa điểm thì lấy `last_copied_at DESC`.

#### Chính sách lưu giữ và dọn dẹp (Retention Policy)
- Chạy định kỳ sau mỗi lần ghi (được tiết lưu nhẹ) và khi khởi động app.
- Xóa các mục **chưa Pin** (`is_pinned = false`) vi phạm `retention_days` (mặc định 90 ngày; hỗ trợ `0` = không giới hạn thời gian) hoặc vượt quá `max_items` (mặc định 5.000 mục, giữ các mục mới nhất theo `last_copied_at`).
- Mục đã Pin **không bao giờ** bị xóa tự động bởi hạn mức.
- Trả về danh sách `BlobId` đã xóa để `raymob-storage` dọn file ảnh mã hóa tương ứng.

#### Cấu hình (`config.toml`)
Lưu tại `%APPDATA%\RayMOB\config.toml`, ghi nguyên tử (ghi file tạm rồi rename) để tránh hỏng cấu hình khi mất điện:

```toml
schema_version = 1

[hotkey]
modifiers = ["Win"]
key = "V"

[history]
retention_days = 90
max_items = 5000
max_image_mb = 25

[appearance]
theme = "dark"        # "dark" | "light" | "system"
backdrop = "mica"     # "mica" | "acrylic" | "solid"

[privacy]
excluded_apps = [
  "1Password.exe",
  "Bitwarden.exe",
  "KeePass.exe",
  "KeePassXC.exe"
]

[system]
launch_at_startup = false
```

---

### 5.3 Tầng lưu trữ và bảo mật (`crates/raymob-storage`)

- **Cơ sở dữ liệu**: `rusqlite` với tính năng `bundled` (không phụ thuộc DLL ngoài), bật `WAL` mode, `foreign_keys = ON`, quản lý nâng cấp lược đồ qua bảng `schema_migrations`.
- **Mã hóa dữ liệu cục bộ (Pure-Rust AEAD + Windows DPAPI)**:
  - Lần chạy đầu: sinh khóa chính ngẫu nhiên 32 byte bằng CSPRNG, bọc qua `SecretStore` (cài đặt bằng Windows DPAPI `CryptProtectData`, gắn phạm vi user hiện tại) và lưu vào `%LOCALAPPDATA%\RayMOB\master.key`.
  - Khi chạy: giải bọc `master.key` một lần vào bộ nhớ (tự xóa sạch RAM khi drop bằng `zeroize`).
  - Mọi trường nhạy cảm trong bảng `clip_items` (`payload_ciphertext`, `search_text_ciphertext`) và mọi file ảnh trong `%LOCALAPPDATA%\RayMOB\blobs\<blob_id>.enc` được mã hóa bằng `chacha20poly1305` với nonce 96-bit ngẫu nhiên mỗi bản ghi và AAD gắn với `item_id`/`blob_id`.
  - Metadata không nhạy cảm phục vụ sắp xếp/dọn dẹp (`id`, `content_hash`, `content_type`, `is_pinned`, `times_copied`, `first_copied_at`, `last_copied_at`, `source_app_name`, `icon_key`) giữ dạng cột chuẩn để truy vấn nhanh; riêng `content_hash` dùng HMAC-SHA256 suy xuất từ master key.
  - Nếu file `master.key` bị hỏng hoặc không thể giải mã (ví dụ đổi SID user), app không sập: sao lưu DB cũ sang `.bak` và thông báo rõ để khởi tạo lại kho lưu mới an toàn.
- **Lưu trữ ảnh và cache thumbnail**:
  - Ảnh copy được nén thành PNG chuẩn, kiểm tra giới hạn `max_image_mb` (mặc định 25 MB; vượt quá thì bỏ qua có ghi log, không lưu).
  - Không lưu file thumbnail thừa trên ổ đĩa. Khi UI hiển thị preview hoặc thumbnail danh sách, `raymob-storage` giải mã và decode bất đồng bộ trên worker thread, giữ trong LRU cache bộ nhớ giới hạn (tối đa ~24 ảnh / ~32 MB). Khi cửa sổ RayMOB ẩn đi, thu gọn cache ảnh giải mã ngay để đưa RAM về mức nền.
  - Quét dọn file blob mồ côi (`blobs/*.enc` không còn tham chiếu trong DB) khi khởi động ở nền.
- **Cache icon ứng dụng nguồn**:
  - Lưu file PNG 32x32 tại `%LOCALAPPDATA%\RayMOB\icons\<exe_hash>.png` kết hợp cache nhỏ trong RAM để không lặp lại lời gọi Shell API tốn thời gian.

---

### 5.4 Tầng tích hợp Windows 11 (`crates/raymob-platform`)

Cài đặt toàn bộ các Port trait từ `raymob-core::ports` sử dụng crate `windows` chính chủ của Microsoft. Mọi tài nguyên Win32 (`HHOOK`, `HWND`, `HANDLE`, `HICON`, phiên `OpenClipboard`, bộ đệm DPAPI `LocalFree`) đều được bọc trong **RAII `Drop` guard** (`windows/raii_guards.rs`) để bảo đảm không bao giờ rò rỉ handle hay kẹt khóa clipboard khi thoát sớm do lỗi.

#### 1. Lắng nghe Clipboard (`ClipboardWatcher`)
- Tạo cửa sổ nhận thông điệp ẩn (`HWND_MESSAGE`) và gọi `AddClipboardFormatListener` (hoàn toàn event-driven, không polling định kỳ).
- **Tránh vòng lặp tự ghi**: trước khi RayMOB tự ghi clipboard (khi Copy/Paste), dùng cờ nguyên tử (`AtomicU64` / `AtomicBool`) kết hợp `GetClipboardSequenceNumber()` dự kiến để không ghi nhận lại thao tác của chính mình.
- **Lọc dữ liệu nhạy cảm trước khi đọc nội dung**:
  - Kiểm tra định dạng `ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory` (nếu giá trị DWORD là `0`), và `Clipboard Viewer Ignore`. Nếu bất kỳ cờ nào yêu cầu bỏ qua -> dừng ngay lập tức, không đọc nội dung clipboard.
  - Kiểm tra tiến trình nguồn có thuộc `config.privacy.excluded_apps` (so sánh không phân biệt hoa thường) -> nếu có thì bỏ qua.
- **Trích xuất ứng dụng nguồn (`AppInfoProvider`)**:
  - Lấy `GetForegroundWindow()` (dự phòng `GetClipboardOwner()` nếu foreground thuộc shell), lấy PID qua `GetWindowThreadProcessId` -> `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` -> `QueryFullProcessImageNameW`.
  - Với ứng dụng UWP/MSIX bọc trong `ApplicationFrameHost.exe`: duyệt cửa sổ con lớp `Windows.UI.Core.CoreWindow` để tìm đúng PID thật của ứng dụng.
  - Đọc tên hiển thị từ PE Version Resource (`FileDescription`/`ProductName`, dự phòng tên file bỏ `.exe`).
  - Trích xuất icon 32x32 RGBA từ `.exe` (`PrivateExtractIconsW` / `SHGetFileInfoW`) và hỗ trợ đọc logo từ gói MSIX/Appx manifest cho ứng dụng UWP.

#### 2. Hệ thống phím tắt toàn cục 2 tầng (`HotkeyManager`)
Chạy trên một luồng Win32 message loop riêng biệt để không bao giờ bị nghẽn bởi UI hay disk I/O:
- **Khi phím tắt KHÔNG chứa phím `Win`** (ví dụ `Alt+V`, `Ctrl+Shift+V`): dùng `RegisterHotKey` chuẩn của Windows, không cài hook bàn phím.
- **Khi phím tắt CÓ chứa phím `Win`** (mặc định **`Win+V`**): cài `SetWindowsHookExW(WH_KEYBOARD_LL, ...)`.
  - Trạng thái hook được đồng bộ qua `OnceLock` + `Atomic*` / `parking_lot::Mutex` (tuyệt đối không dùng `static mut`); thân callback bọc trong `std::panic::catch_unwind` để không bao giờ unwind qua biên FFI.
  - Callback cực ngắn (<1 ms, an toàn xa ngưỡng `LowLevelHooksTimeout` ~300 ms): chỉ kiểm tra tổ hợp phím đang giữ; khi khớp phím mục tiêu (`VK_V` cùng `VK_LWIN`/`VK_RWIN` và đúng modifier), trả `LRESULT(1)` chặn cả `KEYDOWN` và `KEYUP` của phím đó, bơm một phím giả vô hại (`0xFF` / `VK_NONAME` qua `SendInput`) để Explorer không mở Start Menu khi nhả phím `Win`, và đẩy sự kiện qua `crossbeam::channel` đánh thức UI.
  - Mọi phím khác được chuyển tiếp ngay qua `CallNextHookEx`, không cản trở bộ gõ tiếng Việt (UniKey/EVKey/Windows Telex).
  - Không sửa bất kỳ khóa Registry nào; khi đổi sang phím tắt không có `Win` hoặc thoát ứng dụng, `Drop` của guard gọi `UnhookWindowsHookEx` trả lại `Win+V` mặc định của Windows ngay lập tức.
  - **Giới hạn Windows UIPI được chấp nhận**: do ứng dụng cài theo phạm vi `perUser` và chạy quyền thường (không UAC, không ký số `uiAccess="true"`), Windows UIPI sẽ bỏ qua `WH_KEYBOARD_LL` khi cửa sổ đang focus chạy quyền **Administrator** (khi đó nhấn `Win+V` mở clipboard mặc định của Windows). Trong tình huống đó người dùng mở RayMOB bằng click System Tray hoặc cấu hình phím tắt không chứa phím `Win` (dùng `RegisterHotKey`).

#### 3. Cơ chế dán tin cậy và xử lý tình huống biên (`PasteEngine`)
- Ngay tại thời điểm phím tắt bật RayMOB được kích hoạt (trước khi hiện cửa sổ), lưu lại `previous_hwnd = GetForegroundWindow()`.
- Bảng điều phối ghi clipboard theo loại:
  - `Enter` (Paste vào app trước): `Text`/`Link`/`Email`/`Color` ghi `CF_UNICODETEXT`; `Image` ghi `PNG` + `CF_DIB`; `File` ghi `CF_HDROP`.
  - `Shift+Enter` (`Paste File Paths`, chỉ áp dụng cho mục `File`): ghi danh sách đường dẫn file ngăn cách bởi dấu xuống dòng (`\r\n`) dưới dạng `CF_UNICODETEXT`.
- Quy trình dán (`Enter` hoặc `Shift+Enter` trên mục `File`):
  1. Ghi nội dung đã chọn lên clipboard Windows theo bảng điều phối ở trên. Bật chặn tự bắt sự kiện và đẩy mục lên đầu lịch sử.
  2. Kiểm tra quyền cửa sổ đích (`previous_hwnd`) bằng `OpenProcessToken` (`TokenElevation`):
     - Nếu cửa sổ đích chạy quyền **Administrator** trong khi RayMOB chạy quyền thường (Windows UIPI sẽ chặn `SendInput`): không chạy vòng lặp vô ích và không đòi quyền Admin; hiển thị thông báo tiếng Anh gọn ngay trong thanh trạng thái/toast (`"Target window runs as Administrator — copied to clipboard, press Ctrl+V"`) và giữ nội dung sẵn trong clipboard.
  3. Với cửa sổ thường: ẩn cửa sổ RayMOB, trả focus về `previous_hwnd` (`SetForegroundWindow`), kiểm tra nhanh trạng thái focus (giới hạn tối đa ~120 ms), đợi các phím modifier (`Win`/`Ctrl`/`Alt`/`Shift`) nhả ra để tránh dính phím tổ hợp, rồi phát `Ctrl+V` bằng `SendInput`.
- Khi nhấn `Ctrl+Enter`: chỉ ghi lên clipboard Windows (bật chặn tự bắt sự kiện), đẩy mục lên đầu lịch sử, ẩn cửa sổ và hiển thị phản hồi ngắn, **không** phát `Ctrl+V`.

#### 4. Kiểm soát cửa sổ, đa màn hình và nền Windows 11 (`WindowController`)
- Áp kiểu cửa sổ `WS_EX_TOOLWINDOW` và gỡ `WS_EX_APPWINDOW` trên `HWND` của GPUI để ẩn hoàn toàn khỏi Taskbar và `Alt+Tab`.
- Bo góc gốc Windows 11 qua `DWMWA_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND`.
- Đồng bộ màu viền/khung hệ thống qua `DWMWA_USE_IMMERSIVE_DARK_MODE`.
- Áp nền `DWMWA_SYSTEMBACKDROP_TYPE`: `DWMSBT_MAINWINDOW` (Mica), `DWMSBT_TRANSIENTWINDOW` (Acrylic), hoặc `DWMSBT_NONE` (Solid).
- **Định vị đa màn hình**: lấy màn hình chứa `previous_hwnd` qua `MonitorFromWindow(..., MONITOR_DEFAULTTONEAREST)` (nếu không hợp lệ thì fallback theo vị trí con trỏ chuột `MonitorFromPoint`), đọc vùng làm việc `rcWork` (trừ Taskbar), nhân tỉ lệ DPI của màn hình đó (`GetDpiForMonitor`), căn giữa cửa sổ (`820x540` logical px, giới hạn tối đa 90% vùng làm việc) trước khi gọi `ShowWindow(SW_SHOW)` và `SetForegroundWindow`.
- Tự động ẩn cửa sổ khi mất focus (`WM_ACTIVATE` với `WA_INACTIVE`), ngoại trừ khi các lớp phủ nội bộ (`Ctrl+K`, `Ctrl+P`, hộp xác nhận, `Settings`) đang mở trong chính cửa sổ đó.

---

### 5.5 Giao diện người dùng và tương tác (`crates/raymob` — GPUI)

#### Phác thảo bố cục cửa sổ chính (Raycast Clipboard 2 cột)

```text
┌──────────────────────────────────────────────────────────────────────────────┐
│ [🔍] Search clipboard history...                         [ All Types ▾ ^P ] │
├─────────────────────────────────┬────────────────────────────────────────────┤
│ PINNED                          │                                            │
│  [T] https://docs.rs/gpui  [📌] │  https://docs.rs/gpui                      │
│  [■] #1E1E2E               [📌] │                                            │
│                                 │  (Khung xem trước nội dung: văn bản cuộn,  │
│ TODAY                           │   ảnh tự co tỉ lệ, ô màu lớn kèm HEX/RGB/  │
│ ▶[I] Screenshot 1920x1080       │   HSL, hoặc danh sách đường dẫn file)      │
│  [T] SELECT id, content FROM... │                                            │
│  [F] 3 files (spec.md, ...)     ├────────────────────────────────────────────┤
│  [@] dev@example.com            │  Copied From     [Icon] Windows Terminal   │
│                                 │  Content Type    Image                     │
│ YESTERDAY                       │  Dimensions      1920 × 1080 (412 KB)      │
│  [T] ghi chú cuộc họp...        │  Times Copied    2                         │
│                                 │  Last Copied     Today at 22:45            │
│                                 │  First Copied    Today at 21:10            │
├─────────────────────────────────┴────────────────────────────────────────────┤
│ [RayMOB]                                   Paste to Terminal [↵] | Actions [^K]
└──────────────────────────────────────────────────────────────────────────────┘
```

#### Hành vi tương tác bàn phím cốt lõi
- **Mở popup (`Win+V` hoặc phím tắt cấu hình)**: ô tìm kiếm tự động nhận focus (hỗ trợ gõ tiếng Việt IME/UniKey/EVKey), xóa trắng từ khóa cũ, đưa bộ lọc về `All Types`, chọn sẵn mục đầu tiên.
- **Tách bạch phím soạn thảo ô tìm kiếm trên Windows**: giữ nguyên `Ctrl+X` (Cut), `Ctrl+C`/`Ctrl+V`/`Ctrl+A` và `Home`/`End` cho chỉnh sửa văn bản trong ô tìm kiếm; không để phím tắt danh sách đụng phím soạn thảo tiêu chuẩn của Windows.
- **Di chuyển danh sách**: `↑` / `↓`, `PageUp` / `PageDown`, `Ctrl+Home` / `Ctrl+End` hoạt động ngay cả khi con trỏ đang trong ô tìm kiếm; hỗ trợ cuộn chuột và click/double-click.
- **Phím tắt hành động trực tiếp**:
  - `Enter`: Paste vào ứng dụng đang active.
  - `Shift+Enter`: `Paste File Paths` (chỉ có hiệu lực khi mục đang chọn là `File`, dán đường dẫn dạng văn bản thuần).
  - `Ctrl+Enter`: Copy to Clipboard (không tự dán).
  - `Ctrl+P`: mở/đóng dropdown lọc loại (`All Types`, `Text`, `Images`, `Files`, `Links`, `Emails`, `Colors`).
  - `Ctrl+K`: mở/đóng **Action Panel** neo ở góc dưới phải (có ô gõ lọc lệnh nhanh bên trong).
  - `Ctrl+Shift+P`: Pin / Unpin mục đang chọn.
  - `Ctrl+Delete`: xóa mục đang chọn (xóa ngay với mục thường; hiện hộp xác nhận nội tuyến nếu mục đang được `Pin`).
  - `Ctrl+Shift+Delete`: xóa toàn bộ lịch sử (hiện hộp xác nhận nội tuyến, mặc định chọn an toàn là xóa các mục chưa Pin và có tùy chọn xóa gồm cả mục đã Pin).
  - `Ctrl+,`: mở trang **Settings** ngay trong cửa sổ RayMOB (`Esc` hoặc nút quay lại trở về danh sách).
  - `Esc` / `Ctrl+W`: đóng lớp phủ đang mở (`Ctrl+K` / `Ctrl+P` / hộp xác nhận / Settings); nếu đang ở màn chính thì ẩn cửa sổ về System Tray.

#### Danh sách lệnh trong Action Panel (`Ctrl+K`)
Hiển thị bằng tiếng Anh theo ngữ cảnh loại mục đang chọn:
1. `Paste to <Active App>` (`Enter`)
2. `Copy to Clipboard` (`Ctrl+Enter`)
3. `Paste File Paths` (`Shift+Enter` — chỉ hiện với `File`)
4. `Open in Browser` (chỉ hiện với `Link`) / `Reveal in Explorer` (chỉ hiện với `File`)
5. `Pin Entry` / `Unpin Entry` (`Ctrl+Shift+P`)
6. `Delete Entry` (`Ctrl+Delete`)
7. `Delete All Entries` (`Ctrl+Shift+Delete`)
8. `Settings...` (`Ctrl+,`)

#### Trang Settings (`Ctrl+,`)
Một trang cuộn gọn duy nhất bằng tiếng Anh, đọc/ghi trực tiếp `config.toml`:
- **Hotkey Recorder**: nhấn để ghi tổ hợp phím mới (hỗ trợ cả tổ hợp chứa phím `Win`), hiển thị trạng thái đang dùng `RegisterHotKey` hay `WH_KEYBOARD_LL`, có nút reset về `Win+V`.
- **History Retention**: số ngày lưu (`7`, `30`, `90`, `365`, `Unlimited`), số mục tối đa, dung lượng ảnh tối đa (MB).
- **Appearance**: chọn Theme (`Dark`, `Light`, `System`) và Backdrop (`Mica`, `Acrylic`, `Solid`), áp dụng tức thì.
- **Privacy / Excluded Apps**: thêm/xóa tên file `.exe` cần bỏ qua.
- **System**: công tắc `Launch RayMOB at Windows Startup`.
- **Danger Zone**: nút `Clear All History` (có hộp xác nhận).

#### System Tray (`gpui-tray`)
- Biểu tượng RayMOB luôn nằm ở khay hệ thống (có biến thể icon/tooltip riêng khi đang ở trạng thái Pause Monitoring).
- Click chuột trái: bật/ẩn cửa sổ RayMOB.
- Menu chuột phải:
  - `Open RayMOB`
  - `Pause Monitoring` (có dấu kiểm khi đang tạm dừng)
  - `Settings...`
  - `---`
  - `Quit RayMOB`

#### Hệ thống Theme Token
Định nghĩa tập trung một `ThemePalette` struct (bề mặt nền, viền chia, màu chữ chính/phụ, màu nền mục đang chọn, màu badge loại dữ liệu, màu nhấn) với 2 bảng chuẩn **Dark** (mặc định, phong cách Raycast) và **Light**; chế độ **System** lắng nghe khóa `AppsUseLightTheme` của Windows Registry (`WM_SETTINGCHANGE`) để tự động chuyển theo hệ điều hành.

---

### 5.6 Đóng gói ứng dụng Windows (`packaging/wix/` & `xtask/`)

- **`crates/raymob/build.rs`**: biên dịch và nhúng file tài nguyên Windows (`.rc`) chứa:
  - Biểu tượng đa phân giải `assets/icons/raymob.ico` (`16`, `24`, `32`, `48`, `256` px).
  - Thông tin phiên bản (`ProductName = "RayMOB"`, `FileDescription = "RayMOB Clipboard History"`, version đồng bộ từ `Cargo.toml`).
- **Application Manifest**: sau khi build, dùng `mt.exe` của Windows SDK để nhúng `assets/manifest/raymob.exe.manifest` vào tài nguyên ID `1` trên bản sao của release binary. Giữ nguyên binary do Cargo tạo.
- **Bộ cài MSI (WiX v4/v5 tại `packaging/wix/`) & tự động hóa (`xtask/`)**:
  - `cargo xtask msi` kiểm tra bản build release, nhúng và kiểm tra manifest trên bản sao, thu thập asset và đóng gói bản sao đó vào `.msi` trong cùng workspace Rust.
  - Phạm vi cài đặt `perUser` (cài vào `%LocalAppData%\Programs\RayMOB`, không đòi hộp thoại UAC, vẫn đăng ký đầy đủ trong Windows *Installed Apps / Add or Remove Programs*).
  - Tạo shortcut trong Start Menu gắn `System.AppUserModel.ID = MOB.RayMOB`.
  - Hỗ trợ `MajorUpgrade` cài đè nâng cấp phiên bản mới sạch sẽ, giữ nguyên toàn bộ cấu hình ở `%APPDATA%\RayMOB` và lịch sử đã mã hóa ở `%LOCALAPPDATA%\RayMOB`.
  - Khi gỡ cài đặt: dừng tiến trình đang chạy sạch sẽ (qua Windows Restart Manager / tín hiệu đóng), dọn shortcut Start Menu, dọn khóa Registry tự khởi động (`HKCU\...\Run\RayMOB`) và file chương trình.

---

### 5.7 Tiêu chuẩn mã nguồn Rust (theo `.agents/skills` của dự án)

Áp dụng nhất quán trên toàn workspace theo bộ skill đã cài trong `raymob/.agents/skills/`:
- **Cấu hình workspace**: `edition = "2024"`, `rust-version = "1.85"` (hoặc mức cao hơn nếu GPUI yêu cầu); bật `[workspace.lints.rust] unsafe_code = "warn"` và `[workspace.lints.clippy] all = "warn", pedantic = "warn"`.
- **An toàn `unsafe` & FFI (`unsafe-checker`)**:
  - Bật `#![forbid(unsafe_code)]` ở `raymob-core` và `raymob-storage`.
  - Cô lập toàn bộ `unsafe` Win32 trong `raymob-platform`; mọi khối `unsafe` bắt buộc có `// SAFETY:` giải thích bất biến; mọi hàm `pub unsafe fn` bắt buộc có mục doc `# Safety`.
  - Tuyệt đối không dùng `static mut`, không panic qua biên FFI (`catch_unwind` ở mọi callback Win32), mọi handle/resource hệ điều hành phải có RAII `Drop` guard (`m12-lifecycle`).
- **Xử lý lỗi (`m06-error-handling`)**:
  - Các thư viện nội bộ (`raymob-core`, `raymob-storage`, `raymob-platform`) định nghĩa kiểu lỗi có cấu trúc bằng `thiserror`.
  - Binary `raymob` (và `xtask`) dùng `anyhow` kèm `.context(...)` tại ranh giới điều phối.
  - Không dùng `.unwrap()` trong mã sản phẩm; chỉ dùng `.expect("lý do bất biến")` khi bất biến được chứng minh.
- **Quy ước và đồng thời hiện đại (`coding-guidelines`, `m07-concurrency`)**:
  - Không đặt tiền tố `get_` cho getter (`fn name()`, không `fn get_name()`), tuân thủ chuẩn `as_`/`to_`/`into_`, tiền tố `G_` cho biến `static`.
  - Dùng `std::sync::OnceLock` / `LazyLock` (không dùng `lazy_static!`/`once_cell`), `crossbeam::channel` (không dùng `std::sync::mpsc`), `parking_lot::Mutex`, và `Atomic*` cho cờ nguyên thủy.

---

## 6. Chiến lược kiểm chứng và chất lượng

1. **Cổng Go/No-Go nền tảng sớm (Phase 1 Vertical Slice)**: trước khi dựng các màn hình đầy đủ, dựng vỏ tối thiểu gồm GPUI + `gpui-tray` + `WH_KEYBOARD_LL` (`Win+V`) + DWM Mica/bo góc + ô nhập tiếng Việt để đo kiểm trực tiếp trên Windows 11 thật.
   - **Tiêu chí bắt buộc vượt cổng**: (a) gõ tiếng Việt UniKey/EVKey/Windows Telex không lỗi lặp/mất chữ, (b) ẩn/hiện cửa sổ dưới 50 ms không chớp nền trắng và không bật Start Menu khi nhấn `Win+V`, (c) không cần fork hay vá ruột crate `gpui` từ crates.io, và (d) RAM nền khi giữ cửa sổ ấm không vượt ~50 MB.
   - **Quy tắc xử lý khi đụng giới hạn**: nếu chỉ riêng hiệu ứng Acrylic gặp xung đột với DirectComposition -> tự động hạ về Mica hoặc nền đặc theo theme; nếu bất kỳ tiêu chí bắt buộc nào ở trên thất bại -> dừng sớm và chuyển sạch tầng `crates/raymob` sang **Slint (Phương án A)** trước khi viết giao diện đầy đủ (không ảnh hưởng `raymob-core`, `raymob-storage`, `raymob-platform`).
2. **Kiểm thử tự động theo tầng**:
   - `raymob-core`: unit test đầy đủ cho phân loại 6 loại nội dung (kể cả ma trận Excel/Office + bitmap), chống trùng, tìm kiếm mờ + bỏ dấu tiếng Việt, quy tắc dọn lịch sử bảo vệ mục đã Pin, đọc/ghi/validate `config.toml`.
   - `raymob-storage`: integration test SQLite migrations, mã hóa/giải mã AEAD + phát hiện giả mạo ciphertext, ghi/xóa/quét dọn blob mồ côi, giới hạn LRU cache.
   - `raymob-platform`: unit test các bộ chuyển đổi dữ liệu thuần (parse `CF_HDROP`, parse `DIB`/`PNG`, lọc tên app loại trừ, kiểm tra tổ hợp phím hotkey) và bộ test tích hợp Windows trên máy thật.
3. **Cổng chất lượng bắt buộc**: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, đo RAM nền/RAM mở popup thực tế, và kiểm thử chu trình cài đặt -> nâng cấp -> gỡ cài đặt bằng file `.msi` từ `cargo xtask msi`.

---

## 7. Phần để người xây dựng (Builder) tự quyết định chi tiết

Các chi tiết kỹ thuật bên dưới được để mở cho người triển khai chọn phương án sạch nhất ở thời điểm cài đặt, miễn tuân thủ kiến trúc và ràng buộc ở trên:
- Phiên bản chính xác của `gpui-kit` hoặc cặp `gpui` + `gpui-component` + `gpui-tray` tương thích ổn định nhất trên crates.io khi thiết lập `Cargo.toml`.
- Mã màu chi tiết của các token trong `ThemePalette` (Dark và Light) theo thẩm mỹ trung tính sắc nét của Raycast.
- Thiết kế cụ thể các icon SVG cho 6 loại nội dung và biểu tượng thanh công cụ/tray.
- Cấu trúc schema SQL chi tiết (tên chỉ mục, kiểu ràng buộc cột) đáp ứng đầy đủ các truy vấn và quy tắc mã hóa ở Mục 5.3.
