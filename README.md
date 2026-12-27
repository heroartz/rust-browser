<div align="center">

# Velo Browser v2.5.1

**A Windows browser with a Rust rendering engine and an optional WebView2 backend.**

[![Latest Release](https://img.shields.io/github/v/release/heroartz/rust-browser?style=flat-square&color=2563EB)](https://github.com/heroartz/rust-browser/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/heroartz/rust-browser/ci.yml?style=flat-square&label=Windows%20CI)](https://github.com/heroartz/rust-browser/actions/workflows/ci.yml)
[![Platform](https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-111113?style=flat-square)](https://github.com/heroartz/rust-browser/releases/latest)
[![Built with Rust](https://img.shields.io/badge/Rust-Edition%202024-111113?style=flat-square)](https://www.rust-lang.org/)
[![License: MIT](https://img.shields.io/badge/license-MIT-111113?style=flat-square)](LICENSE)

[**Download Installer**](https://github.com/heroartz/rust-browser/releases/latest) · [**Portable ZIP**](https://github.com/heroartz/rust-browser/releases/latest) · [**Changelog**](CHANGELOG.md) · [**Benchmarks**](#visual-benchmarks)

</div>

---

## Getting started

Download the [Windows x64 release](https://github.com/heroartz/rust-browser/releases/tag/v2.5.1). Extract the entire portable ZIP before opening **velo.exe**. The empty **portable.flag** selects a local profile. Verify SHA-256 against **SHA256SUMS.txt** before running the browser.

## Engines and tab lifecycle

The desktop UI draws web pages with **velo-web**. Rust crates implement networking, DOM construction, CSS cascade, layout, rasterization, JavaScript, WebAssembly, media and web APIs. Direct2D presents the rendered frames. The native browser uses the single-process runtime. Its compatibility and isolation are still experimental. Use a separate test profile for unfamiliar sites.

- Launch with `--engine=velo-native` or `--engine=webview2`. **Settings > General > Web Engine** saves the default for the next launch. Command-line selection takes precedence. No WebView2 process starts until a tab needs one.
- On HTTPS, the client learns same-host HTTP/3 alternatives from Alt-Svc. Eligible GET and HEAD requests try QUIC with quinn and h3. TLS ALPN negotiates HTTP/2 or HTTP/1.1 on fallback. Compressed responses support gzip, deflate, Brotli and zstd.
- A Widevine or PlayReady request routes that tab to a lazy WebView2 pool and displays a **DRM** badge. The last fallback tab leaving the pool releases the environment. WebView2 Runtime is required for this mode. The transition test checks process exit and memory on Windows. It does not validate commercial licenses.
- Idle windows block in GetMessageW. Active frames target 120 Hz. Moderate pressure collects background JS garbage and trims texture and media buffers. Under critical pressure, inactive tabs idle for at least 60 seconds can drop their renderer. Selecting the tab reloads it and restores history, scroll, eligible form fields and media time. Playing media and the selected tab are protected.

Both engines share one UI: sidebar and classic layouts, command palette, workspaces, split view, private windows and settings. velo-web does not support every site yet. Pages that build their content with scripts, such as Google results, GitHub and MDN, can be blank or misplaced, so searches open DuckDuckGo's HTML page while velo-web is active. Developer tools, extensions, page context menus, text selection, tab muting and IME input currently need the WebView2 engine. See [engine state and limitations](ENGINE_STATE.json).

`--minimal-shell` opens the plain Win32 window that the benchmark harness measures. The **Velo native** results below come from that window, not from the full UI.

## Türkçe kurulum

Windows x64 için ZIP dosyasının tamamını çıkarın ve **velo.exe** dosyasını açın. Sayfaları varsayılan olarak deneysel **velo-web** motoru çizer. Her siteyi henüz desteklemez. Düzgün açılmayan siteler için **Settings > General > Web Engine** ayarından WebView2'yi seçin ya da **--engine=webview2** ile başlatın. DRM isteyen sekmeler WebView2 gerektirir. Son DRM sekmesi kapandığında ortam serbest bırakılır. Aşağıdaki sonuçlar derleme sürerken tek makinede bir kez ölçüldü.

## Conformance

Run these commands from the repository root. Omit the optional directory argument for the local suites. External runs execute trusted test code. Modules requiring a fixture resolver and unsupported WPT harness modes are outside the tracked subset.

```powershell
cargo run -p velo-conformance --bin test262_runner
cargo run -p velo-conformance --bin wpt_runner
cargo test -p velo-conformance
```

## Visual Benchmarks

The v2.5.0 Windows release candidate ran during compilation. Native and WebView2 respectively measured 120 and 1,829 ms to the first-paint beacon, 2.1 and 15.4 MB of idle private working set on a new tab, 35.5 and 260.7 MB at five tabs, and 89.1 and 86.8 MB at the end of the 90-second 15-tab trace. Idle CPU was 0.12% and 0.02%. The native ad fixture returned no report.

This release uses one measured run, one cold-start warmup, a 10-second idle sample and a 90-second 15-tab trace. These are local observations. The trace measures memory at its endpoint without forcing a discard. S6 measures a fresh launch. Missing beacons are not successful measurements. Page feature coverage varies between engines, so a lower memory number alone does not establish equivalent page execution.

<!-- BENCHMARK:START -->
> **Host Fingerprint:** `12th Gen Intel(R) Core(TM) i5-12500H` (16 threads, 16 GB RAM) · GPU `Intel(R) Iris(R) Xe Graphics` (driver `32.0.101.7088`) · `Windows 10 Pro 26H2 (Build 26300)` · Power Plan `Balanced` · WebView2 `159.0.4402.78` · Background CPU Noise `13.6%` *(noisy host > 8% CPU)* · `N = 1` runs + `1` warmup · Measured `2026-12-27T19:26:52Z`

**Tested Binaries:** **Velo native** `v2.5.0` · **Velo WebView2** `v2.5.0` · **Edge** `159.0.4402.78` · **Google Chrome** `159.0.8154.113` · **Brave** `159.1.101.68` · **Zen Browser** `1.28b`

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="benchmarks/charts/hero-scorecard-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="benchmarks/charts/hero-scorecard-light.png">
  <img alt="Velo Browser Technical Benchmark Overview Scorecard" src="benchmarks/charts/hero-scorecard-dark.png" width="100%">
</picture>
<sub>At-a-glance median (`p50`) comparison across cold start, idle RAM, 15-tab end-of-run memory, GPU VRAM, and background services. Raw vectors: <a href="benchmarks/charts/hero-scorecard-dark.svg">dark.svg</a> · <a href="benchmarks/charts/hero-scorecard-light.svg">light.svg</a></sub>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="benchmarks/charts/memory-lifecycle-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="benchmarks/charts/memory-lifecycle-light.png">
  <img alt="Browser Memory Lifecycle — Private Working Set and Commit Charge" src="benchmarks/charts/memory-lifecycle-dark.png" width="100%">
</picture>
<sub>Full process-tree `PrivateWorkingSetSize` (`p50 ± IQR`) and Commit Charge across Idle, 5-Tab Heavy Load, 15-Tab Peak, and 15-Tab End. Raw vectors: <a href="benchmarks/charts/memory-lifecycle-dark.svg">dark.svg</a> · <a href="benchmarks/charts/memory-lifecycle-light.svg">light.svg</a></sub>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="benchmarks/charts/s4-memory-timeline-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="benchmarks/charts/s4-memory-timeline-light.png">
  <img alt="S4 15-Tab Memory Timeline and Automatic Reclamation Curve" src="benchmarks/charts/s4-memory-timeline-dark.png" width="100%">
</picture>
<sub>One sample per second across 15 tabs. The trace ends at the configured duration. Raw vectors: <a href="benchmarks/charts/s4-memory-timeline-dark.svg">dark.svg</a> · <a href="benchmarks/charts/s4-memory-timeline-light.svg">light.svg</a></sub>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="benchmarks/charts/cold-start-and-gpu-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="benchmarks/charts/cold-start-and-gpu-light.png">
  <img alt="Cold Start Phases and 5-Tab GPU / VRAM Usage" src="benchmarks/charts/cold-start-and-gpu-dark.png" width="100%">
</picture>
<sub>Stacked cold-start timing (`HWND` → `First Paint` → `Full Load`) alongside PDH Dedicated + Shared GPU memory for the five-tab workload. Raw vectors: <a href="benchmarks/charts/cold-start-and-gpu-dark.svg">dark.svg</a> · <a href="benchmarks/charts/cold-start-and-gpu-light.svg">light.svg</a></sub>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="benchmarks/charts/adblock-and-footprint-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="benchmarks/charts/adblock-and-footprint-light.png">
  <img alt="S5 Adblock Shield Efficiency and S8 Disk & Background Footprint" src="benchmarks/charts/adblock-and-footprint-dark.png" width="100%">
</picture>
<sub>Deterministic `/fixtures/ad-heavy` request blocking & saved KB alongside installed disk size and Windows background services/tasks while closed. Raw vectors: <a href="benchmarks/charts/adblock-and-footprint-dark.svg">dark.svg</a> · <a href="benchmarks/charts/adblock-and-footprint-light.svg">light.svg</a></sub>

### Core Performance & Memory Table (`p50 ± IQR` · `p95` · `Δ% vs Velo`)

| Browser | Version | S1 Cold Start Paint | S2 Idle Private WS | S3 5-Tab Private WS | S4 15-Tab Sample (`t=20s`) | S4 15-Tab End | S3 GPU Mem | S5 Adblock | S8 Disk / Daemons |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Velo native** | `v2.5.0` | **120 ± 0 ms** (`p95 120`) | **2 ± 0 MB** (`p95 2`) | **36 ± 0 MB** (`p95 36`) | **89 ± 0 MB** (`p95 89`) | **89 ± 0 MB** (`p95 89`) | 0.0 MB | N/A | 23 MB / 0 bg |
| **Velo WebView2** | `v2.5.0` | 1829 ± 0 ms *(Velo -93.5%)* | 15 ± 0 MB *(Velo -86.0%)* | 261 ± 0 MB *(Velo -86.4%)* | 354 ± 2 MB *(Velo -74.9%)* | 87 ± 1 MB *(Velo +2.6%)* | 148.4 MB | 100.0% (413 KB) | 23 MB / 0 bg |
| **Edge** | `159.0.4402.78` | 1033 ± 0 ms *(Velo -88.4%)* | 236 ± 0 MB *(Velo -99.1%)* | 305 ± 0 MB *(Velo -88.4%)* | 286 ± 0 MB *(Velo -68.8%)* | 263 ± 12 MB *(Velo -66.1%)* | 63.2 MB | 59.5% (236 KB) | 2324 MB / 2 bg |
| **Google Chrome** | `159.0.8154.113` | 1041 ± 0 ms *(Velo -88.5%)* | 278 ± 0 MB *(Velo -99.2%)* | 343 ± 0 MB *(Velo -89.6%)* | 440 ± 3 MB *(Velo -79.8%)* | 382 ± 1 MB *(Velo -76.7%)* | 34.6 MB | 42.9% (146 KB) | 532 MB / 2 bg |
| **Brave** | `159.1.101.68` | 724 ± 0 ms *(Velo -83.5%)* | 197 ± 0 MB *(Velo -98.9%)* | 250 ± 0 MB *(Velo -85.8%)* | 323 ± 23 MB *(Velo -72.4%)* | 321 ± 1 MB *(Velo -72.3%)* | 35.9 MB | 47.6% (170 KB) | 1113 MB / 3 bg |
| **Zen Browser** | `1.28b` | 5886 ± 0 ms *(Velo -98.0%)* | 451 ± 0 MB *(Velo -99.5%)* | 813 ± 0 MB *(Velo -95.6%)* | 1706 ± 15 MB *(Velo -94.8%)* | 1707 ± 11 MB *(Velo -94.8%)* | 389.5 MB | 14.3% (0 KB) | 436 MB / 1 bg |

### Commit Charge, Idle CPU, Fresh Launch Latency & 2-Core Simulation (`S2` / `S6` / `S7`)

| Browser | S2 Idle Commit | S2 Idle CPU (`ms/min`) | S3 5-Tab Commit | S6 Fresh Launch Latency (`p50` / `p95`) | S7 2-Core Cold Start | S7 2-Core 15-Tab Commit |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| **Velo native** | 3 MB | 0.12% (1125 ms) | 38 MB | 97 / 97 ms | Not run | Not run |
| **Velo WebView2** | 17 MB | 0.02% (188 ms) | 331 MB | 674 / 674 ms | Not run | Not run |
| **Edge** | 389 MB | 0.82% (2250 ms) | 465 MB | 1036 / 1036 ms | Not run | Not run |
| **Google Chrome** | 400 MB | 1.32% (13312 ms) | 504 MB | 718 / 718 ms | Not run | Not run |
| **Brave** | 266 MB | 0.78% (7688 ms) | 354 MB | 1094 / 1094 ms | Not run | Not run |
| **Zen Browser** | 643 MB | 2.30% (22219 ms) | 1109 MB | 6136 / 6136 ms | Not run | Not run |

Full raw data & methodology: [benchmarks/RESULTS.md](benchmarks/RESULTS.md) · [benchmarks/METHODOLOGY.md](benchmarks/METHODOLOGY.md) · [benchmarks/results.json](benchmarks/results.json)

<!-- BENCHMARK:END -->

### Reproduce on Windows

```powershell
.\scripts\benchmark.ps1 -Runs 1 -IdleSecs 10 -S4Secs 90 -SyncReadme
```

See [results](benchmarks/results.json) and [methodology](benchmarks/METHODOLOGY.md). The following desktop features and keyboard shortcuts apply to the WebView2 shell.

## Chrome Extensions

Open `velo://extensions` (`Ctrl+Shift+E`) or click the toolbar Puzzle icon to:

- Install directly from a **Chrome Web Store URL** or **32-character Extension ID** (pure-Rust CRX3/CRX2 header parser + zip-slip-safe extractor).
- Sideload **`.crx` / `.zip`** packages or **Unpacked extension folders** (`manifest.json` with `_locales` `__MSG_` resolution).
- Pin extension action icons to the toolbar with a **single pooled WebView2 popup host** (closed immediately on dismiss for `0 MB` idle overhead), toggle **Allow in Incognito**, or open extension options pages.

## Automatic updates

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

## WebView2 profile and update behavior

- **Zero Telemetry:** Automatic update checks contact GitHub. Local crash logs redact URLs and user paths and rotate at 3 files max.
- **Zero Closed Background Processes:** Closing Velo terminates every process cleanly. No Windows services, scheduled tasks, or startup updaters are ever installed.
- **True InPrivate Isolation:** Private windows use `SetIsInPrivateModeEnabled(TRUE)` with ephemeral temp storage deleted on exit and never touch `velo.db` history, bookmarks, or session state.

## License

Licensed under the [MIT License](LICENSE).
