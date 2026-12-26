# Changelog

All notable changes to SnapMOB are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.2.2] - 2026-12-26

### Security
- **Encrypted local caches at rest:** Link preview caches (`link_previews/`) and app icon caches (`icons/`) now store ChaCha20-Poly1305 AEAD ciphertexts under keyed HMAC filenames with bounded disk eviction, automatically purging legacy plaintext cache files on startup.
- **Safe DNS-pinned HTTPS transport:** Replaced the custom `unsafe` WinHTTP FFI stack for link previews with a unified safe DNS-pinned `reqwest` + `rustls` client (`RejectUnpinnedDns`) and tightened SSRF URL validation (rejecting multi-dot IP/domain tricks, exact `home.arpa`, numeric/hex TLDs, userinfo/port-0 redirects, and `;`/`+` sensitive query variants).
- **Clipboard privacy & shell launch hardening:** Excluded apps (such as password managers) are now checked across both clipboard owner and foreground window before calling `OpenClipboard`, paired with post-open sequence TOCTOU rechecks; URL launches reject unencoded shell metacharacters and Explorer reveals require absolute paths via `%SystemRoot%\explorer.exe`.
- **Windows manifest & release CI hardening:** Added `<trustInfo>` (`asInvoker`) and Windows 10/11 `<compatibility>` blocks to `snapmob.exe.manifest`, verified embedded manifests with `mt.exe` + `roxmltree`, eliminated PowerShell tag-name interpolation in `release.yml`, and enforced `SHA256SUMS.txt` verification.

### Fixed
- **Hotkey & theme stability:** Reconciled stuck `WH_KEYBOARD_LL` modifier/target state after `Win+L`, UAC, or missed keyups using live `GetAsyncKeyState`, and replaced the hidden `WM_SETTINGCHANGE` `WNDPROC` with `RegNotifyChangeKeyValue`.
- **Link preview opt-out & Action Panel races:** Disabling Link Previews now immediately cancels in-flight fetches with zero stale disk writes and never retains sensitive URLs in memory; Action Panel binds the clicked/selected clip ID synchronously (preventing accidental `Delete All` fallback), preview copies respect `SelfWriteSuppressor`, and link domains sanitize credentials/ports/IDNs.
- **Storage recovery, config safety & paste guards:** Missing/corrupt `history.db` recovery preserves `blobs/`, transient reopen errors self-heal without toast spam, `ConfigStore::save_atomic` refuses to overwrite missing/non-integer `schema_version` files, typed `ConfigPatch` eliminates settings lost-update races, and `Ctrl+V` paste verifies target focus and modifier release before sending input.
- **App teardown & MSI upgrades:** Unified synchronous `cx.on_app_quit` shutdown, added per-user `snapmob.exe --quit` graceful stop for WiX upgrades (`Schedule="afterInstallInitialize"`), and cleaned up `Explorer\StartupApproved\Run\SnapMOB` on uninstall.

### Changed
- Raised workspace MSRV to Rust `1.88` (matching actual `let`-chain usage) with a dedicated MSRV check job in CI, switched runtime SQLite blob-reference checks on delete to `O(1)` indexed lookups, precomputed search timezone cutoffs, and replaced recursive Action Panel matching with linear-time DP.

## [0.2.1] - 2026-12-23

### Fixed
- Mica, Acrylic and Solid backdrop modes now render as distinct materials instead of all appearing opaque: the window surface is painted once by `Root` and the effective DWM backdrop is modelled end-to-end, with fallback to opaque Solid when transparency is unavailable.
- Settings cards, footer, preview/metadata panes and controls now follow the active backdrop as frosted glass instead of flat dark blocks; floating menus, popovers and dialogs stay opaque so content beneath cannot bleed through.

## [0.2.0] - 2026-12-22

### Added
- Check for a new SnapMOB version in **Settings → System → Updates**. When an update is available, **View update** opens its download page.
- Automatic update checks can be turned off in Settings. You can still check manually.

## [0.1.0] - 2026-12-20

### Added
- Native Windows 10 / 11 x64 clipboard history application built in Rust and GPUI with a keyboard-driven two-pane popup.
- Automatic classification for six content types (`Text`, `Link`, `Email`, `Color`, `Image`, `File`) with Excel/Office text priority over bitmap captures.
- Real-time Vietnamese-aware fuzzy search powered by `nucleo-matcher`, live local-timezone date grouping, and content-type filter popover (`Ctrl+P`).
- Encrypted local storage using bundled SQLite (`WAL` mode), per-field ChaCha20-Poly1305 AEAD, Windows DPAPI-sealed master key, crash-safe recovery, and encrypted `48×48` offline image thumbnails.
- Optional Link Previews (`privacy.fetch_link_previews`) fetching public HTTPS website favicons and Open Graph images via native WinHTTP with DNS/IP SSRF blocking, sensitive-URL downgrade, and bounded local disk cache.
- Selectable read-only preview pane (`Text`, `Link`, `Email`), click-to-copy color rows (`HEX`, `RGB`, `HSL`), two-font typography (`Segoe UI` + `Cascadia Mono` / `Consolas`), monochrome SVG icon system, and Capture Frame branding.
- Dual-layer global hotkey (`Win+V` default via `WH_KEYBOARD_LL`; standard chords via `RegisterHotKey`), `SendInput` paste with UIPI admin-window warnings, contextual Action Panel (`Ctrl+K` and row right-click), inline Settings (`Ctrl+,`), System Tray integration, and clickable footer App Menu.
- Per-user Windows MSI installer (`SnapMOB-0.1.0-x64.msi`) built via WiX Toolset v5 (`WixUI_Minimal`, **Launch SnapMOB** finish checkbox, silent running-instance termination, upgrade preservation, and startup-key cleanup on uninstall).
