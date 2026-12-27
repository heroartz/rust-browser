//! Benchmark artifact writers (`results.json`, `raw/*.csv`, `RESULTS.md`, `METHODOLOGY.md`)
//! and idempotent `README.md` `--sync-readme` updater (`<!-- BENCHMARK:START -->` .. `<!-- BENCHMARK:END -->`).

use crate::process::BrowserKind;
use crate::scenarios::BenchmarkReport;
use crate::stats::{delta_percent_vs_competitor, format_delta};
use std::fmt::Write as _;
use std::path::Path;

const MARKER_START: &str = "<!-- BENCHMARK:START -->";
const MARKER_END: &str = "<!-- BENCHMARK:END -->";

/// Writes `results.json`, `raw/<browser>_s4_timeseries.csv`, `RESULTS.md`, and `METHODOLOGY.md`.
pub fn write_all_reports(report: &BenchmarkReport, bench_dir: &Path) -> Result<(), String> {
    let raw_dir = bench_dir.join("raw");
    std::fs::create_dir_all(&raw_dir).map_err(|e| format!("create raw dir failed: {e}"))?;

    // 1. benchmarks/results.json
    let json = serde_json::to_string_pretty(report)
        .map_err(|e| format!("serialize results.json failed: {e}"))?;
    std::fs::write(bench_dir.join("results.json"), json)
        .map_err(|e| format!("write results.json failed: {e}"))?;

    // 2. benchmarks/raw/<browser>_s4_timeseries.csv
    for b in &report.browsers {
        if let Some(s4) = &b.s4_fifteen_tabs
            && !s4.timeseries.is_empty()
        {
            let mut csv =
                String::from("sec,private_ws_mb,commit_mb,gpu_mb,cpu_pct,process_count\n");
            for pt in &s4.timeseries {
                let _ = writeln!(
                    csv,
                    "{},{:.2},{:.2},{:.2},{:.2},{}",
                    pt.sec, pt.private_ws_mb, pt.commit_mb, pt.gpu_mb, pt.cpu_pct, pt.process_count
                );
            }
            let path = raw_dir.join(format!("{}_s4_timeseries.csv", b.browser.slug()));
            std::fs::write(&path, csv)
                .map_err(|e| format!("write `{}` failed: {e}", path.display()))?;
        }
    }

    // 3. benchmarks/RESULTS.md
    let results_md = build_results_markdown(report);
    std::fs::write(bench_dir.join("RESULTS.md"), results_md)
        .map_err(|e| format!("write RESULTS.md failed: {e}"))?;

    // 4. benchmarks/METHODOLOGY.md
    std::fs::write(bench_dir.join("METHODOLOGY.md"), methodology_markdown())
        .map_err(|e| format!("write METHODOLOGY.md failed: {e}"))?;

    Ok(())
}

/// Replaces the `<!-- BENCHMARK:START -->` .. `<!-- BENCHMARK:END -->` block in `readme_path`.
pub fn sync_readme(report: &BenchmarkReport, readme_path: &Path) -> Result<(), String> {
    let existing = std::fs::read_to_string(readme_path)
        .map_err(|e| format!("read `{}` failed: {e}", readme_path.display()))?;

    let start_idx = existing.find(MARKER_START).ok_or_else(|| {
        format!(
            "missing `{MARKER_START}` marker in {}",
            readme_path.display()
        )
    })?;
    let end_idx = existing
        .find(MARKER_END)
        .ok_or_else(|| format!("missing `{MARKER_END}` marker in {}", readme_path.display()))?;

    if end_idx < start_idx {
        return Err(String::from("BENCHMARK markers are inverted in README.md"));
    }

    let block = build_readme_benchmark_block(report);
    let mut updated = String::with_capacity(existing.len() + block.len());
    updated.push_str(&existing[..start_idx + MARKER_START.len()]);
    updated.push('\n');
    updated.push_str(&block);
    updated.push('\n');
    updated.push_str(&existing[end_idx..]);

    std::fs::write(readme_path, updated)
        .map_err(|e| format!("write `{}` failed: {e}", readme_path.display()))
}

