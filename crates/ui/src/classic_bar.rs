//! Chrome-style 2-row classic top bar (`LayoutMode::ClassicTop`):
//! - Row 1 (`38px`): Rounded-top tabs + thin dividers + `+` + `HTCAPTION` drag gap + `[— □ ×]`
//! - Row 2 (`42px`): `[← → ↻]` + full pill-shaped Omnibox (blue focus ring) + `[↓]` + `[RAM]` + `[•••]`

use crate::anim::{UiAnimations, lerp_color};
use crate::app::Message;
use crate::icons::{self, Icon};
use crate::theme::{
    FONT_MONO, FONT_SANS, GeistPalette, box_style, hairline_style, icon_button_style, input_style,
    tab_close_button_style, window_control_style,
};
use crate::topbar::{ADDRESS_BAR_ID, CONTROL_BTN_WIDTH};
use iced::border::Radius;
use iced::widget::{Id, Space, button, column, container, mouse_area, row, text, text_input};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding};
use velo_core::{PageTarget, TabId, TabMemoryState, TabMeta};
use velo_win_platform::frameless::TitlebarMetrics;

pub const CLASSIC_TAB_ROW_HEIGHT: i32 = 38;
pub const CLASSIC_NAV_ROW_HEIGHT: i32 = 42;
pub const CLASSIC_TOTAL_HEIGHT: i32 = CLASSIC_TAB_ROW_HEIGHT + CLASSIC_NAV_ROW_HEIGHT; // 80px

const PINNED_TAB_W: i32 = 42;
const NEW_TAB_BTN_W: i32 = 30;
const MIN_DRAG_GAP: i32 = 64;

/// Computes responsive logical tab width for Chrome-style top tabs so tabs never collide with `[— □ ×]`.
#[must_use]
pub fn classic_tab_width_logical(window_width_logical: f32, tabs: &[TabMeta]) -> i32 {
    let win_w = (window_width_logical.round() as i32).max(720);
    let controls_w = (CONTROL_BTN_WIDTH as i32) * 3; // 132px
    let pinned_count = tabs.iter().filter(|t| t.pinned).count() as i32;
    let normal_count = (tabs.len() as i32 - pinned_count).max(0);
    let available =
        win_w - 16 - (pinned_count * (PINNED_TAB_W + 2)) - NEW_TAB_BTN_W - MIN_DRAG_GAP - controls_w;

    if normal_count == 0 {
        200
    } else {
        (available / normal_count).clamp(78, 210)
    }
}

/// Computes `TitlebarMetrics` for `LayoutMode::ClassicTop`:
/// - `titlebar_height_logical = 38` (Row 1 only -> Row 2 is ALWAYS `HTCLIENT`!)
/// - `viewport_top_logical = 82` (`38 + 42 + 2px` progress bar)
/// - `sidebar_width_logical = 0`, `frame_padding_logical = 0` (full edge-to-edge web viewport!)
#[must_use]
pub fn classic_titlebar_metrics(window_width_logical: f32, tabs: &[TabMeta]) -> TitlebarMetrics {
    let normal_w = classic_tab_width_logical(window_width_logical, tabs);
    let tabs_w: i32 = tabs
        .iter()
        .map(|t| if t.pinned { PINNED_TAB_W + 2 } else { normal_w + 2 })
        .sum();
    let left_interactive = 14 + tabs_w + NEW_TAB_BTN_W + 10;

    TitlebarMetrics {
        titlebar_height_logical: CLASSIC_TAB_ROW_HEIGHT,
        viewport_top_logical: CLASSIC_TOTAL_HEIGHT + 2,
        sidebar_width_logical: 0,
        frame_padding_logical: 0,
        resize_border_logical: 6,
        control_button_width_logical: CONTROL_BTN_WIDTH as i32,
        control_button_count: 3,
        interactive_left_width_logical: left_interactive,
        interactive_right_extra_logical: 0,
        panel_right_inset_logical: 0,
        panel_left_inset_logical: 0,
        fullscreen: false,
    }
}

pub struct ClassicBarProps<'a> {
    pub palette: GeistPalette,
    pub window_width_logical: f32,
    pub tabs: &'a [TabMeta],
    pub active_tab_id: Option<TabId>,
    pub hovered_tab_id: Option<TabId>,
    pub address_value: &'a str,
    pub address_focused: bool,
    pub anim: &'a UiAnimations,
    pub can_navigate_web: bool,
    pub is_bookmarked: bool,
    pub adblock_active_here: bool,
    pub blocked_count: u64,
    pub active_downloads: usize,
    pub show_ram_badge: bool,
    pub app_ram_mb: u64,
    pub menu_open: bool,
}

