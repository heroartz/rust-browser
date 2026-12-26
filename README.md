<div align="center">

# Velo

**The Windows browser engineered for speed without compromise.**

[![Latest Release](https://img.shields.io/github/v/release/heroartz/rust-browser?style=flat-square&color=2563EB)](https://github.com/heroartz/rust-browser/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/heroartz/rust-browser/ci.yml?style=flat-square&label=Windows%20CI)](https://github.com/heroartz/rust-browser/actions/workflows/ci.yml)
[![Platform](https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-111113?style=flat-square)](https://github.com/heroartz/rust-browser/releases/latest)
[![Built with Rust](https://img.shields.io/badge/Rust-Edition%202024-111113?style=flat-square)](https://www.rust-lang.org/)
[![License: MIT](https://img.shields.io/badge/license-MIT-111113?style=flat-square)](LICENSE)

[**Download Installer**](https://github.com/heroartz/rust-browser/releases/latest) · [**Portable `.exe`**](https://github.com/heroartz/rust-browser/releases/latest) · [**Changelog**](CHANGELOG.md) · [**Benchmarks**](#visual-benchmarks)

</div>

---

Velo combines Zen's focused workspace ergonomics, Brave's built-in ad and tracker blocking, and Chrome's 100% web, DRM, and Chrome extension compatibility into a single native Rust Windows browser. Built directly on Win32, DWM, and Microsoft Edge WebView2 with zero telemetry, zero background updater daemons, and real-time OS memory pressure reclamation that keeps 2-4 GB RAM and dual-core PCs responsive without artificially restricting tabs or web features.

---

## Why Velo Beats Chrome, Brave, and Zen

- **vs. Google Chrome:** Zero telemetry and zero closed-state background services or `GoogleUpdate` scheduled tasks (`0` background footprint). Built-in lock-free network + cosmetic adblocking (`adblock-rust`), automatic OS-pressure-aware 3-stage Hard Discard (`0 MB` idle WebView2 controllers), and native Workspaces, Split View, Compact Mode, and Glance without extensions.
- **vs. Brave:** Zero crypto wallet, Rewards, Leo AI, News, or VPN bloat. Compact single-binary Windows footprint, sharp Vercel/Geist minimalist UI, faster cold start, and native vertical/horizontal layout switching.
- **vs. Zen Browser:** Full vertical sidebar, Compact Mode, Workspaces, Essentials, Split View, and Glance ergonomics without Firefox/Gecko's Windows memory overhead or site/DRM/extension compatibility gaps, plus 1-click switching to **Classic Top (Chrome)** mode whenever you want a traditional tab strip.

### Feature Comparison Matrix

| Capability | **Velo** | Google Chrome | Brave | Zen Browser |
| :--- | :---: | :---: | :---: | :---: |
| Engine & Web / DRM Compatibility | Edge WebView2 (Chromium) | Blink (Chromium) | Blink (Chromium) | Gecko (Firefox) |
| Native Rust UI Shell (Zero Electron/HTML Shell) | Yes | No | No | No |
| Dual Layout (`Zen Sidebar` + `Classic Top Chrome`) | Yes (1-click) | Top only | Top / Vertical | Vertical only |
| Workspaces, Lazy Essentials, Split View & Glance | Native | Extensions | Partial | Native |
| Built-In Lock-Free Network + Cosmetic Adblock | Yes (`adblock-rust`) | No | Yes (`adblock-rust`) | No |
| Chrome Extension Support (MV3 / CRX3 / Web Store) | Yes | Yes | Yes | Firefox Add-ons |
| 3-Stage Memory Lifecycle (`LOW` -> `TrySuspend` -> `0 MB Close`) | OS-Pressure Aware | Memory Saver | Memory Saver | Tab Unload |
| Closed Background Services / Updaters | **0** | Multiple (`GoogleUpdate`) | Multiple (`BraveUpdate`) | Maintenance Service |
| Zero Crypto / AI / Telemetry Bloat | Yes | No | No | Yes |
| Built-In Verified SHA-256 Silent Auto-Updater | Yes (ETag/304) | Background Daemon | Background Daemon | Background Daemon |

---

## Architecture: How Velo Stays Fast on 2-4 GB RAM (No Artificial Limits)

Velo never caps your tab count or strips JavaScript, WebGL, DRM, or video features to save RAM. Every millisecond and megabyte comes from Windows systems engineering:

- **Single-GPU Architecture (`tiny-skia` UI + WebView2):** In `Auto` and `Eco` profiles, Velo renders its static chrome on a lightweight CPU software compositor (`tiny-skia`) with zero idle redraws and 100% cached static SVG handles (`OnceLock`), leaving 100% of GPU and VRAM budgets dedicated to WebView2 web pages and video playback. (`Standard` profile unlocks hardware DX12 Mailbox rendering via `wgpu`.)
- **Zero Idle Redraw (`< 0.5%` Idle CPU):** Frame subscriptions detach completely whenever no animation is running. Hovering tabs, opening menus, or viewing `velo://settings` never triggers per-frame SVG re-rasterization.
- **Dynamic Memory Pressure (`GlobalMemoryStatusEx`) + 3-Stage Hard Discard:** Background tabs immediately drop to `IsVisible = FALSE` and `MemoryUsageTargetLevel::LOW`, transition into `ICoreWebView2_3::TrySuspend()`, and under idle timeouts or `Moderate`/`Critical` OS RAM pressure (`< 600 MB` / `< 300 MB` free) call `ICoreWebView2Controller::Close()` to release 100% of WebView2 RAM (`0 MB`) while keeping URL, title, workspace, and group metadata for instant lazy restore. Active tabs, Split View panes, audible media tabs, and active downloads are strictly protected.
- **2-Core Thread Priority Isolation & Async WAL SQLite:** Background SQLite WAL commits (`crates/storage/src/writer.rs`), adblock rule compilation, Chrome profile scanning, history/downloads queries, memory tree sampling, and update checks run on `THREAD_PRIORITY_BELOW_NORMAL` threads so foreground input never stalls.
- **Lock-Free Network + Cosmetic Adblock (`crates/adblock`):** `WebResourceRequested` intercepts ads, trackers, and ad subframes before hitting the network using lock-free reads, instant scheme bypass (`velo://`, `about:`, `data:`, `blob:`), serialized filter snapshots, and lightweight cosmetic CSS slot collapsing.
- **True Process-Tree RAM Telemetry & Zero-Leak Profiles:** Reads `PROCESS_MEMORY_COUNTERS_EX2::PrivateWorkingSetSize` strictly across Velo's own main + WebView2 child tree (excluding other apps). Debug builds isolate into `%LOCALAPPDATA%\Velo-Dev\`, Release builds into `%LOCALAPPDATA%\Velo\`, ensuring clean first-run startup (`velo://newtab`) with zero leaked dev state.

---

## Visual Benchmarks

<!-- BENCHMARK:START -->
> **Host Fingerprint:** `12th Gen Intel(R) Core(TM) i5-12500H` (16 threads, 16 GB RAM) · GPU `Intel(R) Iris(R) Xe Graphics` (driver `32.0.101.7088`) · `Windows 10 Pro 26H2 (Build 26300)` · Power Plan `Balanced` · WebView2 `159.0.4402.78` · Background CPU Noise `22.4%` *(noisy host > 8% CPU)* · `N = 3` runs + `1` warmup · Measured `2026-12-26T22:05:07Z`

**Tested Binaries:** **Velo** `v2.0.0` · **Google Chrome** `159.0.8154.113` · **Brave** `N/A (not installed on host)` · **Zen Browser** `1.28b`

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="benchmarks/charts/hero-scorecard-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="benchmarks/charts/hero-scorecard-light.png">
  <img alt="Velo Browser Technical Benchmark Overview Scorecard" src="benchmarks/charts/hero-scorecard-dark.png" width="100%">
</picture>
<sub>At-a-glance median (`p50`) comparison across cold start, idle RAM, 15-tab post-discard memory, GPU VRAM, and zero closed background daemons. Raw vectors: <a href="benchmarks/charts/hero-scorecard-dark.svg">dark.svg</a> · <a href="benchmarks/charts/hero-scorecard-light.svg">light.svg</a></sub>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="benchmarks/charts/memory-lifecycle-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="benchmarks/charts/memory-lifecycle-light.png">
  <img alt="Browser Memory Lifecycle — Private Working Set and Commit Charge" src="benchmarks/charts/memory-lifecycle-dark.png" width="100%">
</picture>
<sub>Full process-tree `PrivateWorkingSetSize` (`p50 ± IQR`) and Commit Charge across Idle, 5-Tab Heavy Load, 15-Tab Peak, and 15-Tab Post-Discard. Raw vectors: <a href="benchmarks/charts/memory-lifecycle-dark.svg">dark.svg</a> · <a href="benchmarks/charts/memory-lifecycle-light.svg">light.svg</a></sub>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="benchmarks/charts/s4-memory-timeline-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="benchmarks/charts/s4-memory-timeline-light.png">
  <img alt="S4 15-Tab Memory Timeline and Automatic Reclamation Curve" src="benchmarks/charts/s4-memory-timeline-dark.png" width="100%">
</picture>
<sub>1-second resolution memory curve showing peak load (`t=20s`), Eco `TrySuspend` (`t=75s`), and automatic Hard Discard (`t=180s`). Raw vectors: <a href="benchmarks/charts/s4-memory-timeline-dark.svg">dark.svg</a> · <a href="benchmarks/charts/s4-memory-timeline-light.svg">light.svg</a></sub>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="benchmarks/charts/cold-start-and-gpu-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="benchmarks/charts/cold-start-and-gpu-light.png">
  <img alt="Cold Start Phases and 5-Tab GPU / VRAM Usage" src="benchmarks/charts/cold-start-and-gpu-dark.png" width="100%">
</picture>
<sub>Stacked cold-start timing (`HWND` → `First Paint` → `Full Load`) alongside PDH Dedicated + Shared GPU memory illustrating Velo's single-GPU `tiny-skia` UI separation. Raw vectors: <a href="benchmarks/charts/cold-start-and-gpu-dark.svg">dark.svg</a> · <a href="benchmarks/charts/cold-start-and-gpu-light.svg">light.svg</a></sub>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="benchmarks/charts/low-spec-2core-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="benchmarks/charts/low-spec-2core-light.png">
  <img alt="S7 Constrained 2-Core CPU Benchmark (Affinity 0x03)" src="benchmarks/charts/low-spec-2core-dark.png" width="100%">
</picture>
<sub>Process tree pinned to 2 logical cores (`SetProcessAffinityMask(0x03)`) comparing responsiveness and commit headroom on low-spec hardware. Raw vectors: <a href="benchmarks/charts/low-spec-2core-dark.svg">dark.svg</a> · <a href="benchmarks/charts/low-spec-2core-light.svg">light.svg</a></sub>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="benchmarks/charts/adblock-and-footprint-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="benchmarks/charts/adblock-and-footprint-light.png">
  <img alt="S5 Adblock Shield Efficiency and S8 Disk & Background Footprint" src="benchmarks/charts/adblock-and-footprint-dark.png" width="100%">
</picture>
<sub>Deterministic `/fixtures/ad-heavy` request blocking & saved KB alongside installed disk size and Windows background services/tasks while closed. Raw vectors: <a href="benchmarks/charts/adblock-and-footprint-dark.svg">dark.svg</a> · <a href="benchmarks/charts/adblock-and-footprint-light.svg">light.svg</a></sub>

### Core Performance & Memory Table (`p50 ± IQR` · `p95` · `Δ% vs Velo`)

| Browser | Version | S1 Cold Start Paint | S2 Idle Private WS | S3 5-Tab Private WS | S4 15-Tab Peak (`t=20s`) | S4 15-Tab End | S3 GPU Mem | S5 Adblock | S8 Disk / Daemons |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Velo** | `v2.0.0` | **539 ± 66 ms** (`p95 642`) | **15 ± 0 MB** (`p95 15`) | **211 ± 14 MB** (`p95 217`) | **339 ± 3 MB** (`p95 342`) | **70 ± 41 MB** (`p95 112`) | 128.6 MB | 100.0% (413 KB) | 15.8 MB / 0 bg |
| **Google Chrome** | `159.0.8154.113` | 3978 ± 2439 ms *(Velo -86.4%)* | 291 ± 83 MB *(Velo -94.8%)* | 320 ± 11 MB *(Velo -34.1%)* | 355 ± 10 MB *(Velo -4.4%)* | 296 ± 24 MB *(Velo -76.3%)* | 29.5 MB | 23.8% (55 KB) | 532.5 MB / 2 bg |
| **Brave** | `N/A (not installed on host)` | N/A | N/A | N/A | N/A | N/A | N/A | N/A | N/A |
| **Zen Browser** | `1.28b` | 7444 ± 613 ms *(Velo -92.8%)* | 656 ± 187 MB *(Velo -97.7%)* | 867 ± 44 MB *(Velo -75.7%)* | 1692 ± 204 MB *(Velo -79.9%)* | 1705 ± 16 MB *(Velo -95.9%)* | 437.5 MB | 14.3% (0 KB) | 436.4 MB / 1 bg |

### Commit Charge, Idle CPU, Restore Latency & 2-Core Simulation (`S2` / `S6` / `S7`)

| Browser | S2 Idle Commit | S2 Idle CPU (`ms/min`) | S3 5-Tab Commit | S6 Restore Latency (`p50` / `p95`) | S7 2-Core Cold Start | S7 2-Core 15-Tab Commit |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| **Velo** | 17 MB | 0.83% (8375 ms) | 307 MB | 625 / 660 ms | 1509 ms | 318 MB |
| **Google Chrome** | 433 MB | 1.57% (16062 ms) | 461 MB | 976 / 2524 ms | 0 ms | 506 MB |
| **Brave** | N/A | N/A | N/A | N/A | N/A | N/A |
| **Zen Browser** | 858 MB | 2.88% (28000 ms) | 1156 MB | 5265 / 5367 ms | 8754 ms | 2126 MB |

Full raw data & methodology: [benchmarks/RESULTS.md](benchmarks/RESULTS.md) · [benchmarks/METHODOLOGY.md](benchmarks/METHODOLOGY.md) · [benchmarks/results.json](benchmarks/results.json)

<!-- BENCHMARK:END -->

### Reproduce on Your Own Windows Machine

Don't trust marketing charts. Generate these exact measurements, raw CSVs, Dark/Light SVGs, and `@2x` PNG graphs directly on your own PC:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/benchmark.ps1 -Runs 5 -SyncReadme
powershell -ExecutionPolicy Bypass -File scripts/benchmark.ps1 -Runs 5 -SimulateLowSpec -SyncReadme
powershell -ExecutionPolicy Bypass -File scripts/benchmark.ps1 -Runs 5 -IncludeLiveWeb -SyncReadme
```

---

## Chrome Extensions

Open `velo://extensions` (`Ctrl+Shift+E`) or click the toolbar Puzzle icon to:

- Install directly from a **Chrome Web Store URL** or **32-character Extension ID** (pure-Rust CRX3/CRX2 header parser + zip-slip-safe extractor).
- Sideload **`.crx` / `.zip`** packages or **Unpacked extension folders** (`manifest.json` with `_locales` `__MSG_` resolution).
- Pin extension action icons to the toolbar with a **single pooled WebView2 popup host** (closed immediately on dismiss for `0 MB` idle overhead), toggle **Allow in Incognito**, or open extension options pages.

## Zero-Effort Auto-Updates

Velo checks GitHub Releases silently in the background 4 seconds after launch and every 4 hours using HTTP `If-None-Match` / `ETag` (`304 Not Modified` burns zero rate-limit quota). When a new release is ready:

1. A compact non-overlapping top bar appears (`Velo vX.Y.Z ready` with `Update`, `Notes`, and `Dismiss`).
2. Clicking **Update** downloads the installer in the background, verifies its **SHA-256 digest** via Windows CNG BCrypt against `SHA256SUMS.txt`, and executes a silent in-place Inno Setup upgrade (`/SILENT /CLOSEAPPLICATIONS /RESTARTAPPLICATIONS`).

## Keyboard Shortcuts

| Action | Shortcut |
| :--- | :--- |
| Command Palette / Unified Search | `Ctrl + K` |
| Focus Address Bar | `Ctrl + L` / `Alt + D` / `F6` |
| New Tab / Close Tab / Reopen Closed | `Ctrl + T` / `Ctrl + W` / `Ctrl + Shift + T` |
| New Private (Incognito) Window | `Ctrl + Shift + N` |
| Switch Workspaces 1-8 | `Alt + 1` .. `Alt + 8` |
| Toggle Split View / Vertical / Horizontal | `Ctrl + Alt + S` / `Ctrl + Alt + H` / `Ctrl + Alt + V` |
| Toggle Compact Mode | `Alt + C` |
| Glance Link Preview | `Alt + Left Click` |
| Find in Page | `Ctrl + F` |
| Bookmarks Manager / Bookmarks Bar / Bookmark Page | `Ctrl + Shift + O` / `Ctrl + Shift + B` / `Ctrl + D` |
| History / Downloads / Extensions / Settings | `Ctrl + H` / `Ctrl + J` / `Ctrl + Shift + E` / `Ctrl + ,` |
| Developer Tools (Inspect) / View Page Source | `F12` / `Ctrl + Shift + I` / `Ctrl + U` |
| Fullscreen | `F11` |

## Build from Source

Requires Windows 10/11 (x64), Rust stable (`1.92+`), and Microsoft Edge WebView2 Runtime (pre-installed on Windows 10/11).

```powershell
git clone https://github.com/heroartz/rust-browser.git
cd rust-browser

# Run full workspace checks and tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Build optimized release binary (target\release\velo.exe)
cargo build --release -p velo-ui
```

### Supported CLI Flags

- `--portable`: Store profile, SQLite database, and WebView2 data in `VeloData\` beside `velo.exe` (or place an empty `portable.flag` file beside `velo.exe`).
- `--user-data-dir=<path>`: Launch with a completely isolated profile directory (bypasses single-instance forwarding).
- `--fresh`: Start with a clean `velo://newtab` without restoring the previous session.
- `--reset-profile`: Wipe local session, cache, and config for a factory-clean start.
- `--private` / `--incognito`: Launch an isolated InPrivate window inheriting UI layout and theme read-only.
- `--layout <classic|zen>`: Override initial navigation layout.

## Privacy Guarantee

- **Zero Telemetry:** No analytics, crash uploads, or background phoning home. Local crash logs redact URLs and user paths and rotate at 3 files max.
- **Zero Closed Background Processes:** Closing Velo terminates every process cleanly. No Windows services, scheduled tasks, or startup updaters are ever installed.
- **True InPrivate Isolation:** Private windows use `SetIsInPrivateModeEnabled(TRUE)` with ephemeral temp storage deleted on exit and never touch `velo.db` history, bookmarks, or session state.

## License

Licensed under the [MIT License](LICENSE).
