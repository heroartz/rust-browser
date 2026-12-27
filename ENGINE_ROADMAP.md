# Velo Browser — Engine Implementation Roadmap

Canonical technical specification: [`docs/VELO_ENGINE_SPEC.md`](docs/VELO_ENGINE_SPEC.md)  
Machine-readable live state: [`ENGINE_STATE.json`](ENGINE_STATE.json)

> **Truthfulness Policy:** Milestones are marked complete only after their code compiles cleanly under workspace lints (`cargo clippy --workspace --all-targets -- -D warnings`) and their automated tests pass without stubs.

---

## Crate Topology (`crates/velo_web/`)

| Stratum | Crate | Responsibility | Current Status |
| :--- | :--- | :--- | :---: |
| Document & Render Pipeline | `velo-net` | URL/Origin, DNS, TLS 1.2/1.3 (`rustls`), HTTP/1.1, HTTP/2 (`h2`), gzip/deflate/brotli, redirects, Range/206, Cookies, CORS, Cache, Adblock hook | Verified (`4/4` tests; H3/WS/SSE/zstd `todo!`) |
| Document & Render Pipeline | `velo-dom` | Arena `Document`, `NodeId(u32)`, `AtomInterner`, compact core+numeric+pluggable `EntityResolver`, HTML5 Tokenizer & `DomBuilder` (`<template>`, foster placement, SVG/MathML, fragment parsing) | Verified (`30/30` tests; Shadow DOM/CE/MO `todo!`) |
| Document & Render Pipeline | `velo-style` | CSS parser, rule indexing, ancestor Bloom filter, cascade/layers, custom properties, invalidation | Pending (`todo!`) |
| Document & Render Pipeline | `velo-layout` | Box tree, BFC/IFC, Flexbox, Grid, Table, positioning, DirectWrite shaping, hit-testing | Pending (`todo!`) |
| Document & Render Pipeline | `velo-paint` | Display list, damage tracking, software pixel-diff rasterizer, D3D11/Direct2D compositor, image decoders, LRU cache | Pending (`todo!`) |
| Programmability & Media | `velo-js` | ECMAScript bytecode VM, tagged values, shapes/IC, generational GC, typed host bindings | Pending (`todo!`) |
| Programmability & Media | `velo-wasm` | WebAssembly decoder, validator, bounded linear memory runtime, JS bridge | Pending (`todo!`) |
| Programmability & Media | `velo-webapi` | Event loop, Fetch/Streams, IndexedDB (SQLite WAL), Web Crypto, WebSockets/SSE, Workers, Canvas/WebGL/Audio/WebRTC | Pending (`todo!`) |
| Programmability & Media | `velo-media` | Media element state, MSE + eviction, pure-Rust demuxers, Windows MFT/DXVA decode, WASAPI A/V sync | Pending (`todo!`) |
| Isolation & Integration | `velo-security` | SOP, Site Isolation, CSP/COOP/COEP, Windows Restricted Token/AppContainer/JobObject sandbox, IPC validation | Pending (`todo!`) |
| Isolation & Integration | `velo-runtime` | Process/tab orchestration, `VeloNativeEngine` adapter for `crates/engine/src/traits.rs`, `MemoryPressure` governance | Pending (`todo!`) |
| Isolation & Integration | `velo-conformance` | Automated standards subset runners, protocol integration suites, deterministic pixel-diff harness | Pending (`todo!`) |

---

## Dependency-Gated Milestones (M0–M6)

### M0 — Workspace Hygiene & Engine Contract Readiness (`in_progress`)
- **Dependencies:** Existing Velo v2.0.0 workspace (`velo-core`, `velo-engine`, `velo-adblock`, `velo-storage`, `velo-win-platform`).
- **Completed:** 12-crate workspace layout builds cleanly with zero clippy/manifest warnings.
- **Remaining Contract Hygiene:** `crates/engine/src/traits.rs` still defines `EngineError::ComError { source: windows_core::Error }`; generalize `EngineError` and add optional capability traits (`EngineInputSink`, `EngineStateSnapshot`) before wiring `VeloNativeEngine` in M2.

### M1 — Core Network & HTML5 Document Engine (`done` — Verified `91/91` workspace tests)
- **Dependencies:** M0, `velo-adblock`, `velo-storage`.
- **Verified Results:**
  - `cargo fmt --all -- --check`: passed
  - `cargo clippy --workspace --all-targets -- -D warnings`: passed (0 warnings)
  - `cargo test --workspace`: **91 passed, 0 failed** (`velo-net`: 4, `velo-dom`: 30, `velo-core`: 26, `velo-win-platform`: 11, `velo-storage`: 10, `velo-bench`: 6, `velo-adblock`: 3, `velo-ui`: 1)
- **Known Scope Limits (Honest):** `velo-net` HTTP/3, WebSockets, SSE, and zstd remain explicit `todo!()`; `velo-dom` uses a compact core entity set + numeric/C1/surrogate decoder + pluggable `EntityResolver` for extended named tables.

### M2 — Style, Layout & First Vertical Render Slice (`pending` — Next Active Target)
- **Dependencies:** M1, `velo-win-platform` (DirectWrite / DPI).
- **Planned Steps:**
  1. `velo-style`: compact CSS tokenizer/parser, selector buckets + 64-bit ancestor Bloom filter, cascade/specificity/`@layer`, `var()` with cycle detection, `calc()`/colors/units.
  2. `velo-layout`: flat box tree, BFC/IFC, Flexbox, CSS Grid, Table, positioning, DirectWrite shaping, hit-testing.
  3. `velo-paint` + `velo-runtime`: display list, software pixel-diff rasterizer, D3D11/Direct2D path, image decoders, single-process `VeloNativeEngine` wired to `crates/engine/src/traits.rs`.
- **Verification Commands:** `cargo test -p velo-style -p velo-layout -p velo-paint -p velo-runtime`.

### M3 — JavaScript VM, Event Loop & Core Web APIs (`pending`)
- **Dependencies:** M2.
- **Planned Steps:** `velo-js` bytecode VM/GC/bindings, `velo-webapi` event loop + Fetch/Streams/IndexedDB/WebCrypto/WebSockets/Workers, plus Shadow DOM / Custom Elements / Observers / `contenteditable`.

### M4 — WebAssembly, Streaming Media & Rich Graphics (`pending`)
- **Dependencies:** M2, M3.
- **Planned Steps:** `velo-wasm` (validator + bounded runtime), `velo-media` (MSE + demuxers + MFT/DXVA + WASAPI + zero-copy video surface), and Canvas 2D / WebGL / WebGPU / WebAudio / WebRTC / WebAuthn.

### M5 — Multi-Process Sandboxing & Site Isolation (`pending`)
- **Dependencies:** M3, M4.
- **Planned Steps:** Separate Broker / Network / GPU / Origin-bound Content processes, Windows sandbox policies and validated IPC, cross-origin iframe/popup isolation, and per-tab crash recovery.

### M6 — Native Windows Shell, Low-Spec Governance & Release Engineering (`pending`)
- **Dependencies:** M5, `tools/velo-bench`.
- **Planned Steps:** Connect `velo_core::MemoryPressure` to live engine GC/eviction/discard, optimize Win32+Direct2D shell idle cost, run reproducible `velo-bench` suites, and verify installer + SHA-256 update delivery.
