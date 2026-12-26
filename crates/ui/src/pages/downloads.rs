//! `velo://downloads` — Chrome-inspired full-page Downloads manager:
//! - Top 56px header with centered rounded-pill search bar + `Open folder` & `Clear all`
//! - Centered 720px card feed: live active downloads with smooth progress bars + speed/ETA,
//!   followed by date-grouped SQLite-persisted downloads (`Today`, `Yesterday`, `Earlier`)
//! - File-type badges (`PDF`, `ZIP`, `EXE`, `IMG`, `VID`, `FILE`), `Show in folder`,
//!   `Open file`, and 1-click remove (`×`).

use crate::app::Message;
use crate::downloads::{DownloadItem, format_bytes};
use crate::icons::{self, Icon};
use crate::theme::{
    FONT_MONO, FONT_SANS, GeistPalette, RADIUS, RADIUS_LG, box_style, hairline_style,
    icon_button_style, input_style, pill_button_style,
};
use iced::widget::{Id, Space, button, column, container, row, scrollable, text, text_input};
use iced::{Alignment, Background, Color, Element, Length, Padding};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use velo_core::DownloadRecord;
use velo_engine::DownloadStatus;

pub const DOWNLOADS_SEARCH_ID: &str = "velo_downloads_search_input";

pub fn view<'a>(
    palette: GeistPalette,
    active_items: &'a [DownloadItem],
    saved_records: &'a [(DownloadRecord, bool)],
    search_query: &'a str,
    visible_limit: usize,
) -> Element<'a, Message> {
    let query_lower = search_query.trim().to_ascii_lowercase();

    // -------------------------------------------------------------------------
    // Top Chrome-style 56px Header Bar with centered pill search
    // -------------------------------------------------------------------------
    let mut search_row = row![
        icons::view(Icon::Search, 15.0, palette.text_secondary),
        text_input("Search downloads", search_query)
            .id(Id::new(DOWNLOADS_SEARCH_ID))
            .on_input(Message::DownloadsSearchChanged)
            .font(FONT_SANS)
            .size(13)
            .width(Length::Fill)
            .padding([7, 6])
            .style(move |_, status| {
                let mut st = input_style(palette, false, status);
                st.background = Background::Color(palette.bg_surface);
                st.border.width = 0.0;
                st
            }),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .padding(Padding {
        top: 0.0,
        right: 10.0,
        bottom: 0.0,
        left: 14.0,
    });

    if !search_query.is_empty() {
        search_row = search_row.push(
            button(
                container(icons::view(Icon::Close, 12.0, palette.text_secondary))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Alignment::Center)
                    .align_y(Alignment::Center),
            )
            .width(Length::Fixed(24.0))
            .height(Length::Fixed(24.0))
            .padding(0)
            .on_press(Message::DownloadsSearchChanged(String::new()))
            .style(move |_, status| icon_button_style(palette, status)),
        );
    }

    let search_pill = container(search_row)
        .width(Length::Fill)
        .max_width(520.0)
        .height(Length::Fixed(36.0))
        .style(move |_| {
            let border = if search_query.is_empty() {
                palette.border_strong
            } else {
                palette.border_focus
            };
            box_style(palette.bg_surface, border, 1.0, 999.0)
        });

    let left_brand = row![
        icons::view(Icon::Download, 18.0, palette.accent_blue),
        text("Downloads")
            .size(17)
            .font(FONT_SANS)
            .color(palette.text_primary),
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    let right_actions = row![
        button(
            row![
                icons::view(Icon::Folder, 13.5, palette.text_secondary),
                text("Open folder").size(12).font(FONT_SANS),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([6, 12])
        .on_press(Message::OpenDownloadsFolder)
        .style(move |_, status| pill_button_style(palette, false, status)),
        button(text("Clear all").size(12).font(FONT_SANS))
            .padding([6, 12])
            .on_press(Message::ClearDownloadsHistory)
            .style(move |_, status| pill_button_style(palette, false, status)),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let header_bar = container(
        row![
            left_brand,
            Space::new().width(Length::Fill),
            search_pill,
            Space::new().width(Length::Fill),
            right_actions,
        ]
        .height(Length::Fill)
        .align_y(Alignment::Center)
        .padding([0, 20]),
    )
    .width(Length::Fill)
    .height(Length::Fixed(56.0))
    .style(move |_| box_style(palette.bg_base, palette.border, 0.0, 0.0));

    // -------------------------------------------------------------------------
    // Centered 720px Chrome-style Downloads Feed
    // -------------------------------------------------------------------------
    let in_progress: Vec<&DownloadItem> = active_items
        .iter()
        .rev()
        .filter(|d| d.status == DownloadStatus::InProgress)
        .filter(|d| {
            query_lower.is_empty()
                || d.filename.to_ascii_lowercase().contains(&query_lower)
                || d.url.to_ascii_lowercase().contains(&query_lower)
        })
        .collect();

    let mut feed = column![].spacing(14).width(Length::Fill).max_width(720.0);

    if !in_progress.is_empty() {
        feed = feed.push(section_heading("In progress", palette));
        for item in &in_progress {
            feed = feed.push(live_download_card(item, palette));
        }
    }

    // Filter out persisted records whose path is currently actively downloading above.
    let history_records: Vec<&(DownloadRecord, bool)> = saved_records
        .iter()
        .filter(|(rec, _)| {
            !in_progress
                .iter()
                .any(|live| live.file_path == rec.file_path)
        })
        .collect();
    let total_history = history_records.len();
    let shown_count = total_history.min(visible_limit.max(1));

    if in_progress.is_empty() && history_records.is_empty() {
        let empty_title = if search_query.trim().is_empty() {
            "Files you download appear here"
        } else {
            "No downloads match your search"
        };
        let empty_sub = if search_query.trim().is_empty() {
            "Downloaded files from Velo are saved to your Windows Downloads folder and listed here."
        } else {
            "Try a different filename or domain."
        };
        let empty_card = container(
            column![
                icons::view(Icon::Download, 30.0, palette.text_secondary),
                text(empty_title)
                    .size(15)
                    .font(FONT_SANS)
                    .color(palette.text_primary),
                text(empty_sub)
                    .size(12.5)
                    .font(FONT_SANS)
                    .color(palette.text_secondary),
                Space::new().height(Length::Fixed(6.0)),
                button(
                    row![
                        icons::view(Icon::Folder, 13.5, Color::WHITE),
                        text("Open Windows Downloads Folder")
                            .size(12.5)
                            .font(FONT_SANS),
                    ]
                    .spacing(7)
                    .align_y(Alignment::Center),
                )
                .padding([7, 15])
                .on_press(Message::OpenDownloadsFolder)
                .style(move |_, status| pill_button_style(palette, true, status)),
            ]
            .spacing(8)
            .align_x(Alignment::Center)
            .padding([40, 24]),
        )
        .width(Length::Fill)
        .align_x(Alignment::Center)
        .style(move |_| box_style(palette.bg_surface, palette.border, 1.0, RADIUS_LG));

        feed = feed.push(empty_card);
    } else if !history_records.is_empty() {
        let now = unix_now();
        let mut today = Vec::new();
        let mut yesterday = Vec::new();
        let mut earlier = Vec::new();

        for (rec, exists_on_disk) in history_records.into_iter().take(shown_count) {
            let age = now.saturating_sub(rec.created_at_unix).max(0);
            if age < 86_400 {
                today.push((rec, *exists_on_disk));
            } else if age < 2 * 86_400 {
                yesterday.push((rec, *exists_on_disk));
            } else {
                earlier.push((rec, *exists_on_disk));
            }
        }

        for (label, bucket) in [
            ("Today", today),
            ("Yesterday", yesterday),
            ("Earlier", earlier),
        ] {
            if bucket.is_empty() {
                continue;
            }
            feed = feed.push(section_heading(label, palette));
            for (rec, exists_on_disk) in bucket {
                feed = feed.push(persisted_download_card(rec, exists_on_disk, palette));
            }
        }

        if total_history > shown_count {
            let remaining = total_history - shown_count;
            feed = feed.push(
                container(
                    button(
                        text(format!("Show more ({remaining} remaining)"))
                            .size(12.5)
                            .font(FONT_SANS),
                    )
                    .padding([7, 16])
                    .on_press(Message::LoadMoreDownloads)
                    .style(move |_, status| pill_button_style(palette, false, status)),
                )
                .width(Length::Fill)
                .align_x(Alignment::Center)
                .padding([6, 0]),
            );
        }
    }

    let main_pane = scrollable(
        container(feed)
            .width(Length::Fill)
            .align_x(Alignment::Center)
            .padding(Padding {
                top: 22.0,
                right: 28.0,
                bottom: 48.0,
                left: 28.0,
            }),
    )
    .width(Length::Fill)
    .height(Length::Fill);

    container(
        column![header_bar, hairline(palette), main_pane]
            .width(Length::Fill)
            .height(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .style(move |_| box_style(palette.bg_base, Color::TRANSPARENT, 0.0, 0.0))
    .into()
}

fn live_download_card<'a>(item: &'a DownloadItem, palette: GeistPalette) -> Element<'a, Message> {
    let badge = file_type_badge(&item.filename, true, palette);
    let ratio = item.progress_ratio();
    let filled = ((ratio * 1000.0).round() as u16).clamp(1, 1000);
    let empty = 1000_u16.saturating_sub(filled);

    let progress_bar: Element<'a, Message> = if empty == 0 {
        container(Space::new().width(Length::Fill).height(Length::Fixed(4.0)))
            .width(Length::Fill)
            .height(Length::Fixed(4.0))
            .style(move |_| box_style(palette.accent_blue, Color::TRANSPARENT, 0.0, 999.0))
            .into()
    } else {
        container(
            row![
                container(Space::new().width(Length::Fill).height(Length::Fixed(4.0)))
                    .width(Length::FillPortion(filled))
                    .height(Length::Fixed(4.0))
                    .style(move |_| box_style(palette.accent_blue, Color::TRANSPARENT, 0.0, 999.0)),
                Space::new()
                    .width(Length::FillPortion(empty))
                    .height(Length::Fixed(4.0)),
            ]
            .width(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fixed(4.0))
        .style(move |_| box_style(palette.bg_elevated, Color::TRANSPARENT, 0.0, 999.0))
        .into()
    };

    let reveal_path = item.file_path.clone();
    let host = short_host(&item.url);

    let info_col = column![
        text(&item.filename)
            .size(13.5)
            .font(FONT_SANS)
            .color(palette.text_primary)
            .wrapping(text::Wrapping::None),
        text(host)
            .size(11.5)
            .font(FONT_MONO)
            .color(palette.text_secondary)
            .wrapping(text::Wrapping::None),
        Space::new().height(Length::Fixed(4.0)),
        progress_bar,
        Space::new().height(Length::Fixed(2.0)),
        row![
            text(item.telemetry_label())
                .size(11.5)
                .font(FONT_MONO)
                .color(palette.text_secondary),
            Space::new().width(Length::Fill),
            button(
                row![
                    icons::view(Icon::Close, 11.0, palette.badge_red),
                    text("Cancel").size(11.5).font(FONT_SANS),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
            )
            .padding([5, 11])
            .on_press(Message::CancelDownload(item.id))
            .style(move |_, status| pill_button_style(palette, false, status)),
            button(text("Show in folder").size(11.5).font(FONT_SANS))
                .padding([5, 11])
                .on_press(Message::RevealDownloadInFolder(reveal_path))
                .style(move |_, status| pill_button_style(palette, false, status)),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    ]
    .spacing(3)
    .width(Length::Fill);

    container(
        row![badge, info_col]
            .spacing(16)
            .align_y(Alignment::Center)
            .padding([16, 18]),
    )
    .width(Length::Fill)
    .style(move |_| box_style(palette.bg_surface, palette.border_strong, 1.0, RADIUS_LG))
    .into()
}

fn persisted_download_card(
    rec: &DownloadRecord,
    exists_on_disk: bool,
    palette: GeistPalette,
) -> Element<'_, Message> {
    let is_interrupted = rec.status == "interrupted";
    let badge = file_type_badge(&rec.filename, !is_interrupted && exists_on_disk, palette);

    let host = if rec.url.is_empty() {
        String::from("Local file")
    } else {
        short_host(&rec.url)
    };

    let status_text = if is_interrupted {
        String::from("Interrupted")
    } else if !exists_on_disk {
        format!("Deleted · {}", format_bytes(rec.total_bytes))
    } else if rec.total_bytes > 0 {
        format!("Completed · {}", format_bytes(rec.total_bytes))
    } else {
        String::from("Completed")
    };

    let mut actions = row![].spacing(8).align_y(Alignment::Center);
    if exists_on_disk && !is_interrupted {
        actions = actions
            .push(
                button(text("Show in folder").size(11.5).font(FONT_SANS))
                    .padding([5, 11])
                    .on_press(Message::RevealDownloadInFolder(rec.file_path.clone()))
                    .style(move |_, status| pill_button_style(palette, true, status)),
            )
            .push(
                button(text("Open file").size(11.5).font(FONT_SANS))
                    .padding([5, 11])
                    .on_press(Message::OpenDownloadedFile(rec.file_path.clone()))
                    .style(move |_, status| pill_button_style(palette, false, status)),
            );
    } else {
        actions = actions.push(
            button(text("Open folder").size(11.5).font(FONT_SANS))
                .padding([5, 11])
                .on_press(Message::RevealDownloadInFolder(rec.file_path.clone()))
                .style(move |_, status| pill_button_style(palette, false, status)),
        );
    }

    let name_color = if is_interrupted || !exists_on_disk {
        palette.text_secondary
    } else {
        palette.text_primary
    };

    let info_col = column![
        container(
            text(&rec.filename)
                .size(13.5)
                .font(FONT_SANS)
                .color(name_color)
                .wrapping(text::Wrapping::None),
        )
        .width(Length::Fill)
        .clip(true),
        row![
            text(host)
                .size(11.5)
                .font(FONT_MONO)
                .color(palette.text_secondary),
            text("·")
                .size(11.5)
                .font(FONT_MONO)
                .color(palette.text_secondary),
            text(status_text)
                .size(11.5)
                .font(FONT_MONO)
                .color(if is_interrupted {
                    palette.badge_red
                } else {
                    palette.text_secondary
                }),
        ]
        .spacing(7)
        .align_y(Alignment::Center),
        Space::new().height(Length::Fixed(4.0)),
        actions,
    ]
    .spacing(3)
    .width(Length::Fill);

    let remove_btn = button(
        container(icons::view(Icon::Close, 12.5, palette.text_secondary))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(28.0))
    .height(Length::Fixed(28.0))
    .padding(0)
    .on_press(Message::DeleteDownloadRecord(rec.id))
    .style(move |_, status| icon_button_style(palette, status));

    container(
        row![badge, info_col, remove_btn]
            .spacing(16)
            .align_y(Alignment::Start)
            .padding([15, 18]),
    )
    .width(Length::Fill)
    .style(move |_| box_style(palette.bg_surface, palette.border, 1.0, RADIUS_LG))
    .into()
}

fn file_type_badge(
    filename: &str,
    active: bool,
    palette: GeistPalette,
) -> Element<'static, Message> {
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_uppercase)
        .filter(|s| !s.is_empty() && s.len() <= 4)
        .unwrap_or_else(|| String::from("FILE"));

    let fg = if active {
        palette.accent_blue
    } else {
        palette.text_secondary
    };

    container(
        column![
            icons::view(Icon::Download, 15.0, fg),
            text(ext).size(10).font(FONT_MONO).color(fg),
        ]
        .spacing(2)
        .align_x(Alignment::Center),
    )
    .width(Length::Fixed(48.0))
    .height(Length::Fixed(48.0))
    .align_x(Alignment::Center)
    .align_y(Alignment::Center)
    .style(move |_| box_style(palette.bg_elevated, palette.border, 1.0, RADIUS))
    .into()
}

fn section_heading(label: &'static str, palette: GeistPalette) -> Element<'static, Message> {
    container(
        text(label)
            .size(13.5)
            .font(FONT_SANS)
            .color(palette.text_secondary),
    )
    .padding(Padding {
        top: 4.0,
        right: 0.0,
        bottom: 0.0,
        left: 4.0,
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

fn short_host(url: &str) -> String {
    let stripped = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let host = stripped.split('/').next().unwrap_or(stripped);
    host.strip_prefix("www.").unwrap_or(host).to_owned()
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}
