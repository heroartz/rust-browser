//! 38px Vercel / Geist frameless top bar with crisp 1.5px SVG icons, hover-only
//! passive tab close buttons, calm unfocused domain omnibox, 100ms focus ring,
//! responsive tab clamping, and a 2px Vercel top loading progress bar.

use crate::anim::{LoadingBarState, UiAnimations, lerp_color};
use crate::app::Message;
use crate::icons::{self, Icon};
use crate::theme::{
    self, FONT_MONO, FONT_SANS, GeistPalette, RADIUS, box_style, hairline_style,
    icon_button_style, input_style, tab_button_style, tab_close_button_style, window_control_style,
};
use iced::widget::{Id, Space, button, container, mouse_area, row, text, text_input};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding};
use velo_core::{PageTarget, TabId, TabMemoryState, TabMeta};
use velo_win_platform::frameless::TitlebarMetrics;

/// Ultra-thin Vercel/Geist top chrome strip height in logical pixels.
pub const CHROME_HEIGHT: i32 = 38;

/// Width of each custom window control button (`—`, `□`, `×`) in logical pixels.
pub const CONTROL_BTN_WIDTH: f32 = 44.0;

/// Widget ID for programmatic focus + select-all (`Ctrl+L`).
pub const ADDRESS_BAR_ID: &str = "velo_address_bar";

const PINNED_TAB_WIDTH: i32 = 78;
const BOOKMARK_BTN_WIDTH: i32 = 26;
const ADBLOCK_BADGE_WIDTH: i32 = 54;
const DOWNLOADS_BTN_WIDTH: i32 = 34;
const RAM_BADGE_WIDTH: i32 = 66;
const MIN_DRAG_GAP_LOGICAL: i32 = 48;

// Exact fixed overhead of `left_group` excluding tabs:
// left_pad(8) + nav(82) + gap(6) + divider(1) + gap(6) + gap(6) + new_tab(26) + right_pad(4) + safety(10)
const LEFT_FIXED_OVERHEAD: i32 = 149;

/// Layout metrics computed once and shared between `view()` and Win32 `WM_NCHITTEST`.
#[derive(Debug, Clone, Copy)]
pub struct TopbarLayout {
    pub normal_tab_width: i32,
    pub address_bar_width: i32,
    pub show_ram_badge: bool,
    pub show_downloads_btn: bool,
}

impl TopbarLayout {
    /// Computes responsive tab & omnibox widths from current logical window width so
    /// tabs never collide with the address bar and a clean `HTCAPTION` drag zone remains.
    #[must_use]
    pub fn compute(
        window_width_logical: f32,
        tabs: &[TabMeta],
        show_ram_badge: bool,
        show_downloads_btn: bool,
    ) -> Self {
        let win_w = (window_width_logical.round() as i32).max(720);
        let address_bar_width = if win_w < 960 { 224 } else { 290 };

        let right_controls = (CONTROL_BTN_WIDTH as i32) * 3;
        let right_extra = Self::right_extra_width(
            address_bar_width,
            show_ram_badge,
            show_downloads_btn,
        );

        let pinned_count = tabs.iter().filter(|t| t.pinned).count() as i32;
        let normal_count = (tabs.len() as i32 - pinned_count).max(0);
        let gaps = (tabs.len().saturating_sub(1) as i32) * 4;

        let available_for_normal = win_w
            - LEFT_FIXED_OVERHEAD
            - (pinned_count * PINNED_TAB_WIDTH)
            - gaps
            - MIN_DRAG_GAP_LOGICAL
            - right_extra
            - right_controls;

        let normal_tab_width = if normal_count == 0 {
            148
        } else {
            (available_for_normal / normal_count).clamp(64, 152)
        };

        Self {
            normal_tab_width,
            address_bar_width,
            show_ram_badge,
            show_downloads_btn,
        }
    }

