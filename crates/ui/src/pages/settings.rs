//! `velo://settings` — Zen Browser-inspired Settings page (matching Screenshot 3):
//! - Left sidebar (`224px`) with blue-ringed Search input + grouped category links
//! - Right content panel with grouped `10px`-rounded cards, internal `1px` hairlines,
//!   and native blue pill toggle switches (`toggle_switch`).

use crate::app::Message;
use crate::icons::{self, Icon};
use crate::theme::{
    FONT_MONO, FONT_SANS, GeistPalette, RADIUS, RADIUS_LG, box_style, hairline_style, input_style,
    pill_button_style, toggle_switch,
};
use iced::widget::{Space, button, column, container, row, scrollable, text, text_input};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding};
use velo_core::{AppConfig, LayoutMode, SearchEngine, ThemeMode};
use velo_win_platform::memory::MemorySnapshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsSection {
    #[default]
    General,
    Appearance,
    Tabs,
    Search,
    Shortcuts,
    Memory,
    Privacy,
}

impl SettingsSection {
    const GROUP_PRIMARY: [(Self, &'static str, Icon); 6] = [
        (Self::General, "General", Icon::Settings),
        (Self::Appearance, "Appearance", Icon::Moon),
        (Self::Tabs, "Tabs", Icon::Tabs),
        (Self::Search, "Search", Icon::Search),
        (Self::Shortcuts, "Shortcuts", Icon::Keyboard),
        (Self::Memory, "Memory & Engine", Icon::Cpu),
    ];

    const GROUP_PRIVACY: [(Self, &'static str, Icon); 1] = [
        (Self::Privacy, "Privacy & Adblock", Icon::Shield),
    ];
}

#[allow(clippy::too_many_arguments)]
pub fn view<'a>(
    palette: GeistPalette,
    config: &'a AppConfig,
    active_section: SettingsSection,
    search_query: &'a str,
    homepage_draft: &'a str,
    allowlisted_hosts: &'a [String],
    blocked_count: u64,
    db_path_display: &'a str,
    memory: MemorySnapshot,
) -> Element<'a, Message> {
    let search_input = text_input("Search", search_query)
        .on_input(Message::SettingsSearchChanged)
        .font(FONT_SANS)
        .size(12.5)
        .padding(Padding {
            top: 7.0,
            right: 8.0,
            bottom: 7.0,
            left: 4.0,
        })
        .style(move |_, status| {
            let mut st = input_style(palette, false, status);
            st.background = Background::Color(palette.bg_surface);
            st.border.width = 0.0;
            st
        });

    let search_box = container(
        row![
            icons::view(Icon::Search, 13.5, palette.text_secondary),
            search_input,
        ]
        .spacing(6)
        .align_y(Alignment::Center)
        .padding([1, 10]),
    )
    .width(Length::Fill)
    .style(move |_| {
        let border_col = if search_query.is_empty() {
            palette.border_strong
        } else {
            palette.border_focus
        };
        box_style(palette.bg_surface, border_col, 1.5, RADIUS)
    });

    let query_lower = search_query.trim().to_ascii_lowercase();

    let mut sidebar = column![search_box, Space::new().height(Length::Fixed(10.0))]
        .spacing(3)
        .width(Length::Fixed(224.0))
        .padding(Padding {
            top: 14.0,
            right: 12.0,
            bottom: 16.0,
            left: 12.0,
        });

    for (sec, label, ic) in SettingsSection::GROUP_PRIMARY {
        if !query_lower.is_empty() && !label.to_ascii_lowercase().contains(&query_lower) {
            continue;
        }
        sidebar = sidebar.push(sidebar_nav_item(sec, label, ic, sec == active_section, palette));
    }

    sidebar = sidebar.push(Space::new().height(Length::Fixed(8.0)));
    sidebar = sidebar.push(hairline(palette));
    sidebar = sidebar.push(Space::new().height(Length::Fixed(8.0)));

