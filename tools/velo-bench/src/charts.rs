//! Vercel / Geist minimalist dual-theme (Dark & Light) SVG chart generator.
//!
//! Produces 6 publication-grade technical charts in both `dark` and `light` themes,
//! then rasterizes each to crisp `@2x` PNG via `crate::raster::render_svg_to_png`.
//! Uninstalled browsers are NEVER drawn as `0` bars—always cleanly labeled
//! `N/A (not installed on host)`.

#![allow(clippy::many_single_char_names)]

use crate::process::BrowserKind;
use crate::raster::render_svg_to_png;
use crate::scenarios::{BenchmarkReport, BrowserBenchmarkResult};
use crate::stats::{delta_percent_vs_competitor, format_delta};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy)]
pub enum ChartTheme {
    Dark,
    Light,
}

impl ChartTheme {
    const ALL: [Self; 2] = [Self::Dark, Self::Light];

    const fn suffix(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    const fn palette(self) -> Palette {
        match self {
            Self::Dark => Palette {
                bg: "#09090B",
                panel: "#111113",
                panel_alt: "#18181B",
                border: "#27272A",
                grid: "#1F1F23",
                text: "#FAFAFA",
                muted: "#A1A1AA",
                subtle: "#71717A",
                velo: "#3B82F6",
                chrome: "#A1A1AA",
                brave: "#71717A",
                zen: "#52525B",
                positive: "#22C55E",
            },
            Self::Light => Palette {
                bg: "#FFFFFF",
                panel: "#FAFAFA",
                panel_alt: "#F4F4F5",
                border: "#E4E4E7",
                grid: "#ECECEF",
                text: "#09090B",
                muted: "#52525B",
                subtle: "#71717A",
                velo: "#2563EB",
                chrome: "#71717A",
                brave: "#A1A1AA",
                zen: "#3F3F46",
                positive: "#16A34A",
            },
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Palette {
    bg: &'static str,
    panel: &'static str,
    panel_alt: &'static str,
    border: &'static str,
    grid: &'static str,
    text: &'static str,
    muted: &'static str,
    subtle: &'static str,
    velo: &'static str,
    chrome: &'static str,
    brave: &'static str,
    zen: &'static str,
    positive: &'static str,
}

impl Palette {
    const fn browser_color(self, kind: BrowserKind) -> &'static str {
        match kind {
            BrowserKind::Velo => self.velo,
            BrowserKind::Edge => "#1c99af",
            BrowserKind::WebView2 => "#a17ee8",
            BrowserKind::Chrome => self.chrome,
            BrowserKind::Brave => self.brave,
            BrowserKind::Zen => self.zen,
        }
    }
}

/// Metadata for every generated SVG + `@2x` PNG chart pair.
#[derive(Debug, Clone)]
pub struct GeneratedChartAsset {
    pub slug: String,
    #[allow(dead_code)]
    pub svg_path: PathBuf,
    #[allow(dead_code)]
    pub png_path: PathBuf,
    pub png_dimensions: (u32, u32),
}

type ChartBuilderFn = fn(&BenchmarkReport, ChartTheme) -> String;
type StageExtractorFn = fn(&BrowserBenchmarkResult) -> Option<(f64, f64, f64)>;
type MetricExtractorFn = fn(&BrowserBenchmarkResult) -> Option<f64>;

/// Generates all 6 charts × 2 themes (`dark`, `light`) as both `.svg` and `@2x` `.png`.
pub fn generate_all_charts(
    report: &BenchmarkReport,
    charts_dir: &Path,
) -> Result<Vec<GeneratedChartAsset>, String> {
    std::fs::create_dir_all(charts_dir).map_err(|e| format!("create charts dir failed: {e}"))?;

    let specs: [(&str, ChartBuilderFn); 6] = [
        ("hero-scorecard", render_hero_scorecard),
        ("memory-lifecycle", render_memory_lifecycle),
        ("s4-memory-timeline", render_s4_timeline),
        ("cold-start-and-gpu", render_cold_start_and_gpu),
        ("low-spec-2core", render_low_spec_2core),
        ("adblock-and-footprint", render_adblock_and_footprint),
    ];

    let mut out = Vec::with_capacity(12);
    for (name, builder) in specs {
        for theme in ChartTheme::ALL {
            let slug = format!("{name}-{}", theme.suffix());
            let svg = builder(report, theme);
            let svg_path = charts_dir.join(format!("{slug}.svg"));
            let png_path = charts_dir.join(format!("{slug}.png"));
            std::fs::write(&svg_path, &svg)
                .map_err(|e| format!("write `{}` failed: {e}", svg_path.display()))?;
            let dims = render_svg_to_png(&svg, 2.0, &png_path)?;
            out.push(GeneratedChartAsset {
                slug,
                svg_path,
                png_path,
                png_dimensions: dims,
            });
        }
    }
    Ok(out)
}

fn svg_open(w: u32, h: u32, p: Palette) -> String {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\">\n\
         <rect width=\"{w}\" height=\"{h}\" rx=\"10\" fill=\"{}\" stroke=\"{}\" stroke-width=\"1\"/>\n",
        p.bg, p.border
    )
}

fn svg_header(buf: &mut String, title: &str, subtitle: &str, p: Palette) {
    let _ = writeln!(
        buf,
        "<text x=\"28\" y=\"34\" fill=\"{}\" font-family=\"Segoe UI\" font-size=\"16\" font-weight=\"600\">{}</text>",
        p.text,
        esc(title)
    );
    let _ = writeln!(
        buf,
        "<text x=\"28\" y=\"53\" fill=\"{}\" font-family=\"Segoe UI\" font-size=\"11\">{}</text>",
        p.muted,
        esc(subtitle)
    );
}

fn svg_footer(buf: &mut String, report: &BenchmarkReport, w: u32, h: u32, p: Palette) {
    let y_line = h - 32;
    let _ = writeln!(
        buf,
        "<line x1=\"28\" y1=\"{y_line}\" x2=\"{}\" y2=\"{y_line}\" stroke=\"{}\" stroke-width=\"1\"/>",
        w - 28,
        p.border
    );
    let missing: Vec<&str> = report
        .browsers
        .iter()
        .filter(|b| !b.installed)
        .map(|b| b.display_name.as_str())
        .collect();
    let missing_note = if missing.is_empty() {
        String::new()
    } else {
        format!(" · N/A: {}", missing.join(", "))
    };
    let footer = format!(
        "{} · N={} p50 · {}{missing_note}",
        report.host.short_footer(),
        report.runs_per_scenario,
        report
            .host
            .timestamp_utc
            .chars()
            .take(10)
            .collect::<String>()
    );
    let _ = writeln!(
        buf,
        "<text x=\"28\" y=\"{}\" fill=\"{}\" font-family=\"Consolas\" font-size=\"8.5\">{}</text>",
        h - 13,
        p.subtle,
        esc(&footer)
    );
    buf.push_str("</svg>\n");
}

fn svg_legend(buf: &mut String, report: &BenchmarkReport, x_start: f64, y: f64, p: Palette) {
    let mut x = x_start;
    for b in &report.browsers {
        let col = p.browser_color(b.browser);
        if b.installed {
            let _ = writeln!(
                buf,
                "<rect x=\"{x:.1}\" y=\"{:.1}\" width=\"9\" height=\"9\" rx=\"2\" fill=\"{col}\"/>",
                y - 8.0
            );
            let _ = writeln!(
                buf,
                "<text x=\"{:.1}\" y=\"{y:.1}\" fill=\"{}\" font-family=\"Segoe UI\" font-size=\"10.5\">{}</text>",
                x + 13.0,
                p.text,
                esc(&b.display_name)
            );
            x += (b.display_name.len() as f64) * 6.4 + 28.0;
        } else {
            let _ = writeln!(
                buf,
                "<rect x=\"{x:.1}\" y=\"{:.1}\" width=\"9\" height=\"9\" rx=\"2\" fill=\"none\" stroke=\"{}\" stroke-dasharray=\"2,2\"/>",
                y - 8.0,
                p.subtle
            );
            let label = format!("{} (N/A)", b.display_name);
            let _ = writeln!(
                buf,
                "<text x=\"{:.1}\" y=\"{y:.1}\" fill=\"{}\" font-family=\"Segoe UI\" font-size=\"10\">{}</text>",
                x + 13.0,
                p.subtle,
                esc(&label)
            );
            x += (label.len() as f64) * 5.8 + 26.0;
        }
    }
}

fn find_browser(report: &BenchmarkReport, kind: BrowserKind) -> Option<&BrowserBenchmarkResult> {
    report
        .browsers
        .iter()
        .find(|b| b.browser == kind && b.installed)
}

fn best_competitor_val<F>(report: &BenchmarkReport, f: F) -> Option<(&str, f64)>
where
    F: Fn(&BrowserBenchmarkResult) -> Option<f64>,
{
    report
        .browsers
        .iter()
        .filter(|b| b.browser != BrowserKind::Velo && b.installed)
        .filter_map(|b| f(b).map(|v| (b.display_name.as_str(), v)))
        .min_by(|a, b| a.1.total_cmp(&b.1))
}

// ============================================================================
// Chart 1: Hero Scorecard (800 x 380 -> 1600 x 760 @2x PNG)
// ============================================================================
fn render_hero_scorecard(report: &BenchmarkReport, theme: ChartTheme) -> String {
    let p = theme.palette();
    let (w, h) = (800_u32, 380_u32);
    let mut buf = svg_open(w, h, p);

    svg_header(
        &mut buf,
        "Velo Browser — Technical Benchmark Overview",
        "Measured on real Windows counters (Job Object + Toolhelp32 process tree, median p50 across isolated runs)",
        p,
    );

    let velo = find_browser(report, BrowserKind::Velo);

    let cold_v = velo.and_then(|v| {
        v.s1_cold_start
            .as_ref()
            .filter(|s| s.first_paint_ms.n > 0)
            .map(|s| s.first_paint_ms.p50)
    });
    let cold_c = best_competitor_val(report, |b| {
        b.s1_cold_start
            .as_ref()
            .filter(|s| s.first_paint_ms.n > 0)
            .map(|s| s.first_paint_ms.p50)
    });

    let idle_v = velo.and_then(|v| v.s2_idle.as_ref().map(|s| s.private_ws_mb.p50));
    let idle_c = best_competitor_val(report, |b| b.s2_idle.as_ref().map(|s| s.private_ws_mb.p50));

    let s4_v = velo.and_then(|v| {
        v.s4_fifteen_tabs
            .as_ref()
            .map(|s| s.post_discard_end_private_ws_mb.p50)
    });
    let s4_c = best_competitor_val(report, |b| {
        b.s4_fifteen_tabs
            .as_ref()
            .map(|s| s.post_discard_end_private_ws_mb.p50)
    });

    let gpu_v = velo.and_then(|v| {
        v.s3_five_tabs
            .as_ref()
            .map(|s| s.gpu_dedicated_mb.p50 + s.gpu_shared_mb.p50)
    });
    let gpu_c = best_competitor_val(report, |b| {
        b.s3_five_tabs
            .as_ref()
            .map(|s| s.gpu_dedicated_mb.p50 + s.gpu_shared_mb.p50)
    });

    let bg_v = velo.map_or(0, |v| v.s8_footprint.total_background_items);
    let bg_max_comp = report
        .browsers
        .iter()
        .filter(|b| b.browser != BrowserKind::Velo && b.installed)
        .map(|b| {
            (
                b.display_name.as_str(),
                b.s8_footprint.total_background_items,
            )
        })
        .max_by_key(|(_, n)| *n);

    let cards: [(&str, String, String, bool); 5] = [
        (
            "COLD START PAINT",
            cold_v.map_or_else(|| String::from("N/A"), |v| format!("{v:.0} ms")),
            match (cold_v, cold_c) {
                (Some(v), Some((name, c))) => {
                    format!(
                        "{} vs {name} ({c:.0} ms)",
                        format_delta(delta_percent_vs_competitor(v, c))
                    )
                }
                _ => String::from("Local /coldstart beacon"),
            },
            cold_v.zip(cold_c).is_some_and(|(v, (_, c))| v <= c),
        ),
        (
            "IDLE RAM (PRIVATE WS)",
            idle_v.map_or_else(|| String::from("N/A"), |v| format!("{v:.0} MB")),
            match (idle_v, idle_c) {
                (Some(v), Some((name, c))) => {
                    format!(
                        "{} vs {name} ({c:.0} MB)",
                        format_delta(delta_percent_vs_competitor(v, c))
                    )
                }
                _ => String::from("Single clean tab baseline"),
            },
            idle_v.zip(idle_c).is_some_and(|(v, (_, c))| v <= c),
        ),
        (
            "15-TAB END OF TRACE",
            s4_v.map_or_else(|| String::from("N/A"), |v| format!("{v:.0} MB")),
            match (s4_v, s4_c) {
                (Some(v), Some((name, c))) => {
                    format!(
                        "{} vs {name} ({c:.0} MB)",
                        format_delta(delta_percent_vs_competitor(v, c))
                    )
                }
                _ => String::from("End of trace"),
            },
            s4_v.zip(s4_c).is_some_and(|(v, (_, c))| v <= c),
        ),
        (
            "5-TAB GPU MEMORY",
            gpu_v.map_or_else(|| String::from("N/A"), |v| format!("{v:.0} MB")),
            match (gpu_v, gpu_c) {
                (Some(v), Some((name, c))) if c > 0.5 => {
                    format!(
                        "{} vs {name} ({c:.0} MB)",
                        format_delta(delta_percent_vs_competitor(v, c))
                    )
                }
                _ => String::from("Dedicated + shared GPU"),
            },
            gpu_v.zip(gpu_c).is_some_and(|(v, (_, c))| v <= c),
        ),
        (
            "BACKGROUND SERVICES",
            format!("{bg_v}"),
            match bg_max_comp {
                Some((name, n)) => format!("{name}: {n} closed updater/tasks"),
                None => String::from("Zero updaters or daemons"),
            },
            bg_v == 0,
        ),
    ];

    // Top row: 3 wide cards; Bottom row: 2 wide cards
    let layouts: [(f64, f64, f64, f64); 5] = [
        (28.0, 74.0, 238.0, 120.0),
        (281.0, 74.0, 238.0, 120.0),
        (534.0, 74.0, 238.0, 120.0),
        (28.0, 208.0, 365.0, 122.0),
        (407.0, 208.0, 365.0, 122.0),
    ];

    for (idx, (label, big_val, sub, is_win)) in cards.iter().enumerate() {
        let (x, y, cw, ch) = layouts[idx];
        let _ = writeln!(
            buf,
            "<rect x=\"{x:.0}\" y=\"{y:.0}\" width=\"{cw:.0}\" height=\"{ch:.0}\" rx=\"8\" fill=\"{}\" stroke=\"{}\" stroke-width=\"1\"/>",
            p.panel, p.border
        );
        // Subtle 2px top accent bar on Velo KPI cards
        let _ = writeln!(
            buf,
            "<rect x=\"{:.0}\" y=\"{y:.0}\" width=\"{:.0}\" height=\"2.5\" rx=\"1\" fill=\"{}\"/>",
            x + 1.0,
            cw - 2.0,
            p.velo
        );
        let _ = writeln!(
            buf,
            "<text x=\"{:.0}\" y=\"{:.0}\" fill=\"{}\" font-family=\"Consolas\" font-size=\"10\" font-weight=\"600\">{}</text>",
            x + 16.0,
            y + 26.0,
            p.muted,
            esc(label)
        );
        let _ = writeln!(
            buf,
            "<text x=\"{:.0}\" y=\"{:.0}\" fill=\"{}\" font-family=\"Consolas\" font-size=\"28\" font-weight=\"700\">{}</text>",
            x + 16.0,
            y + 68.0,
            p.text,
            esc(big_val)
        );
        let badge_col = if *is_win { p.positive } else { p.muted };
        let _ = writeln!(
            buf,
            "<text x=\"{:.0}\" y=\"{:.0}\" fill=\"{badge_col}\" font-family=\"Segoe UI\" font-size=\"11\">{}</text>",
            x + 16.0,
            y + 98.0,
            esc(sub)
        );
    }

    svg_footer(&mut buf, report, w, h, p);
    buf
}

// ============================================================================
// Chart 2: Memory Lifecycle Grouped Bar Chart (800 x 460 -> 1600 x 920 @2x PNG)
// ============================================================================
fn render_memory_lifecycle(report: &BenchmarkReport, theme: ChartTheme) -> String {
    let p = theme.palette();
    let (w, h) = (800_u32, 460_u32);
    let mut buf = svg_open(w, h, p);

    svg_header(
        &mut buf,
        "Memory Lifecycle — Private Working Set (MB, Lower is Better)",
        "Summed across full isolated process tree (Browser + Renderer + GPU + Network + Utility) with IQR bars",
        p,
    );
    svg_legend(&mut buf, report, 28.0, 76.0, p);

    let stages: [(&str, StageExtractorFn); 4] = [
        ("Idle Baseline (S2)", |b| {
            b.s2_idle
                .as_ref()
                .map(|s| (s.private_ws_mb.p50, s.private_ws_mb.iqr, s.commit_mb.p50))
        }),
        ("5-Tab Heavy Load (S3)", |b| {
            b.s3_five_tabs
                .as_ref()
                .map(|s| (s.private_ws_mb.p50, s.private_ws_mb.iqr, s.commit_mb.p50))
        }),
        ("15-Tab Peak t=20s (S4)", |b| {
            b.s4_fifteen_tabs.as_ref().map(|s| {
                (
                    s.peak_t20_private_ws_mb.p50,
                    s.peak_t20_private_ws_mb.iqr,
                    s.peak_t20_commit_mb.p50,
                )
            })
        }),
        ("15-Tab End (S4)", |b| {
            b.s4_fifteen_tabs.as_ref().map(|s| {
                (
                    s.post_discard_end_private_ws_mb.p50,
                    s.post_discard_end_private_ws_mb.iqr,
                    s.post_discard_end_commit_mb.p50,
                )
            })
        }),
    ];

    let max_val = stages
        .iter()
        .flat_map(|(_, f)| report.browsers.iter().filter(|b| b.installed).filter_map(f))
        .map(|(v, iqr, _)| v + iqr * 0.5)
        .fold(100.0_f64, f64::max);
    let scale_max = nice_ceil(max_val * 1.15);

    let chart_left = 175.0_f64;
    let chart_right = 670.0_f64;
    let chart_w = chart_right - chart_left;

    // Vertical gridlines
    for step in 0..=4 {
        let frac = f64::from(step) / 4.0;
        let gx = chart_left + chart_w * frac;
        let _ = writeln!(
            buf,
            "<line x1=\"{gx:.1}\" y1=\"92\" x2=\"{gx:.1}\" y2=\"404\" stroke=\"{}\" stroke-width=\"1\"/>",
            p.grid
        );
        let tick = scale_max * frac;
        let _ = writeln!(
            buf,
            "<text x=\"{gx:.1}\" y=\"418\" text-anchor=\"middle\" fill=\"{}\" font-family=\"Consolas\" font-size=\"9.5\">{tick:.0} MB</text>",
            p.subtle
        );
    }

    let group_h = 76.0_f64;
    let bar_h = 9.0_f64;
    let bar_gap = 2.0_f64;

    for (s_idx, (stage_label, extractor)) in stages.iter().enumerate() {
        let gy = 98.0 + (s_idx as f64) * group_h;
        let _ = writeln!(
            buf,
            "<text x=\"28\" y=\"{:.1}\" fill=\"{}\" font-family=\"Segoe UI\" font-size=\"11.5\" font-weight=\"600\">{}</text>",
            gy + 32.0,
            p.text,
            esc(stage_label)
        );
        if s_idx > 0 {
            let _ = writeln!(
                buf,
                "<line x1=\"28\" y1=\"{:.1}\" x2=\"772\" y2=\"{:.1}\" stroke=\"{}\" stroke-width=\"1\"/>",
                gy - 6.0,
                gy - 6.0,
                p.grid
            );
        }

        for (b_idx, b) in report.browsers.iter().enumerate() {
            let by = gy + (b_idx as f64) * (bar_h + bar_gap);
            if !b.installed {
                let _ = writeln!(
                    buf,
                    "<rect x=\"{chart_left:.1}\" y=\"{by:.1}\" width=\"176\" height=\"{bar_h:.1}\" rx=\"3\" fill=\"none\" stroke=\"{}\" stroke-dasharray=\"3,2\"/>",
                    p.border
                );
                let _ = writeln!(
                    buf,
                    "<text x=\"{:.1}\" y=\"{:.1}\" fill=\"{}\" font-family=\"Consolas\" font-size=\"8.8\">{} — N/A (not installed)</text>",
                    chart_left + 7.0,
                    by + 9.5,
                    p.subtle,
                    esc(b.browser.slug())
                );
                continue;
            }
            if let Some((val, iqr, commit)) = extractor(b) {
                let bw = ((val / scale_max) * chart_w).clamp(2.0, chart_w);
                let col = p.browser_color(b.browser);
                let _ = writeln!(
                    buf,
                    "<rect x=\"{chart_left:.1}\" y=\"{by:.1}\" width=\"{bw:.1}\" height=\"{bar_h:.1}\" rx=\"3\" fill=\"{col}\"/>"
                );
                // IQR whisker if non-trivial
                if iqr > 1.0 {
                    let half = (iqr * 0.5 / scale_max) * chart_w;
                    let x1 = (chart_left + bw - half).max(chart_left);
                    let x2 = (chart_left + bw + half).min(chart_right);
                    let cy = by + bar_h * 0.5;
                    let _ = writeln!(
                        buf,
                        "<line x1=\"{x1:.1}\" y1=\"{cy:.1}\" x2=\"{x2:.1}\" y2=\"{cy:.1}\" stroke=\"{}\" stroke-width=\"1.2\"/>",
                        p.text
                    );
                }
                let lbl = format!("{val:.0} MB (commit {commit:.0})");
                let _ = writeln!(
                    buf,
                    "<text x=\"{:.1}\" y=\"{:.1}\" fill=\"{}\" font-family=\"Consolas\" font-size=\"9.5\">{}</text>",
                    chart_left + bw + 6.0,
                    by + 10.0,
                    if b.browser == BrowserKind::Velo {
                        p.text
                    } else {
                        p.muted
                    },
                    esc(&lbl)
                );
            }
        }
    }

    svg_footer(&mut buf, report, w, h, p);
    buf
}

// ============================================================================
// Chart 3: S4 15-Tab Memory Timeline (800 x 450 -> 1600 x 900 @2x PNG)
// ============================================================================
fn render_s4_timeline(report: &BenchmarkReport, theme: ChartTheme) -> String {
    let p = theme.palette();
    let (w, h) = (800_u32, 450_u32);
    let mut buf = svg_open(w, h, p);

    svg_header(
        &mut buf,
        "S4 — 15-Tab Memory Timeline & Automatic Reclamation Curve",
        "Private working set sampled once per second across 15 local fixture tabs",
        p,
    );
    svg_legend(&mut buf, report, 28.0, 76.0, p);

    let left = 72.0_f64;
    let right = 768.0_f64;
    let top = 96.0_f64;
    let bottom = 382.0_f64;
    let cw = right - left;
    let ch = bottom - top;

    let max_sec = report
        .browsers
        .iter()
        .filter_map(|b| b.s4_fifteen_tabs.as_ref().map(|s| s.duration_secs))
        .max()
        .unwrap_or(190)
        .max(30) as f64;
    let max_mb = report
        .browsers
        .iter()
        .filter_map(|b| b.s4_fifteen_tabs.as_ref())
        .flat_map(|s| s.timeseries.iter().map(|pt| pt.private_ws_mb))
        .fold(200.0_f64, f64::max);
    let y_max = nice_ceil(max_mb * 1.15);

    // Horizontal gridlines
    for step in 0..=4 {
        let frac = f64::from(step) / 4.0;
        let gy = bottom - ch * frac;
        let val = y_max * frac;
        let _ = writeln!(
            buf,
            "<line x1=\"{left:.1}\" y1=\"{gy:.1}\" x2=\"{right:.1}\" y2=\"{gy:.1}\" stroke=\"{}\" stroke-width=\"1\"/>",
            p.grid
        );
        let _ = writeln!(
            buf,
            "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"end\" fill=\"{}\" font-family=\"Consolas\" font-size=\"9.5\">{val:.0} MB</text>",
            left - 8.0,
            gy + 3.0,
            p.subtle
        );
    }

    // Milestone vertical markers
    for (sec, label) in [(20.0, "t=20s"), (75.0, "t=75s"), (180.0, "t=180s")] {
        if sec <= max_sec {
            let mx = left + (sec / max_sec) * cw;
            let _ = writeln!(
                buf,
                "<line x1=\"{mx:.1}\" y1=\"{top:.1}\" x2=\"{mx:.1}\" y2=\"{bottom:.1}\" stroke=\"{}\" stroke-width=\"1\" stroke-dasharray=\"4,3\"/>",
                p.border
            );
            let _ = writeln!(
                buf,
                "<text x=\"{:.1}\" y=\"{:.1}\" fill=\"{}\" font-family=\"Consolas\" font-size=\"9\">{label}</text>",
                (mx + 4.0).min(right - 95.0),
                top + 12.0,
                p.muted
            );
        }
    }

    // Draw competitors first, Velo on top
    let mut ordered: Vec<&BrowserBenchmarkResult> = report
        .browsers
        .iter()
        .filter(|b| b.installed && b.s4_fifteen_tabs.is_some())
        .collect();
    ordered.sort_by_key(|b| usize::from(b.browser == BrowserKind::Velo));

    for b in ordered {
        let Some(s4) = &b.s4_fifteen_tabs else {
            continue;
        };
        if s4.timeseries.is_empty() {
            continue;
        }
        let col = p.browser_color(b.browser);
        let stroke_w = if b.browser == BrowserKind::Velo {
            2.4
        } else {
            1.6
        };
        let mut pts = String::new();
        for pt in &s4.timeseries {
            let x = left + ((pt.sec as f64) / max_sec).clamp(0.0, 1.0) * cw;
            let y = bottom - (pt.private_ws_mb / y_max).clamp(0.0, 1.0) * ch;
            let _ = write!(pts, "{x:.1},{y:.1} ");
        }
        if b.browser == BrowserKind::Velo
            && let (Some(first), Some(last)) = (s4.timeseries.first(), s4.timeseries.last())
        {
            let fx = left + ((first.sec as f64) / max_sec).clamp(0.0, 1.0) * cw;
            let lx = left + ((last.sec as f64) / max_sec).clamp(0.0, 1.0) * cw;
            let _ = writeln!(
                buf,
                "<polygon points=\"{fx:.1},{bottom:.1} {pts}{lx:.1},{bottom:.1}\" fill=\"{col}\" fill-opacity=\"0.12\"/>"
            );
        }
        let _ = writeln!(
            buf,
            "<polyline fill=\"none\" stroke=\"{col}\" stroke-width=\"{stroke_w}\" points=\"{pts}\"/>"
        );
        if let Some(last) = s4.timeseries.last() {
            let lx = left + ((last.sec as f64) / max_sec).clamp(0.0, 1.0) * cw;
            let ly = bottom - (last.private_ws_mb / y_max).clamp(0.0, 1.0) * ch;
            let _ = writeln!(
                buf,
                "<circle cx=\"{lx:.1}\" cy=\"{ly:.1}\" r=\"3.2\" fill=\"{col}\"/>"
            );
            let _ = writeln!(
                buf,
                "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"end\" fill=\"{}\" font-family=\"Consolas\" font-size=\"9.5\">{} {:.0} MB</text>",
                lx - 6.0,
                (ly - 6.0).max(top + 24.0),
                if b.browser == BrowserKind::Velo {
                    p.text
                } else {
                    p.muted
                },
                esc(b.browser.slug()),
                last.private_ws_mb
            );
        }
    }

    // X-axis labels
    for step in 0..=4 {
        let frac = f64::from(step) / 4.0;
        let sec = (max_sec * frac).round() as u64;
        let x = left + cw * frac;
        let _ = writeln!(
            buf,
            "<text x=\"{x:.1}\" y=\"{:.1}\" text-anchor=\"middle\" fill=\"{}\" font-family=\"Consolas\" font-size=\"9.5\">{sec}s</text>",
            bottom + 16.0,
            p.subtle
        );
    }

    svg_footer(&mut buf, report, w, h, p);
    buf
}

// ============================================================================
// Chart 4: Cold Start & GPU VRAM Side-by-Side (dynamic height)
// ============================================================================
fn render_cold_start_and_gpu(report: &BenchmarkReport, theme: ChartTheme) -> String {
    let p = theme.palette();
    let (w, h) = (800_u32, 180 + 63 * report.browsers.len().max(4) as u32);
    let mut buf = svg_open(w, h, p);

    svg_header(
        &mut buf,
        "Cold Start Latency & GPU/VRAM Architecture",
        "Left: CreateProcessW -> HWND -> First Paint -> Full Load (ms) · Right: 5-Tab Dedicated + Shared GPU Memory (MB)",
        p,
    );

    // Two panels
    let _ = writeln!(
        buf,
        "<rect x=\"28\" y=\"72\" width=\"364\" height=\"304\" rx=\"8\" fill=\"{}\" stroke=\"{}\" stroke-width=\"1\"/>",
        p.panel, p.border
    );
    let _ = writeln!(
        buf,
        "<rect x=\"408\" y=\"72\" width=\"364\" height=\"304\" rx=\"8\" fill=\"{}\" stroke=\"{}\" stroke-width=\"1\"/>",
        p.panel, p.border
    );
    let _ = writeln!(
        buf,
        "<text x=\"44\" y=\"96\" fill=\"{}\" font-family=\"Segoe UI\" font-size=\"12.5\" font-weight=\"600\">S1 — Cold Start Phases (ms)</text>",
        p.text
    );
    let _ = writeln!(
        buf,
        "<text x=\"424\" y=\"96\" fill=\"{}\" font-family=\"Segoe UI\" font-size=\"12.5\" font-weight=\"600\">S3 — GPU / VRAM Usage (MB)</text>",
        p.text
    );

    // Left panel: Cold start stacked bars
    let max_ms = report
        .browsers
        .iter()
        .filter_map(|b| {
            b.s1_cold_start
                .as_ref()
                .map(|s| s.full_load_ms.p50.max(s.first_paint_ms.p50))
        })
        .fold(200.0_f64, f64::max);
    let ms_scale = nice_ceil(max_ms * 1.18);

    for (idx, b) in report.browsers.iter().enumerate() {
        let y = 122.0 + (idx as f64) * 63.0;
        let _ = writeln!(
            buf,
            "<text x=\"44\" y=\"{:.1}\" fill=\"{}\" font-family=\"Segoe UI\" font-size=\"11\" font-weight=\"600\">{}</text>",
            y + 12.0,
            p.text,
            esc(&b.display_name)
        );
        if !b.installed {
            let _ = writeln!(
                buf,
                "<rect x=\"44\" y=\"{:.1}\" width=\"180\" height=\"18\" rx=\"3\" fill=\"none\" stroke=\"{}\" stroke-dasharray=\"3,2\"/>",
                y + 19.0,
                p.border
            );
            let _ = writeln!(
                buf,
                "<text x=\"52\" y=\"{:.1}\" fill=\"{}\" font-family=\"Consolas\" font-size=\"9.5\">N/A (not installed on host)</text>",
                y + 31.5,
                p.subtle
            );
            continue;
        }
        if let Some(s1) = &b.s1_cold_start {
            if s1.first_paint_ms.is_empty() || s1.full_load_ms.is_empty() {
                let _ = writeln!(
                    buf,
                    r#"<text x="44" y="{}" fill="{}" font-size="11">Incomplete beacon data</text>"#,
                    y + 30.0,
                    p.subtle
                );
                continue;
            }
            let max_w = 240.0_f64;
            let hwnd_w = ((s1.first_hwnd_ms.p50 / ms_scale) * max_w).clamp(2.0, max_w);
            let fp_total = s1.first_paint_ms.p50.max(s1.first_hwnd_ms.p50);
            let fp_w = ((fp_total / ms_scale) * max_w).clamp(hwnd_w, max_w);
            let ld_total = s1.full_load_ms.p50.max(fp_total);
            let ld_w = ((ld_total / ms_scale) * max_w).clamp(fp_w, max_w);

            let col = p.browser_color(b.browser);
            // Full load outer bar (soft), first paint mid bar, HWND inner solid bar
            let _ = writeln!(
                buf,
                "<rect x=\"44\" y=\"{:.1}\" width=\"{ld_w:.1}\" height=\"18\" rx=\"3\" fill=\"{col}\" fill-opacity=\"0.35\"/>",
                y + 19.0
            );
            let _ = writeln!(
                buf,
                "<rect x=\"44\" y=\"{:.1}\" width=\"{fp_w:.1}\" height=\"18\" rx=\"3\" fill=\"{col}\" fill-opacity=\"0.72\"/>",
                y + 19.0
            );
            let _ = writeln!(
                buf,
                "<rect x=\"44\" y=\"{:.1}\" width=\"{hwnd_w:.1}\" height=\"18\" rx=\"3\" fill=\"{col}\"/>",
                y + 19.0
            );
            let lbl = format!("{:.0} ms", s1.first_paint_ms.p50);
            let _ = writeln!(
                buf,
                "<text x=\"{:.1}\" y=\"{:.1}\" fill=\"{}\" font-family=\"Consolas\" font-size=\"10\">{lbl}</text>",
                44.0 + ld_w + 8.0,
                y + 32.0,
                p.text
            );
            let sub = format!(
                "HWND {:.0}ms · Paint {:.0}ms · Load {:.0}ms",
                s1.first_hwnd_ms.p50, s1.first_paint_ms.p50, s1.full_load_ms.p50
            );
            let _ = writeln!(
                buf,
                "<text x=\"44\" y=\"{:.1}\" fill=\"{}\" font-family=\"Consolas\" font-size=\"8.5\">{sub}</text>",
                y + 49.0,
                p.subtle
            );
        }
    }

    // Right panel: GPU Dedicated + Shared Memory (MB)
    let max_gpu = report
        .browsers
        .iter()
        .filter_map(|b| {
            b.s3_five_tabs
                .as_ref()
                .map(|s| s.gpu_dedicated_mb.p50 + s.gpu_shared_mb.p50)
        })
        .fold(50.0_f64, f64::max);
    let gpu_scale = nice_ceil(max_gpu * 1.2);

    for (idx, b) in report.browsers.iter().enumerate() {
        let y = 122.0 + (idx as f64) * 63.0;
        let _ = writeln!(
            buf,
            "<text x=\"424\" y=\"{:.1}\" fill=\"{}\" font-family=\"Segoe UI\" font-size=\"11\" font-weight=\"600\">{}</text>",
            y + 12.0,
            p.text,
            esc(&b.display_name)
        );
        if !b.installed {
            let _ = writeln!(
                buf,
                "<rect x=\"424\" y=\"{:.1}\" width=\"180\" height=\"18\" rx=\"3\" fill=\"none\" stroke=\"{}\" stroke-dasharray=\"3,2\"/>",
                y + 19.0,
                p.border
            );
            let _ = writeln!(
                buf,
                "<text x=\"432\" y=\"{:.1}\" fill=\"{}\" font-family=\"Consolas\" font-size=\"9.5\">N/A (not installed on host)</text>",
                y + 31.5,
                p.subtle
            );
            continue;
        }
        if let Some(s3) = &b.s3_five_tabs {
            let ded = s3.gpu_dedicated_mb.p50;
            let sh = s3.gpu_shared_mb.p50;
            let total = ded + sh;
            let max_w = 240.0_f64;
            let ded_w = ((ded / gpu_scale) * max_w).clamp(0.0, max_w);
            let tot_w =
                ((total / gpu_scale) * max_w).clamp(if total > 0.1 { 3.0 } else { 0.0 }, max_w);
            let col = p.browser_color(b.browser);

            let _ = writeln!(
                buf,
                "<rect x=\"424\" y=\"{:.1}\" width=\"{tot_w:.1}\" height=\"18\" rx=\"3\" fill=\"{col}\" fill-opacity=\"0.42\"/>",
                y + 19.0
            );
            if ded_w > 0.5 {
                let _ = writeln!(
                    buf,
                    "<rect x=\"424\" y=\"{:.1}\" width=\"{ded_w:.1}\" height=\"18\" rx=\"3\" fill=\"{col}\"/>",
                    y + 19.0
                );
            }
            let lbl = format!("{total:.0} MB");
            let _ = writeln!(
                buf,
                "<text x=\"{:.1}\" y=\"{:.1}\" fill=\"{}\" font-family=\"Consolas\" font-size=\"10\">{lbl}</text>",
                424.0 + tot_w + 8.0,
                y + 32.0,
                p.text
            );
            let sub = format!("Dedicated {ded:.1} MB · Shared {sh:.1} MB");
            let _ = writeln!(
                buf,
                "<text x=\"424\" y=\"{:.1}\" fill=\"{}\" font-family=\"Consolas\" font-size=\"8.5\">{sub}</text>",
                y + 49.0,
                p.subtle
            );
        }
    }

    svg_footer(&mut buf, report, w, h, p);
    buf
}

// ============================================================================
// Chart 5: Low-Spec 2-Core Simulation S7 (dynamic height)
// ============================================================================
fn render_low_spec_2core(report: &BenchmarkReport, theme: ChartTheme) -> String {
    let p = theme.palette();
    let (w, h) = (800_u32, 180 + 63 * report.browsers.len().max(4) as u32);
    let mut buf = svg_open(w, h, p);

    svg_header(
        &mut buf,
        "S7 — Constrained 2-Core CPU Simulation (Affinity Mask 0x03)",
        "Entire browser process tree pinned to 2 logical cores: Cold Start First Paint, 5-Tab CPU %, and 15-Tab Commit RAM",
        p,
    );
    svg_legend(&mut buf, report, 28.0, 76.0, p);

    let has_s7 = report
        .browsers
        .iter()
        .any(|b| b.s7_low_spec_2core.is_some());
    if !has_s7 {
        let _ = writeln!(
            buf,
            "<rect x=\"28\" y=\"104\" width=\"744\" height=\"256\" rx=\"8\" fill=\"{}\" stroke=\"{}\" stroke-dasharray=\"5,4\"/>",
            p.panel, p.border
        );
        let _ = writeln!(
            buf,
            "<text x=\"400\" y=\"222\" text-anchor=\"middle\" fill=\"{}\" font-family=\"Segoe UI\" font-size=\"14\" font-weight=\"600\">2-Core Affinity Benchmark (S7) Not Run in This Pass</text>",
            p.text
        );
        let _ = writeln!(
            buf,
            "<text x=\"400\" y=\"246\" text-anchor=\"middle\" fill=\"{}\" font-family=\"Consolas\" font-size=\"11\">Run: pwsh -File scripts/benchmark.ps1 -Runs 5 -SimulateLowSpec</text>",
            p.muted
        );
        svg_footer(&mut buf, report, w, h, p);
        return buf;
    }

    let metrics: [(&str, &str, MetricExtractorFn); 3] = [
        ("Cold Start (ms)", "ms", |b| {
            b.s7_low_spec_2core
                .as_ref()
                .map(|s| s.cold_start_first_paint_ms.p50)
        }),
        ("5-Tab CPU Load (%)", "%", |b| {
            b.s7_low_spec_2core.as_ref().map(|s| s.five_tab_cpu_pct.p50)
        }),
        ("15-Tab Commit RAM (MB)", "MB", |b| {
            b.s7_low_spec_2core
                .as_ref()
                .map(|s| s.fifteen_tab_commit_mb.p50)
        }),
    ];

    for (m_idx, (title, unit, extractor)) in metrics.iter().enumerate() {
        let px = 28.0 + (m_idx as f64) * 252.0;
        let _ = writeln!(
            buf,
            "<rect x=\"{px:.0}\" y=\"96\" width=\"240\" height=\"280\" rx=\"8\" fill=\"{}\" stroke=\"{}\" stroke-width=\"1\"/>",
            p.panel, p.border
        );
        let _ = writeln!(
            buf,
            "<text x=\"{:.0}\" y=\"120\" fill=\"{}\" font-family=\"Segoe UI\" font-size=\"12\" font-weight=\"600\">{title}</text>",
            px + 14.0,
            p.text
        );

        let max_v = report
            .browsers
            .iter()
            .filter(|b| b.installed)
            .filter_map(extractor)
            .fold(10.0_f64, f64::max);
        let scale = nice_ceil(max_v * 1.18);

        for (b_idx, b) in report.browsers.iter().enumerate() {
            let y = 146.0 + (b_idx as f64) * 37.0;
            let _ = writeln!(
                buf,
                "<text x=\"{:.0}\" y=\"{:.0}\" fill=\"{}\" font-family=\"Segoe UI\" font-size=\"10.5\">{}</text>",
                px + 14.0,
                y,
                p.muted,
                esc(&b.display_name)
            );
            if !b.installed {
                let _ = writeln!(
                    buf,
                    "<text x=\"{:.0}\" y=\"{:.0}\" fill=\"{}\" font-family=\"Consolas\" font-size=\"9.5\">N/A (not installed)</text>",
                    px + 14.0,
                    y + 18.0,
                    p.subtle
                );
                continue;
            }
            if let Some(val) = extractor(b) {
                let bw = ((val / scale) * 146.0).clamp(3.0, 146.0);
                let col = p.browser_color(b.browser);
                let _ = writeln!(
                    buf,
                    "<rect x=\"{:.0}\" y=\"{:.0}\" width=\"{bw:.1}\" height=\"16\" rx=\"3\" fill=\"{col}\"/>",
                    px + 14.0,
                    y + 7.0
                );
                let _ = writeln!(
                    buf,
                    "<text x=\"{:.1}\" y=\"{:.0}\" fill=\"{}\" font-family=\"Consolas\" font-size=\"9.5\">{val:.0} {unit}</text>",
                    px + 14.0 + bw + 6.0,
                    y + 19.0,
                    p.text
                );
            }
        }
    }

    svg_footer(&mut buf, report, w, h, p);
    buf
}

// ============================================================================
// Chart 6: Adblock & Disk/Background Footprint (dynamic height)
// ============================================================================
fn render_adblock_and_footprint(report: &BenchmarkReport, theme: ChartTheme) -> String {
    let p = theme.palette();
    let (w, h) = (800_u32, 180 + 63 * report.browsers.len().max(4) as u32);
    let mut buf = svg_open(w, h, p);

    svg_header(
        &mut buf,
        "S5 Adblock Efficiency & S8 Disk / Background Footprint",
        "Left: Local /fixtures/ad-heavy blocked requests (%) & saved payload KB · Right: Installed Disk MB & Closed Background Daemons",
        p,
    );

    let _ = writeln!(
        buf,
        "<rect x=\"28\" y=\"72\" width=\"364\" height=\"304\" rx=\"8\" fill=\"{}\" stroke=\"{}\" stroke-width=\"1\"/>",
        p.panel, p.border
    );
    let _ = writeln!(
        buf,
        "<rect x=\"408\" y=\"72\" width=\"364\" height=\"304\" rx=\"8\" fill=\"{}\" stroke=\"{}\" stroke-width=\"1\"/>",
        p.panel, p.border
    );
    let _ = writeln!(
        buf,
        "<text x=\"44\" y=\"96\" fill=\"{}\" font-family=\"Segoe UI\" font-size=\"12.5\" font-weight=\"600\">S5 — Built-In Adblock Shield (% Blocked)</text>",
        p.text
    );
    let _ = writeln!(
        buf,
        "<text x=\"424\" y=\"96\" fill=\"{}\" font-family=\"Segoe UI\" font-size=\"12.5\" font-weight=\"600\">S8 — Installed Footprint &amp; Closed Daemons</text>",
        p.text
    );

    for (idx, b) in report.browsers.iter().enumerate() {
        let y = 122.0 + (idx as f64) * 63.0;
        let _ = writeln!(
            buf,
            "<text x=\"44\" y=\"{:.1}\" fill=\"{}\" font-family=\"Segoe UI\" font-size=\"11\" font-weight=\"600\">{}</text>",
            y + 12.0,
            p.text,
            esc(&b.display_name)
        );
        if !b.installed {
            let _ = writeln!(
                buf,
                "<rect x=\"44\" y=\"{:.1}\" width=\"180\" height=\"18\" rx=\"3\" fill=\"none\" stroke=\"{}\" stroke-dasharray=\"3,2\"/>",
                y + 19.0,
                p.border
            );
            let _ = writeln!(
                buf,
                "<text x=\"52\" y=\"{:.1}\" fill=\"{}\" font-family=\"Consolas\" font-size=\"9.5\">N/A (not installed on host)</text>",
                y + 31.5,
                p.subtle
            );
        } else if b.s5_adblock.is_none() {
            let _ = writeln!(
                buf,
                r#"<text x="44" y="{}" fill="{}" font-size="11">N/A (no beacon)</text>"#,
                y + 30.0,
                p.subtle
            );
        } else if let Some(s5) = &b.s5_adblock {
            let pct = s5.blocked_percent.clamp(0.0, 100.0);
            let max_w = 240.0_f64;
            let bw = (pct / 100.0) * max_w;
            let col = p.browser_color(b.browser);
            let _ = writeln!(
                buf,
                "<rect x=\"44\" y=\"{:.1}\" width=\"{max_w:.1}\" height=\"18\" rx=\"3\" fill=\"{}\"/>",
                y + 19.0,
                p.panel_alt
            );
            if bw > 0.5 {
                let _ = writeln!(
                    buf,
                    "<rect x=\"44\" y=\"{:.1}\" width=\"{bw:.1}\" height=\"18\" rx=\"3\" fill=\"{col}\"/>",
                    y + 19.0
                );
            }
            let _ = writeln!(
                buf,
                "<text x=\"{:.1}\" y=\"{:.1}\" fill=\"{}\" font-family=\"Consolas\" font-size=\"10\">{pct:.1}%</text>",
                44.0 + max_w + 8.0,
                y + 32.0,
                p.text
            );
            let sub = format!(
                "{:.0}/{} blocked · {:.0} KB saved · Load {:.0} ms",
                s5.blocked_requests.p50, s5.total_ad_requests, s5.saved_kb.p50, s5.load_ms.p50
            );
            let _ = writeln!(
                buf,
                "<text x=\"44\" y=\"{:.1}\" fill=\"{}\" font-family=\"Consolas\" font-size=\"8.5\">{sub}</text>",
                y + 49.0,
                p.subtle
            );
        }
    }

    // Right panel: Installed Disk MB + Closed Background Services/Tasks
    let max_disk = report
        .browsers
        .iter()
        .filter_map(|b| b.s8_footprint.installed_disk_mb)
        .fold(100.0_f64, f64::max);
    let disk_scale = nice_ceil(max_disk * 1.18);

    for (idx, b) in report.browsers.iter().enumerate() {
        let y = 122.0 + (idx as f64) * 63.0;
        let _ = writeln!(
            buf,
            "<text x=\"424\" y=\"{:.1}\" fill=\"{}\" font-family=\"Segoe UI\" font-size=\"11\" font-weight=\"600\">{}</text>",
            y + 12.0,
            p.text,
            esc(&b.display_name)
        );
        if !b.installed {
            let _ = writeln!(
                buf,
                "<rect x=\"424\" y=\"{:.1}\" width=\"180\" height=\"18\" rx=\"3\" fill=\"none\" stroke=\"{}\" stroke-dasharray=\"3,2\"/>",
                y + 19.0,
                p.border
            );
            let _ = writeln!(
                buf,
                "<text x=\"432\" y=\"{:.1}\" fill=\"{}\" font-family=\"Consolas\" font-size=\"9.5\">N/A (not installed on host)</text>",
                y + 31.5,
                p.subtle
            );
            continue;
        }
        let Some(disk_mb) = b.s8_footprint.installed_disk_mb else {
            let _ = writeln!(
                buf,
                r#"<text x="424" y="{}" fill="{}" font-size="11">N/A</text>"#,
                y + 30.0,
                p.subtle
            );
            continue;
        };
        let bw = ((disk_mb / disk_scale) * 235.0).clamp(3.0, 235.0);
        let col = p.browser_color(b.browser);
        let _ = writeln!(
            buf,
            "<rect x=\"424\" y=\"{:.1}\" width=\"{bw:.1}\" height=\"18\" rx=\"3\" fill=\"{col}\"/>",
            y + 19.0
        );
        let _ = writeln!(
            buf,
            "<text x=\"{:.1}\" y=\"{:.1}\" fill=\"{}\" font-family=\"Consolas\" font-size=\"10\">{disk_mb:.1} MB</text>",
            424.0 + bw + 8.0,
            y + 32.0,
            p.text
        );
        let bg_total = b.s8_footprint.total_background_items;
        let bg_col = if bg_total == 0 { p.positive } else { p.subtle };
        let sub = format!(
            "Closed background services/tasks: {bg_total} ({} svc, {} tasks)",
            b.s8_footprint.background_services.len(),
            b.s8_footprint.scheduled_tasks.len()
        );
        let _ = writeln!(
            buf,
            "<text x=\"424\" y=\"{:.1}\" fill=\"{bg_col}\" font-family=\"Consolas\" font-size=\"8.5\">{sub}</text>",
            y + 49.0
        );
    }

    svg_footer(&mut buf, report, w, h, p);
    buf
}

fn nice_ceil(v: f64) -> f64 {
    if v <= 10.0 {
        return 10.0;
    }
    let exp = 10.0_f64.powf(v.log10().floor());
    let norm = v / exp;
    let nice = if norm <= 1.5 {
        1.5
    } else if norm <= 2.0 {
        2.0
    } else if norm <= 3.0 {
        3.0
    } else if norm <= 5.0 {
        5.0
    } else if norm <= 7.5 {
        7.5
    } else {
        10.0
    };
    nice * exp
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