    #[must_use]
    const fn right_extra_width(
        address_bar_width: i32,
        show_ram_badge: bool,
        show_downloads_btn: bool,
    ) -> i32 {
        let mut w = address_bar_width + 4 + BOOKMARK_BTN_WIDTH + 4 + ADBLOCK_BADGE_WIDTH + 10;
        if show_downloads_btn {
            w += DOWNLOADS_BTN_WIDTH + 4;
        }
        if show_ram_badge {
            w += RAM_BADGE_WIDTH + 4;
        }
        w
    }

    /// Produces exact `TitlebarMetrics` for Win32 `WM_NCHITTEST`.
    #[must_use]
    pub fn titlebar_metrics(self, tabs: &[TabMeta]) -> TitlebarMetrics {
        let tabs_width: i32 = tabs
            .iter()
            .map(|t| {
                if t.pinned {
                    PINNED_TAB_WIDTH
                } else {
                    self.normal_tab_width
                }
            })
            .sum();
        let tabs_gaps = (tabs.len().saturating_sub(1) as i32) * 4;
        let left_interactive = LEFT_FIXED_OVERHEAD + tabs_width + tabs_gaps;
        let right_extra = Self::right_extra_width(
            self.address_bar_width,
            self.show_ram_badge,
            self.show_downloads_btn,
        );

        TitlebarMetrics {
            chrome_height_logical: CHROME_HEIGHT,
            resize_border_logical: 6,
            control_button_width_logical: CONTROL_BTN_WIDTH as i32,
            control_button_count: 3,
            interactive_left_width_logical: left_interactive,
            interactive_right_extra_logical: right_extra,
        }
    }
}

/// Parameters required to render the 38px Vercel/Geist topbar cleanly.
pub struct TopbarProps<'a> {
    pub palette: GeistPalette,
    pub layout: TopbarLayout,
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
    pub total_ram_mb: u64,
}