    for (sec, label, ic) in SettingsSection::GROUP_PRIVACY {
        sidebar = sidebar.push(sidebar_nav_item(sec, label, ic, sec == active_section, palette));
    }

    sidebar = sidebar.push(external_nav_item(
        "Downloads",
        Icon::Download,
        Message::ToggleDownloadsPopover,
        palette,
    ));

    sidebar = sidebar.push(Space::new().height(Length::Fill));
    sidebar = sidebar.push(hairline(palette));
    sidebar = sidebar.push(Space::new().height(Length::Fixed(6.0)));
    sidebar = sidebar.push(external_nav_item(
        "About Velo",
        Icon::Info,
        Message::NavigateCurrent(String::from("velo://about")),
        palette,
    ));

    let content_panel: Element<'a, Message> = match active_section {
        SettingsSection::General => general_panel(palette, config, homepage_draft, memory),
        SettingsSection::Appearance => appearance_panel(palette, config),
        SettingsSection::Tabs => tabs_panel(palette, config),
        SettingsSection::Search => search_panel(palette, config),
        SettingsSection::Shortcuts => shortcuts_panel(palette),
        SettingsSection::Memory => memory_panel(palette, config, memory),
        SettingsSection::Privacy => {
            privacy_panel(palette, config, allowlisted_hosts, blocked_count, db_path_display)
        }
    };

    let right_pane = container(
        scrollable(
            container(content_panel)
                .width(Length::Fixed(680.0))
                .padding(Padding {
                    top: 28.0,
                    right: 32.0,
                    bottom: 48.0,
                    left: 32.0,
                }),
        )
        .width(Length::Fill)
        .height(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .style(move |_| box_style(palette.bg_base, Color::TRANSPARENT, 0.0, 0.0));

    let left_pane = container(sidebar)
        .height(Length::Fill)
        .style(move |_| box_style(palette.bg_base, Color::TRANSPARENT, 0.0, 0.0));

    let root = row![
        left_pane,
        container(Space::new().width(Length::Fixed(1.0)).height(Length::Fill))
            .style(move |_| hairline_style(palette)),
        right_pane,
    ]
    .width(Length::Fill)
    .height(Length::Fill);

    container(root)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| box_style(palette.bg_base, palette.border, 0.0, 0.0))
        .into()
}

