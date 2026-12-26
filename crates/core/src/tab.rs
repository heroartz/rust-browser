use crate::config::SuspensionPolicy;
use crate::page::{InternalPage, PageTarget};
use crate::workspace::{TabGroupId, WorkspaceId};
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
    /// Shared Zen Essential tab displayed as a compact icon tile across ALL Workspaces.
    /// Always lazy-initialized on first click (0 MB WebView2 at startup).
    #[serde(default)]
    pub essential: bool,
    /// Workspace (Space) owning this tab (ignored when `essential == true`).
    #[serde(default)]
    pub workspace_id: WorkspaceId,
    /// Optional Chrome-style collapsible Tab Group membership.
    #[serde(default)]
    pub group_id: Option<TabGroupId>,
    pub memory_state: TabMemoryState,
    pub scroll_y: u32,
    /// Monotonic seconds elapsed since process start when this tab was last active.
    #[serde(default)]
    pub last_active_secs: u64,
    /// True while WebView2 reports audio/video playback in this tab (exempt from auto-sleep).
    #[serde(skip)]
    pub is_audible: bool,
    /// True when the user muted this tab's audio output.
    #[serde(skip)]
    pub is_muted: bool,
    /// True while this tab has an active file download (exempt from auto-sleep).
    #[serde(skip)]
    pub has_active_download: bool,
    /// True if this tab's WebView2 renderer/GPU process crashed (shows safe in-tab reload UI).
    #[serde(skip)]
    pub crashed: bool,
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
            essential: false,
            workspace_id: WorkspaceId::DEFAULT,
            group_id: None,
            memory_state: TabMemoryState::Discarded,
            scroll_y: 0,
            last_active_secs: 0,
            is_audible: false,
            is_muted: false,
            has_active_download: false,
            crashed: false,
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
        self.crashed = false;
        self.is_audible = false;
    }

    /// Marks this tab as recently interacted with at `now_secs`.
    pub const fn touch(&mut self, now_secs: u64) {
        self.last_active_secs = now_secs;
    }

    /// Returns `true` when this tab is protected from automatic suspension/discarding.
    #[must_use]
    pub const fn is_protected_from_sleep(&self) -> bool {
        self.pinned || self.essential || self.is_audible || self.has_active_download
    }
}

/// Action recommended by the three-stage hybrid suspension & pressure evaluator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuspensionAction {
    /// Stage 1: invoke WebView2 `MemoryUsageTargetLevel::LOW` + `TrySuspend`.
    SoftSuspend(TabId),
    /// Stage 2/3: tear down WebView2 controller completely and retain only metadata.
    Discard(TabId),
}

/// Real-time OS physical RAM pressure driving transparent background tab reclamation
/// without imposing any artificial hard cap on how many tabs a user may open.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MemoryPressure {
    #[default]
    Normal,
    Moderate,
    Critical,
}

/// Dynamic Memory Pressure evaluator (2–4 GB RAM safe, zero artificial tab count bans):
/// - `Normal`: honors standard idle timeouts
/// - `Moderate`: accelerates `TrySuspend` (30s) and discards long-idle (>3m) unprotected tabs
/// - `Critical`: immediately Hard-Discards (`Close()` -> 0 MB) all unprotected passive tabs
///   (LRU-ordered) while strictly preserving visible tabs, Split View panes, audible tabs,
///   active downloads, and pinned/essential tabs.
#[must_use]
pub fn evaluate_dynamic_memory_pressure(
    tabs: &[TabMeta],
    visible_tab_ids: &[TabId],
    now_secs: u64,
    policy: SuspensionPolicy,
    pressure: MemoryPressure,
) -> Vec<SuspensionAction> {
    let mut actions = Vec::new();

    if pressure == MemoryPressure::Critical {
        let mut victims: Vec<&TabMeta> = tabs
            .iter()
            .filter(|t| {
                !visible_tab_ids.contains(&t.id)
                    && t.target.is_web()
                    && !t.is_protected_from_sleep()
                    && t.memory_state != TabMemoryState::Discarded
            })
            .collect();
        victims.sort_by_key(|t| t.last_active_secs);
        for v in victims {
            actions.push(SuspensionAction::Discard(v.id));
        }
        return actions;
    }

    let effective_soft = match pressure {
        MemoryPressure::Normal => policy.soft_suspend_after_secs,
        MemoryPressure::Moderate => policy.soft_suspend_after_secs.min(30),
        MemoryPressure::Critical => 0,
    };
    let effective_discard = match pressure {
        MemoryPressure::Normal => policy.discard_after_secs,
        MemoryPressure::Moderate => policy.discard_after_secs.min(180),
        MemoryPressure::Critical => 0,
    };

    for tab in tabs {
        if visible_tab_ids.contains(&tab.id)
            || tab.is_protected_from_sleep()
            || !tab.target.is_web()
        {
            continue;
        }
        let idle_secs = now_secs.saturating_sub(tab.last_active_secs);
        match tab.memory_state {
            TabMemoryState::Active => {
                if idle_secs >= effective_discard {
                    actions.push(SuspensionAction::Discard(tab.id));
                } else if idle_secs >= effective_soft {
                    actions.push(SuspensionAction::SoftSuspend(tab.id));
                }
            }
            TabMemoryState::SoftSleep => {
                if idle_secs >= effective_discard {
                    actions.push(SuspensionAction::Discard(tab.id));
                }
            }
            TabMemoryState::Discarded => {}
        }
    }

    actions
}