/// Renders the complete 38px Vercel/Geist single-row top bar with SVG icons.
pub fn view<'a>(props: TopbarProps<'a>) -> Element<'a, Message> {
    let palette = props.palette;
    let layout = props.layout;

    let nav_cluster = row![
        nav_button(Icon::ArrowLeft, Message::GoBack, palette, props.can_navigate_web),
        nav_button(Icon::ArrowRight, Message::GoForward, palette, props.can_navigate_web),
        nav_button(Icon::Refresh, Message::Reload, palette, props.can_navigate_web),
    ]
    .spacing(2)
    .align_y(Alignment::Center);

    let v_divider = container(Space::new().width(Length::Fixed(1.0)).height(Length::Fixed(16.0)))
        .style(move |_| hairline_style(palette));

    let mut tab_strip = row![].spacing(4).align_y(Alignment::Center);
    for tab in props.tabs {
        let is_active = Some(tab.id) == props.active_tab_id;
        let is_hovered = Some(tab.id) == props.hovered_tab_id;
        let base_w = if tab.pinned {
            PINNED_TAB_WIDTH as f32
        } else {
            layout.normal_tab_width as f32
        };
        let animated_w = (base_w * props.anim.tab_width_factor(tab.id)).max(44.0);
        tab_strip = tab_strip.push(tab_pill(tab, is_active, is_hovered, animated_w, palette));
    }

    let new_tab_btn = button(
        container(icons::view(Icon::Plus, 13.0, palette.text_secondary))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(26.0))
    .height(Length::Fixed(26.0))
    .padding(0)
    .on_press(Message::NewTab)
    .style(move |_, status| icon_button_style(palette, status));

    let left_group = row![nav_cluster, v_divider, tab_strip, new_tab_btn]
        .spacing(6)
        .align_y(Alignment::Center)
        .padding(Padding {
            top: 0.0,
            right: 4.0,
            bottom: 0.0,
            left: 8.0,
        });

    let active_target = props
        .tabs
        .iter()
        .find(|t| Some(t.id) == props.active_tab_id)
        .map(|t| &t.target);

    let omnibox = omnibox_view(
        palette,
        layout.address_bar_width as f32,
        props.address_value,
        props.address_focused,
        props.anim.address_focus.value(),
        active_target,
    );

    // Bookmark toggle (`Ctrl+D`)
    let star_icon = if props.is_bookmarked {
        Icon::StarFilled
    } else {
        Icon::Star
    };
    let star_color = if props.is_bookmarked {
        palette.accent_blue
    } else if props.can_navigate_web {
        palette.text_secondary
    } else {
        palette.border_strong
    };
    let bookmark_btn = button(
        container(icons::view(star_icon, 13.0, star_color))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(BOOKMARK_BTN_WIDTH as f32))
    .height(Length::Fixed(26.0))
    .padding(0)
    .style(move |_, status| icon_button_style(palette, status));
    let bookmark_elem: Element<'a, Message> = if props.can_navigate_web {
        bookmark_btn.on_press(Message::ToggleBookmarkActive).into()
    } else {
        bookmark_btn.into()
    };

    // Adblock Shield + Blocked Counter
    let shield_icon = if props.adblock_active_here {
        Icon::Shield
    } else {
        Icon::ShieldOff
    };
    let shield_color = if props.adblock_active_here {
        palette.text_primary
    } else {
        palette.text_secondary
    };
    let shield_label = if props.adblock_active_here {
        compact_count(props.blocked_count)
    } else {
        String::from("off")
    };
    let adblock_btn = button(
        container(
            row![
                icons::view(shield_icon, 12.0, shield_color),
                text(shield_label).size(11).font(FONT_MONO).color(shield_color),
            ]
            .spacing(4)
            .align_y(Alignment::Center),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Alignment::Center)
        .align_y(Alignment::Center),
    )
    .width(Length::Fixed(ADBLOCK_BADGE_WIDTH as f32))
    .height(Length::Fixed(26.0))
    .padding(0)
    .on_press(Message::ToggleAdblockForCurrentSite)
    .style(move |_, status| icon_button_style(palette, status));

    let mut right_cluster = row![omnibox, bookmark_elem, adblock_btn]
        .spacing(4)
        .align_y(Alignment::Center);

    if layout.show_downloads_btn {
        let dl_color = if props.active_downloads > 0 {
            palette.accent_blue
        } else {
            palette.text_secondary
        };
        let mut dl_row = row![icons::view(Icon::Download, 12.0, dl_color)]
            .spacing(2)
            .align_y(Alignment::Center);
        if props.active_downloads > 0 {
            dl_row = dl_row.push(
                text(props.active_downloads.to_string())
                    .size(10)
                    .font(FONT_MONO)
                    .color(dl_color),
            );
        }
        let dl_btn = button(
            container(dl_row)
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Alignment::Center)
                .align_y(Alignment::Center),
        )
        .width(Length::Fixed(DOWNLOADS_BTN_WIDTH as f32))
        .height(Length::Fixed(26.0))
        .padding(0)
        .on_press(Message::ToggleDownloadsPopover)
        .style(move |_, status| icon_button_style(palette, status));
        right_cluster = right_cluster.push(dl_btn);
    }

    if layout.show_ram_badge {
        let ram_label = format!("{} MB", props.total_ram_mb);
        let ram_btn = button(
            container(
                text(ram_label)
                    .size(11)
                    .font(FONT_MONO)
                    .color(palette.text_secondary),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center),
        )
        .width(Length::Fixed(RAM_BADGE_WIDTH as f32))
        .height(Length::Fixed(26.0))
        .padding(0)
        .on_press(Message::NavigateCurrent(String::from("velo://about")))
        .style(move |_, status| icon_button_style(palette, status));

        right_cluster = right_cluster.push(ram_btn);
    }

    let window_controls = row![
        window_control_btn(Icon::Minimize, Message::Minimize, false, palette),
        window_control_btn(Icon::Maximize, Message::ToggleMaximize, false, palette),
        window_control_btn(Icon::Close, Message::Close, true, palette),
    ]
    .align_y(Alignment::Center);

    let bar = container(
        row![
            left_group,
            Space::new().width(Length::Fill),
            right_cluster,
            Space::new().width(Length::Fixed(8.0)),
            window_controls,
        ]
        .height(Length::Fill)
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .height(Length::Fixed(CHROME_HEIGHT as f32))
    .style(move |_| box_style(palette.bg_base, palette.border, 0.0, 0.0));

    bar.into()
}

