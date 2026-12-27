//! `velo-bench` — Zero-dependency native Windows browser benchmark suite & SVG/@2x PNG chart generator.

mod charts;
mod fixture_server;
mod process;
mod raster;
mod report;
mod scenarios;
mod stats;
mod telemetry;

use charts::generate_all_charts;
use process::{BrowserKind, detect_browsers};
use report::{sync_readme, write_all_reports};
use scenarios::{BenchConfig, BenchmarkReport, run_full_suite};
use std::path::PathBuf;
use std::time::Duration;
use telemetry::{HostFingerprint, measure_host_noise_cpu};

fn main() {
    if let Err(err) = run() {
        eprintln!("velo-bench error: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut cfg = BenchConfig::default();
    let mut repo_root = std::env::current_dir().map_err(|e| format!("current_dir failed: {e}"))?;
    let mut velo_bin: Option<PathBuf> = None;
    let mut do_sync_readme = false;
    let mut render_only = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--runs" => {
                if let Some(v) = args.next()
                    && let Ok(n) = v.parse::<usize>()
                {
                    cfg.runs = n.clamp(1, 20);
                }
            }
            "--idle-secs" => {
                if let Some(v) = args.next()
                    && let Ok(n) = v.parse::<u64>()
                {
                    cfg.idle_measure_secs = n.clamp(5, 120);
                }
            }
            "--s4-secs" => {
                if let Some(v) = args.next()
                    && let Ok(n) = v.parse::<u64>()
                {
                    cfg.s4_total_secs = n.clamp(25, 300);
                }
            }
            "--simulate-low-spec" => cfg.simulate_low_spec = true,
            "--include-live-web" => cfg.include_live_web = true,
            "--sync-readme" => do_sync_readme = true,
            "--render-only" => render_only = true,
            "--repo-root" => {
                if let Some(v) = args.next() {
                    repo_root = PathBuf::from(v);
                }
            }
            "--velo-bin" => {
                if let Some(v) = args.next() {
                    velo_bin = Some(PathBuf::from(v));
                }
            }
            "--browsers" => {
                if let Some(v) = args.next() {
                    let parsed: Vec<BrowserKind> =
                        v.split(',').filter_map(BrowserKind::from_slug).collect();
                    if !parsed.is_empty() {
                        cfg.selected_browsers = parsed;
                    }
                }
            }
            "--help" | "-h" => {
                print_help();
                return Ok(());
            }
            _ => {}
        }
    }

    let bench_dir = repo_root.join("benchmarks");
    let charts_dir = bench_dir.join("charts");

    let report: BenchmarkReport = if render_only {
        let json_path = bench_dir.join("results.json");
        let raw = std::fs::read_to_string(&json_path)
            .map_err(|e| format!("read `{}` failed: {e}", json_path.display()))?;
        serde_json::from_str(&raw).map_err(|e| format!("parse results.json failed: {e}"))?
    } else {
        eprintln!("Detecting installed browsers on Windows host...");
        let installs = detect_browsers(&repo_root, velo_bin.as_deref());
        for b in &installs {
            if b.installed {
                eprintln!(
                    "  [FOUND] {:<14} {} ({:?})",
                    b.kind.display_name(),
                    b.version,
                    b.binary_path
                );
            } else {
                eprintln!(
                    "  [N/A  ] {:<14} not installed on host",
                    b.kind.display_name()
                );
            }
        }

        eprintln!("Measuring 3s host idle CPU noise...");
        let noise = measure_host_noise_cpu(Duration::from_secs(3));
        let host = HostFingerprint::detect(&installs, noise);
        eprintln!(
            "Host: {} | Noise CPU: {:.1}% (noisy={})",
            host.short_footer(),
            host.host_idle_noise_cpu_pct,
            host.noisy_host
        );

        run_full_suite(&installs, host, &cfg)?
    };

    write_all_reports(&report, &bench_dir)?;
    let generated = generate_all_charts(&report, &charts_dir)?;
    eprintln!(
        "\nGenerated {} vector SVG + @2x PNG chart pairs in {}",
        generated.len(),
        charts_dir.display()
    );
    for asset in &generated {
        eprintln!(
            "  - {}.svg & {}.png ({}x{})",
            asset.slug, asset.slug, asset.png_dimensions.0, asset.png_dimensions.1
        );
    }

    if do_sync_readme {
        let readme_path = repo_root.join("README.md");
        sync_readme(&report, &readme_path)?;
        eprintln!(
            "Synced benchmark charts & tables into {}",
            readme_path.display()
        );
    }

    Ok(())
}

fn print_help() {
    println!(
        "velo-bench — Native Windows browser benchmark harness & chart generator\n\
         \n\
         USAGE:\n\
           velo-bench [OPTIONS]\n\
         \n\
         OPTIONS:\n\
           --runs <N>             Measured runs per scenario after 1 warmup (default: 3)\n\
           --idle-secs <S>        S2 idle sampling window in seconds (default: 30)\n\
           --s4-secs <S>          S4 15-tab timeline duration in seconds (default: 190)\n\
           --simulate-low-spec    Run S7 with 2-core affinity mask (0x03)\n\
           --include-live-web     Include optional live-web sanity category\n\
           --browsers <LIST>      Comma-separated subset: velo,webview2,edge,chrome,brave,zen\n\
           --velo-bin <PATH>      Override path to velo.exe\n\
           --render-only          Re-render SVG/@2x PNG charts & README from benchmarks/results.json\n\
           --sync-readme          Update <!-- BENCHMARK:START --> .. <!-- BENCHMARK:END --> in README.md"
    );
}
