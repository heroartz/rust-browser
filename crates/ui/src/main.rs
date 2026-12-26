//! Velo — Windows 10/11 Native Rust Web Browser (Zen Browser-inspired vertical UI).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod anim;
mod app;
mod classic_bar;
mod downloads;
mod icons;
mod menu;
mod pages;
mod palette;
mod sidebar;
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

    // Use hardware-accelerated DX12 with native Windows DWM VSync (`AutoVsync`) so
    // iced never starves WebView2 or floods integrated GPUs.
    // SAFETY: Called at startup before any worker threads are spawned.
    unsafe {
        if std::env::var_os("WGPU_BACKEND").is_none() {
            std::env::set_var("WGPU_BACKEND", "dx12");
        }
    }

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
