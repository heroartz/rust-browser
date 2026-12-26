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

    // Force DX12 backend, low-latency Mailbox presentation (120+ FPS tear-free on high-refresh
    // monitors), and low-power GPU adapter selection to keep chrome VRAM/RAM minimal.
    // SAFETY: Called at startup before any worker threads are spawned.
    unsafe {
        if std::env::var_os("WGPU_BACKEND").is_none() {
            std::env::set_var("WGPU_BACKEND", "dx12");
        }
        if std::env::var_os("WGPU_POWER_PREFERENCE").is_none() {
            std::env::set_var("WGPU_POWER_PREFERENCE", "low_power");
        }
        if std::env::var_os("ICED_PRESENT_MODE").is_none() {
            std::env::set_var("ICED_PRESENT_MODE", "mailbox");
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
