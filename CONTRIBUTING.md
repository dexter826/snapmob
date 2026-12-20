# Contributing to SnapMOB

Thank you for your interest in contributing to SnapMOB.

## Prerequisites

See the [Windows 11 Build Prerequisites](README.md#prerequisites) in `README.md` (Rust `>= 1.88`, Visual Studio 2022 Build Tools with Windows 11 SDK, CMake, and WiX Toolset `5.0.2` for MSI builds).

## Architecture Rules

- Preserve the unidirectional Hexagonal crate boundaries:
  - `snapmob-core`: pure domain, search, retention, config, and ports (`#![forbid(unsafe_code)]`, zero Win32/GPUI deps).
  - `snapmob-storage`: encrypted SQLite, blobs, thumbnails, recovery, and caches (`#![forbid(unsafe_code)]`).
  - `snapmob-platform`: isolated Win32 FFI adapters with RAII resource guards, `// SAFETY:` invariants on every `unsafe` block, and `catch_unwind` on all `extern "system"` callbacks.
  - `snapmob` & `xtask`: `#![forbid(unsafe_code)]`.
- Avoid production `.unwrap()` / `.expect()` (except proven compile-time constants/invariants) and keep files modular and single-responsibility.

## Local Verification

Run the full workspace quality gate from an **x64 Visual Studio Developer PowerShell** before opening a pull request:

```powershell
cargo xtask check
```

If your changes touch assets, manifest, `build.rs`, `packaging/wix/`, or `xtask/`, also verify the MSI build:

```powershell
cargo xtask msi
```

## Pull Request Checklist

- `cargo xtask check` passes with zero warnings (`fmt --check`, `clippy --all-targets --locked -- -D warnings`, all tests green).
- New behavior or bug fixes include targeted unit or integration tests.
- Keep commits focused and follow Conventional Commits (`feat:`, `fix:`, `refactor:`, `docs:`, `chore:`).
