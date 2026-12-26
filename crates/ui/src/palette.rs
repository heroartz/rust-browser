//! Unified `Ctrl+K` Command Palette & Omnibox modal (Vercel / Geist aesthetic)
//! with 140ms Cubic-Out fade + `-8px -> 0px` micro-slide and crisp SVG icons.

use crate::app::Message;
use crate::icons::{self, Icon};
use crate::theme::{
    FONT_MONO, FONT_SANS, GeistPalette, RADIUS, box_style, hairline_style, input_style,
    palette_row_style,
};
use iced::widget::{Id, Space, button, column, container, mouse_area, row, text, text_input};
use iced::{Alignment, Color, Element, Length, Padding};
use velo_core::{
    Bookmark, HistoryEntry, PageTarget, SearchEngine, TabId, TabMemoryState, TabMeta, Workspace,
    WorkspaceId, resolve_input,
};

/// Widget ID used to focus the command palette input immediately when opened.
pub const PALETTE_INPUT_ID: &str = "velo_palette_input";

const MAX_VISIBLE_ITEMS: usize = 9;

/// Built-in commands accessible via `>` prefix or quick search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteCommand {
    TrimMemoryNow,
    SuspendInactiveTabs,
    DiscardInactiveTabs,
    ToggleAdblockGlobal,
    ToggleAdblockSite,
    BookmarkCurrentPage,
    OpenDownloads,
    TogglePinCurrentTab,
    ReopenClosedTab,
    ToggleRamBadge,
    ToggleLayoutMode,
    ToggleCompactMode,
    ToggleBookmarksBar,
    ToggleSplitView,
    NewPrivateWindow,
    OpenBookmarks,
    OpenExtensions,
    OpenDevTools,
    ViewPageSource,
    ToggleTheme,
    ClearHistory,
    NewTab,
    ImportFromChrome,
    OpenSettings,
    OpenAbout,
    CloseCurrentTab,
    ReloadPage,
}

