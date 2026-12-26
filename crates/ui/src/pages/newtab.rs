//! `velo://newtab` — Vercel / Geist New Tab page (`max 640px`, 2x3 quick-access
//! grid backed by SQLite bookmarks/top sites, crisp SVG search input & shortcut legend).

use crate::app::Message;
use crate::icons::{self, Icon};
use crate::theme::{
    FONT_MONO, FONT_SANS, GeistPalette, RADIUS, RADIUS_LG, box_style, hairline_style, input_style,
    pill_button_style, toggle_switch,
};
use iced::widget::{Id, Space, button, column, container, row, text, text_input};
use iced::{Alignment, Background, Border, Element, Length, Padding};
use velo_core::{Bookmark, HistoryEntry};

/// Widget ID for focusing the centered new-tab input box.
pub const NEWTAB_INPUT_ID: &str = "velo_newtab_input";

const DEFAULT_SHORTCUTS: [(&str, &str, &str); 6] = [
    ("Vercel", "vercel.com", "https://vercel.com"),
    ("GitHub", "github.com", "https://github.com"),
    (
        "Rust Docs",
        "doc.rust-lang.org",
        "https://doc.rust-lang.org",
    ),
    ("Crates.io", "crates.io", "https://crates.io"),
    (
        "Hacker News",
        "news.ycombinator.com",
        "https://news.ycombinator.com",
    ),
    ("Settings", "velo://settings", "velo://settings"),
];

pub fn view<'a>(
    palette: GeistPalette,
    query: &'a str,
    bookmarks: &'a [Bookmark],
    top_sites: &'a [HistoryEntry],
) -> Element<'a, Message> {
    let search_input = text_input("Search or enter URL...", query)
        .id(Id::new(NEWTAB_INPUT_ID))
        .on_input(Message::NewTabQueryChanged)
        .on_submit(Message::NewTabQuerySubmitted)
        .font(FONT_MONO)
        .size(13)
        .padding(Padding {
            top: 10.0,
            right: 8.0,
            bottom: 10.0,
            left: 8.0,
        })
        .style(move |_, status| {
            let mut st = input_style(palette, false, status);
            st.background = Background::Color(palette.bg_surface);
            st.border.width = 0.0;
            st
        });

    let search_shell = container(
        row![
            icons::view(Icon::Search, 15.0, palette.text_secondary),
            search_input,
            keycap("Enter", palette),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .padding(Padding {
            top: 2.0,
            right: 12.0,
            bottom: 2.0,
            left: 14.0,
        }),
    )
    .width(Length::Fill)
    .style(move |_| box_style(palette.bg_surface, palette.border_strong, 1.0, RADIUS));

    // Build 6 clean grid entries (2 rows x 3 columns) from SQLite bookmarks/top sites or defaults.
    let mut entries: Vec<(String, String, String, bool)> = Vec::with_capacity(6);
    for bm in bookmarks.iter().take(6) {
        entries.push((
            truncate(&bm.title, 20),
            host_display(&bm.url),
            bm.url.clone(),
            true,
        ));
    }
    if entries.len() < 6 {
        for site in top_sites {
            if entries.len() >= 6 {
                break;
            }
            if !entries.iter().any(|(_, _, u, _)| u == &site.url) {
                entries.push((
                    truncate(&site.title, 20),
                    host_display(&site.url),
                    site.url.clone(),
                    false,
                ));
            }
        }
    }
    if entries.len() < 6 {
        for (title, sub, url) in DEFAULT_SHORTCUTS {
            if entries.len() >= 6 {
                break;
            }
            if !entries.iter().any(|(_, _, u, _)| u == url) {
                entries.push((title.to_owned(), sub.to_owned(), url.to_owned(), false));
            }
        }
    }

    let mut row_top = row![].spacing(10).width(Length::Fill);
    let mut row_bot = row![].spacing(10).width(Length::Fill);
    for (idx, (title, subtitle, url, is_bm)) in entries.into_iter().enumerate() {
        let card = shortcut_card(title, subtitle, url, is_bm, palette);
        if idx < 3 {
            row_top = row_top.push(card);
        } else {
            row_bot = row_bot.push(card);
        }
    }

    let grid = column![row_top, row_bot].spacing(10).width(Length::Fill);

    let center_block = column![search_shell, Space::new().height(Length::Fixed(18.0)), grid,]
        .width(Length::Fixed(640.0))
        .align_x(Alignment::Center);

    let hints = row![
        keycap("Ctrl+K", palette),
        text("Command Palette")
            .size(11)
            .font(FONT_SANS)
            .color(palette.text_secondary),
        Space::new().width(Length::Fixed(14.0)),
        keycap("Ctrl+T", palette),
        text("New Tab")
            .size(11)
            .font(FONT_SANS)
            .color(palette.text_secondary),
        Space::new().width(Length::Fixed(14.0)),
        keycap("Ctrl+L", palette),
        text("Address Bar")
            .size(11)
            .font(FONT_SANS)
            .color(palette.text_secondary),
        Space::new().width(Length::Fixed(14.0)),
        keycap("Ctrl+D", palette),
        text("Bookmark")
            .size(11)
            .font(FONT_SANS)
            .color(palette.text_secondary),
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    let body = column![
        Space::new().height(Length::FillPortion(2)),
        center_block,
        Space::new().height(Length::FillPortion(3)),
        hints,
        Space::new().height(Length::Fixed(26.0)),
    ]
    .width(Length::Fill)
    .align_x(Alignment::Center);

    container(body)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| box_style(palette.bg_base, palette.border, 0.0, 0.0))
        .into()
}

