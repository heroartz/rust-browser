# Velo

A fast, low-memory, Windows-native desktop web browser built in Rust with a minimalist monochrome design inspired by Vercel's Geist Design System.

Velo skips cross-platform GUI abstractions and targets **Windows 10/11 (x64)** directly, combining a DirectX 12 GPU-accelerated Rust chrome (`iced` + `wgpu`), Microsoft Edge WebView2 (`wry` + `webview2-com`), Win32/DWM frameless window integration, network-level ad blocking (`adblock-rust`), and local SQLite WAL persistence.

---

## Highlights

- **Pure Rust DX12 Browser Chrome:** Built with `iced` (`wgpu` on DirectX 12) and pixel-aligned 1.5px stroke SVG icons. No Electron, no HTML/CSS shell, and zero idle CPU usage.
- **Native Windows 10/11 Windowing:** Custom 38px frameless titlebar implemented via Win32 `SetWindowSubclass` (`WM_NCCALCSIZE`, `WM_NCHITTEST`, `WS_CLIPCHILDREN`) that keeps **Windows 11 Snap Layouts**, native rounded corners (`DWMWA_WINDOW_CORNER_PREFERENCE`), live Dark/Light frames (`DWMWA_USE_IMMERSIVE_DARK_MODE`), 1px border tinting (`DWMWA_BORDER_COLOR`), and native drop shadows.
- **Multi-Layer Memory Optimization:**
  - Single shared `ICoreWebView2Environment` across all tabs with configurable `--renderer-process-limit` and `--process-per-site`.
  - Lazy tab initialization: restored sessions keep background tabs at 0 MB WebView2 RAM until clicked.
  - Background tabs immediately switch to `ICoreWebView2_19::SetMemoryUsageTargetLevel(LOW)`.
  - **Two-Stage Hybrid Tab Suspension:** Stage 1 (`SoftSleep`, default 5 min) calls native WebView2 `TrySuspend()` while preserving DOM state; Stage 2 (`Discarded`, default 20 min) destroys the WebView2 controller completely and retains only lightweight metadata.
  - Win32 `EmptyWorkingSet` memory trimming (triggered on suspend/discard, minimize, or manually via `Ctrl+K`) plus real-time process-tree Working Set telemetry (`GetProcessMemoryInfo` + ToolHelp32).
- **Network-Level Ad & Tracker Blocking:** Powered by `adblock-rust` hooked directly into WebView2's `WebResourceRequested` event, cancelling ad and tracker requests before they hit the network. Supports global toggle, per-site allowlisting, and custom EasyList rules at `%LOCALAPPDATA%\Velo\filters.txt`.
- **On-Demand Micro-Animations:** Zero-allocation, `f32`-based Cubic-Out transitions (`window::frames()` subscribed only while animating) for the `Ctrl+K` palette, new tab entrance, omnibox focus, and a 2px top loading progress bar.
- **Local SQLite (WAL) Persistence:** Stores browsing history, bookmarks, settings, and lazy session snapshots under `%LOCALAPPDATA%\Velo\velo.db`.
- **Minimalist Downloads Popover:** Intercepts WebView2 downloads (`ICoreWebView2_4::add_DownloadStarting`) with live progress bars, monospace speed/ETA readouts, and direct Windows File Explorer integration (`explorer.exe /select`).

---

## Workspace Architecture

Velo is structured as a modular Cargo workspace (Rust Edition 2024):

