//! Lightweight, zero-overhead domain models and pure state machines for:
//! - Zen Workspaces (Spaces) with `Alt+1..8` switching
//! - Chrome collapsible Tab Groups
//! - Split View (horizontal / vertical dual-pane focus & ratio)
//! - Zen Glance pooled link preview lifecycle
//! - Closed-tab & closed-group undo stack (`Ctrl+Shift+T`)

use crate::tab::{TabId, TabMemoryState, TabMeta};
use serde::{Deserialize, Serialize};

/// Maximum closed tabs / groups retained for `Ctrl+Shift+T` recovery.
pub const MAX_CLOSED_STACK: usize = 25;

/// Strongly-typed identifier for a Zen Workspace (Space).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WorkspaceId(pub u32);

impl WorkspaceId {
    pub const DEFAULT: Self = Self(1);
}

impl Default for WorkspaceId {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Minimalist Zen Workspace organizing tabs into focused contexts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: WorkspaceId,
    pub name: String,
    /// Short 1–2 character monogram shown in the compact switcher.
    pub badge: String,
}

impl Workspace {
    #[must_use]
    pub fn default_personal() -> Self {
        Self {
            id: WorkspaceId::DEFAULT,
            name: String::from("Personal"),
            badge: String::from("P"),
        }
    }

    #[must_use]
    pub fn new(id: u32, name: impl Into<String>) -> Self {
        let name = name.into();
        let badge = name
            .chars()
            .next()
            .map_or_else(|| String::from("W"), |c| c.to_uppercase().to_string());
        Self {
            id: WorkspaceId(id),
            name,
            badge,
        }
    }
}

/// Strongly-typed identifier for a Chrome-style collapsible Tab Group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TabGroupId(pub u32);

/// Minimalist Geist/Chrome accent swatch for Tab Groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TabGroupColor {
    #[default]
    Blue,
    Emerald,
    Amber,
    Rose,
    Violet,
    Slate,
}

impl TabGroupColor {
    pub const ALL: [Self; 6] = [
        Self::Blue,
        Self::Emerald,
        Self::Amber,
        Self::Rose,
        Self::Violet,
        Self::Slate,
    ];

    #[must_use]
    pub const fn rgb_u8(self) -> (u8, u8, u8) {
        match self {
            Self::Blue => (0x3B, 0x82, 0xF6),
            Self::Emerald => (0x10, 0xB9, 0x81),
            Self::Amber => (0xF5, 0x9E, 0x0B),
            Self::Rose => (0xF4, 0x3F, 0x5E),
            Self::Violet => (0x8B, 0x5C, 0xF6),
            Self::Slate => (0x94, 0xA3, 0xB8),
        }
    }

    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Blue => Self::Emerald,
            Self::Emerald => Self::Amber,
            Self::Amber => Self::Rose,
            Self::Rose => Self::Violet,
            Self::Violet => Self::Slate,
            Self::Slate => Self::Blue,
        }
    }
}

/// Collapsible, color-coded Tab Group scoped to a Workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabGroup {
    pub id: TabGroupId,
    pub workspace_id: WorkspaceId,
    pub name: String,
    pub color: TabGroupColor,
    pub collapsed: bool,
}

impl TabGroup {
    #[must_use]
    pub fn new(
        id: u32,
        workspace_id: WorkspaceId,
        name: impl Into<String>,
        color: TabGroupColor,
    ) -> Self {
        Self {
            id: TabGroupId(id),
            workspace_id,
            name: name.into(),
            color,
            collapsed: false,
        }
    }
}

/// Split View divider layout orientation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SplitOrientation {
    /// Side-by-side left/right panes (`Ctrl+Alt+V`).
    #[default]
    Horizontal,
    /// Stacked top/bottom panes (`Ctrl+Alt+H`).
    Vertical,
}

/// Which pane in Split View currently owns address bar, navigation, zoom, and `Ctrl+F`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SplitPane {
    #[default]
    Primary,
    Secondary,
}

/// Dual-pane Split View state machine.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SplitViewState {
    pub primary: TabId,
    pub secondary: TabId,
    pub orientation: SplitOrientation,
    /// Fraction (`0.25..=0.75`) allocated to the primary pane.
    pub ratio: f32,
    pub focused: SplitPane,
}

impl SplitViewState {
    #[must_use]
    pub fn new(primary: TabId, secondary: TabId, orientation: SplitOrientation) -> Option<Self> {
        if primary == secondary {
            return None;
        }
        Some(Self {
            primary,
            secondary,
            orientation,
            ratio: 0.5,
            focused: SplitPane::Primary,
        })
    }

