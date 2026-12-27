use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::Duration;

/// Browser chrome layout mode: Zen vertical sidebar or Classic Chrome-style top tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LayoutMode {
    /// Left vertical collapsible sidebar (`236px` / `52px`) inspired by Zen Browser.
    #[default]
    ZenSidebar,
    /// Classic two-row top tab strip + pill omnibox toolbar inspired by Chrome.
    ClassicTop,
}

/// Visual theme mode following Zen / Geist Design System tokens (browser chrome only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ThemeMode {
    /// Default dark charcoal browser chrome.
    #[default]
    Dark,
    /// Soft light browser chrome.
    Light,
}

/// Controls what `prefers-color-scheme` Velo advertises to websites inside WebView2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WebThemePreference {
    /// Standard default website appearance (`light`) — Velo's dark chrome never forces dark mode on sites.
    #[default]
    Light,
    /// Follow Windows system dark/light preference (`auto`).
    System,
    /// Match Velo's own browser chrome theme (`Dark` or `Light`).
    MatchBrowser,
}

/// Resolved color scheme passed down to the render engine (`WebView2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebColorScheme {
    Light,
    Dark,
    Auto,
}

/// Hardware-aware performance profile ("Patates PC" / Eco optimization mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PerformanceProfile {
    /// Automatically activates Eco mode on low-spec hardware (`<= 8 GB RAM` or `<= 4 logical cores`).
    #[default]
    Auto,
    /// Forces Eco / Low-Hardware mode (disables animations & DWM extras, aggressive tab sleep/discard).
    Eco,
    /// Standard full-visuals mode with smooth micro-animations and relaxed tab budgets.
    Standard,
}

/// Controls what tabs open when Velo launches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum StartupBehavior {
    /// Always start cleanly with a single `velo://newtab` (default for zero-leak clean launches).
    #[default]
    NewTab,
    /// Restore tabs from the previous session lazily (background tabs stay discarded until clicked).
    RestoreSession,
}

/// Persisted main window placement for multi-monitor & DPI-safe restoration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowBoundsConfig {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
}

/// Three-stage hybrid tab suspension & memory pressure policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuspensionPolicy {
    /// Stage 1: Native WebView2 `TrySuspend` threshold in seconds (default: 3 min).
    pub soft_suspend_after_secs: u64,
    /// Stage 2: Full WebView2 teardown / discard threshold in seconds (default: 20 min).
    pub discard_after_secs: u64,
    /// Stage 3: Max concurrent live WebView2 tabs before LRU background tabs are auto-discarded.
    #[serde(default = "default_max_live_tabs")]
    pub max_live_tabs: usize,
    /// Stage 3: Total RAM pressure threshold (MB) above which LRU background tabs are discarded.
    #[serde(default = "default_ram_pressure_mb")]
    pub ram_pressure_mb: u64,
}

const fn default_max_live_tabs() -> usize {
    10
}

const fn default_ram_pressure_mb() -> u64 {
    1400
}

impl Default for SuspensionPolicy {
    fn default() -> Self {
        Self {
            soft_suspend_after_secs: 3 * 60,
            discard_after_secs: 20 * 60,
            max_live_tabs: default_max_live_tabs(),
            ram_pressure_mb: default_ram_pressure_mb(),
        }
    }
}

impl SuspensionPolicy {
    /// Aggressive low-hardware ("Patates PC" / Eco) suspension budgets:
    /// 45s soft sleep, 5m discard, max 4 live WebView2 tabs, 700 MB pressure ceiling.
    #[must_use]
    pub const fn eco_effective(self) -> Self {
        let soft = if self.soft_suspend_after_secs < 45 {
            self.soft_suspend_after_secs
        } else {
            45
        };
        let discard = if self.discard_after_secs < 5 * 60 {
            self.discard_after_secs
        } else {
            5 * 60
        };
        let max_live = if self.max_live_tabs < 4 {
            self.max_live_tabs
        } else {
            4
        };
        let ram_cap = if self.ram_pressure_mb < 700 {
            self.ram_pressure_mb
        } else {
            700
        };
        Self {
            soft_suspend_after_secs: soft,
            discard_after_secs: discard,
            max_live_tabs: max_live,
            ram_pressure_mb: ram_cap,
        }
    }

    #[must_use]
    pub const fn soft_suspend_duration(&self) -> Duration {
        Duration::from_secs(self.soft_suspend_after_secs)
    }

    #[must_use]
    pub const fn discard_duration(&self) -> Duration {
        Duration::from_secs(self.discard_after_secs)
    }
}

