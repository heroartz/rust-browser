//! `velo://about` — Minimal technical overview & real-time Windows Working Set breakdown.

use crate::app::Message;
use crate::icons::{self, Icon};
use crate::theme::{
    FONT_MONO, FONT_SANS, GeistPalette, RADIUS, box_style, hairline_style, pill_button_style,
};
use iced::widget::{Space, button, column, container, row, text};
use iced::{Alignment, Element, Length, Padding};
use velo_engine::EngineBackendKind;
use velo_win_platform::memory::MemorySnapshot;

pub fn view(
    palette: GeistPalette,
    memory: MemorySnapshot,
    engine: EngineBackendKind,
    live_webviews: usize,
    total_tabs: usize,
    blocked_count: u64,
    db_path_display: &str,
) -> Element<'_, Message> {
    let rows = column![
        spec_row("Version", env!("CARGO_PKG_VERSION"), palette),
        divider(palette),
        spec_row(
            "Platform",
            "Windows 10/11 (x64 Native Win32 / DWM)",
            palette
        ),
        divider(palette),
        spec_row("UI Chrome", "iced 0.14 · wgpu DirectX 12", palette),
        divider(palette),
        spec_row(
            "Web Engine",
            match engine {
                EngineBackendKind::VeloNative => "velo-web · WebView2 only for DRM sites",
                EngineBackendKind::WebView2DrmFallback => "Edge WebView2",
            },
            palette,
        ),
        divider(palette),
        spec_row(
            "Total RAM (Working Set)",
            &format!("{} MB", memory.total_megabytes()),
            palette,
        ),
        divider(palette),
        spec_row(
            "Chrome Process (velo.exe)",
            &format!("{} MB", memory.browser_megabytes()),
            palette,
        ),
        divider(palette),
        spec_row(
            "WebView2 Process Tree",
            &format!(
                "{} MB ({} procs)",
                memory.engine_megabytes(),
                memory.engine_process_count
            ),
            palette,
        ),
        divider(palette),
        spec_row(
            "Loaded Pages",
            &format!("{live_webviews} / {total_tabs} tabs"),
            palette,
        ),
        divider(palette),
        spec_row(
            "Trackers Blocked (adblock-rust)",
            &format!("{blocked_count} requests"),
            palette,
        ),
        divider(palette),
        spec_row("SQLite WAL Storage", db_path_display, palette),
    ]
    .spacing(0);

    let card = container(rows)
        .width(Length::Fill)
        .style(move |_| box_style(palette.bg_surface, palette.border, 1.0, RADIUS));

    let actions = row![
        button(
            row![
                icons::view(Icon::ArrowLeft, 12.0, palette.text_secondary),
                text("Settings").size(12).font(FONT_SANS),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([7, 14])
        .on_press(Message::NavigateCurrent(String::from("velo://settings")))
        .style(move |_, status| pill_button_style(palette, false, status)),
        button(text("Trim Memory Now").size(12).font(FONT_SANS))
            .padding([7, 14])
            .on_press(Message::TrimMemoryNow)
            .style(move |_, status| pill_button_style(palette, true, status)),
        button(text("Suspend Inactive").size(12).font(FONT_SANS))
            .padding([7, 14])
            .on_press(Message::SuspendInactiveTabs)
            .style(move |_, status| pill_button_style(palette, false, status)),
        button(text("Discard Inactive").size(12).font(FONT_SANS))
            .padding([7, 14])
            .on_press(Message::DiscardInactiveTabs)
            .style(move |_, status| pill_button_style(palette, false, status)),
    ]
    .spacing(8);

    let content = column![
        text("About Velo")
            .size(22)
            .font(FONT_SANS)
            .color(palette.text_primary),
        text("Minimalist, keyboard-first Windows-native web browser.")
            .size(13)
            .font(FONT_SANS)
            .color(palette.text_secondary),
        Space::new().height(Length::Fixed(10.0)),
        card,
        Space::new().height(Length::Fixed(12.0)),
        actions,
    ]
    .spacing(8)
    .width(Length::Fixed(640.0))
    .padding(Padding {
        top: 32.0,
        right: 24.0,
        bottom: 48.0,
        left: 24.0,
    });

    container(content)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Alignment::Center)
        .style(move |_| box_style(palette.bg_base, palette.border, 0.0, 0.0))
        .into()
}

fn spec_row(label: &'static str, value: &str, palette: GeistPalette) -> Element<'static, Message> {
    container(
        row![
            text(label)
                .size(12)
                .font(FONT_SANS)
                .color(palette.text_secondary),
            Space::new().width(Length::Fill),
            text(value.to_owned())
                .size(12)
                .font(FONT_MONO)
                .color(palette.text_primary),
        ]
        .align_y(Alignment::Center),
    )
    .padding([10, 16])
    .into()
}

fn divider(palette: GeistPalette) -> Element<'static, Message> {
    container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
        .style(move |_| hairline_style(palette))
        .into()
}
