use serde::{Deserialize, Serialize};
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

/// Two-stage hybrid tab suspension thresholds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuspensionPolicy {
    /// Stage 1: Native WebView2 `TrySuspend` threshold in seconds (default: 5 min).
    pub soft_suspend_after_secs: u64,
    /// Stage 2: Full WebView2 teardown / discard threshold in seconds (default: 20 min).
    pub discard_after_secs: u64,
}

impl Default for SuspensionPolicy {
    fn default() -> Self {
        Self {
            soft_suspend_after_secs: 5 * 60,
            discard_after_secs: 20 * 60,
        }
    }
}

impl SuspensionPolicy {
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

/// Top-level browser configuration persisted under `%LOCALAPPDATA%\Velo\`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppConfig {
    pub theme: ThemeMode,
    #[serde(default)]
    pub web_theme: WebThemePreference,
    #[serde(default)]
    pub layout: LayoutMode,
    pub homepage: String,
    pub adblock_enabled: bool,
    pub show_metrics_badge: bool,
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
    #[serde(default = "default_renderer_process_limit")]
    pub renderer_process_limit: u32,
    pub suspension: SuspensionPolicy,
    pub search_engine: SearchEngine,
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
}

const fn default_true() -> bool {
    true
}

const fn default_renderer_process_limit() -> u32 {
    2
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Dark,
            web_theme: WebThemePreference::Light,
            layout: LayoutMode::ZenSidebar,
            homepage: String::from("https://www.google.com"),
            adblock_enabled: true,
            show_metrics_badge: true,
            auto_check_updates: true,
            renderer_process_limit: default_renderer_process_limit(),
            suspension: SuspensionPolicy::default(),
            search_engine: SearchEngine::default(),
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
    }

    #[test]
    fn default_suspension_thresholds_match_spec() {
        let policy = SuspensionPolicy::default();
        assert_eq!(policy.soft_suspend_after_secs, 300);
        assert_eq!(policy.discard_after_secs, 1200);
    }
}