    #[must_use]
    pub const fn active_tab_id(&self) -> TabId {
        match self.focused {
            SplitPane::Primary => self.primary,
            SplitPane::Secondary => self.secondary,
        }
    }

    #[must_use]
    pub const fn inactive_tab_id(&self) -> TabId {
        match self.focused {
            SplitPane::Primary => self.secondary,
            SplitPane::Secondary => self.primary,
        }
    }

    #[must_use]
    pub const fn contains(&self, tab_id: TabId) -> bool {
        self.primary.raw() == tab_id.raw() || self.secondary.raw() == tab_id.raw()
    }

    pub const fn focus_tab(&mut self, tab_id: TabId) -> bool {
        if self.primary.raw() == tab_id.raw() {
            self.focused = SplitPane::Primary;
            true
        } else if self.secondary.raw() == tab_id.raw() {
            self.focused = SplitPane::Secondary;
            true
        } else {
            false
        }
    }

    pub fn swap_panes(&mut self) {
        std::mem::swap(&mut self.primary, &mut self.secondary);
        self.focused = match self.focused {
            SplitPane::Primary => SplitPane::Secondary,
            SplitPane::Secondary => SplitPane::Primary,
        };
    }

    pub const fn toggle_orientation(&mut self) {
        self.orientation = match self.orientation {
            SplitOrientation::Horizontal => SplitOrientation::Vertical,
            SplitOrientation::Vertical => SplitOrientation::Horizontal,
        };
    }

    pub fn set_ratio(&mut self, ratio: f32) {
        self.ratio = ratio.clamp(0.25, 0.75);
    }

    /// Returns the surviving tab when the split is closed or one pane is detached.
    #[must_use]
    pub const fn surviving_tab_after_close(&self, closed_tab: TabId) -> TabId {
        if self.primary.raw() == closed_tab.raw() {
            self.secondary
        } else {
            self.primary
        }
    }
}

/// Pure state machine for Zen Glance (quick modal link preview using a single pooled WebView2).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GlanceState {
    pub active_url: Option<String>,
    pub title: String,
}

impl GlanceState {
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.active_url.is_some()
    }

    pub fn open(&mut self, url: impl Into<String>) {
        let url = url.into();
        self.title.clone_from(&url);
        self.active_url = Some(url);
    }

    /// Closes Glance without promoting — caller MUST release/destroy the pooled controller immediately.
    pub fn close_and_release(&mut self) -> bool {
        let was_open = self.active_url.take().is_some();
        self.title.clear();
        was_open
    }

    /// Promotes the Glance preview into a full browser tab URL and closes the preview.
    pub fn promote_to_tab(&mut self) -> Option<String> {
        self.title.clear();
        self.active_url.take()
    }
}

/// Entry stored in the lightweight `Ctrl+Shift+T` closed-tab / closed-group stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClosedEntry {
    Tab(TabMeta),
    Group { group: TabGroup, tabs: Vec<TabMeta> },
}

/// Bounded undo stack for `Ctrl+Shift+T` keeping only lightweight metadata (0 WebView2 RAM).
#[derive(Debug, Default, Clone)]
pub struct ClosedTabStack {
    entries: Vec<ClosedEntry>,
}

impl ClosedTabStack {
    pub fn push_tab(&mut self, mut tab: TabMeta) {
        tab.memory_state = TabMemoryState::Discarded;
        tab.pinned = false;
        tab.essential = false;
        tab.is_audible = false;
        tab.has_active_download = false;
        self.entries.push(ClosedEntry::Tab(tab));
        self.trim();
    }

    pub fn push_group(&mut self, group: TabGroup, mut tabs: Vec<TabMeta>) {
        if tabs.is_empty() {
            return;
        }
        for t in &mut tabs {
            t.memory_state = TabMemoryState::Discarded;
            t.pinned = false;
            t.essential = false;
            t.is_audible = false;
            t.has_active_download = false;
        }
        self.entries.push(ClosedEntry::Group { group, tabs });
        self.trim();
    }

    pub fn pop(&mut self) -> Option<ClosedEntry> {
        self.entries.pop()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn trim(&mut self) {
        while self.entries.len() > MAX_CLOSED_STACK {
            self.entries.remove(0);
        }
    }
}

/// Serializable metadata persisting Workspaces and Tab Groups in `velo.db`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkspaceSessionMeta {
    pub workspaces: Vec<Workspace>,
    pub active_workspace: WorkspaceId,
    pub groups: Vec<TabGroup>,
}