#[must_use]
pub fn build_readme_benchmark_block(report: &BenchmarkReport) -> String {
    let mut md = String::new();

    // Host & version fingerprint box
    let noise_flag = if report.host.noisy_host {
        " *(noisy host > 8% CPU)*"
    } else {
        " *(clean quiet host)*"
    };
    let _ = writeln!(
        md,
        "> **Host Fingerprint:** `{}` ({} threads, {:.0} GB RAM) · GPU `{}` (driver `{}`) · `{}` · Power Plan `{}` · WebView2 `{}` · Background CPU Noise `{:.1}%`{noise_flag} · `N = {}` runs + `1` warmup · Measured `{}`",
        report.host.cpu_brand,
        report.host.logical_cores,
        report.host.total_ram_mb as f64 / 1024.0,
        report.host.gpu_adapter,
        report.host.gpu_driver_version,
        report.host.windows_version,
        report.host.power_plan,
        report.host.webview2_runtime_version,
        report.host.host_idle_noise_cpu_pct,
        report.runs_per_scenario,
        report.host.timestamp_utc
    );
    md.push('\n');

    // Tested browser versions line
    let versions: Vec<String> = report
        .browsers
        .iter()
        .map(|b| {
            if b.installed {
                format!("**{}** `{}`", b.display_name, b.version)
            } else {
                format!("**{}** `N/A (not installed on host)`", b.display_name)
            }
        })
        .collect();
    let _ = writeln!(md, "**Tested Binaries:** {}\n", versions.join(" · "));

    // 6 Auto-Dark/Light <picture> visual charts + raw SVG links + 1-line technical reading notes
    let chart_entries: [(&str, &str, &str); 6] = [
        (
            "hero-scorecard",
            "Velo Browser Technical Benchmark Overview Scorecard",
            "At-a-glance median (`p50`) comparison across cold start, idle RAM, 15-tab end-of-run memory, GPU VRAM, and background services.",
        ),
        (
            "memory-lifecycle",
            "Browser Memory Lifecycle — Private Working Set and Commit Charge",
            "Full process-tree `PrivateWorkingSetSize` (`p50 ± IQR`) and Commit Charge across Idle, 5-Tab Heavy Load, 15-Tab Peak, and 15-Tab End.",
        ),
        (
            "s4-memory-timeline",
            "S4 15-Tab Memory Timeline and Automatic Reclamation Curve",
            "One sample per second across 15 tabs. The trace ends at the configured duration.",
        ),
        (
            "cold-start-and-gpu",
            "Cold Start Phases and 5-Tab GPU / VRAM Usage",
            "Stacked cold-start timing (`HWND` → `First Paint` → `Full Load`) alongside PDH Dedicated + Shared GPU memory for the five-tab workload.",
        ),
        (
            "low-spec-2core",
            "S7 Constrained 2-Core CPU Benchmark (Affinity 0x03)",
            "Process tree pinned to 2 logical cores (`SetProcessAffinityMask(0x03)`) comparing responsiveness and commit headroom on low-spec hardware.",
        ),
        (
            "adblock-and-footprint",
            "S5 Adblock Shield Efficiency and S8 Disk & Background Footprint",
            "Deterministic `/fixtures/ad-heavy` request blocking & saved KB alongside installed disk size and Windows background services/tasks while closed.",
        ),
    ];

    for (slug, alt, caption) in chart_entries {
        if slug == "low-spec-2core" && !report.low_spec_simulated {
            continue;
        }
        let _ = writeln!(md, "<picture>");
        let _ = writeln!(
            md,
            "  <source media=\"(prefers-color-scheme: dark)\" srcset=\"benchmarks/charts/{slug}-dark.png\">"
        );
        let _ = writeln!(
            md,
            "  <source media=\"(prefers-color-scheme: light)\" srcset=\"benchmarks/charts/{slug}-light.png\">"
        );
        let _ = writeln!(
            md,
            "  <img alt=\"{alt}\" src=\"benchmarks/charts/{slug}-dark.png\" width=\"100%\">"
        );
        let _ = writeln!(md, "</picture>");
        let _ = writeln!(
            md,
            "<sub>{caption} Raw vectors: <a href=\"benchmarks/charts/{slug}-dark.svg\">dark.svg</a> · <a href=\"benchmarks/charts/{slug}-light.svg\">light.svg</a></sub>\n"
        );
    }

    // Statistical summary tables
    md.push_str(&build_summary_tables(report));

    md.push_str(
        "\nFull raw data & methodology: [benchmarks/RESULTS.md](benchmarks/RESULTS.md) · [benchmarks/METHODOLOGY.md](benchmarks/METHODOLOGY.md) · [benchmarks/results.json](benchmarks/results.json)\n",
    );
    md
}