fn general_panel<'a>(
    palette: GeistPalette,
    config: &'a AppConfig,
    homepage_draft: &'a str,
    memory: MemorySnapshot,
) -> Element<'a, Message> {
    let banner = grouped_card(
        vec![row![
            icons::view(Icon::Cpu, 16.0, palette.accent_blue),
            text(format!(
                "Velo native DX12 + WebView2 · {} MB App RAM",
                memory.browser_megabytes()
            ))
            .size(13)
            .font(FONT_SANS)
            .color(palette.text_primary),
            Space::new().width(Length::Fill),
            option_pill("Trim Memory", false, Message::TrimMemoryNow, palette),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .into()],
        palette,
    );

    let startup_card = grouped_card(
        vec![
            row![
                text("Browser Layout Style")
                    .size(13)
                    .font(FONT_SANS)
                    .color(palette.text_primary),
                Space::new().width(Length::Fill),
                option_pill(
                    "Zen Sidebar",
                    config.layout == LayoutMode::ZenSidebar,
                    Message::SetLayoutMode(LayoutMode::ZenSidebar),
                    palette,
                ),
                option_pill(
                    "Classic Top (Chrome)",
                    config.layout == LayoutMode::ClassicTop,
                    Message::SetLayoutMode(LayoutMode::ClassicTop),
                    palette,
                ),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into(),
            toggle_row(
                "Show app RAM badge (velo.exe Working Set)",
                config.show_metrics_badge,
                Message::ToggleRamBadge,
                palette,
            ),
            toggle_row(
                "Enable built-in Ad & Tracker Shield (adblock-rust)",
                config.adblock_enabled,
                Message::ToggleAdblockGlobal,
                palette,
            ),
            row![
                column![
                    text("Startup Page")
                        .size(13)
                        .font(FONT_SANS)
                        .color(palette.text_primary),
                    text("Fallback page when no previous session exists")
                        .size(11.5)
                        .font(FONT_SANS)
                        .color(palette.text_secondary),
                ]
                .spacing(2),
                Space::new().width(Length::Fill),
                text_input("velo://newtab", homepage_draft)
                    .on_input(Message::HomepageDraftChanged)
                    .on_submit(Message::ApplyHomepage)
                    .font(FONT_MONO)
                    .size(12)
                    .width(Length::Fixed(200.0))
                    .padding([6, 10])
                    .style(move |_, status| input_style(palette, true, status)),
                option_pill("Save", true, Message::ApplyHomepage, palette),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into(),
        ],
        palette,
    );

    let version_card = grouped_card(
        vec![row![
            text(format!("Version {} (Windows x64 Native)", env!("CARGO_PKG_VERSION")))
                .size(13)
                .font(FONT_SANS)
                .color(palette.text_primary),
            Space::new().width(Length::Fill),
            option_pill(
                "Inspect Telemetry",
                false,
                Message::NavigateCurrent(String::from("velo://about")),
                palette,
            ),
        ]
        .align_y(Alignment::Center)
        .into()],
        palette,
    );

    column![
        section_title("General", palette),
        banner,
        subsection_label("Startup & Chrome", palette),
        startup_card,
        subsection_label("Build", palette),
        version_card,
    ]
    .spacing(14)
    .into()
}

fn appearance_panel<'a>(palette: GeistPalette, config: &'a AppConfig) -> Element<'a, Message> {
    let theme_card = grouped_card(
        vec![
            row![
                text("Navigation Layout")
                    .size(13)
                    .font(FONT_SANS)
                    .color(palette.text_primary),
                Space::new().width(Length::Fill),
                option_pill(
                    "Zen Vertical Sidebar",
                    config.layout == LayoutMode::ZenSidebar,
                    Message::SetLayoutMode(LayoutMode::ZenSidebar),
                    palette,
                ),
                option_pill(
                    "Classic Top Tabs (Chrome)",
                    config.layout == LayoutMode::ClassicTop,
                    Message::SetLayoutMode(LayoutMode::ClassicTop),
                    palette,
                ),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into(),
            row![
                text("Color Theme")
                    .size(13)
                    .font(FONT_SANS)
                    .color(palette.text_primary),
                Space::new().width(Length::Fill),
                option_pill(
                    "Zen Charcoal Dark",
                    config.theme == ThemeMode::Dark,
                    Message::SetTheme(ThemeMode::Dark),
                    palette,
                ),
                option_pill(
                    "Soft Light",
                    config.theme == ThemeMode::Light,
                    Message::SetTheme(ThemeMode::Light),
                    palette,
                ),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into(),
            toggle_row(
                "Show RAM metric pill in sidebar footer",
                config.show_metrics_badge,
                Message::ToggleRamBadge,
                palette,
            ),
        ],
        palette,
    );

    column![
        section_title("Appearance", palette),
        subsection_label("Theme & Chrome", palette),
        theme_card,
    ]
    .spacing(14)
    .into()
}

fn tabs_panel<'a>(palette: GeistPalette, config: &'a AppConfig) -> Element<'a, Message> {
    let soft_mins = config.suspension.soft_suspend_after_secs / 60;
    let discard_mins = config.suspension.discard_after_secs / 60;

    let card = grouped_card(
        vec![
            row![
                column![
                    text("Stage 1 · SoftSleep (TrySuspend)")
                        .size(13)
                        .font(FONT_SANS)
                        .color(palette.text_primary),
                    text("Puts idle tabs into low memory target + WebView2 TrySuspend")
                        .size(11.5)
                        .font(FONT_SANS)
                        .color(palette.text_secondary),
                ]
                .spacing(2),
                Space::new().width(Length::Fill),
                option_pill("1m", soft_mins == 1, Message::SetSoftSuspendMins(1), palette),
                option_pill("5m", soft_mins == 5, Message::SetSoftSuspendMins(5), palette),
                option_pill("10m", soft_mins == 10, Message::SetSoftSuspendMins(10), palette),
                option_pill("15m", soft_mins == 15, Message::SetSoftSuspendMins(15), palette),
            ]
            .spacing(6)
            .align_y(Alignment::Center)
            .into(),
            row![
                column![
                    text("Stage 2 · Discarded (0 MB WebView2)")
                        .size(13)
                        .font(FONT_SANS)
                        .color(palette.text_primary),
                    text("Destroys idle WebView2 controller completely until clicked")
                        .size(11.5)
                        .font(FONT_SANS)
                        .color(palette.text_secondary),
                ]
                .spacing(2),
                Space::new().width(Length::Fill),
                option_pill("5m", discard_mins == 5, Message::SetDiscardMins(5), palette),
                option_pill("20m", discard_mins == 20, Message::SetDiscardMins(20), palette),
                option_pill("30m", discard_mins == 30, Message::SetDiscardMins(30), palette),
                option_pill("60m", discard_mins == 60, Message::SetDiscardMins(60), palette),
            ]
            .spacing(6)
            .align_y(Alignment::Center)
            .into(),
        ],
        palette,
    );

    column![
        section_title("Tabs", palette),
        subsection_label("Hybrid Tab Suspension", palette),
        card,
    ]
    .spacing(14)
    .into()
}