| Crate | Path | Responsibility |
| :--- | :--- | :--- |
| `velo-core` | `crates/core` | Domain types, `AppConfig`, `PageTarget` / `InternalPage`, smart URL resolver (`resolve_input`), `TabMemoryState`, and hybrid suspension evaluator |
| `velo-win-platform` | `crates/win_platform` | Win32/DWM styling, frameless `SetWindowSubclass` + Snap Layouts, ToolHelp32 Working Set telemetry, `EmptyWorkingSet` trimming, and Explorer helpers |
| `velo-engine` | `crates/engine` | `RenderEngine` trait, `WebView2Engine`, shared-environment `WebView2Pool`, `TrySuspend`, `ICoreWebView2_19` low-memory mode, `WebResourceRequested` adblock bridge, and download streaming |
| `velo-adblock` | `crates/adblock` | Thread-safe `adblock-rust` filter engine, built-in EasyList/EasyPrivacy core rules, custom filter loading, and per-site allowlist |
| `velo-storage` | `crates/storage` | Bundled SQLite (`rusqlite`) in WAL mode under `%LOCALAPPDATA%\Velo\velo.db` for history, bookmarks, settings, and lazy session recovery |
| `velo-ui` | `crates/ui` | Binary entry point (`velo.exe`), Geist Dark/Light theme tokens, 38px topbar, calm omnibox, SVG icon library, micro-animations, `Ctrl+K` palette, downloads popover, and native internal pages |

---

## Internal Pages

Internal pages render natively on DirectX 12 inside `iced` while hiding WebView2, using zero renderer RAM:

- `velo://newtab`: Centered monochrome search/URL box, 2x3 quick-access grid populated from SQLite bookmarks and top sites, and keyboard hints.
- `velo://settings`: Two-column dashboard (`General`, `Appearance`, `Memory & Engine`, `Adblock & Data`) with live DWM/WebView2 theme sync, suspension timers, `--renderer-process-limit`, and allowlist controls.
- `velo://about`: Real-time breakdown of Chrome Working Set, WebView2 process tree memory, live tab instances, blocked tracker count, and immediate memory trim actions.

---

## Keyboard Shortcuts

All shortcuts work seamlessly whether focus is in the Rust UI chrome or inside a WebView2 webpage (via `ICoreWebView2Controller::add_AcceleratorKeyPressed`):

| Shortcut | Action |
| :--- | :--- |
| `Ctrl + K` | Toggle unified Command Palette (URL, tabs, bookmarks, history, `>` commands) |
| `Ctrl + L` | Focus address bar and select current URL |
| `Ctrl + T` | Open a new tab (`velo://newtab`) |
| `Ctrl + W` | Close active tab |
| `Ctrl + Shift + T` | Reopen last closed tab |
| `Ctrl + Tab` / `Ctrl + Shift + Tab` | Cycle forward / backward through open tabs |
| `Ctrl + D` | Toggle bookmark for current page |
| `Alt + Left` / `Alt + Right` | Navigate back / forward |
| `F5` / `Ctrl + R` | Reload active web page |
| `Esc` | Close Command Palette / Downloads popover or unfocus address bar |

### Command Palette (`>`) Commands

Press `Ctrl + K` and type `>` to run built-in actions directly:

- `> Trim Memory Now`
- `> Suspend Inactive Tabs`
- `> Discard Inactive Tabs`
- `> Toggle Adblock (Global)`
- `> Toggle Adblock for Current Site`
- `> Bookmark Current Page`
- `> Pin / Unpin Current Tab`
- `> Reopen Closed Tab`
- `> Open Downloads`
- `> Toggle RAM Badge`
- `> Toggle Theme`
- `> Clear Browsing History`
- `> Open Settings` / `> About Velo`

---

## Getting Started

### Prerequisites

- **OS:** Windows 10 (1903+) or Windows 11 (x64)
- **Rust:** Toolchain 1.92+ (`x86_64-pc-windows-msvc` or `x86_64-pc-windows-gnu`)
- **Runtime:** Microsoft Edge WebView2 Runtime (pre-installed on Windows 11 and most Windows 10 systems)

### Build & Run

```powershell
# Clone the repository
git clone https://github.com/heroartz/rust-browser.git
cd rust-browser

# Run in dev mode (external dependencies are compiled with opt-level = 3)
cargo run -p velo-ui

# Build and run optimized release binary (lowest RAM and fastest startup)
cargo run --release -p velo-ui

# Run workspace unit tests
cargo test --workspace
```

### Custom Adblock Filters

To extend the built-in EasyList/EasyPrivacy ruleset, place any standard Adblock Plus / EasyList filter file at:

```text
%LOCALAPPDATA%\Velo\filters.txt
```

Velo loads it automatically on startup alongside the built-in rules.

---

## License

This project is licensed under the MIT License.
