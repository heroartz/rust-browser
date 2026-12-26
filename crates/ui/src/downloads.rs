//! Minimalist Vercel / Geist Downloads Popover with live monospace speed, ETA,
//! progress bar, and Windows File Explorer integration (`explorer.exe /select`).

use crate::anim::{lerp, with_alpha};
use crate::app::Message;
use crate::icons::{self, Icon};
use crate::theme::{
    FONT_MONO, FONT_SANS, GeistPalette, RADIUS, box_style, hairline_style, pill_button_style,
};
use iced::widget::{Space, button, column, container, row, scrollable, text};
use iced::{Alignment, Element, Length, Padding};
use std::path::PathBuf;
use std::time::Instant;
use velo_engine::{DownloadStatus, DownloadUpdate};

/// Exact logical width reserved for the docked Downloads side panel.
pub const DOWNLOADS_PANEL_WIDTH: i32 = 340;

/// Tracked file download state with rolling transfer speed estimation.
#[derive(Debug, Clone)]
pub struct DownloadItem {
    pub id: u64,
    pub url: String,
    pub filename: String,
    pub file_path: PathBuf,
    pub received_bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed_bps: u64,
    pub status: DownloadStatus,
    started_at: Instant,
}

impl DownloadItem {
    #[must_use]
    pub fn from_update(update: &DownloadUpdate) -> Self {
        let raw_name = update
            .file_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("download");
        let filename = velo_core::sanitize_download_filename(raw_name);

        Self {
            id: update.download_id,
            url: update.url.clone(),
            filename,
            file_path: update.file_path.clone(),
            received_bytes: update.received_bytes,
            total_bytes: update.total_bytes,
            speed_bps: 0,
            status: update.status,
            started_at: Instant::now(),
        }
    }

    pub fn apply_update(&mut self, update: &DownloadUpdate) {
        if !update.url.is_empty() {
            self.url.clone_from(&update.url);
        }
        if !update.file_path.as_os_str().is_empty() {
            self.file_path.clone_from(&update.file_path);
            if let Some(name) = update.file_path.file_name().and_then(|n| n.to_str())
                && !name.is_empty()
            {
                self.filename = velo_core::sanitize_download_filename(name);
            }
        }
        self.received_bytes = update.received_bytes;
        if update.total_bytes.is_some() {
            self.total_bytes = update.total_bytes;
        }
        self.status = update.status;

        let elapsed = self.started_at.elapsed().as_secs_f64();
        if elapsed > 0.15 && self.received_bytes > 0 {
            self.speed_bps = (self.received_bytes as f64 / elapsed) as u64;
        }
    }

    #[must_use]
    pub fn progress_ratio(&self) -> f32 {
        match (self.status, self.total_bytes) {
            (DownloadStatus::Completed, _) => 1.0,
            (_, Some(total)) if total > 0 => {
                (self.received_bytes as f32 / total as f32).clamp(0.0, 1.0)
            }
            _ => 0.0,
        }
    }

    #[must_use]
    pub fn telemetry_label(&self) -> String {
        match self.status {
            DownloadStatus::Completed => format!("Done · {}", format_bytes(self.received_bytes)),
            DownloadStatus::Interrupted => String::from("Interrupted"),
            DownloadStatus::InProgress => {
                let speed = format!("{}/s", format_bytes(self.speed_bps));
                match self.total_bytes {
                    Some(total) if total > 0 => {
                        let eta = if self.speed_bps > 0 && total > self.received_bytes {
                            format!(
                                " · {}s left",
                                (total - self.received_bytes) / self.speed_bps
                            )
                        } else {
                            String::new()
                        };
                        format!(
                            "{} / {} · {}{}",
                            format_bytes(self.received_bytes),
                            format_bytes(total),
                            speed,
                            eta
                        )
                    }
                    _ => format!("{} · {}", format_bytes(self.received_bytes), speed),
                }
            }
        }
    }
}

