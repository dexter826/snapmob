# RayMOB

[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg?style=flat-square)](LICENSE)
[![Platform: Windows 11 x64](https://img.shields.io/badge/Platform-Windows%2011%20x64-0078D6.svg?style=flat-square)](Cargo.toml)
[![Rust: >=1.88](https://img.shields.io/badge/Rust-%3E%3D1.88-orange.svg?style=flat-square)](crates/raymob/Cargo.toml)

RayMOB is a local-first clipboard history application for Windows 11 built with Rust and GPUI. It captures, encrypts, indexes, and pastes clipboard items offline through a keyboard-driven two-pane popup.

## Features

- **Six content types with rich previews**: Classifies `Text`, `Link`, `Email`, `Color`, `Image`, and `File` entries. Shows offline image thumbnails in the list and optional public HTTPS favicons and Open Graph link cards. Keeps Excel and Office cell copies as `Text` instead of bitmap captures.
- **Vietnamese-aware fuzzy search**: Matches clipboard text, URLs, emails, color hex codes, file paths, and source application names with `nucleo-matcher` and diacritic folding.
- **Encrypted local storage**: Stores clipboard history in bundled SQLite (`WAL` mode) with per-field ChaCha20-Poly1305 encryption, encrypted image blobs, and a Windows DPAPI-sealed master key.
- **Native Windows 11 desktop integration**: Renders a borderless floating popup with DWM rounded corners, `Mica` / `Acrylic` / `Solid` backdrop modes, `Dark` / `Light` / `System` themes, and a System Tray icon hidden from the Taskbar and `Alt+Tab`.
- **Dual-layer global hotkey and safe paste**: Binds `Win`-key chords via `WH_KEYBOARD_LL` and standard chords via `RegisterHotKey`. Pastes via `SendInput` and warns when a target window runs elevated (UIPI).
- **Privacy filtering**: Skips Windows clipboard privacy formats (`ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory`) and user-configured excluded executables.
- **Per-user MSI packaging**: Builds a non-elevated WiX v5 installer with `WixUI_Minimal`, a **Launch RayMOB** finish option, silent running-instance shutdown, upgrade preservation, and startup-key cleanup on uninstall.

## Architecture

RayMOB uses a four-crate Hexagonal (Ports and Adapters) architecture plus an `xtask` automation crate. Only `raymob-platform` contains `unsafe` Win32 FFI code; `raymob-core`, `raymob-storage`, `raymob`, and `xtask` enforce `#![forbid(unsafe_code)]`.

```mermaid
flowchart LR
    UI["raymob (GPUI Views & Tray)"] --> Coord["AppCoordinator (raymob-worker)"]
    Coord --> LinkWorker["LinkPreviewWorker (raymob-link-preview)"]
    Coord --> Core["raymob-core (Domain, Search, Retention, Config)"]
    Coord --> Storage["raymob-storage (Encrypted SQLite, Blobs & Caches)"]
    Coord --> Platform["raymob-platform (Win32 FFI & WinHTTP Adapters)"]
    LinkWorker --> Storage
    LinkWorker --> Platform
    UI --> Platform
    Storage --> Core
    Platform --> Core
```

### Workspace Crates

| Crate | Path | Safety | Role |
| :--- | :--- | :---: | :--- |
| `raymob-core` | [`crates/raymob-core`](./crates/raymob-core) | `#![forbid(unsafe_code)]` | Validated domain types, six-type classifier, HMAC deduplication, Hexagonal ports, fuzzy search, retention policy, and TOML config store |
| `raymob-storage` | [`crates/raymob-storage`](./crates/raymob-storage) | `#![forbid(unsafe_code)]` | Bundled SQLite `WAL` repository, ChaCha20-Poly1305 AEAD crypto, crash-safe recovery, encrypted image blobs and thumbnails, source-icon cache, and `DiskLinkPreviewCache` |
| `raymob-platform` | [`crates/raymob-platform`](./crates/raymob-platform) | Isolated Win32 FFI | RAII Win32 handles, clipboard watcher/writer, dual-layer hotkey manager, `SendInput` paste engine, DPAPI secret store, DWM backdrop, startup registry, and WinHTTP link-preview fetcher |
| `raymob` | [`crates/raymob`](./crates/raymob) | `#![forbid(unsafe_code)]` | Desktop binary (`raymob.exe`), GPUI two-pane popup, inline overlays, Settings view, System Tray controller, and dual background workers (`AppCoordinator` + `LinkPreviewWorker`) |
| `xtask` | [`xtask`](./xtask) | `#![forbid(unsafe_code)]` | Workspace quality gate (`check`) and MSI packaging pipeline (`msi`) |

<details>
<summary><strong>Repository Directory Glossary</strong></summary>

```text
.
├── crates/               # Four application/library workspace crates
├── xtask/                # Quality gate and WiX v5 MSI build pipeline
├── assets/
│   ├── icons/            # Multi-resolution raymob.ico (16–256px), raymob.svg, tray PNGs, types/*.svg, ui/*.svg
│   └── manifest/         # Windows application manifest (MOB.RayMOB, PerMonitorV2, ComCtl v6)
├── packaging/wix/        # WiX v5 installer definition (raymob.wxs) and License.rtf
└── docs/                 # Design specification and implementation plan
```

</details>

## Tech Stack

- **Language**: Rust (Edition 2024; workspace MSRV `1.85`, `raymob` binary MSRV `1.88`)
- **UI**: GPUI `0.2.2`, `gpui-component 0.5.1`, `gpui-tray 0.3.0`
- **Windows API**: `windows 0.61`
- **Storage & Crypto**: `rusqlite` (bundled SQLite `WAL`), ChaCha20-Poly1305 AEAD, Windows DPAPI
- **Search**: `nucleo-matcher`
- **Packaging**: WiX Toolset `5.0.2` (`WixToolset.UI.wixext`, `WixToolset.Util.wixext`)

## Quick Start

### Prerequisites

1. **Rust toolchain (`x86_64-pc-windows-msvc`)**: Rust `>= 1.88` with `rustfmt` and `clippy` (declared in [`rust-toolchain.toml`](./rust-toolchain.toml)).
2. **Visual Studio 2022 Build Tools** (Desktop development with C++) and **Windows 11 SDK** (`10.0.22621+`): Provides `cl.exe`, `link.exe`, `rc.exe`, `mt.exe`, and `fxc.exe` (required by GPUI shaders).
3. **CMake**: Available on `PATH`.
4. **WiX Toolset v5** (required only for MSI builds):

```powershell
dotnet tool install --global wix --version 5.0.2
wix extension add -g WixToolset.UI.wixext/5.0.2 WixToolset.Util.wixext/5.0.2
wix --version
```

> [!TIP]
> Open an **x64 Visual Studio Developer PowerShell** before running builds or packaging so `fxc.exe`, `rc.exe`, and `mt.exe` are on `PATH`:
>
> ```powershell
> & 'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\Common7\Tools\Launch-VsDevShell.ps1' -Arch amd64 -HostArch amd64 -SkipAutomaticLocation
> ```

### Run and Build Commands

Run all commands from the workspace root ([`.cargo/config.toml`](./.cargo/config.toml) registers the `cargo xtask` alias):

| Command | Purpose |
| :--- | :--- |
| `cargo run --locked -p raymob` | Build and launch RayMOB in development mode (opens popup immediately) |
| `cargo run --locked -p raymob -- --minimized` | Start RayMOB quietly in the System Tray without opening the popup |
| `cargo xtask check` | Run `cargo fmt --check`, strict `clippy --workspace --all-targets --locked -- -D warnings`, and `cargo test --locked --workspace` |
| `cargo xtask msi` | Run full `check`, validate `raymob.ico`, build release binary, embed and verify manifest `#1` via `mt.exe`, and compile `target/msi/RayMOB-<version>-x64.msi` |

> [!NOTE]
> Interactive launches (Start Menu, MSI Finish, or direct `.exe`) open the popup immediately. The **Launch at startup** registry entry passes `--minimized` so RayMOB starts quietly in the System Tray.

## Configuration

RayMOB stores user settings in `%APPDATA%\RayMOB\config.toml` (`schema_version = 1`). All fields are also editable inside the inline Settings view (`Ctrl+,`). Unknown TOML keys are rejected, and malformed files are backed up before resetting to defaults.

| Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `schema_version` | `i64` | `1` | Configuration schema version (must equal `1`) |
| `hotkey.modifiers` | `string[]` | `["Win"]` | Modifier keys (`Win`, `Ctrl`, `Alt`, `Shift`) |
| `hotkey.key` | `string` | `"V"` | Primary shortcut key |
| `history.retention_days` | `u32` | `90` | Days to retain unpinned items (`0` disables age-based pruning) |
| `history.max_items` | `u32` | `5000` | Maximum unpinned history count (must be `>= 1`) |
| `history.max_image_mb` | `u32` | `25` | Maximum decoded image size in MiB (must be `>= 1`) |
| `appearance.theme` | `string` | `"dark"` | Color theme: `"dark"`, `"light"`, or `"system"` |
| `appearance.backdrop` | `string` | `"mica"` | Window surface: `"mica"`, `"acrylic"`, or `"solid"` |
| `privacy.excluded_apps` | `string[]` | `["1Password.exe", "Bitwarden.exe", "KeePass.exe", "KeePassXC.exe"]` | Executable names ignored during clipboard capture |
| `privacy.fetch_link_previews` | `bool` | `true` | Fetch website favicons and Open Graph previews for public HTTPS links (skips sensitive URLs and private IPs) |
| `system.launch_at_startup` | `bool` | `false` | Registers `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\RayMOB` with `--minimized` |

### Local Data Paths

| Path | Contents |
| :--- | :--- |
| `%APPDATA%\RayMOB\config.toml` | Application configuration |
| `%LOCALAPPDATA%\RayMOB\history.db` | Encrypted SQLite clipboard database (`WAL` mode) |
| `%LOCALAPPDATA%\RayMOB\blobs\` | Encrypted binary image payloads and `.thumb.enc` thumbnails |
| `%LOCALAPPDATA%\RayMOB\icons\` | Cached 32×32 source-application icons |
| `%LOCALAPPDATA%\RayMOB\link_previews\` | Cached website favicons and Open Graph link previews |
| `%LOCALAPPDATA%\RayMOB\master.key` | Windows DPAPI-sealed master encryption key |

## Keyboard Shortcuts

| Shortcut | Action |
| :--- | :--- |
| `Win+V` *(configurable)* | Toggle popup on the active monitor |
| `↑` / `↓`, `PageUp` / `PageDown`, `Ctrl+Home` / `Ctrl+End` | Navigate entries while keeping focus in search |
| `Enter` | Paste selected entry into the active window |
| `Shift+Enter` | Paste file paths as plain text (`File` entries) |
| `Ctrl+Enter` | Copy selected entry to clipboard without pasting |
| `Ctrl+P` | Toggle content-type filter (`All Types`, `Text`, `Images`, `Files`, `Links`, `Emails`, `Colors`) |
| `Ctrl+K` | Open contextual Action Panel with fuzzy command filter |
| `Ctrl+Shift+P` | Pin or unpin selected entry |
| `Ctrl+Delete` | Delete selected entry (confirms before deleting pinned entries) |
| `Ctrl+Shift+Delete` | Clear history (defaults to keeping pinned entries) |
| `Ctrl+,` | Open inline Settings view |
| `Esc` / `Ctrl+W` | Close active overlay or hide popup to System Tray |

Standard Windows text-editing keys (`Ctrl+X`, `Ctrl+C`, `Ctrl+V`, `Ctrl+A`, `Home`, `End`) stay bound to the search input.

## Security and Offline Posture

- **Local-first storage and optional Link Previews**: Clipboard history stays 100% local and encrypted on your Windows user profile, and RayMOB sends no telemetry. Optional Link Previews (`privacy.fetch_link_previews`, on by default) fetches public HTTPS favicons and Open Graph metadata with SSRF, private-IP, and sensitive-URL guards, and can be disabled in Settings for strict zero-network operation.
- **At-rest encryption**: Encrypts clipboard payloads and image blobs with ChaCha20-Poly1305 using a per-user random key sealed by Windows DPAPI (`CRYPTPROTECT_UI_FORBIDDEN`).
- **Isolated `unsafe` surface**: Limits Win32 FFI to `raymob-platform` behind RAII guards and panic-safe callbacks; all other workspace crates forbid `unsafe`.

## License

Distributed under the [Apache License, Version 2.0](LICENSE).