fn build_results_markdown(report: &BenchmarkReport) -> String {
    let mut md = String::from("# Velo Browser — Raw Benchmark Results\n\n");
    md.push_str(
        &build_readme_benchmark_block(report)
            .replace("benchmarks/charts/", "charts/")
            .replace("](benchmarks/", "]("),
    );
    md
}

fn build_summary_tables(report: &BenchmarkReport) -> String {
    let mut md = String::new();
    let velo = report
        .browsers
        .iter()
        .find(|b| b.browser == BrowserKind::Velo && b.installed);

    md.push_str("### Core Performance & Memory Table (`p50 ± IQR` · `p95` · `Δ% vs Velo`)\n\n");
    md.push_str("| Browser | Version | S1 Cold Start Paint | S2 Idle Private WS | S3 5-Tab Private WS | S4 15-Tab Sample (`t=20s`) | S4 15-Tab End | S3 GPU Mem | S5 Adblock | S8 Disk / Daemons |\n");
    md.push_str("| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n");

    for b in &report.browsers {
        if !b.installed {
            let _ = writeln!(
                md,
                "| **{}** | `N/A (not installed on host)` | N/A | N/A | N/A | N/A | N/A | N/A | N/A | N/A |",
                b.display_name
            );
            continue;
        }
        let s1 = fmt_stat_vs(
            b.s1_cold_start.as_ref().map(|s| &s.first_paint_ms),
            velo.and_then(|v| {
                v.s1_cold_start
                    .as_ref()
                    .filter(|s| !s.first_paint_ms.is_empty())
                    .map(|s| s.first_paint_ms.p50)
            }),
            b.browser == BrowserKind::Velo,
            "ms",
        );
        let s2 = fmt_stat_vs(
            b.s2_idle.as_ref().map(|s| &s.private_ws_mb),
            velo.and_then(|v| v.s2_idle.as_ref().map(|s| s.private_ws_mb.p50)),
            b.browser == BrowserKind::Velo,
            "MB",
        );
        let s3 = fmt_stat_vs(
            b.s3_five_tabs.as_ref().map(|s| &s.private_ws_mb),
            velo.and_then(|v| v.s3_five_tabs.as_ref().map(|s| s.private_ws_mb.p50)),
            b.browser == BrowserKind::Velo,
            "MB",
        );
        let s4_peak = fmt_stat_vs(
            b.s4_fifteen_tabs
                .as_ref()
                .map(|s| &s.peak_t20_private_ws_mb),
            velo.and_then(|v| {
                v.s4_fifteen_tabs
                    .as_ref()
                    .map(|s| s.peak_t20_private_ws_mb.p50)
            }),
            b.browser == BrowserKind::Velo,
            "MB",
        );
        let s4_end = fmt_stat_vs(
            b.s4_fifteen_tabs
                .as_ref()
                .map(|s| &s.post_discard_end_private_ws_mb),
            velo.and_then(|v| {
                v.s4_fifteen_tabs
                    .as_ref()
                    .map(|s| s.post_discard_end_private_ws_mb.p50)
            }),
            b.browser == BrowserKind::Velo,
            "MB",
        );
        let gpu = b.s3_five_tabs.as_ref().map_or_else(
            || String::from("N/A"),
            |s| format!("{:.1} MB", s.gpu_dedicated_mb.p50 + s.gpu_shared_mb.p50),
        );
        let adblock = b.s5_adblock.as_ref().map_or_else(
            || String::from("N/A"),
            |s| format!("{:.1}% ({:.0} KB)", s.blocked_percent, s.saved_kb.p50),
        );
        let footprint = format!(
            "{} / {} bg",
            opt_mb(b.s8_footprint.installed_disk_mb),
            b.s8_footprint.total_background_items
        );
        let _ = writeln!(
            md,
            "| **{}** | `{}` | {s1} | {s2} | {s3} | {s4_peak} | {s4_end} | {gpu} | {adblock} | {footprint} |",
            b.display_name, b.version
        );
    }

    // Secondary table: Commit Charge, CPU, Fresh Launch Latency & S7 2-Core
    md.push_str("\n### Commit Charge, Idle CPU, Fresh Launch Latency & 2-Core Simulation (`S2` / `S6` / `S7`)\n\n");
    md.push_str("| Browser | S2 Idle Commit | S2 Idle CPU (`ms/min`) | S3 5-Tab Commit | S6 Fresh Launch Latency (`p50` / `p95`) | S7 2-Core Cold Start | S7 2-Core 15-Tab Commit |\n");
    md.push_str("| :--- | ---: | ---: | ---: | ---: | ---: | ---: |\n");
    for b in &report.browsers {
        if !b.installed {
            let _ = writeln!(
                md,
                "| **{}** | N/A | N/A | N/A | N/A | N/A | N/A |",
                b.display_name
            );
            continue;
        }
        let s2_commit = opt_mb(b.s2_idle.as_ref().map(|s| s.commit_mb.p50));
        let s2_cpu = b.s2_idle.as_ref().map_or_else(
            || String::from("N/A"),
            |s| {
                format!(
                    "{:.2}% ({:.0} ms)",
                    s.idle_cpu_pct.p50, s.cpu_ms_per_min.p50
                )
            },
        );
        let s3_commit = opt_mb(b.s3_five_tabs.as_ref().map(|s| s.commit_mb.p50));
        let s6 = b
            .s6_discard_restore
            .as_ref()
            .filter(|s| s.restore_latency_ms.n > 0)
            .map_or_else(
                || String::from("N/A"),
                |s| {
                    format!(
                        "{:.0} / {:.0} ms",
                        s.restore_latency_ms.p50, s.restore_latency_ms.p95
                    )
                },
            );
        let s7_cs = b.s7_low_spec_2core.as_ref().map_or_else(
            || String::from("Not run"),
            |s| format!("{:.0} ms", s.cold_start_first_paint_ms.p50),
        );
        let s7_mem = b.s7_low_spec_2core.as_ref().map_or_else(
            || String::from("Not run"),
            |s| format!("{:.0} MB", s.fifteen_tab_commit_mb.p50),
        );
        let _ = writeln!(
            md,
            "| **{}** | {s2_commit} | {s2_cpu} | {s3_commit} | {s6} | {s7_cs} | {s7_mem} |",
            b.display_name
        );
    }

    md
}

