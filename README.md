<div align="center">

<img src="docs/assets/icon.png" alt="ClipSync" width="112" height="112" />

# ClipSync

**Ultra-fast local Wi-Fi clipboard sync between Android (KernelSU / Magisk) and Desktop (macOS / Linux / Windows)**

Syncs text, images, screenshots, and files up to 25 MB over your local LAN with zero cloud dependencies, powered by a **Rust desktop daemon** and a lightweight **Android `app_process` DEX agent** with a KernelSU WebUI dashboard.

[![Release](https://img.shields.io/github/v/release/workers-sh/clipsync?color=38bdf8&label=release&style=flat-square)](https://github.com/workers-sh/clipsync/releases)
[![Build](https://img.shields.io/github/actions/workflow/status/workers-sh/clipsync/build.yml?branch=main&label=build&style=flat-square)](https://github.com/workers-sh/clipsync/actions/workflows/build.yml)
[![Rust](https://img.shields.io/badge/desktop-Rust-38bdf8?style=flat-square&logo=rust&logoColor=white)](desktop/)
[![License](https://img.shields.io/github/license/workers-sh/clipsync?style=flat-square)](LICENSE)

[Installation](#installation) • [Features](#features) • [Architecture](#architecture) • [Building](#building-locally) • [Changelog](CHANGELOG.md)

</div>

---

## Features

- **100% local LAN sync**: Automatic peer discovery over UDP (`:45890`) and direct HTTP transfer (`:45891`) authenticated with a shared token — no cloud servers, no accounts, no telemetry.
- **Text, images, screenshots & files**: Bidirectional clipboard sync up to **25 MB**, including automatic screenshot push from Android and automatic daily cleanup of old transferred files.
- **Zero-APK Android agent**: Runs as a tiny `clipsync.dex` process via `app_process` (`uid 2000` shell) with near-zero battery and RAM overhead, sleep-aware pausing, and SHA-256 echo suppression.
- **KernelSU WebUI dashboard**: Inspect peer status, live sync history, logs, pause/resume sync, toggle auto-screenshot, and view/change the shared token right inside KernelSU Manager.
- **Cross-platform Rust desktop daemon**: Native binaries for **macOS (arm64)**, **Linux (x86_64, Wayland & X11)**, and **Windows (x86_64)**.
- **KernelSU `updateJson` auto-updates**: New module releases are delivered directly inside KernelSU / Magisk Manager.

---

## Architecture

| Component | Description |
| :--- | :--- |
| **`desktop/`** | Cross-platform Rust daemon (`clipsync-desktop`). Monitors desktop clipboard via `arboard`, broadcasts LAN discovery beacons on UDP `:45890`, serves/receives clipboard payloads over HTTP `:45891`, and cleans up stale received files automatically. |
| **`ClipSyncAndroid.java`** | Lightweight Android DEX agent (`clipsync.dex`) launched via `app_process`. Hooks primary clipboard changes (`IOnPrimaryClipChangedListener`), detects screen/sleep state, watches screenshots, and exposes a local control API (`127.0.0.1:45892`) for the WebUI. |
| **`ksu-module/`** | KernelSU / Magisk module scripts (`customize.sh`, `service.sh`, `action.sh`, `ctl.sh`, `uninstall.sh`) and the embedded KernelSU WebUI (`webroot/index.html`). |

---

## Installation

### 1. Android (KernelSU / KernelSU Next / Magisk)

1. Download `ClipSync-KSU-<version>.zip` from [**Releases**](https://github.com/workers-sh/clipsync/releases).
2. Flash the ZIP in **KernelSU / KernelSU Next** (or Magisk) and reboot.
3. Open the **ClipSync WebUI** in KernelSU Manager to view (or customize) your generated sync token.

### 2. Desktop (macOS / Linux / Windows)

Download the prebuilt binary for your OS from [**Releases**](https://github.com/workers-sh/clipsync/releases) (or build locally) and run it with the same token as on your phone:

```bash
chmod +x clipsync-desktop
./clipsync-desktop --token "<YOUR_TOKEN>"
```

You can also pass the token via environment variable:

```bash
export CLIPSYNC_TOKEN="<YOUR_TOKEN>"
./clipsync-desktop
```

Optional flags:
- `--token <SECRET>` — shared LAN authentication token (or `CLIPSYNC_TOKEN` env var)
- `--id <NAME>` — custom device identifier (defaults to `desktop-<os>`)

---

## Building Locally

### Prerequisites

- **For the KernelSU module**: Android SDK (`ANDROID_HOME` or `ANDROID_SDK_ROOT` with `build-tools` `d8` and `platforms/android-*`), JDK 11+ (`javac`), `zip`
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
- `dist/clipsync-desktop` (or `.exe` on Windows)

### Development & Pre-commit Hooks

This repository includes [`.pre-commit-config.yaml`](.pre-commit-config.yaml) for YAML/JSON/private-key checks, shell syntax validation (`bash -n`), `cargo clippy`, and Conventional Commits enforcement:

```bash
pre-commit install --hook-type pre-commit --hook-type commit-msg
```

---

## Changelog & License

See [CHANGELOG.md](CHANGELOG.md) for release history. Licensed under the [MIT License](LICENSE).