/// Chrome-inspired high-clarity Incognito New Tab page (`velo://newtab` in Private mode).
pub fn view_incognito(
    palette: GeistPalette,
    query: &str,
    block_third_party_cookies: bool,
) -> Element<'_, Message> {
    let icon_badge = container(icons::view(Icon::Incognito, 42.0, palette.text_primary))
        .width(Length::Fixed(76.0))
        .height(Length::Fixed(76.0))
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(move |_| box_style(palette.bg_elevated, palette.border_strong, 1.0, 999.0));

    let search_input = text_input("Gizli modda ara veya URL gir...", query)
        .id(Id::new(NEWTAB_INPUT_ID))
        .on_input(Message::NewTabQueryChanged)
        .on_submit(Message::NewTabQuerySubmitted)
        .font(FONT_MONO)
        .size(13)
        .padding(Padding {
            top: 10.0,
            right: 8.0,
            bottom: 10.0,
            left: 8.0,
        })
        .style(move |_, status| {
            let mut st = input_style(palette, false, status);
            st.background = Background::Color(palette.bg_surface);
            st.border.width = 0.0;
            st
        });

    let search_shell = container(
        row![
            icons::view(Icon::Incognito, 15.0, palette.accent_blue),
            search_input,
            keycap("Enter", palette),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .padding(Padding {
            top: 2.0,
            right: 12.0,
            bottom: 2.0,
            left: 14.0,
        }),
    )
    .width(Length::Fill)
    .style(move |_| box_style(palette.bg_surface, palette.border_strong, 1.0, RADIUS));

    let col_left = column![
        text("Velo şu bilgileri kaydetmez:")
            .size(12.5)
            .font(FONT_SANS)
            .color(palette.text_primary),
        text("• Tarama geçmişiniz")
            .size(12)
            .font(FONT_SANS)
            .color(palette.text_secondary),
        text("• Çerezler ve site verileri")
            .size(12)
            .font(FONT_SANS)
            .color(palette.text_secondary),
        text("• Formlara girilen bilgiler")
            .size(12)
            .font(FONT_SANS)
            .color(palette.text_secondary),
    ]
    .spacing(5)
    .width(Length::FillPortion(1));

    let col_right = column![
        text("Etkinliğiniz yine de şunlara görünür olabilir:")
            .size(12.5)
            .font(FONT_SANS)
            .color(palette.text_primary),
        text("• Ziyaret ettiğiniz web siteleri")
            .size(12)
            .font(FONT_SANS)
            .color(palette.text_secondary),
        text("• İşvereniniz veya okulunuz")
            .size(12)
            .font(FONT_SANS)
            .color(palette.text_secondary),
        text("• İnternet servis sağlayıcınız")
            .size(12)
            .font(FONT_SANS)
            .color(palette.text_secondary),
    ]
    .spacing(5)
    .width(Length::FillPortion(1));

    let info_card = container(
        column![
            row![col_left, col_right].spacing(24).width(Length::Fill),
            container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
                .style(move |_| hairline_style(palette)),
            row![
                column![
                    text("Üçüncü parti çerezleri engelle")
                        .size(12.5)
                        .font(FONT_SANS)
                        .color(palette.text_primary),
                    text("Gizli oturumda siteler arası izleyici çerezlerini kısıtlar")
                        .size(11.5)
                        .font(FONT_SANS)
                        .color(palette.text_secondary),
                ]
                .spacing(2)
                .width(Length::Fill),
                container(toggle_switch(
                    block_third_party_cookies,
                    Message::ToggleIncognitoThirdPartyCookies,
                    palette,
                ))
                .width(Length::Shrink),
            ]
            .spacing(12)
            .align_y(Alignment::Center)
            .width(Length::Fill),
        ]
        .spacing(14)
        .padding([18, 22]),
    )
    .width(Length::Fill)
    .style(move |_| box_style(palette.bg_surface, palette.border, 1.0, RADIUS_LG));

    let center_block = column![
        icon_badge,
        Space::new().height(Length::Fixed(10.0)),
        text("Gizli moda geçtiniz")
            .size(22)
            .font(FONT_SANS)
            .color(palette.text_primary),
        text(
            "Artık gizli olarak göz atabilirsiniz; bu cihazı kullanan diğer kişiler etkinliğinizi görmez. İndirdikleriniz ve yer imleriniz yine de kaydedilir."
        )
        .size(12.5)
        .font(FONT_SANS)
        .align_x(Alignment::Center)
        .color(palette.text_secondary),
        Space::new().height(Length::Fixed(6.0)),
        search_shell,
        Space::new().height(Length::Fixed(6.0)),
        info_card,
    ]
    .spacing(10)
    .width(Length::Fill)
    .align_x(Alignment::Center);

    container(
        column![
            Space::new().height(Length::FillPortion(1)),
            container(container(center_block).width(Length::Fill).max_width(640.0))
                .width(Length::Fill)
                .align_x(Alignment::Center)
                .padding([0, 24]),
            Space::new().height(Length::FillPortion(2)),
        ]
        .width(Length::Fill)
        .align_x(Alignment::Center),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .align_x(Alignment::Center)
    .style(move |_| box_style(palette.bg_base, palette.border, 0.0, 0.0))
    .into()
}

fn shortcut_card(
    title: String,
    subtitle: String,
    target_url: String,
    is_bookmark: bool,
    palette: GeistPalette,
) -> Element<'static, Message> {
    let icon = if is_bookmark {
        icons::view(Icon::StarFilled, 12.0, palette.accent_blue)
    } else if target_url.starts_with("velo://") {
        icons::view(Icon::Settings, 12.0, palette.text_secondary)
    } else {
        icons::view(Icon::ExternalLink, 12.0, palette.text_secondary)
    };

    let content = column![
        row![
            text(title)
                .size(12.5)
                .font(FONT_SANS)
                .color(palette.text_primary),
            Space::new().width(Length::Fill),
            icon,
        ]
        .align_y(Alignment::Center),
        text(subtitle)
            .size(11)
            .font(FONT_MONO)
            .color(palette.text_secondary),
    ]
    .spacing(4)
    .padding([12, 14]);

    button(content)
        .width(Length::FillPortion(1))
        .padding(0)
        .on_press(Message::NavigateCurrent(target_url))
        .style(move |_, status| {
            let mut st = pill_button_style(palette, false, status);
            st.border = Border {
                color: match status {
                    button::Status::Hovered | button::Status::Pressed => palette.border_focus,
                    _ => palette.border,
                },
                width: 1.0,
                radius: RADIUS.into(),
            };
            st
        })
        .into()
}

fn keycap(label: &'static str, palette: GeistPalette) -> Element<'static, Message> {
    container(
        text(label)
            .size(10)
            .font(FONT_MONO)
            .color(palette.text_secondary),
    )
    .padding([2, 6])
    .style(move |_| box_style(palette.bg_surface, palette.border, 1.0, 4.0))
    .into()
}

fn host_display(url: &str) -> String {
    let stripped = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let host = stripped.split('/').next().unwrap_or(stripped);
    let clean = host.strip_prefix("www.").unwrap_or(host);
    truncate(clean, 24)
}

fn truncate(input: &str, max_chars: usize) -> String {
    let mut chars = input.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}
