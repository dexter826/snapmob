# RayMOB

Native, local-first clipboard history manager for **Windows 11**, built in Rust with **GPUI** and a Raycast-inspired two-pane keyboard workflow.

## Key Features

- **Six content types**: automatically classifies `Text`, `Link`, `Email`, `Color`, `Image`, and `File` entries (including Excel/Office cell copies kept as `Text` rather than bitmap screenshots).
- **Instant search with Vietnamese diacritic folding**: real-time fuzzy matching powered by `nucleo-matcher` across plain text, URLs, emails, color hex codes, file paths, and source app names.
- **Native Windows 11 integration**:
  - Borderless floating popup with DWM rounded corners and `Mica` / `Acrylic` / `Solid` backdrop (`Dark`, `Light`, or `System` theme).
  - Runs quietly in the System Tray with distinct active and paused icons; hidden from the Taskbar and `Alt+Tab`.
  - Global shortcut (default `Win+V`, customizable in Settings) using `WH_KEYBOARD_LL` for `Win`-key chords and `RegisterHotKey` for standard chords.
  - Reliable clipboard monitoring (`AddClipboardFormatListener`), single-instance enforcement, and automatic paste (`SendInput`) with clear elevation warnings when the target window runs as Administrator (UIPI).
- **Encrypted local storage**: SQLite (`WAL` mode) encrypted per-field with ChaCha20-Poly1305, master key sealed via Windows DPAPI (`CryptProtectData`), encrypted binary blobs for images, and automatic retention pruning that always preserves pinned entries.
- **Privacy controls**: skips `ExcludeClipboardContentFromMonitorProcessing` / `CanIncludeInClipboardHistory` formats and user-configurable excluded executables (defaults: `1Password.exe`, `Bitwarden.exe`, `KeePass.exe`, `KeePassXC.exe`).

## Keyboard Shortcuts

| Shortcut | Action |
| --- | --- |
| `Win+V` *(configurable)* | Toggle RayMOB popup on the active monitor |
| `↑` / `↓`, `PageUp` / `PageDown`, `Ctrl+Home` / `Ctrl+End` | Navigate clipboard history while keeping focus in search |
| `Enter` | Paste selected entry into the active application |
| `Shift+Enter` | Paste File Paths as plain text (`File` entries) |
| `Ctrl+Enter` | Copy selected entry to clipboard without pasting |
| `Ctrl+P` | Toggle content type filter (`All Types`, `Text`, `Images`, `Files`, `Links`, `Emails`, `Colors`) |
| `Ctrl+K` | Open contextual Action Panel with command filter |
| `Ctrl+Shift+P` | Pin or unpin selected entry |
| `Ctrl+Delete` | Delete selected entry (prompts for confirmation on pinned entries) |
| `Ctrl+Shift+Delete` | Clear history (prompts with option to preserve pinned entries) |
| `Ctrl+,` | Open inline Settings view |
| `Esc` / `Ctrl+W` | Close active overlay/Settings, or hide popup to System Tray |

Standard Windows text-editing keys (`Ctrl+X`, `Ctrl+C`, `Ctrl+V`, `Ctrl+A`, `Home`, `End`) remain reserved for the search input.

## Architecture

RayMOB is organized as a 4-crate Hexagonal (Ports & Adapters) workspace plus `xtask` automation:

```text
raymob/
├── crates/
│   ├── raymob-core/       # Pure domain types, classifier, dedup, fuzzy search, retention, config (forbids unsafe)
│   ├── raymob-storage/    # SQLite repo, migrations, ChaCha20-Poly1305 AEAD, blobs, recovery (forbids unsafe)
│   ├── raymob-platform/   # Isolated Win32 FFI: clipboard, hotkey, paste, DPAPI, startup, DWM, tray helpers
│   └── raymob/            # Desktop binary: GPUI 2-pane UI, coordinator, system tray, Win32 resources (build.rs)
├── assets/
│   ├── icons/             # Multi-res raymob.ico (16–256px), tray_normal/paused PNGs, 6 SVG type icons
│   └── manifest/          # Windows application manifest (MOB.RayMOB, Common-Controls v6, PerMonitorV2)
├── packaging/wix/         # WiX v5 per-user MSI definition (raymob.wxs, License.rtf)
└── xtask/                 # Workspace quality gate (`check`) and MSI packaging pipeline (`msi`)
```

## Windows 11 Build Prerequisites

