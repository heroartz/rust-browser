//! `velo://history` — Chrome-inspired full-page Browsing History view:
//! - Top 56px header with centered rounded-pill live search bar
//! - Left 240px sidebar with filter pills (`All history`, `Today`, `Last 7 days`, `Most visited`)
//!   plus quick actions (`Import from Chrome`, `Clear browsing data`)
//! - Centered date-grouped cards (`Today`, `Yesterday`, `This week`, `Older`) with
//!   domain badges, single-line titles, hover rows, and 1-click single-item removal.

use crate::app::Message;
use crate::icons::{self, Icon};
use crate::theme::{
    FONT_MONO, FONT_SANS, GeistPalette, RADIUS, RADIUS_LG, box_style, hairline_style,
    icon_button_style, input_style, palette_row_style, pill_button_style,
};
use iced::widget::{Id, Space, button, column, container, row, scrollable, text, text_input};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding};
use std::time::{SystemTime, UNIX_EPOCH};
use velo_core::HistoryEntry;

pub const HISTORY_SEARCH_ID: &str = "velo_history_search_input";

/// Left-sidebar filter tabs on `velo://history`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HistoryFilter {
    #[default]
    All,
    Today,
    LastWeek,
    MostVisited,
}

impl HistoryFilter {
    const ALL_TABS: [(Self, &'static str, Icon); 4] = [
        (Self::All, "All history", Icon::History),
        (Self::Today, "Today", Icon::Globe),
        (Self::LastWeek, "Last 7 days", Icon::Tabs),
        (Self::MostVisited, "Most visited", Icon::StarFilled),
    ];

    /// Optional Unix timestamp cutoff for SQLite filtering.
    #[must_use]
    pub fn since_unix(self) -> Option<i64> {
        let now = unix_now();
        match self {
            Self::All | Self::MostVisited => None,
            Self::Today => Some(now.saturating_sub(86_400)),
            Self::LastWeek => Some(now.saturating_sub(7 * 86_400)),
        }
    }

    #[must_use]
    pub const fn sort_by_visits(self) -> bool {
        matches!(self, Self::MostVisited)
    }
}

pub fn view<'a>(
    palette: GeistPalette,
    entries: &'a [HistoryEntry],
    search_query: &'a str,
    filter: HistoryFilter,
    visible_limit: usize,
) -> Element<'a, Message> {
    // -------------------------------------------------------------------------
    // Top Chrome-style 56px Header Bar with centered pill search
    // -------------------------------------------------------------------------
    let mut search_row = row![
        icons::view(Icon::Search, 15.0, palette.text_secondary),
        text_input("Search history", search_query)
            .id(Id::new(HISTORY_SEARCH_ID))
            .on_input(Message::HistorySearchChanged)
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
            .on_press(Message::HistorySearchChanged(String::new()))
            .style(move |_, status| icon_button_style(palette, status)),
        );
    }

    let search_pill = container(search_row)
        .width(Length::Fill)
        .max_width(540.0)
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
        icons::view(Icon::History, 18.0, palette.accent_blue),
        text("History")
            .size(17)
            .font(FONT_SANS)
            .color(palette.text_primary),
    ]
    .spacing(10)
    .width(Length::Fixed(216.0))
    .align_y(Alignment::Center);

    let count_pill = container(
        text(format!("{} items", entries.len()))
            .size(11.5)
            .font(FONT_MONO)
            .color(palette.text_secondary),
    )
    .padding([4, 10])
    .style(move |_| box_style(palette.bg_surface, palette.border, 1.0, 999.0));

    let header_bar = container(
        row![
            left_brand,
            Space::new().width(Length::Fill),
            search_pill,
            Space::new().width(Length::Fill),
            count_pill,
        ]
        .height(Length::Fill)
        .align_y(Alignment::Center)
        .padding([0, 20]),
    )
    .width(Length::Fill)
    .height(Length::Fixed(56.0))
    .style(move |_| box_style(palette.bg_base, palette.border, 0.0, 0.0));

    // -------------------------------------------------------------------------
    // Left 240px Chrome-style Navigation Rail
    // -------------------------------------------------------------------------
    let mut sidebar = column![]
        .spacing(4)
        .width(Length::Fixed(236.0))
        .padding(Padding {
            top: 16.0,
            right: 12.0,
            bottom: 16.0,
            left: 12.0,
        });

    for (kind, label, ic) in HistoryFilter::ALL_TABS {
        sidebar = sidebar.push(filter_nav_pill(kind, label, ic, filter == kind, palette));
    }

    sidebar = sidebar.push(Space::new().height(Length::Fixed(10.0)));
    sidebar = sidebar.push(hairline(palette));
    sidebar = sidebar.push(Space::new().height(Length::Fixed(10.0)));

    sidebar = sidebar.push(sidebar_action_row(
        Icon::Upload,
        "Import from Chrome",
        Message::OpenImportSettings,
        false,
        palette,
    ));
    sidebar = sidebar.push(sidebar_action_row(
        Icon::Trash,
        "Clear browsing data",
        Message::ClearHistory,
        true,
        palette,
    ));

    // -------------------------------------------------------------------------
    // Right Scrollable Date-Grouped History Cards
    // -------------------------------------------------------------------------
    let now = unix_now();
    let total_entries = entries.len();
    let shown_count = total_entries.min(visible_limit.max(1));
    let visible_entries = &entries[..shown_count];
    let mut feed = column![].spacing(18).width(Length::Fill).max_width(760.0);

    if entries.is_empty() {
        let empty_title = if search_query.trim().is_empty() {
            "Your browsing history is empty"
        } else {
            "No history entries match your search"
        };
        let empty_sub = if search_query.trim().is_empty() {
            "Pages you visit in Velo or import from Chrome will appear here grouped by date."
        } else {
            "Try searching with a different domain or keyword."
        };
        let empty_card = container(
            column![
                icons::view(Icon::History, 28.0, palette.text_secondary),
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
                    text("Import History from Chrome")
                        .size(12.5)
                        .font(FONT_SANS)
                )
                .padding([7, 14])
                .on_press(Message::OpenImportSettings)
                .style(move |_, status| pill_button_style(palette, true, status)),
            ]
            .spacing(8)
            .align_x(Alignment::Center)
            .padding([36, 24]),
        )
        .width(Length::Fill)
        .align_x(Alignment::Center)
        .style(move |_| box_style(palette.bg_surface, palette.border, 1.0, RADIUS_LG));

        feed = feed.push(empty_card);
    } else if filter == HistoryFilter::MostVisited {
        let rows: Vec<Element<'a, Message>> = visible_entries
            .iter()
            .map(|entry| history_item_row(entry, now, true, palette))
            .collect();
        feed = feed.push(history_group_card("Most visited sites", rows, palette));
    } else {
        let mut today = Vec::new();
        let mut yesterday = Vec::new();
        let mut this_week = Vec::new();
        let mut older = Vec::new();

        for entry in visible_entries {
            let age = now.saturating_sub(entry.last_visited_unix).max(0);
            if age < 86_400 {
                today.push(entry);
            } else if age < 2 * 86_400 {
                yesterday.push(entry);
            } else if age < 7 * 86_400 {
                this_week.push(entry);
            } else {
                older.push(entry);
            }
        }

        for (heading, bucket) in [
            ("Today", today),
            ("Yesterday", yesterday),
            ("Earlier this week", this_week),
            ("Older", older),
        ] {
            if bucket.is_empty() {
                continue;
            }
            let rows: Vec<Element<'a, Message>> = bucket
                .into_iter()
                .map(|entry| history_item_row(entry, now, false, palette))
                .collect();
            feed = feed.push(history_group_card(heading, rows, palette));
        }
    }

    if total_entries > shown_count {
        let remaining = total_entries - shown_count;
        feed = feed.push(
            container(
                button(
                    text(format!("Show more ({remaining} remaining)"))
                        .size(12.5)
                        .font(FONT_SANS),
                )
                .padding([7, 16])
                .on_press(Message::LoadMoreHistory)
                .style(move |_, status| pill_button_style(palette, false, status)),
            )
            .width(Length::Fill)
            .align_x(Alignment::Center)
            .padding([4, 0]),
        );
    }

    let main_pane = scrollable(
        container(feed)
            .width(Length::Fill)
            .align_x(Alignment::Center)
            .padding(Padding {
                top: 20.0,
                right: 28.0,
                bottom: 48.0,
                left: 28.0,
            }),
    )
    .width(Length::Fill)
    .height(Length::Fill);

    let body = row![
        container(sidebar)
            .height(Length::Fill)
            .style(move |_| box_style(palette.bg_base, Color::TRANSPARENT, 0.0, 0.0)),
        container(Space::new().width(Length::Fixed(1.0)).height(Length::Fill))
            .style(move |_| hairline_style(palette)),
        main_pane,
    ]
    .width(Length::Fill)
    .height(Length::Fill);

    container(
        column![header_bar, hairline(palette), body]
            .width(Length::Fill)
            .height(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .style(move |_| box_style(palette.bg_base, Color::TRANSPARENT, 0.0, 0.0))
    .into()
}

fn history_group_card<'a>(
    heading: &'static str,
    rows: Vec<Element<'a, Message>>,
    palette: GeistPalette,
) -> Element<'a, Message> {
    let header = container(
        row![
            text(heading)
                .size(13.5)
                .font(FONT_SANS)
                .color(palette.text_primary),
            Space::new().width(Length::Fill),
            text(format!("{} visits", rows.len()))
                .size(11)
                .font(FONT_MONO)
                .color(palette.text_secondary),
        ]
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .padding([12, 18]);

    let mut list = column![header, hairline(palette)].spacing(0);
    for item in rows {
        list = list.push(item);
    }

    container(list)
        .width(Length::Fill)
        .style(move |_| box_style(palette.bg_surface, palette.border, 1.0, RADIUS_LG))
        .into()
}

