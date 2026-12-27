# Velo Browser — Technical Architecture & Engineering Specification

**Project:** Velo Browser (`rust-browser`)  
**Repository Baseline:** Rust 2024 Workspace (`rust-version = 1.92`, `resolver = "3"`)  
**Primary Platform:** Windows 10/11 (x64)  
**Document Status:** Living Engineering Specification (grounded in inspected repository state; no unverified compatibility claims)

---

## 1. Repository Baseline & Observed Constraints

Before defining new architecture, this specification anchors itself in the actual crates, interfaces, and build constraints currently present in the repository.

### 1.1 Existing Production Crates (v2.0.0 Desktop Shell)
- **`crates/core` (`velo-core`)**: Domain contracts with zero OS/UI dependencies — `AppConfig`, `PageTarget` (`Web` / `Internal`), `TabLifecycle` and `TabMemoryState`, dynamic `MemoryPressure` evaluation (`evaluate_dynamic_memory_pressure`), `Workspace` / `SplitViewState` / `TabGroup`, extension metadata/archive validation (`strip_crx_header`, `extract_zip_safely`), and signed-checksum release metadata (`SemVer`, `verify_sha256_hex`).
- **`crates/win_platform` (`velo-win-platform`)**: Isolated Win32/DWM FFI layer (`windows 0.62`, `windows-core 0.62`) covering frameless window subclassing, DWM theming, system/process-tree memory accounting (`PrivateWorkingSetSize` + `GlobalMemoryStatusEx`), single-instance coordination, dialogs, HTTP transport, timers, and credential storage.
- **`crates/engine` (`velo-engine`)**: Defines the backend trait (`RenderEngine`), lifecycle config (`EngineConfig`), viewport geometry (`ViewportBounds`), event stream (`EngineEvent`, `TabEngineEvent`), and the current embedded backend (`WebView2Engine`, `WebView2Pool`).
- **`crates/adblock` (`velo-adblock`)**: Lock-free network and cosmetic rule engine (`adblock-rust 0.14`) with built-in baseline rules, scheme bypass (`velo://`, `about:`, `data:`, `blob:`), and site allowlist support.
- **`crates/storage` (`velo-storage`)**: Bundled SQLite (`rusqlite 0.44`, WAL mode) with debounced background writes (`AsyncDbWriter`) and strict Debug (`%LOCALAPPDATA%\Velo-Dev\`), Release (`%LOCALAPPDATA%\Velo\`), and explicit Portable (`VeloData\`) profile isolation.
- **`crates/ui` (`velo-ui`)**: Desktop shell currently built on `iced 0.14` (`tiny-skia` software renderer default with `wgpu` fallback).
- **`tools/velo-bench` (`velo-bench`)**: Local isolated benchmark harness with an embedded fixture server, process-tree Windows counters, statistical aggregation, and SVG/PNG report generation.

### 1.2 Existing `RenderEngine` Contract Audit (`crates/engine/src/traits.rs`)
Inspecting `crates/engine/src/traits.rs` and `crates/engine/src/lib.rs` reveals four concrete coupling points that must be addressed for a first-class native engine:
1. **COM Error Leakage:** `EngineError::ComError` directly embeds `windows_core::Error`, and `crates/engine/src/lib.rs` re-exports `ICoreWebView2Controller as WebView2Controller`. Native engine errors should use backend-agnostic structured variants (`Transport`, `Parse`, `Render`, `ProcessCrashed`, `Platform(String)`).
2. **Missing Input & Surface Contracts:** `RenderEngine` currently models navigation (`navigate`, `reload`, `go_back`, `go_forward`), layout bounds (`set_bounds`, `set_visible`), theming (`set_color_scheme`), and memory hints (`set_low_memory_mode`, `try_suspend`, `resume`), but does not yet expose pointer/keyboard/wheel/IME dispatch, zoom, find-in-page, audio mute, or surface attachment (`HWND` child host vs. shared GPU swapchain handle).
3. **Hard-Discard State Hand-off:** `velo-core` models 3-tier memory states (`Active`, `SoftSleep`, `Discarded`), yet `RenderEngine` has no `snapshot_restore_state()` / `restore_from_snapshot()` hook to preserve scroll offsets, form drafts, or media timestamps across a zero-RAM discard cycle.
4. **Strict Lint Policy:** Workspace lints enforce `unsafe_op_in_unsafe_fn = "deny"`, `unused_must_use = "deny"`, `clippy::unwrap_used = "deny"`, `clippy::expect_used = "warn"`, and `clippy::pedantic`. All engine code must honor these invariants from day one.

### 1.3 Unverified Work-in-Progress State
`crates/velo_web/` currently contains 12 newly scaffolded crate directories (`velo_net` through `velo_conformance`). Only `velo_net` and partial `velo_dom` source files exist so far, and **none of the `velo_web` crates have yet been compiled or verified with `cargo test --workspace`**. No engine capability may be reported as complete until its tests compile and pass.

---

## 2. First-Principles Design Philosophy

Velo's native engine is designed as an independent, standards-driven Rust browser engine tailored to one overriding constraint: **predictable responsiveness and bounded memory on modest Windows x64 hardware (including 2–4 GB RAM, 2-core systems) without artificially restricting web standards**.

### Core Engineering Invariants
1. **Standards Over Workarounds:** Compatibility with web applications is achieved solely through open standards (HTTP/TLS, HTML, CSS, ECMAScript, WebAssembly, DOM/Web APIs, media container/codec specifications). No site-specific proxies, scrapers, or hardcoded site workarounds belong in the engine.
2. **Strict Acyclic Dependency Graph:** Lower layers never import higher layers. Pure algorithmic crates (parsing, style resolution, layout, script execution) must compile and pass unit tests headlessly without Win32 window handles or live GPU drivers.
3. **Cycle-Free, Memory-Bounded Data Structures:**
   - Document, style, and layout trees use contiguous arena storage with compact 32-bit indices (`NodeId(u32)`, `BoxId(u32)`) and string interning (`Atom(u32)`). Reference-counted interior-mutability cycles (`Rc<RefCell<T>>`) are forbidden.
   - Computed styles separate inherited vs. non-inherited properties into copy-on-write shared records (`Arc`) to minimize per-node footprint.
   - Every cache (HTTP cache, decoded image textures, shaped glyph runs, compiled bytecode/JIT code) declares an explicit byte budget driven by `velo_core::MemoryPressure`.
4. **Quarantined `unsafe`:** Unsafe Rust is restricted to OS FFI boundaries (Win32, DirectWrite, Direct2D/D3D11, Media Foundation, WASAPI, sandbox APIs) and vetted memory primitives (e.g., guarded linear memory for Wasm). Every `unsafe` block requires a written safety invariant comment.
5. **Honest Status Accounting:** Unimplemented specification entry points must remain explicit `todo!("velo::<crate>::<spec_item>")` and marked `pending` in `ENGINE_STATE.json`. Empty no-ops or synthetic passing stubs are prohibited.

---

## 3. Architectural Boundaries & Module Topology

Rather than treating the browser engine as a flat list of unrelated components, Velo partitions `crates/velo_web/` across **four strict engineering strata**, connected by unidirectional dependencies.

```text
                    +-------------------------------------------+
                    |   Stratum 4: Host & Verification Layer    |
                    |  velo_runtime  <-->  velo-engine (traits) |
                    |  velo_security       velo_conformance     |
                    +---------------------+---------------------+
                                          |
           +------------------------------+------------------------------+
           |                                                             |
           v                                                             v
+----------------------------------------+    +----------------------------------------+
|  Stratum 2: Document & Render Pipeline |    |   Stratum 3: Programmability & Media   |
|  velo_net -> velo_dom -> velo_style    |    |   velo_js  <->  velo_wasm              |
|           -> velo_layout -> velo_paint |    |   velo_webapi   velo_media             |
+----------------------------------------+    +----------------------------------------+
           |                                                             |
           +------------------------------+------------------------------+
                                          |
                                          v
                    +-------------------------------------------+
                    |    Stratum 1: Shared Velo Foundations     |
                    |  velo-core   velo-adblock   velo-storage  |
                    |             velo-win-platform             |
                    +-------------------------------------------+
```

### 3.1 Stratum 1 — Existing Velo Foundations (Reused, Not Duplicated)
- `velo-core`: Provides `MemoryPressure`, `TabLifecycle`, `WebColorScheme`, `PageTarget`, and configuration policies.
- `velo-adblock`: Plugs directly into `velo_net`'s outgoing request pipeline and `velo_style`'s cosmetic filter injection, keeping a single source of truth for user allowlists and shield counters.
- `velo-storage`: Supplies profile path resolution (`Debug`/`Release`/`Portable`), SQLite WAL persistence primitives, and non-blocking write queues.
- `velo-win-platform`: Supplies DPI/monitor telemetry, memory pressure sampling, and Win32 utility helpers.

### 3.2 Stratum 2 — Deterministic Document & Rendering Pipeline
Each stage transforms an immutable or arena-scoped input into the next stage's compact representation:
1. **`velo_net` (Network & Protocol Layer):**
   - Owns URL parsing/origin modeling, DNS resolution, TLS 1.2/1.3 (`rustls` + OS root certificates), HTTP/1.1 persistent connections, HTTP/2 multiplexing (`h2`), future HTTP/3 (QUIC), streaming decompression (`gzip`, `deflate`, `br`, `zstd`), redirect policy, byte-range (`206`/`416`) streaming, cookie storage (persistent SQLite vs. ephemeral private-mode jar), CORS/Fetch Metadata enforcement, conditional HTTP cache (`ETag`/`Last-Modified`/`Vary`), WebSockets, and Server-Sent Events.
   - Invokes `velo-adblock` before opening network sockets for blocked subresources, respecting private-mode and site allowlists.
2. **`velo_dom` (Document Model & Markup Parsers):**
   - Owns the arena `Document`, `NodeId(u32)`, `AtomInterner`, namespaces (`Html`, `Svg`, `MathMl`), HTML tokenizer and tree builder (error recovery, formatting adoption, foster parenting, inert `<template>` fragments, foreign content, fragment serialization/parsing).
   - Later milestones extend the same arena with shadow trees, slot assignment, flat-tree iteration, custom element reactions, DOM event dispatch (capture/target/bubble + retargeting), observers, form constraint validation, and editable text ranges/selection.
3. **`velo_style` (Style Computation & Invalidation):**
   - CSS syntax tokenizer/parser with standard error recovery, rule indexing (ID/class/tag/universal buckets), ancestor Bloom filtering (zero false negatives), cascade resolution (origin, layers, importance, specificity, source order, inheritance), custom properties (`--*`, `var()` with cycle detection), math/color functions, media/container queries, and subtree invalidation.
4. **`velo_layout` (Geometry, Text Shaping & Hit-Testing):**
   - Builds the box tree from the flat DOM tree (`display: none`, `display: contents`, anonymous boxes, generated pseudo-elements).
   - Implements Block Formatting Contexts (margin collapse, floats), Inline Formatting Contexts (Unicode BiDi, line breaking, overflow ellipsis), Flexbox, Grid (progressing to subgrid), Table layout, positioning (`relative`, `absolute`, `fixed`, `sticky`), stacking contexts, Windows DirectWrite font shaping & webfont loading, and geometric hit-testing (`hit_test(x, y)` respecting clips, transforms, stacking order, and `pointer-events`).
5. **`velo_paint` (Display List & Compositor):**
   - Converts laid-out boxes into flat, diffable display lists with dirty-rectangle damage tracking.
   - Provides two backends sharing one display-list contract:
     - **Deterministic Software Rasterizer**: Headless, bit-reproducible output for automated pixel-diff regression tests.
     - **Windows GPU Compositor (D3D11 / Direct2D)**: Layer promotion for transforms, opacity, scrolling containers, canvas, and zero-copy hardware video textures, governed by an LRU texture cache capped to system RAM tier.

### 3.3 Stratum 3 — Programmability, Web APIs & Media
6. **`velo_js` (Script Runtime & Host Bindings):**
   - Lexer, parser, bytecode compiler, stack/register VM, 64-bit tagged values, hidden-class object shapes, inline caches, and a generational/incremental garbage collector with explicit low-memory collection hooks.
   - Explicit rule: **Correctness before JIT.** An x86_64 baseline JIT is only introduced after bytecode semantics, GC root safety, and conformance suites pass reliably.
   - Typed host-binding layer (prototype chains, argument conversion, overload resolution, cross-origin access checks).
7. **`velo_wasm` (Binary Module Runtime):**
   - WebAssembly binary decoder, static validator, linear memory manager (bounds-checked interpreter first; guarded virtual memory + JIT only after validator and sandbox tests pass), and JS module instantiation bridge.
8. **`velo_webapi` (Browser Platform APIs):**
   - Cooperative Event Loop (task queues, microtask checkpoints, VSync animation frames, observer delivery, idle callbacks).
   - Fetch/Streams/AbortController, History/URL, Web Storage/IndexedDB (SQLite WAL)/Cache API, Web Crypto (using audited Rust cryptography crates), Web Workers / Service Workers, Canvas 2D, GPU graphics APIs, Web Audio, WebRTC, and platform authentication bridges (e.g., Windows WebAuthn) gated behind explicit user permissions.
9. **`velo_media` (Streaming Media & Playback):**
   - Media element state machine, buffered ranges, subtitle tracks, Media Source Extensions with ring-buffer eviction to keep long streams within fixed RAM ceilings.
   - Pure-Rust container demuxers (fMP4/ISO-BMFF, WebM, Ogg, MP3, WAV, FLAC), Windows Media Foundation / DXVA hardware decoding with controlled software fallback, WASAPI audio output with audio-master A/V clock sync, and authorized platform CDM interfaces (never circumventing content protection).

### 3.4 Stratum 4 — Isolation, Runtime Orchestration & Verification
10. **`velo_security` (Isolation & Policy Enforcement):**
    - Same-Origin Policy, Site Isolation origin-to-process mapping, CSP/COOP/COEP/CORP/SRI/Mixed-Content checks.
    - Windows process sandboxing (Job Objects, Restricted Tokens, AppContainer capability profiles) and schema-validated, size-bounded IPC over Named Pipes + Shared Memory ring buffers.
11. **`velo_runtime` (Process & Tab Orchestrator):**
    - Coordinates Browser (Broker), Network, GPU/Compositor, and Origin-Isolated Content processes, plus a single-process mode for early vertical-slice testing and diagnostics.
    - Implements `VeloNativeEngine` against `crates/engine/src/traits.rs` and responds directly to Velo's `MemoryPressure` signals (GC -> texture/media eviction -> suspend -> zero-RAM hard discard with restore snapshot).
12. **`velo_conformance` (Automated Truth & Verification Harness):**
    - Runs unit/integration protocol tests, HTML/CSS/layout geometry suites, deterministic pixel-diff suites, selected ECMAScript/Web Platform conformance subsets, and structured real-site diagnostic reports (explicitly recording passes, failures, and unimplemented APIs).

---

## 4. Interface Evolution Plan (`crates/engine`)

To allow Velo's desktop shell to switch seamlessly between the existing WebView2 backend and `velo-web` (e.g. via `--engine=velo-native` or a runtime setting) without regressions:

1. **Preserve Existing `RenderEngine` Methods:** Keep `navigate`, `reload`, `go_back`, `go_forward`, `set_bounds`, `set_visible`, `set_color_scheme`, `set_low_memory_mode`, `try_suspend`, `resume`, `browser_process_id`, and `current_url` intact.
2. **Decouple `EngineError`:** Generalize platform errors instead of requiring every engine backend to depend on `windows_core::Error` inside the trait crate.
3. **Add Optional Capability Traits:**
   - `EngineInputSink`: pointer move/down/up, mouse wheel, key down/up, UTF-16/IME composition events.
   - `EngineStateSnapshot`: serializable restore state (`url`, `scroll_x`, `scroll_y`, `media_time_secs`, `history_entries`) for zero-RAM tab discard and lazy restore.
   - `EngineDiagnostics`: per-tab memory breakdown (DOM/style/JS heap/decoded images/media buffers) fed into Velo's telemetry badge and `velo-bench`.

---

## 5. Security & Privacy Architecture

| Trust Boundary | Untrusted Input | Enforcement Mechanism |
| :--- | :--- | :--- |
| Network Ingress | Raw TCP/UDP/TLS/HTTP bytes, compressed streams, images | Bounded decompression ratios (zip-bomb protection), strict header size caps, TLS cert verification against OS root store, isolated Network process |
| Content Execution | HTML, CSS, JS, Wasm, webfonts, media bitstreams | Origin-isolated Content process with Windows Restricted Token / AppContainer + Job Object memory/process limits; no direct filesystem or registry access |
| Cross-Origin Interaction | `iframe`, `window.open`, `postMessage`, cookies, storage | Strict origin checks in Broker + Network process; partitioned storage; `SameSite` and `Sec-Fetch-*` enforcement; private-mode strictly in-memory with zero disk writes |
| IPC Boundary | Messages between Content/Network/GPU and Broker | Explicit versioned message framing, strict payload length caps, handle validation, origin authorization verified by the Broker (never trusting renderer-claimed origins) |
| Software Updates & Extensions | Release archives, extension packages | Mandatory SHA-256 verification before launching installers; path-traversal (`zip-slip`) rejection on all archive extraction; explicit extension permission display |

---

## 6. Dependency-Gated Engineering Roadmap

Each milestone is gated by **dependency readiness** and **automated verification**, not arbitrary calendar guesses. No milestone may be marked complete while any of its gate tests fail or are stubbed.

### Milestone M0 — Workspace Hygiene & Engine Contract Readiness
- **Scope:** Verify unidirectional crate dependencies across `crates/velo_web/`, decouple `RenderEngine` backend errors cleanly, establish canonical `ENGINE_STATE.json` schema and `ENGINE_ROADMAP.md` tracking, ensure zero clippy/format regressions across the entire workspace.
- **Exit Criteria:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` pass cleanly.

### Milestone M1 — Core Network & HTML5 Document Engine (Current Active Target)
- **Scope:**
  - `velo_net`: URL/Origin model, TLS 1.2/1.3 (`rustls`), HTTP/1.1 + HTTP/2 (`h2`), gzip/deflate/brotli streaming decode, redirects with loop/header safety, Range/206, RFC 6265 cookie jar (SQLite + private in-memory), CORS preflight/response checks, conditional HTTP cache (`ETag`/`Last-Modified`/`304`), and `velo-adblock` hook.
  - `velo_dom`: Arena `Document` + `NodeId(u32)` + `AtomInterner`, HTML5 tokenizer (`Data`, `Rcdata`, `Rawtext`, `ScriptData`, `Plaintext`, comments, DOCTYPE, entities) and tree builder (adoption agency, foster parenting, implied closures, `<template>`, SVG/MathML foreign content, fragment parsing, `innerHTML`/`outerHTML`).
- **Exit Criteria:** Local mock HTTP/1.1 & TLS+HTTP/2 test servers verify every network feature; 50+ malformed/edge-case HTML5 parser tests pass with zero panics or leaks.

### Milestone M2 — Style, Layout & First Vertical Render Slice
- **Scope:**
  - `velo_style`: CSS syntax parser, selector matching + ancestor Bloom filter, cascade/layers/specificity, `var()` with cycle detection, `calc()`/units/colors, media queries.
  - `velo_layout`: Flat box tree, BFC/IFC, Flexbox, CSS Grid, Table, positioning (`relative`/`absolute`/`fixed`/`sticky`), stacking contexts, Windows DirectWrite shaping (including Turkish glyphs & emoji fallback), webfont loading, hit-testing.
  - `velo_paint` + `velo_runtime`: Display list, software pixel-diff rasterizer, initial D3D11/Direct2D GPU path, PNG/JPEG/WebP/GIF/SVG decoding, LRU texture cache, single-process vertical slice wired to `VeloNativeEngine` (`--engine=velo-native`) with click navigation, scrolling, and session history.
- **Exit Criteria:** Automated cascade/geometry/hit-test/DirectWrite suites pass; deterministic pixel-diff snapshots pass on multi-feature local HTML+CSS+image pages; `VeloNativeEngine` passes navigation/scroll integration tests.

### Milestone M3 — JavaScript VM, Event Loop & Core Web APIs
- **Scope:**
  - `velo_js`: Lexer, parser, bytecode compiler, VM, shapes/IC, generational+incremental GC, closures, classes/private fields, Promises/async-await, modules, Proxy/Reflect, RegExp, Intl, and typed WebIDL DOM bindings.
  - `velo_webapi` (Part 1): Event loop ordering (macrotasks -> microtasks -> animation frame -> render), `fetch()` + Streams + `AbortController`, URL/History, Web Storage, IndexedDB (SQLite WAL), Web Crypto, WebSockets & SSE, and Workers.
  - `velo_dom` / `velo_style` extensions: Shadow DOM, slots, Custom Elements, Mutation/Resize/Intersection Observers, forms, and `contenteditable` with Windows IME & clipboard.
- **Exit Criteria:** Selected ECMAScript conformance runner (`velo_conformance`) reports exact pass counts; event-loop ordering, DOM manipulation, Shadow DOM, IndexedDB transactions, WebCrypto, and WebSocket echo tests pass.

### Milestone M4 — WebAssembly, Streaming Media & Rich Graphics
- **Scope:**
  - `velo_wasm`: Wasm decoder, validator, bounded linear memory execution, JS bridge, progressive SIMD/threads; optional x86_64 baseline JIT for `velo_js` and `velo_wasm` only after interpreter equivalence and fuzz tests pass.
  - `velo_media`: Media element state machine, MSE + ring-buffer eviction, pure-Rust demuxers (fMP4/WebM/Ogg/MP3/WAV/FLAC), Windows MFT/DXVA decode + software fallback, WASAPI audio-master sync, zero-copy GPU video plane.
  - `velo_webapi` (Part 2): Canvas 2D, WebGL/WebGPU paths, Web Audio, WebRTC data/media channels, Windows WebAuthn.
- **Exit Criteria:** Wasm validator/execution suites pass; licensed local fMP4/WebM playback tests verify seek, pause, bounded RAM, and A/V sync within target tolerance; Canvas/audio/loopback tests pass.

### Milestone M5 — Multi-Process Sandboxing & Site Isolation
- **Scope:**
  - `velo_security` + `velo_runtime`: Separate Broker, Network, GPU/Compositor, and Origin-bound Content processes; Windows Job Object + Restricted Token/AppContainer sandboxing; validated Named Pipe + Shared Memory IPC; cross-origin `iframe`, `window.open`/`opener`/`postMessage`, COOP/COEP, bfcache, and per-tab crash recovery.
- **Exit Criteria:** Simulated renderer crash leaves Broker and sibling tabs unaffected; cross-origin isolation and sandbox privilege restriction tests pass; OAuth-style popup + `postMessage` flow passes locally.

### Milestone M6 — Native Windows Shell, Low-Spec Governance & Release Engineering
- **Scope:**
  - Desktop UI efficiency: Evaluate and migrate hot shell rendering onto native Win32 + Direct2D/DirectWrite (`GetMessageW` event-driven loop targeting near-zero idle CPU, owned `WS_POPUP` overlays for clean Z-order, DPI/multi-monitor precision, dual top/side layouts, private-mode isolation, extension host).
  - Memory governance: Connect `velo_core::MemoryPressure` to live JS GC, texture/media eviction, tab suspension, and zero-RAM hard discard with restore snapshots.
  - Reproducible verification & distribution: Run `tools/velo-bench` across isolated temporary profiles (zero fabricated numbers; missing browsers explicitly marked unavailable), verify installer + SHA-256 auto-updater flow, and publish bilingual documentation strictly matching verified capabilities.
- **Exit Criteria:** Full workspace fmt/clippy/test/release build passes; clean-profile cold start, idle telemetry, and multi-tab memory curves are archived in `benchmarks/`; installer and checksum verification pass cleanly.

---

## 7. Verification Strategy & Performance Targets

### 7.1 Multi-Tier Test Pyramid
1. **Unit & Property Tests:** Parser error recovery, CSS cascade/cycle detection, layout box math, cookie/CORS rules, archive zip-slip safety, SemVer/SHA-256 verification.
2. **Protocol & Loopback Integration Tests:** Ephemeral `127.0.0.1` servers testing HTTP/1.1, TLS 1.3 + HTTP/2, chunked encoding, compression, redirects, byte ranges, WebSockets, and CORS without relying on external internet stability.
3. **Deterministic Pixel-Diff Tests:** Software rasterizer golden comparisons verifying layout and painting without GPU driver nondeterminism.
4. **Standards Conformance Suites (`velo_conformance`):** Automated runners executing tracked subsets of public HTML, CSS, DOM, and ECMAScript test suites with explicit pass/fail/skip metrics stored in `ENGINE_STATE.json`.
5. **Fuzzing Boundaries:** Dedicated fuzz targets for `velo_net` header/chunk decoders, `velo_dom` HTML tokenizer, `velo_style` CSS parser, `velo_wasm` binary decoder, and `velo_media` container demuxers.

### 7.2 Measurable Engineering Budgets (Targets — Not Claims Until Benchmarked)
All targets below are engineering goals to be validated by `tools/velo-bench` on documented hardware:
- **Idle Shell CPU (static new-tab / no active animations):** `< 0.5%` average CPU over 60 seconds.
- **Cold Start to First Painted Frame (local fixture):** `< 500 ms` on mid-tier Windows x64 SSD hardware.
- **Hard-Discarded Tab Overhead:** `0 MB` active renderer/GPU memory (metadata-only footprint in Broker).
- **2–4 GB RAM Resilience:** Under `MemoryPressure::Critical` (`< 300 MB` free or `> 90%` system memory load), background non-audible/non-downloading tabs shed GPU textures, trigger GC, and discard cleanly without crashing the foreground tab.

---

## 8. Immediate Next Implementation Step (M1 Completion)

Based on the inspected workspace state:
1. Finish `crates/velo_web/velo_dom` (`tree_builder.rs` + `lib.rs` with 50+ HTML5 edge-case tests).
2. Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` to verify both `velo_net` and `velo_dom` alongside all existing Velo crates.
3. Update `ENGINE_STATE.json` and `ENGINE_ROADMAP.md` with exact verified test counts, known limitations, and open `todo!` items before advancing to M2.
