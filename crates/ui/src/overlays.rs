//! Zero-Z-order-conflict docked overlays and lightweight browser bars:
//! - Tab Right-Click Context Menu (`256px` docked panel)
//! - Site Info, Adblock Whitelist, Zoom & Cookie Clear Popover (`292px` docked panel)
//! - In-Page Find Bar (`Ctrl+F`, `38px` top strip right above WebView2)
//! - Zen Glance Preview Header Strip (`36px` top strip above pooled Glance WebView2)
//! - Split View Focused-Pane Control Strip (`28px`)
//! - Chrome-Style Bookmarks Bar (`Ctrl+Shift+B`, `28px`)

use crate::app::Message;
use crate::icons::{self, Icon};
use crate::theme::{
    FONT_MONO, FONT_SANS, GeistPalette, box_style, hairline_style, icon_button_style, input_style,
    palette_row_style, pill_button_style,
};
use iced::widget::{
    Id, Space, button, column, container, mouse_area, row, scrollable, text, text_input,
};
use iced::{Alignment, Color, Element, Length};
use velo_core::{
    Bookmark, ExtensionRecord, SplitOrientation, SplitPane, SplitViewState, TabGroup,
    TabGroupColor, TabMeta, Workspace, filter_extensions_for_mode,
};

pub const CONTEXT_PANEL_WIDTH: i32 = 256;
pub const SITE_INFO_PANEL_WIDTH: i32 = 292;
pub const INCOGNITO_PANEL_WIDTH: i32 = 276;
pub const EXTENSIONS_PANEL_WIDTH: i32 = 296;
pub const FIND_BAR_HEIGHT: i32 = 38;
pub const GLANCE_BAR_HEIGHT: i32 = 36;
pub const SPLIT_BAR_HEIGHT: i32 = 28;
pub const BOOKMARKS_BAR_HEIGHT: i32 = 28;
pub const UPDATE_BANNER_HEIGHT: i32 = 34;
pub const EXT_POPUP_BAR_HEIGHT: i32 = 34;
pub const FIND_INPUT_ID: &str = "velo_find_input";

/// Address bar badge for a site that runs in WebView2 because it needs Widevine/PlayReady.
pub fn drm_badge(palette: GeistPalette) -> Element<'static, Message> {
    container(
        text("DRM")
            .size(9.5)
            .font(FONT_MONO)
            .color(palette.accent_blue),
    )
    .padding([2, 6])
    .style(move |_| box_style(Color::TRANSPARENT, palette.accent_blue, 1.0, 4.0))
    .into()
}

/// Renders the slim header strip above the pooled Chrome Extension popup WebView2 panel.
#[must_use]
pub fn extension_popup_header(
    palette: GeistPalette,
    ext_name: &str,
    options_url: Option<String>,
) -> Element<'_, Message> {
    let mut header_row = row![
        icons::view(Icon::Puzzle, 13.0, palette.accent_blue),
        text(short_label(ext_name, 26))
            .size(12)
            .font(FONT_SANS)
            .color(palette.text_primary)
            .width(Length::Fill)
            .wrapping(text::Wrapping::None),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .padding([0, 10]);

    if let Some(opts) = options_url {
        header_row = header_row.push(
            button(
                text("Options")
                    .size(11)
                    .font(FONT_SANS)
                    .wrapping(text::Wrapping::None),
            )
            .width(Length::Shrink)
            .padding([3, 8])
            .on_press(Message::OpenUrlInNewTab(opts))
            .style(move |_, status| icon_button_style(palette, status)),
        );
    }

    header_row = header_row.push(
        button(icons::view(Icon::Close, 12.0, palette.text_secondary))
            .padding([4, 6])
            .on_press(Message::CloseExtensionPopup)
            .style(move |_, status| icon_button_style(palette, status)),
    );

    column![
        container(header_row)
            .width(Length::Fill)
            .height(Length::Fixed((EXT_POPUP_BAR_HEIGHT - 1) as f32))
            .align_y(Alignment::Center)
            .style(move |_| box_style(palette.bg_surface, Color::TRANSPARENT, 0.0, 0.0)),
        container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
            .style(move |_| hairline_style(palette)),
    ]
    .width(Length::Fill)
    .height(Length::Fixed(EXT_POPUP_BAR_HEIGHT as f32))
    .into()
}

