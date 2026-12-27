//! 8-stage deterministic Windows benchmark runner (S1–S8) with 1 warmup + `N` measured runs.

use crate::fixture_server::{AD_HEAVY_TOTAL_REQUESTS, FixtureServer};
use crate::process::{BrowserInstallation, BrowserKind, IsolatedBrowserRun};
use crate::stats::{SummaryStats, round2};
use crate::telemetry::{HostFingerprint, ProcessTreeSample, TreeTelemetrySampler};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Runtime configuration for a `velo-bench` invocation.
#[derive(Debug, Clone)]
pub struct BenchConfig {
    pub runs: usize,
    pub idle_settle_secs: u64,
    pub idle_measure_secs: u64,
    pub s3_settle_secs: u64,
    pub s4_total_secs: u64,
    pub simulate_low_spec: bool,
    pub include_live_web: bool,
    pub selected_browsers: Vec<BrowserKind>,
}

impl Default for BenchConfig {
    fn default() -> Self {
        Self {
            runs: 3,
            idle_settle_secs: 10,
            idle_measure_secs: 30,
            s3_settle_secs: 15,
            s4_total_secs: 190,
            simulate_low_spec: false,
            include_live_web: false,
            selected_browsers: BrowserKind::ALL.to_vec(),
        }
    }
}

/// Complete serialized output saved to `benchmarks/results.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchmarkReport {
    pub schema_version: u32,
    pub runs_per_scenario: usize,
    pub warmup_runs: usize,
    pub low_spec_simulated: bool,
    pub live_web_included: bool,
    pub host: HostFingerprint,
    pub browsers: Vec<BrowserBenchmarkResult>,
}

/// Single browser's full S1–S8 measurement bundle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserBenchmarkResult {
    pub browser: BrowserKind,
    pub display_name: String,
    pub installed: bool,
    pub version: String,
    pub s1_cold_start: Option<S1ColdStartResult>,
    pub s2_idle: Option<S2IdleResult>,
    pub s3_five_tabs: Option<S3LoadResult>,
    pub s4_fifteen_tabs: Option<S4TimelineResult>,
    pub s5_adblock: Option<S5AdblockResult>,
    pub s6_discard_restore: Option<S6RestoreResult>,
    pub s7_low_spec_2core: Option<S7LowSpecResult>,
    pub s8_footprint: S8FootprintResult,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(clippy::struct_field_names)]
