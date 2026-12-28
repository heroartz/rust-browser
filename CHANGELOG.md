# Changelog

All notable changes to Velo will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [2.5.1] - 2026-12-28

Velo opens its full desktop UI again, and **velo-web** now draws the pages inside it. No WebView2 process starts with the browser.

### Changed

- velo-web is the default engine of the regular UI: Zen Sidebar and Classic Top, command palette, Adblock Shield, workspaces, split view, private windows, DRM badge and settings. Each tab has its own engine thread and a Direct2D surface that covers exactly the content area.
- The plain Win32 window of v2.5.0 opens only with **--minimal-shell**. The benchmark tool uses it.
- WebView2 starts only for a tab that asks for Widevine or PlayReady, for local files, or after you choose it in **Settings > General > Web Engine** or with **--engine=webview2**.
- With velo-web, searches for Google and DuckDuckGo open DuckDuckGo's HTML results page, because velo-web cannot draw their regular pages yet. With WebView2 your chosen search engine is used unchanged.
- The installer no longer says that Velo requires WebView2 Runtime.

### Fixed

- **velo://** and **about:** addresses open the built-in pages and never reach DNS or HTTP. Previously the new tab page failed with os error 11001.
- An unreachable site shows a readable error page with a **Yeniden Dene** button instead of a grey window and a raw error in the title.
- The page fills the whole content area after resizing, maximizing, restoring and full screen. Velo sets Per-Monitor DPI awareness (V2) before it creates a window.
- velo-web draws real text and lays out inline content, floats, tables, column flexboxes and grid templates. It also supports more CSS selectors.
- Closing a tab no longer risks ending the browser while text resources are released. A crash while drawing a page stays inside its tab.
- One press of Escape closes the command palette.
- The memory badge no longer counts WebView2 processes that have already exited.
- Clippy on Rust 1.101 passes, which had stopped the v2.5.0 release build.

### Known limits of velo-web

velo-web is experimental and does not support every site. Pages that build their content with scripts can be blank or misplaced, including Google results, GitHub and MDN. Developer tools (**F12** opens the page source instead), extensions, page context menus, text selection and copying, tab muting and IME input are available only with the WebView2 engine. Commercial DRM playback remains unverified.

### Verify the download

Download **SHA256SUMS.txt** alongside your ZIP or installer. Run **Get-FileHash -Algorithm SHA256 .\Velo-2.5.1-windows-x64-portable.zip** in PowerShell and compare the entire hash with the matching filename in SHA256SUMS.txt. For the installer, use **Velo-2.5.1-Setup.exe** instead. Extract the complete portable ZIP before starting velo.exe.

## [2.5.0] - 2026-12-27

### Windows x64

Velo now starts with the experimental Rust **velo-web** engine. Use **--engine=webview2** for the previous desktop UI or **--engine=velo-native** to explicitly select the Win32 shell. Set a persistent preference in the native Menu or WebView2 General settings. The two shells have different feature coverage.

### Engine milestones

- **M0** separated input, navigation and tab snapshots from backend-specific errors.
- **M1** added the DOM and network stack, including HTTP/1.1, HTTP/2, TLS, cookies and cache validation.
- **M2** connected CSS cascade, Flexbox, Grid, text layout, hit testing and software painting.
- **M3** added the JavaScript VM, WebAssembly, Shadow DOM, custom elements, storage and browser APIs.
- **M4** added media playback, MSE, canvas, graphics and audio APIs.
- **M5** added isolation primitives, IPC, selected ECMAScript tests, pixel comparisons, SPA profiles and zstd decoding.
- **M6** connected Win32 and Direct2D to the native runtime. Same-host HTTPS Alt-Svc can upgrade safe reads to HTTP/3 using quinn and h3. The WPT runner includes eight local cases and a scanner for compatible external tests.

### Memory and DRM

Idle windows wait for messages. Low-memory background tabs collect garbage and shrink image and GOP buffers. Critical pressure can discard inactive renderers and restore eligible form values, scroll, history and playback time on selection. Active and playing tabs stay resident.

