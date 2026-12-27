//! `velo://settings` — Zen Browser-inspired Settings page (matching Screenshot 3):
//! - Left sidebar (`224px`) with blue-ringed Search input + grouped category links
//! - Right content panel with grouped `10px`-rounded cards, internal `1px` hairlines,
//!   and native blue pill toggle switches (`toggle_switch`).

use crate::app::Message;
use crate::icons::{self, Icon};
use crate::pages::InternalPageContext;
use crate::theme::{
    FONT_MONO, FONT_SANS, GeistPalette, RADIUS, RADIUS_LG, box_style, hairline_style, input_style,
    pill_button_style, toggle_switch,
};
use iced::widget::{Space, button, column, container, row, scrollable, text, text_input};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding};
use velo_core::{
    AppConfig, DetectedBrowserProfile, ImportOptions, ImportReport, ImportedEmail, LayoutMode,
    PerformanceProfile, SavedAccount, SearchEngine, StartupBehavior, ThemeMode, UpdateReleaseInfo,
    WebThemePreference,
};
use velo_engine::EngineBackendKind;
use velo_win_platform::memory::MemorySnapshot;
use velo_win_platform::system::SystemHardwareProfile;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsSection {
    #[default]
    General,
    Appearance,
    Tabs,
    Search,
    Import,
    Shortcuts,
    Memory,
    Privacy,
}

impl SettingsSection {
    const GROUP_PRIMARY: [(Self, &'static str, Icon); 7] = [
        (Self::General, "General", Icon::Settings),
        (Self::Appearance, "Appearance", Icon::Moon),
        (Self::Tabs, "Tabs", Icon::Tabs),
        (Self::Search, "Search", Icon::Search),
        (Self::Import, "Import & Accounts", Icon::Upload),
        (Self::Shortcuts, "Shortcuts", Icon::Keyboard),
        (Self::Memory, "Memory & Engine", Icon::Cpu),
    ];

    const GROUP_PRIVACY: [(Self, &'static str, Icon); 1] =
        [(Self::Privacy, "Privacy & Adblock", Icon::Shield)];
}

pub fn view<'a>(ctx: &InternalPageContext<'a>) -> Element<'a, Message> {
    let palette = ctx.palette;
    let config = ctx.config;
    let active_section = ctx.settings_section;
    let search_query = ctx.settings_search;
    let homepage_draft = ctx.homepage_draft;
    let allowlisted_hosts = ctx.allowlisted_hosts;
    let blocked_count = ctx.blocked_count;
    let db_path_display = ctx.db_path_display;
    let memory = ctx.memory;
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
        sidebar = sidebar.push(sidebar_nav_item(
            sec,
            label,
            ic,
            sec == active_section,
            palette,
        ));
    }

    sidebar = sidebar.push(Space::new().height(Length::Fixed(8.0)));
    sidebar = sidebar.push(hairline(palette));
    sidebar = sidebar.push(Space::new().height(Length::Fixed(8.0)));

    for (sec, label, ic) in SettingsSection::GROUP_PRIVACY {
        sidebar = sidebar.push(sidebar_nav_item(
            sec,
            label,
            ic,
            sec == active_section,
            palette,
        ));
    }