/// Calm unfocused domain display (`[Lock] vercel.com   Ctrl L`) switching smoothly to
/// full-URL editable Geist Mono input on click or `Ctrl+L`.
fn omnibox_view<'a>(
    palette: GeistPalette,
    width: f32,
    address_value: &'a str,
    focused: bool,
    focus_t: f32,
    active_target: Option<&'a PageTarget>,
) -> Element<'a, Message> {
    if focused {
        let border_col = lerp_color(palette.border, palette.border_focus, focus_t.max(0.25));
        let bg_col = lerp_color(palette.bg_surface, palette.bg_base, focus_t);

        text_input("Search or enter URL...", address_value)
            .id(Id::new(ADDRESS_BAR_ID))
            .on_input(Message::AddressChanged)
            .on_submit(Message::AddressSubmitted)
            .font(FONT_MONO)
            .size(12.5)
            .width(Length::Fixed(width))
            .padding(Padding {
                top: 4.0,
                right: 10.0,
                bottom: 4.0,
                left: 10.0,
            })
            .style(move |_, status| {
                let mut st = input_style(palette, false, status);
                st.background = Background::Color(bg_col);
                st.border.color = border_col;
                st
            })
            .into()
    } else {
        let (is_https, calm_label) = match active_target {
            Some(PageTarget::Web(url)) => {
                (url.starts_with("https://"), calm_domain_label(url))
            }
            Some(PageTarget::Internal(page)) => (false, page.as_url().to_owned()),
            None => (false, String::from("velo://newtab")),
        };

        let leading_icon = if is_https { Icon::Lock } else { Icon::Globe };
        let label_text = truncate_ellipsis(&calm_label, 22);

        let hint = container(
            text("Ctrl L")
                .size(9.5)
                .font(FONT_MONO)
                .color(Color {
                    a: 0.65,
                    ..palette.text_secondary
                }),
        )
        .padding([1, 5])
        .style(move |_| box_style(palette.bg_base, palette.border, 1.0, 4.0));

        let inner = row![
            icons::view(leading_icon, 11.5, palette.text_secondary),
            text(label_text)
                .size(12.5)
                .font(FONT_MONO)
                .color(palette.text_primary),
            Space::new().width(Length::Fill),
            hint,
        ]
        .spacing(7)
        .align_y(Alignment::Center)
        .padding(Padding {
            top: 0.0,
            right: 6.0,
            bottom: 0.0,
            left: 9.0,
        });

        let border_col = lerp_color(palette.border, palette.border_focus, focus_t);

        button(inner)
            .width(Length::Fixed(width))
            .height(Length::Fixed(26.0))
            .padding(0)
            .on_press(Message::FocusAddressBar)
            .style(move |_, status| {
                let (bg, border) = match status {
                    button::Status::Hovered => (palette.bg_elevated, palette.border_strong),
                    button::Status::Pressed => (palette.bg_base, palette.border_focus),
                    _ => (palette.bg_surface, border_col),
                };
                button::Style {
                    background: Some(Background::Color(bg)),
                    text_color: palette.text_primary,
                    border: Border {
                        color: border,
                        width: 1.0,
                        radius: RADIUS.into(),
                    },
                    ..button::Style::default()
                }
            })
            .into()
    }
}

fn nav_button(
    icon: Icon,
    msg: Message,
    palette: GeistPalette,
    enabled: bool,
) -> Element<'static, Message> {
    let tint = if enabled {
        palette.text_secondary
    } else {
        palette.border_strong
    };
    let btn = button(
        container(icons::view(icon, 13.0, tint))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(26.0))
    .height(Length::Fixed(26.0))
    .padding(0)
    .style(move |_, status| icon_button_style(palette, status));

    if enabled {
        btn.on_press(msg).into()
    } else {
        btn.into()
    }
}