impl PaletteCommand {
    pub const ALL: [Self; 27] = [
        Self::TrimMemoryNow,
        Self::SuspendInactiveTabs,
        Self::DiscardInactiveTabs,
        Self::ToggleAdblockGlobal,
        Self::ToggleAdblockSite,
        Self::BookmarkCurrentPage,
        Self::OpenBookmarks,
        Self::OpenDownloads,
        Self::OpenExtensions,
        Self::OpenDevTools,
        Self::ViewPageSource,
        Self::TogglePinCurrentTab,
        Self::ReopenClosedTab,
        Self::ToggleRamBadge,
        Self::ToggleLayoutMode,
        Self::ToggleCompactMode,
        Self::ToggleBookmarksBar,
        Self::ToggleSplitView,
        Self::NewPrivateWindow,
        Self::ToggleTheme,
        Self::ClearHistory,
        Self::NewTab,
        Self::ImportFromChrome,
        Self::OpenSettings,
        Self::OpenAbout,
        Self::CloseCurrentTab,
        Self::ReloadPage,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::TrimMemoryNow => "Trim Memory Now",
            Self::SuspendInactiveTabs => "Suspend Inactive Tabs",
            Self::DiscardInactiveTabs => "Discard Inactive Tabs",
            Self::ToggleAdblockGlobal => "Toggle Adblock (Global)",
            Self::ToggleAdblockSite => "Toggle Adblock for Current Site",
            Self::BookmarkCurrentPage => "Bookmark Current Page",
            Self::OpenBookmarks => "Open Bookmarks Manager",
            Self::OpenDownloads => "Open Downloads",
            Self::OpenExtensions => "Manage Chrome Extensions",
            Self::OpenDevTools => "Open Developer Tools (Inspect)",
            Self::ViewPageSource => "View Page Source",
            Self::TogglePinCurrentTab => "Pin / Unpin Current Tab",
            Self::ReopenClosedTab => "Reopen Closed Tab",
            Self::ToggleRamBadge => "Toggle RAM Badge",
            Self::ToggleLayoutMode => "Switch Layout (Zen Sidebar / Chrome Top)",
            Self::ToggleCompactMode => "Toggle Compact Mode",
            Self::ToggleBookmarksBar => "Toggle Bookmarks Bar",
            Self::ToggleSplitView => "Toggle Split View",
            Self::NewPrivateWindow => "New Private Window (InPrivate)",
            Self::ToggleTheme => "Toggle Theme",
            Self::ClearHistory => "Clear Browsing History",
            Self::NewTab => "New Tab",
            Self::ImportFromChrome => "Import from Chrome (History, Bookmarks, Emails)",
            Self::OpenSettings => "Open Settings",
            Self::OpenAbout => "About Velo",
            Self::CloseCurrentTab => "Close Current Tab",
            Self::ReloadPage => "Reload Page",
        }
    }

    #[must_use]
    pub const fn hint(self) -> &'static str {
        match self {
            Self::TrimMemoryNow => "EmptyWorkingSet",
            Self::SuspendInactiveTabs => "Stage 1 · TrySuspend",
            Self::DiscardInactiveTabs => "Stage 2 · Free RAM",
            Self::ToggleAdblockGlobal => "adblock-rust",
            Self::ToggleAdblockSite => "Site allowlist",
            Self::BookmarkCurrentPage => "Ctrl+D",
            Self::OpenBookmarks => "velo://bookmarks",
            Self::OpenDownloads => "Ctrl+J",
            Self::OpenExtensions => "Ctrl+Shift+E",
            Self::OpenDevTools => "F12 / Ctrl+Shift+I",
            Self::ViewPageSource => "Ctrl+U",
            Self::TogglePinCurrentTab => "Protect tab",
            Self::ReopenClosedTab => "Ctrl+Shift+T",
            Self::ToggleRamBadge => "App RAM metric",
            Self::ToggleLayoutMode => "Sidebar / Top tabs",
            Self::ToggleCompactMode => "Alt+C",
            Self::ToggleBookmarksBar => "Ctrl+Shift+B",
            Self::ToggleSplitView => "Ctrl+Alt+S",
            Self::NewPrivateWindow => "Ctrl+Shift+N",
            Self::ToggleTheme => "Dark / Light",
            Self::ClearHistory => "SQLite",
            Self::NewTab => "Ctrl+T",
            Self::ImportFromChrome => "Chrome Migration",
            Self::OpenSettings => "velo://settings",
            Self::OpenAbout => "velo://about",
            Self::CloseCurrentTab => "Ctrl+W",
            Self::ReloadPage => "F5",
        }
    }

    #[must_use]
    fn matches(self, filter: &str) -> bool {
        if filter.is_empty() {
            return true;
        }
        let lower = filter.to_ascii_lowercase();
        self.label().to_ascii_lowercase().contains(&lower)
            || self.hint().to_ascii_lowercase().contains(&lower)
    }
}

/// Concrete executable row inside the Command Palette list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteItem {
    Navigate {
        label: String,
        subtitle: String,
        target: PageTarget,
    },
    SwitchTab {
        tab_id: TabId,
        title: String,
        url: String,
        is_active: bool,
        pinned: bool,
        memory_state: TabMemoryState,
        is_web: bool,
    },
    SwitchWorkspace {
        workspace_id: WorkspaceId,
        name: String,
    },
    BookmarkHit {
        title: String,
        url: String,
    },
    HistoryHit {
        title: String,
        url: String,
    },
    Command(PaletteCommand),
}

/// Self-contained UI state for the `Ctrl+K` Command Palette.
#[derive(Debug, Default)]
pub struct PaletteState {
    pub is_open: bool,
    pub query: String,
    pub selected_index: usize,
}

impl PaletteState {
    pub fn open(&mut self) {
        self.is_open = true;
        self.query.clear();
        self.selected_index = 0;
    }

    pub fn close(&mut self) {
        self.is_open = false;
        self.query.clear();
        self.selected_index = 0;
    }

    pub fn set_query(&mut self, query: String) {
        self.query = query;
        self.selected_index = 0;
    }

    pub fn move_up(&mut self, total: usize) {
        if total == 0 {
            self.selected_index = 0;
        } else if self.selected_index == 0 {
            self.selected_index = total - 1;
        } else {
            self.selected_index -= 1;
        }
    }

    pub fn move_down(&mut self, total: usize) {
        if total == 0 {
            self.selected_index = 0;
        } else {
            self.selected_index = (self.selected_index + 1) % total;
        }
    }

    /// Opens the palette pre-scoped to `@tabs ` (`Ctrl+Shift+A` Chrome Tab Search).
    pub fn open_with_prefix(&mut self, prefix: &str) {
        self.is_open = true;
        prefix.clone_into(&mut self.query);
        self.selected_index = 0;
    }

