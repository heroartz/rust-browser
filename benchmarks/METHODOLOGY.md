# Velo Browser — Benchmark Methodology

All measurements are collected by the native Rust harness (`tools/velo-bench`) directly via Win32 and Windows PDH APIs—never via high-overhead PowerShell/WMI polling loops.

A missing beacon is reported as N/A. S2 opens the default new tab in both Velo modes and the local cold-start page in other browsers. S4 measures memory at the end of the trace without checking for discard. S6 measures a fresh launch. A single run cannot estimate variability. Different engines may execute different amounts of fixture work.

## 1. Strict Process Isolation & Attribution
- Every browser run launches into a brand-new temporary profile directory (`--user-data-dir=<tmp>` for Velo, Edge, Chrome, and Brave; `-profile <tmp> -no-remote` for Zen Browser) and is cleaned up immediately after each run.
- **Dual-Layer Attribution:**
  1. The root process is assigned to a Windows **Job Object** (`CreateJobObjectW` + `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`).
  2. `CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS)` walks the full PID/PPID tree and joins newly spawned helper processes (Browser, Renderer, GPU, Network, Storage, Utility, Extension, Crashpad) while strictly excluding all PIDs that existed before the run started.

## 2. Deterministic Local Fixture & Beacon Server (`127.0.0.1:<port>`)
- Eliminates CDN, ISP, DNS, and A/B-test variance across browsers:
  - `/coldstart`: Posts `/beacon?stage=dom|first_paint|load` after `requestAnimationFrame` + `PerformanceNavigationTiming`.
  - `/fixtures/spa-heavy`: 5,000+ DOM nodes, CSS Grid/Flexbox, periodic DOM mutations, and typed-array JS work.
  - `/fixtures/ad-heavy`: 42 simulated third-party ad/tracker requests + cosmetic ad containers.
  - `/fixtures/canvas-media`: Active 2D Canvas + CSS compositing loop exercising GPU/VRAM separation.

## 3. Telemetry Counters (250 ms Sampling)
- **Memory:** `PROCESS_MEMORY_COUNTERS_EX2::PrivateWorkingSetSize` (matches Windows Task Manager), `PrivateUsage` (Commit Charge), `WorkingSetSize`, and `PeakWorkingSetSize`.
- **GPU / VRAM:** Windows PDH `\GPU Process Memory(pid_<PID>_*)\Dedicated Usage` and `Shared Usage`.
- **CPU & I/O:** `GetProcessTimes`, `PageFaultCount/s`, `GetProcessIoCounters`, `GetProcessHandleCount`, and `GetGuiResources` (GDI/USER).

## 4. Scenarios (S1–S8) & Statistical Reporting
- Cold start uses **1 warmup + N measured runs**. The 15-tab trace is a single run (`p50`, `p95`, `min`, `max`, `stddev`, `IQR`, and `Δ% vs Velo`).
- Pre-run 3-second host background CPU noise is checked via `GetSystemTimes` (flagged `noisy_host: true` if > 8%).
- Uninstalled browsers are never fabricated or plotted as `0`; they are explicitly marked `N/A (not installed on host)`.