/// Configured default search engine for non-URL omnibox queries.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SearchEngine {
    #[default]
    Google,
    DuckDuckGo,
    Kagi,
    Custom(String),
}

impl SearchEngine {
    #[must_use]
    pub fn search_url(&self, query: &str) -> String {
        let encoded = url_encode_query(query);
        match self {
            Self::Google => format!("https://www.google.com/search?q={encoded}"),
            Self::DuckDuckGo => format!("https://duckduckgo.com/?q={encoded}"),
            Self::Kagi => format!("https://kagi.com/search?q={encoded}"),
            Self::Custom(template) => template.replace("{q}", &encoded),
        }
    }

    /// The engine whose result page velo-web can draw. Google and the regular DuckDuckGo
    /// page build their results with scripts velo-web cannot run yet and would stay blank.
    #[must_use]
    pub fn for_velo_web(&self) -> Self {
        match self {
            Self::Google | Self::DuckDuckGo => {
                Self::Custom(String::from("https://html.duckduckgo.com/html/?q={q}"))
            }
            Self::Kagi | Self::Custom(_) => self.clone(),
        }
    }
}

/// Minimal percent-encoding for omnibox search queries.
fn url_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            b' ' => out.push('+'),
            other => {
                use std::fmt::Write as _;
                let _ = write!(out, "%{other:02X}");
            }
        }
    }
    out
}

/// Top-level browser configuration persisted under `%LOCALAPPDATA%\Velo\` (or `Velo-Dev` in debug).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppConfig {
    pub theme: ThemeMode,
    #[serde(default)]
    pub web_theme: WebThemePreference,
    #[serde(default)]
    pub layout: LayoutMode,
    #[serde(default)]
    pub startup_behavior: StartupBehavior,
    #[serde(default)]
    pub performance_profile: PerformanceProfile,
    pub homepage: String,
    pub adblock_enabled: bool,
    pub show_metrics_badge: bool,
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
    #[serde(default = "default_renderer_process_limit")]
    pub renderer_process_limit: u32,
    pub suspension: SuspensionPolicy,
    pub search_engine: SearchEngine,
    #[serde(default)]
    pub window_bounds: Option<WindowBoundsConfig>,
    /// Saved Zen vertical sidebar width in logical pixels (`180..=360`).
    #[serde(default = "default_sidebar_width")]
    pub sidebar_width: u16,
    /// Shows the ultra-slim Chrome-style Bookmarks Bar (`Ctrl+Shift+B`).
    #[serde(default)]
    pub show_bookmarks_bar: bool,
    /// Compact Mode (`Alt+C`): hides sidebar & top chrome until mouse hits the edge.
    #[serde(default)]
    pub compact_mode: bool,
    /// Domain-scoped zoom levels in integer percent (`50..=300`, omitted when `100`).
    #[serde(default)]
    pub site_zoom_percents: BTreeMap<String, u16>,
    /// Blocks third-party cookies by default inside Incognito / Private windows.
    #[serde(default = "default_true")]
    pub block_third_party_cookies_in_private: bool,
}

impl AppConfig {
    /// Computes the resolved color scheme to send to WebView2 without forcing dark mode
    /// onto websites when `web_theme` is `Light` (default).
    #[must_use]
    pub const fn effective_web_color_scheme(&self) -> WebColorScheme {
        match self.web_theme {
            WebThemePreference::Light => WebColorScheme::Light,
            WebThemePreference::System => WebColorScheme::Auto,
            WebThemePreference::MatchBrowser => match self.theme {
                ThemeMode::Dark => WebColorScheme::Dark,
                ThemeMode::Light => WebColorScheme::Light,
            },
        }
    }

    /// Resolves whether Eco ("Patates PC" / Low-Hardware) optimizations are active given
    /// the detected hardware low-spec flag.
    #[must_use]
    pub const fn is_eco_active(&self, hardware_is_low_spec: bool) -> bool {
        match self.performance_profile {
            PerformanceProfile::Eco => true,
            PerformanceProfile::Standard => false,
            PerformanceProfile::Auto => hardware_is_low_spec,
        }
    }

    /// Returns the effective suspension policy tightened automatically in Eco mode.
    #[must_use]
    pub const fn effective_suspension_policy(
        &self,
        hardware_is_low_spec: bool,
    ) -> SuspensionPolicy {
        if self.is_eco_active(hardware_is_low_spec) {
            self.suspension.eco_effective()
        } else {
            self.suspension
        }
    }