/// Renders the Chrome-style Incognito summary popover when clicking the permanent "Gizli" pill.
#[must_use]
pub fn incognito_popover_panel(
    palette: GeistPalette,
    tab_count: usize,
) -> Element<'static, Message> {
    let body = column![
        row![
            icons::view(Icon::Incognito, 16.0, palette.accent_blue),
            text("Gizli moddasınız")
                .size(13.5)
                .font(FONT_SANS)
                .color(palette.text_primary)
                .width(Length::Fill),
            button(icons::view(Icon::Close, 11.5, palette.text_secondary))
                .padding([3, 5])
                .on_press(Message::ToggleIncognitoPopover)
                .style(move |_, status| icon_button_style(palette, status)),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .width(Length::Fill),
        text(format!(
            "{tab_count} gizli sekme açık. Bu oturumun geçmişi, çerezleri ve site verileri cihazda saklanmaz."
        ))
        .size(11.5)
        .font(FONT_SANS)
        .color(palette.text_secondary),
        container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
            .style(move |_| hairline_style(palette)),
        button(
            row![
                icons::view(Icon::Close, 12.0, Color::WHITE),
                text("Gizli oturumu kapat")
                    .size(12)
                    .font(FONT_SANS)
                    .wrapping(text::Wrapping::None),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .width(Length::Fill)
        .padding([7, 12])
        .on_press(Message::Close)
        .style(move |_, status| pill_button_style(palette, true, status)),
    ]
    .spacing(10)
    .padding([12, 12]);

    container(body)
        .width(Length::Fixed(INCOGNITO_PANEL_WIDTH as f32))
        .height(Length::Fill)
        .style(move |_| box_style(palette.bg_surface, palette.border, 1.0, 0.0))
        .into()
}

/// Renders the docked Extensions puzzle popover listing active extensions & pin toggles.
#[must_use]
pub fn extensions_popover_panel(
    palette: GeistPalette,
    extensions: &[ExtensionRecord],
    in_private: bool,
) -> Element<'_, Message> {
    let active_exts = filter_extensions_for_mode(extensions, in_private);
    let mut list = column![].spacing(4).width(Length::Fill);

    if active_exts.is_empty() {
        list = list.push(
            text(if in_private {
                "Gizli modda izin verilen eklenti yok."
            } else {
                "Henüz etkin Chrome eklentisi yok."
            })
            .size(12)
            .font(FONT_SANS)
            .color(palette.text_secondary),
        );
    } else {
        for ext in active_exts {
            let id_trigger = ext.id.clone();
            let id_pin = ext.id.clone();
            let pin_tint = if ext.pinned_to_toolbar {
                palette.accent_blue
            } else {
                palette.text_secondary
            };
            list = list.push(
                row![
                    button(
                        row![
                            icons::view(Icon::Puzzle, 13.0, palette.accent_blue),
                            text(short_label(&ext.name, 22))
                                .size(12)
                                .font(FONT_SANS)
                                .color(palette.text_primary)
                                .wrapping(text::Wrapping::None),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                    )
                    .width(Length::Fill)
                    .padding([6, 8])
                    .on_press(Message::TriggerExtensionAction(id_trigger))
                    .style(move |_, status| palette_row_style(palette, false, status)),
                    button(icons::view(Icon::Pin, 12.0, pin_tint))
                        .padding([5, 6])
                        .on_press(Message::ToggleExtensionPinned(id_pin))
                        .style(move |_, status| icon_button_style(palette, status)),
                ]
                .spacing(4)
                .align_y(Alignment::Center)
                .width(Length::Fill),
            );
        }
    }

    let body = column![
        row![
            icons::view(Icon::Puzzle, 14.0, palette.accent_blue),
            text("Extensions")
                .size(13)
                .font(FONT_SANS)
                .color(palette.text_primary)
                .width(Length::Fill),
            button(icons::view(Icon::Close, 11.5, palette.text_secondary))
                .padding([3, 5])
                .on_press(Message::ToggleExtensionsPopover)
                .style(move |_, status| icon_button_style(palette, status)),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .width(Length::Fill),
        container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
            .style(move |_| hairline_style(palette)),
        scrollable(list).height(Length::Fill),
        container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
            .style(move |_| hairline_style(palette)),
        button(
            row![
                icons::view(Icon::Settings, 12.5, palette.text_secondary),
                text("Manage Extensions")
                    .size(12)
                    .font(FONT_SANS)
                    .color(palette.text_primary),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .width(Length::Fill)
        .padding([7, 10])
        .on_press(Message::OpenExtensionsPage)
        .style(move |_, status| pill_button_style(palette, false, status)),
    ]
    .spacing(8)
    .padding([12, 12]);

    container(body)
        .width(Length::Fixed(EXTENSIONS_PANEL_WIDTH as f32))
        .height(Length::Fill)
        .style(move |_| box_style(palette.bg_surface, palette.border, 1.0, 0.0))
        .into()
}

/// Renders a minimalist, zero-Z-order-conflict single-line automatic update bar
/// positioned directly above the WebView2 viewport (visible in both Classic Top and Zen Sidebar).
#[must_use]
pub fn update_banner(
    palette: GeistPalette,
    version: &str,
    can_install: bool,
    installing: bool,
    download_percent: Option<u8>,
) -> Element<'_, Message> {
    let status_label = if installing {
        match download_percent {
            Some(pct) if pct < 100 => format!("Velo v{version} indiriliyor... %{pct}"),
            Some(_) => format!("Velo v{version} SHA-256 doğrulanıyor..."),
            None => format!("Velo v{version} hazırlanıyor..."),
        }
    } else {
        format!("Velo v{version} hazır")
    };

    let primary_label = if installing {
        "Yükleniyor..."
    } else if can_install {
        "Güncelle"
    } else {
        "İndir"
    };

    let primary_btn = button(
        text(primary_label)
            .size(11.5)
            .font(FONT_SANS)
            .wrapping(text::Wrapping::None),
    )
    .width(Length::Shrink)
    .padding([3, 10])
    .on_press_maybe((!installing).then_some(if can_install {
        Message::InstallVerifiedUpdate
    } else {
        Message::OpenUpdateDownload
    }))
    .style(move |_, status| pill_button_style(palette, true, status));

    let notes_btn = button(
        text("Notlar")
            .size(11.5)
            .font(FONT_SANS)
            .wrapping(text::Wrapping::None),
    )
    .width(Length::Shrink)
    .padding([3, 9])
    .on_press(Message::OpenUpdateDownload)
    .style(move |_, status| pill_button_style(palette, false, status));

    let close_btn = button(
        text("Kapat")
            .size(11.5)
            .font(FONT_SANS)
            .wrapping(text::Wrapping::None),
    )
    .width(Length::Shrink)
    .padding([3, 8])
    .on_press(Message::DismissUpdateNotification)
    .style(move |_, status| icon_button_style(palette, status));

    column![
        container(
            row![
                icons::view(Icon::Upload, 13.0, palette.accent_blue),
                text(status_label)
                    .size(12)
                    .font(FONT_SANS)
                    .color(palette.text_primary)
                    .width(Length::Fill)
                    .wrapping(text::Wrapping::None),
                primary_btn,
                notes_btn,
                close_btn,
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .padding([0, 12]),
        )
        .width(Length::Fill)
        .height(Length::Fixed((UPDATE_BANNER_HEIGHT - 1) as f32))
        .align_y(Alignment::Center)
        .style(move |_| box_style(palette.bg_elevated, Color::TRANSPARENT, 0.0, 0.0)),
        container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
            .style(move |_| hairline_style(palette)),
    ]
    .width(Length::Fill)
    .height(Length::Fixed(UPDATE_BANNER_HEIGHT as f32))
    .into()
}

/// Renders the ultra-slim Chrome-style Bookmarks Bar (`Ctrl+Shift+B`).
#[must_use]
pub fn bookmarks_bar(palette: GeistPalette, bookmarks: &[Bookmark]) -> Element<'_, Message> {
    let mut strip = row![].spacing(4).align_y(Alignment::Center);

    for bm in bookmarks.iter().take(12) {
        let label = short_label(&bm.title, 20);
        let url_click = bm.url.clone();
        let url_mid = bm.url.clone();
        strip = strip.push(
            mouse_area(
                button(
                    row![
                        icons::view(Icon::Globe, 11.5, palette.text_secondary),
                        text(label)
                            .size(11.5)
                            .font(FONT_SANS)
                            .color(palette.text_primary)
                            .wrapping(text::Wrapping::None),
                    ]
                    .spacing(5)
                    .align_y(Alignment::Center),
                )
                .padding([3, 8])
                .on_press(Message::NavigateCurrent(url_click))
                .style(move |_, status| icon_button_style(palette, status)),
            )
            .on_middle_press(Message::OpenUrlInNewTab(url_mid)),
        );
    }

    strip = strip.push(Space::new().width(Length::Fill));
    strip = strip.push(
        button(
            row![
                icons::view(Icon::Bookmark, 11.5, palette.text_secondary),
                text("All Bookmarks")
                    .size(11)
                    .font(FONT_SANS)
                    .color(palette.text_secondary),
            ]
            .spacing(4)
            .align_y(Alignment::Center),
        )
        .padding([3, 8])
        .on_press(Message::OpenBookmarksPage)
        .style(move |_, status| icon_button_style(palette, status)),
    );

    column![
        container(strip.padding([0, 10]))
            .width(Length::Fill)
            .height(Length::Fixed((BOOKMARKS_BAR_HEIGHT - 1) as f32))
            .align_y(Alignment::Center)
            .style(move |_| box_style(palette.bg_surface, Color::TRANSPARENT, 0.0, 0.0)),
        container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
            .style(move |_| hairline_style(palette)),
    ]
    .width(Length::Fill)
    .height(Length::Fixed(BOOKMARKS_BAR_HEIGHT as f32))
    .into()
}

/// Renders the slim `Ctrl+F` in-page Find bar positioned right above WebView2 (zero Z-order overlap).
#[must_use]
pub fn find_bar(
    palette: GeistPalette,
    query: &str,
    active_match: u32,
    total_matches: u32,
) -> Element<'_, Message> {
    let input = text_input("Find in page...", query)
        .id(Id::new(FIND_INPUT_ID))
        .on_input(Message::FindQueryChanged)
        .on_submit(Message::FindNext)
        .font(FONT_SANS)
        .size(12.5)
        .width(Length::Fixed(240.0))
        .padding([5, 10])
        .style(move |_, status| input_style(palette, true, status));

    let match_label = if query.trim().is_empty() {
        String::new()
    } else if total_matches == 0 {
        String::from("0 matches")
    } else {
        format!("{active_match} / {total_matches}")
    };

    let bar = row![
        icons::view(Icon::Search, 13.0, palette.text_secondary),
        input,
        text(match_label)
            .size(11)
            .font(FONT_MONO)
            .color(palette.text_secondary),
        button(text("Prev").size(11.5).font(FONT_SANS))
            .padding([4, 8])
            .on_press(Message::FindPrev)
            .style(move |_, status| pill_button_style(palette, false, status)),
        button(text("Next").size(11.5).font(FONT_SANS))
            .padding([4, 8])
            .on_press(Message::FindNext)
            .style(move |_, status| pill_button_style(palette, false, status)),
        Space::new().width(Length::Fill),
        button(icons::view(Icon::Close, 12.0, palette.text_secondary))
            .padding([4, 6])
            .on_press(Message::CloseFindBar)
            .style(move |_, status| icon_button_style(palette, status)),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .padding([0, 12]);

    column![
        container(bar)
            .width(Length::Fill)
            .height(Length::Fixed((FIND_BAR_HEIGHT - 1) as f32))
            .align_y(Alignment::Center)
            .style(move |_| box_style(palette.bg_surface, Color::TRANSPARENT, 0.0, 0.0)),
        container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
            .style(move |_| hairline_style(palette)),
    ]
    .width(Length::Fill)
    .height(Length::Fixed(FIND_BAR_HEIGHT as f32))
    .into()
}

/// Renders the Zen Glance preview top bar (`Expand to Tab` + `Close Esc`).
#[must_use]
pub fn glance_header(palette: GeistPalette, url: &str) -> Element<'_, Message> {
    let strip = row![
        icons::view(Icon::Eye, 13.5, palette.accent_blue),
        text("Glance")
            .size(12)
            .font(FONT_SANS)
            .color(palette.accent_blue),
        text(short_label(url, 64))
            .size(11.5)
            .font(FONT_MONO)
            .color(palette.text_secondary),
        Space::new().width(Length::Fill),
        button(
            row![
                icons::view(Icon::ExternalLink, 11.5, Color::WHITE),
                text("Expand to Tab").size(11.5).font(FONT_SANS),
            ]
            .spacing(5)
            .align_y(Alignment::Center),
        )
        .padding([4, 10])
        .on_press(Message::PromoteGlanceToTab)
        .style(move |_, status| pill_button_style(palette, true, status)),
        button(
            row![
                icons::view(Icon::Close, 11.0, palette.text_secondary),
                text("Esc").size(11).font(FONT_MONO),
            ]
            .spacing(4)
            .align_y(Alignment::Center),
        )
        .padding([4, 8])
        .on_press(Message::CloseGlance)
        .style(move |_, status| pill_button_style(palette, false, status)),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .padding([0, 12]);

    column![
        container(strip)
            .width(Length::Fill)
            .height(Length::Fixed((GLANCE_BAR_HEIGHT - 1) as f32))
            .align_y(Alignment::Center)
            .style(move |_| box_style(palette.bg_surface, Color::TRANSPARENT, 0.0, 0.0)),
        container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
            .style(move |_| hairline_style(palette)),
    ]
    .width(Length::Fill)
    .height(Length::Fixed(GLANCE_BAR_HEIGHT as f32))
    .into()
}

/// Renders the slim Split View control bar (focus indicator, Swap, Orientation, Ratio presets, Close).
#[must_use]
pub fn split_view_bar<'a>(
    palette: GeistPalette,
    split: SplitViewState,
    primary_title: &'a str,
    secondary_title: &'a str,
) -> Element<'a, Message> {
    let orient_label = match split.orientation {
        SplitOrientation::Horizontal => "Side-by-Side",
        SplitOrientation::Vertical => "Top / Bottom",
    };

    let p_btn = button(
        text(format!("1 · {}", short_label(primary_title, 20)))
            .size(11)
            .font(FONT_SANS),
    )
    .padding([2, 8])
    .on_press(Message::FocusSplitPane(SplitPane::Primary))
    .style(move |_, status| {
        pill_button_style(palette, split.focused == SplitPane::Primary, status)
    });

    let s_btn = button(
        text(format!("2 · {}", short_label(secondary_title, 20)))
            .size(11)
            .font(FONT_SANS),
    )
    .padding([2, 8])
    .on_press(Message::FocusSplitPane(SplitPane::Secondary))
    .style(move |_, status| {
        pill_button_style(palette, split.focused == SplitPane::Secondary, status)
    });

    let pct = (split.ratio * 100.0).round() as u32;
    let strip = row![
        icons::view(Icon::Columns, 12.5, palette.accent_blue),
        p_btn,
        s_btn,
        Space::new().width(Length::Fill),
        button(text("-").size(11).font(FONT_MONO))
            .padding([2, 6])
            .on_press(Message::AdjustSplitRatio(-0.1))
            .style(move |_, status| icon_button_style(palette, status)),
        text(format!("{pct}%"))
            .size(10.5)
            .font(FONT_MONO)
            .color(palette.text_secondary),
        button(text("+").size(11).font(FONT_MONO))
            .padding([2, 6])
            .on_press(Message::AdjustSplitRatio(0.1))
            .style(move |_, status| icon_button_style(palette, status)),
        button(text("Swap").size(11).font(FONT_SANS))
            .padding([2, 7])
            .on_press(Message::SwapSplitPanes)
            .style(move |_, status| icon_button_style(palette, status)),
        button(text(orient_label).size(11).font(FONT_SANS))
            .padding([2, 7])
            .on_press(Message::ToggleSplitOrientation)
            .style(move |_, status| icon_button_style(palette, status)),
        button(icons::view(Icon::Close, 11.0, palette.text_secondary))
            .padding([2, 6])
            .on_press(Message::CloseSplitView)
            .style(move |_, status| icon_button_style(palette, status)),
    ]
    .spacing(6)
    .align_y(Alignment::Center)
    .padding([0, 10]);

    column![
        container(strip)
            .width(Length::Fill)
            .height(Length::Fixed((SPLIT_BAR_HEIGHT - 1) as f32))
            .align_y(Alignment::Center)
            .style(move |_| box_style(palette.bg_surface, Color::TRANSPARENT, 0.0, 0.0)),
        container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
            .style(move |_| hairline_style(palette)),
    ]
    .width(Length::Fill)
    .height(Length::Fixed(SPLIT_BAR_HEIGHT as f32))
    .into()
}

/// Docked Tab Right-Click Context Menu panel (`CONTEXT_PANEL_WIDTH`).
#[must_use]
pub fn tab_context_menu_panel<'a>(
    palette: GeistPalette,
    tab: &'a TabMeta,
    workspaces: &'a [Workspace],
    groups: &'a [TabGroup],
) -> Element<'a, Message> {
    let tab_id = tab.id;
    let header = container(
        row![
            text(short_label(&tab.title, 22))
                .size(12)
                .font(FONT_SANS)
                .color(palette.text_primary),
            Space::new().width(Length::Fill),
            button(icons::view(Icon::Close, 11.5, palette.text_secondary))
                .padding([3, 5])
                .on_press(Message::CloseTabContextMenu)
                .style(move |_, status| icon_button_style(palette, status)),
        ]
        .align_y(Alignment::Center),
    )
    .padding([8, 10]);

    let mut col = column![
        header,
        hairline(palette),
        ctx_row(
            Icon::Refresh,
            "Reload Tab",
            Message::ReloadTab(tab_id),
            palette
        ),
        ctx_row(
            Icon::Copy,
            "Duplicate Tab",
            Message::DuplicateTab(tab_id),
            palette
        ),
        ctx_row(
            Icon::Pin,
            if tab.pinned { "Unpin Tab" } else { "Pin Tab" },
            Message::TogglePinTab(tab_id),
            palette,
        ),
        ctx_row(
            Icon::StarFilled,
            if tab.essential {
                "Remove from Essentials"
            } else {
                "Add to Essentials"
            },
            Message::ToggleEssentialTab(tab_id),
            palette,
        ),
        ctx_row(
            if tab.is_muted {
                Icon::Volume2
            } else {
                Icon::VolumeX
            },
            if tab.is_muted {
                "Unmute Tab"
            } else {
                "Mute Tab"
            },
            Message::ToggleMuteTab(tab_id),
            palette,
        ),
        hairline(palette),
        ctx_row(
            Icon::Columns,
            "Open in Split View",
            Message::OpenTabInSplitView(tab_id),
            palette,
        ),
        ctx_row(
            Icon::Eye,
            "Glance Preview",
            Message::OpenGlance(tab.display_url().to_owned()),
            palette,
        ),
        ctx_row(
            Icon::Moon,
            "Sleep / Unload Tab",
            Message::DiscardSpecificTab(tab_id),
            palette,
        ),
    ]
    .spacing(2)
    .padding([4, 6]);

    if tab.target.is_web() {
        col = col
            .push(ctx_row(
                Icon::Sliders,
                "Inspect (DevTools)",
                Message::InspectTab(tab_id),
                palette,
            ))
            .push(ctx_row(
                Icon::Eye,
                "View Page Source",
                Message::ViewTabSource(tab_id),
                palette,
            ));
    }

    col = col.push(hairline(palette));

    // Tab Group actions
    if tab.group_id.is_some() {
        col = col.push(ctx_row(
            Icon::Layers,
            "Remove from Group",
            Message::RemoveTabFromGroup(tab_id),
            palette,
        ));
    } else {
        col = col.push(ctx_row(
            Icon::Layers,
            "Add to New Group",
            Message::CreateGroupWithTab(tab_id, TabGroupColor::Blue),
            palette,
        ));
        for group in groups
            .iter()
            .filter(|g| g.workspace_id == tab.workspace_id)
            .take(4)
        {
            let gid = group.id;
            let label = format!("Add to \"{}\"", short_label(&group.name, 14));
            col = col.push(ctx_row_owned(
                Icon::Folder,
                label,
                Message::AssignTabToGroup(tab_id, gid),
                palette,
            ));
        }
    }

    // Move to Workspace
    if workspaces.len() > 1 {
        col = col.push(hairline(palette));
        for ws in workspaces {
            if ws.id != tab.workspace_id {
                let label = format!("Move to {}", short_label(&ws.name, 14));
                col = col.push(ctx_row_owned(
                    Icon::ArrowRight,
                    label,
                    Message::MoveTabToWorkspace(tab_id, ws.id),
                    palette,
                ));
            }
        }
    }

    col = col
        .push(hairline(palette))
        .push(ctx_row(
            Icon::Close,
            "Close Other Tabs",
            Message::CloseOtherTabs(tab_id),
            palette,
        ))
        .push(ctx_row(
            Icon::Close,
            "Close Tabs to Right",
            Message::CloseTabsToRight(tab_id),
            palette,
        ))
        .push(ctx_row(
            Icon::History,
            "Reopen Closed Tab",
            Message::ReopenClosedTab,
            palette,
        ));

    container(scrollable(col).height(Length::Fill))
        .width(Length::Fixed(CONTEXT_PANEL_WIDTH as f32))
        .height(Length::Fill)
        .style(move |_| box_style(palette.bg_surface, palette.border, 1.0, 0.0))
        .into()
}

