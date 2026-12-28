//! Chrome-style 2-row classic top bar (`LayoutMode::ClassicTop`):
//! - Row 1 (`42px`): Spacious Chrome-proportioned rounded-top tabs (bounded with smooth
//!   horizontal scroll when many tabs are open), sibling `×` close buttons + middle-click
//!   close, `+` new tab button, guaranteed `HTCAPTION` drag gap, and `[— □ ×]` controls.
//! - Row 2 (`46px`): `[← → ↻]` + full pill-shaped Omnibox (blue focus ring) + `[↓]` + `[RAM]` + `[•••]`

use crate::anim::{UiAnimations, lerp, lerp_color, with_alpha};
use crate::app::Message;
use crate::icons::{self, Icon};
use crate::overlays;
use crate::theme::{
    FONT_MONO, FONT_SANS, GeistPalette, box_style, icon_button_style, input_style,
    tab_close_button_style, window_control_style,
};
use crate::topbar::{ADDRESS_BAR_ID, CONTROL_BTN_WIDTH};
use iced::border::Radius;
use iced::widget::{
    Id, Space, button, column, container, mouse_area, row, scrollable, text, text_input,
};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding};
use velo_core::{
    ExtensionRecord, PageTarget, TabGroup, TabId, TabMemoryState, TabMeta, WorkspaceId,
    filter_extensions_for_mode,
};
use velo_win_platform::frameless::TitlebarMetrics;

pub const CLASSIC_TAB_ROW_HEIGHT: i32 = 42;
pub const CLASSIC_NAV_ROW_HEIGHT: i32 = 46;
pub const CLASSIC_TOTAL_HEIGHT: i32 = CLASSIC_TAB_ROW_HEIGHT + CLASSIC_NAV_ROW_HEIGHT; // 88px

const TAB_PILL_HEIGHT: f32 = 36.0;
const PINNED_TAB_W: i32 = 44;
const MIN_TAB_W: i32 = 116;
const MAX_TAB_W: i32 = 224;
const NEW_TAB_BTN_W: i32 = 34;
const LEFT_EDGE_PAD: i32 = 8;
const MIN_DRAG_GAP: i32 = 56;

struct TabStripLayout {
    normal_w: i32,
    available_tabs_w: i32,
    needed_tabs_w: i32,
    is_overflowing: bool,
}

fn compute_tab_strip_layout(window_width_logical: f32, tabs: &[TabMeta]) -> TabStripLayout {
    let win_w = (window_width_logical.round() as i32).max(640);
    let controls_w = (CONTROL_BTN_WIDTH as i32) * 3; // 138px
    let available_tabs_w =
        (win_w - LEFT_EDGE_PAD - NEW_TAB_BTN_W - 8 - MIN_DRAG_GAP - controls_w).max(MIN_TAB_W);

    let pinned_count = tabs.iter().filter(|t| t.pinned).count() as i32;
    let normal_count = (tabs.len() as i32 - pinned_count).max(0);
    let pinned_w = pinned_count * (PINNED_TAB_W + 3);
    let remaining_for_normal = (available_tabs_w - pinned_w).max(0);

    let normal_w = if normal_count == 0 {
        MAX_TAB_W
    } else {
        // Reserve 3px per tab for spacing + optional 1px Chrome divider
        ((remaining_for_normal / normal_count) - 3).clamp(MIN_TAB_W, MAX_TAB_W)
    };

    let needed_tabs_w = pinned_w + normal_count * (normal_w + 3);
    let is_overflowing = needed_tabs_w > available_tabs_w;

    TabStripLayout {
        normal_w,
        available_tabs_w,
        needed_tabs_w,
        is_overflowing,
    }
}

/// Computes `TitlebarMetrics` for `LayoutMode::ClassicTop`:
/// - `titlebar_height_logical = 42` (Row 1 only -> Row 2 is ALWAYS `HTCLIENT`!)
/// - `viewport_top_logical = 90` (`42 + 46 + 2px` progress bar)
/// - `interactive_left_width_logical` is strictly bounded so `[+]` and `[— □ ×]` never clip.
#[must_use]
pub fn classic_titlebar_metrics(window_width_logical: f32, tabs: &[TabMeta]) -> TitlebarMetrics {
    let layout = compute_tab_strip_layout(window_width_logical, tabs);
    let tabs_area_w = layout.needed_tabs_w.min(layout.available_tabs_w);
    let left_interactive = LEFT_EDGE_PAD + tabs_area_w + NEW_TAB_BTN_W + 8;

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
        status_bar_height_logical: 0,
        fullscreen: false,
    }
}

