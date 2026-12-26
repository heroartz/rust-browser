//! Zen Browser-inspired `[•••]` App Menu docked side panel (`292px` wide).
//!
//! Renders cleanly beside the live WebView2 page (via Win32 viewport inset) so
//! clicking `[•••]` NEVER blanks out or hides the active webpage!

use crate::anim::{lerp, with_alpha};
use crate::app::Message;
use crate::icons::{self, Icon};
use crate::theme::{
    FONT_MONO, FONT_SANS, GeistPalette, box_style, hairline_style, palette_row_style,
    pill_button_style,
};
use iced::widget::{Space, button, column, container, row, scrollable, text};
use iced::{Alignment, Element, Length, Padding};
use velo_core::{LayoutMode, ThemeMode};

/// Exact logical width reserved for the docked `[•••]` menu panel.
pub const MENU_PANEL_WIDTH: i32 = 292;

pub fn view_panel(
    palette: GeistPalette,
    theme_mode: ThemeMode,
    layout_mode: LayoutMode,
    app_ram_mb: u64,
    adblock_enabled: bool,
    open_t: f32,
) -> Element<'static, Message> {
    let t = open_t.clamp(0.0, 1.0);
    let top_slide = if t >= 0.999 { 0.0 } else { lerp(5.0, 0.0, t) };
    let palette = if t >= 0.999 {
        palette
    } else {
        let mut anim_palette = palette;
        anim_palette.text_primary = with_alpha(palette.text_primary, lerp(0.55, 1.0, t));
        anim_palette.text_secondary = with_alpha(palette.text_secondary, lerp(0.55, 1.0, t));
        anim_palette
    };
    let header = container(
        row![
            text("Menu")
                .size(12.5)
                .font(FONT_SANS)
                .color(palette.text_secondary),
            Space::new().width(Length::Fill),
            button(icons::view(Icon::Close, 12.0, palette.text_secondary))
                .padding([4, 6])
                .on_press(Message::ToggleAppMenu)
                .style(move |_, status| palette_row_style(palette, false, status)),
        ]
        .align_y(Alignment::Center),
    )
    .padding(Padding {
        top: 6.0,
        right: 8.0,
        bottom: 4.0,
        left: 12.0,
    });

    let group_tabs = column![
        menu_row(
            Icon::Plus,
            "New Tab",
            Some("Ctrl+T"),
            false,
            Message::NewTab,
            palette
        ),
        menu_row(
            Icon::Incognito,
            "New Private Window",
            Some("Ctrl+Shift+N"),
            false,
            Message::NewPrivateWindow,
            palette,
        ),
        menu_row(
            Icon::Search,
            "Command Palette",
            Some("Ctrl+K"),
            false,
            Message::TogglePalette,
            palette,
        ),
        menu_row(
            Icon::Columns,
            "Toggle Split View",
            Some("Ctrl+Alt+S"),
            false,
            Message::ToggleSplitView,
            palette,
        ),
        menu_row(
            Icon::Sidebar,
            "Toggle Compact Mode",
            Some("Alt+C"),
            false,
            Message::ToggleCompactMode,
            palette,
        ),
        menu_row(
            Icon::History,
            "Reopen Closed Tab",
            Some("Ctrl+Shift+T"),
            false,
            Message::ReopenClosedTab,
            palette,
        ),
        menu_row(
            Icon::Maximize,
            "Fullscreen",
            Some("F11"),
            false,
            Message::ToggleFullscreen,
            palette,
        ),
    ]
    .spacing(2);

    let layout_bar = container(
        row![
            text("Layout")
                .size(12.5)
                .font(FONT_SANS)
                .color(palette.text_primary),
            Space::new().width(Length::Fill),
            button(text("Zen").size(11).font(FONT_SANS))
                .padding([4, 10])
                .on_press(Message::SetLayoutMode(LayoutMode::ZenSidebar))
                .style(move |_, status| pill_button_style(
                    palette,
                    layout_mode == LayoutMode::ZenSidebar,
                    status
                )),
            button(text("Chrome").size(11).font(FONT_SANS))
                .padding([4, 10])
                .on_press(Message::SetLayoutMode(LayoutMode::ClassicTop))
                .style(move |_, status| pill_button_style(
                    palette,
                    layout_mode == LayoutMode::ClassicTop,
                    status
                )),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    )
    .padding([5, 10]);

    let group_library = column![
        menu_row(
            Icon::History,
            "History",
            Some("Ctrl+H"),
            false,
            Message::OpenHistory,
            palette,
        ),
        menu_row(
            Icon::Bookmark,
            "Bookmarks",
            Some("Ctrl+Shift+O"),
            false,
            Message::OpenBookmarksPage,
            palette,
        ),
        menu_row(
            Icon::StarFilled,
            "Bookmarks Bar",
            Some("Ctrl+Shift+B"),
            false,
            Message::ToggleBookmarksBar,
            palette,
        ),
        menu_row(
            Icon::Download,
            "Downloads",
            Some("Ctrl+J"),
            false,
            Message::OpenDownloadsPage,
            palette,
        ),
        menu_row(
            Icon::Puzzle,
            "Extensions",
            Some("Ctrl+Shift+E"),
            false,
            Message::OpenExtensionsPage,
            palette,
        ),
        menu_row(
            Icon::Upload,
            "Import from Chrome",
            None,
            true,
            Message::OpenImportSettings,
            palette,
        ),
        menu_row(
            if adblock_enabled {
                Icon::Shield
            } else {
                Icon::ShieldOff
            },
            if adblock_enabled {
                "Adblock Shield: On"
            } else {
                "Adblock Shield: Off"
            },
            None,
            false,
            Message::ToggleAdblockGlobal,
            palette,
        ),
    ]
    .spacing(2);

    let group_memory = column![
        menu_row(
            Icon::Moon,
            "Suspend Inactive Tabs",
            None,
            false,
            Message::SuspendInactiveTabs,
            palette,
        ),
        menu_row(
            Icon::Trash,
            "Discard Inactive Tabs",
            None,
            false,
            Message::DiscardInactiveTabs,
            palette,
        ),
        menu_row(
            Icon::Cpu,
            "Trim Memory Now",
            None,
            false,
            Message::TrimMemoryNow,
            palette,
        ),
    ]
    .spacing(2);

    let inline_bar = container(
        row![
            text("Theme")
                .size(12.5)
                .font(FONT_SANS)
                .color(palette.text_primary),
            Space::new().width(Length::Fill),
            button(text("Dark").size(11).font(FONT_SANS))
                .padding([4, 9])
                .on_press(Message::SetTheme(ThemeMode::Dark))
                .style(move |_, status| pill_button_style(
                    palette,
                    theme_mode == ThemeMode::Dark,
                    status
                )),
            button(text("Light").size(11).font(FONT_SANS))
                .padding([4, 9])
                .on_press(Message::SetTheme(ThemeMode::Light))
                .style(move |_, status| pill_button_style(
                    palette,
                    theme_mode == ThemeMode::Light,
                    status
                )),
            text(format!("{app_ram_mb} MB"))
                .size(11)
                .font(FONT_MONO)
                .color(palette.text_secondary),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    )
    .padding([5, 10]);

    let group_settings = column![
        menu_row(
            Icon::Settings,
            "Settings",
            Some("Ctrl+,"),
            false,
            Message::NavigateCurrent(String::from("velo://settings")),
            palette,
        ),
        menu_row(
            Icon::Info,
            "About Velo",
            None,
            true,
            Message::NavigateCurrent(String::from("velo://about")),
            palette,
        ),
    ]
    .spacing(2);

    let exit_row = menu_row(
        Icon::Close,
        "Exit",
        Some("Ctrl+Shift+Q"),
        false,
        Message::Close,
        palette,
    );

    let inner = scrollable(
        column![
            Space::new().height(Length::Fixed(top_slide)),
            header,
            sep(palette),
            group_tabs,
            sep(palette),
            layout_bar,
            sep(palette),
            group_library,
            sep(palette),
            group_memory,
            sep(palette),
            inline_bar,
            sep(palette),
            group_settings,
            sep(palette),
            exit_row,
        ]
        .spacing(4)
        .padding([6, 8]),
    )
    .height(Length::Fill);

    container(inner)
        .width(Length::Fixed(MENU_PANEL_WIDTH as f32))
        .height(Length::Fill)
        .style(move |_| box_style(palette.bg_surface, palette.border, 1.0, 0.0))
        .into()
}

fn menu_row(
    icon: Icon,
    label: &'static str,
    shortcut: Option<&'static str>,
    chevron: bool,
    msg: Message,
    palette: GeistPalette,
) -> Element<'static, Message> {
    let mut r = row![
        icons::view(icon, 14.0, palette.text_secondary),
        text(label)
            .size(12.5)
            .font(FONT_SANS)
            .color(palette.text_primary),
        Space::new().width(Length::Fill),
    ]
    .spacing(11)
    .align_y(Alignment::Center);

    if let Some(sc) = shortcut {
        r = r.push(
            text(sc)
                .size(11)
                .font(FONT_MONO)
                .color(palette.text_secondary),
        );
    } else if chevron {
        r = r.push(icons::view(
            Icon::ChevronRight,
            12.0,
            palette.text_secondary,
        ));
    }

    button(r.padding(Padding::from([7, 10])))
        .width(Length::Fill)
        .padding(0)
        .on_press(msg)
        .style(move |_, status| palette_row_style(palette, false, status))
        .into()
}

fn sep(palette: GeistPalette) -> Element<'static, Message> {
    container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
        .width(Length::Fill)
        .height(Length::Fixed(1.0))
        .style(move |_| hairline_style(palette))
        .into()
}
