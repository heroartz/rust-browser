//! Slim 30px Zen frameless top window-drag strip + centered drag pill + Windows 11
//! Snap Layouts controls (`—`, `□`, `×`) + 2px smooth loading progress bar.

use crate::anim::LoadingBarState;
use crate::app::Message;
use crate::icons::{self, Icon};
use crate::theme::{
    FONT_MONO, GeistPalette, box_style, hairline_style, icon_button_style, window_control_style,
};
use iced::widget::{Space, button, column, container, row, text};
use iced::{Alignment, Color, Element, Length, Padding};
use velo_win_platform::frameless::TitlebarMetrics;

/// Ultra-slim top frameless drag & window controls strip height in logical pixels.
pub const TOP_STRIP_HEIGHT: i32 = 30;

/// Outer Zen frame padding around the content viewport in logical pixels.
pub const FRAME_PADDING: i32 = 6;

/// Width of each custom window control button (`—`, `□`, `×`) in logical pixels.
pub const CONTROL_BTN_WIDTH: f32 = 46.0;

/// Widget ID for programmatic focus + select-all (`Ctrl+L`) inside the sidebar omnibox.
pub const ADDRESS_BAR_ID: &str = "velo_address_bar";

/// Ultra-slim bottom-right status bar height (for live Total RAM, App RAM, and FPS badge).
pub const STATUS_BAR_HEIGHT: i32 = 24;

/// Computes `TitlebarMetrics` for the Zen vertical-sidebar + slim top-strip layout.
#[must_use]
pub const fn zen_titlebar_metrics(sidebar_width_logical: i32) -> TitlebarMetrics {
    TitlebarMetrics {
        titlebar_height_logical: TOP_STRIP_HEIGHT,
        viewport_top_logical: TOP_STRIP_HEIGHT + 2,
        sidebar_width_logical,
        frame_padding_logical: FRAME_PADDING,
        resize_border_logical: 6,
        control_button_width_logical: CONTROL_BTN_WIDTH as i32,
        control_button_count: 3,
        interactive_left_width_logical: sidebar_width_logical,
        interactive_right_extra_logical: 0,
        panel_right_inset_logical: 0,
        panel_left_inset_logical: 0,
        status_bar_height_logical: 0,
        fullscreen: false,
    }
}

/// Computes `TitlebarMetrics` for borderless `F11` / HTML5 video fullscreen mode (0 chrome).
#[must_use]
pub const fn fullscreen_titlebar_metrics() -> TitlebarMetrics {
    TitlebarMetrics {
        titlebar_height_logical: 0,
        viewport_top_logical: 0,
        sidebar_width_logical: 0,
        frame_padding_logical: 0,
        resize_border_logical: 0,
        control_button_width_logical: 0,
        control_button_count: 0,
        interactive_left_width_logical: 0,
        interactive_right_extra_logical: 0,
        panel_right_inset_logical: 0,
        panel_left_inset_logical: 0,
        status_bar_height_logical: 0,
        fullscreen: true,
    }
}

/// Renders the calm 30px Zen top drag strip above the right-side viewport:
/// pure `HTCAPTION` drag area with a subtle centered pill handle + `[— □ ×]` on the right.
pub fn view_strip(palette: GeistPalette) -> Element<'static, Message> {
    let grab_pill = container(
        Space::new()
            .width(Length::Fixed(38.0))
            .height(Length::Fixed(3.0)),
    )
    .width(Length::Fixed(38.0))
    .height(Length::Fixed(3.0))
    .style(move |_| box_style(palette.border_strong, Color::TRANSPARENT, 0.0, 999.0));

    let window_controls = row![
        window_control_btn(Icon::Minimize, Message::Minimize, false, palette),
        window_control_btn(Icon::Maximize, Message::ToggleMaximize, false, palette),
        window_control_btn(Icon::Close, Message::Close, true, palette),
    ]
    .align_y(Alignment::Center);

    container(
        row![
            Space::new().width(Length::Fill),
            grab_pill,
            Space::new().width(Length::Fill),
            window_controls,
        ]
        .height(Length::Fill)
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .height(Length::Fixed(TOP_STRIP_HEIGHT as f32))
    .style(move |_| box_style(palette.bg_base, palette.border, 0.0, 0.0))
    .into()
}

/// Renders the `2px` smooth top loading progress bar right at the top edge of the viewport.
#[must_use]
pub fn progress_bar<'a>(palette: GeistPalette, loading: &LoadingBarState) -> Element<'a, Message> {
    if !loading.is_visible() {
        return container(Space::new().width(Length::Fill).height(Length::Fixed(2.0)))
            .width(Length::Fill)
            .height(Length::Fixed(2.0))
            .style(move |_| box_style(palette.bg_base, Color::TRANSPARENT, 0.0, 0.0))
            .into();
    }

    let filled = ((loading.progress * 1000.0).round() as u16).clamp(1, 1000);
    let empty = 1000_u16.saturating_sub(filled);
    let bar_color = Color {
        a: loading.opacity,
        ..palette.accent_blue
    };

    if empty == 0 {
        container(Space::new().width(Length::Fill).height(Length::Fixed(2.0)))
            .width(Length::Fill)
            .height(Length::Fixed(2.0))
            .style(move |_| box_style(bar_color, Color::TRANSPARENT, 0.0, 0.0))
            .into()
    } else {
        container(
            row![
                container(Space::new().width(Length::Fill).height(Length::Fixed(2.0)))
                    .width(Length::FillPortion(filled))
                    .height(Length::Fixed(2.0))
                    .style(move |_| box_style(bar_color, Color::TRANSPARENT, 0.0, 0.0)),
                Space::new()
                    .width(Length::FillPortion(empty))
                    .height(Length::Fixed(2.0)),
            ]
            .width(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fixed(2.0))
        .style(move |_| box_style(palette.bg_base, Color::TRANSPARENT, 0.0, 0.0))
        .into()
    }
}

fn window_control_btn(
    icon: Icon,
    msg: Message,
    is_close: bool,
    palette: GeistPalette,
) -> Element<'static, Message> {
    button(
        container(icons::view(icon, 11.0, palette.text_secondary))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(CONTROL_BTN_WIDTH))
    .height(Length::Fill)
    .padding(0)
    .on_press(msg)
    .style(move |_, status| window_control_style(palette, is_close, status))
    .into()
}