pub fn view<'a>(props: ClassicBarProps<'a>) -> Element<'a, Message> {
    let palette = props.palette;
    let normal_w = classic_tab_width_logical(props.window_width_logical, props.tabs) as f32;

    // -------------------------------------------------------------------------
    // Row 1 (38px): Chrome-style rounded-top tab strip + [— □ ×]
    // -------------------------------------------------------------------------
    let mut tab_strip = row![].spacing(2).align_y(Alignment::End);
    let tab_count = props.tabs.len();

    for (idx, tab) in props.tabs.iter().enumerate() {
        let is_active = Some(tab.id) == props.active_tab_id;
        let is_hovered = Some(tab.id) == props.hovered_tab_id;
        let next_is_active = idx + 1 < tab_count
            && Some(props.tabs[idx + 1].id) == props.active_tab_id;

        let width = if tab.pinned {
            PINNED_TAB_W as f32
        } else {
            normal_w
        };
        tab_strip = tab_strip.push(classic_tab_pill(tab, is_active, is_hovered, width, palette));

        // Subtle vertical divider between adjacent inactive tabs (just like Chrome)
        if !is_active && !next_is_active && idx + 1 < tab_count {
            tab_strip = tab_strip.push(
                container(
                    container(Space::new().width(Length::Fixed(1.0)).height(Length::Fixed(16.0)))
                        .style(move |_| hairline_style(palette)),
                )
                .height(Length::Fixed(32.0))
                .align_y(Alignment::Center),
            );
        }
    }

    let new_tab_btn = container(
        button(
            container(icons::view(Icon::Plus, 13.5, palette.text_secondary))
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Alignment::Center)
                .align_y(Alignment::Center),
        )
        .width(Length::Fixed(28.0))
        .height(Length::Fixed(28.0))
        .padding(0)
        .on_press(Message::NewTab)
        .style(move |_, status| icon_button_style(palette, status)),
    )
    .height(Length::Fill)
    .align_y(Alignment::Center)
    .padding(Padding {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: 4.0,
    });

    let window_controls = row![
        window_control_btn(Icon::Minimize, Message::Minimize, false, palette),
        window_control_btn(Icon::Maximize, Message::ToggleMaximize, false, palette),
        window_control_btn(Icon::Close, Message::Close, true, palette),
    ]
    .align_y(Alignment::Center);

    let tab_row = container(
        row![
            Space::new().width(Length::Fixed(8.0)),
            tab_strip,
            new_tab_btn,
            Space::new().width(Length::Fill),
            window_controls,
        ]
        .height(Length::Fill)
        .align_y(Alignment::End),
    )
    .width(Length::Fill)
    .height(Length::Fixed(CLASSIC_TAB_ROW_HEIGHT as f32))
    .style(move |_| box_style(palette.bg_base, palette.border, 0.0, 0.0));

    // -------------------------------------------------------------------------
    // Row 2 (42px): [← → ↻] + Full Pill Omnibox + [↓] + [App RAM MB] + [•••]
    // -------------------------------------------------------------------------
    let nav_cluster = row![
        toolbar_icon_btn(Icon::ArrowLeft, Message::GoBack, palette, props.can_navigate_web, false),
        toolbar_icon_btn(
            Icon::ArrowRight,
            Message::GoForward,
            palette,
            props.can_navigate_web,
            false,
        ),
        toolbar_icon_btn(Icon::Refresh, Message::Reload, palette, props.can_navigate_web, false),
    ]
    .spacing(2)
    .align_y(Alignment::Center);

    let active_target = props
        .tabs
        .iter()
        .find(|t| Some(t.id) == props.active_tab_id)
        .map(|t| &t.target);

    let omnibox = classic_pill_omnibox(
        palette,
        props.address_value,
        props.address_focused,
        props.anim.address_focus.value(),
        active_target,
        props.can_navigate_web,
        props.is_bookmarked,
        props.adblock_active_here,
        props.blocked_count,
    );

    let dl_color = if props.active_downloads > 0 {
        palette.accent_blue
    } else {
        palette.text_secondary
    };
    let dl_btn = button(
        container(icons::view(Icon::Download, 13.5, dl_color))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(28.0))
    .height(Length::Fixed(28.0))
    .padding(0)
    .on_press(Message::ToggleDownloadsPopover)
    .style(move |_, status| icon_button_style(palette, status));

    let mut right_actions = row![dl_btn].spacing(4).align_y(Alignment::Center);

    if props.show_ram_badge {
        let ram_pill = button(
            text(format!("{} MB", props.app_ram_mb))
                .size(11)
                .font(FONT_MONO)
                .color(palette.text_secondary),
        )
        .padding([4, 8])
        .on_press(Message::NavigateCurrent(String::from("velo://about")))
        .style(move |_, status| icon_button_style(palette, status));
        right_actions = right_actions.push(ram_pill);
    }

    let menu_btn = toolbar_icon_btn(
        Icon::MoreHorizontal,
        Message::ToggleAppMenu,
        palette,
        true,
        props.menu_open,
    );
    right_actions = right_actions.push(menu_btn);

    let nav_row = container(
        row![nav_cluster, omnibox, right_actions]
            .spacing(10)
            .height(Length::Fill)
            .align_y(Alignment::Center)
            .padding(Padding {
                top: 0.0,
                right: 10.0,
                bottom: 0.0,
                left: 8.0,
            }),
    )
    .width(Length::Fill)
    .height(Length::Fixed(CLASSIC_NAV_ROW_HEIGHT as f32))
    .style(move |_| box_style(palette.bg_surface, palette.border, 0.0, 0.0));

    column![tab_row, nav_row].width(Length::Fill).into()
}

