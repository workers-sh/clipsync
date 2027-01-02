# Changelog

All notable changes to **ClipSync** are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [2.1.0] - Unreleased

Works with 2.0.0 on the other side, but computers sync with each other only if at least the receiving one is 2.1.0.

### Added
- Windows: a WinUI 3 window with devices, history, pairing by QR code, settings and log. Closing it leaves ClipSync in the tray; starting the program again brings it back. A file can be dropped onto the window to send it.
- Windows: the clip history is kept on disk (`%LOCALAPPDATA%\clipsync\history`) and survives restarts, with no age limit; the oldest clips go only past 10,000 or 2 GB. What a password manager marks as secret is never written to disk.
- Computers with the same token sync with each other directly, without a phone.
- Phone: a Quick Settings tile. It opens a Material 3 panel over the current app, with the connected computers, a live QR scanner to add one, switches and the latest clips. The module installs the small app behind it, which has no launcher icon.
- Phone: several pairings at once. Adding a computer with another token no longer disconnects the others, and clips from one reach the rest.
- Phone: the list of latest clips survives restarts.
- Computers show the phone's model instead of only its address.

### Changed
- The WebUI follows Material 3. The phone no longer makes a token of its own: scan the one from the computer. The old token keeps working.
- Passwords keep their mark on the way between devices, and the phone's list shows them as dots.
- Windows: the download is now a ZIP with a folder; keep the files together, the program needs the WinUI runtime next to it. No console window appears any more.
- The tray icon is monochrome: on Windows it follows the colour of the taskbar, on macOS that of the menu bar.
- A changed `--keep-hours` takes effect within ten minutes, without a restart.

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
