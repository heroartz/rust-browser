//! Velo — Windows 10/11 Native Rust Web Browser (Vercel / Geist aesthetic).
//!
//! Optimized Windows-native stack:
//! - DX12 GPU-accelerated `iced` chrome + crisp 1.5px vector SVG icons + zero-RAM Cubic-Out animations
//! - Win32/DWM frameless window with Snap Layouts, `WS_CLIPCHILDREN`, and `SWP_ASYNCWINDOWPOS` resize
//! - Shared-environment lazy `WebView2Pool` + `ICoreWebView2_19` Low-Memory mode + `TrySuspend` + Discard + `EmptyWorkingSet`
//! - `adblock-rust` wired directly into `WebResourceRequested` + bundled SQLite WAL persistence

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod anim;
mod app;
mod downloads;
mod icons;
mod pages;
mod palette;
mod theme;
mod topbar;

use app::BrowserApp;
use iced::{Size, window};
use tracing_subscriber::EnvFilter;

fn main() -> iced::Result {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    // Force DX12 backend on Windows so wgpu never falls back to Vulkan/GL overhead.
    // SAFETY: Called at startup before any worker threads are spawned.
    if std::env::var_os("WGPU_BACKEND").is_none() {
        unsafe {
            std::env::set_var("WGPU_BACKEND", "dx12");
        }
    }

    iced::application(BrowserApp::boot, BrowserApp::update, BrowserApp::view)
        .title(BrowserApp::title)
        .theme(BrowserApp::theme)
        .subscription(BrowserApp::subscription)
        .window(window::Settings {
            size: Size::new(1320.0, 840.0),
            min_size: Some(Size::new(720.0, 460.0)),
            decorations: true,
            ..window::Settings::default()
        })
        .run()
}