fn classic_tab_pill<'a>(
    tab: &'a TabMeta,
    is_active: bool,
    is_hovered: bool,
    width: f32,
    palette: GeistPalette,
) -> Element<'a, Message> {
    let tab_id = tab.id;
    let is_sleeping = !is_active
        && tab.target.is_web()
        && matches!(
            tab.memory_state,
            TabMemoryState::SoftSleep | TabMemoryState::Discarded
        );

    let title_color = if is_active {
        palette.text_primary
    } else if is_sleeping {
        Color {
            a: 0.56,
            ..palette.text_secondary
        }
    } else if is_hovered {
        palette.text_primary
    } else {
        palette.text_secondary
    };

    let ic = if tab.pinned {
        Icon::Pin
    } else if is_sleeping {
        Icon::Moon
    } else {
        Icon::Globe
    };

    let max_chars = if width < 105.0 {
        7
    } else if width < 150.0 {
        13
    } else {
        20
    };

    let mut content = row![icons::view(
        ic,
        13.0,
        if tab.pinned && is_active {
            palette.accent_blue
        } else {
            title_color
        },
    )]
    .spacing(7)
    .align_y(Alignment::Center);

    if !tab.pinned {
        content = content.push(
            text(truncate_ellipsis(&tab.title, max_chars))
                .size(12)
                .font(FONT_SANS)
                .color(title_color),
        );
        content = content.push(Space::new().width(Length::Fill));

        if is_active || is_hovered {
            let close_btn = button(
                container(icons::view(Icon::Close, 10.0, palette.text_secondary))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Alignment::Center)
                    .align_y(Alignment::Center),
            )
            .width(Length::Fixed(18.0))
            .height(Length::Fixed(18.0))
            .padding(0)
            .on_press(Message::CloseTab(tab_id))
            .style(move |_, status| tab_close_button_style(palette, status));
            content = content.push(close_btn);
        }
    }

    let padded = content
        .height(Length::Fill)
        .padding(Padding {
            top: 0.0,
            right: if tab.pinned { 0.0 } else { 6.0 },
            bottom: 0.0,
            left: if tab.pinned { 12.0 } else { 10.0 },
        });

    let pill = button(padded)
        .width(Length::Fixed(width))
        .height(Length::Fixed(32.0))
        .padding(0)
        .on_press(Message::SelectTab(tab_id))
        .style(move |_, status| {
            let bg = if is_active {
                palette.bg_surface
            } else if matches!(status, button::Status::Hovered) {
                palette.bg_hover
            } else {
                Color::TRANSPARENT
            };
            button::Style {
                background: Some(Background::Color(bg)),
                text_color: title_color,
                border: Border {
                    color: Color::TRANSPARENT,
                    width: 0.0,
                    radius: Radius {
                        top_left: 8.0,
                        top_right: 8.0,
                        bottom_right: 0.0,
                        bottom_left: 0.0,
                    },
                },
                ..button::Style::default()
            }
        });

    mouse_area(pill)
        .on_enter(Message::TabHovered(Some(tab_id)))
        .on_exit(Message::TabHovered(None))
        .into()
}

