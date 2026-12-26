//! `velo://bookmarks` — Minimalist Vercel/Geist Bookmarks Manager with folder sidebar,
//! instant in-memory search, and 1-click open / new-tab / delete actions.

use crate::app::Message;
use crate::icons::{self, Icon};
use crate::theme::{
    FONT_MONO, FONT_SANS, GeistPalette, RADIUS, RADIUS_LG, box_style, hairline_style,
    icon_button_style, input_style, palette_row_style, pill_button_style,
};
use iced::widget::{Space, button, column, container, row, scrollable, text, text_input};
use iced::{Alignment, Color, Element, Length, Padding};
use velo_core::Bookmark;

pub fn view<'a>(
    palette: GeistPalette,
    bookmarks: &'a [Bookmark],
    folders: &'a [String],
    selected_folder: &'a str,
    search_query: &'a str,
    visible_limit: usize,
) -> Element<'a, Message> {
    let mut folder_col = column![
        text("Folders")
            .size(11.5)
            .font(FONT_SANS)
            .color(palette.text_secondary),
        Space::new().height(Length::Fixed(6.0)),
    ]
    .spacing(3)
    .width(Length::Fixed(200.0))
    .padding(Padding::from([16, 12]));

    folder_col = folder_col.push(folder_row(
        "All Bookmarks",
        Icon::Bookmark,
        selected_folder == "__ALL__",
        Message::SelectBookmarkFolder(String::from("__ALL__")),
        palette,
    ));
    folder_col = folder_col.push(folder_row(
        "Bookmarks Bar",
        Icon::StarFilled,
        selected_folder.is_empty(),
        Message::SelectBookmarkFolder(String::new()),
        palette,
    ));

    for folder in folders {
        let is_sel = selected_folder == folder;
        folder_col = folder_col.push(folder_row(
            folder,
            Icon::Folder,
            is_sel,
            Message::SelectBookmarkFolder(folder.clone()),
            palette,
        ));
    }

    let search = text_input("Search bookmarks...", search_query)
        .on_input(Message::BookmarksSearchChanged)
        .font(FONT_SANS)
        .size(13)
        .padding([8, 12])
        .style(move |_, status| input_style(palette, false, status));

    let q_lower = search_query.trim().to_ascii_lowercase();
    let filtered: Vec<&Bookmark> = bookmarks
        .iter()
        .filter(|b| {
            let folder_ok = if selected_folder == "__ALL__" {
                true
            } else {
                b.folder == selected_folder
            };
            let query_ok = q_lower.is_empty()
                || b.title.to_ascii_lowercase().contains(&q_lower)
                || b.url.to_ascii_lowercase().contains(&q_lower)
                || b.folder.to_ascii_lowercase().contains(&q_lower);
            folder_ok && query_ok
        })
        .collect();

    let header = row![
        text("Bookmarks")
            .size(20)
            .font(FONT_SANS)
            .color(palette.text_primary),
        Space::new().width(Length::Fill),
        button(
            row![
                icons::view(Icon::Upload, 13.0, palette.text_primary),
                text("Import from Chrome").size(12).font(FONT_SANS),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([6, 12])
        .on_press(Message::OpenImportSettings)
        .style(move |_, status| pill_button_style(palette, false, status)),
    ]
    .align_y(Alignment::Center);

    let mut list = column![].spacing(4);
    let total_filtered = filtered.len();
    let shown_count = total_filtered.min(visible_limit.max(1));
    if filtered.is_empty() {
        list = list.push(
            container(
                text("No bookmarks match this filter.")
                    .size(13)
                    .font(FONT_SANS)
                    .color(palette.text_secondary),
            )
            .padding([24, 12]),
        );
    } else {
        for bm in filtered.into_iter().take(shown_count) {
            let open_url = bm.url.clone();
            let newtab_url = bm.url.clone();
            let del_url = bm.url.clone();
            let subtitle = if bm.folder.is_empty() {
                bm.url.clone()
            } else {
                format!("{} · {}", bm.folder, bm.url)
            };

            let row_btn = button(
                row![
                    icons::view(Icon::Globe, 14.0, palette.text_secondary),
                    column![
                        text(&bm.title)
                            .size(13)
                            .font(FONT_SANS)
                            .color(palette.text_primary),
                        text(subtitle)
                            .size(11)
                            .font(FONT_MONO)
                            .color(palette.text_secondary),
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                ]
                .spacing(10)
                .align_y(Alignment::Center)
                .padding([8, 10]),
            )
            .width(Length::Fill)
            .padding(0)
            .on_press(Message::NavigateCurrent(open_url))
            .style(move |_, status| palette_row_style(palette, false, status));

            let item_row = container(
                row![
                    row_btn,
                    button(icons::view(
                        Icon::ExternalLink,
                        13.0,
                        palette.text_secondary
                    ))
                    .padding([6, 8])
                    .on_press(Message::OpenUrlInNewTab(newtab_url))
                    .style(move |_, status| icon_button_style(palette, status)),
                    button(icons::view(Icon::Trash, 13.0, palette.text_secondary))
                        .padding([6, 8])
                        .on_press(Message::RemoveBookmarkUrl(del_url))
                        .style(move |_, status| icon_button_style(palette, status)),
                ]
                .spacing(4)
                .align_y(Alignment::Center)
                .padding([2, 6]),
            )
            .width(Length::Fill)
            .style(move |_| box_style(palette.bg_surface, palette.border, 1.0, RADIUS));

            list = list.push(item_row);
        }
        if total_filtered > shown_count {
            let remaining = total_filtered - shown_count;
            list = list.push(
                container(
                    button(
                        text(format!("Show more ({remaining} remaining)"))
                            .size(12.5)
                            .font(FONT_SANS),
                    )
                    .padding([7, 16])
                    .on_press(Message::LoadMoreBookmarks)
                    .style(move |_, status| pill_button_style(palette, false, status)),
                )
                .width(Length::Fill)
                .align_x(Alignment::Center)
                .padding([8, 0]),
            );
        }
    }

    let content = scrollable(
        container(
            container(
                column![header, search, list]
                    .spacing(14)
                    .width(Length::Fill),
            )
            .width(Length::Fill)
            .max_width(760.0),
        )
        .width(Length::Fill)
        .align_x(Alignment::Center)
        .padding(Padding::from([24, 28])),
    )
    .width(Length::Fill)
    .height(Length::Fill);

    let root = row![
        container(folder_col)
            .height(Length::Fill)
            .style(move |_| box_style(palette.bg_base, Color::TRANSPARENT, 0.0, 0.0)),
        container(Space::new().width(Length::Fixed(1.0)).height(Length::Fill))
            .style(move |_| hairline_style(palette)),
        content,
    ]
    .width(Length::Fill)
    .height(Length::Fill);

    container(root)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| box_style(palette.bg_base, palette.border, 0.0, RADIUS_LG))
        .into()
}

fn folder_row(
    label: &str,
    icon: Icon,
    selected: bool,
    msg: Message,
    palette: GeistPalette,
) -> Element<'_, Message> {
    button(
        row![
            icons::view(
                icon,
                13.5,
                if selected {
                    palette.accent_blue
                } else {
                    palette.text_secondary
                },
            ),
            text(label).size(12.5).font(FONT_SANS).color(if selected {
                palette.text_primary
            } else {
                palette.text_secondary
            }),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .padding([7, 10]),
    )
    .width(Length::Fill)
    .padding(0)
    .on_press(msg)
    .style(move |_, status| palette_row_style(palette, selected, status))
    .into()
}
