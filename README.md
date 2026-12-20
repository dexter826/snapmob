<div align="center">

<img src="./assets/icons/snapmob.svg" alt="SnapMOB Logo" width="88" />

# SnapMOB

**Native, local-first clipboard history application for Windows 11 built with Rust and GPUI.**

[![CI](https://img.shields.io/github/actions/workflow/status/dexter826/snapmob/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/dexter826/snapmob/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/dexter826/snapmob?style=flat-square)](https://github.com/dexter826/snapmob/releases)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg?style=flat-square)](LICENSE)
[![Platform: Windows 11 x64](https://img.shields.io/badge/Platform-Windows%2011%20x64-0078D6.svg?style=flat-square)](Cargo.toml)
[![Rust: >=1.88](https://img.shields.io/badge/Rust-%3E%3D1.88-orange.svg?style=flat-square)](crates/snapmob/Cargo.toml)

[Features](#features) • [Architecture](#architecture) • [Quick Start](#quick-start) • [Configuration](#configuration) • [Shortcuts](#keyboard-shortcuts) • [License](#license)

</div>

---

SnapMOB captures, encrypts, indexes, and pastes clipboard items locally through a keyboard-driven two-pane popup. Download the latest per-user Windows installer from [GitHub Releases](https://github.com/dexter826/snapmob/releases) or build from source below.

## Features

- **Six content types with rich previews**: Classifies `Text`, `Link`, `Email`, `Color`, `Image`, and `File` entries. Shows offline image thumbnails in the list, selectable read-only preview text, click-to-copy color rows (`HEX`/`RGB`/`HSL`), and optional public HTTPS favicons and Open Graph images. Keeps Excel and Office cell copies as `Text` instead of bitmap captures.
- **Vietnamese-aware fuzzy search**: Matches clipboard text, URLs, emails, color hex codes, file paths, and source application names with `nucleo-matcher` and diacritic folding.
- **Encrypted local storage**: Stores clipboard history in bundled SQLite (`WAL` mode) with per-field ChaCha20-Poly1305 encryption, encrypted image blobs, and a Windows DPAPI-sealed master key.
- **Native Windows 11 desktop integration**: Renders a borderless floating popup with DWM rounded corners, `Mica` / `Acrylic` / `Solid` backdrop modes, `Dark` / `Light` / `System` themes, and a System Tray icon hidden from the Taskbar and `Alt+Tab`.
- **Dual-layer global hotkey and safe paste**: Binds `Win`-key chords via `WH_KEYBOARD_LL` and standard chords via `RegisterHotKey`. Pastes via `SendInput` and warns when a target window runs elevated (UIPI).
- **Privacy filtering**: Skips Windows clipboard privacy formats (`ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory`) and user-configured excluded executables.
- **Per-user MSI packaging**: Builds a non-elevated WiX v5 installer with `WixUI_Minimal`, a **Launch SnapMOB** finish option, silent running-instance shutdown, upgrade preservation, and startup-key cleanup on uninstall.

## Architecture

SnapMOB uses a four-crate Hexagonal (Ports and Adapters) architecture plus an `xtask` automation crate. Only `snapmob-platform` contains `unsafe` Win32 FFI code; `snapmob-core`, `snapmob-storage`, `snapmob`, and `xtask` enforce `#![forbid(unsafe_code)]`.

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

### Workspace Crates

| Crate | Path | Safety | Role |
| :--- | :--- | :---: | :--- |
| `snapmob-core` | [`crates/snapmob-core`](./crates/snapmob-core) | `#![forbid(unsafe_code)]` | Validated domain types, six-type classifier, HMAC deduplication, Hexagonal ports, fuzzy search, retention policy, and TOML config store |
| `snapmob-storage` | [`crates/snapmob-storage`](./crates/snapmob-storage) | `#![forbid(unsafe_code)]` | Bundled SQLite `WAL` repository, ChaCha20-Poly1305 AEAD crypto, crash-safe recovery, encrypted image blobs and thumbnails, source-icon cache, and `DiskLinkPreviewCache` |
| `snapmob-platform` | [`crates/snapmob-platform`](./crates/snapmob-platform) | Isolated Win32 FFI | RAII Win32 handles, clipboard watcher/writer, dual-layer hotkey manager, `SendInput` paste engine, DPAPI secret store, DWM backdrop, startup registry, and WinHTTP link-preview fetcher |
| `snapmob` | [`crates/snapmob`](./crates/snapmob) | `#![forbid(unsafe_code)]` | Desktop binary (`snapmob.exe`), GPUI two-pane popup, inline overlays, Settings view, System Tray controller, and dual background workers (`AppCoordinator` + `LinkPreviewWorker`) |
| `xtask` | [`xtask`](./xtask) | `#![forbid(unsafe_code)]` | Workspace quality gate (`check`) and MSI packaging pipeline (`msi`) |

<details>
<summary><strong>Repository Directory Glossary</strong></summary>

```text
.
├── crates/               # Four application/library workspace crates
├── xtask/                # Quality gate and WiX v5 MSI build pipeline
├── assets/
│   ├── icons/            # Multi-resolution snapmob.ico (16–256px), snapmob.svg, tray PNGs, types/*.svg, ui/*.svg
│   └── manifest/         # Windows application manifest (MOB.SnapMOB, PerMonitorV2, ComCtl v6)
├── packaging/wix/        # WiX v5 installer definition (snapmob.wxs) and License.rtf
└── .github/workflows/    # Windows CI quality gate and tagged MSI release workflow
```

</details>

## Tech Stack

- **Language**: Rust (Edition 2024; workspace MSRV `1.85`, `snapmob` binary MSRV `1.88`)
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
| `cargo run --locked -p snapmob` | Build and launch SnapMOB in development mode (opens popup immediately) |
| `cargo run --locked -p snapmob -- --minimized` | Start SnapMOB quietly in the System Tray without opening the popup |
| `cargo xtask check` | Run `cargo fmt --check`, strict `clippy --workspace --all-targets --locked -- -D warnings`, and `cargo test --locked --workspace` |
| `cargo xtask msi` | Run full `check`, validate `snapmob.ico`, build release binary, embed and verify manifest `#1` via `mt.exe`, and compile `target/msi/SnapMOB-<version>-x64.msi` |

> [!NOTE]
> Interactive launches (Start Menu, MSI Finish, or direct `.exe`) open the popup immediately. The **Launch at startup** registry entry passes `--minimized` so SnapMOB starts quietly in the System Tray.

## Configuration

SnapMOB stores user settings in `%APPDATA%\SnapMOB\config.toml` (`schema_version = 1`). All fields are also editable inside the inline Settings view (`Ctrl+,`). Unknown TOML keys are rejected, and malformed files are backed up before resetting to defaults.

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
| `system.launch_at_startup` | `bool` | `false` | Registers `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\SnapMOB` with `--minimized` |

### Local Data Paths

| Path | Contents |
| :--- | :--- |
| `%APPDATA%\SnapMOB\config.toml` | Application configuration |
| `%LOCALAPPDATA%\SnapMOB\history.db` | Encrypted SQLite clipboard database (`WAL` mode) |
| `%LOCALAPPDATA%\SnapMOB\blobs\` | Encrypted binary image payloads and `.thumb.enc` thumbnails |
| `%LOCALAPPDATA%\SnapMOB\icons\` | Cached 32×32 source-application icons |
| `%LOCALAPPDATA%\SnapMOB\link_previews\` | Cached website favicons and Open Graph link previews |
| `%LOCALAPPDATA%\SnapMOB\master.key` | Windows DPAPI-sealed master encryption key |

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

- **Local-first storage and optional Link Previews**: Clipboard history stays 100% local and encrypted on your Windows user profile, and SnapMOB sends no telemetry. Optional Link Previews (`privacy.fetch_link_previews`, on by default) fetches public HTTPS favicons and Open Graph metadata with SSRF, private-IP, and sensitive-URL guards, and can be disabled in Settings for strict zero-network operation.
- **At-rest encryption**: Encrypts clipboard payloads and image blobs with ChaCha20-Poly1305 using a per-user random key sealed by Windows DPAPI (`CRYPTPROTECT_UI_FORBIDDEN`).
- **Isolated `unsafe` surface**: Limits Win32 FFI to `snapmob-platform` behind RAII guards and panic-safe callbacks; all other workspace crates forbid `unsafe`.

To report a security vulnerability, see [SECURITY.md](SECURITY.md).

## Contributing & Changelog

- Contributions are welcome — see [CONTRIBUTING.md](CONTRIBUTING.md) for architecture rules and PR checks.
- See [CHANGELOG.md](CHANGELOG.md) for release history.

## License

Distributed under the [Apache License, Version 2.0](LICENSE).
