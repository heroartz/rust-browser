//! `velo://settings` — Vercel Dashboard-styled 2-column settings layout
//! (left category sidebar + right aligned setting rows).

use crate::app::Message;
use crate::icons::{self, Icon};
use crate::theme::{
    FONT_MONO, FONT_SANS, GeistPalette, RADIUS, box_style, hairline_style, input_style,
    pill_button_style,
};
use iced::widget::{Space, button, column, container, row, scrollable, text, text_input};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding};
use velo_core::{AppConfig, SearchEngine, ThemeMode};

/// Left-hand category navigation tabs on `velo://settings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsSection {
    #[default]
    General,
    Appearance,
    Memory,
    Privacy,
}

impl SettingsSection {
    const ALL: [(Self, &'static str, Icon); 4] = [
        (Self::General, "General", Icon::Sliders),
        (Self::Appearance, "Appearance", Icon::Moon),
        (Self::Memory, "Memory & Engine", Icon::Cpu),
        (Self::Privacy, "Adblock & Data", Icon::Shield),
    ];
}

#[allow(clippy::too_many_arguments)]
pub fn view<'a>(
    palette: GeistPalette,
    config: &'a AppConfig,
    active_section: SettingsSection,
    homepage_draft: &'a str,
    allowlisted_hosts: &'a [String],
    blocked_count: u64,
    db_path_display: &'a str,
) -> Element<'a, Message> {
    let mut sidebar = column![
        text("Settings")
            .size(18)
            .font(FONT_SANS)
            .color(palette.text_primary),
        Space::new().height(Length::Fixed(10.0)),
    ]
    .spacing(4)
    .width(Length::Fixed(200.0));

    for (sec, label, ic) in SettingsSection::ALL {
        let is_selected = sec == active_section;
        let tint = if is_selected {
            palette.text_primary
        } else {
            palette.text_secondary
        };
        let item = button(
            row![
                icons::view(ic, 13.5, tint),
                text(label).size(12.5).font(FONT_SANS).color(tint),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .padding([8, 10]),
        )
        .width(Length::Fill)
        .padding(0)
        .on_press(Message::SelectSettingsSection(sec))
        .style(move |_, status| {
            let (bg, border_w, border_c) = if is_selected {
                (palette.bg_elevated, 1.0, palette.border_strong)
            } else if matches!(status, button::Status::Hovered) {
                (palette.bg_surface, 0.0, Color::TRANSPARENT)
            } else {
                (Color::TRANSPARENT, 0.0, Color::TRANSPARENT)
            };
            button::Style {
                background: Some(Background::Color(bg)),
                text_color: tint,
                border: Border {
                    color: border_c,
                    width: border_w,
                    radius: RADIUS.into(),
                },
                ..button::Style::default()
            }
        });
        sidebar = sidebar.push(item);
    }

    sidebar = sidebar.push(Space::new().height(Length::Fixed(16.0)));
    sidebar = sidebar.push(
        option_pill(
            "About & RAM",
            false,
            Message::NavigateCurrent(String::from("velo://about")),
            palette,
        ),
    );

    let panel: Element<'a, Message> = match active_section {
        SettingsSection::General => general_panel(palette, config, homepage_draft),
        SettingsSection::Appearance => appearance_panel(palette, config),
        SettingsSection::Memory => memory_panel(palette, config),
        SettingsSection::Privacy => {
            privacy_panel(palette, config, allowlisted_hosts, blocked_count, db_path_display)
        }
    };

    let layout = row![
        sidebar,
        container(Space::new().width(Length::Fixed(1.0)).height(Length::Fill))
            .style(move |_| hairline_style(palette)),
        container(panel).width(Length::Fill),
    ]
    .spacing(28)
    .width(Length::Fixed(860.0))
    .padding(Padding {
        top: 36.0,
        right: 24.0,
        bottom: 48.0,
        left: 24.0,
    });

    let centered = container(layout)
        .width(Length::Fill)
        .align_x(Alignment::Center);

    container(scrollable(centered).height(Length::Fill))
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| box_style(palette.bg_base, palette.border, 0.0, 0.0))
        .into()
}