fn tab_pill<'a>(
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

    let max_chars = if tab.pinned {
        6
    } else if width < 90.0 {
        6
    } else if width < 120.0 {
        10
    } else {
        14
    };
    let display_title = truncate_ellipsis(&tab.title, max_chars);

    let label_color = if is_active {
        palette.text_primary
    } else if is_sleeping {
        Color {
            a: 0.58,
            ..palette.text_secondary
        }
    } else if is_hovered {
        palette.text_primary
    } else {
        palette.text_secondary
    };

    let mut content = row![].spacing(6).align_y(Alignment::Center);

    if tab.pinned {
        let pin_color = if is_active {
            palette.accent_blue
        } else {
            palette.text_secondary
        };
        content = content.push(icons::view(Icon::Pin, 10.5, pin_color));
    } else if !is_active && tab.target.is_web() {
        match tab.memory_state {
            TabMemoryState::SoftSleep => {
                content = content.push(icons::view(Icon::Moon, 10.5, palette.text_secondary));
            }
            TabMemoryState::Discarded => {
                content = content.push(icons::view(
                    Icon::Moon,
                    10.5,
                    Color {
                        a: 0.45,
                        ..palette.text_secondary
                    },
                ));
            }
            TabMemoryState::Active => {}
        }
    }

    content = content.push(text(display_title).size(12).font(FONT_SANS).color(label_color));
    content = content.push(Space::new().width(Length::Fill));

    // Close button (`×`) is always shown on the active tab and revealed smoothly on hover for passive tabs.
    if !tab.pinned && (is_active || is_hovered) {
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

    let padded = content.padding(Padding {
        top: 0.0,
        right: if tab.pinned { 8.0 } else { 5.0 },
        bottom: 0.0,
        left: 9.0,
    });

    let pill = button(padded)
        .width(Length::Fixed(width))
        .height(Length::Fixed(26.0))
        .padding(0)
        .on_press(Message::SelectTab(tab_id))
        .style(move |_, status| tab_button_style(palette, is_active, status));

    mouse_area(pill)
        .on_enter(Message::TabHovered(Some(tab_id)))
        .on_exit(Message::TabHovered(None))
        .into()
}

fn window_control_btn(
    icon: Icon,
    msg: Message,
    is_close: bool,
    palette: GeistPalette,
) -> Element<'static, Message> {
    button(
        container(icons::view(icon, 11.5, palette.text_secondary))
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

/// Renders either the crisp `1px` bottom hairline OR the animated `2px` Vercel top
/// loading progress bar (`y = 38px`) while a webpage is loading.
#[must_use]
pub fn progress_hairline<'a>(
    palette: GeistPalette,
    loading: &LoadingBarState,
) -> Element<'a, Message> {
    if !loading.is_visible() {
        return container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
            .width(Length::Fill)
            .height(Length::Fixed(1.0))
            .style(move |_| theme::hairline_style(palette))
            .into();
    }

    let filled = ((loading.progress * 1000.0).round() as u16).clamp(1, 1000);
    let empty = 1000_u16.saturating_sub(filled);
    let bar_color = Color {
        a: loading.opacity,
        ..palette.accent_blue
    };

    if empty == 0 {
        container(Space::new().width(Length::Fill).height(Length::Fixed(2.0)))
            .width(Length::Fill)
            .height(Length::Fixed(2.0))
            .style(move |_| box_style(bar_color, palette.border, 0.0, 0.0))
            .into()
    } else {
        container(
            row![
                container(Space::new().width(Length::Fill).height(Length::Fixed(2.0)))
                    .width(Length::FillPortion(filled))
                    .height(Length::Fixed(2.0))
                    .style(move |_| box_style(bar_color, palette.border, 0.0, 0.0)),
                Space::new()
                    .width(Length::FillPortion(empty))
                    .height(Length::Fixed(2.0)),
            ]
            .width(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fixed(2.0))
        .style(move |_| theme::hairline_style(palette))
        .into()
    }
}

fn calm_domain_label(url: &str) -> String {
    let stripped = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let host = stripped.split('/').next().unwrap_or(stripped);
    let clean = host.strip_prefix("www.").unwrap_or(host);
    if clean.is_empty() {
        url.to_owned()
    } else {
        clean.to_owned()
    }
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