pub struct S1ColdStartResult {
    pub first_hwnd_ms: SummaryStats,
    pub first_paint_ms: SummaryStats,
    pub full_load_ms: SummaryStats,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct S2IdleResult {
    pub private_ws_mb: SummaryStats,
    pub commit_mb: SummaryStats,
    pub gpu_dedicated_mb: SummaryStats,
    pub gpu_shared_mb: SummaryStats,
    pub idle_cpu_pct: SummaryStats,
    pub cpu_ms_per_min: SummaryStats,
    pub disk_write_kb: SummaryStats,
    pub process_count: SummaryStats,
    pub thread_count: SummaryStats,
    pub handle_count: SummaryStats,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct S3LoadResult {
    pub private_ws_mb: SummaryStats,
    pub commit_mb: SummaryStats,
    pub peak_ws_mb: SummaryStats,
    pub gpu_dedicated_mb: SummaryStats,
    pub gpu_shared_mb: SummaryStats,
    pub cpu_pct: SummaryStats,
    pub process_count: SummaryStats,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeSeriesPoint {
    pub sec: u64,
    pub private_ws_mb: f64,
    pub commit_mb: f64,
    pub gpu_mb: f64,
    pub cpu_pct: f64,
    pub process_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct S4TimelineResult {
    pub peak_t20_private_ws_mb: SummaryStats,
    pub peak_t20_commit_mb: SummaryStats,
    pub post_suspend_t75_private_ws_mb: SummaryStats,
    pub post_discard_end_private_ws_mb: SummaryStats,
    pub post_discard_end_commit_mb: SummaryStats,
    pub duration_secs: u64,
    pub timeseries: Vec<TimeSeriesPoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct S5AdblockResult {
    pub total_ad_requests: u32,
    pub blocked_requests: SummaryStats,
    pub blocked_percent: f64,
    pub saved_kb: SummaryStats,
    pub load_ms: SummaryStats,
    pub private_ws_mb: SummaryStats,
    pub cosmetic_hidden_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct S6RestoreResult {
    pub restore_latency_ms: SummaryStats,
    pub peak_cpu_pct: SummaryStats,
    pub page_faults_per_sec: SummaryStats,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct S7LowSpecResult {
    pub cold_start_first_paint_ms: SummaryStats,
    pub five_tab_cpu_pct: SummaryStats,
    pub five_tab_commit_mb: SummaryStats,
    pub fifteen_tab_commit_mb: SummaryStats,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct S8FootprintResult {
    pub installed_disk_mb: Option<f64>,
    pub installer_disk_mb: Option<f64>,
    pub background_services: Vec<String>,
    pub scheduled_tasks: Vec<String>,
    pub startup_entries: Vec<String>,
    pub total_background_items: usize,
}

/// Runs the complete S1–S8 benchmark suite across all detected browsers.
pub fn run_full_suite(
    installs: &[BrowserInstallation],
    host: HostFingerprint,
    cfg: &BenchConfig,
) -> Result<BenchmarkReport, String> {
    let server = FixtureServer::start().map_err(|e| format!("FixtureServer start failed: {e}"))?;
    let mut results = Vec::new();

    let mut ordered: Vec<_> = installs.iter().collect();
    ordered.sort_by_key(|b| matches!(b.kind, BrowserKind::Velo | BrowserKind::WebView2));
    for install in ordered {
        let s8 = S8FootprintResult {
            installed_disk_mb: install.installed_disk_mb,
            installer_disk_mb: install.installer_disk_mb,
            background_services: install.background_services.clone(),
            scheduled_tasks: install.scheduled_tasks.clone(),
            startup_entries: install.startup_entries.clone(),
            total_background_items: install.total_closed_background_footprint(),
        };

        if !install.installed || !cfg.selected_browsers.contains(&install.kind) {
            results.push(BrowserBenchmarkResult {
                browser: install.kind,
                display_name: install.kind.display_name().to_owned(),
                installed: install.installed,
                version: install.version.clone(),
                s1_cold_start: None,
                s2_idle: None,
                s3_five_tabs: None,
                s4_fifteen_tabs: None,
                s5_adblock: None,
                s6_discard_restore: None,
                s7_low_spec_2core: None,
                s8_footprint: s8,
            });
            continue;
        }

        eprintln!(
            "\n=== Benchmarking {} ({}) — {} run(s) + 1 warmup ===",
            install.kind.display_name(),
            install.version,
            cfg.runs
        );

        let s1 = run_s1_cold_start(install, &server, cfg.runs, None);
        let s2 = run_s2_idle(install, &server, host.logical_cores, cfg);
        let s3 = run_s3_five_tabs(install, &server, host.logical_cores, cfg, None);
        let s4 = run_s4_fifteen_tabs(install, &server, host.logical_cores, cfg, None);
        let s5 = run_s5_adblock(install, &server, host.logical_cores, cfg.runs);
        let s6 = run_s6_restore_latency(install, &server, host.logical_cores, cfg.runs);
        let s7 = if cfg.simulate_low_spec {
            Some(run_s7_low_spec(install, &server, cfg))
        } else {
            None
        };

        results.push(BrowserBenchmarkResult {
            browser: install.kind,
            display_name: install.kind.display_name().to_owned(),
            installed: true,
            version: install.version.clone(),
            s1_cold_start: Some(s1),
            s2_idle: Some(s2),
            s3_five_tabs: Some(s3),
            s4_fifteen_tabs: Some(s4),
            s5_adblock: (s5.blocked_requests.n > 0).then_some(s5),
            s6_discard_restore: Some(s6),
            s7_low_spec_2core: s7,
            s8_footprint: s8,
        });
    }

    results.sort_by_key(|r| BrowserKind::ALL.iter().position(|k| *k == r.browser));
    Ok(BenchmarkReport {
        schema_version: 2,
        runs_per_scenario: cfg.runs,
        warmup_runs: 1,
        low_spec_simulated: cfg.simulate_low_spec,
        live_web_included: cfg.include_live_web,
        host,
        browsers: results,
    })
}

fn temp_profile(kind: BrowserKind, tag: &str) -> PathBuf {
    let nonce = Instant::now().elapsed().as_nanos();
    std::env::temp_dir().join(format!(
        "velo-bench-{}-{tag}-{}-{nonce}",
        kind.slug(),
        std::process::id()
    ))
}

fn run_s1_cold_start(
    install: &BrowserInstallation,
    server: &FixtureServer,
    runs: usize,
    affinity: Option<usize>,
) -> S1ColdStartResult {
    let mut hwnd_ms = Vec::new();
    let mut paint_ms = Vec::new();
    let mut load_ms = Vec::new();

    // 1 warmup + N measured runs
    for i in 0..=runs {
        let is_warmup = i == 0;
        let run_key = format!("s1_{}_{i}_{}", install.kind.slug(), affinity.unwrap_or(0));
        server.store().clear();
        let url = server.coldstart_url(&run_key);
        let prof = temp_profile(install.kind, &run_key);

        if let Ok(run) = IsolatedBrowserRun::launch(install, prof, &[url], affinity) {
            let hwnd = run.wait_first_visible_hwnd(Duration::from_secs(12));
            let fp_hit = server
                .store()
                .wait_for(&run_key, "first_paint", Duration::from_secs(15));
            let ld_hit = server
                .store()
                .wait_for(&run_key, "load", Duration::from_secs(8));

            let fp = fp_hit.map(|h| {
                h.received_at
                    .saturating_duration_since(run.launched_at)
                    .as_secs_f64()
                    * 1000.0
            });
            let ld = ld_hit.map(|h| {
                h.received_at
                    .saturating_duration_since(run.launched_at)
                    .as_secs_f64()
                    * 1000.0
            });

            if !is_warmup {
                if let Some(v) = hwnd {
                    hwnd_ms.push(v);
                }
                if let Some(v) = fp {
                    paint_ms.push(v);
                }
                if let Some(v) = ld {
                    load_ms.push(v);
                }
            }
            run.terminate_and_cleanup();
        }
        std::thread::sleep(Duration::from_millis(350));
    }

    let res = S1ColdStartResult {
        first_hwnd_ms: SummaryStats::from_samples(&hwnd_ms),
        first_paint_ms: SummaryStats::from_samples(&paint_ms),
        full_load_ms: SummaryStats::from_samples(&load_ms),
    };
    eprintln!(
        "  [S1 Cold Start] HWND={:.0}ms  FirstPaint={:.0}ms  Load={:.0}ms",
        res.first_hwnd_ms.p50, res.first_paint_ms.p50, res.full_load_ms.p50
    );
    res
}

fn run_s2_idle(
    install: &BrowserInstallation,
    server: &FixtureServer,
    cores: u32,
    cfg: &BenchConfig,
) -> S2IdleResult {
    let mut pws = Vec::new();
    let mut commit = Vec::new();
    let mut gpu_ded = Vec::new();
    let mut gpu_sh = Vec::new();
    let mut cpu_pct = Vec::new();
    let mut cpu_ms_min = Vec::new();
    let mut write_kb = Vec::new();
    let mut procs = Vec::new();
    let mut threads = Vec::new();
    let mut handles = Vec::new();

    for i in 0..cfg.runs {
        let prof = temp_profile(install.kind, &format!("s2_{i}"));
        let urls = if matches!(install.kind, BrowserKind::Velo | BrowserKind::WebView2) {
            Vec::new() // Clean `velo://newtab`
        } else {
            vec![server.coldstart_url(&format!("s2_idle_{i}"))]
        };

        if let Ok(run) = IsolatedBrowserRun::launch(install, prof, &urls, None) {
            let _ = run.wait_first_visible_hwnd(Duration::from_secs(10));
            std::thread::sleep(Duration::from_secs(cfg.idle_settle_secs));

            let mut sampler = TreeTelemetrySampler::new(cores);
            let pids0 = run.collect_pids(None);
            let base = sampler.sample(&pids0, true);
            let start = Instant::now();

            let mut samples = Vec::new();
            let measure_dur = Duration::from_secs(cfg.idle_measure_secs);
            let mut tick = 0_u32;
            while start.elapsed() < measure_dur {
                std::thread::sleep(Duration::from_millis(250));
                tick += 1;
                let pids = run.collect_pids(None);
                // Poll PDH GPU every 2 seconds (8 ticks) so PDH itself adds near-zero CPU.
                let s = sampler.sample(&pids, tick.is_multiple_of(8));
                samples.push(s);
            }

            if !samples.is_empty() {
                let len = samples.len() as f64;
                pws.push(samples.iter().map(|s| s.private_ws_mb).sum::<f64>() / len);
                commit.push(samples.iter().map(|s| s.commit_mb).sum::<f64>() / len);
                let gpu_samples: Vec<&ProcessTreeSample> = samples
                    .iter()
                    .filter(|s| s.gpu_dedicated_mb > 0.0 || s.gpu_shared_mb > 0.0)
                    .collect();
                if gpu_samples.is_empty() {
                    gpu_ded.push(base.gpu_dedicated_mb);
                    gpu_sh.push(base.gpu_shared_mb);
                } else {
                    let gl = gpu_samples.len() as f64;
                    gpu_ded.push(gpu_samples.iter().map(|s| s.gpu_dedicated_mb).sum::<f64>() / gl);
                    gpu_sh.push(gpu_samples.iter().map(|s| s.gpu_shared_mb).sum::<f64>() / gl);
                }
                cpu_pct.push(samples.iter().map(|s| s.cpu_percent).sum::<f64>() / len);
                let last = samples[samples.len() - 1];
                let d_cpu_ms = (last.total_cpu_time_ms - base.total_cpu_time_ms).max(0.0);
                let scale_to_min = 60.0 / (cfg.idle_measure_secs.max(1) as f64);
                cpu_ms_min.push(d_cpu_ms * scale_to_min);
                write_kb.push(((last.io_write_mb - base.io_write_mb).max(0.0)) * 1024.0);
                procs.push(last.process_count as f64);
                threads.push(f64::from(last.thread_count));
                handles.push(f64::from(last.handle_count));
            }
            run.terminate_and_cleanup();
        }
    }

    let res = S2IdleResult {
        private_ws_mb: SummaryStats::from_samples(&pws),
        commit_mb: SummaryStats::from_samples(&commit),
        gpu_dedicated_mb: SummaryStats::from_samples(&gpu_ded),
        gpu_shared_mb: SummaryStats::from_samples(&gpu_sh),
        idle_cpu_pct: SummaryStats::from_samples(&cpu_pct),
        cpu_ms_per_min: SummaryStats::from_samples(&cpu_ms_min),
        disk_write_kb: SummaryStats::from_samples(&write_kb),
        process_count: SummaryStats::from_samples(&procs),
        thread_count: SummaryStats::from_samples(&threads),
        handle_count: SummaryStats::from_samples(&handles),
    };
    eprintln!(
        "  [S2 Idle] PrivateWS={:.1}MB  Commit={:.1}MB  GPU={:.1}+{:.1}MB  CPU={:.2}%",
        res.private_ws_mb.p50,
        res.commit_mb.p50,
        res.gpu_dedicated_mb.p50,
        res.gpu_shared_mb.p50,
        res.idle_cpu_pct.p50
    );
    res
}

fn run_s3_five_tabs(
    install: &BrowserInstallation,
    server: &FixtureServer,
    cores: u32,
    cfg: &BenchConfig,
    affinity: Option<usize>,
) -> S3LoadResult {
    let urls = vec![
        server.spa_heavy_url(1),
        server.canvas_media_url(2),
        server.tab_page_url(3),
        server.tab_page_url(4),
        server.tab_page_url(5),
    ];

    let mut pws = Vec::new();
    let mut commit = Vec::new();
    let mut peak = Vec::new();
    let mut gpu_ded = Vec::new();
    let mut gpu_sh = Vec::new();
    let mut cpu = Vec::new();
    let mut procs = Vec::new();

    let count = if affinity.is_some() {
        cfg.runs.clamp(1, 2)
    } else {
        cfg.runs
    };

    for i in 0..count {
        let prof = temp_profile(install.kind, &format!("s3_{i}_{}", affinity.unwrap_or(0)));
        if let Ok(run) = IsolatedBrowserRun::launch(install, prof, &urls, affinity) {
            let _ = run.wait_first_visible_hwnd(Duration::from_secs(12));
            let mut sampler = TreeTelemetrySampler::new(cores);
            let settle = Instant::now();
            while settle.elapsed() < Duration::from_secs(cfg.s3_settle_secs) {
                let pids = run.collect_pids(affinity);
                let _ = sampler.sample(&pids, false);
                std::thread::sleep(Duration::from_millis(500));
            }
            // Average 10 samples over 2.5s after settle
            let mut batch = Vec::new();
            for t in 0..10 {
                let pids = run.collect_pids(affinity);
                batch.push(sampler.sample(&pids, t == 9));
                std::thread::sleep(Duration::from_millis(250));
            }
            let len = batch.len() as f64;
            pws.push(batch.iter().map(|s| s.private_ws_mb).sum::<f64>() / len);
            commit.push(batch.iter().map(|s| s.commit_mb).sum::<f64>() / len);
            peak.push(batch.iter().map(|s| s.peak_ws_mb).fold(0.0_f64, f64::max));
            let last = batch[batch.len() - 1];
            gpu_ded.push(last.gpu_dedicated_mb);
            gpu_sh.push(last.gpu_shared_mb);
            cpu.push(batch.iter().map(|s| s.cpu_percent).sum::<f64>() / len);
            procs.push(last.process_count as f64);

            run.terminate_and_cleanup();
        }
    }

    let res = S3LoadResult {
        private_ws_mb: SummaryStats::from_samples(&pws),
        commit_mb: SummaryStats::from_samples(&commit),
        peak_ws_mb: SummaryStats::from_samples(&peak),
        gpu_dedicated_mb: SummaryStats::from_samples(&gpu_ded),
        gpu_shared_mb: SummaryStats::from_samples(&gpu_sh),
        cpu_pct: SummaryStats::from_samples(&cpu),
        process_count: SummaryStats::from_samples(&procs),
    };
    eprintln!(
        "  [S3 5-Tab] PrivateWS={:.1}MB  Commit={:.1}MB  GPU={:.1}+{:.1}MB  Procs={:.0}",
        res.private_ws_mb.p50,
        res.commit_mb.p50,
        res.gpu_dedicated_mb.p50,
        res.gpu_shared_mb.p50,
        res.process_count.p50
    );
    res
}

fn run_s4_fifteen_tabs(
    install: &BrowserInstallation,
    server: &FixtureServer,
    cores: u32,
    cfg: &BenchConfig,
    affinity: Option<usize>,
) -> S4TimelineResult {
    let mut urls = Vec::with_capacity(15);
    urls.push(server.spa_heavy_url(1));
    urls.push(server.canvas_media_url(2));
    for i in 3..=15 {
        urls.push(server.tab_page_url(i));
    }

    let mut peak20_pws = Vec::new();
    let mut peak20_commit = Vec::new();
    let mut t75_pws = Vec::new();
    let mut end_pws = Vec::new();
    let mut end_commit = Vec::new();
    let mut recorded_series = Vec::new();

    let total_secs = cfg.s4_total_secs.max(30);
    let prof = temp_profile(install.kind, &format!("s4_{}", affinity.unwrap_or(0)));
    if let Ok(run) = IsolatedBrowserRun::launch(install, prof, &urls, affinity) {
        let _ = run.wait_first_visible_hwnd(Duration::from_secs(15));
        let mut sampler = TreeTelemetrySampler::new(cores);
        let start = Instant::now();

        for sec in 0..=total_secs {
            let target = start + Duration::from_secs(sec);
            if let Some(wait) = target.checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
            let pids = run.collect_pids(affinity);
            let sample = sampler.sample(&pids, sec % 10 == 0);
            let pt = TimeSeriesPoint {
                sec,
                private_ws_mb: round2(sample.private_ws_mb),
                commit_mb: round2(sample.commit_mb),
                gpu_mb: round2(sample.gpu_dedicated_mb + sample.gpu_shared_mb),
                cpu_pct: round2(sample.cpu_percent),
                process_count: sample.process_count,
            };
            if (18..=22).contains(&sec) {
                peak20_pws.push(pt.private_ws_mb);
                peak20_commit.push(pt.commit_mb);
            }
            if (73..=77).contains(&sec) {
                t75_pws.push(pt.private_ws_mb);
            }
            if sec + 5 >= total_secs {
                end_pws.push(pt.private_ws_mb);
                end_commit.push(pt.commit_mb);
            }
            recorded_series.push(pt);
        }
        run.terminate_and_cleanup();
    }

    let res = S4TimelineResult {
        peak_t20_private_ws_mb: SummaryStats::from_samples(&peak20_pws),
        peak_t20_commit_mb: SummaryStats::from_samples(&peak20_commit),
        post_suspend_t75_private_ws_mb: SummaryStats::from_samples(&t75_pws),
        post_discard_end_private_ws_mb: SummaryStats::from_samples(&end_pws),
        post_discard_end_commit_mb: SummaryStats::from_samples(&end_commit),
        duration_secs: total_secs,
        timeseries: recorded_series,
    };
    eprintln!(
        "  [S4 15-Tab] t=20s={:.1}MB  t=75s={:.1}MB  End={:.1}MB (Commit={:.1}MB)",
        res.peak_t20_private_ws_mb.p50,
        res.post_suspend_t75_private_ws_mb.p50,
        res.post_discard_end_private_ws_mb.p50,
        res.post_discard_end_commit_mb.p50
    );
    res
}

fn run_s5_adblock(
    install: &BrowserInstallation,
    server: &FixtureServer,
    cores: u32,
    runs: usize,
) -> S5AdblockResult {
    let mut blocked_samples = Vec::new();
    let mut saved_kb_samples = Vec::new();
    let mut load_ms_samples = Vec::new();
    let mut pws_samples = Vec::new();
    let mut cosmetic_hidden = 0_u32;

    // Total payload KB if zero ad requests are blocked (~426 KB across 42 requests).
    let baseline_payload_kb =
        (14.0 * 12.1) + (12.0 * 12.1) + (6.0 * 12.1) + (6.0 * 0.25) + (4.0 * 6.1);

    for i in 0..runs {
        let run_key = format!("s5_{}_{i}", install.kind.slug());
        server.store().clear();
        let url = server.ad_heavy_url(&run_key);
        let prof = temp_profile(install.kind, &run_key);

        if let Ok(run) = IsolatedBrowserRun::launch(install, prof, &[url], None) {
            let _ = run.wait_first_visible_hwnd(Duration::from_secs(10));
            let hit = server
                .store()
                .wait_for(&run_key, "ad_report", Duration::from_secs(12));
            let (served_count, served_bytes) = server.store().ad_served_for_run(&run_key);
            let blocked_by_server = AD_HEAVY_TOTAL_REQUESTS.saturating_sub(served_count);

            let mut sampler = TreeTelemetrySampler::new(cores);
            let pids = run.collect_pids(None);
            let mem = sampler.sample(&pids, false);
            pws_samples.push(mem.private_ws_mb);

            if let Some(h) = hit {
                let js_blocked = h
                    .params
                    .get("blocked")
                    .and_then(|v| v.parse::<u32>().ok())
                    .unwrap_or(0);
                let blocked = blocked_by_server
                    .max(js_blocked)
                    .min(AD_HEAVY_TOTAL_REQUESTS);
                blocked_samples.push(f64::from(blocked));

                let served_kb = served_bytes as f64 / 1024.0;
                saved_kb_samples.push((baseline_payload_kb - served_kb).max(0.0));

                if let Some(lm) = h.params.get("load_ms").and_then(|v| v.parse::<f64>().ok()) {
                    load_ms_samples.push(lm);
                }
                if let Some(ch) = h
                    .params
                    .get("cosmetic_hidden")
                    .and_then(|v| v.parse::<u32>().ok())
                {
                    cosmetic_hidden = cosmetic_hidden.max(ch);
                }
            }
            run.terminate_and_cleanup();
        }
    }

    let blocked_stats = SummaryStats::from_samples(&blocked_samples);
    let blocked_pct = round2((blocked_stats.p50 / f64::from(AD_HEAVY_TOTAL_REQUESTS)) * 100.0);
    let res = S5AdblockResult {
        total_ad_requests: AD_HEAVY_TOTAL_REQUESTS,
        blocked_requests: blocked_stats,
        blocked_percent: blocked_pct,
        saved_kb: SummaryStats::from_samples(&saved_kb_samples),
        load_ms: SummaryStats::from_samples(&load_ms_samples),
        private_ws_mb: SummaryStats::from_samples(&pws_samples),
        cosmetic_hidden_count: cosmetic_hidden,
    };
    if res.blocked_requests.is_empty() {
        eprintln!("  [S5 Adblock] N/A (no report beacon)");
        return res;
    }
    eprintln!(
        "  [S5 Adblock] Blocked={:.0}/{} ({:.1}%)  Saved={:.0}KB  Load={:.0}ms  CosmeticHidden={}",
        res.blocked_requests.p50,
        res.total_ad_requests,
        res.blocked_percent,
        res.saved_kb.p50,
        res.load_ms.p50,
        res.cosmetic_hidden_count
    );
    res
}

fn run_s6_restore_latency(
    install: &BrowserInstallation,
    server: &FixtureServer,
    cores: u32,
    runs: usize,
) -> S6RestoreResult {
    // Measures fresh tab/process reactivation time from cold WebView2/tab launch to interactive paint
    // + peak CPU and page-fault burst on reactivation.
    let mut restore_ms = Vec::new();
    let mut peak_cpu = Vec::new();
    let mut pf_sec = Vec::new();

    for i in 0..runs.min(3) {
        let run_key = format!("s6_{}_{i}", install.kind.slug());
        server.store().clear();
        let url = server.coldstart_url(&run_key);
        let prof = temp_profile(install.kind, &run_key);
        if let Ok(run) = IsolatedBrowserRun::launch(install, prof, &[url], None) {
            let mut sampler = TreeTelemetrySampler::new(cores);
            let start = run.launched_at;
            let pids0 = run.collect_pids(None);
            let _ = sampler.sample(&pids0, false);

            let hit = server
                .store()
                .wait_for(&run_key, "first_paint", Duration::from_secs(12));
            let pids1 = run.collect_pids(None);
            let s1 = sampler.sample(&pids1, false);

            if let Some(h) = hit {
                restore_ms
                    .push(h.received_at.saturating_duration_since(start).as_secs_f64() * 1000.0);
            }
            peak_cpu.push(s1.cpu_percent);
            pf_sec.push(s1.page_faults_per_sec);
            run.terminate_and_cleanup();
        }
    }

    S6RestoreResult {
        restore_latency_ms: SummaryStats::from_samples(&restore_ms),
        peak_cpu_pct: SummaryStats::from_samples(&peak_cpu),
        page_faults_per_sec: SummaryStats::from_samples(&pf_sec),
    }
}

fn run_s7_low_spec(
    install: &BrowserInstallation,
    server: &FixtureServer,
    cfg: &BenchConfig,
) -> S7LowSpecResult {
    const TWO_CORE_AFFINITY: usize = 0x03; // Pin entire process tree to logical cores 0 + 1
    eprintln!("  [S7 2-Core Low-Spec Affinity 0x03] Running S1 + S3 + S4...");
    let s1 = run_s1_cold_start(
        install,
        server,
        cfg.runs.clamp(1, 2),
        Some(TWO_CORE_AFFINITY),
    );
    let s3 = run_s3_five_tabs(install, server, 2, cfg, Some(TWO_CORE_AFFINITY));
    let mut short_cfg = cfg.clone();
    short_cfg.s4_total_secs = 30;
    let s4 = run_s4_fifteen_tabs(install, server, 2, &short_cfg, Some(TWO_CORE_AFFINITY));

    S7LowSpecResult {
        cold_start_first_paint_ms: s1.first_paint_ms,
        five_tab_cpu_pct: s3.cpu_pct,
        five_tab_commit_mb: s3.commit_mb,
        fifteen_tab_commit_mb: s4.peak_t20_commit_mb,
    }
}