Widevine and PlayReady requests activate WebView2 for the affected tab and show a DRM badge. Zero-residue DRM fallback releases the environment when the last such tab leaves. A Windows integration test checks process and memory counters after teardown. Commercial playback remains unverified. Install WebView2 Runtime for fallback.

### Measurement and compatibility

The v2.5.0 Windows release candidate ran during compilation. Native and WebView2 respectively measured 120 and 1,829 ms to the first-paint beacon, 2.1 and 15.4 MB of idle private working set on a new tab, 35.5 and 260.7 MB at five tabs, and 89.1 and 86.8 MB at the end of the 90-second 15-tab trace. Idle CPU was 0.12% and 0.02%. The native ad fixture returned no report. Raw results are in benchmarks/results.json. The run covers Velo native, Velo WebView2, Edge, Chrome, Brave and Zen on a single Windows host. One measured run and 13.6% pre-run background CPU limit the conclusions. The native engine uses a single-process renderer and implements a subset of the web platform. The bundled tests do not certify compatibility with arbitrary sites.

### Verify the download

Download **SHA256SUMS.txt** alongside your ZIP or installer. Run **Get-FileHash -Algorithm SHA256 .\Velo-2.5.0-windows-x64-portable.zip** in PowerShell and compare the entire hash with the matching filename in SHA256SUMS.txt. For the installer, use **Velo-2.5.0-Setup.exe** instead. Extract the complete portable ZIP before starting velo.exe.

## [2.0.0] - 2026-12-27