#[derive(Clone, Copy)]
pub struct ClassicBarProps<'a> {
    pub palette: GeistPalette,
    pub window_width_logical: f32,
    pub tabs: &'a [TabMeta],
    pub active_workspace: WorkspaceId,
    pub groups: &'a [TabGroup],
    pub active_tab_id: Option<TabId>,
    pub hovered_tab_id: Option<TabId>,
    pub address_value: &'a str,
    pub address_focused: bool,
    pub anim: &'a UiAnimations,
    pub can_navigate_web: bool,
    pub is_bookmarked: bool,
    pub adblock_active_here: bool,
    pub blocked_count: u64,
    pub zoom_percent: u16,
    /// The site runs in WebView2 because it needs DRM.
    pub drm_active: bool,
    pub active_downloads: usize,
    pub menu_open: bool,
    pub in_private: bool,
    pub extensions: &'a [ExtensionRecord],
}

pub fn view<'a>(props: &ClassicBarProps<'a>) -> Element<'a, Message> {
    let palette = props.palette;
    let visible_tabs: Vec<&TabMeta> = props
        .tabs
        .iter()
        .filter(|t| {
            if !t.essential && t.workspace_id != props.active_workspace {
                return false;
            }
            if let Some(gid) = t.group_id
                && props.groups.iter().any(|g| g.id == gid && g.collapsed)
            {
                return false;
            }
            true
        })
        .collect();
    let layout = compute_tab_strip_layout(props.window_width_logical, props.tabs);
    let normal_w = layout.normal_w as f32;

    // -------------------------------------------------------------------------
    // Row 1 (42px): Chrome-proportioned rounded-top tab strip + collapsed group chips + [+] + [— □ ×]
    // -------------------------------------------------------------------------
    let mut tab_strip = row![].spacing(2).align_y(Alignment::End);

    for group in props
        .groups
        .iter()
        .filter(|g| g.workspace_id == props.active_workspace && g.collapsed)
    {
        let (r, g, b) = group.color.rgb_u8();
        let dot_col = Color::from_rgb(
            f32::from(r) / 255.0,
            f32::from(g) / 255.0,
            f32::from(b) / 255.0,
        );
        let count = props
            .tabs
            .iter()
            .filter(|t| t.group_id == Some(group.id))
            .count();
        if count > 0 {
            tab_strip = tab_strip.push(
                container(
                    button(
                        row![
                            container(
                                Space::new()
                                    .width(Length::Fixed(7.0))
                                    .height(Length::Fixed(7.0)),
                            )
                            .style(move |_| box_style(
                                dot_col,
                                Color::TRANSPARENT,
                                0.0,
                                999.0
                            )),
                            text(format!("{} ({count})", group.name))
                                .size(11.5)
                                .font(FONT_SANS)
                                .color(palette.text_primary),
                        ]
                        .spacing(5)
                        .align_y(Alignment::Center),
                    )
                    .padding([4, 9])
                    .on_press(Message::ToggleTabGroupCollapsed(group.id))
                    .style(move |_, status| icon_button_style(palette, status)),
                )
                .height(Length::Fixed(TAB_PILL_HEIGHT))
                .align_y(Alignment::Center),
            );
        }
    }

    let tab_count = visible_tabs.len();

    for (idx, tab) in visible_tabs.iter().copied().enumerate() {
        // Render any collapsing closing tabs that lived at this slot.
        for ghost in &props.anim.closing_tabs {
            if ghost.index == idx {
                let base_w = if ghost.tab.pinned {
                    PINNED_TAB_W as f32
                } else {
                    normal_w
                };
                tab_strip = tab_strip.push(closing_tab_ghost(
                    &ghost.tab,
                    base_w,
                    ghost.tween.value(),
                    palette,
                ));
            }
        }

        let is_active = Some(tab.id) == props.active_tab_id;
        let hover_t =
            props
                .anim
                .tab_hover_factor(tab.id)
                .max(if Some(tab.id) == props.hovered_tab_id {
                    0.05
                } else {
                    0.0
                });
        let enter_t = props.anim.tab_enter_factor(tab.id);
        let activate_t = if is_active {
            props.anim.tab_activate_factor(tab.id)
        } else {
            0.0
        };
        let next_is_active =
            idx + 1 < tab_count && Some(visible_tabs[idx + 1].id) == props.active_tab_id;

        let target_w = if tab.pinned || tab.essential {
            PINNED_TAB_W as f32
        } else {
            normal_w
        };
        let animated_w = lerp(target_w * 0.58, target_w, enter_t);

        tab_strip = tab_strip.push(classic_tab_pill(
            tab, is_active, hover_t, enter_t, activate_t, animated_w, palette,
        ));

        // Subtle vertical divider between adjacent inactive tabs (fades gently on hover)
        if !is_active && !next_is_active && idx + 1 < tab_count {
            let next_hover = props.anim.tab_hover_factor(visible_tabs[idx + 1].id);
            let div_alpha = (1.0 - hover_t.max(next_hover)).clamp(0.0, 1.0);
            let div_col = with_alpha(palette.border, div_alpha);
            tab_strip = tab_strip.push(
                container(
                    container(
                        Space::new()
                            .width(Length::Fixed(1.0))
                            .height(Length::Fixed(18.0)),
                    )
                    .style(move |_| container::Style {
                        background: Some(Background::Color(div_col)),
                        ..container::Style::default()
                    }),
                )
                .height(Length::Fixed(TAB_PILL_HEIGHT))
                .align_y(Alignment::Center),
            );
        }
    }

    // Trailing collapsing closing tabs (e.g. closing the rightmost tab).
    for ghost in &props.anim.closing_tabs {
        if ghost.index >= tab_count {
            let base_w = if ghost.tab.pinned {
                PINNED_TAB_W as f32
            } else {
                normal_w
            };
            tab_strip = tab_strip.push(closing_tab_ghost(
                &ghost.tab,
                base_w,
                ghost.tween.value(),
                palette,
            ));
        }
    }

    // When tabs exceed the available width, keep them inside a bounded horizontal
    // scrollable so `+` and `[— □ ×]` are NEVER pushed off-screen!
    let tabs_region: Element<'a, Message> = if layout.is_overflowing {
        container(
            scrollable(
                container(tab_strip)
                    .height(Length::Fixed(CLASSIC_TAB_ROW_HEIGHT as f32))
                    .align_y(Alignment::End),
            )
            .direction(scrollable::Direction::Horizontal(
                scrollable::Scrollbar::new()
                    .width(2)
                    .margin(0)
                    .scroller_width(2),
            ))
            .width(Length::Fill)
            .height(Length::Fill),
        )
        .width(Length::Fixed(layout.available_tabs_w as f32))
        .height(Length::Fill)
        .clip(true)
        .into()
    } else {
        container(tab_strip)
            .height(Length::Fill)
            .align_y(Alignment::End)
            .into()
    };

    let new_tab_btn = container(
        button(
            container(icons::view(Icon::Plus, 15.0, palette.text_secondary))
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Alignment::Center)
                .align_y(Alignment::Center),
        )
        .width(Length::Fixed(30.0))
        .height(Length::Fixed(30.0))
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
    .height(Length::Fill)
    .align_y(Alignment::Center);

    let tab_row = container(
        row![
            Space::new().width(Length::Fixed(LEFT_EDGE_PAD as f32)),
            tabs_region,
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
    // Row 2 (46px): [← → ↻] + Full Pill Omnibox + [↓] + [App RAM MB] + [•••]
    // -------------------------------------------------------------------------
    let nav_cluster = row![
        toolbar_icon_btn(
            Icon::ArrowLeft,
            Message::GoBack,
            palette,
            props.can_navigate_web,
            false
        ),
        toolbar_icon_btn(
            Icon::ArrowRight,
            Message::GoForward,
            palette,
            props.can_navigate_web,
            false,
        ),
        toolbar_icon_btn(
            Icon::Refresh,
            Message::Reload,
            palette,
            props.can_navigate_web,
            false
        ),
    ]
    .spacing(3)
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
        props.zoom_percent,
        props.drm_active,
        props.in_private,
    );

    let dl_color = if props.active_downloads > 0 {
        palette.accent_blue
    } else {
        palette.text_secondary
    };
    let dl_btn = button(
        container(icons::view(Icon::Download, 15.0, dl_color))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(32.0))
    .height(Length::Fixed(32.0))
    .padding(0)
    .on_press(Message::ToggleDownloadsPopover)
    .style(move |_, status| icon_button_style(palette, status));

    let menu_btn = toolbar_icon_btn(
        Icon::MoreHorizontal,
        Message::ToggleAppMenu,
        palette,
        true,
        props.menu_open,
    );
    let mut right_actions = row![].spacing(4).align_y(Alignment::Center);

    // Pinned Chrome Extensions icons + Puzzle Extensions button
    for ext in filter_extensions_for_mode(props.extensions, props.in_private)
        .into_iter()
        .filter(|e| e.pinned_to_toolbar)
        .take(5)
    {
        let ext_id = ext.id.clone();
        let initial = ext
            .name
            .chars()
            .next()
            .unwrap_or('E')
            .to_ascii_uppercase()
            .to_string();
        right_actions = right_actions.push(
            button(
                container(
                    text(initial)
                        .size(11)
                        .font(FONT_MONO)
                        .color(palette.text_primary),
                )
                .width(Length::Fixed(24.0))
                .height(Length::Fixed(24.0))
                .align_x(Alignment::Center)
                .align_y(Alignment::Center)
                .style(move |_| box_style(palette.bg_elevated, palette.border, 1.0, 6.0)),
            )
            .padding(2)
            .on_press(Message::TriggerExtensionAction(ext_id))
            .style(move |_, status| icon_button_style(palette, status)),
        );
    }

    let puzzle_btn = toolbar_icon_btn(
        Icon::Puzzle,
        Message::ToggleExtensionsPopover,
        palette,
        true,
        false,
    );
    right_actions = right_actions.push(puzzle_btn).push(dl_btn);

    // Permanent high-contrast Chrome-style "Gizli" pill badge (with tab count when > 1)
    if props.in_private {
        let gizli_label = if props.tabs.len() > 1 {
            format!("Gizli ({})", props.tabs.len())
        } else {
            String::from("Gizli")
        };
        right_actions = right_actions.push(
            button(
                container(
                    row![
                        icons::view(Icon::Incognito, 13.5, palette.text_primary),
                        text(gizli_label)
                            .size(11.5)
                            .font(FONT_SANS)
                            .color(palette.text_primary)
                            .wrapping(text::Wrapping::None),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center)
                    .padding([4, 10]),
                )
                .style(move |_| box_style(palette.bg_elevated, palette.border_focus, 1.0, 999.0)),
            )
            .padding(0)
            .on_press(Message::ToggleIncognitoPopover)
            .style(move |_, status| icon_button_style(palette, status)),
        );
    }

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

fn classic_tab_pill(
    tab: &TabMeta,
    is_active: bool,
    hover_t: f32,
    enter_t: f32,
    activate_t: f32,
    width: f32,
    palette: GeistPalette,
) -> Element<'_, Message> {
    let tab_id = tab.id;
    let is_sleeping = !is_active
        && tab.target.is_web()
        && matches!(
            tab.memory_state,
            TabMemoryState::SoftSleep | TabMemoryState::Discarded
        );

    let rest_title = if is_sleeping {
        with_alpha(palette.text_secondary, 0.58)
    } else {
        palette.text_secondary
    };
    let title_color = if is_active {
        with_alpha(
            lerp_color(
                palette.text_secondary,
                palette.text_primary,
                activate_t.max(0.45),
            ),
            enter_t,
        )
    } else {
        with_alpha(
            lerp_color(rest_title, palette.text_primary, hover_t),
            enter_t,
        )
    };

    let ic = if tab.pinned {
        Icon::Pin
    } else if is_sleeping {
        Icon::Moon
    } else {
        Icon::Globe
    };

    // Keep SVG icon tint discrete (never interpolated per frame) so iced_wgpu hits
    // its GPU SVG texture atlas cache 100% of the time with zero CPU resvg re-rasterization.
    let icon_color = if tab.pinned && is_active {
        palette.accent_blue
    } else if is_active || hover_t > 0.35 {
        palette.text_primary
    } else {
        palette.text_secondary
    };

    // Sibling SelectTab button + CloseTab button inside the rounded tab container:
    // - Never nests a `button` inside another `button` (fixes click stealing!)
    // - Single-line clipped title can NEVER wrap onto 2 lines or push `×` out of bounds!
    let mut select_row = row![icons::view(ic, 14.5, icon_color)]
        .spacing(8)
        .height(Length::Fill)
        .align_y(Alignment::Center);

    if !tab.pinned {
        let title_label = container(
            text(&tab.title)
                .size(12.5)
                .font(FONT_SANS)
                .color(title_color)
                .wrapping(text::Wrapping::None),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .align_y(Alignment::Center)
        .clip(true);
        select_row = select_row.push(title_label);
    }

    let select_btn = button(select_row)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(Padding {
            top: 0.0,
            right: if tab.pinned { 0.0 } else { 4.0 },
            bottom: 0.0,
            left: if tab.pinned { 14.0 } else { 11.0 },
        })
        .on_press(Message::SelectTab(tab_id))
        .style(|_, _| button::Style {
            background: None,
            ..button::Style::default()
        });

    let mut inner = row![select_btn]
        .width(Length::Fill)
        .height(Length::Fill)
        .align_y(Alignment::Center);

    if tab.is_audible || tab.is_muted {
        let vol_icon = if tab.is_muted {
            Icon::VolumeX
        } else {
            Icon::Volume2
        };
        let vol_color = if tab.is_muted {
            palette.text_secondary
        } else {
            palette.accent_blue
        };
        inner = inner.push(
            button(icons::view(vol_icon, 11.5, vol_color))
                .padding([3, 4])
                .on_press(Message::ToggleMuteTab(tab_id))
                .style(move |_, status| icon_button_style(palette, status)),
        );
    }

    if !tab.pinned {
        let close_tint = if is_active || hover_t > 0.35 {
            palette.text_primary
        } else {
            palette.text_secondary
        };
        let close_btn = container(
            button(
                container(icons::view(Icon::Close, 11.0, close_tint))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Alignment::Center)
                    .align_y(Alignment::Center),
            )
            .width(Length::Fixed(22.0))
            .height(Length::Fixed(22.0))
            .padding(0)
            .on_press(Message::CloseTab(tab_id))
            .style(move |_, status| tab_close_button_style(palette, status)),
        )
        .padding(Padding {
            top: 0.0,
            right: 6.0,
            bottom: 0.0,
            left: 0.0,
        })
        .height(Length::Fill)
        .align_y(Alignment::Center);

        inner = inner.push(close_btn);
    }

    let bg = if is_active {
        with_alpha(
            lerp_color(palette.bg_hover, palette.bg_surface, activate_t.max(0.35)),
            enter_t,
        )
    } else {
        lerp_color(Color::TRANSPARENT, palette.bg_hover, hover_t * enter_t)
    };

    let border_col = if is_active {
        with_alpha(palette.border_strong, activate_t * enter_t * 0.55)
    } else {
        with_alpha(palette.border, hover_t * enter_t * 0.4)
    };

    let pill = container(inner)
        .width(Length::Fixed(width.max(4.0)))
        .height(Length::Fixed(TAB_PILL_HEIGHT))
        .clip(true)
        .style(move |_| container::Style {
            background: Some(Background::Color(bg)),
            border: Border {
                color: border_col,
                width: if is_active || hover_t > 0.06 {
                    1.0
                } else {
                    0.0
                },
                radius: Radius {
                    top_left: 10.0,
                    top_right: 10.0,
                    bottom_right: 0.0,
                    bottom_left: 0.0,
                },
            },
            ..container::Style::default()
        });

    mouse_area(pill)
        .on_enter(Message::TabHovered(Some(tab_id)))
        .on_exit(Message::TabHovered(None))
        .on_middle_press(Message::CloseTab(tab_id))
        .on_right_press(Message::OpenTabContextMenu(tab_id))
        .into()
}