fn general_panel<'a>(
    palette: GeistPalette,
    config: &'a AppConfig,
    homepage_draft: &'a str,
) -> Element<'a, Message> {
    let search_controls = row![
        option_pill(
            "Google",
            config.search_engine == SearchEngine::Google,
            Message::SetSearchEngine(SearchEngine::Google),
            palette,
        ),
        option_pill(
            "DuckDuckGo",
            config.search_engine == SearchEngine::DuckDuckGo,
            Message::SetSearchEngine(SearchEngine::DuckDuckGo),
            palette,
        ),
        option_pill(
            "Kagi",
            config.search_engine == SearchEngine::Kagi,
            Message::SetSearchEngine(SearchEngine::Kagi),
            palette,
        ),
    ]
    .spacing(8);

    let homepage_controls = row![
        text_input("velo://newtab or https://vercel.com", homepage_draft)
            .on_input(Message::HomepageDraftChanged)
            .on_submit(Message::ApplyHomepage)
            .font(FONT_MONO)
            .size(12.5)
            .width(Length::Fill)
            .padding(Padding {
                top: 7.0,
                right: 10.0,
                bottom: 7.0,
                left: 10.0,
            })
            .style(move |_, status| input_style(palette, false, status)),
        option_pill("Save", true, Message::ApplyHomepage, palette),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    column![
        panel_heading(
            "General",
            "Search routing and startup destination persisted in SQLite WAL.",
            palette,
        ),
        setting_card(
            "Default Search Engine",
            "Used for non-URL queries in the omnibox, new tab page, and Ctrl+K palette.",
            search_controls.into(),
            palette,
        ),
        setting_card(
            "Startup Page",
            "Fallback page when no saved session tabs exist.",
            homepage_controls.into(),
            palette,
        ),
    ]
    .spacing(16)
    .into()
}

fn appearance_panel<'a>(palette: GeistPalette, config: &'a AppConfig) -> Element<'a, Message> {
    let theme_row = row![
        option_pill(
            "Dark (#000000)",
            config.theme == ThemeMode::Dark,
            Message::SetTheme(ThemeMode::Dark),
            palette,
        ),
        option_pill(
            "Light (#FFFFFF)",
            config.theme == ThemeMode::Light,
            Message::SetTheme(ThemeMode::Light),
            palette,
        ),
    ]
    .spacing(8);

    let badge_row = row![
        option_pill(
            "Show RAM Badge",
            config.show_metrics_badge,
            Message::ToggleRamBadge,
            palette,
        ),
        text("Displays real Working Set MB in the 38px top bar.")
            .size(12)
            .font(FONT_SANS)
            .color(palette.text_secondary),
    ]
    .spacing(12)
    .align_y(Alignment::Center);

    column![
        panel_heading(
            "Appearance",
            "Geist monochrome design tokens synchronized live with Win32 DWM and WebView2.",
            palette,
        ),
        setting_card(
            "Color Theme",
            "Updates iced surfaces, DWMWA_USE_IMMERSIVE_DARK_MODE, 1px window border, and web prefers-color-scheme.",
            theme_row.into(),
            palette,
        ),
        setting_card(
            "Topbar Metrics",
            "Keep the top chrome ultra-minimal or show live Working Set memory consumption.",
            badge_row.into(),
            palette,
        ),
    ]
    .spacing(16)
    .into()
}

