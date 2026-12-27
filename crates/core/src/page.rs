//! Page routing domain types (`PageTarget`, `InternalPage`) and smart omnibox
//! input resolver (`resolve_input`).

use crate::config::SearchEngine;
use serde::{Deserialize, Serialize};

/// Built-in Vercel/Geist native `iced` pages rendered with zero WebView2 RAM overhead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InternalPage {
    NewTab,
    History,
    Bookmarks,
    Downloads,
    Extensions,
    Settings,
    About,
}

impl InternalPage {
    /// Canonical `velo://` URL representation displayed in the address bar.
    #[must_use]
    pub const fn as_url(self) -> &'static str {
        match self {
            Self::NewTab => "velo://newtab",
            Self::History => "velo://history",
            Self::Bookmarks => "velo://bookmarks",
            Self::Downloads => "velo://downloads",
            Self::Extensions => "velo://extensions",
            Self::Settings => "velo://settings",
            Self::About => "velo://about",
        }
    }

    /// Default tab title for this internal page.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::NewTab => "New Tab",
            Self::History => "History",
            Self::Bookmarks => "Bookmarks",
            Self::Downloads => "Downloads",
            Self::Extensions => "Extensions",
            Self::Settings => "Settings",
            Self::About => "About Velo",
        }
    }

    /// Parses an internal URL (`velo://`, `app://`, `about:`), case-insensitively.
    ///
    /// Every `velo://` and `about:` address resolves to a page, so a mistyped one opens the
    /// new tab page instead of reaching the network or a search engine.
    #[must_use]
    pub fn from_url(input: &str) -> Option<Self> {
        let normalized = input.trim().trim_end_matches('/').to_ascii_lowercase();
        if let Some(page) = Self::from_normalized(&normalized) {
            return Some(page);
        }
        (normalized.starts_with("velo:") || normalized.starts_with("about:"))
            .then_some(Self::NewTab)
    }

    fn from_normalized(normalized: &str) -> Option<Self> {
        match normalized {
            "velo://newtab" | "app://newtab" => Some(Self::NewTab),
            "velo://history" | "app://history" | "chrome://history" => Some(Self::History),
            "velo://bookmarks" | "app://bookmarks" | "chrome://bookmarks" => Some(Self::Bookmarks),
            "velo://downloads" | "app://downloads" | "chrome://downloads" => Some(Self::Downloads),
            "velo://extensions" | "app://extensions" | "chrome://extensions" => {
                Some(Self::Extensions)
            }
            "velo://settings" | "app://settings" | "chrome://settings" => Some(Self::Settings),
            "velo://about" | "app://about" | "about:velo" => Some(Self::About),
            _ => None,
        }
    }
}

/// Content target of a browser tab: either a live WebView2 URL or a native `iced` page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PageTarget {
    /// Remote or local HTTP(S) document rendered inside Microsoft Edge WebView2.
    Web(String),
    /// Native `iced` internal page rendered directly on DX12 without WebView2.
    Internal(InternalPage),
}

impl Default for PageTarget {
    fn default() -> Self {
        Self::Internal(InternalPage::NewTab)
    }
}

impl PageTarget {
    /// Returns the URL string suitable for the address bar and persistence.
    #[must_use]
    pub fn display_url(&self) -> &str {
        match self {
            Self::Web(url) => url.as_str(),
            Self::Internal(page) => page.as_url(),
        }
    }

    /// Returns a human-friendly fallback tab title derived from the target.
    #[must_use]
    pub fn default_title(&self) -> String {
        match self {
            Self::Internal(page) => page.title().to_owned(),
            Self::Web(url) => short_host_label(url),
        }
    }

    #[must_use]
    pub const fn is_web(&self) -> bool {
        matches!(self, Self::Web(_))
    }

    #[must_use]
    pub const fn is_internal(&self) -> bool {
        matches!(self, Self::Internal(_))
    }
}

/// Smartly classifies raw user input from the address bar, new tab box, or `Ctrl+K` palette:
/// 1. `velo://newtab`, `velo://settings`, `velo://about` -> `PageTarget::Internal`
/// 2. Explicit `http://` or `https://` URL -> `PageTarget::Web`
/// 3. `localhost`, IPv4, or valid domain (no whitespace) -> `PageTarget::Web` with scheme added
/// 4. Everything else -> search query routed through `search_engine`
#[must_use]
pub fn resolve_input(raw: &str, search_engine: &SearchEngine) -> PageTarget {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return PageTarget::Internal(InternalPage::NewTab);
    }

    if let Some(internal) = InternalPage::from_url(trimmed) {
        return PageTarget::Internal(internal);
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("view-source:")
    {
        return PageTarget::Web(trimmed.to_owned());
    }

    // URLs cannot contain whitespace.
    if !trimmed.chars().any(char::is_whitespace) {
        if is_localhost_or_ipv4(&lower) {
            return PageTarget::Web(format!("http://{trimmed}"));
        }
        if looks_like_domain(&lower) {
            return PageTarget::Web(format!("https://{trimmed}"));
        }
    }

    PageTarget::Web(search_engine.search_url(trimmed))
}

fn is_localhost_or_ipv4(lower: &str) -> bool {
    let host_port = lower.split('/').next().unwrap_or(lower);
    let host = host_port.split(':').next().unwrap_or(host_port);

    if host == "localhost" {
        return true;
    }

    let mut octets = 0_u8;
    for part in host.split('.') {
        if part.is_empty() || part.parse::<u8>().is_err() {
            return false;
        }
        octets += 1;
    }
    octets == 4
}