/// Computes which tabs belong to departed Workspaces and should immediately be demoted
/// (`IsVisible = FALSE` + `LOW` memory target + suspend queue), skipping Essentials and
/// protected tabs (audible / downloading / pinned).
#[must_use]
pub fn tabs_to_demote_on_workspace_switch(
    tabs: &[TabMeta],
    new_workspace: WorkspaceId,
) -> Vec<TabId> {
    tabs.iter()
        .filter(|t| {
            t.target.is_web()
                && !t.essential
                && t.workspace_id != new_workspace
                && !t.is_protected_from_sleep()
                && t.memory_state != TabMemoryState::Discarded
        })
        .map(|t| t.id)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lazy_essentials_start_discarded_without_webview_allocation() {
        let mut ess = TabMeta::new("https://mail.google.com");
        ess.essential = true;
        // Essentials MUST start Discarded (0 MB WebView2) until user clicks them.
        assert_eq!(ess.memory_state, TabMemoryState::Discarded);
        // Switching workspace must never demote a shared Essential tab.
        let demoted = tabs_to_demote_on_workspace_switch(&[ess], WorkspaceId(2));
        assert_eq!(demoted.len(), 0);
    }

    #[test]
    fn workspace_switch_demotes_only_departed_unprotected_live_tabs() {
        let mut ws1_normal = TabMeta::new("https://docs.rs");
        ws1_normal.workspace_id = WorkspaceId(1);
        ws1_normal.memory_state = TabMemoryState::Active;

        let mut ws1_audible = TabMeta::new("https://music.youtube.com");
        ws1_audible.workspace_id = WorkspaceId(1);
        ws1_audible.memory_state = TabMemoryState::Active;
        ws1_audible.is_audible = true;

        let mut ws1_discarded = TabMeta::new("https://example.com");
        ws1_discarded.workspace_id = WorkspaceId(1);
        ws1_discarded.memory_state = TabMemoryState::Discarded;

        let mut ws2_live = TabMeta::new("https://github.com");
        ws2_live.workspace_id = WorkspaceId(2);
        ws2_live.memory_state = TabMemoryState::Active;

        let tabs = vec![ws1_normal.clone(), ws1_audible, ws1_discarded, ws2_live];
        let demoted = tabs_to_demote_on_workspace_switch(&tabs, WorkspaceId(2));
        assert_eq!(demoted, vec![ws1_normal.id]);
    }

    #[test]
    fn tab_group_collapse_and_closed_stack_reopen_in_lifo_order() {
        let mut group = TabGroup::new(1, WorkspaceId::DEFAULT, "Research", TabGroupColor::Blue);
        assert!(!group.collapsed);
        group.collapsed = true;
        assert!(group.collapsed);

        let mut stack = ClosedTabStack::default();
        let t1 = TabMeta::new("https://rust-lang.org");
        let t2 = TabMeta::new("https://crates.io");
        let t3 = TabMeta::new("https://docs.rs");
        stack.push_tab(t1);
        stack.push_group(group.clone(), vec![t2, t3]);
        assert_eq!(stack.len(), 2);

        match stack.pop() {
            Some(ClosedEntry::Group { group: g, tabs }) => {
                assert_eq!(g.name, "Research");
                assert_eq!(tabs.len(), 2);
                assert!(
                    tabs.iter()
                        .all(|t| t.memory_state == TabMemoryState::Discarded)
                );
            }
            other => panic!("expected ClosedEntry::Group, got {other:?}"),
        }
        assert!(matches!(stack.pop(), Some(ClosedEntry::Tab(_))));
        assert!(stack.is_empty());
    }

    #[test]
    fn split_view_focus_swap_and_glance_release_lifecycle() {
        let a = TabId::next();
        let b = TabId::next();
        assert!(SplitViewState::new(a, a, SplitOrientation::Horizontal).is_none());

        let mut split = SplitViewState::new(a, b, SplitOrientation::Horizontal)
            .unwrap_or_else(|| unreachable!());
        assert_eq!(split.active_tab_id(), a);
        assert_eq!(split.inactive_tab_id(), b);

        assert!(split.focus_tab(b));
        assert_eq!(split.active_tab_id(), b);
        split.swap_panes();
        assert_eq!(split.primary, b);
        assert_eq!(split.secondary, a);
        assert_eq!(split.surviving_tab_after_close(b), a);

        split.set_ratio(0.95);
        assert!((split.ratio - 0.75).abs() < 0.001);

        let mut glance = GlanceState::default();
        assert!(!glance.is_open());
        glance.open("https://vercel.com/docs");
        assert!(glance.is_open());
        assert!(glance.close_and_release());
        assert!(!glance.is_open());
        assert!(!glance.close_and_release());

        glance.open("https://github.com/heroartz/rust-browser");
        assert_eq!(
            glance.promote_to_tab().as_deref(),
            Some("https://github.com/heroartz/rust-browser")
        );
        assert!(!glance.is_open());
    }
}