/// Smoothly collapsing ghost tab rendered for `135ms` right after a tab is closed.
fn closing_tab_ghost(
    tab: &TabMeta,
    base_width: f32,
    t: f32,
    palette: GeistPalette,
) -> Element<'_, Message> {
    let w = (base_width * t).max(1.0);
    let fg = with_alpha(palette.text_secondary, t * 0.8);
    let bg = with_alpha(palette.bg_hover, t * 0.85);

    container(
        row![
            icons::view(Icon::Globe, 14.0, palette.text_secondary),
            container(
                text(&tab.title)
                    .size(12.5)
                    .font(FONT_SANS)
                    .color(fg)
                    .wrapping(text::Wrapping::None),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .align_y(Alignment::Center)
            .clip(true),
        ]
        .spacing(8)
        .height(Length::Fill)
        .align_y(Alignment::Center)
        .padding([0, 10]),
    )
    .width(Length::Fixed(w))
    .height(Length::Fixed(TAB_PILL_HEIGHT))
    .clip(true)
    .style(move |_| container::Style {
        background: Some(Background::Color(bg)),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: Radius {
                top_left: 10.0,
                top_right: 10.0,
                bottom_right: 0.0,
                bottom_left: 0.0,
            },
        },
        ..container::Style::default()
    })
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
    zoom_percent: u16,
    drm_active: bool,
    in_private: bool,
) -> Element<'a, Message> {
    let border_col = if focused {
        lerp_color(
            palette.border_strong,
            palette.border_focus,
            focus_t.max(0.5),
        )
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
                .size(10.5)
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
                14.0,
                fg,
            )
        };
        button(
            container(inner)
                .padding([3, 7])
                .style(move |_| box_style(badge_bg, Color::TRANSPARENT, 0.0, 999.0)),
        )
        .padding(1)
        .on_press(Message::ToggleSiteInfoPopover)
        .style(move |_, status| icon_button_style(palette, status))
        .into()
    };

    let star_btn: Element<'a, Message> = {
        let ic = if is_bookmarked {
            Icon::StarFilled
        } else {
            Icon::Star
        };
        let col = if is_bookmarked {
            palette.accent_blue
        } else {
            palette.text_secondary
        };
        let b = button(icons::view(ic, 14.0, col))
            .padding([4, 6])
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
            .size(13.5)
            .width(Length::Fill)
            .padding([6, 6])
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
                text(label)
                    .size(13)
                    .font(FONT_MONO)
                    .color(palette.text_primary)
                    .wrapping(text::Wrapping::None),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .align_y(Alignment::Center)
            .clip(true),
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

    let site_lock_btn = button(icons::view(
        if in_private {
            Icon::Incognito
        } else if can_navigate_web {
            Icon::Lock
        } else {
            Icon::Search
        },
        13.5,
        if in_private {
            palette.accent_blue
        } else {
            palette.text_secondary
        },
    ))
    .padding([3, 5])
    .on_press(if in_private {
        Message::ToggleIncognitoPopover
    } else {
        Message::ToggleSiteInfoPopover
    })
    .style(move |_, status| icon_button_style(palette, status));

    let mut bar_items = row![site_lock_btn]
        .spacing(6)
        .height(Length::Fill)
        .align_y(Alignment::Center)
        .padding(Padding {
            top: 0.0,
            right: 8.0,
            bottom: 0.0,
            left: 8.0,
        });

    if in_private {
        bar_items = bar_items.push(
            container(
                text("Private")
                    .size(10.5)
                    .font(FONT_MONO)
                    .color(palette.accent_blue)
                    .wrapping(text::Wrapping::None),
            )
            .padding([2, 7])
            .style(move |_| box_style(palette.bg_elevated, palette.border, 1.0, 999.0)),
        );
    }

    bar_items = bar_items.push(middle);

    if zoom_percent != 100 && can_navigate_web {
        bar_items = bar_items.push(
            button(
                text(format!("{zoom_percent}%"))
                    .size(10.5)
                    .font(FONT_MONO)
                    .color(palette.accent_blue),
            )
            .padding([2, 6])
            .on_press(Message::ZoomReset)
            .style(move |_, status| icon_button_style(palette, status)),
        );
    }

    if can_navigate_web {
        bar_items = bar_items.push(
            button(icons::view(Icon::Copy, 13.0, palette.text_secondary))
                .padding([4, 5])
                .on_press(Message::CopyCurrentUrl)
                .style(move |_, status| icon_button_style(palette, status)),
        );
    }

    if drm_active {
        bar_items = bar_items.push(overlays::drm_badge(palette));
    }
    bar_items = bar_items.push(shield_badge).push(star_btn);

    container(bar_items)
        .width(Length::Fill)
        .height(Length::Fixed(34.0))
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
        container(icons::view(icon, 15.5, tint))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(32.0))
    .height(Length::Fixed(32.0))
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
        container(icons::view(icon, 12.0, palette.text_secondary))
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