fn looks_like_domain(lower: &str) -> bool {
    let host_port = lower.split(['/', '?', '#']).next().unwrap_or(lower);
    let (host, port_part) = match host_port.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (host_port, None),
    };

    if let Some(port) = port_part
        && (port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }

    let Some((_, tld)) = host.rsplit_once('.') else {
        return false;
    };

    if tld.len() < 2 || !tld.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }

    !host.starts_with('.')
        && !host.ends_with('.')
        && !host.contains("..")
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
}

fn short_host_label(url: &str) -> String {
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

/// Sanitizes a downloaded file name against path traversal (`..`, `/`, `\`),
/// invalid Windows filename characters (`<>:"|?*`, control chars), trailing dots/spaces,
/// and reserved Windows DOS device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1..9`, `LPT1..9`).
#[must_use]
pub fn sanitize_download_filename(raw: &str) -> String {
    // Strip any directory components first.
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();

    let mut cleaned = String::with_capacity(base.len());
    for ch in base.chars() {
        if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }

    // Prevent `..` traversal segments and Windows trailing dot/space bugs.
    while cleaned.contains("..") {
        cleaned = cleaned.replace("..", "_");
    }
    let trimmed = cleaned.trim_matches(|c: char| c == '.' || c == ' ');
    if trimmed.is_empty() || trimmed.chars().all(|c| c == '_') {
        return String::from("download");
    }

    let stem = trimmed
        .split('.')
        .next()
        .unwrap_or(trimmed)
        .to_ascii_uppercase();
    let is_reserved = matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );

    if is_reserved {
        format!("_{trimmed}")
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_internal_velo_pages() {
        let se = SearchEngine::Google;
        assert_eq!(
            resolve_input("velo://newtab", &se),
            PageTarget::Internal(InternalPage::NewTab)
        );
        assert_eq!(
            resolve_input("VELO://SETTINGS/", &se),
            PageTarget::Internal(InternalPage::Settings)
        );
        assert_eq!(
            resolve_input("velo://about", &se),
            PageTarget::Internal(InternalPage::About)
        );
    }

    #[test]
    fn velo_and_about_addresses_never_become_web_targets() {
        let se = SearchEngine::Google;
        for (input, page) in [
            ("velo://newtab", InternalPage::NewTab),
            ("velo://settings", InternalPage::Settings),
            ("velo://history", InternalPage::History),
            ("velo://bookmarks", InternalPage::Bookmarks),
            ("velo://downloads", InternalPage::Downloads),
            ("velo://extensions", InternalPage::Extensions),
            ("velo://about", InternalPage::About),
            ("about:blank", InternalPage::NewTab),
            ("ABOUT:BLANK", InternalPage::NewTab),
            ("velo://no-such-page", InternalPage::NewTab),
        ] {
            assert_eq!(
                resolve_input(input, &se),
                PageTarget::Internal(page),
                "{input}"
            );
        }
    }

    #[test]
    fn plain_domains_get_https_and_other_text_becomes_a_search() {
        let se = SearchEngine::Google;
        for (input, url) in [
            ("example.com", "https://example.com"),
            ("example.com?q=1", "https://example.com?q=1"),
            ("sub.example.co.uk/a#b", "https://sub.example.co.uk/a#b"),
        ] {
            assert_eq!(resolve_input(input, &se), PageTarget::Web(url.to_owned()));
        }
        for input in ["rust", "hava durumu", "what is 3.14", "about time"] {
            assert_eq!(
                resolve_input(input, &se),
                PageTarget::Web(se.search_url(input)),
                "{input}"
            );
        }
    }

    #[test]
    fn resolves_domains_localhost_and_explicit_urls() {
        let se = SearchEngine::Google;
        assert_eq!(
            resolve_input("github.com/rust-lang/rust", &se),
            PageTarget::Web("https://github.com/rust-lang/rust".to_owned())
        );
        assert_eq!(
            resolve_input("localhost:3000/api", &se),
            PageTarget::Web("http://localhost:3000/api".to_owned())
        );
        assert_eq!(
            resolve_input("127.0.0.1:8080", &se),
            PageTarget::Web("http://127.0.0.1:8080".to_owned())
        );
        assert_eq!(
            resolve_input("https://vercel.com", &se),
            PageTarget::Web("https://vercel.com".to_owned())
        );
        assert_eq!(
            resolve_input("view-source:https://vercel.com", &se),
            PageTarget::Web("view-source:https://vercel.com".to_owned())
        );
    }

    #[test]
    fn resolves_free_text_to_search_engine() {
        let se = SearchEngine::DuckDuckGo;
        assert_eq!(
            resolve_input("rust webview2 dwm", &se),
            PageTarget::Web("https://duckduckgo.com/?q=rust+webview2+dwm".to_owned())
        );
    }

    #[test]
    fn sanitizes_malicious_and_reserved_download_filenames() {
        assert_eq!(
            sanitize_download_filename("../../Windows/evil.exe"),
            "evil.exe"
        );
        assert_eq!(
            sanitize_download_filename("a<b>c:d\"e|f?g*.zip."),
            "a_b_c_d_e_f_g_.zip"
        );
        assert_eq!(sanitize_download_filename("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_download_filename("..."), "download");
    }
}
