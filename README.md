<div align="center">

<img src="docs/assets/icon.png" alt="ClipSync" width="112" height="112" />

# ClipSync

**Ultra-fast local Wi-Fi clipboard sync between Android (KernelSU / Magisk) and Desktop (macOS / Linux / Windows)**

Syncs text, images, screenshots, and files up to 25 MB over your local LAN with zero cloud dependencies, powered by a **Rust desktop daemon** and a lightweight **Android `app_process` DEX agent** with a Quick Settings tile and a KernelSU WebUI.

[![Release](https://img.shields.io/github/v/release/workers-sh/clipsync?color=38bdf8&label=release&style=flat-square)](https://github.com/workers-sh/clipsync/releases)
[![Build](https://img.shields.io/github/actions/workflow/status/workers-sh/clipsync/build.yml?branch=main&label=build&style=flat-square)](https://github.com/workers-sh/clipsync/actions/workflows/build.yml)
[![Rust](https://img.shields.io/badge/desktop-Rust-38bdf8?style=flat-square&logo=rust&logoColor=white)](desktop/)
[![License](https://img.shields.io/github/license/workers-sh/clipsync?style=flat-square)](LICENSE)

[Installation](#installation) • [Features](#features) • [Architecture](#architecture) • [Building](#building-locally) • [Changelog](CHANGELOG.md)

</div>

---

## Features

- **100% local LAN sync**: Automatic peer discovery over UDP (`:45890`) and direct HTTP transfer (`:45891`) encrypted with AES-256-GCM keys derived from a shared token, which itself is never sent — no cloud servers, no accounts, no telemetry.
- **Text, images, screenshots & files**: Bidirectional clipboard sync up to **25 MB**, including automatic screenshot push from Android and automatic cleanup of old transferred files. A copy of several files at once is not sent.
- **Several computers**: One phone syncs with up to 8 computers, each with its own token or a shared one. Computers with the same token also sync with each other directly, with or without a phone.
- **Survives short disconnects**: Clips copied on the phone are kept for 5 minutes and sent once the computer is back.
- **Quick Settings tile**: The module brings a small app without a launcher icon. Its tile opens a Material 3 panel with the connected computers, a QR scanner for adding one, switches and the latest clips.
- **Light Android agent**: The sync itself runs as a tiny `clipsync.dex` process via `app_process` (`uid 2000` shell) with near-zero battery and RAM overhead, sleep-aware pausing, and SHA-256 echo suppression.
- **KernelSU WebUI**: The same in KernelSU Manager, plus start, stop, cleanup and the log.
- **Windows interface**: A native WinUI 3 window with devices, pairing, settings, log and a clip history that stays on disk.
- **Cross-platform Rust desktop daemon**: Native binaries for **macOS (arm64)**, **Linux (x86_64, Wayland & X11)**, and **Windows (x86_64)**, with a tray icon and start at login.
- **KernelSU `updateJson` auto-updates**: New module releases are delivered directly inside KernelSU / Magisk Manager.

---

## Architecture

| Component | Description |
| :--- | :--- |
| **`desktop/`** | Cross-platform Rust daemon (`clipsync-desktop`). Monitors desktop clipboard via `arboard`, broadcasts LAN discovery beacons on UDP `:45890`, serves/receives clipboard payloads over HTTP `:45891`, and cleans up stale received files automatically. |
| **`ClipSyncAndroid.java`** | Lightweight Android DEX agent (`clipsync.dex`, with `ClipProto.java` and `ClipPeer.java` for the network part) launched via `app_process`. Needs Android 10 or later. Hooks primary clipboard changes (`IOnPrimaryClipChangedListener`), detects screen/sleep state, watches screenshots, and takes commands from the WebUI (`127.0.0.1:45892`, with a key) and from the app (Binder, checked by uid). |
| **`android-app/`** | The tile and its panel (Kotlin, Compose, Material 3). `ctl.sh` installs the APK from the module at start; it holds no root and only talks to the agent. |
| **`ksu-module/`** | KernelSU / Magisk module scripts (`customize.sh`, `service.sh`, `action.sh`, `ctl.sh`, `uninstall.sh`) and the embedded KernelSU WebUI (`webroot/index.html`). |

---

## Installation

### 1. Android (KernelSU / KernelSU Next / Magisk)

1. Download `ClipSync-KSU-<version>.zip` from [**Releases**](https://github.com/workers-sh/clipsync/releases).
2. Flash the ZIP in **KernelSU / KernelSU Next** (or Magisk) and reboot.
3. The **ClipSync** tile appears in the Quick Settings panel. If it does not, add it there by hand (edit mode).

### 2. Desktop (macOS / Linux / Windows)

**Windows:** download `clipsync-desktop-windows-x86_64.zip` from [**Releases**](https://github.com/workers-sh/clipsync/releases), unpack the whole folder and run `clipsync-desktop.exe`. The window shows a QR code: on the phone tap the ClipSync tile, then **Подключить компьютер**. Everything else is in the window too. Needs Windows 10 1809 or later.

<img src="docs/assets/windows.jpg" alt="ClipSync on Windows" width="640" />

<img src="docs/assets/android.jpg" alt="The tile, the QR scanner and the panel on Android" width="640" />

**macOS / Linux:** download the prebuilt binary for your OS from [**Releases**](https://github.com/workers-sh/clipsync/releases) (or build locally) and show its QR code:

```bash
chmod +x clipsync-desktop
./clipsync-desktop --pair
```

Then tap the ClipSync tile on the phone and **Подключить компьютер**. To let computers sync with each other without the phone, give them the same token:

```bash
./clipsync-desktop --token "<YOUR_TOKEN>"
```

The token is remembered, so later runs need no options. Start at login:

```bash
./clipsync-desktop --autostart on
```

Options (remembered, except the last four):
- `--token <TOKEN>` — shared token, at least 16 characters (`CLIPSYNC_TOKEN` overrides it for one run)
- `--id <NAME>` — name of this computer, unique among your computers
- `--keep-hours <N>` — delete files in `Downloads/ClipSync` after N hours, `0` = never (default 24)
- `--skip-sensitive on|off` — do not send what password managers mark as secret (default off)
- `--autostart on|off`, `--pair`, `--no-tray`, `--background`

On Linux the tray icon needs a desktop with StatusNotifierItem support (KDE, or GNOME with the AppIndicator extension).

> **Upgrading from 1.x:** update the phone and the computer together, the protocols are incompatible. Tokens shorter than 16 characters and the old default `clipsync-local-secret` are no longer accepted; the phone drops them, so pair again.

---

## Building Locally

### Prerequisites

- **For the KernelSU module**: Android SDK (`ANDROID_HOME` or `ANDROID_SDK_ROOT` with `build-tools` `d8` and `platforms/android-37.1`), JDK 17+, `zip`
- **For the desktop daemon**: Rust toolchain (`cargo`, `rustc`)

### Build Everything

```bash
./build.sh
```

Or build a single target:

```bash
./build.sh --module-only
./build.sh --desktop-only
```

Artifacts are written to `dist/`:
- `dist/ClipSync-KSU-<version>.zip`
- `dist/clipsync.dex`
- `dist/clipsync-desktop` (on Windows the folder `dist/ClipSync`, with the WinUI runtime)

### Tests

```bash
(cd desktop && cargo test && cargo build --release)
```

```bash
python3 tests/e2e.py x11
```

```bash
sudo python3 tests/pair.py
```

`e2e.py` runs the real daemon against the phone's network code; it needs a JDK, `xvfb` and `xclip` (or `sway` and `wl-clipboard` with `wayland` as the argument). `pair.py` runs two computers in separate network namespaces. `tests/gui.py` clicks through the Windows interface, `tests/android.py` through the tile and the panel on an emulator.

### Development & Pre-commit Hooks

This repository includes [`.pre-commit-config.yaml`](.pre-commit-config.yaml) for YAML/JSON/private-key checks, shell syntax validation (`bash -n`), `cargo clippy`, and Conventional Commits enforcement:

```bash
pre-commit install --hook-type pre-commit --hook-type commit-msg
```

---

## Changelog & License

See [CHANGELOG.md](CHANGELOG.md) for release history. Licensed under the [MIT License](LICENSE).
