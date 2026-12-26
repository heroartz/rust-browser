# Changelog

All notable changes to Velo will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0] - 2026-12-26

### Added
- Windows 10/11 (x64) native Rust desktop browser powered by `iced` (DX12) and Microsoft Edge WebView2 (`wry` + `webview2-com`).
- Dual live layout modes: Zen vertical collapsible sidebar (`236px` / `52px`) and Classic Chrome-style 2-row top tab bar with horizontal scroll overflow protection.
- Win32/DWM frameless window integration with rounded corners, Windows 11 Snap Layouts (`HTMAXBUTTON`), taskbar-aware Maximize (`rcWork`), and true `F11` / HTML5 video borderless fullscreen.
- Built-in network-level ad and tracker blocking (`adblock-rust`) hooked into `WebResourceRequested`, with global and per-site allowlist controls.
- Local SQLite WAL persistence (`%LOCALAPPDATA%\Velo\velo.db`) for browsing history, bookmarks, crash/restart lazy sessions, downloads history, and saved accounts.
- Chrome, Edge, and Brave profile importer (`History`, `Bookmarks`, `Top Sites`, `Preferences`, `Login Data`, `Login Data For Account`, `Web Data` autofill emails) plus Windows DPAPI-encrypted Chrome Passwords CSV import.
- Full native internal pages: `velo://newtab`, Chrome-style `velo://history` (`Ctrl+H`), Chrome-style `velo://downloads` (`Ctrl+J` with live cancellation), `velo://settings` (`Ctrl+,`), and `velo://about`.
- Unified `Ctrl+K` Command Palette and full Chrome keyboard shortcut parity (`Ctrl+1..9`, `Ctrl+T/W/Shift+T`, `Ctrl+L/Alt+D/F6`, `Ctrl+H/J/D`, `Ctrl++/-/0`, `F5/Ctrl+Shift+R`, `F11`, `F12/Ctrl+Shift+I`, middle-click tab close).
- Live bottom-right telemetry bar showing total process-tree RAM, app RAM, and Windows DWM composition FPS.
- Lightweight in-app GitHub Releases update checker with SemVer comparison, local 12-hour cache, and non-intrusive notification badge.
- Windows release `.exe` metadata/icon embedding, Inno Setup installer (`installer/velo.iss`), GitHub Actions CI & automated Releases workflow, and single-command release script (`scripts/release.ps1`).

### Changed
- Separated browser chrome Dark/Light theme from website color scheme (`Default` light, `System`, or `Match UI`) so dark chrome does not force dark mode on websites.
- Default startup page opens `https://www.google.com` when no previous session exists.

### Performance
- Shared single `ICoreWebView2Environment` across tabs with lazy startup initialization (background restored tabs remain discarded at 0 MB until clicked).
- Two-stage hybrid tab suspension (`SoftSleep` via `TrySuspend` + `LOW` memory target, followed by full `Discarded` WebView2 teardown).
- Active tab runs at `MemoryUsageTargetLevel::NORMAL` while background/minimized tabs drop to `LOW`, preserving smooth scrolling and video playback.
- Zero-allocation `OnceLock` SVG icon handle caching, on-demand Cubic-Out micro-animations (0% idle CPU/GPU), and off-thread Task Manager-consistent `PrivateUsage` process-tree RAM telemetry.

### Fixed
- Fixed WebView2 child `HWND` double-offset clipping and black edge gaps via synchronized `SetWindowPos(WRY_WEBVIEW)` + `controller.SetBounds(0, 0, w, h)`.
- Fixed tab strip overflow, multi-line title wrapping, and nested close-button click stealing when many tabs are open.
- Fixed docked `[•••]` menu and Downloads side panels hiding the active webpage by reserving live Win32 viewport insets.
- Fixed Windows GNU linker space-in-path failures via self-contained linking configuration.