#[allow(clippy::too_many_arguments)]
fn classic_pill_omnibox<'a>(
    palette: GeistPalette,
    address_value: &'a str,
    focused: bool,
    focus_t: f32,
    active_target: Option<&'a PageTarget>,
    can_navigate_web: bool,
    is_bookmarked: bool,
    adblock_active_here: bool,
    blocked_count: u64,
) -> Element<'a, Message> {
    let border_col = if focused {
        lerp_color(palette.border_strong, palette.border_focus, focus_t.max(0.5))
    } else {
        palette.border
    };
    let border_w = if focused { 1.5 } else { 1.0 };

    let shield_badge: Element<'a, Message> = {
        let badge_bg = if adblock_active_here && blocked_count > 0 {
            palette.badge_red
        } else {
            Color::TRANSPARENT
        };
        let fg = if adblock_active_here && blocked_count > 0 {
            Color::WHITE
        } else {
            palette.text_secondary
        };
        let inner: Element<'a, Message> = if adblock_active_here && blocked_count > 0 {
            text(compact_count(blocked_count))
                .size(10)
                .font(FONT_MONO)
                .color(fg)
                .into()
        } else {
            icons::view(
                if adblock_active_here {
                    Icon::Shield
                } else {
                    Icon::ShieldOff
                },
                12.5,
                fg,
            )
        };
        button(
            container(inner)
                .padding([2, 6])
                .style(move |_| box_style(badge_bg, Color::TRANSPARENT, 0.0, 999.0)),
        )
        .padding(1)
        .on_press(Message::ToggleAdblockForCurrentSite)
        .style(move |_, status| icon_button_style(palette, status))
        .into()
    };

    let star_btn: Element<'a, Message> = {
        let ic = if is_bookmarked {
            Icon::StarFilled
        } else {
            Icon::Link
        };
        let col = if is_bookmarked {
            palette.accent_blue
        } else {
            palette.text_secondary
        };
        let b = button(icons::view(ic, 12.5, col))
            .padding([3, 6])
            .style(move |_, status| icon_button_style(palette, status));
        if can_navigate_web {
            b.on_press(Message::ToggleBookmarkActive).into()
        } else {
            b.into()
        }
    };

    let middle: Element<'a, Message> = if focused {
        text_input("Search or type a URL", address_value)
            .id(Id::new(ADDRESS_BAR_ID))
            .on_input(Message::AddressChanged)
            .on_submit(Message::AddressSubmitted)
            .font(FONT_MONO)
            .size(13)
            .width(Length::Fill)
            .padding([5, 6])
            .style(move |_, status| {
                let mut st = input_style(palette, false, status);
                st.background = Background::Color(palette.bg_base);
                st.border.width = 0.0;
                st
            })
            .into()
    } else {
        let label = match active_target {
            Some(PageTarget::Web(url)) => url.as_str(),
            Some(PageTarget::Internal(p)) => p.as_url(),
            None => "velo://newtab",
        };
        button(
            container(
                text(truncate_ellipsis(label, 72))
                    .size(12.5)
                    .font(FONT_MONO)
                    .color(palette.text_primary),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .align_y(Alignment::Center),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .padding([0, 6])
        .on_press(Message::FocusAddressBar)
        .style(|_, _| button::Style {
            background: None,
            ..button::Style::default()
        })
        .into()
    };

    container(
        row![
            icons::view(Icon::Search, 13.0, palette.text_secondary),
            middle,
            shield_badge,
            star_btn,
        ]
        .spacing(6)
        .height(Length::Fill)
        .align_y(Alignment::Center)
        .padding(Padding {
            top: 0.0,
            right: 8.0,
            bottom: 0.0,
            left: 12.0,
        }),
    )
    .width(Length::Fill)
    .height(Length::Fixed(32.0))
    .style(move |_| box_style(palette.bg_base, border_col, border_w, 999.0))
    .into()
}

fn toolbar_icon_btn(
    icon: Icon,
    msg: Message,
    palette: GeistPalette,
    enabled: bool,
    highlighted: bool,
) -> Element<'static, Message> {
    let tint = if !enabled {
        palette.border_strong
    } else if highlighted {
        palette.text_primary
    } else {
        palette.text_secondary
    };
    let btn = button(
        container(icons::view(icon, 14.0, tint))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(28.0))
    .height(Length::Fixed(28.0))
    .padding(0)
    .style(move |_, status| icon_button_style(palette, status));

    if enabled {
        btn.on_press(msg).into()
    } else {
        btn.into()
    }
}

fn window_control_btn(
    icon: Icon,
    msg: Message,
    is_close: bool,
    palette: GeistPalette,
) -> Element<'static, Message> {
    button(
        container(icons::view(icon, 11.0, palette.text_secondary))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(CONTROL_BTN_WIDTH))
    .height(Length::Fill)
    .padding(0)
    .on_press(msg)
    .style(move |_, status| window_control_style(palette, is_close, status))
    .into()
}

fn compact_count(n: u64) -> String {
    if n >= 1000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

fn truncate_ellipsis(input: &str, max_chars: usize) -> String {
    let mut chars = input.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}...")
    } else {
        collected
    }
}
