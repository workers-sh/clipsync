# Changelog

All notable changes to **ClipSync** are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [2.0.0] - 2026-12-30

**Update the phone and the computer together: 1.x and 2.x cannot talk to each other.**

### Security
- The token is no longer broadcast over UDP or sent over HTTP. All traffic is encrypted and authenticated (AES-256-GCM, keys derived from the token) and protected against replay.
- The phone sends clips only to a computer that answered its own random challenge.
- The phone's local control API requires a secret key; before, any app could read the clipboard history.
- The public default token and tokens under 16 characters are refused.
- Limits on connections, header size and time, so strangers on the network cannot exhaust memory.
- Module scripts no longer write as root into a folder owned by the shell user, and the agent never runs as root.
- CI: read-only permissions except for the release job, actions pinned by commit.

### Added
- Several computers per phone, pairing by QR code (`--pair`), tray icon, start at login.
- Queue with retries: clips copied during a short disconnect are sent later.
- Optional switch, off by default, to not send what password managers mark as secret.
- `--keep-hours` for received files on the computer; settings are remembered on both sides.
- "Wrong token" status in the WebUI. Unit and end-to-end tests.

### Changed
- When several files are copied at once, nothing is sent (before: only the first one).
- Linux and Windows get clipboard change events instead of reading the whole clipboard every 150 ms.
- The WebUI stops polling while hidden; the status file is written only on changes; the log is limited to 512 KB.

### Fixed
- Computer to phone sync stopped after the desktop daemon restarted.
- HEIC, GIF and BMP images from the phone were lost; they are now saved as files.
- The agent crashed on Android 10 to 13.
- Cleanup on the phone could delete files from any folder with "ClipSync" in its name.
- Pause now also stops a clip that is already on its way.

## [1.2.0] - 2026-12-31

### Added
- **Initial public release of ClipSync**:
  - Cross-platform **Rust desktop daemon** (`clipsync-desktop`) supporting macOS, Linux (Wayland/X11), and Windows with LAN UDP auto-discovery (`:45890`), HTTP sync (`:45891`), SHA-256 deduplication, 25 MB transfer limit, and automatic file cleanup.
  - Zero-APK **Android DEX agent** (`ClipSyncAndroid` via `app_process`) with sleep-aware syncing, auto-screenshot push, and KernelSU WebUI dashboard.
  - **KernelSU / Magisk module** with automatic random token generation on fresh installs, token preservation across upgrades, and `updateJson` auto-update support.
  - Portable `build.sh`, multi-OS GitHub Actions CI/CD (macOS arm64, Linux x86_64, Windows x86_64 + KernelSU module ZIP), and `.pre-commit-config.yaml`.