1. **Rust toolchain (MSVC)**: stable `x86_64-pc-windows-msvc` (workspace `rust-version = "1.85"`, `raymob` crate requires Rust `>= 1.88` for GPUI `0.2.2`), with `rustfmt` and `clippy` components (`rust-toolchain.toml`).
2. **Visual Studio 2022 Build Tools** (Desktop development with C++) + **Windows 11 SDK** (`10.0.22621+` / `10.0.26100`): provides `cl.exe`, `link.exe`, `rc.exe`, `mt.exe`, and `fxc.exe` (required by GPUI shader compilation).
3. **CMake** (available on `PATH`).
4. **WiX Toolset v5** (for MSI packaging, with UI and Util extensions):

   ```powershell
   dotnet tool install --global wix --version 5.0.2
   wix extension add -g WixToolset.UI.wixext/5.0.2 WixToolset.Util.wixext/5.0.2
   wix --version
   ```

> **Tip:** Run builds and packaging from an **x64 Visual Studio Developer PowerShell** so `fxc.exe`, `rc.exe`, and `mt.exe` are on `PATH`:
>
> ```powershell
> & 'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\Common7\Tools\Launch-VsDevShell.ps1' -Arch amd64 -HostArch amd64 -SkipAutomaticLocation
> ```

## Building, Testing & Packaging

All commands run from the `raymob/` workspace root (`.cargo/config.toml` aliases `cargo xtask`):

### Quality Gate (`fmt` + `clippy` + `test`)

```powershell
cargo xtask check
```

Runs:
1. `cargo fmt --check`
2. `cargo clippy --workspace --all-targets --locked -- -D warnings`
3. `cargo test --locked --workspace`

### Run in Development

```powershell
cargo run --locked -p raymob
```

Launching `raymob.exe` interactively opens the popup immediately (and stays running in the System Tray when dismissed). Pass `--minimized` (used automatically by the *Start with Windows* registry entry) to start quietly in the System Tray.

### Build Per-User MSI Installer

```powershell
cargo xtask msi
```

The `msi` pipeline runs:
1. Full `cargo xtask check` quality gate and ICO resolution check (`16`, `24`, `32`, `48`, `256` px).
2. `cargo build --locked --release -p raymob`.
3. Copies `target/release/raymob.exe` to `target/msi/stage/raymob.exe` and embeds `assets/manifest/raymob.exe.manifest` into resource ID `#1` via `mt.exe`, then extracts and validates `MOB.RayMOB`, synchronized version, `Microsoft.Windows.Common-Controls` `6.0.0.0`, and `PerMonitorV2`.
4. Compiles `packaging/wix/raymob.wxs` with WiX v5 to produce a self-contained per-user installer at:

   ```text
   target\msi\RayMOB-<version>-x64.msi
   ```

The MSI provides a standard per-user wizard (`WixUI_Minimal`) with a **Launch RayMOB** finish option, installs into `%LocalAppData%\Programs\RayMOB` without UAC elevation, creates a Start Menu shortcut with `System.AppUserModel.ID = MOB.RayMOB`, registers in Windows *Installed Apps*, silently closes any running `raymob.exe` before upgrading or uninstalling, preserves user configuration and history across `MajorUpgrade`, and cleans up `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\RayMOB` on uninstall.

## Local Data & Configuration Paths

| Path | Contents |
| --- | --- |
| `%APPDATA%\RayMOB\config.toml` | User settings (hotkey, retention, appearance, excluded apps, startup toggle) |
| `%LOCALAPPDATA%\RayMOB\history.db` | Encrypted SQLite clipboard history database (`WAL` mode) |
| `%LOCALAPPDATA%\RayMOB\blobs\` | Encrypted binary image payloads |
| `%LOCALAPPDATA%\RayMOB\icons\` | Cached source-application icons |
| `%LOCALAPPDATA%\RayMOB\master.key` | Windows DPAPI-sealed master encryption key |

## Security & Offline Posture

- **100% offline**: RayMOB makes no network requests, runs no telemetry, and never syncs clipboard content off the device.
- **At-rest encryption**: clipboard text, metadata, and image blobs are encrypted locally with ChaCha20-Poly1305 using a per-user random key protected by Windows DPAPI (`CRYPTPROTECT_UI_FORBIDDEN`).
- **Memory safety**: `raymob-core`, `raymob-storage`, and `xtask` enforce `#![forbid(unsafe_code)]`; Win32 FFI is isolated inside `raymob-platform` with RAII resource guards and panic-safe callbacks.

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