/// Evaluates all tabs against `SuspensionPolicy` (idle time + max-live-tab cap + RAM pressure)
/// and returns due Stage 1 / Stage 2 / Stage 3 actions, protecting active, pinned, audible,
/// and actively downloading tabs.
#[must_use]
pub fn evaluate_suspension(
    tabs: &[TabMeta],
    active_tab_id: Option<TabId>,
    now_secs: u64,
    policy: SuspensionPolicy,
) -> Vec<SuspensionAction> {
    evaluate_suspension_with_pressure(tabs, active_tab_id, now_secs, policy, 0)
}

/// Full three-stage suspension evaluator accounting for live tab budget and total RAM pressure (MB).
#[must_use]
pub fn evaluate_suspension_with_pressure(
    tabs: &[TabMeta],
    active_tab_id: Option<TabId>,
    now_secs: u64,
    policy: SuspensionPolicy,
    total_ram_mb: u64,
) -> Vec<SuspensionAction> {
    let visible = active_tab_id.as_slice();
    evaluate_suspension_for_visible(tabs, visible, now_secs, policy, total_ram_mb)
}

/// Evaluates suspension while protecting every visible pane in `visible_tab_ids` (e.g. both Split View panes).
#[must_use]
pub fn evaluate_suspension_for_visible(
    tabs: &[TabMeta],
    visible_tab_ids: &[TabId],
    now_secs: u64,
    policy: SuspensionPolicy,
    total_ram_mb: u64,
) -> Vec<SuspensionAction> {
    let mut actions = Vec::new();
    let mut discarded_ids = Vec::new();

    // Stage 1 & Stage 2: time-based soft sleep and discard.
    for tab in tabs {
        if visible_tab_ids.contains(&tab.id)
            || tab.is_protected_from_sleep()
            || !tab.target.is_web()
        {
            continue;
        }

        let idle_secs = now_secs.saturating_sub(tab.last_active_secs);

        match tab.memory_state {
            TabMemoryState::Active => {
                if idle_secs >= policy.discard_after_secs {
                    actions.push(SuspensionAction::Discard(tab.id));
                    discarded_ids.push(tab.id);
                } else if idle_secs >= policy.soft_suspend_after_secs {
                    actions.push(SuspensionAction::SoftSuspend(tab.id));
                }
            }
            TabMemoryState::SoftSleep => {
                if idle_secs >= policy.discard_after_secs {
                    actions.push(SuspensionAction::Discard(tab.id));
                    discarded_ids.push(tab.id);
                }
            }
            TabMemoryState::Discarded => {}
        }
    }

    // Stage 3: cap concurrent live WebView2 instances & relieve high RAM pressure by
    // discarding least-recently-used eligible background tabs first.
    let live_remaining = tabs
        .iter()
        .filter(|t| {
            t.target.is_web()
                && t.memory_state != TabMemoryState::Discarded
                && !discarded_ids.contains(&t.id)
        })
        .count();

    let over_tab_cap = live_remaining.saturating_sub(policy.max_live_tabs.max(1));
    let under_ram_pressure = policy.ram_pressure_mb > 0 && total_ram_mb >= policy.ram_pressure_mb;

    let extra_discards_needed = if over_tab_cap > 0 {
        over_tab_cap
    } else {
        usize::from(under_ram_pressure && live_remaining > 1)
    };

    if extra_discards_needed > 0 {
        let mut candidates: Vec<&TabMeta> = tabs
            .iter()
            .filter(|t| {
                !visible_tab_ids.contains(&t.id)
                    && t.target.is_web()
                    && !t.is_protected_from_sleep()
                    && t.memory_state != TabMemoryState::Discarded
                    && !discarded_ids.contains(&t.id)
            })
            .collect();
        // Evict least-recently-active tabs first.
        candidates.sort_by_key(|t| t.last_active_secs);

        for victim in candidates.into_iter().take(extra_discards_needed) {
            // Upgrade any queued SoftSuspend for the same tab into a Discard.
            actions.retain(|a| *a != SuspensionAction::SoftSuspend(victim.id));
            actions.push(SuspensionAction::Discard(victim.id));
        }
    }

    actions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hybrid_suspension_triggers_stage1_then_stage2_and_skips_protected() {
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

        let mut audible = TabMeta::new("https://music.youtube.com");
        audible.memory_state = TabMemoryState::Active;
        audible.is_audible = true;
        audible.last_active_secs = 0;

        let mut downloading = TabMeta::new("https://releases.ubuntu.com");
        downloading.memory_state = TabMemoryState::Active;
        downloading.has_active_download = true;
        downloading.last_active_secs = 0;

        let tabs = vec![
            active.clone(),
            idle_soft.clone(),
            idle_discard.clone(),
            pinned,
            audible,
            downloading,
        ];

        let at_250 = evaluate_suspension(&tabs, Some(active.id), 250, policy);
        assert_eq!(at_250, vec![SuspensionAction::SoftSuspend(idle_soft.id)]);

        let at_1250 = evaluate_suspension(&tabs, Some(active.id), 1250, policy);
        assert_eq!(
            at_1250,
            vec![
                SuspensionAction::Discard(idle_soft.id),
                SuspensionAction::Discard(idle_discard.id),
            ]
        );
    }

    #[test]
    fn stage3_discards_lru_when_exceeding_eco_live_tab_budget() {
        let policy = SuspensionPolicy::default().eco_effective(); // max_live_tabs = 4
        let mut tabs = Vec::new();
        for i in 0..7_u64 {
            let mut t = TabMeta::new(format!("https://site{i}.example.com"));
            t.memory_state = TabMemoryState::Active;
            t.last_active_secs = 100 + i;
            tabs.push(t);
        }
        let active_id = tabs[6].id;
        // Elapsed only 10s (below soft-suspend), but 7 live > 4 cap -> 3 oldest evicted.
        let actions = evaluate_suspension_with_pressure(&tabs, Some(active_id), 116, policy, 400);
        assert_eq!(
            actions,
            vec![
                SuspensionAction::Discard(tabs[0].id),
                SuspensionAction::Discard(tabs[1].id),
                SuspensionAction::Discard(tabs[2].id),
            ]
        );

        // Both Split View panes stay protected from hard discard even when oldest.
        let split_visible = [tabs[0].id, tabs[6].id];
        let actions_split =
            evaluate_suspension_for_visible(&tabs, &split_visible, 116, policy, 400);
        assert_eq!(
            actions_split,
            vec![
                SuspensionAction::Discard(tabs[1].id),
                SuspensionAction::Discard(tabs[2].id),
                SuspensionAction::Discard(tabs[3].id),
            ]
        );
    }

    #[test]
    fn dynamic_memory_pressure_reclaims_under_moderate_and_critical_while_protecting_active_media()
    {
        let policy = SuspensionPolicy::default();

        let mut active = TabMeta::new("https://active.example.com");
        active.memory_state = TabMemoryState::Active;
        active.last_active_secs = 200;

        let mut split_pane = TabMeta::new("https://split.example.com");
        split_pane.memory_state = TabMemoryState::Active;
        split_pane.last_active_secs = 150;

        let mut audible = TabMeta::new("https://music.example.com");
        audible.memory_state = TabMemoryState::Active;
        audible.is_audible = true;
        audible.last_active_secs = 10;

        let mut downloading = TabMeta::new("https://dl.example.com");
        downloading.memory_state = TabMemoryState::Active;
        downloading.has_active_download = true;
        downloading.last_active_secs = 10;

        let mut old_bg = TabMeta::new("https://old.example.com");
        old_bg.memory_state = TabMemoryState::Active;
        old_bg.last_active_secs = 100;

        let mut recent_bg = TabMeta::new("https://recent.example.com");
        recent_bg.memory_state = TabMemoryState::Active;
        recent_bg.last_active_secs = 175;

        let tabs = vec![
            active.clone(),
            split_pane.clone(),
            audible,
            downloading,
            old_bg.clone(),
            recent_bg.clone(),
        ];
        let visible = [active.id, split_pane.id];

        assert_eq!(
            evaluate_dynamic_memory_pressure(&tabs, &visible, 210, policy, MemoryPressure::Normal)
                .len(),
            0
        );
        assert_eq!(
            evaluate_dynamic_memory_pressure(
                &tabs,
                &visible,
                210,
                policy,
                MemoryPressure::Moderate
            ),
            vec![
                SuspensionAction::SoftSuspend(old_bg.id),
                SuspensionAction::SoftSuspend(recent_bg.id),
            ]
        );
        assert_eq!(
            evaluate_dynamic_memory_pressure(
                &tabs,
                &visible,
                210,
                policy,
                MemoryPressure::Critical
            ),
            vec![
                SuspensionAction::Discard(old_bg.id),
                SuspensionAction::Discard(recent_bg.id),
            ]
        );
    }
}
