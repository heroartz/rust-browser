use crate::config::SuspensionPolicy;
use crate::page::{InternalPage, PageTarget};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TAB_ID: AtomicU64 = AtomicU64::new(1);

/// Strongly-typed unique identifier for a browser tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TabId(u64);

impl TabId {
    /// Generates a monotonically increasing tab identifier.
    #[must_use]
    pub fn next() -> Self {
        Self(NEXT_TAB_ID.fetch_add(1, Ordering::Relaxed))
    }

    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Two-stage hybrid tab memory lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TabMemoryState {
    /// Visible or active tab using normal memory target level.
    Active,
    /// Stage 1: `MemoryUsageTargetLevel::LOW` + `ICoreWebView2_3::TrySuspend()` applied.
    SoftSleep,
    /// Stage 2 (or uninitialized lazy tab): WebView2 controller completely destroyed (0 MB WebView RAM).
    #[default]
    Discarded,
}

/// Backwards-compatible alias for `TabMemoryState`.
pub type TabLifecycle = TabMemoryState;

/// Lightweight tab metadata retained in RAM even when a tab is discarded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabMeta {
    pub id: TabId,
    pub target: PageTarget,
    pub title: String,
    pub pinned: bool,
    pub memory_state: TabMemoryState,
    pub scroll_y: u32,
    /// Monotonic seconds elapsed since process start when this tab was last active.
    #[serde(default)]
    pub last_active_secs: u64,
}

impl TabMeta {
    /// Creates a new tab targeting a `PageTarget` (`Web` or `Internal`).
    #[must_use]
    pub fn from_target(target: PageTarget) -> Self {
        let title = target.default_title();
        Self {
            id: TabId::next(),
            target,
            title,
            pinned: false,
            memory_state: TabMemoryState::Discarded,
            scroll_y: 0,
            last_active_secs: 0,
        }
    }

    /// Creates a new tab opening `velo://newtab`.
    #[must_use]
    pub fn new_tab() -> Self {
        Self::from_target(PageTarget::Internal(InternalPage::NewTab))
    }

    /// Creates a new web tab targeting the given URL.
    #[must_use]
    pub fn new(url: impl Into<String>) -> Self {
        Self::from_target(PageTarget::Web(url.into()))
    }

    /// Returns the URL string shown in the address bar.
    #[must_use]
    pub fn display_url(&self) -> &str {
        self.target.display_url()
    }

    /// Updates the tab target and resets its title to a clean default for the new target.
    pub fn set_target(&mut self, target: PageTarget) {
        self.title = target.default_title();
        self.target = target;
    }

    /// Marks this tab as recently interacted with at `now_secs`.
    pub const fn touch(&mut self, now_secs: u64) {
        self.last_active_secs = now_secs;
    }
}

/// Action recommended by the two-stage hybrid suspension evaluator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuspensionAction {
    /// Stage 1: invoke WebView2 `MemoryUsageTargetLevel::LOW` + `TrySuspend`.
    SoftSuspend(TabId),
    /// Stage 2: tear down WebView2 controller completely and retain only metadata.
    Discard(TabId),
}

/// Evaluates all tabs against `SuspensionPolicy` and returns due Stage 1 / Stage 2 actions.
#[must_use]
pub fn evaluate_suspension(
    tabs: &[TabMeta],
    active_tab_id: Option<TabId>,
    now_secs: u64,
    policy: SuspensionPolicy,
) -> Vec<SuspensionAction> {
    let mut actions = Vec::new();

    for tab in tabs {
        if Some(tab.id) == active_tab_id || tab.pinned || !tab.target.is_web() {
            continue;
        }

        let idle_secs = now_secs.saturating_sub(tab.last_active_secs);

        match tab.memory_state {
            TabMemoryState::Active => {
                if idle_secs >= policy.discard_after_secs {
                    actions.push(SuspensionAction::Discard(tab.id));
                } else if idle_secs >= policy.soft_suspend_after_secs {
                    actions.push(SuspensionAction::SoftSuspend(tab.id));
                }
            }
            TabMemoryState::SoftSleep => {
                if idle_secs >= policy.discard_after_secs {
                    actions.push(SuspensionAction::Discard(tab.id));
                }
            }
            TabMemoryState::Discarded => {}
        }
    }

    actions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hybrid_suspension_triggers_stage1_then_stage2_and_skips_pinned() {
        let policy = SuspensionPolicy::default();

        let mut active = TabMeta::new("https://vercel.com");
        active.memory_state = TabMemoryState::Active;
        active.last_active_secs = 0;

        let mut idle_soft = TabMeta::new("https://github.com");
        idle_soft.memory_state = TabMemoryState::Active;
        idle_soft.last_active_secs = 10;

        let mut idle_discard = TabMeta::new("https://docs.rs");
        idle_discard.memory_state = TabMemoryState::SoftSleep;
        idle_discard.last_active_secs = 10;

        let mut pinned = TabMeta::new("https://mail.google.com");
        pinned.memory_state = TabMemoryState::Active;
        pinned.pinned = true;
        pinned.last_active_secs = 0;

        let tabs = vec![
            active.clone(),
            idle_soft.clone(),
            idle_discard.clone(),
            pinned,
        ];

        let at_350 = evaluate_suspension(&tabs, Some(active.id), 350, policy);
        assert_eq!(at_350, vec![SuspensionAction::SoftSuspend(idle_soft.id)]);

        let at_1250 = evaluate_suspension(&tabs, Some(active.id), 1250, policy);
        assert_eq!(
            at_1250,
            vec![
                SuspensionAction::Discard(idle_soft.id),
                SuspensionAction::Discard(idle_discard.id),
            ]
        );
    }
}
