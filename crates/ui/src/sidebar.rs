//! Zen Browser-inspired vertical left sidebar (`236px` expanded / `52px` collapsed rail):
//! - Top row: `[•••]` menu, `[Sidebar]` toggle, `[← → ↻]` navigation
//! - Full-width rounded omnibox pill with embedded Adblock count badge & Bookmark star
//! - `Space` pinned tabs section + thin divider with `↓ Clear` inactive tabs action
//! - `+ New Tab` row + scrollable vertical tab list with active rounded pills
//! - Minimal bottom footer (`Downloads`, `Settings`, `RAM MB`, `+`)

use crate::anim::{UiAnimations, lerp, lerp_color, with_alpha};
use crate::app::Message;
use crate::icons::{self, Icon};
use crate::overlays;
use crate::theme::{
    FONT_MONO, FONT_SANS, GeistPalette, RADIUS, box_style, hairline_style, icon_button_style,
    input_style, tab_button_style, tab_close_button_style,
};
use crate::topbar::ADDRESS_BAR_ID;
use iced::widget::{
    Id, Space, button, column, container, mouse_area, row, scrollable, text, text_input,
};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding};
use velo_core::{
    ExtensionRecord, InternalPage, PageTarget, TabGroup, TabGroupColor, TabId, TabMemoryState,
    TabMeta, Workspace, WorkspaceId, filter_extensions_for_mode,
};

pub const SIDEBAR_WIDTH_COLLAPSED: i32 = 52;

#[derive(Clone, Copy)]
pub struct SidebarProps<'a> {
    pub palette: GeistPalette,
    pub collapsed: bool,
    pub sidebar_width: u16,
    pub tabs: &'a [TabMeta],
    pub workspaces: &'a [Workspace],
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

#[must_use]
pub const fn sidebar_width_logical(collapsed: bool, expanded_width: u16) -> i32 {
    if collapsed {
        SIDEBAR_WIDTH_COLLAPSED
    } else if expanded_width < 180 {
        180
    } else if expanded_width > 360 {
        360
    } else {
        expanded_width as i32
    }
}

pub fn view<'a>(props: &SidebarProps<'a>) -> Element<'a, Message> {
    if props.collapsed {
        collapsed_rail(props)
    } else {
        expanded_sidebar(props)
    }
}