/// Renders the ultra-slim 24px bottom bar with:
/// - Left: optional minimal single-line update badge (non-intrusive, dismissible)
/// - Right: live Total RAM (browser + all WebView2 children), App RAM (`velo.exe`), and DWM FPS
#[must_use]
pub fn status_bar(
    palette: GeistPalette,
    show_metrics: bool,
    total_ram_mb: u64,
    app_ram_mb: u64,
    fps: u32,
    eco_active: bool,
    update_version: Option<&str>,
    update_can_install: bool,
    update_installing: bool,
) -> Element<'_, Message> {
    let mut bar_row = row![].height(Length::Fill).align_y(Alignment::Center);

    if let Some(version) = update_version {
        let action_label = if update_installing {
            "Verifying..."
        } else if update_can_install {
            "Install"
        } else {
            "Download"
        };
        let action_msg = if update_can_install {
            Message::InstallVerifiedUpdate
        } else {
            Message::OpenUpdateDownload
        };
        let update_pill = row![
            icons::view(Icon::Upload, 11.0, palette.accent_blue),
            text(format!("v{version} available"))
                .size(11)
                .font(FONT_MONO)
                .color(palette.text_primary),
            button(
                text(action_label)
                    .size(10.5)
                    .font(FONT_MONO)
                    .color(palette.accent_blue),
            )
            .padding([1, 6])
            .on_press(action_msg)
            .style(move |_, status| icon_button_style(palette, status)),
            button(icons::view(Icon::Close, 9.5, palette.text_secondary))
                .padding([2, 4])
                .on_press(Message::DismissUpdateNotification)
                .style(move |_, status| icon_button_style(palette, status)),
        ]
        .spacing(5)
        .align_y(Alignment::Center);
        bar_row = bar_row.push(update_pill);
    }

    bar_row = bar_row.push(Space::new().width(Length::Fill));

    if show_metrics {
        let fps_color = if fps >= 90 {
            palette.accent_blue
        } else if fps >= 50 {
            palette.text_primary
        } else {
            palette.text_secondary
        };

        let fps_label = if fps == 0 {
            String::from("-- FPS")
        } else {
            format!("{fps} FPS")
        };

        let mut metrics_row = row![icons::view(Icon::Cpu, 11.5, palette.text_secondary)]
            .spacing(6)
            .align_y(Alignment::Center);
        if eco_active {
            metrics_row = metrics_row
                .push(
                    text("ECO")
                        .size(10.5)
                        .font(FONT_MONO)
                        .color(palette.accent_blue),
                )
                .push(
                    text("·")
                        .size(11)
                        .font(FONT_MONO)
                        .color(palette.border_strong),
                );
        }
        metrics_row = metrics_row
            .push(
                text(format!("Total {total_ram_mb} MB"))
                    .size(11)
                    .font(FONT_MONO)
                    .color(palette.text_primary),
            )
            .push(
                text("·")
                    .size(11)
                    .font(FONT_MONO)
                    .color(palette.border_strong),
            )
            .push(
                text(format!("App {app_ram_mb} MB"))
                    .size(11)
                    .font(FONT_MONO)
                    .color(palette.text_secondary),
            )
            .push(
                text("·")
                    .size(11)
                    .font(FONT_MONO)
                    .color(palette.border_strong),
            )
            .push(text(fps_label).size(11).font(FONT_MONO).color(fps_color));

        let badge = button(metrics_row)
            .padding([2, 8])
            .on_press(Message::NavigateCurrent(String::from("velo://about")))
            .style(move |_, status| icon_button_style(palette, status));

        bar_row = bar_row.push(badge);
    }

    let strip = container(bar_row.padding(Padding {
        top: 0.0,
        right: 10.0,
        bottom: 0.0,
        left: 10.0,
    }))
    .width(Length::Fill)
    .height(Length::Fixed((STATUS_BAR_HEIGHT - 1) as f32))
    .style(move |_| box_style(palette.bg_base, Color::TRANSPARENT, 0.0, 0.0));

    column![
        container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
            .width(Length::Fill)
            .height(Length::Fixed(1.0))
            .style(move |_| hairline_style(palette)),
        strip,
    ]
    .width(Length::Fill)
    .height(Length::Fixed(STATUS_BAR_HEIGHT as f32))
    .into()
}