/// Renders the docked Vercel/Zen Downloads side panel beside the live WebView2 page.
pub fn view_panel(
    items: &[DownloadItem],
    palette: GeistPalette,
    open_t: f32,
) -> Element<'_, Message> {
    let t = open_t.clamp(0.0, 1.0);
    let top_slide = lerp(7.0, 0.0, t);
    let mut anim_palette = palette;
    anim_palette.text_primary = with_alpha(palette.text_primary, lerp(0.35, 1.0, t));
    anim_palette.text_secondary = with_alpha(palette.text_secondary, lerp(0.35, 1.0, t));
    let palette = anim_palette;
    let header = container(
        row![
            icons::view(Icon::Download, 14.0, palette.text_primary),
            text("Downloads")
                .size(13)
                .font(FONT_SANS)
                .color(palette.text_primary),
            Space::new().width(Length::Fill),
            button(icons::view(Icon::Close, 12.0, palette.text_secondary))
                .padding([4, 6])
                .on_press(Message::ToggleDownloadsPopover)
                .style(move |_, status| pill_button_style(palette, false, status)),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    )
    .padding([10, 14]);

    let sep = container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
        .style(move |_| hairline_style(palette));

    let mut list = column![].spacing(8).padding([10, 12]);
    if items.is_empty() {
        list = list.push(
            container(
                text("No downloads in this session.")
                    .size(12)
                    .font(FONT_SANS)
                    .color(palette.text_secondary),
            )
            .padding([18, 6]),
        );
    } else {
        for item in items.iter().rev() {
            list = list.push(download_row(item, palette));
        }
    }

    let footer = container(
        button(
            row![
                text("Full Downloads History")
                    .size(12)
                    .font(FONT_SANS)
                    .color(palette.text_primary),
                Space::new().width(Length::Fill),
                text("Ctrl+J")
                    .size(11)
                    .font(FONT_MONO)
                    .color(palette.text_secondary),
            ]
            .align_y(Alignment::Center)
            .padding([6, 10]),
        )
        .width(Length::Fill)
        .padding(0)
        .on_press(Message::OpenDownloadsPage)
        .style(move |_, status| pill_button_style(palette, false, status)),
    )
    .padding([8, 12]);

    let sep_bot = container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
        .style(move |_| hairline_style(palette));

    container(column![
        Space::new().height(Length::Fixed(top_slide)),
        header,
        sep,
        scrollable(list).height(Length::Fill),
        sep_bot,
        footer,
    ])
    .width(Length::Fixed(DOWNLOADS_PANEL_WIDTH as f32))
    .height(Length::Fill)
    .style(move |_| box_style(palette.bg_surface, palette.border, 1.0, 0.0))
    .into()
}

fn download_row<'a>(item: &'a DownloadItem, palette: GeistPalette) -> Element<'a, Message> {
    let ratio = item.progress_ratio();
    let filled_portion = ((ratio * 1000.0).round() as u16).clamp(1, 1000);
    let empty_portion = 1000_u16.saturating_sub(filled_portion);

    let bar_fill_color = match item.status {
        DownloadStatus::Completed => palette.text_primary,
        DownloadStatus::Interrupted => palette.danger_hover,
        DownloadStatus::InProgress => palette.accent_blue,
    };

    let progress_bar: Element<'a, Message> = if empty_portion == 0 {
        container(Space::new().width(Length::Fill).height(Length::Fixed(3.0)))
            .width(Length::Fill)
            .height(Length::Fixed(3.0))
            .style(move |_| box_style(bar_fill_color, palette.border, 0.0, 2.0))
            .into()
    } else {
        container(
            row![
                container(Space::new().width(Length::Fill).height(Length::Fixed(3.0)))
                    .width(Length::FillPortion(filled_portion))
                    .height(Length::Fixed(3.0))
                    .style(move |_| box_style(bar_fill_color, palette.border, 0.0, 2.0)),
                Space::new()
                    .width(Length::FillPortion(empty_portion))
                    .height(Length::Fixed(3.0)),
            ]
            .width(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fixed(3.0))
        .style(move |_| box_style(palette.bg_elevated, palette.border, 0.0, 2.0))
        .into()
    };

    let reveal_path = item.file_path.clone();
    let mut actions = row![].spacing(6).align_y(Alignment::Center);
    if item.status == DownloadStatus::InProgress {
        actions = actions.push(
            button(
                row![
                    icons::view(Icon::Close, 10.0, palette.badge_red),
                    text("Cancel")
                        .size(11)
                        .font(FONT_SANS)
                        .color(palette.text_primary),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .padding([3, 8])
            .on_press(Message::CancelDownload(item.id))
            .style(move |_, status| pill_button_style(palette, false, status)),
        );
    } else {
        actions = actions.push(
            button(text("Show in Folder").size(11).font(FONT_MONO))
                .padding([3, 8])
                .on_press(Message::RevealDownloadInFolder(reveal_path))
                .style(move |_, status| pill_button_style(palette, false, status)),
        );
    }

    container(
        column![
            row![
                text(&item.filename)
                    .size(12)
                    .font(FONT_SANS)
                    .color(palette.text_primary),
                Space::new().width(Length::Fill),
                actions,
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            progress_bar,
            text(item.telemetry_label())
                .size(11)
                .font(FONT_MONO)
                .color(palette.text_secondary),
        ]
        .spacing(6),
    )
    .width(Length::Fill)
    .padding(Padding::from([10, 12]))
    .style(move |_| box_style(palette.bg_base, palette.border, 1.0, RADIUS))
    .into()
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}