fn search_panel<'a>(palette: GeistPalette, config: &'a AppConfig) -> Element<'a, Message> {
    let card = grouped_card(
        vec![row![
            text("Default Search Engine")
                .size(13)
                .font(FONT_SANS)
                .color(palette.text_primary),
            Space::new().width(Length::Fill),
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
        .spacing(8)
        .align_y(Alignment::Center)
        .into()],
        palette,
    );

    column![
        section_title("Search", palette),
        subsection_label("Omnibox & Command Palette", palette),
        card,
    ]
    .spacing(14)
    .into()
}

fn shortcuts_panel<'a>(palette: GeistPalette) -> Element<'a, Message> {
    let rows = vec![
        shortcut_row("Command Palette", "Ctrl + K", palette),
        shortcut_row("Focus Omnibox", "Ctrl + L", palette),
        shortcut_row("Toggle Sidebar", "Ctrl + B", palette),
        shortcut_row("New Tab", "Ctrl + T", palette),
        shortcut_row("Close Tab", "Ctrl + W", palette),
        shortcut_row("Reopen Closed Tab", "Ctrl + Shift + T", palette),
        shortcut_row("Cycle Tabs", "Ctrl + Tab / Ctrl + Shift + Tab", palette),
        shortcut_row("Bookmark Page", "Ctrl + D", palette),
        shortcut_row("Toggle Fullscreen", "F11", palette),
        shortcut_row("Downloads Popover", "Ctrl + J", palette),
        shortcut_row("Settings", "Ctrl + ,", palette),
    ];

    column![
        section_title("Shortcuts", palette),
        subsection_label("Keyboard Navigation", palette),
        grouped_card(rows, palette),
    ]
    .spacing(14)
    .into()
}