fn memory_panel<'a>(palette: GeistPalette, config: &'a AppConfig) -> Element<'a, Message> {
    let soft_mins = config.suspension.soft_suspend_after_secs / 60;
    let discard_mins = config.suspension.discard_after_secs / 60;
    let proc_limit = config.renderer_process_limit;

    let soft_row = row![
        text("Stage 1 · SoftSleep (TrySuspend)")
            .size(12)
            .font(FONT_MONO)
            .color(palette.text_secondary),
        Space::new().width(Length::Fill),
        option_pill("1m", soft_mins == 1, Message::SetSoftSuspendMins(1), palette),
        option_pill("5m", soft_mins == 5, Message::SetSoftSuspendMins(5), palette),
        option_pill("10m", soft_mins == 10, Message::SetSoftSuspendMins(10), palette),
        option_pill("15m", soft_mins == 15, Message::SetSoftSuspendMins(15), palette),
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    let discard_row = row![
        text("Stage 2 · Discarded (0 MB WebView)")
            .size(12)
            .font(FONT_MONO)
            .color(palette.text_secondary),
        Space::new().width(Length::Fill),
        option_pill("5m", discard_mins == 5, Message::SetDiscardMins(5), palette),
        option_pill("20m", discard_mins == 20, Message::SetDiscardMins(20), palette),
        option_pill("30m", discard_mins == 30, Message::SetDiscardMins(30), palette),
        option_pill("60m", discard_mins == 60, Message::SetDiscardMins(60), palette),
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    let limit_row = row![
        text("--renderer-process-limit")
            .size(12)
            .font(FONT_MONO)
            .color(palette.text_secondary),
        Space::new().width(Length::Fill),
        option_pill("1", proc_limit == 1, Message::SetRendererProcessLimit(1), palette),
        option_pill("2", proc_limit == 2, Message::SetRendererProcessLimit(2), palette),
        option_pill("3", proc_limit == 3, Message::SetRendererProcessLimit(3), palette),
        option_pill("4", proc_limit == 4, Message::SetRendererProcessLimit(4), palette),
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    let actions = row![
        option_pill("Trim Memory Now", true, Message::TrimMemoryNow, palette),
        option_pill("Suspend Inactive", false, Message::SuspendInactiveTabs, palette),
        option_pill("Discard Inactive", false, Message::DiscardInactiveTabs, palette),
    ]
    .spacing(8);

    column![
        panel_heading(
            "Memory & Engine",
            "Shared CoreWebView2Environment, ICoreWebView2_19 Low Memory Target, and two-stage suspension.",
            palette,
        ),
        setting_card(
            "Two-Stage Hybrid Tab Suspension",
            "Idle background tabs enter SoftSleep (MemoryUsageTargetLevel::LOW + TrySuspend), then Discarded (controller destroyed).",
            column![soft_row, discard_row].spacing(10).into(),
            palette,
        ),
        setting_card(
            "WebView2 Renderer Process Limit",
            "Caps background Chromium renderer proliferation (takes effect on next restart; default 3).",
            limit_row.into(),
            palette,
        ),
        setting_card(
            "Immediate Memory Actions",
            "Invoke Win32 EmptyWorkingSet or force suspension across all inactive tabs.",
            actions.into(),
            palette,
        ),
    ]
    .spacing(16)
    .into()
}

fn privacy_panel<'a>(
    palette: GeistPalette,
    config: &'a AppConfig,
    allowlisted_hosts: &'a [String],
    blocked_count: u64,
    db_path_display: &'a str,
) -> Element<'a, Message> {
    let mut adblock_col = column![
        row![
            option_pill(
                if config.adblock_enabled {
                    "Shield Active"
                } else {
                    "Shield Paused"
                },
                config.adblock_enabled,
                Message::ToggleAdblockGlobal,
                palette,
            ),
            Space::new().width(Length::Fill),
            text(format!("{blocked_count} requests blocked"))
                .size(11.5)
                .font(FONT_MONO)
                .color(palette.text_secondary),
        ]
        .align_y(Alignment::Center),
    ]
    .spacing(10);

    if !allowlisted_hosts.is_empty() {
        let mut hosts_row = row![
            text("Allowlisted:")
                .size(11)
                .font(FONT_MONO)
                .color(palette.text_secondary),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        for host in allowlisted_hosts.iter().take(6) {
            let h = host.clone();
            hosts_row = hosts_row.push(
                button(
                    row![
                        text(host).size(11).font(FONT_MONO),
                        icons::view(Icon::Close, 9.5, palette.text_secondary),
                    ]
                    .spacing(5)
                    .align_y(Alignment::Center),
                )
                .padding([4, 8])
                .on_press(Message::ToggleAdblockForHost(h))
                .style(move |_, status| pill_button_style(palette, false, status)),
            );
        }
        adblock_col = adblock_col.push(hosts_row);
    }

    let history_row = row![
        text(db_path_display)
            .size(11)
            .font(FONT_MONO)
            .color(palette.text_secondary),
        Space::new().width(Length::Fill),
        button(
            row![
                icons::view(Icon::Trash, 12.0, palette.text_secondary),
                text("Clear History").size(12).font(FONT_SANS),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([6, 12])
        .on_press(Message::ClearHistory)
        .style(move |_, status| pill_button_style(palette, false, status)),
    ]
    .align_y(Alignment::Center);

    column![
        panel_heading(
            "Adblock & Data",
            "Network-level adblock-rust filtering inside WebResourceRequested and local SQLite WAL storage.",
            palette,
        ),
        setting_card(
            "Ad & Tracker Shield",
            "Blocks ads and trackers before they hit the network. Drop custom EasyList rules into %LOCALAPPDATA%\\Velo\\filters.txt.",
            adblock_col.into(),
            palette,
        ),
        setting_card(
            "Browsing History & Storage",
            "Stored locally in SQLite WAL mode with zero cloud sync or telemetry.",
            history_row.into(),
            palette,
        ),
    ]
    .spacing(16)
    .into()
}

fn panel_heading(
    title: &'static str,
    subtitle: &'static str,
    palette: GeistPalette,
) -> Element<'static, Message> {
    column![
        text(title)
            .size(18)
            .font(FONT_SANS)
            .color(palette.text_primary),
        text(subtitle)
            .size(12.5)
            .font(FONT_SANS)
            .color(palette.text_secondary),
        Space::new().height(Length::Fixed(4.0)),
        container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
            .style(move |_| hairline_style(palette)),
    ]
    .spacing(4)
    .into()
}

fn setting_card<'a>(
    title: &'static str,
    description: &'static str,
    control: Element<'a, Message>,
    palette: GeistPalette,
) -> Element<'a, Message> {
    container(
        column![
            text(title)
                .size(13.5)
                .font(FONT_SANS)
                .color(palette.text_primary),
            text(description)
                .size(12)
                .font(FONT_SANS)
                .color(palette.text_secondary),
            Space::new().height(Length::Fixed(6.0)),
            control,
        ]
        .spacing(5),
    )
    .width(Length::Fill)
    .padding(16)
    .style(move |_| box_style(palette.bg_surface, palette.border, 1.0, RADIUS))
    .into()
}

fn option_pill(
    label: &'static str,
    selected: bool,
    msg: Message,
    palette: GeistPalette,
) -> Element<'static, Message> {
    button(text(label).size(12).font(FONT_SANS))
        .padding([6, 13])
        .on_press(msg)
        .style(move |_, status| pill_button_style(palette, selected, status))
        .into()
}