    /// Computes filtered results matching the current query against `@tabs`, `@bookmarks`,
    /// `@history`, `@workspaces`, URLs, open tabs, RAM-cached bookmarks, async history, and `>` commands.
    #[must_use]
    pub fn items(
        &self,
        tabs: &[TabMeta],
        active_tab_id: Option<TabId>,
        workspaces: &[Workspace],
        search_engine: &SearchEngine,
        bookmarks: &[Bookmark],
        history: &[HistoryEntry],
    ) -> Vec<PaletteItem> {
        let trimmed = self.query.trim();
        let mut results = Vec::new();

        if let Some(cmd_filter) = trimmed.strip_prefix('>') {
            let filter = cmd_filter.trim();
            for cmd in PaletteCommand::ALL {
                if cmd.matches(filter) {
                    results.push(PaletteItem::Command(cmd));
                }
            }
            results.truncate(MAX_VISIBLE_ITEMS);
            return results;
        }

        // Scoped `@tabs`, `@bookmarks`, `@history`, `@workspaces` filters (instant in-memory)
        if let Some(rest) = trimmed.strip_prefix("@tabs") {
            let lower = rest.trim().to_ascii_lowercase();
            for tab in tabs {
                if lower.is_empty()
                    || tab.title.to_ascii_lowercase().contains(&lower)
                    || tab.display_url().to_ascii_lowercase().contains(&lower)
                {
                    results.push(PaletteItem::SwitchTab {
                        tab_id: tab.id,
                        title: tab.title.clone(),
                        url: tab.display_url().to_owned(),
                        is_active: Some(tab.id) == active_tab_id,
                        pinned: tab.pinned,
                        memory_state: tab.memory_state,
                        is_web: tab.target.is_web(),
                    });
                }
            }
            results.truncate(MAX_VISIBLE_ITEMS);
            return results;
        }

        if let Some(rest) = trimmed.strip_prefix("@bookmarks") {
            let lower = rest.trim().to_ascii_lowercase();
            for bm in bookmarks {
                if lower.is_empty()
                    || bm.title.to_ascii_lowercase().contains(&lower)
                    || bm.url.to_ascii_lowercase().contains(&lower)
                    || bm.folder.to_ascii_lowercase().contains(&lower)
                {
                    results.push(PaletteItem::BookmarkHit {
                        title: bm.title.clone(),
                        url: bm.url.clone(),
                    });
                }
            }
            results.truncate(MAX_VISIBLE_ITEMS);
            return results;
        }

        if let Some(rest) = trimmed.strip_prefix("@history") {
            let lower = rest.trim().to_ascii_lowercase();
            for entry in history {
                if lower.is_empty()
                    || entry.title.to_ascii_lowercase().contains(&lower)
                    || entry.url.to_ascii_lowercase().contains(&lower)
                {
                    results.push(PaletteItem::HistoryHit {
                        title: entry.title.clone(),
                        url: entry.url.clone(),
                    });
                }
            }
            results.truncate(MAX_VISIBLE_ITEMS);
            return results;
        }

        if let Some(rest) = trimmed.strip_prefix("@workspaces") {
            let lower = rest.trim().to_ascii_lowercase();
            for ws in workspaces {
                if lower.is_empty() || ws.name.to_ascii_lowercase().contains(&lower) {
                    results.push(PaletteItem::SwitchWorkspace {
                        workspace_id: ws.id,
                        name: ws.name.clone(),
                    });
                }
            }
            results.truncate(MAX_VISIBLE_ITEMS);
            return results;
        }

        if !trimmed.is_empty() {
            let target = resolve_input(trimmed, search_engine);
            let (label, subtitle) = match &target {
                PageTarget::Internal(page) => {
                    (format!("Open {}", page.title()), page.as_url().to_owned())
                }
                PageTarget::Web(url) => {
                    if url.contains("search?q=") || url.contains("?q=") {
                        (format!("Search \"{trimmed}\""), url.clone())
                    } else {
                        (format!("Go to {trimmed}"), url.clone())
                    }
                }
            };
            results.push(PaletteItem::Navigate {
                label,
                subtitle,
                target,
            });
        }

        let lower = trimmed.to_ascii_lowercase();
        for tab in tabs {
            let matches_tab = lower.is_empty()
                || tab.title.to_ascii_lowercase().contains(&lower)
                || tab.display_url().to_ascii_lowercase().contains(&lower);
            if matches_tab {
                results.push(PaletteItem::SwitchTab {
                    tab_id: tab.id,
                    title: tab.title.clone(),
                    url: tab.display_url().to_owned(),
                    is_active: Some(tab.id) == active_tab_id,
                    pinned: tab.pinned,
                    memory_state: tab.memory_state,
                    is_web: tab.target.is_web(),
                });
            }
        }

        for ws in workspaces {
            if !lower.is_empty() && ws.name.to_ascii_lowercase().contains(&lower) {
                results.push(PaletteItem::SwitchWorkspace {
                    workspace_id: ws.id,
                    name: ws.name.clone(),
                });
            }
        }

        for bm in bookmarks
            .iter()
            .filter(|b| {
                lower.is_empty()
                    || b.title.to_ascii_lowercase().contains(&lower)
                    || b.url.to_ascii_lowercase().contains(&lower)
            })
            .take(4)
        {
            results.push(PaletteItem::BookmarkHit {
                title: bm.title.clone(),
                url: bm.url.clone(),
            });
        }

        for entry in history.iter().take(4) {
            let dup = bookmarks.iter().any(|b| b.url == entry.url);
            if !dup {
                results.push(PaletteItem::HistoryHit {
                    title: entry.title.clone(),
                    url: entry.url.clone(),
                });
            }
        }

        for cmd in PaletteCommand::ALL {
            if cmd.matches(trimmed) {
                results.push(PaletteItem::Command(cmd));
            }
        }

        results.truncate(MAX_VISIBLE_ITEMS);
        results
    }
}