fn memory_panel<'a>(
    palette: GeistPalette,
    config: &'a AppConfig,
    memory: MemorySnapshot,
) -> Element<'a, Message> {
    let limit = config.renderer_process_limit;
    let card = grouped_card(
        vec![
            row![
                column![
                    text("WebView2 Renderer Process Limit")
                        .size(13)
                        .font(FONT_SANS)
                        .color(palette.text_primary),
                    text("Applies --renderer-process-limit on next launch")
                        .size(11.5)
                        .font(FONT_SANS)
                        .color(palette.text_secondary),
                ]
                .spacing(2),
                Space::new().width(Length::Fill),
                option_pill("1", limit == 1, Message::SetRendererProcessLimit(1), palette),
                option_pill("2", limit == 2, Message::SetRendererProcessLimit(2), palette),
                option_pill("3", limit == 3, Message::SetRendererProcessLimit(3), palette),
                option_pill("4", limit == 4, Message::SetRendererProcessLimit(4), palette),
            ]
            .spacing(6)
            .align_y(Alignment::Center)
            .into(),
            row![
                text(format!(
                    "Current Working Set: {} MB (Chrome {} MB · WebView2 {} MB)",
                    memory.total_megabytes(),
                    memory.browser_megabytes(),
                    memory.engine_megabytes()
                ))
                .size(12)
                .font(FONT_MONO)
                .color(palette.text_secondary),
                Space::new().width(Length::Fill),
                option_pill("Trim Memory Now", true, Message::TrimMemoryNow, palette),
            ]
            .align_y(Alignment::Center)
            .into(),
            row![
                text("Immediate Background Tab Actions")
                    .size(13)
                    .font(FONT_SANS)
                    .color(palette.text_primary),
                Space::new().width(Length::Fill),
                option_pill("Suspend Inactive", false, Message::SuspendInactiveTabs, palette),
                option_pill("Discard Inactive", false, Message::DiscardInactiveTabs, palette),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into(),
        ],
        palette,
    );

    column![
        section_title("Memory & Engine", palette),
        subsection_label("Shared CoreWebView2Environment & Win32 Working Set", palette),
        card,
    ]
    .spacing(14)
    .into()
}

fn privacy_panel<'a>(
    palette: GeistPalette,
    config: &'a AppConfig,
    allowlisted_hosts: &'a [String],
    blocked_count: u64,
    db_path_display: &'a str,
) -> Element<'a, Message> {
    let mut rows: Vec<Element<'a, Message>> = vec![
        toggle_row(
            "Block ads and trackers before network (adblock-rust)",
            config.adblock_enabled,
            Message::ToggleAdblockGlobal,
            palette,
        ),
        row![
            text("Blocked requests this session")
                .size(13)
                .font(FONT_SANS)
                .color(palette.text_primary),
            Space::new().width(Length::Fill),
            text(blocked_count.to_string())
                .size(12.5)
                .font(FONT_MONO)
                .color(palette.accent_blue),
        ]
        .align_y(Alignment::Center)
        .into(),
    ];

    if !allowlisted_hosts.is_empty() {
        let mut host_pills = row![
            text("Allowlisted sites")
                .size(12.5)
                .font(FONT_SANS)
                .color(palette.text_secondary),
            Space::new().width(Length::Fill),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        for host in allowlisted_hosts.iter().take(4) {
            let h = host.clone();
            host_pills = host_pills.push(
                button(
                    row![
                        text(host).size(11).font(FONT_MONO),
                        icons::view(Icon::Close, 9.5, palette.text_secondary),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                )
                .padding([4, 8])
                .on_press(Message::ToggleAdblockForHost(h))
                .style(move |_, status| pill_button_style(palette, false, status)),
            );
        }
        rows.push(host_pills.into());
    }

    let data_card = grouped_card(
        vec![row![
            column![
                text("Local SQLite (WAL) Storage")
                    .size(13)
                    .font(FONT_SANS)
                    .color(palette.text_primary),
                text(db_path_display)
                    .size(11)
                    .font(FONT_MONO)
                    .color(palette.text_secondary),
            ]
            .spacing(2),
            Space::new().width(Length::Fill),
            option_pill("Clear History", false, Message::ClearHistory, palette),
        ]
        .align_y(Alignment::Center)
        .into()],
        palette,
    );

    column![
        section_title("Privacy & Adblock", palette),
        subsection_label("Network Shield (WebResourceRequested)", palette),
        grouped_card(rows, palette),
        subsection_label("Local Data", palette),
        data_card,
    ]
    .spacing(14)
    .into()
}

fn section_title(label: &'static str, palette: GeistPalette) -> Element<'static, Message> {
    text(label)
        .size(24)
        .font(FONT_SANS)
        .color(palette.text_primary)
        .into()
}

fn subsection_label(label: &'static str, palette: GeistPalette) -> Element<'static, Message> {
    container(
        text(label)
            .size(13.5)
            .font(FONT_SANS)
            .color(palette.text_primary),
    )
    .padding(Padding {
        top: 6.0,
        right: 0.0,
        bottom: 0.0,
        left: 2.0,
    })
    .into()
}

fn grouped_card<'a>(
    rows: Vec<Element<'a, Message>>,
    palette: GeistPalette,
) -> Element<'a, Message> {
    let mut col = column![].spacing(0);
    let total = rows.len();
    for (idx, item) in rows.into_iter().enumerate() {
        col = col.push(container(item).width(Length::Fill).padding([13, 16]));
        if idx + 1 < total {
            col = col.push(hairline(palette));
        }
    }
    container(col)
        .width(Length::Fill)
        .style(move |_| box_style(palette.bg_surface, palette.border, 1.0, RADIUS_LG))
        .into()
}

fn toggle_row<'a>(
    label: &'static str,
    is_on: bool,
    msg: Message,
    palette: GeistPalette,
) -> Element<'a, Message> {
    row![
        text(label)
            .size(13)
            .font(FONT_SANS)
            .color(palette.text_primary),
        Space::new().width(Length::Fill),
        toggle_switch(is_on, msg, palette),
    ]
    .align_y(Alignment::Center)
    .into()
}