fn history_item_row(
    entry: &HistoryEntry,
    now_unix: i64,
    show_visit_badge: bool,
    palette: GeistPalette,
) -> Element<'_, Message> {
    let host = short_host(&entry.url);
    let badge_letter = host
        .chars()
        .next()
        .map_or('W', |c| c.to_ascii_uppercase())
        .to_string();
    let time_label = format_relative_time(entry.last_visited_unix, now_unix);
    let open_url = entry.url.clone();
    let new_tab_url = entry.url.clone();
    let entry_id = entry.id;

    let domain_badge = container(
        text(badge_letter)
            .size(11)
            .font(FONT_MONO)
            .color(palette.text_primary),
    )
    .width(Length::Fixed(24.0))
    .height(Length::Fixed(24.0))
    .align_x(Alignment::Center)
    .align_y(Alignment::Center)
    .style(move |_| box_style(palette.bg_elevated, palette.border, 1.0, 6.0));

    let mut main_click_row = row![
        container(
            text(time_label)
                .size(11.5)
                .font(FONT_MONO)
                .color(palette.text_secondary)
                .wrapping(text::Wrapping::None),
        )
        .width(Length::Fixed(64.0))
        .align_y(Alignment::Center),
        domain_badge,
        container(
            text(&entry.title)
                .size(13)
                .font(FONT_SANS)
                .color(palette.text_primary)
                .wrapping(text::Wrapping::None),
        )
        .width(Length::FillPortion(5))
        .clip(true),
        container(
            text(host)
                .size(11.5)
                .font(FONT_MONO)
                .color(palette.text_secondary)
                .wrapping(text::Wrapping::None),
        )
        .width(Length::FillPortion(2))
        .clip(true),
    ]
    .spacing(12)
    .height(Length::Fill)
    .align_y(Alignment::Center);

    if show_visit_badge {
        main_click_row = main_click_row.push(
            container(
                text(format!("{}x", entry.visit_count))
                    .size(10.5)
                    .font(FONT_MONO)
                    .color(palette.accent_blue),
            )
            .padding([2, 7])
            .style(move |_| box_style(palette.bg_elevated, palette.border, 1.0, 999.0)),
        );
    }

    let open_btn = button(main_click_row)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding([0, 14])
        .on_press(Message::NavigateCurrent(open_url))
        .style(move |_, status| palette_row_style(palette, false, status));

    let new_tab_btn = button(
        container(icons::view(
            Icon::ExternalLink,
            12.5,
            palette.text_secondary,
        ))
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Alignment::Center)
        .align_y(Alignment::Center),
    )
    .width(Length::Fixed(28.0))
    .height(Length::Fixed(28.0))
    .padding(0)
    .on_press(Message::OpenUrlInNewTab(new_tab_url))
    .style(move |_, status| icon_button_style(palette, status));

    let delete_btn = button(
        container(icons::view(Icon::Close, 12.0, palette.text_secondary))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(28.0))
    .height(Length::Fixed(28.0))
    .padding(0)
    .on_press(Message::DeleteHistoryEntry(entry_id))
    .style(move |_, status| icon_button_style(palette, status));

    container(
        row![open_btn, new_tab_btn, delete_btn]
            .spacing(4)
            .height(Length::Fill)
            .align_y(Alignment::Center)
            .padding(Padding {
                top: 0.0,
                right: 10.0,
                bottom: 0.0,
                left: 4.0,
            }),
    )
    .width(Length::Fill)
    .height(Length::Fixed(42.0))
    .into()
}