    sidebar = sidebar.push(external_nav_item(
        "History",
        Icon::History,
        Message::OpenHistory,
        palette,
    ));
    sidebar = sidebar.push(external_nav_item(
        "Downloads",
        Icon::Download,
        Message::OpenDownloadsPage,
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
        SettingsSection::General => general_panel(
            palette,
            config,
            homepage_draft,
            memory,
            ctx.hardware,
            ctx.eco_active,
            ctx.update_checking,
            ctx.update_installing,
            ctx.update_status_text,
            ctx.available_update,
            ctx.engine,
            ctx.engine_choice,
        ),
        SettingsSection::Appearance => appearance_panel(palette, config),
        SettingsSection::Tabs => tabs_panel(palette, config),
        SettingsSection::Search => search_panel(palette, config, ctx.engine),
        SettingsSection::Import => import_panel(
            palette,
            ctx.detected_profiles,
            ctx.selected_profile_idx,
            ctx.import_options,
            ctx.import_in_progress,
            ctx.last_import_report,
            ctx.import_status_banner,
            ctx.imported_emails,
            ctx.saved_accounts,
            ctx.accounts_search,
            ctx.emails_visible_limit,
            ctx.accounts_visible_limit,
        ),
        SettingsSection::Shortcuts => shortcuts_panel(palette),
        SettingsSection::Memory => memory_panel(palette, config, memory),
        SettingsSection::Privacy => privacy_panel(
            palette,
            config,
            allowlisted_hosts,
            blocked_count,
            db_path_display,
        ),
    };

    let right_pane = container(
        scrollable(
            container(content_panel)
                .width(Length::Fill)
                .max_width(720.0)
                .padding(Padding {
                    top: 28.0,
                    right: 28.0,
                    bottom: 48.0,
                    left: 28.0,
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

/// Engine name as shown on the settings and about pages.
pub const fn engine_name(engine: EngineBackendKind) -> &'static str {
    match engine {
        EngineBackendKind::VeloNative => "velo-web",
        EngineBackendKind::WebView2DrmFallback => "WebView2",
    }
}

#[allow(clippy::too_many_arguments)]
fn general_panel<'a>(
    palette: GeistPalette,
    config: &'a AppConfig,
    homepage_draft: &'a str,
    memory: MemorySnapshot,
    hardware: SystemHardwareProfile,
    eco_active: bool,
    update_checking: bool,
    update_installing: bool,
    update_status_text: Option<&'a str>,
    available_update: Option<&'a UpdateReleaseInfo>,
    engine: EngineBackendKind,
    engine_choice: EngineBackendKind,
) -> Element<'a, Message> {
    let mode_tag = if eco_active { "Eco Mode" } else { "Standard" };
    let banner = grouped_card(
        vec![
            row![
                icons::view(Icon::Cpu, 16.0, palette.accent_blue),
                text(format!(
                    "Velo + {} · {} MB Total · {} ({} GB RAM, {} threads)",
                    engine_name(engine),
                    memory.total_megabytes(),
                    mode_tag,
                    hardware.total_ram_mb / 1024,
                    hardware.logical_cores
                ))
                .size(12.5)
                .font(FONT_SANS)
                .color(palette.text_primary)
                .width(Length::Fill),
                option_pill(
                    "Import from Chrome",
                    true,
                    Message::SelectSettingsSection(SettingsSection::Import),
                    palette,
                ),
            ]
            .spacing(12)
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .into(),
        ],
        palette,
    );

    let engine_pill = |choice| {
        option_pill(
            engine_name(choice),
            engine_choice == choice,
            Message::SelectEngine(choice),
            palette,
        )
    };
    let startup_card = grouped_card(
        vec![
            stacked_setting_row(
                "Web Engine",
                Some(if engine_choice == engine {
                    "velo-web is Velo's own engine and still experimental. It opens WebView2 only for sites that need DRM"
                } else {
                    "Restart Velo to switch the engine"
                }),
                row![
                    engine_pill(EngineBackendKind::VeloNative),
                    engine_pill(EngineBackendKind::WebView2DrmFallback),
                ]
                .spacing(6)
                .align_y(Alignment::Center)
                .into(),
                palette,
            ),
            stacked_setting_row(
                "Performance Profile",
                Some(
                    "Eco uses tiny-skia, disables animations/DWM extras, and tightens tab sleep for low-spec PCs",
                ),
                row![
                    option_pill(
                        "Auto",
                        config.performance_profile == PerformanceProfile::Auto,
                        Message::SetPerformanceProfile(PerformanceProfile::Auto),
                        palette,
                    ),
                    option_pill(
                        "Eco (Low-Spec)",
                        config.performance_profile == PerformanceProfile::Eco,
                        Message::SetPerformanceProfile(PerformanceProfile::Eco),
                        palette,
                    ),
                    option_pill(
                        "Standard",
                        config.performance_profile == PerformanceProfile::Standard,
                        Message::SetPerformanceProfile(PerformanceProfile::Standard),
                        palette,
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center)
                .into(),
                palette,
            ),
            setting_row(
                "On Startup",
                Some("Clean New Tab prevents leftover tabs from opening on launch"),
                row![
                    option_pill(
                        "Clean New Tab",
                        config.startup_behavior == StartupBehavior::NewTab,
                        Message::SetStartupBehavior(StartupBehavior::NewTab),
                        palette,
                    ),
                    option_pill(
                        "Restore Session",
                        config.startup_behavior == StartupBehavior::RestoreSession,
                        Message::SetStartupBehavior(StartupBehavior::RestoreSession),
                        palette,
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center)
                .into(),
                palette,
            ),
            setting_row(
                "Browser Layout Style",
                None,
                row![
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
                .spacing(6)
                .align_y(Alignment::Center)
                .into(),
                palette,
            ),
            toggle_row(
                "Show bottom-right RAM & FPS status badge",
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
            setting_row(
                "Homepage",
                Some("Page opened by Alt+Home"),
                row![
                    text_input("velo://newtab", homepage_draft)
                        .on_input(Message::HomepageDraftChanged)
                        .on_submit(Message::ApplyHomepage)
                        .font(FONT_MONO)
                        .size(12)
                        .width(Length::Fixed(180.0))
                        .padding([6, 10])
                        .style(move |_, status| input_style(palette, true, status)),
                    option_pill("Save", true, Message::ApplyHomepage, palette),
                ]
                .spacing(6)
                .align_y(Alignment::Center)
                .into(),
                palette,
            ),
        ],
        palette,
    );

    let mut update_rows: Vec<Element<'a, Message>> = vec![
        toggle_row(
            "Automatically check for updates in background (ETag / 4h cycle)",
            config.auto_check_updates,
            Message::ToggleAutoCheckUpdates,
            palette,
        ),
        row![
            column![
                text(format!(
                    "Version {} (Windows x64 Native)",
                    env!("CARGO_PKG_VERSION")
                ))
                .size(13)
                .font(FONT_SANS)
                .color(palette.text_primary),
                text(
                    update_status_text
                        .unwrap_or("Checks GitHub Releases silently with ETag caching")
                )
                .size(11.5)
                .font(FONT_MONO)
                .color(palette.text_secondary),
            ]
            .spacing(2)
            .width(Length::Fill),
            container(
                row![
                    option_pill(
                        if update_checking {
                            "Checking..."
                        } else {
                            "Check for updates"
                        },
                        false,
                        Message::CheckForUpdatesManual,
                        palette,
                    ),
                    option_pill(
                        "Telemetry",
                        false,
                        Message::NavigateCurrent(String::from("velo://about")),
                        palette,
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .width(Length::Shrink),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .into(),
    ];

    if let Some(rel) = available_update {
        let can_verify_install = rel.is_installer && rel.sha256sums_url.is_some();
        let mut actions = row![].spacing(6).align_y(Alignment::Center);
        if can_verify_install {
            actions = actions.push(option_pill(
                if update_installing {
                    "Verifying SHA-256..."
                } else {
                    "Update Now (SHA-256)"
                },
                true,
                Message::InstallVerifiedUpdate,
                palette,
            ));
        }
        actions = actions.push(option_pill(
            "Open Release",
            !can_verify_install,
            Message::OpenUpdateDownload,
            palette,
        ));
        update_rows.push(
            row![
                icons::view(Icon::Upload, 14.0, palette.accent_blue),
                column![
                    text(format!("Velo v{} is available", rel.version))
                        .size(13)
                        .font(FONT_SANS)
                        .color(palette.text_primary),
                    text(rel.asset_name.as_deref().unwrap_or("GitHub Releases page"))
                        .size(11.5)
                        .font(FONT_MONO)
                        .color(palette.text_secondary),
                ]
                .spacing(1)
                .width(Length::Fill),
                container(actions).width(Length::Shrink),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .into(),
        );
    }

    let version_card = grouped_card(update_rows, palette);

    column![
        section_title("General", palette),
        banner,
        subsection_label("Startup & Chrome", palette),
        startup_card,
        subsection_label("Updates & Build", palette),
        version_card,
    ]
    .spacing(14)
    .into()
}

fn appearance_panel(palette: GeistPalette, config: &AppConfig) -> Element<'_, Message> {
    let theme_card = grouped_card(
        vec![
            setting_row(
                "Navigation Layout",
                None,
                row![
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
                .spacing(6)
                .align_y(Alignment::Center)
                .into(),
                palette,
            ),
            setting_row(
                "Browser Chrome Theme",
                None,
                row![
                    option_pill(
                        "Zen Dark",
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
                .spacing(6)
                .align_y(Alignment::Center)
                .into(),
                palette,
            ),
            stacked_setting_row(
                "Website Color Scheme",
                Some("Keeps websites in their default light appearance even when Velo is Dark"),
                row![
                    option_pill(
                        "Default",
                        config.web_theme == WebThemePreference::Light,
                        Message::SetWebThemePreference(WebThemePreference::Light),
                        palette,
                    ),
                    option_pill(
                        "System",
                        config.web_theme == WebThemePreference::System,
                        Message::SetWebThemePreference(WebThemePreference::System),
                        palette,
                    ),
                    option_pill(
                        "Match UI",
                        config.web_theme == WebThemePreference::MatchBrowser,
                        Message::SetWebThemePreference(WebThemePreference::MatchBrowser),
                        palette,
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center)
                .into(),
                palette,
            ),
            toggle_row(
                "Show bottom-right RAM & FPS badge",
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

fn tabs_panel(palette: GeistPalette, config: &AppConfig) -> Element<'_, Message> {
    let soft_mins = config.suspension.soft_suspend_after_secs / 60;
    let discard_mins = config.suspension.discard_after_secs / 60;

    let card = grouped_card(
        vec![
            stacked_setting_row(
                "Stage 1 · SoftSleep (TrySuspend)",
                Some("Pauses idle tabs and drops their rendered frames"),
                row![
                    option_pill(
                        "1m",
                        soft_mins == 1,
                        Message::SetSoftSuspendMins(1),
                        palette
                    ),
                    option_pill(
                        "3m",
                        soft_mins == 3,
                        Message::SetSoftSuspendMins(3),
                        palette
                    ),
                    option_pill(
                        "5m",
                        soft_mins == 5,
                        Message::SetSoftSuspendMins(5),
                        palette
                    ),
                    option_pill(
                        "15m",
                        soft_mins == 15,
                        Message::SetSoftSuspendMins(15),
                        palette
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center)
                .into(),
                palette,
            ),
            stacked_setting_row(
                "Stage 2 · Hard Discard (page unloaded)",
                Some("Calls Controller::Close() on idle tabs until clicked"),
                row![
                    option_pill("5m", discard_mins == 5, Message::SetDiscardMins(5), palette),
                    option_pill(
                        "20m",
                        discard_mins == 20,
                        Message::SetDiscardMins(20),
                        palette
                    ),
                    option_pill(
                        "30m",
                        discard_mins == 30,
                        Message::SetDiscardMins(30),
                        palette
                    ),
                    option_pill(
                        "60m",
                        discard_mins == 60,
                        Message::SetDiscardMins(60),
                        palette
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center)
                .into(),
                palette,
            ),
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

fn search_panel(
    palette: GeistPalette,
    config: &AppConfig,
    engine: EngineBackendKind,
) -> Element<'_, Message> {
    let hint = if engine == EngineBackendKind::VeloNative
        && config.search_engine.for_velo_web() != config.search_engine
    {
        "velo-web cannot draw this engine's results yet, so searches open DuckDuckGo's HTML page"
    } else {
        "Used for non-URL omnibox and Command Palette searches"
    };
    let card = grouped_card(
        vec![setting_row(
            "Default Search Engine",
            Some(hint),
            row![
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
            .spacing(6)
            .align_y(Alignment::Center)
            .into(),
            palette,
        )],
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
    let tab_rows = vec![
        shortcut_row("New Tab", "Ctrl + T", palette),
        shortcut_row("Close Tab", "Ctrl + W / Ctrl + F4 / Middle Click", palette),
        shortcut_row("Reopen Closed Tab", "Ctrl + Shift + T", palette),
        shortcut_row("Jump to Tab 1 – 8", "Ctrl + 1 .. Ctrl + 8", palette),
        shortcut_row("Jump to Last Tab", "Ctrl + 9", palette),
        shortcut_row(
            "Next / Previous Tab",
            "Ctrl + Tab / Ctrl + PageDown / PageUp",
            palette,
        ),
    ];

    let nav_rows = vec![
        shortcut_row("Focus Address Bar", "Ctrl + L / Alt + D / F6", palette),
        shortcut_row("Command Palette & Search", "Ctrl + K / Ctrl + E", palette),
        shortcut_row("Back / Forward", "Alt + Left / Alt + Right", palette),
        shortcut_row("Homepage", "Alt + Home", palette),
        shortcut_row(
            "Reload / Hard Reload",
            "F5 / Ctrl + R / Ctrl + Shift + R",
            palette,
        ),
        shortcut_row("Find in Page / Print", "Ctrl + F / Ctrl + P", palette),
        shortcut_row(
            "Zoom In / Out / Reset",
            "Ctrl + + / Ctrl + - / Ctrl + 0",
            palette,
        ),
    ];

    let tool_rows = vec![
        shortcut_row("Bookmark Page", "Ctrl + D", palette),
        shortcut_row("Toggle Bookmarks Bar", "Ctrl + Shift + B", palette),
        shortcut_row(
            "History / Bookmarks",
            "Ctrl + H / Ctrl + Shift + O",
            palette,
        ),
        shortcut_row("Tab Search", "Ctrl + Shift + A", palette),
        shortcut_row("Downloads", "Ctrl + J", palette),
        shortcut_row("Extensions", "Ctrl + Shift + E", palette),
        shortcut_row("New Private Window", "Ctrl + Shift + N", palette),
        shortcut_row("Toggle Sidebar / Compact", "Ctrl + B / Alt + C", palette),
        shortcut_row("Switch Workspace 1 – 8", "Alt + 1 .. Alt + 8", palette),
        shortcut_row(
            "Split View (Toggle / H / V)",
            "Ctrl + Alt + S / H / V",
            palette,
        ),
        shortcut_row("Glance Link Preview", "Alt + Left Click", palette),
        shortcut_row("Fullscreen", "F11", palette),
        shortcut_row(
            "Developer Tools (Inspect)",
            "F12 / Ctrl + Shift + I / J / C",
            palette,
        ),
        shortcut_row("View Page Source", "Ctrl + U", palette),
        shortcut_row("Settings / Exit", "Ctrl + , / Ctrl + Shift + Q", palette),
    ];

    column![
        section_title("Shortcuts", palette),
        subsection_label("Tabs", palette),
        grouped_card(tab_rows, palette),
        subsection_label("Navigation & Page", palette),
        grouped_card(nav_rows, palette),
        subsection_label("Tools & Chrome", palette),
        grouped_card(tool_rows, palette),
    ]
    .spacing(14)
    .into()
}

fn memory_panel(
    palette: GeistPalette,
    config: &AppConfig,
    memory: MemorySnapshot,
) -> Element<'_, Message> {
    let limit = config.renderer_process_limit;
    let card = grouped_card(
        vec![
            stacked_setting_row(
                "WebView2 Renderer Process Limit",
                Some("Applies --renderer-process-limit on next launch (Eco caps at 2)"),
                row![
                    option_pill(
                        "1",
                        limit == 1,
                        Message::SetRendererProcessLimit(1),
                        palette
                    ),
                    option_pill(
                        "2",
                        limit == 2,
                        Message::SetRendererProcessLimit(2),
                        palette
                    ),
                    option_pill(
                        "3",
                        limit == 3,
                        Message::SetRendererProcessLimit(3),
                        palette
                    ),
                    option_pill(
                        "4",
                        limit == 4,
                        Message::SetRendererProcessLimit(4),
                        palette
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center)
                .into(),
                palette,
            ),
            row![
                text(format!(
                    "Current Working Set: {} MB (Chrome {} MB · WebView2 {} MB)",
                    memory.total_megabytes(),
                    memory.browser_megabytes(),
                    memory.engine_megabytes()
                ))
                .size(12)
                .font(FONT_MONO)
                .color(palette.text_secondary)
                .width(Length::Fill),
                option_pill("Trim Memory Now", true, Message::TrimMemoryNow, palette),
            ]
            .spacing(12)
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .into(),
            setting_row(
                "Immediate Background Tab Actions",
                None,
                row![
                    option_pill(
                        "Suspend Inactive",
                        false,
                        Message::SuspendInactiveTabs,
                        palette
                    ),
                    option_pill(
                        "Discard Inactive",
                        false,
                        Message::DiscardInactiveTabs,
                        palette
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center)
                .into(),
                palette,
            ),
        ],
        palette,
    );

    column![
        section_title("Memory & Engine", palette),
        subsection_label("Process Limits & Win32 Working Set", palette),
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
        vec![
            setting_row(
                "Local SQLite (WAL) Storage",
                Some(db_path_display),
                option_pill("Clear History", false, Message::ClearHistory, palette),
                palette,
            ),
            setting_row(
                "Clear Browsing Data",
                Some(
                    "Clears history, saved session, downloads, cookies, and cache of both engines",
                ),
                option_pill(
                    "Clear Browsing Data",
                    false,
                    Message::ClearBrowsingData,
                    palette,
                ),
                palette,
            ),
            setting_row(
                "Reset Browser",
                Some("Resets all settings, tabs, history, and site data to a clean first launch"),
                option_pill("Reset Browser", false, Message::ResetBrowser, palette),
                palette,
            ),
        ],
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

#[allow(clippy::too_many_arguments)]
fn import_panel<'a>(
    palette: GeistPalette,
    profiles: &'a [DetectedBrowserProfile],
    selected_idx: usize,
    options: ImportOptions,
    in_progress: bool,
    report: Option<&'a ImportReport>,
    status_banner: Option<&'a str>,
    emails: &'a [ImportedEmail],
    accounts: &'a [SavedAccount],
    accounts_search: &'a str,
    emails_visible_limit: usize,
    accounts_visible_limit: usize,
) -> Element<'a, Message> {
    let mut root_col = column![section_title("Import & Accounts", palette)].spacing(14);

    if let Some(banner_msg) = status_banner {
        let banner = grouped_card(
            vec![
                row![
                    icons::view(Icon::Check, 15.0, palette.accent_blue),
                    text(banner_msg)
                        .size(12.5)
                        .font(FONT_SANS)
                        .color(palette.text_primary),
                ]
                .spacing(10)
                .align_y(Alignment::Center)
                .into(),
            ],
            palette,
        );
        root_col = root_col.push(banner);
    }

    if let Some(rep) = report {
        let mut rep_rows: Vec<Element<'a, Message>> = vec![
            row![
                icons::view(Icon::Check, 15.0, palette.accent_blue),
                column![
                    text(format!("Imported from {}", rep.source_label))
                        .size(13)
                        .font(FONT_SANS)
                        .color(palette.text_primary),
                    text(format!(
                        "{} history · {} bookmarks · {} emails · {} accounts{}",
                        rep.history_imported,
                        rep.bookmarks_imported,
                        rep.emails_imported,
                        rep.accounts_imported,
                        if rep.passwords_imported > 0 {
                            format!(" · {} DPAPI passwords", rep.passwords_imported)
                        } else {
                            String::new()
                        }
                    ))
                    .size(11.5)
                    .font(FONT_MONO)
                    .color(palette.text_secondary),
                ]
                .spacing(2),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .into(),
        ];

        for warning in &rep.warnings {
            rep_rows.push(
                text(warning.as_str())
                    .size(11.5)
                    .font(FONT_SANS)
                    .color(palette.text_secondary)
                    .into(),
            );
        }
        root_col = root_col.push(grouped_card(rep_rows, palette));
    }

    // 1. Detected Chrome / Edge / Brave Profiles
    let mut profile_rows: Vec<Element<'a, Message>> = vec![setting_row(
        "Detected Local Browser Profiles",
        Some("Reads safe temp copies so you can migrate even while Chrome is open"),
        option_pill("Rescan", false, Message::RescanBrowserProfiles, palette),
        palette,
    )];

    if profiles.is_empty() {
        profile_rows.push(
            text("No local Chrome, Edge, or Brave profiles found under %LOCALAPPDATA%.")
                .size(12)
                .font(FONT_SANS)
                .color(palette.text_secondary)
                .into(),
        );
    } else {
        for (idx, prof) in profiles.iter().enumerate() {
            let is_selected = idx == selected_idx;
            let mut tags = Vec::new();
            if prof.has_history {
                tags.push("History");
            }
            if prof.has_bookmarks {
                tags.push("Bookmarks");
            }
            if prof.has_logins || prof.has_web_data {
                tags.push("Emails & Accounts");
            }
            let detail = match &prof.google_email {
                Some(mail) => format!("{mail} · {}", tags.join(", ")),
                None => format!("{} · {}", prof.profile_dir, tags.join(", ")),
            };

            profile_rows.push(
                row![
                    column![
                        text(format!(
                            "{} · {}",
                            prof.browser.display_name(),
                            prof.display_name
                        ))
                        .size(13)
                        .font(FONT_SANS)
                        .color(palette.text_primary),
                        text(detail)
                            .size(11.5)
                            .font(FONT_MONO)
                            .color(palette.text_secondary),
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    option_pill(
                        if is_selected { "Selected" } else { "Select" },
                        is_selected,
                        Message::SelectBrowserProfile(idx),
                        palette,
                    ),
                ]
                .spacing(12)
                .align_y(Alignment::Center)
                .width(Length::Fill)
                .into(),
            );
        }
    }

    root_col = root_col.push(subsection_label("1. Source Profile", palette));
    root_col = root_col.push(grouped_card(profile_rows, palette));

    // 2. What to import + Run button
    let can_import = !profiles.is_empty()
        && !in_progress
        && (options.history || options.bookmarks || options.emails_and_accounts);

    let import_btn = button(
        row![
            icons::view(
                Icon::Upload,
                13.5,
                if can_import {
                    Color::WHITE
                } else {
                    palette.text_secondary
                }
            ),
            text(if in_progress {
                "Importing from profile..."
            } else {
                "Import Selected Data"
            })
            .size(12.5)
            .font(FONT_SANS),
        ]
        .spacing(7)
        .align_y(Alignment::Center),
    )
    .padding([7, 14])
    .on_press_maybe(can_import.then_some(Message::RunChromeProfileImport))
    .style(move |_, status| pill_button_style(palette, can_import, status));

    let mut action_btns = row![].spacing(8).align_y(Alignment::Center);
    if profiles.len() > 1 {
        let all_btn = button(text("Import All Profiles").size(12).font(FONT_SANS))
            .padding([7, 12])
            .on_press_maybe(can_import.then_some(Message::RunChromeImportAllProfiles))
            .style(move |_, status| pill_button_style(palette, false, status));
        action_btns = action_btns.push(all_btn);
    }
    action_btns = action_btns.push(import_btn);

    let options_card = grouped_card(
        vec![
            toggle_row(
                "Browsing History & Chrome Top Sites (searchable in Ctrl+K & New Tab)",
                options.history,
                Message::ToggleImportHistory,
                palette,
            ),
            toggle_row(
                "Bookmarks & Chrome New Tab Shortcuts",
                options.bookmarks,
                Message::ToggleImportBookmarks,
                palette,
            ),
            toggle_row(
                "Emails & Saved Accounts (Login Data, Account Logins, Preferences & Autofill)",
                options.emails_and_accounts,
                Message::ToggleImportEmailsAccounts,
                palette,
            ),
            column![
                text("Chrome encrypts live session cookies with Windows App-Bound protection. Use your imported emails below to sign in once in Velo.")
                    .size(11.5)
                    .font(FONT_SANS)
                    .color(palette.text_secondary)
                    .width(Length::Fill),
                row![Space::new().width(Length::Fill), action_btns]
                    .align_y(Alignment::Center)
                    .width(Length::Fill),
            ]
            .spacing(10)
            .width(Length::Fill)
            .into(),
        ],
        palette,
    );

    root_col = root_col.push(subsection_label("2. Migration Options", palette));
    root_col = root_col.push(options_card);

    // 3. Official Chrome Passwords CSV import (DPAPI encrypted in Velo)
    let csv_card = grouped_card(
        vec![row![
            icons::view(Icon::Key, 16.0, palette.accent_blue),
            column![
                text("Import Passwords from Chrome CSV (Encrypted with Windows DPAPI)")
                    .size(13)
                    .font(FONT_SANS)
                    .color(palette.text_primary),
                text("In Chrome open chrome://password-manager/settings -> Export passwords, then select the .csv file here.")
                    .size(11.5)
                    .font(FONT_SANS)
                    .color(palette.text_secondary),
            ]
            .spacing(2)
            .width(Length::Fill),
            option_pill(
                "Import CSV...",
                false,
                Message::StartChromeCsvImport,
                palette,
            ),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .into()],
        palette,
    );

    root_col = root_col.push(subsection_label("3. Passwords CSV (Optional)", palette));
    root_col = root_col.push(csv_card);

    // 4. Imported Email Addresses + Quick Webmail Launch
    let mut email_rows: Vec<Element<'a, Message>> = Vec::new();
    if emails.is_empty() {
        email_rows.push(
            text("No emails imported yet. Run a Chrome import above to gather your Google, autofill, and login email addresses.")
                .size(12)
                .font(FONT_SANS)
                .color(palette.text_secondary)
                .into(),
        );
    } else {
        let shown_emails = emails.len().min(emails_visible_limit.max(1));
        for item in emails.iter().take(shown_emails) {
            let email_for_copy = item.email.clone();
            let gmail_url = format!(
                "https://accounts.google.com/AccountChooser?Email={}&continue=https://mail.google.com/mail/",
                item.email
            );
            let is_outlook = item.email.ends_with("@outlook.com")
                || item.email.ends_with("@hotmail.com")
                || item.email.ends_with("@live.com");
            let mail_url = if is_outlook {
                String::from("https://outlook.live.com/mail/")
            } else {
                gmail_url
            };
            let mail_btn_label = if is_outlook { "Outlook" } else { "Gmail" };

            email_rows.push(
                row![
                    icons::view(Icon::Mail, 14.0, palette.text_secondary),
                    column![
                        text(&item.email)
                            .size(12.5)
                            .font(FONT_MONO)
                            .color(palette.text_primary),
                        text(format!("{} · {}", item.source, item.label))
                            .size(11)
                            .font(FONT_SANS)
                            .color(palette.text_secondary),
                    ]
                    .spacing(1),
                    Space::new().width(Length::Fill),
                    button(
                        row![
                            icons::view(Icon::Copy, 11.5, palette.text_secondary),
                            text("Copy").size(12).font(FONT_SANS),
                        ]
                        .spacing(5)
                        .align_y(Alignment::Center),
                    )
                    .padding([6, 11])
                    .on_press(Message::CopyToClipboard {
                        label: format!("email {}", item.email),
                        text: email_for_copy,
                    })
                    .style(move |_, status| pill_button_style(palette, false, status)),
                    option_pill(
                        mail_btn_label,
                        true,
                        Message::OpenUrlInNewTab(mail_url),
                        palette,
                    ),
                    button(icons::view(Icon::Close, 11.0, palette.text_secondary))
                        .padding([5, 6])
                        .on_press(Message::DeleteImportedEmail(item.id))
                        .style(move |_, status| pill_button_style(palette, false, status)),
                ]
                .spacing(6)
                .align_y(Alignment::Center)
                .into(),
            );
        }
        if emails.len() > shown_emails {
            let remaining = emails.len() - shown_emails;
            email_rows.push(
                container(
                    button(
                        text(format!("Show more emails ({remaining} remaining)"))
                            .size(12)
                            .font(FONT_SANS),
                    )
                    .padding([6, 14])
                    .on_press(Message::LoadMoreEmails)
                    .style(move |_, status| pill_button_style(palette, false, status)),
                )
                .width(Length::Fill)
                .align_x(Alignment::Center)
                .into(),
            );
        }
    }

    root_col = root_col.push(subsection_label(
        "Imported Emails & Quick Mail Sign-In",
        palette,
    ));
    root_col = root_col.push(grouped_card(email_rows, palette));

    // 5. Saved Accounts Directory
    let mut account_rows: Vec<Element<'a, Message>> = vec![
        row![
            icons::view(Icon::Search, 13.5, palette.text_secondary),
            text_input("Filter saved accounts by site or email...", accounts_search)
                .on_input(Message::AccountsSearchChanged)
                .font(FONT_SANS)
                .size(12.5)
                .padding([6, 8])
                .width(Length::Fill)
                .style(move |_, status| input_style(palette, true, status)),
            option_pill("Clear All", false, Message::ClearImportedAccounts, palette,),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .into(),
    ];

    if accounts.is_empty() {
        account_rows.push(
            text("No saved accounts match this filter yet.")
                .size(12)
                .font(FONT_SANS)
                .color(palette.text_secondary)
                .into(),
        );
    } else {
        let shown_accounts = accounts.len().min(accounts_visible_limit.max(1));
        for acc in accounts.iter().take(shown_accounts) {
            let host = short_host(&acc.origin_url);
            let open_url = acc.origin_url.clone();
            let user_copy = acc.username.clone();
            let user_label = format!("username {}", acc.username);

            let mut acc_row = row![
                column![
                    text(host)
                        .size(12.5)
                        .font(FONT_SANS)
                        .color(palette.text_primary),
                    text(&acc.username)
                        .size(11.5)
                        .font(FONT_MONO)
                        .color(palette.text_secondary),
                ]
                .spacing(1),
                Space::new().width(Length::Fill),
                button(
                    row![
                        icons::view(Icon::Copy, 11.5, palette.text_secondary),
                        text("Copy User").size(12).font(FONT_SANS),
                    ]
                    .spacing(5)
                    .align_y(Alignment::Center),
                )
                .padding([6, 11])
                .on_press(Message::CopyToClipboard {
                    label: user_label,
                    text: user_copy,
                })
                .style(move |_, status| pill_button_style(palette, false, status)),
            ]
            .spacing(6)
            .align_y(Alignment::Center);

            if acc.has_password {
                acc_row = acc_row.push(option_pill(
                    "Copy Pass",
                    true,
                    Message::CopyAccountPassword(acc.id),
                    palette,
                ));
            }

            acc_row = acc_row
                .push(option_pill(
                    "Open",
                    false,
                    Message::OpenUrlInNewTab(open_url),
                    palette,
                ))
                .push(
                    button(icons::view(Icon::Close, 11.0, palette.text_secondary))
                        .padding([5, 6])
                        .on_press(Message::DeleteSavedAccount(acc.id))
                        .style(move |_, status| pill_button_style(palette, false, status)),
                );

            account_rows.push(acc_row.into());
        }
        if accounts.len() > shown_accounts {
            let remaining = accounts.len() - shown_accounts;
            account_rows.push(
                container(
                    button(
                        text(format!("Show more accounts ({remaining} remaining)"))
                            .size(12)
                            .font(FONT_SANS),
                    )
                    .padding([6, 14])
                    .on_press(Message::LoadMoreAccounts)
                    .style(move |_, status| pill_button_style(palette, false, status)),
                )
                .width(Length::Fill)
                .align_x(Alignment::Center)
                .into(),
            );
        }
    }

    root_col = root_col.push(subsection_label("Saved Site Accounts", palette));
    root_col = root_col.push(grouped_card(account_rows, palette));

    root_col.into()
}

fn short_host(url: &str) -> String {
    let stripped = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let host = stripped.split('/').next().unwrap_or(stripped);
    host.strip_prefix("www.").unwrap_or(host).to_owned()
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

fn grouped_card(rows: Vec<Element<'_, Message>>, palette: GeistPalette) -> Element<'_, Message> {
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

fn setting_row<'a>(
    title: &'a str,
    subtitle: Option<&'a str>,
    control: Element<'a, Message>,
    palette: GeistPalette,
) -> Element<'a, Message> {
    let mut left = column![
        text(title)
            .size(13)
            .font(FONT_SANS)
            .color(palette.text_primary),
    ]
    .spacing(2)
    .width(Length::Fill);
    if let Some(sub) = subtitle {
        left = left.push(
            text(sub)
                .size(11.5)
                .font(FONT_SANS)
                .color(palette.text_secondary),
        );
    }
    row![left, container(control).width(Length::Shrink)]
        .spacing(14)
        .align_y(Alignment::Center)
        .width(Length::Fill)
        .into()
}

fn stacked_setting_row<'a>(
    title: &'a str,
    subtitle: Option<&'a str>,
    control: Element<'a, Message>,
    palette: GeistPalette,
) -> Element<'a, Message> {
    let mut col = column![
        text(title)
            .size(13)
            .font(FONT_SANS)
            .color(palette.text_primary),
    ]
    .spacing(4)
    .width(Length::Fill);
    if let Some(sub) = subtitle {
        col = col.push(
            text(sub)
                .size(11.5)
                .font(FONT_SANS)
                .color(palette.text_secondary),
        );
    }
    col.push(
        container(control)
            .padding(Padding {
                top: 4.0,
                right: 0.0,
                bottom: 0.0,
                left: 0.0,
            })
            .width(Length::Shrink),
    )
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
            .color(palette.text_primary)
            .width(Length::Fill),
        container(toggle_switch(is_on, msg, palette)).width(Length::Shrink),
    ]
    .spacing(14)
    .align_y(Alignment::Center)
    .width(Length::Fill)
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
    button(
        text(label)
            .size(12)
            .font(FONT_SANS)
            .wrapping(text::Wrapping::None),
    )
    .width(Length::Shrink)
    .padding([6, 12])
    .on_press(msg)
    .style(move |_, status| pill_button_style(palette, selected, status))
    .into()
}