/// Docked Site Info, Per-Site Adblock, Zoom & Cookie Clear popover (`SITE_INFO_PANEL_WIDTH`).
#[must_use]
pub fn site_info_panel(
    palette: GeistPalette,
    url: &str,
    adblock_global: bool,
    site_allowlisted: bool,
    zoom_percent: u16,
) -> Element<'_, Message> {
    let is_https = url.starts_with("https://");
    let is_internal = url.starts_with("velo://");
    let security_label = if is_internal {
        "Internal Velo Page"
    } else if is_https {
        "Connection is secure (HTTPS)"
    } else {
        "Not secure (HTTP)"
    };
    let sec_color = if is_https || is_internal {
        palette.accent_blue
    } else {
        palette.badge_red
    };

    let host = velo_adblock::extract_host(url);
    let display_host = if host.is_empty() { url } else { &host };

    let header = row![
        icons::view(Icon::Lock, 13.5, sec_color),
        text(short_label(display_host, 24))
            .size(12.5)
            .font(FONT_MONO)
            .color(palette.text_primary),
        Space::new().width(Length::Fill),
        button(icons::view(Icon::Close, 11.5, palette.text_secondary))
            .padding([3, 5])
            .on_press(Message::ToggleSiteInfoPopover)
            .style(move |_, status| icon_button_style(palette, status)),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let shield_status = if !adblock_global {
        "Global shield is Off"
    } else if site_allowlisted {
        "Shield paused for this site"
    } else {
        "Shield active on this site"
    };

    let mut body = column![
        header,
        text(security_label)
            .size(11.5)
            .font(FONT_SANS)
            .color(sec_color),
        hairline(palette),
        row![
            column![
                text("Ad & Tracker Shield")
                    .size(12.5)
                    .font(FONT_SANS)
                    .color(palette.text_primary),
                text(shield_status)
                    .size(11)
                    .font(FONT_SANS)
                    .color(palette.text_secondary),
            ]
            .spacing(2),
            Space::new().width(Length::Fill),
            button(
                text(if site_allowlisted { "Enable" } else { "Pause" })
                    .size(11.5)
                    .font(FONT_SANS),
            )
            .padding([4, 10])
            .on_press(Message::ToggleAdblockForCurrentSite)
            .style(move |_, status| pill_button_style(
                palette,
                !site_allowlisted,
                status
            )),
        ]
        .align_y(Alignment::Center),
        hairline(palette),
        row![
            text("Page Zoom")
                .size(12.5)
                .font(FONT_SANS)
                .color(palette.text_primary),
            Space::new().width(Length::Fill),
            button(text("-").size(12).font(FONT_MONO))
                .padding([3, 8])
                .on_press(Message::ZoomOut)
                .style(move |_, status| pill_button_style(palette, false, status)),
            button(text(format!("{zoom_percent}%")).size(11.5).font(FONT_MONO))
                .padding([3, 8])
                .on_press(Message::ZoomReset)
                .style(move |_, status| pill_button_style(palette, zoom_percent != 100, status)),
            button(text("+").size(12).font(FONT_MONO))
                .padding([3, 8])
                .on_press(Message::ZoomIn)
                .style(move |_, status| pill_button_style(palette, false, status)),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    ]
    .spacing(10)
    .padding(14);

    if !is_internal {
        body = body.push(hairline(palette)).push(
            button(
                row![
                    icons::view(Icon::Trash, 13.0, palette.text_secondary),
                    text("Clear Cookies & Site Data")
                        .size(12)
                        .font(FONT_SANS)
                        .color(palette.text_primary),
                ]
                .spacing(8)
                .align_y(Alignment::Center)
                .padding([6, 8]),
            )
            .width(Length::Fill)
            .padding(0)
            .on_press(Message::ClearCurrentSiteData)
            .style(move |_, status| palette_row_style(palette, false, status)),
        );
    }

    container(body)
        .width(Length::Fixed(SITE_INFO_PANEL_WIDTH as f32))
        .height(Length::Fill)
        .style(move |_| box_style(palette.bg_surface, palette.border, 1.0, 0.0))
        .into()
}

fn ctx_row(
    icon: Icon,
    label: &'static str,
    msg: Message,
    palette: GeistPalette,
) -> Element<'static, Message> {
    button(
        row![
            icons::view(icon, 13.0, palette.text_secondary),
            text(label)
                .size(12)
                .font(FONT_SANS)
                .color(palette.text_primary),
        ]
        .spacing(9)
        .align_y(Alignment::Center)
        .padding([6, 8]),
    )
    .width(Length::Fill)
    .padding(0)
    .on_press(msg)
    .style(move |_, status| palette_row_style(palette, false, status))
    .into()
}

fn ctx_row_owned(
    icon: Icon,
    label: String,
    msg: Message,
    palette: GeistPalette,
) -> Element<'static, Message> {
    button(
        row![
            icons::view(icon, 13.0, palette.text_secondary),
            text(label)
                .size(12)
                .font(FONT_SANS)
                .color(palette.text_primary),
        ]
        .spacing(9)
        .align_y(Alignment::Center)
        .padding([6, 8]),
    )
    .width(Length::Fill)
    .padding(0)
    .on_press(msg)
    .style(move |_, status| palette_row_style(palette, false, status))
    .into()
}

fn hairline(palette: GeistPalette) -> Element<'static, Message> {
    container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
        .style(move |_| hairline_style(palette))
        .into()
}

fn short_label(raw: &str, max_chars: usize) -> String {
    let mut chars = raw.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}