fn fmt_stat_vs(
    stat: Option<&crate::stats::SummaryStats>,
    velo_p50: Option<f64>,
    is_velo: bool,
    unit: &str,
) -> String {
    let Some(st) = stat else {
        return String::from("N/A");
    };
    if st.is_empty() {
        return String::from("N/A");
    }
    if is_velo {
        format!(
            "**{:.0} ± {:.0} {unit}** (`p95 {:.0}`)",
            st.p50, st.iqr, st.p95
        )
    } else if let Some(vp) = velo_p50 {
        let delta = format_delta(delta_percent_vs_competitor(vp, st.p50));
        format!("{:.0} ± {:.0} {unit} *(Velo {delta})*", st.p50, st.iqr)
    } else {
        format!("{:.0} ± {:.0} {unit}", st.p50, st.iqr)
    }
}

fn opt_mb(v: Option<f64>) -> String {
    v.map_or_else(|| String::from("N/A"), |x| format!("{x:.0} MB"))
}

fn methodology_markdown() -> &'static str {
    r"# Velo Browser — Benchmark Methodology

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
"
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use crate::charts::generate_all_charts;
    use crate::scenarios::{
        BrowserBenchmarkResult, S1ColdStartResult, S2IdleResult, S3LoadResult, S4TimelineResult,
        S5AdblockResult, S6RestoreResult, S8FootprintResult, TimeSeriesPoint,
    };
    use crate::stats::SummaryStats;
    use crate::telemetry::{BrowserVersionRecord, HostFingerprint};

    fn sample_report() -> BenchmarkReport {
        let s = |v: f64| SummaryStats::from_samples(&[v * 0.96, v, v * 1.04]);
        BenchmarkReport {
            schema_version: 2,
            runs_per_scenario: 3,
            warmup_runs: 1,
            low_spec_simulated: false,
            live_web_included: false,
            host: HostFingerprint {
                timestamp_utc: String::from("2026-12-27T00:00:00Z"),
                cpu_brand: String::from("Test CPU"),
                logical_cores: 8,
                total_ram_mb: 16384,
                gpu_adapter: String::from("Test GPU"),
                gpu_driver_version: String::from("1.0"),
                windows_version: String::from("Windows 11"),
                power_plan: String::from("Balanced"),
                webview2_runtime_version: String::from("131.0"),
                host_idle_noise_cpu_pct: 1.2,
                noisy_host: false,
                browsers: vec![BrowserVersionRecord {
                    browser: String::from("Velo"),
                    installed: true,
                    version: format!("v{}", env!("CARGO_PKG_VERSION")),
                }],
            },
            browsers: vec![
                BrowserBenchmarkResult {
                    browser: BrowserKind::Velo,
                    display_name: String::from("Velo"),
                    installed: true,
                    version: format!("v{}", env!("CARGO_PKG_VERSION")),
                    s1_cold_start: Some(S1ColdStartResult {
                        first_hwnd_ms: s(110.0),
                        first_paint_ms: s(280.0),
                        full_load_ms: s(320.0),
                    }),
                    s2_idle: Some(S2IdleResult {
                        private_ws_mb: s(22.0),
                        commit_mb: s(35.0),
                        gpu_dedicated_mb: s(0.0),
                        gpu_shared_mb: s(2.0),
                        idle_cpu_pct: s(0.1),
                        cpu_ms_per_min: s(40.0),
                        disk_write_kb: s(12.0),
                        process_count: s(1.0),
                        thread_count: s(16.0),
                        handle_count: s(320.0),
                    }),
                    s3_five_tabs: Some(S3LoadResult {
                        private_ws_mb: s(210.0),
                        commit_mb: s(290.0),
                        peak_ws_mb: s(250.0),
                        gpu_dedicated_mb: s(18.0),
                        gpu_shared_mb: s(24.0),
                        cpu_pct: s(2.1),
                        process_count: s(6.0),
                    }),
                    s4_fifteen_tabs: Some(S4TimelineResult {
                        peak_t20_private_ws_mb: s(360.0),
                        peak_t20_commit_mb: s(480.0),
                        post_suspend_t75_private_ws_mb: s(240.0),
                        post_discard_end_private_ws_mb: s(150.0),
                        post_discard_end_commit_mb: s(210.0),
                        duration_secs: 180,
                        timeseries: vec![
                            TimeSeriesPoint {
                                sec: 0,
                                private_ws_mb: 120.0,
                                commit_mb: 160.0,
                                gpu_mb: 20.0,
                                cpu_pct: 5.0,
                                process_count: 5,
                            },
                            TimeSeriesPoint {
                                sec: 20,
                                private_ws_mb: 360.0,
                                commit_mb: 480.0,
                                gpu_mb: 45.0,
                                cpu_pct: 3.0,
                                process_count: 7,
                            },
                            TimeSeriesPoint {
                                sec: 180,
                                private_ws_mb: 150.0,
                                commit_mb: 210.0,
                                gpu_mb: 22.0,
                                cpu_pct: 0.2,
                                process_count: 4,
                            },
                        ],
                    }),
                    s5_adblock: Some(S5AdblockResult {
                        total_ad_requests: 42,
                        blocked_requests: s(42.0),
                        blocked_percent: 100.0,
                        saved_kb: s(420.0),
                        load_ms: s(145.0),
                        private_ws_mb: s(95.0),
                        cosmetic_hidden_count: 6,
                    }),
                    s6_discard_restore: Some(S6RestoreResult {
                        restore_latency_ms: s(210.0),
                        peak_cpu_pct: s(8.0),
                        page_faults_per_sec: s(450.0),
                    }),
                    s7_low_spec_2core: None,
                    s8_footprint: S8FootprintResult {
                        installed_disk_mb: Some(16.6),
                        installer_disk_mb: Some(8.2),
                        background_services: Vec::new(),
                        scheduled_tasks: Vec::new(),
                        startup_entries: Vec::new(),
                        total_background_items: 0,
                    },
                },
                BrowserBenchmarkResult {
                    browser: BrowserKind::Brave,
                    display_name: String::from("Brave"),
                    installed: false,
                    version: String::from("Not installed on host"),
                    s1_cold_start: None,
                    s2_idle: None,
                    s3_five_tabs: None,
                    s4_fifteen_tabs: None,
                    s5_adblock: None,
                    s6_discard_restore: None,
                    s7_low_spec_2core: None,
                    s8_footprint: S8FootprintResult {
                        installed_disk_mb: None,
                        installer_disk_mb: None,
                        background_services: Vec::new(),
                        scheduled_tasks: Vec::new(),
                        startup_entries: Vec::new(),
                        total_background_items: 0,
                    },
                },
            ],
        }
    }

    #[test]
    fn writes_json_csv_charts_and_syncs_readme_picture_blocks() {
        let dir = std::env::temp_dir().join(format!("velo_bench_report_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let report = sample_report();

        write_all_reports(&report, &dir).expect("write reports");
        assert!(dir.join("results.json").is_file());
        assert!(dir.join("RESULTS.md").is_file());
        assert!(dir.join("METHODOLOGY.md").is_file());
        assert!(dir.join("raw").join("velo_s4_timeseries.csv").is_file());

        let assets = generate_all_charts(&report, &dir.join("charts")).expect("generate charts");
        assert_eq!(assets.len(), 12);
        for a in &assets {
            assert!(a.svg_path.is_file());
            assert!(a.png_path.is_file());
            assert!(a.png_dimensions.0 >= 1600);
        }

        let readme = dir.join("README.md");
        std::fs::write(
            &readme,
            "# Velo\n<!-- BENCHMARK:START -->\nold\n<!-- BENCHMARK:END -->\nFooter\n",
        )
        .expect("write mock README");
        sync_readme(&report, &readme).expect("sync README");
        let synced = std::fs::read_to_string(&readme).expect("read synced README");
        assert!(synced.contains("<picture>"));
        assert!(synced.contains("benchmarks/charts/hero-scorecard-dark.png"));
        assert!(synced.contains("benchmarks/charts/hero-scorecard-light.png"));
        assert!(synced.contains("N/A (not installed on host)"));
        assert!(synced.contains("Footer"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
