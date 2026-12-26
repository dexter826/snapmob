# Security Policy

## Local-First Security Model

SnapMOB stores clipboard history locally under your Windows user profile:

- Clipboard text, metadata, and image payloads (`%LOCALAPPDATA%\SnapMOB\`) are encrypted at rest with ChaCha20-Poly1305 AEAD using a per-user random key sealed by Windows DPAPI (`CRYPTPROTECT_UI_FORBIDDEN`).
- Windows clipboard privacy formats (`ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory`) and configured excluded executables (defaulting to common password managers) are skipped before ingestion.
- Optional **Link previews** (`privacy.fetch_link_previews`) uses a safe Rust HTTPS client (`rustls` with Windows native root certificates) without cookies, authentication, or proxies; resolves DNS per hop, rejects non-public IPs before connecting, pins the connection to the validated public IP addresses, downgrades URLs containing sensitive query/path parameters to host-only favicons, and aborts full-page redirects into sensitive URLs.
- **Update checks** contact GitHub over HTTPS. GitHub receives your IP address, request time, and SnapMOB version. No clipboard data is sent. To keep the app offline, disable Link previews and automatic update checks, and do not use **Check for updates**.
- All `unsafe` Win32 FFI is isolated inside `crates/snapmob-platform`; `snapmob-core`, `snapmob-storage`, `snapmob`, and `xtask` enforce `#![forbid(unsafe_code)]`.

## Supported Versions

| Version | Supported |
| :--- | :---: |
| `0.2.x` | Yes |
| `0.1.x` | Yes |

## Reporting a Vulnerability

Do not open a public GitHub issue for security vulnerabilities.

Instead, report vulnerabilities privately via GitHub **Security Advisories** on this repository (`Security` → `Advisories` → `Report a vulnerability`). Include reproduction steps, Windows build version, and potential impact. We will acknowledge reports promptly and coordinate a fix before public disclosure.
