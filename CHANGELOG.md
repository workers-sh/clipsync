# Changelog

All notable changes to **ClipSync** are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.2.0] - 2026-12-31

### Added
- **Initial public release of ClipSync**:
  - Cross-platform **Rust desktop daemon** (`clipsync-desktop`) supporting macOS, Linux (Wayland/X11), and Windows with LAN UDP auto-discovery (`:45890`), HTTP sync (`:45891`), SHA-256 deduplication, 25 MB transfer limit, and automatic file cleanup.
  - Zero-APK **Android DEX agent** (`ClipSyncAndroid` via `app_process`) with sleep-aware syncing, auto-screenshot push, and KernelSU WebUI dashboard.
  - **KernelSU / Magisk module** with automatic random token generation on fresh installs, token preservation across upgrades, and `updateJson` auto-update support.
  - Portable `build.sh`, multi-OS GitHub Actions CI/CD (macOS arm64, Linux x86_64, Windows x86_64 + KernelSU module ZIP), and `.pre-commit-config.yaml`.