fn filter_nav_pill(
    kind: HistoryFilter,
    label: &'static str,
    ic: Icon,
    selected: bool,
    palette: GeistPalette,
) -> Element<'static, Message> {
    let fg = if selected {
        palette.accent_blue
    } else {
        palette.text_secondary
    };
    let active_bg = Color {
        a: 0.14,
        ..palette.accent_blue
    };

    button(
        row![
            icons::view(ic, 14.5, fg),
            text(label).size(13).font(FONT_SANS).color(if selected {
                palette.text_primary
            } else {
                palette.text_secondary
            }),
        ]
        .spacing(11)
        .align_y(Alignment::Center)
        .padding([9, 14]),
    )
    .width(Length::Fill)
    .padding(0)
    .on_press(Message::SelectHistoryFilter(kind))
    .style(move |_, status| {
        let bg = if selected {
            active_bg
        } else if matches!(status, button::Status::Hovered) {
            palette.bg_hover
        } else {
            Color::TRANSPARENT
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: fg,
            border: Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: 999.0.into(),
            },
            ..button::Style::default()
        }
    })
    .into()
}

fn sidebar_action_row(
    ic: Icon,
    label: &'static str,
    msg: Message,
    danger: bool,
    palette: GeistPalette,
) -> Element<'static, Message> {
    let tint = if danger {
        palette.badge_red
    } else {
        palette.text_secondary
    };
    button(
        row![
            icons::view(ic, 14.0, tint),
            text(label).size(12.5).font(FONT_SANS).color(if danger {
                palette.text_primary
            } else {
                palette.text_secondary
            }),
        ]
        .spacing(11)
        .align_y(Alignment::Center)
        .padding([9, 14]),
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

fn format_relative_time(ts_unix: i64, now_unix: i64) -> String {
    if ts_unix <= 0 {
        return String::from("--");
    }
    let diff = now_unix.saturating_sub(ts_unix).max(0);
    if diff < 60 {
        String::from("Just now")
    } else if diff < 3_600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86_400 {
        format!("{}h ago", diff / 3_600)
    } else if diff < 7 * 86_400 {
        format!("{}d ago", diff / 86_400)
    } else {
        format!("{}w ago", (diff / (7 * 86_400)).max(1))
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}
