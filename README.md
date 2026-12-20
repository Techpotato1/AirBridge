# AirBridge

[![CI](https://github.com/Techpotato1/AirBridge/actions/workflows/ci.yml/badge.svg)](https://github.com/Techpotato1/AirBridge/actions/workflows/ci.yml)
[![Latest Release](https://img.shields.io/github/v/release/Techpotato1/AirBridge?label=release)](https://github.com/Techpotato1/AirBridge/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/Platform-Windows%2011%20x64-0078D6?logo=windows11&logoColor=white)](#prerequisites)

Native-style **AirPods automatic switching for Windows 11** — clean-room Rust system-tray app paired with a minimal KMDF L2CAP `0x1001` Bluetooth profile driver.

Switch seamlessly between **Windows 11**, **iPhone**, and **Mac** without touching Bluetooth settings, dropping into low-quality Hands-Free audio, or running a background Windows service.

---

## Features

- **Bi-directional auto-switching (Windows ↔ iPhone)** — Debounced Windows playback automatically claims AirPods via Apple's Smart Routing protocol (`OPACK 0x10 Hijackv2`); when Windows goes idle, AirBridge releases ownership (`otherDeviceAudioCategory = 100`, `OWNS_CONNECTION = 0`) so your iPhone can reclaim seamlessly.
- **Auto-return to Windows** — When your iPhone stops playing (e.g., pausing a reel or video), AirBridge waits through a 1.8 s grace window (so scrolling between reels doesn't bounce) and switches back to Windows.
- **Quiet-standby 3-device coexistence** — AirPods Pro hold at most 2 active Bluetooth Classic ACL links. When a MacBook connects and evicts Windows, `AirBridgeL2cap.sys` immediately cancels pending reads and `airbridge.exe` enters silent standby (zero background Bluetooth paging) until you play audio on Windows or click **Claim to Windows Now**.
- **Strict stereo A2DP output only** — Monitors and activates only `Headphones (AirPods...)` render endpoints (`eRender`, `eMultimedia`/`eConsole`). Never opens, queries, or activates capture/microphone or Hands-Free AG endpoints.
- **Lightweight system-tray app (no Windows service)** — Pure Win32 `Shell_NotifyIconW` tray icon showing live owner status and Left/Right/Case battery levels, manual Claim/Release buttons, Auto-Switch / Auto-Return toggles, and optional *Start at Windows Logon* (`HKCU\...\Run`).
- **Interactive protocol probe included** — Ships with `airbridge-probe.exe` for inspecting live AACP/OPACK frames and manually testing `claim`, `release`, `owns0`, and `owns1`.

---

## Architecture

```mermaid
flowchart LR
    AP["AirPods Pro / Max\n(L2CAP PSM 0x1001)"] <--> DRV["AirBridgeL2cap.sys\n(KMDF 1.15 Driver)"]
    DRV <-->|"Overlapped Read/Write"| APP["airbridge.exe\n(Rust System-Tray App)"]
    WASAPI["WASAPI eRender\n(A2DP Output Only)"] --> APP
    APP --> TRAY["Win32 System Tray\n(Status, Battery, Toggles)"]
```

| Path | Description |
| --- | --- |
| `driver/` | Minimal KMDF `1.15` Bluetooth profile driver (`AirBridgeL2cap.sys`) binding to `BTHENUM\{74ec2172-0bad-4d01-8f77-997b2be0722a}` with `WdfDeviceIoDirect`, spinlock-safe `PendingRead` cancellation on disconnect, and idempotent cleanup. |
| `app/src/aap.rs` | Clean-room AACP/OPACK framing, `0x04` battery parser, `0x2E` connected-devices parser, and `0x10`/`0x11` Smart Routing messages. |
| `app/src/transport.rs` | Overlapped Win32 L2CAP client, `HANDSHAKE_ACK` gating, immediate dead-handle teardown, and quiet-standby on-demand reconnect. |
| `app/src/routing.rs` | Deterministic Smart Routing state machine with debounce, grace timers, idle-category release, and sleeping-peer filtering. |
| `app/src/audio.rs` | Strict A2DP-only WASAPI peak/session monitor and best-effort `IPolicyConfig` endpoint helper. |
| `app/src/tray.rs` | Pure Win32 tray icon (dynamic programmatic icons), tooltip, context menu, and `HKCU\...\Run` logon toggle. |
| `app/src/bin/probe.rs` | Interactive CLI probe (`airbridge-probe.exe`) for diagnostics and packet testing. |
| `scripts/` | PowerShell helpers to build/test-sign/install the driver (`build-and-sign.ps1`) and configure local Bluetooth DID (`set-did-apple.ps1`). |

---

## Prerequisites

- **Windows 11 (x64)** with AirPods paired via Bluetooth.
- **Test Mode enabled** (required to load the locally test-signed `AirBridgeL2cap.sys` driver; requires Secure Boot disabled in BIOS):
  ```powershell
  bcdedit /set testsigning on
  ```
  Reboot after enabling Test Mode.
- **To build/sign the driver locally:** Windows 11 WDK (`winget install Microsoft.WindowsWDK`) and Visual Studio Build Tools (MSVC x64).

---

## Quick Start

### 1. Download the Latest Release

Download **`AirBridge-windows-x64.zip`** from the [Releases page](https://github.com/Techpotato1/AirBridge/releases) and extract it (or clone this repo and build from source).

Each release includes:
- `AirBridge-windows-x64.zip` — `airbridge.exe`, `airbridge-probe.exe`, `driver/`, `scripts/`, `README.md`, `LICENSE`
- Standalone `airbridge.exe` and `airbridge-probe.exe`
- `SHA256SUMS.txt`

### 2. Build, Test-Sign, and Install `AirBridgeL2cap.sys`

In an **Administrator PowerShell** inside the extracted folder:

```powershell
.\scripts\build-and-sign.ps1
```

Verify the driver bound cleanly:

```powershell
Get-PnpDevice | Where-Object { $_.InstanceId -match '74EC2172-0BAD-4D01-8F77-997B2BE0722A' }
```

Expected: `Status = OK`, `FriendlyName = AirBridge AAP L2CAP Transport`, `Problem = CM_PROB_NONE`.

### 3. Configure Local Bluetooth Device ID (`004C:0000:0000`)

In the same **Administrator PowerShell**:

```powershell
.\scripts\set-did-apple.ps1
```

Toggle Bluetooth **Off/On** in Windows Settings (or reboot). If your AirPods still behave like a non-Apple peer, remove and re-pair them in Windows Bluetooth settings once so they refresh the SDP Device ID record.

### 4. Run AirBridge

Launch **`airbridge.exe`** — it sits quietly in your Windows system tray (no console window, no Windows service).

- Right-click the tray icon to view owner & battery (`L xx% | R xx% | Case xx%`), manually **Claim to Windows Now** / **Release to iPhone**, toggle **Auto-Switch**, **Auto-Return When iPhone Stops**, or **Start at Windows Logon**.
- For live diagnostics in a terminal:
  ```powershell
  .\airbridge.exe --console
  ```
- Logs rotate automatically at `%LOCALAPPDATA%\AirBridge\airbridge.log`.
- For raw protocol inspection:
  ```powershell
  .\airbridge-probe.exe
  ```
  Supported commands: `claim [MAC]`, `release [MAC]`, `owns0`, `owns1`, `status`, `quit`.

---

## Building from Source

```powershell
# Rust tray app + CLI probe
cd app
cargo test
cargo build --release
```

Outputs:
- `app\target\release\airbridge.exe`
- `app\target\release\airbridge-probe.exe`

---

## Uninstall / Revert

1. Quit `airbridge.exe` from the tray menu (disable *Start at Windows Logon* first if enabled).
2. Revert the Bluetooth DID registry keys (Administrator PowerShell):
   ```powershell
   .\scripts\set-did-apple.ps1 -Revert
   ```
3. Optionally remove the driver and turn off Test Mode:
   ```powershell
   # Find the published oem*.inf name for AirBridgeL2cap.inf
   pnputil /enum-drivers | Select-String -Pattern 'AirBridge' -Context 2,2
   pnputil /delete-driver oemXXX.inf /uninstall /force
   bcdedit /set testsigning off
   ```
   Reboot to finish turning off Test Mode.

---

## Automated CI & Releases

GitHub Actions automatically tests, builds, and packages releases on `windows-latest`:

- **CI (`.github/workflows/ci.yml`)** — Runs `cargo test` and `cargo build --release` with `RUSTFLAGS="-D warnings"` on pushes and pull requests affecting code (`app/`, `driver/`, `scripts/`).
- **Releases (`.github/workflows/release.yml`)**:
  - **Code push to `main`** (skips docs-only edits) → automatically rebuilds and updates the rolling **`latest`** release with fresh binaries, driver sources, scripts, and `SHA256SUMS.txt`.
  - **Version tag push (`v*`)** → publishes a permanent versioned release (e.g. `v0.1.0`) with auto-generated release notes.
  - **Manual trigger (`workflow_dispatch`)** → lets you rebuild `latest` or cut a named `v*` tag right from the GitHub Actions tab.

---

## Clean-Room & Disclaimer

AirBridge is an independent, clean-room implementation licensed under the [MIT License](LICENSE). No GPL-licensed code is copied from third-party projects.

AirPods, iPhone, and MacBook Pro are trademarks of Apple Inc. Windows is a trademark of Microsoft Corporation. This project is not affiliated with or endorsed by Apple Inc. or Microsoft Corporation.