/// Renders the centered Vercel/Geist `Ctrl+K` modal with `anim_t` (`0.0..=1.0`) fade + `-8px -> 0px` slide.
#[allow(clippy::too_many_arguments)]
pub fn view<'a>(
    palette_state: &'a PaletteState,
    palette: GeistPalette,
    anim_t: f32,
    tabs: &'a [TabMeta],
    active_tab_id: Option<TabId>,
    workspaces: &'a [Workspace],
    search_engine: &SearchEngine,
    bookmarks: &'a [Bookmark],
    history: &'a [HistoryEntry],
) -> Element<'a, Message> {
    let t = anim_t.clamp(0.05, 1.0);
    let slide_top = 56.0 - ((1.0 - t) * 8.0);
    let items = palette_state.items(
        tabs,
        active_tab_id,
        workspaces,
        search_engine,
        bookmarks,
        history,
    );
    let selected = palette_state
        .selected_index
        .min(items.len().saturating_sub(1));

    let faded = move |c: Color| Color { a: c.a * t, ..c };

    let input = text_input(
        "Search URL, @tabs, @bookmarks, @history, @workspaces, or > commands...",
        &palette_state.query,
    )
    .id(Id::new(PALETTE_INPUT_ID))
    .on_input(Message::PaletteQueryChanged)
    .on_submit(Message::PaletteSubmit)
    .font(FONT_MONO)
    .size(13)
    .padding(Padding {
        top: 9.0,
        right: 10.0,
        bottom: 9.0,
        left: 10.0,
    })
    .style(move |_, status| input_style(palette, true, status));

    let esc_badge = container(
        text("ESC")
            .size(10)
            .font(FONT_MONO)
            .color(faded(palette.text_secondary)),
    )
    .padding([3, 6])
    .style(move |_| box_style(faded(palette.bg_elevated), faded(palette.border), 1.0, 4.0));

    let header = container(
        row![
            icons::view(Icon::Search, 14.0, palette.text_secondary),
            input,
            esc_badge,
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    )
    .padding([10, 14]);

    let sep_top = container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
        .style(move |_| hairline_style(palette));

    let mut list = column![].spacing(2).padding([6, 8]);
    if items.is_empty() {
        list = list.push(
            container(
                text("No matching tabs, bookmarks, history, or commands.")
                    .size(12)
                    .font(FONT_SANS)
                    .color(faded(palette.text_secondary)),
            )
            .padding([14, 10]),
        );
    } else {
        for (idx, item) in items.into_iter().enumerate() {
            let is_selected = idx == selected;
            list = list.push(result_row(idx, &item, is_selected, palette, t));
        }
    }

    let sep_bottom = container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
        .style(move |_| hairline_style(palette));

    let footer = container(
        row![
            text("↑↓ select")
                .size(11)
                .font(FONT_MONO)
                .color(faded(palette.text_secondary)),
            text("·").size(11).color(faded(palette.border_strong)),
            text("↵ open")
                .size(11)
                .font(FONT_MONO)
                .color(faded(palette.text_secondary)),
            text("·").size(11).color(faded(palette.border_strong)),
            text("> commands")
                .size(11)
                .font(FONT_MONO)
                .color(faded(palette.text_secondary)),
            Space::new().width(Length::Fill),
            text("Ctrl+K")
                .size(11)
                .font(FONT_MONO)
                .color(faded(palette.text_secondary)),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    )
    .padding([8, 14]);

    let modal = container(column![header, sep_top, list, sep_bottom, footer])
        .width(Length::Fixed(600.0))
        .style(move |_| {
            box_style(
                faded(palette.bg_surface),
                faded(palette.border_strong),
                1.0,
                RADIUS,
            )
        });

    container(
        column![
            mouse_area(
                Space::new()
                    .width(Length::Fill)
                    .height(Length::Fixed(slide_top))
            )
            .on_press(Message::EscapePressed),
            row![
                mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
                    .on_press(Message::EscapePressed),
                modal,
                mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
                    .on_press(Message::EscapePressed),
            ]
            .width(Length::Fill),
            mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
                .on_press(Message::EscapePressed),
        ]
        .width(Length::Fill)
        .align_x(Alignment::Center),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .style(move |_| box_style(palette.bg_base, palette.border, 0.0, 0.0))
    .into()
}

fn result_row(
    index: usize,
    item: &PaletteItem,
    is_selected: bool,
    palette: GeistPalette,
    alpha: f32,
) -> Element<'static, Message> {
    let (icon_kind, icon_color, title, subtitle) = match item {
        PaletteItem::Navigate {
            label, subtitle, ..
        } => (
            Icon::ArrowRight,
            palette.text_primary,
            label.clone(),
            truncate_mono(subtitle, 34),
        ),
        PaletteItem::SwitchTab {
            title,
            url,
            is_active,
            pinned,
            memory_state,
            is_web,
            ..
        } => {
            let (ic, col) = if *is_active {
                (Icon::Globe, palette.accent_blue)
            } else if *pinned {
                (Icon::Pin, palette.text_secondary)
            } else if *is_web && *memory_state != TabMemoryState::Active {
                (Icon::Moon, palette.text_secondary)
            } else {
                (Icon::Globe, palette.text_secondary)
            };
            (ic, col, truncate_mono(title, 30), truncate_mono(url, 32))
        }
        PaletteItem::SwitchWorkspace { name, .. } => (
            Icon::Layers,
            palette.accent_blue,
            format!("Workspace · {name}"),
            String::from("Switch Space"),
        ),
        PaletteItem::BookmarkHit { title, url } => (
            Icon::StarFilled,
            palette.accent_blue,
            truncate_mono(title, 30),
            truncate_mono(url, 32),
        ),
        PaletteItem::HistoryHit { title, url } => (
            Icon::Refresh,
            palette.text_secondary,
            truncate_mono(title, 30),
            truncate_mono(url, 32),
        ),
        PaletteItem::Command(cmd) => (
            Icon::Sliders,
            if is_selected {
                palette.text_primary
            } else {
                palette.text_secondary
            },
            cmd.label().to_owned(),
            cmd.hint().to_owned(),
        ),
    };

    let row_content = row![
        container(icons::view(icon_kind, 13.0, icon_color))
            .width(Length::Fixed(22.0))
            .height(Length::Fixed(22.0))
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            .style(move |_| box_style(palette.bg_base, palette.border, 1.0, 4.0)),
        text(title).size(13).font(FONT_SANS).color(Color {
            a: alpha,
            ..palette.text_primary
        }),
        Space::new().width(Length::Fill),
        text(subtitle).size(11).font(FONT_MONO).color(Color {
            a: alpha,
            ..palette.text_secondary
        }),
    ]
    .spacing(10)
    .align_y(Alignment::Center)
    .padding([7, 10]);

    button(row_content)
        .width(Length::Fill)
        .padding(0)
        .on_press(Message::PaletteExecuteIndex(index))
        .style(move |_, status| palette_row_style(palette, is_selected, status))
        .into()
}

fn truncate_mono(input: &str, max_chars: usize) -> String {
    let mut chars = input.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}
