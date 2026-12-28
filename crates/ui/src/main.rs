//! Velo — Windows 10/11 Native Rust Web Browser (Zen Browser-inspired vertical UI).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod anim;
mod app;
mod classic_bar;
mod downloads;
mod icons;
mod menu;
mod native;
mod overlays;
mod pages;
mod palette;
mod sidebar;
mod theme;
mod topbar;
mod web;

use app::{BrowserApp, LaunchOptions, set_launch_options, set_single_instance_rx};
use iced::futures::channel::mpsc;
use iced::{Size, window};
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;
use velo_core::{LayoutMode, PerformanceProfile};
use velo_engine::EngineBackendKind;
use velo_storage::{StoragePaths, VeloDatabase};
use velo_win_platform::single_instance::{SingleInstanceOutcome, acquire_or_forward};
use velo_win_platform::system::{
    SystemHardwareProfile, enable_per_monitor_dpi, install_crash_log_panic_hook,
    is_webview2_runtime_installed, show_webview2_missing_dialog,
};

fn parse_launch_options() -> LaunchOptions {
    let mut opts = LaunchOptions::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--portable" => opts.portable = true,
            "--fresh" => opts.fresh = true,
            "--reset-profile" => opts.reset_profile = true,
            "--private" | "--incognito" => opts.in_private = true,
            "--user-data-dir" => {
                if let Some(dir) = args.next()
                    && !dir.is_empty()
                {
                    opts.user_data_dir = Some(PathBuf::from(dir));
                }
            }
            "--minimal-shell" => opts.minimal_shell = true,
            "--engine" => opts.engine = args.next(),
            "--layout" => {
                if let Some(val) = args.next() {
                    opts.layout_override = match val.to_ascii_lowercase().as_str() {
                        "classic" | "chrome" => Some(LayoutMode::ClassicTop),
                        "zen" | "sidebar" => Some(LayoutMode::ZenSidebar),
                        _ => None,
                    };
                }
            }
            other => {
                if let Some(dir) = other.strip_prefix("--user-data-dir=") {
                    if !dir.is_empty() {
                        opts.user_data_dir = Some(PathBuf::from(dir));
                    }
                } else if let Some(engine) = other.strip_prefix("--engine=") {
                    opts.engine = Some(engine.to_owned());
                } else if !other.starts_with('-') {
                    opts.initial_urls.push(other.to_owned());
                }
            }
        }
    }
    opts
}

fn main() -> iced::Result {
    // Before any window or DPI query: bounds are physical pixels everywhere in Velo.
    let dpi_aware = enable_per_monitor_dpi();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    if !dpi_aware {
        tracing::warn!("Per-monitor DPI awareness is unavailable; pages may look blurry");
    }

    let launch_opts = parse_launch_options();

    if launch_opts.minimal_shell {
        if let Err(error) = native::run(&launch_opts) {
            tracing::error!(%error, "minimal shell");
        }
        return Ok(());
    }

    // 1. Only the WebView2 engine cannot start without the Edge WebView2 Runtime.
    if web::selected_engine(&launch_opts) == EngineBackendKind::WebView2DrmFallback
        && !is_webview2_runtime_installed()
    {
        show_webview2_missing_dialog();
        return Ok(());
    }

    // 2. Single-instance enforcement (skipped for InPrivate or isolated `--user-data-dir` launches):
    let _instance_guard = if launch_opts.in_private || launch_opts.user_data_dir.is_some() {
        None
    } else {
        let instance_channel = if cfg!(debug_assertions) {
            "Dev"
        } else if launch_opts.portable {
            "Portable"
        } else {
            "Release"
        };

        let first_url = launch_opts.initial_urls.first().map(String::as_str);
        match acquire_or_forward(instance_channel, first_url) {
            SingleInstanceOutcome::ForwardedToExisting => return Ok(()),
            SingleInstanceOutcome::Primary(guard) => {
                let (tx, rx) = mpsc::unbounded();
                guard.start_listener(move |cmd| {
                    let _ = tx.unbounded_send(cmd);
                });
                set_single_instance_rx(rx);
                Some(guard)
            }
        }
    };

    // 3. Install release crash-log panic hook under isolated profile logs/ directory.
    if let Ok(paths) = StoragePaths::initialize_with_options(launch_opts.portable, false) {
        install_crash_log_panic_hook(paths.logs_dir);
    }

    // 4. Single-GPU Architecture: default to software `tiny-skia` for Auto & Eco profiles so
    // 100% of GPU/VRAM stays dedicated to web content & video playback (0% idle CPU
    // via zero idle redraws + 100% static SVG caching). Users selecting `Standard` (or
    // `ICED_BACKEND=wgpu`) get hardware DX12 Mailbox rendering.
    let hw = SystemHardwareProfile::detect();
    let saved_profile = if launch_opts.user_data_dir.is_some() {
        PerformanceProfile::Auto
    } else {
        StoragePaths::existing_database_file(launch_opts.portable)
            .and_then(|db_path| VeloDatabase::open_read_only(&db_path).ok())
            .and_then(|db| db.load_config().ok().flatten())
            .map_or(PerformanceProfile::Auto, |c| c.performance_profile)
    };
    let use_tiny_skia = !matches!(saved_profile, PerformanceProfile::Standard);
    // SAFETY: Called on main thread at startup before iced/wgpu worker threads are spawned.
    unsafe {
        if std::env::var_os("ICED_BACKEND").is_none() {
            if use_tiny_skia {
                std::env::set_var("ICED_BACKEND", "tiny-skia");
            } else {
                std::env::set_var("ICED_BACKEND", "wgpu");
            }
        }
        if std::env::var_os("WGPU_BACKEND").is_none() {
            std::env::set_var("WGPU_BACKEND", "dx12");
        }
        if !use_tiny_skia && std::env::var_os("ICED_PRESENT_MODE").is_none() {
            // DX12 Mailbox flip-model: tear-free DWM compositing with zero Fifo/latency=1 VSync stalls.
            std::env::set_var("ICED_PRESENT_MODE", "mailbox");
        }
        if hw.is_low_spec && std::env::var_os("WGPU_POWER_PREFERENCE").is_none() {
            std::env::set_var("WGPU_POWER_PREFERENCE", "low-power");
        }
    }

    set_launch_options(launch_opts);

    iced::application(BrowserApp::boot, BrowserApp::update, BrowserApp::view)
        .title(BrowserApp::title)
        .theme(BrowserApp::theme)
        .subscription(BrowserApp::subscription)
        .antialiasing(false)
        .window(window::Settings {
            size: Size::new(1340.0, 840.0),
            min_size: Some(Size::new(760.0, 480.0)),
            decorations: true,
            ..window::Settings::default()
        })
        .run()
}