### Performance
- **Single-GPU `tiny-skia` Default Architecture**: Restored `tiny-skia` software rendering as the default UI compositor for `Auto` and `Eco` profiles (now paired with `v1.4.1`'s 100% static SVG caching and off-thread queries), reserving 100% of GPU and VRAM for WebView2 web content and video playback while keeping `Standard` available for DX12 Mailbox rendering.
- **Task Manager-Exact `PrivateWorkingSetSize` Telemetry**: Upgraded `velo-win-platform` memory measurement to `PROCESS_MEMORY_COUNTERS_EX2::PrivateWorkingSetSize` with clean fallback to `PrivateUsage`.
- **2-Core Background Writer Protection**: Lowered `AsyncDbWriter` (`crates/storage/src/writer.rs`) worker thread priority to `THREAD_PRIORITY_BELOW_NORMAL` to guarantee zero UI input stalls on dual-core CPUs during SQLite WAL commits.

### Added
- **Cosmetic CSS Ad & Tracker Hiding**: Added lightweight `COSMETIC_HIDING_CSS` injection in `crates/adblock` + `crates/engine` so empty ad banners and containers collapse cleanly alongside lock-free `WebResourceRequested` network blocking.
- **Chrome-Compatible `--user-data-dir=<path>` & Multi-URL CLI Launch**: Added isolated profile directory support (bypassing single-instance forwarding) and multi-URL CLI tab loading for multi-profile workflows and deterministic benchmarking.
- **Native Rust Benchmark Suite & Visual Chart Engine (`tools/velo-bench` + `scripts/benchmark.ps1`)**:
  - Dual-layer Windows Job Object + Toolhelp32 process-tree isolation, embedded deterministic loopback fixture/beacon server (`/coldstart`, `/fixtures/spa-heavy`, `/fixtures/ad-heavy`, `/fixtures/canvas-media`), 250 ms Win32 + PDH GPU/VRAM telemetry, and 8 scenarios (S1–S8 including 2-core affinity simulation).
  - Pure-Rust Vercel/Geist Dark & Light SVG chart generator + `@2x` PNG rasterizer (`resvg` + `tiny-skia` + `fontdb` + `png`) generating 6 publication-grade benchmark visualizations and automatic `README.md` `--sync-readme` `<picture>` synchronization.
- **Flagship Global `README.md`**: Rewrote `README.md` with comparative positioning against Chrome, Brave, and Zen, Single-GPU & dynamic memory pressure architecture breakdown, auto-synced Dark/Light benchmark charts, and reproducible benchmark commands.

## [1.4.2] - 2026-12-26

### Added
- **Full Developer Tools & Inspect Element Support in Release Builds**:
  - Enabled Edge WebView2 DevTools (`AreDevToolsEnabled = true`) and native right-click context menus (`AreDefaultContextMenusEnabled = true`) in both Release and Debug builds so right-clicking any page element natively displays **"Inspect" ("İncele")** and **"View page source" ("Sayfa kaynağını görüntüle")** with zero idle memory overhead.
  - Added full Chrome DevTools keyboard shortcuts (`F12`, `Ctrl+Shift+I`, `Ctrl+Shift+J`, `Ctrl+Shift+C`) and **View Page Source** (`Ctrl+U` + `view-source:` omnibox URL support).
  - Added **Developer Tools (Inspect)** and **View Page Source** actions to the `[•••]` App Menu, Tab Right-Click Context Menu, `Ctrl+K` Command Palette, and `velo://settings` Shortcuts reference.

## [1.4.1] - 2026-12-26

### Performance
- **Zero Per-Frame SVG CPU Re-Rasterization (`iced_wgpu` Atlas Cache)**: Fixed a critical frame-time spike where animated alpha/interpolated colors passed into `icons::view(...)` inside the `[•••]` Menu, Downloads popover, Command Palette (`Ctrl+K`), and tab strips changed the SVG `(id, w, h, rgba8)` cache key on every frame—triggering dozens of CPU `resvg::render()` calls and GPU texture atlas uploads per frame. All SVG icon tints now stay discrete for 100% GPU texture atlas cache hits.
- **DX12 `Mailbox` Present Mode**: Enabled `ICED_PRESENT_MODE=mailbox` on DX12 (`wgpu`) to eliminate `PresentMode::Fifo` + `latency=1` VSync UI-thread stalls and half-refresh-rate drops during rapid menu/settings/scroll interaction.
- **Non-Blocking `Import & Accounts` Settings**: Moved `discover_browser_profiles()` disk scanning and `list_imported_emails()` / `search_saved_accounts()` SQLite queries completely off the UI thread onto `BELOW_NORMAL` background workers (with 55 ms search debouncing) and added clean incremental pagination (`8` emails / `12` accounts per chunk with `Show more`).
- **Instant Menu & Settings Transitions**: Snapped `[•••]` Menu, Downloads popover, and Settings section switches into a single crisp GPU frame (<0.3 ms) without layout-jitter tweens.

### Fixed
- **False 5 FPS Reading After Idle Gaps**: Fixed `FpsMeter::record_frame()` treating a 100–500 ms idle pause between UI interactions as a single slow frame; idle gaps now reset `last_frame` cleanly.

## [1.4.0] - 2026-12-26

### Performance
- **Hardware-Accelerated DX12 UI (`wgpu`) for 120Hz+ Smoothness**: Restored DirectX 12 (`wgpu`) GPU rendering as the default UI backend (dropping `iced` full-window render times from ~60–100 ms CPU rasterization to <0.4 ms/frame on 120Hz+ monitors while keeping 0% idle GPU/CPU via strictly on-demand frame ticks), reserving software `tiny-skia` strictly for `Eco` mode or ultra-low-spec systems (`<= 4 GB RAM` or `<= 2 logical cores`).
- **Zero Disk I/O in `velo://downloads` Render Loop**: Eliminated synchronous per-frame `Path::exists()` filesystem syscalls (previously up to 150 `GetFileAttributesW` calls per frame) by precomputing file existence once off-thread on a `BELOW_NORMAL` worker.
- **Non-Blocking Off-Thread Page Queries & Incremental Pagination**: Moved `velo://history` and `velo://downloads` SQLite queries off the UI thread with 55 ms search debouncing and sequence guards, and added clean incremental pagination (`60` history / `50` downloads / `80` bookmarks per chunk with `Show more`) so opening and scrolling large lists never stalls the UI.
- **Snappier Menu & Panel Transitions**: Tightened docked menu/panel/palette transitions (`75–95 ms`) and removed per-item alpha re-tinting overhead once settled.

### Fixed
- **Centered Internal Pages**: Fixed left-alignment on the Incognito New Tab page (`velo://newtab`), `velo://extensions`, and `velo://bookmarks`, and made `velo://history` and `velo://downloads` card/search feeds responsive across narrow and ultrawide windows.

## [1.3.0] - 2026-12-26

### Added
- **Chrome Extension Support (MV3 & WebView2-compatible MV2)**:
  - Enabled `SetAreBrowserExtensionsEnabled(TRUE)` and safe Rust COM wrappers for `ICoreWebView2Profile7` (`AddBrowserExtension`, `GetBrowserExtensions`, `Enable`, `Remove`).
  - Built pure-Rust CRX3/CRX2 header parser, zip-slip guarded ZIP extractor (`flate2`), Chrome Web Store URL / 32-char Extension ID installer, unpacked folder loader, and `manifest.json` (`_locales` `__MSG_` + `action.default_popup` + `options_ui`) parser.
  - Added `velo://extensions` management page (`Ctrl+Shift+E`), permissions approval card, toolbar Puzzle popover + pinned extension shortcuts, and a single pooled WebView2 popup host (`Close()` on dismiss for 0 MB idle footprint).
- **Chrome-Level Unmistakable Incognito Mode**:
  - Distinct dark slate `GeistPalette::INCOGNITO` palette overriding both Light and Dark themes, `— Gizli · Velo` window title, permanent high-contrast `Icon::Incognito` + `Gizli` / `Gizli (N)` badge in both Classic Top and Zen Sidebar layouts, and click-to-close `"Gizli moddasınız"` popover.
  - Dedicated Chrome-style Incognito New Tab page (`"Gizli moda geçtiniz"`, two-column privacy summary, default-on third-party cookie toggle) while strictly preserving the user's `Classic Top` / `Zen Sidebar` layout and filtering extensions by `allow_in_incognito`.

### Performance
- **Unrestricted Dynamic Memory Pressure Engine (2–4 GB RAM / 2-Core CPU Safe)**:
  - Added Win32 `GlobalMemoryStatusEx` OS memory pressure monitor (`Normal`, `Moderate`, `Critical`) driving transparent `TrySuspend` and Hard Discard (`Controller::Close()` -> 0 MB) with zero artificial tab limits while strictly protecting active, Split View, audible, downloading, and pinned/essential tabs.
  - Smart `EmptyWorkingSet` trimming triggered only on memory reclamation, minimize, or `Moderate`/`Critical` OS pressure (preventing page-fault thrashing during normal browsing).
  - Universal default `tiny-skia` software UI backend (`<0.5%` idle CPU, 100% GPU/VRAM reserved for WebView2) and Windows `SetThreadPriority` (`BELOW_NORMAL` / `BACKGROUND_BEGIN`) on all background worker threads.

## [1.2.0] - 2026-12-26

### Performance
- **Single-GPU Architecture (`tiny-skia`)**: Enabled `iced` software `tiny-skia` backend by default for `Auto` and `Eco` profiles (eliminating Dual-GPU/VRAM contention with WebView2 while keeping ~0% idle CPU via zero idle redraws).
- **Hard Discard (`ICoreWebView2Controller::Close()`)**: Explicitly closes WebView2 controllers on Hard Discard, Glance close, and shutdown so discarded tabs drop to 0 MB WebView2 RAM; tightened Eco live-tab cap to `4` tabs and `--renderer-process-limit=2` with `--process-per-site` and `--dns-prefetch-disable`.

### Fixed
- **Settings UI Overflow & Crushed Buttons**: Replaced unconstrained row layouts in `velo://settings` with consistent `setting_row` / `stacked_setting_row` helpers (`Length::Fill` descriptions, `Length::Shrink` non-wrapping pills, responsive `max_width(720)` container), eliminating the crushed `Standard` button in `Performance Profile` and off-screen `Import Selected Data` button across 800px, 1024px, and 1440px widths.
- **InPrivate / Private Mode Layout Reset**: Private windows (`Ctrl+Shift+N` / `--private`) now read user UI preferences (`LayoutMode::ClassicTop`, `Theme`, `PerformanceProfile`, `Adblock`, `SearchEngine`) strictly read-only from `velo.db` (plus `--layout` CLI sync) without ever writing history, session, or cookies, and display a clear `Private` badge in both Chrome Classic Top and Zen Sidebar layouts.
- **Adblock First-Page & Subframe Blocking**: WebView2 tabs now initialize on `about:blank`, attach `AddWebResourceRequestedFilter` + `adblock-rust` + COM handlers BEFORE navigating to the target URL, block cross-origin ad `subdocument` iframes, handle empty early `source_url` cleanly, expand the built-in EasyList/EasyPrivacy filter list (`VELOADB2` snapshot cache), and refresh the omnibox shield counter live via `EngineEvent::AdBlocked`.
- **Bookmarks & Chrome Import Polish**: Replaced the unbookmarked `Link` icon with a crisp outline `Star` icon (`Icon::Star`), added middle-click new-tab support to the Bookmarks Bar, fixed the Chrome Import action button layout, and added clear import count summary banners.

### Added
- **Zero-Effort ETag Auto-Updater**: Automatic background GitHub Releases check 4 seconds after launch and every 4 hours thereafter using `If-None-Match` / `ETag` (`304 Not Modified` burns zero API quota), minimalist non-overlapping top update banner (`Velo vX.Y.Z hazır` + `Güncelle` / `Notlar` / `Kapat`) in both Classic Top and Zen Sidebar layouts, live `%` download progress streaming, CNG BCrypt SHA-256 verification, and silent Inno Setup auto-relaunch (`/SILENT /CLOSEAPPLICATIONS /RESTARTAPPLICATIONS`).

## [1.1.0] - 2026-12-26

### Added
- **Workspaces (Spaces) (`Alt+1..8`)**: Multiple isolated tab spaces in the sidebar switcher with immediate background demotion (`IsVisible = FALSE`, `MemoryUsageTargetLevel::LOW`, and soft-suspend queue) when leaving a workspace.
- **Lazy Essentials & Pinned Tabs**: Shared Essentials icon grid pinned across all workspaces with zero startup WebView2 instantiation (strictly lazy-loaded on first click).
- **Collapsible Color-Coded Tab Groups**: Create, assign, collapse, and close Chrome-style tab groups; collapsed groups emit zero child widgets into the UI tree.
- **Dual-Pane Split View (`Ctrl+Alt+S` / `Ctrl+Alt+H` / `Ctrl+Alt+V`)**: Side-by-side or stacked panes with active-pane focus border, swap/orientation/ratio controls, and automatic low-memory demotion when closing split view.
- **Event-Driven Compact Mode (`Alt+C`) & Resizable Sidebar**: Hide sidebar and top chrome for full-bleed browsing, revealing on zero-polling Win32 `WM_MOUSEMOVE` + `TrackMouseEvent(TME_LEAVE)` edge triggers, plus persistent sidebar width (`180px–360px`).
- **Zen Glance Preview (`Alt + Left Click` or tab context menu)**: Open link previews in a single pooled WebView2 controller sharing the existing `ICoreWebView2Environment`, releasing resources immediately on `Esc` or promoting to a full tab.
- **Bookmarks Manager (`velo://bookmarks`, `Ctrl+Shift+O`) & Bookmarks Bar (`Ctrl+Shift+B`)**: SQLite folder column migration, folder-preserving Chrome bookmark imports, 1-click omnibox star, and toggleable bookmarks bar.
- **In-Page Find (`Ctrl+F`), Per-Domain Zoom (`Ctrl++/-/0`), Site Info & Adblock Popover**: Non-overlapping find bar with match counter, saved per-host zoom factor with reset badge, HTTPS/security status, per-site Adblock whitelist, and single-site cookie/storage clearing.
- **Tab Right-Click Context Menu & Live Indicators**: Reload, Duplicate, Pin, Essentials, Mute/Unmute (`ICoreWebView2_8::SetIsMuted`), Split View, Glance, Sleep/Discard, Tab Group assignment, Move to Workspace, Close Others/Right, plus clickable audio/mute icons and Memory Saver indicators in both Zen and Classic layouts.
- **Unified Scoped Command Palette (`Ctrl+K` / `Ctrl+Shift+A`)**: Supports `@tabs`, `@bookmarks`, `@history`, `@workspaces`, and `>` commands with instant RAM filtering and 95ms debounced background-thread SQLite history search (`LIMIT 30`).
- **InPrivate Window (`Ctrl+Shift+N` / `--private`) & Closed Tab/Group Stack (`Ctrl+Shift+T`)**: Isolated WebView2 `with_incognito(true)` window with ephemeral temp storage cleaned on exit and 25-entry LIFO restore stack for closed tabs and tab groups.

### Performance
- Zero-polling event-driven Compact Mode edge reveal and strict idle redraw gating (`anim.is_active() == false` stops `window::frames()` completely).
- Expanded static `OnceLock` SVG icon handle cache to all 42 icons for zero per-frame allocations.
- Throttled active download progress UI updates (`<= 4–5 Hz`) to prevent redraw storms during high-speed downloads.
- Off-thread debounced palette history search preventing SQLite blocking on the UI thread during typing.

### Fixed
- Fixed maximized frameless window 7–8px offscreen overhang by clamping `WM_GETMINMAXINFO` strictly to monitor `rcWork`.
- Eliminated WebView2 Z-order overlap on Tab Context Menu, Site Info Popover, Find Bar, Split View Bar, and Glance Header via clean docked viewport insets without screenshot hacks.

## [1.0.0] - 2026-12-26

### Added
- Automatic Low-Hardware ("Eco / Patates PC") performance profile (`Auto`, `Eco`, `Standard`) detecting physical RAM and CPU threads at startup (`<= 8 GB RAM` or `<= 4 logical cores`), disabling UI transitions and optional DWM effects and tightening tab memory budgets.
- Strict Debug (`%LOCALAPPDATA%\Velo-Dev\`) vs. Release (`%LOCALAPPDATA%\Velo\`) profile isolation plus opt-in Portable mode (`--portable` or `portable.flag`), `--fresh`, and `--reset-profile` CLI flags.
- Configurable Startup Behavior (`Clean New Tab` by default, optional `Restore Session`) plus **Clear Browsing Data** (including WebView2 `ClearBrowsingDataAll`) and **Reset Browser** controls in `velo://settings`.
- Windows Single-Instance support via Named Mutex + Named Pipe IPC so re-launching Velo or opening links focuses the existing window and opens URLs in a new tab.
- WebView2 `ProcessFailed` per-tab crash isolation with an in-tab Reload recovery screen, release PII-redacted crash-log panic hook (`logs/`, rotated max 3 files), and startup WebView2 Runtime presence check dialog.
- Windows Default Browser protocol and file associations (`http`, `https`, `.html`, `.htm`) and optional user-data cleanup prompt during full uninstall in `installer/velo.iss`.
- 1-click SHA-256 verified in-app installer updates powered by Windows CNG `BCrypt` against `SHA256SUMS.txt`.
- Multi-monitor & DPI-safe window bounds persistence (`MonitorFromRect` / `rcWork` clamping) and middle-click / `target="_blank"` `NewWindowRequested` tab routing.

### Performance
- Lock-free `OnceLock` adblock hot path with asynchronous background filter compilation, serialized engine snapshot cache (`adblock-cache.dat`), and instant line-1 bypass for `velo://`, `about:`, `data:`, `blob:`, and `file:` schemes.
- Debounced, batched background SQLite WAL writer (`AsyncDbWriter`) eliminating synchronous disk writes from the UI thread.
- Three-stage tab memory management with LRU live-tab cap & RAM pressure eviction and smart exceptions protecting pinned, audible (`IsDocumentPlayingAudio`), and actively downloading tabs.
- Coalesced `WM_SIZE`, `WM_MOVE`, and `WM_EXITSIZEMOVE` Win32 subclass callbacks preventing repaint storms during window drags, plus unfocused/minimized Eco telemetry throttling.

### Fixed
- Fixed leftover development tabs leaking into release builds by isolating Debug vs. Release profile directories and defaulting fresh installs to a single clean `velo://newtab`.
- Hardened download filenames against path traversal and reserved Windows device names, and blocked external web pages from navigating to internal `velo://` schemes.
- Added `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` gates to GitHub Actions CI and profile-leak hygiene checks to `scripts/release.ps1`.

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