    /// Adaptive WebView2 renderer process cap based on physical RAM & CPU cores:
    /// - `<= 4 GB RAM` or `<= 2 logical cores` (or Eco mode): capped at `2` to keep 2–4 GB PCs smooth
    /// - `> 4 GB RAM` and `> 2 cores`: relaxed user-configured limit (`2..=8`)
    #[must_use]
    pub const fn effective_renderer_limit_for_hardware(
        &self,
        total_ram_mb: u64,
        logical_cores: usize,
    ) -> u32 {
        let ultra_low = total_ram_mb <= 4096 || logical_cores <= 2;
        if ultra_low || self.is_eco_active(total_ram_mb <= 8192 || logical_cores <= 4) {
            if self.renderer_process_limit == 1 {
                1
            } else {
                2
            }
        } else if self.renderer_process_limit < 2 {
            3
        } else if self.renderer_process_limit > 8 {
            8
        } else {
            self.renderer_process_limit
        }
    }

    /// Derives an isolated Private/Incognito configuration that strictly preserves
    /// the user's UI preferences (`layout`, `theme`, `performance_profile`, `adblock_enabled`,
    /// `search_engine`, `sidebar_width`) while disabling session restore and background updates.
    #[must_use]
    pub fn inherit_for_private(&self) -> Self {
        let mut cloned = self.clone();
        cloned.startup_behavior = StartupBehavior::NewTab;
        cloned.auto_check_updates = false;
        cloned
    }
}

const fn default_true() -> bool {
    true
}

const fn default_renderer_process_limit() -> u32 {
    2
}

const fn default_sidebar_width() -> u16 {
    236
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Dark,
            web_theme: WebThemePreference::Light,
            layout: LayoutMode::ZenSidebar,
            startup_behavior: StartupBehavior::NewTab,
            performance_profile: PerformanceProfile::Auto,
            homepage: String::from("velo://newtab"),
            adblock_enabled: true,
            show_metrics_badge: true,
            auto_check_updates: true,
            renderer_process_limit: default_renderer_process_limit(),
            suspension: SuspensionPolicy::default(),
            search_engine: SearchEngine::default(),
            window_bounds: None,
            sidebar_width: default_sidebar_width(),
            show_bookmarks_bar: false,
            compact_mode: false,
            site_zoom_percents: BTreeMap::new(),
            block_third_party_cookies_in_private: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_search_queries() {
        let url = SearchEngine::Google.search_url("rust webview2 & dwm");
        assert_eq!(url, "https://www.google.com/search?q=rust+webview2+%26+dwm");
        assert_eq!(
            SearchEngine::Google.for_velo_web().search_url("a b"),
            "https://html.duckduckgo.com/html/?q=a+b"
        );
        let custom = SearchEngine::Custom(String::from("https://s.test/?q={q}"));
        assert_eq!(custom.for_velo_web(), custom);
    }

    #[test]
    fn default_suspension_thresholds_match_spec() {
        let policy = SuspensionPolicy::default();
        assert_eq!(policy.soft_suspend_after_secs, 180);
        assert_eq!(policy.discard_after_secs, 1200);
        let eco = policy.eco_effective();
        assert_eq!(eco.soft_suspend_after_secs, 45);
        assert_eq!(eco.max_live_tabs, 4);
    }

    #[test]
    fn default_config_opens_clean_newtab_with_auto_eco() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.startup_behavior, StartupBehavior::NewTab);
        assert_eq!(cfg.homepage, "velo://newtab");
        assert!(cfg.is_eco_active(true));
        assert!(!cfg.is_eco_active(false));
        assert_eq!(cfg.effective_renderer_limit_for_hardware(4096, 2), 2);
        assert_eq!(cfg.effective_renderer_limit_for_hardware(16384, 8), 2);
    }

    #[test]
    fn private_window_inherits_classic_top_layout_and_ui_preferences() {
        let user_cfg = AppConfig {
            layout: LayoutMode::ClassicTop,
            theme: ThemeMode::Light,
            performance_profile: PerformanceProfile::Eco,
            startup_behavior: StartupBehavior::RestoreSession,
            show_bookmarks_bar: true,
            ..AppConfig::default()
        };

        let private_cfg = user_cfg.inherit_for_private();
        assert_eq!(private_cfg.layout, LayoutMode::ClassicTop);
        assert_eq!(private_cfg.theme, ThemeMode::Light);
        assert_eq!(private_cfg.performance_profile, PerformanceProfile::Eco);
        assert!(private_cfg.show_bookmarks_bar);
        assert_eq!(private_cfg.startup_behavior, StartupBehavior::NewTab);
        assert!(!private_cfg.auto_check_updates);
    }
}
