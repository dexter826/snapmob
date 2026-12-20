<div align="center">

<img src="./assets/icons/snapmob.svg" alt="SnapMOB Logo" width="88" />

# SnapMOB

**A fast, private clipboard history manager for Windows 11.**

[![CI](https://img.shields.io/github/actions/workflow/status/dexter826/snapmob/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/dexter826/snapmob/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/dexter826/snapmob?style=flat-square)](https://github.com/dexter826/snapmob/releases)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg?style=flat-square)](LICENSE)
[![Platform: Windows 11 x64](https://img.shields.io/badge/Platform-Windows%2011%20x64-0078D6.svg?style=flat-square)](Cargo.toml)

[Install](#install) • [Features](#features) • [Shortcuts](#keyboard-shortcuts) • [Privacy](#privacy) • [For Developers](#for-developers)

</div>

---

SnapMOB remembers what you copy and lets you search, preview, and paste it back with a single shortcut (`Win+V`). Everything stays encrypted on your PC, with a clean two-pane window built natively for Windows 11.

## Install

1. Download **`SnapMOB-<version>-x64.msi`** from [GitHub Releases](https://github.com/dexter826/snapmob/releases).
2. Double-click the installer and click **Install**. No administrator password is required.
3. Keep **Launch SnapMOB** checked and click **Finish** to open SnapMOB immediately.

> [!TIP]
> After closing the window with `Esc`, SnapMOB stays running quietly in the System Tray. Press `Win+V` anytime to open it on your active monitor, or click the **SnapMOB** logo in the bottom-left corner for quick controls (**Pause Monitoring**, **Settings**, **Quit**).

## Features

- **Instant two-pane search**: Filter your clipboard history as you type, including Vietnamese text with or without accents.
- **Six smart item types**: Automatically organizes **Text**, **Images**, **Files**, **Links**, **Emails**, and **Colors**. Copies from Excel and Office stay as clean text instead of screenshots.
- **Rich, interactive previews**:
  - See image thumbnails and website icons right in the history list.
  - Drag to select and copy any part of a text, link, or email preview with `Ctrl+C`.
  - Click any color format (`HEX`, `RGB`, `HSL`) to copy it immediately.
  - View Open Graph preview images for public HTTPS links (optional; can be turned off in Settings).
- **Keyboard-first with mouse support**: Navigate, pin, filter, and paste without lifting your hands, or right-click any item to open the Action Menu.
- **Native Windows 11 look**: Matches Windows 11 with rounded corners, **Dark / Light / System** themes, and **Mica**, **Acrylic**, or **Solid** backgrounds.
- **Built-in retention and pinning**: Pin important clips so they never expire, and configure item limits, age limits, and image size caps in Settings (`Ctrl+,`).

## Keyboard Shortcuts

| Shortcut | Action |
| :--- | :--- |
| `Win+V` *(customizable)* | Open or hide SnapMOB on the active monitor |
| `↑` / `↓`, `PageUp` / `PageDown` | Move through clipboard history |
| `Enter` | Paste the selected item into your previous window |
| `Shift+Enter` | Paste file paths as plain text *(for File items)* |
| `Ctrl+Enter` | Copy the selected item without pasting |
| `Ctrl+P` | Filter by content type (`All Types`, `Text`, `Images`, `Files`, `Links`, `Emails`, `Colors`) |
| `Ctrl+K` *(or right-click a row)* | Open the Action Menu |
| `Ctrl+Shift+P` | Pin or unpin the selected item |
| `Ctrl+Delete` | Delete the selected item *(asks to confirm if pinned)* |
| `Ctrl+Shift+Delete` | Clear history *(keeps pinned items by default)* |
| `Ctrl+,` | Open Settings |
| `Esc` / `Ctrl+W` | Close the active menu or hide SnapMOB to the System Tray |

> [!NOTE]
> Standard text keys (`Ctrl+C`, `Ctrl+V`, `Ctrl+X`, `Ctrl+A`) work normally in the search box and in the text preview pane.

## Privacy

- **Encrypted on your PC**: Your clipboard history and images are stored locally under `%LOCALAPPDATA%\SnapMOB` and encrypted with a Windows user-profile key. SnapMOB sends no telemetry and never syncs your clipboard to the cloud.
- **Password manager protection**: Skips Windows sensitive clipboard markers and ignores common password managers by default (`1Password.exe`, `Bitwarden.exe`, `KeePass.exe`, `KeePassXC.exe`). You can add more apps in Settings.
- **Safe optional Link Previews**: Enabled by default to show website icons and link preview images for public HTTPS URLs. It blocks local/private network addresses, skips cookies, and never fetches full pages for links containing tokens or auth parameters. Turn off **Link Previews** in **Settings → Privacy** for strict zero-network mode.

To report a security issue, see [SECURITY.md](SECURITY.md).

## For Developers

<details>
<summary><strong>Build from Source, Workspace Architecture &amp; Configuration Schema</strong></summary>

### Prerequisites (Windows 11 x64)

1. **Rust toolchain (`x86_64-pc-windows-msvc`)**: Rust `>= 1.88` with `rustfmt` and `clippy` ([`rust-toolchain.toml`](./rust-toolchain.toml)).
2. **Visual Studio 2022 Build Tools** (Desktop development with C++) and **Windows 11 SDK** (`10.0.22621+`) for `cl.exe`, `link.exe`, `rc.exe`, `mt.exe`, and `fxc.exe`.
3. **CMake** on `PATH`.
4. **WiX Toolset `5.0.2`** (for MSI packaging):

```powershell
dotnet tool install --global wix --version 5.0.2
wix extension add -g WixToolset.UI.wixext/5.0.2 WixToolset.Util.wixext/5.0.2
```

Run commands from an **x64 Visual Studio Developer PowerShell** ([`.cargo/config.toml`](./.cargo/config.toml) defines `cargo xtask`):

| Command | Purpose |
| :--- | :--- |
| `cargo run --locked -p snapmob` | Run in development mode (opens popup immediately) |
| `cargo run --locked -p snapmob -- --minimized` | Start quietly in the System Tray |
| `cargo xtask check` | Run `fmt --check`, `clippy --all-targets --locked -D warnings`, and all tests |
| `cargo xtask msi` | Run full `check`, build release binary, embed manifest `#1`, and build `target/msi/SnapMOB-<version>-x64.msi` |

### Architecture

SnapMOB uses a four-crate Hexagonal architecture (`#![forbid(unsafe_code)]` everywhere except `snapmob-platform`) plus `xtask`:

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

| Crate | Path | Role |
| :--- | :--- | :--- |
| `snapmob-core` | [`crates/snapmob-core`](./crates/snapmob-core) | Pure domain types, classifier, deduplication, ports, fuzzy search, retention, TOML config |
| `snapmob-storage` | [`crates/snapmob-storage`](./crates/snapmob-storage) | Bundled SQLite `WAL`, ChaCha20-Poly1305 AEAD, recovery, image blobs/thumbnails, icon and link caches |
| `snapmob-platform` | [`crates/snapmob-platform`](./crates/snapmob-platform) | Isolated Win32 FFI: RAII guards, clipboard, hotkey, `SendInput` paste, DPAPI, DWM backdrop, WinHTTP |
| `snapmob` | [`crates/snapmob`](./crates/snapmob) | Desktop binary (`snapmob.exe`), GPUI views, tray, and dual background workers |
| `xtask` | [`xtask`](./xtask) | Quality gate (`check`) and WiX v5 MSI build pipeline (`msi`) |

### Configuration File (`%APPDATA%\SnapMOB\config.toml`)

| Key | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `schema_version` | `i64` | `1` | Schema version (must equal `1`) |
| `hotkey.modifiers` | `string[]` | `["Win"]` | Modifier keys (`Win`, `Ctrl`, `Alt`, `Shift`) |
| `hotkey.key` | `string` | `"V"` | Primary shortcut key |
| `history.retention_days` | `u32` | `90` | Days to retain unpinned items (`0` disables age pruning) |
| `history.max_items` | `u32` | `5000` | Maximum unpinned item count (`>= 1`) |
| `history.max_image_mb` | `u32` | `25` | Maximum image size in MiB (`>= 1`) |
| `appearance.theme` | `string` | `"dark"` | `"dark"`, `"light"`, or `"system"` |
| `appearance.backdrop` | `string` | `"mica"` | `"mica"`, `"acrylic"`, or `"solid"` |
| `privacy.excluded_apps` | `string[]` | `["1Password.exe", "Bitwarden.exe", "KeePass.exe", "KeePassXC.exe"]` | Excluded executables |
| `privacy.fetch_link_previews` | `bool` | `true` | Enable safe public HTTPS favicons and Open Graph previews |
| `system.launch_at_startup` | `bool` | `false` | Launch with Windows (`--minimized`) |

### Local Data Paths

- `%APPDATA%\SnapMOB\config.toml` — settings file
- `%LOCALAPPDATA%\SnapMOB\history.db` — encrypted SQLite database (`WAL` mode)
- `%LOCALAPPDATA%\SnapMOB\blobs\` — encrypted image payloads and `.thumb.enc` thumbnails
- `%LOCALAPPDATA%\SnapMOB\icons\` — cached 32×32 source-app icons
- `%LOCALAPPDATA%\SnapMOB\link_previews\` — cached favicons and Open Graph previews
- `%LOCALAPPDATA%\SnapMOB\master.key` — Windows DPAPI-sealed master key

</details>

## Contributing & Changelog

- Contributions are welcome — see [CONTRIBUTING.md](CONTRIBUTING.md) for guidelines.
- See [CHANGELOG.md](CHANGELOG.md) for release notes.

## License

Distributed under the [Apache License, Version 2.0](LICENSE).