fn expanded_sidebar<'a>(props: &SidebarProps<'a>) -> Element<'a, Message> {
    let palette = props.palette;

    // 1. Top action bar: [•••] [Sidebar]      [←] [→] [↻]
    let top_row = row![
        nav_icon_btn(
            Icon::MoreHorizontal,
            Message::ToggleAppMenu,
            palette,
            true,
            props.menu_open,
        ),
        nav_icon_btn(Icon::Sidebar, Message::ToggleSidebar, palette, true, false,),
        Space::new().width(Length::Fill),
        nav_icon_btn(
            Icon::ArrowLeft,
            Message::GoBack,
            palette,
            props.can_navigate_web,
            false
        ),
        nav_icon_btn(
            Icon::ArrowRight,
            Message::GoForward,
            palette,
            props.can_navigate_web,
            false,
        ),
        nav_icon_btn(
            Icon::Refresh,
            Message::Reload,
            palette,
            props.can_navigate_web,
            false
        ),
    ]
    .spacing(2)
    .height(Length::Fixed(32.0))
    .align_y(Alignment::Center);

    // 2. Full-width Zen omnibox pill with embedded shield count + bookmark + settings
    let active_target = props
        .tabs
        .iter()
        .find(|t| Some(t.id) == props.active_tab_id)
        .map(|t| &t.target);

    let omnibox = sidebar_omnibox(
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
    );

    // 3. Zen Essentials Grid (shared across ALL Workspaces; strictly lazy-loaded on click)
    let essentials: Vec<&TabMeta> = props.tabs.iter().filter(|t| t.essential).collect();
    let pinned_tabs: Vec<&TabMeta> = props
        .tabs
        .iter()
        .filter(|t| !t.essential && t.pinned && t.workspace_id == props.active_workspace)
        .collect();
    let normal_tabs: Vec<&TabMeta> = props
        .tabs
        .iter()
        .filter(|t| !t.essential && !t.pinned && t.workspace_id == props.active_workspace)
        .collect();

    let active_ws_name = props
        .workspaces
        .iter()
        .find(|w| w.id == props.active_workspace)
        .map_or("Space", |w| w.name.as_str());

    let mut space_section = column![].spacing(4);
    if props.in_private {
        let gizli_label = if props.tabs.len() > 1 {
            format!("Gizli ({})", props.tabs.len())
        } else {
            String::from("Gizli Mod")
        };
        space_section = space_section.push(
            button(
                container(
                    row![
                        icons::view(Icon::Incognito, 14.0, palette.accent_blue),
                        text(gizli_label)
                            .size(11.5)
                            .font(FONT_SANS)
                            .color(palette.text_primary)
                            .width(Length::Fill)
                            .wrapping(text::Wrapping::None),
                        icons::view(Icon::ChevronDown, 10.5, palette.text_secondary),
                    ]
                    .spacing(7)
                    .align_y(Alignment::Center)
                    .padding([5, 9]),
                )
                .width(Length::Fill)
                .style(move |_| box_style(palette.bg_elevated, palette.border_focus, 1.0, RADIUS)),
            )
            .width(Length::Fill)
            .padding(0)
            .on_press(Message::ToggleIncognitoPopover)
            .style(move |_, status| icon_button_style(palette, status)),
        );
    }

    if !essentials.is_empty() {
        let mut grid_row = row![].spacing(4).width(Length::Fill);
        for ess in essentials.iter().take(4) {
            let is_active = Some(ess.id) == props.active_tab_id;
            let tint = if is_active {
                palette.accent_blue
            } else {
                palette.text_primary
            };
            let tile = mouse_area(
                button(
                    container(
                        column![
                            icons::view(tab_leading_icon(ess), 14.0, tint),
                            text(truncate_ellipsis(&ess.title, 7))
                                .size(10)
                                .font(FONT_SANS)
                                .color(palette.text_secondary)
                                .wrapping(text::Wrapping::None),
                        ]
                        .spacing(2)
                        .align_x(Alignment::Center),
                    )
                    .width(Length::Fill)
                    .height(Length::Fixed(38.0))
                    .align_x(Alignment::Center)
                    .align_y(Alignment::Center),
                )
                .width(Length::Fill)
                .padding(0)
                .on_press(Message::SelectTab(ess.id))
                .style(move |_, status| tab_button_style(palette, is_active, status)),
            )
            .on_right_press(Message::OpenTabContextMenu(ess.id))
            .on_middle_press(Message::CloseTab(ess.id));
            grid_row = grid_row.push(tile);
        }
        space_section = space_section.push(grid_row);
    }

    space_section = space_section.push(
        container(
            text(active_ws_name)
                .size(11.5)
                .font(FONT_SANS)
                .color(palette.text_secondary),
        )
        .padding(Padding {
            top: 6.0,
            right: 4.0,
            bottom: 2.0,
            left: 6.0,
        }),
    );

    if pinned_tabs.is_empty() && essentials.is_empty() {
        let quick_bookmarks = button(
            row![
                icons::view(Icon::Bookmark, 13.5, palette.text_secondary),
                text("Bookmarks")
                    .size(12.5)
                    .font(FONT_SANS)
                    .color(palette.text_primary),
            ]
            .spacing(9)
            .height(Length::Fill)
            .align_y(Alignment::Center)
            .padding([0, 8]),
        )
        .width(Length::Fill)
        .height(Length::Fixed(30.0))
        .padding(0)
        .on_press(Message::OpenBookmarksPage)
        .style(move |_, status| tab_button_style(palette, false, status));
        space_section = space_section.push(quick_bookmarks);
    } else {
        for tab in pinned_tabs {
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
            space_section = space_section.push(vertical_tab_row(
                tab, is_active, hover_t, enter_t, activate_t, palette,
            ));
        }
    }

    // 4. Hairline divider + right-aligned `↓ Clear` (discards inactive background tabs)
    let clear_btn = button(
        row![
            icons::view(Icon::Download, 10.5, palette.text_secondary),
            text("Clear")
                .size(10.5)
                .font(FONT_SANS)
                .color(palette.text_secondary),
        ]
        .spacing(4)
        .align_y(Alignment::Center),
    )
    .padding([2, 6])
    .on_press(Message::DiscardInactiveTabs)
    .style(move |_, status| icon_button_style(palette, status));

    let divider_row = row![
        container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
            .width(Length::Fill)
            .style(move |_| hairline_style(palette)),
        clear_btn,
    ]
    .spacing(6)
    .align_y(Alignment::Center)
    .padding(Padding {
        top: 6.0,
        right: 0.0,
        bottom: 2.0,
        left: 2.0,
    });

    // 5. `+ New Tab` full-width quiet button
    let new_tab_row = button(
        row![
            icons::view(Icon::Plus, 13.5, palette.text_secondary),
            text("New Tab")
                .size(12.5)
                .font(FONT_SANS)
                .color(palette.text_secondary),
        ]
        .spacing(9)
        .height(Length::Fill)
        .align_y(Alignment::Center)
        .padding([0, 8]),
    )
    .width(Length::Fill)
    .height(Length::Fixed(32.0))
    .padding(0)
    .on_press(Message::NewTab)
    .style(move |_, status| tab_button_style(palette, false, status));

    // 6. Scrollable vertical tab list: Collapsible Chrome Tab Groups first (zero children
    //    emitted when collapsed!), then ungrouped workspace tabs with smooth enter/close animations.
    let mut tab_list = column![].spacing(3);

    for group in props
        .groups
        .iter()
        .filter(|g| g.workspace_id == props.active_workspace)
    {
        let group_tabs: Vec<&TabMeta> = normal_tabs
            .iter()
            .copied()
            .filter(|t| t.group_id == Some(group.id))
            .collect();
        if group_tabs.is_empty() {
            continue;
        }
        let dot_color = group_swatch_color(group.color);
        let chevron = if group.collapsed {
            Icon::ChevronRight
        } else {
            Icon::ChevronDown
        };
        let header_row = row![
            button(
                row![
                    container(
                        Space::new()
                            .width(Length::Fixed(7.0))
                            .height(Length::Fixed(7.0)),
                    )
                    .style(move |_| box_style(
                        dot_color,
                        Color::TRANSPARENT,
                        0.0,
                        999.0
                    )),
                    text(&group.name)
                        .size(11.5)
                        .font(FONT_SANS)
                        .color(palette.text_primary),
                    text(format!("{}", group_tabs.len()))
                        .size(10.5)
                        .font(FONT_MONO)
                        .color(palette.text_secondary),
                    Space::new().width(Length::Fill),
                    icons::view(chevron, 11.0, palette.text_secondary),
                ]
                .spacing(6)
                .align_y(Alignment::Center)
                .padding([4, 8]),
            )
            .width(Length::Fill)
            .padding(0)
            .on_press(Message::ToggleTabGroupCollapsed(group.id))
            .style(move |_, status| icon_button_style(palette, status)),
            button(icons::view(Icon::Close, 10.0, palette.text_secondary))
                .padding([4, 5])
                .on_press(Message::CloseTabGroup(group.id))
                .style(move |_, status| icon_button_style(palette, status)),
        ]
        .align_y(Alignment::Center);
        tab_list = tab_list.push(header_row);

        // Zero-cost optimization: collapsed groups do not build ANY child tab widgets.
        if !group.collapsed {
            for tab in group_tabs {
                let is_active = Some(tab.id) == props.active_tab_id;
                let hover_t = props.anim.tab_hover_factor(tab.id).max(
                    if Some(tab.id) == props.hovered_tab_id {
                        0.05
                    } else {
                        0.0
                    },
                );
                let enter_t = props.anim.tab_enter_factor(tab.id);
                let activate_t = if is_active {
                    props.anim.tab_activate_factor(tab.id)
                } else {
                    0.0
                };
                tab_list = tab_list.push(
                    container(vertical_tab_row(
                        tab, is_active, hover_t, enter_t, activate_t, palette,
                    ))
                    .padding(Padding {
                        top: 0.0,
                        right: 0.0,
                        bottom: 0.0,
                        left: 10.0,
                    }),
                );
            }
        }
    }

    let pinned_count = props.tabs.iter().filter(|t| t.pinned).count();
    for (local_idx, tab) in normal_tabs
        .iter()
        .copied()
        .filter(|t| t.group_id.is_none())
        .enumerate()
    {
        let global_idx = pinned_count + local_idx;
        for ghost in &props.anim.closing_tabs {
            if !ghost.tab.pinned && ghost.index == global_idx {
                tab_list = tab_list.push(vertical_closing_ghost(
                    &ghost.tab,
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
        tab_list = tab_list.push(vertical_tab_row(
            tab, is_active, hover_t, enter_t, activate_t, palette,
        ));
    }

    let total_tabs = props.tabs.len();
    for ghost in &props.anim.closing_tabs {
        if !ghost.tab.pinned && ghost.index >= total_tabs {
            tab_list = tab_list.push(vertical_closing_ghost(
                &ghost.tab,
                ghost.tween.value(),
                palette,
            ));
        }
    }

    // 7. Bottom Zen footer: [Downloads] [Settings]      [RAM MB] [+]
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

    let settings_btn = button(
        container(icons::view(Icon::Settings, 13.5, palette.text_secondary))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(28.0))
    .height(Length::Fixed(28.0))
    .padding(0)
    .on_press(Message::NavigateCurrent(String::from("velo://settings")))
    .style(move |_, status| icon_button_style(palette, status));

    let quick_plus = button(
        container(icons::view(Icon::Plus, 13.0, palette.text_secondary))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(28.0))
    .height(Length::Fixed(28.0))
    .padding(0)
    .on_press(Message::NewTab)
    .style(move |_, status| icon_button_style(palette, status));

    // 6b. Minimal Zen Workspace Switcher strip (`Alt+1..8` + `+` button)
    let mut ws_row = row![].spacing(3).align_y(Alignment::Center);
    for (idx, ws) in props.workspaces.iter().enumerate() {
        let is_cur = ws.id == props.active_workspace;
        let ws_btn = button(text(&ws.badge).size(11).font(FONT_MONO).color(if is_cur {
            palette.text_primary
        } else {
            palette.text_secondary
        }))
        .padding([3, 7])
        .on_press(Message::SwitchWorkspaceIndex(idx))
        .style(move |_, status| tab_button_style(palette, is_cur, status));
        ws_row = ws_row.push(ws_btn);
    }
    if props.workspaces.len() < 8 {
        ws_row = ws_row.push(
            button(icons::view(Icon::Plus, 10.5, palette.text_secondary))
                .padding([4, 5])
                .on_press(Message::CreateWorkspace)
                .style(move |_, status| icon_button_style(palette, status)),
        );
    }
    ws_row = ws_row.push(Space::new().width(Length::Fill));
    ws_row = ws_row.push(
        button(text("-").size(10.5).font(FONT_MONO))
            .padding([2, 5])
            .on_press(Message::AdjustSidebarWidth(-20))
            .style(move |_, status| icon_button_style(palette, status)),
    );
    ws_row = ws_row.push(
        button(text("+").size(10.5).font(FONT_MONO))
            .padding([2, 5])
            .on_press(Message::AdjustSidebarWidth(20))
            .style(move |_, status| icon_button_style(palette, status)),
    );

    let puzzle_btn = nav_icon_btn(
        Icon::Puzzle,
        Message::ToggleExtensionsPopover,
        palette,
        true,
        false,
    );

    let mut footer = row![dl_btn, puzzle_btn, settings_btn]
        .spacing(2)
        .align_y(Alignment::Center);

    for ext in filter_extensions_for_mode(props.extensions, props.in_private)
        .into_iter()
        .filter(|e| e.pinned_to_toolbar)
        .take(2)
    {
        let ext_id = ext.id.clone();
        let initial = ext
            .name
            .chars()
            .next()
            .unwrap_or('E')
            .to_ascii_uppercase()
            .to_string();
        footer = footer.push(
            button(
                container(
                    text(initial)
                        .size(10.5)
                        .font(FONT_MONO)
                        .color(palette.text_primary),
                )
                .width(Length::Fixed(22.0))
                .height(Length::Fixed(22.0))
                .align_x(Alignment::Center)
                .align_y(Alignment::Center)
                .style(move |_| box_style(palette.bg_elevated, palette.border, 1.0, 5.0)),
            )
            .padding(2)
            .on_press(Message::TriggerExtensionAction(ext_id))
            .style(move |_, status| icon_button_style(palette, status)),
        );
    }

    let footer = footer
        .push(Space::new().width(Length::Fill))
        .push(quick_plus);

    let sidebar_body = column![
        top_row,
        Space::new().height(Length::Fixed(4.0)),
        omnibox,
        space_section,
        divider_row,
        new_tab_row,
        Space::new().height(Length::Fixed(4.0)),
        scrollable(tab_list).height(Length::Fill),
        Space::new().height(Length::Fixed(4.0)),
        ws_row,
        Space::new().height(Length::Fixed(2.0)),
        footer,
    ]
    .padding(Padding {
        top: 6.0,
        right: 8.0,
        bottom: 8.0,
        left: 8.0,
    })
    .width(Length::Fill)
    .height(Length::Fill);

    let expanded_w = sidebar_width_logical(false, props.sidebar_width) as f32;
    container(sidebar_body)
        .width(Length::Fixed(expanded_w))
        .height(Length::Fill)
        .style(move |_| box_style(palette.bg_base, palette.border, 0.0, 0.0))
        .into()
}

fn collapsed_rail<'a>(props: &SidebarProps<'a>) -> Element<'a, Message> {
    let palette = props.palette;

    let mut rail = column![
        nav_icon_btn(
            Icon::MoreHorizontal,
            Message::ToggleAppMenu,
            palette,
            true,
            props.menu_open,
        ),
        nav_icon_btn(Icon::Sidebar, Message::ToggleSidebar, palette, true, false),
        nav_icon_btn(Icon::Search, Message::TogglePalette, palette, true, false),
        container(
            Space::new()
                .width(Length::Fixed(24.0))
                .height(Length::Fixed(1.0))
        )
        .style(move |_| hairline_style(palette)),
        nav_icon_btn(Icon::Plus, Message::NewTab, palette, true, false),
    ]
    .spacing(6)
    .align_x(Alignment::Center);

    let mut tab_icons = column![].spacing(4).align_x(Alignment::Center);
    for tab in props.tabs {
        let is_active = Some(tab.id) == props.active_tab_id;
        let ic = tab_leading_icon(tab);
        let tint = if is_active {
            palette.text_primary
        } else {
            palette.text_secondary
        };
        let btn = mouse_area(
            button(
                container(icons::view(ic, 14.0, tint))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Alignment::Center)
                    .align_y(Alignment::Center),
            )
            .width(Length::Fixed(34.0))
            .height(Length::Fixed(34.0))
            .padding(0)
            .on_press(Message::SelectTab(tab.id))
            .style(move |_, status| tab_button_style(palette, is_active, status)),
        )
        .on_middle_press(Message::CloseTab(tab.id));
        tab_icons = tab_icons.push(btn);
    }

    rail = rail.push(scrollable(tab_icons).height(Length::Fill));
    rail = rail.push(nav_icon_btn(
        Icon::Download,
        Message::ToggleDownloadsPopover,
        palette,
        true,
        false,
    ));
    rail = rail.push(nav_icon_btn(
        Icon::Settings,
        Message::NavigateCurrent(String::from("velo://settings")),
        palette,
        true,
        false,
    ));

    container(rail.padding(Padding {
        top: 8.0,
        right: 6.0,
        bottom: 8.0,
        left: 6.0,
    }))
    .width(Length::Fixed(SIDEBAR_WIDTH_COLLAPSED as f32))
    .height(Length::Fill)
    .style(move |_| box_style(palette.bg_base, palette.border, 0.0, 0.0))
    .into()
}