fn shortcut_row<'a>(
    label: &'static str,
    keys: &'static str,
    palette: GeistPalette,
) -> Element<'a, Message> {
    row![
        text(label)
            .size(13)
            .font(FONT_SANS)
            .color(palette.text_primary),
        Space::new().width(Length::Fill),
        text(keys)
            .size(11.5)
            .font(FONT_MONO)
            .color(palette.text_secondary),
    ]
    .align_y(Alignment::Center)
    .into()
}

fn sidebar_nav_item(
    sec: SettingsSection,
    label: &'static str,
    ic: Icon,
    selected: bool,
    palette: GeistPalette,
) -> Element<'static, Message> {
    let tint = if selected {
        palette.text_primary
    } else {
        palette.text_secondary
    };
    button(
        row![
            icons::view(ic, 14.0, tint),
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
        let bg = if selected {
            palette.bg_elevated
        } else if matches!(status, button::Status::Hovered) {
            palette.bg_hover
        } else {
            Color::TRANSPARENT
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: tint,
            border: Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: RADIUS.into(),
            },
            ..button::Style::default()
        }
    })
    .into()
}

fn external_nav_item(
    label: &'static str,
    ic: Icon,
    msg: Message,
    palette: GeistPalette,
) -> Element<'static, Message> {
    button(
        row![
            icons::view(ic, 14.0, palette.text_secondary),
            text(label)
                .size(12.5)
                .font(FONT_SANS)
                .color(palette.text_secondary),
            Space::new().width(Length::Fill),
            icons::view(Icon::ExternalLink, 11.0, palette.text_secondary),
        ]
        .spacing(10)
        .align_y(Alignment::Center)
        .padding([8, 10]),
    )
    .width(Length::Fill)
    .padding(0)
    .on_press(msg)
    .style(move |_, status| {
        let bg = if matches!(status, button::Status::Hovered) {
            palette.bg_hover
        } else {
            Color::TRANSPARENT
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: palette.text_secondary,
            border: Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: RADIUS.into(),
            },
            ..button::Style::default()
        }
    })
    .into()
}

fn hairline(palette: GeistPalette) -> Element<'static, Message> {
    container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
        .width(Length::Fill)
        .height(Length::Fixed(1.0))
        .style(move |_| hairline_style(palette))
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
