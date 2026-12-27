# Velo Browser — Raw Benchmark Results

> **Host Fingerprint:** `12th Gen Intel(R) Core(TM) i5-12500H` (16 threads, 16 GB RAM) · GPU `Intel(R) Iris(R) Xe Graphics` (driver `32.0.101.7088`) · `Windows 10 Pro 26H2 (Build 26300)` · Power Plan `Balanced` · WebView2 `159.0.4402.78` · Background CPU Noise `13.6%` *(noisy host > 8% CPU)* · `N = 1` runs + `1` warmup · Measured `2026-12-27T19:26:52Z`

**Tested Binaries:** **Velo native** `v2.5.0` · **Velo WebView2** `v2.5.0` · **Edge** `159.0.4402.78` · **Google Chrome** `159.0.8154.113` · **Brave** `159.1.101.68` · **Zen Browser** `1.28b`

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="charts/hero-scorecard-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="charts/hero-scorecard-light.png">
  <img alt="Velo Browser Technical Benchmark Overview Scorecard" src="charts/hero-scorecard-dark.png" width="100%">
</picture>
<sub>At-a-glance median (`p50`) comparison across cold start, idle RAM, 15-tab end-of-run memory, GPU VRAM, and background services. Raw vectors: <a href="charts/hero-scorecard-dark.svg">dark.svg</a> · <a href="charts/hero-scorecard-light.svg">light.svg</a></sub>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="charts/memory-lifecycle-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="charts/memory-lifecycle-light.png">
  <img alt="Browser Memory Lifecycle — Private Working Set and Commit Charge" src="charts/memory-lifecycle-dark.png" width="100%">
</picture>
<sub>Full process-tree `PrivateWorkingSetSize` (`p50 ± IQR`) and Commit Charge across Idle, 5-Tab Heavy Load, 15-Tab Peak, and 15-Tab End. Raw vectors: <a href="charts/memory-lifecycle-dark.svg">dark.svg</a> · <a href="charts/memory-lifecycle-light.svg">light.svg</a></sub>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="charts/s4-memory-timeline-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="charts/s4-memory-timeline-light.png">
  <img alt="S4 15-Tab Memory Timeline and Automatic Reclamation Curve" src="charts/s4-memory-timeline-dark.png" width="100%">
</picture>
<sub>One sample per second across 15 tabs. The trace ends at the configured duration. Raw vectors: <a href="charts/s4-memory-timeline-dark.svg">dark.svg</a> · <a href="charts/s4-memory-timeline-light.svg">light.svg</a></sub>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="charts/cold-start-and-gpu-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="charts/cold-start-and-gpu-light.png">
  <img alt="Cold Start Phases and 5-Tab GPU / VRAM Usage" src="charts/cold-start-and-gpu-dark.png" width="100%">
</picture>
<sub>Stacked cold-start timing (`HWND` → `First Paint` → `Full Load`) alongside PDH Dedicated + Shared GPU memory for the five-tab workload. Raw vectors: <a href="charts/cold-start-and-gpu-dark.svg">dark.svg</a> · <a href="charts/cold-start-and-gpu-light.svg">light.svg</a></sub>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="charts/adblock-and-footprint-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="charts/adblock-and-footprint-light.png">
  <img alt="S5 Adblock Shield Efficiency and S8 Disk & Background Footprint" src="charts/adblock-and-footprint-dark.png" width="100%">
</picture>
<sub>Deterministic `/fixtures/ad-heavy` request blocking & saved KB alongside installed disk size and Windows background services/tasks while closed. Raw vectors: <a href="charts/adblock-and-footprint-dark.svg">dark.svg</a> · <a href="charts/adblock-and-footprint-light.svg">light.svg</a></sub>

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

Full raw data & methodology: [benchmarks/RESULTS.md](RESULTS.md) · [benchmarks/METHODOLOGY.md](METHODOLOGY.md) · [benchmarks/results.json](results.json)
