# Velo Browser — Raw Benchmark Results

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