#[allow(clippy::too_many_arguments)]
fn sidebar_omnibox<'a>(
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
) -> Element<'a, Message> {
    if focused {
        let border_col = lerp_color(
            palette.border_strong,
            palette.border_focus,
            focus_t.max(0.35),
        );
        return text_input("Search or enter URL...", address_value)
            .id(Id::new(ADDRESS_BAR_ID))
            .on_input(Message::AddressChanged)
            .on_submit(Message::AddressSubmitted)
            .font(FONT_MONO)
            .size(12.5)
            .width(Length::Fill)
            .padding(Padding {
                top: 7.0,
                right: 10.0,
                bottom: 7.0,
                left: 10.0,
            })
            .style(move |_, status| {
                let mut st = input_style(palette, true, status);
                st.border.color = border_col;
                st
            })
            .into();
    }

    let domain_label = match active_target {
        Some(PageTarget::Web(url)) => calm_domain_label(url),
        Some(PageTarget::Internal(page)) => page.as_url().to_owned(),
        None => String::from("velo://newtab"),
    };

    // Compact Zen-style adblock badge (`12` inside red/dark pill when blocking)
    let shield_badge: Element<'a, Message> = {
        let badge_bg = if adblock_active_here && blocked_count > 0 {
            palette.badge_red
        } else if adblock_active_here {
            palette.bg_elevated
        } else {
            Color::TRANSPARENT
        };
        let fg = if adblock_active_here && blocked_count > 0 {
            Color::WHITE
        } else {
            palette.text_secondary
        };
        let content: Element<'a, Message> = if adblock_active_here && blocked_count > 0 {
            text(compact_count(blocked_count))
                .size(9.5)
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
                11.5,
                fg,
            )
        };
        button(
            container(content)
                .padding([1, 4])
                .align_x(Alignment::Center)
                .align_y(Alignment::Center)
                .style(move |_| box_style(badge_bg, Color::TRANSPARENT, 0.0, 4.0)),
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
        let b = button(icons::view(ic, 12.0, col))
            .padding([3, 4])
            .style(move |_, status| icon_button_style(palette, status));
        if can_navigate_web {
            b.on_press(Message::ToggleBookmarkActive).into()
        } else {
            b.into()
        }
    };

    let domain_btn = button(
        container(
            text(truncate_ellipsis(&domain_label, 16))
                .size(12.5)
                .font(FONT_SANS)
                .color(palette.text_primary),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .padding(Padding {
        top: 0.0,
        right: 4.0,
        bottom: 0.0,
        left: 9.0,
    })
    .on_press(Message::FocusAddressBar)
    .style(|_, _| button::Style {
        background: None,
        ..button::Style::default()
    });

    let mut omni_row = row![domain_btn]
        .spacing(2)
        .height(Length::Fill)
        .align_y(Alignment::Center)
        .padding(Padding {
            top: 0.0,
            right: 5.0,
            bottom: 0.0,
            left: 0.0,
        });
    if zoom_percent != 100 && can_navigate_web {
        omni_row = omni_row.push(
            button(
                text(format!("{zoom_percent}%"))
                    .size(9.5)
                    .font(FONT_MONO)
                    .color(palette.accent_blue),
            )
            .padding([1, 4])
            .on_press(Message::ZoomReset)
            .style(move |_, status| icon_button_style(palette, status)),
        );
    }
    if drm_active {
        omni_row = omni_row.push(overlays::drm_badge(palette));
    }
    omni_row = omni_row.push(shield_badge).push(star_btn);

    container(omni_row)
        .width(Length::Fill)
        .height(Length::Fixed(34.0))
        .style(move |_| box_style(palette.bg_elevated, palette.border, 1.0, RADIUS))
        .into()
}

fn vertical_tab_row(
    tab: &TabMeta,
    is_active: bool,
    hover_t: f32,
    enter_t: f32,
    activate_t: f32,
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
        with_alpha(palette.text_secondary, 0.56)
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

    // Keep SVG icon tint discrete (never interpolated per frame) for 100% GPU atlas cache hits.
    let leading = tab_leading_icon(tab);
    let icon_color = if tab.pinned && is_active {
        palette.accent_blue
    } else if is_active || hover_t > 0.35 {
        palette.text_primary
    } else {
        palette.text_secondary
    };

    let mut select_items = row![]
        .spacing(8)
        .height(Length::Fill)
        .align_y(Alignment::Center);
    if is_active {
        let bar_col = with_alpha(palette.accent_blue, activate_t * enter_t);
        select_items = select_items.push(
            container(
                Space::new()
                    .width(Length::Fixed(2.5))
                    .height(Length::Fixed(16.0)),
            )
            .style(move |_| box_style(bar_col, Color::TRANSPARENT, 0.0, 999.0)),
        );
    }

    select_items = select_items
        .push(icons::view(leading, 13.5, icon_color))
        .push(
            container(
                text(&tab.title)
                    .size(12.5)
                    .font(FONT_SANS)
                    .color(title_color)
                    .wrapping(text::Wrapping::None),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .align_y(Alignment::Center)
            .clip(true),
        );

    let select_btn = button(select_items)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(Padding {
            top: 0.0,
            right: 4.0,
            bottom: 0.0,
            left: if is_active { 6.0 } else { 9.0 },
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

    if !tab.pinned && (is_active || hover_t > 0.04) {
        let close_tint = if is_active || hover_t > 0.35 {
            palette.text_primary
        } else {
            palette.text_secondary
        };
        let close_btn = container(
            button(
                container(icons::view(Icon::Close, 10.5, close_tint))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Alignment::Center)
                    .align_y(Alignment::Center),
            )
            .width(Length::Fixed(20.0))
            .height(Length::Fixed(20.0))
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
            lerp_color(palette.bg_hover, palette.bg_elevated, activate_t.max(0.35)),
            enter_t,
        )
    } else {
        lerp_color(Color::TRANSPARENT, palette.bg_hover, hover_t * enter_t)
    };
    let border_col = if is_active {
        with_alpha(palette.border, activate_t * enter_t)
    } else {
        with_alpha(palette.border, hover_t * enter_t * 0.4)
    };
    let height = lerp(8.0, 34.0, enter_t);

    let pill = container(inner)
        .width(Length::Fill)
        .height(Length::Fixed(height))
        .clip(true)
        .style(move |_| {
            box_style(
                bg,
                border_col,
                if is_active || hover_t > 0.05 {
                    1.0
                } else {
                    0.0
                },
                RADIUS,
            )
        });

    mouse_area(pill)
        .on_enter(Message::TabHovered(Some(tab_id)))
        .on_exit(Message::TabHovered(None))
        .on_middle_press(Message::CloseTab(tab_id))
        .on_right_press(Message::OpenTabContextMenu(tab_id))
        .into()
}

fn vertical_closing_ghost(tab: &TabMeta, t: f32, palette: GeistPalette) -> Element<'_, Message> {
    let height = (34.0 * t).max(1.0);
    let fg = with_alpha(palette.text_secondary, t * 0.8);
    let bg = with_alpha(palette.bg_hover, t * 0.85);

    container(
        row![
            icons::view(tab_leading_icon(tab), 13.5, palette.text_secondary),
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
        .spacing(9)
        .height(Length::Fill)
        .align_y(Alignment::Center)
        .padding([0, 9]),
    )
    .width(Length::Fill)
    .height(Length::Fixed(height))
    .clip(true)
    .style(move |_| box_style(bg, Color::TRANSPARENT, 0.0, RADIUS))
    .into()
}

fn tab_leading_icon(tab: &TabMeta) -> Icon {
    if tab.pinned {
        return Icon::Pin;
    }
    match tab.target {
        PageTarget::Internal(InternalPage::NewTab) => Icon::Search,
        PageTarget::Internal(InternalPage::History) => Icon::History,
        PageTarget::Internal(InternalPage::Bookmarks) => Icon::Bookmark,
        PageTarget::Internal(InternalPage::Downloads) => Icon::Download,
        PageTarget::Internal(InternalPage::Extensions) => Icon::Puzzle,
        PageTarget::Internal(InternalPage::Settings) => Icon::Settings,
        PageTarget::Internal(InternalPage::About) => Icon::Info,
        PageTarget::Web(_) => match tab.memory_state {
            TabMemoryState::Active => Icon::Globe,
            TabMemoryState::SoftSleep | TabMemoryState::Discarded => Icon::Moon,
        },
    }
}

fn group_swatch_color(color: TabGroupColor) -> Color {
    let (r, g, b) = color.rgb_u8();
    Color::from_rgb(
        f32::from(r) / 255.0,
        f32::from(g) / 255.0,
        f32::from(b) / 255.0,
    )
}

fn nav_icon_btn(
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
        container(icons::view(icon, 13.5, tint))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center),
    )
    .width(Length::Fixed(28.0))
    .height(Length::Fixed(28.0))
    .padding(0)
    .style(move |_, status| {
        if highlighted {
            button::Style {
                background: Some(Background::Color(palette.bg_elevated)),
                text_color: palette.text_primary,
                border: Border {
                    color: palette.border_strong,
                    width: 1.0,
                    radius: RADIUS.into(),
                },
                ..button::Style::default()
            }
        } else {
            icon_button_style(palette, status)
        }
    });

    if enabled {
        btn.on_press(msg).into()
    } else {
        btn.into()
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
