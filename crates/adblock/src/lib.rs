//! Native Rust Ad & Tracker blocking engine powered by `adblock-rust` (Brave's
//! EasyList / EasyPrivacy engine), wired directly into WebView2 `WebResourceRequested`.

use adblock::Engine;
use adblock::request::Request;
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use thiserror::Error;
use tracing::info;

/// Built-in high-impact EasyList / EasyPrivacy network filter ruleset covering major
/// ad networks, third-party trackers, telemetry beacons, and heavy ad iframes.
/// Users can also extend this by placing custom EasyList rules at `%LOCALAPPDATA%\Velo\filters.txt`.
const BUILTIN_FILTER_LIST: &str = r"
! Velo Built-in Ad & Tracker Shield (EasyList / EasyPrivacy subset)
||doubleclick.net^
||googlesyndication.com^
||googleadservices.com^
||google-analytics.com^
||googletagmanager.com^
||googletagservices.com^
||pagead2.googlesyndication.com^
||adservice.google.com^
||adsystem.com^
||amazon-adsystem.com^
||adnxs.com^
||adsrvr.org^
||advertising.com^
||adform.net^
||adroll.com^
||criteo.com^
||criteo.net^
||taboola.com^
||outbrain.com^
||pubmatic.com^
||rubiconproject.com^
||openx.net^
||casalemedia.com^
||indexww.com^
||sharethrough.com^
||smartadserver.com^
||bidswitch.net^
||moatads.com^
||serving-sys.com^
||scorecardresearch.com^
||quantserve.com^
||hotjar.com^
||hotjar.io^
||fullstory.com^
||mixpanel.com^
||segment.io^
||segment.com^
||amplitude.com^
||clarity.ms^
||mc.yandex.ru^
||an.yandex.ru^
||connect.facebook.net/*/fbevents.js
||facebook.com/tr/$image,script,xmlhttprequest
||ads.twitter.com^
||analytics.twitter.com^
||ads.linkedin.com^
||px.ads.linkedin.com^
||snap.licdn.com^
||bat.bing.com^
||ads.tiktok.com^
||analytics.tiktok.com^
||ads.pinterest.com^
||ct.pinterest.com^
||sentry.io/api/$xmlhttprequest,fetch,third-party
||browser.sentry-cdn.com^
||newrelic.com^
||bam.nr-data.net^
||bugsnag.com^
||optimizely.com^
||crazyegg.com^
||mouseflow.com^
||luckyorange.com^
||popads.net^
||popcash.net^
||propellerads.com^
||exoclick.com^
||mgid.com^
||revcontent.com^
||zedo.com^
||33across.com^
||yieldmo.com^
||teads.tv^
||spotxchange.com^
||springserve.com^
||imasdk.googleapis.com^
||static.ads-twitter.com^
||pixel.wp.com^
||stats.wp.com^
/pagead/js/adsbygoogle.js
/ads/ad-banner
/advertorial/
/track_event?
";

#[derive(Debug, Error)]
pub enum AdblockError {
    #[error("failed to read custom filter list: {0}")]
    Io(#[from] std::io::Error),
}

/// Decision returned for an intercepted WebView2 `WebResourceRequested` call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockDecision {
    Allow,
    Block,
}

/// Thread-safe `adblock-rust` engine supporting global toggle, per-site allowlist,
/// and lock-free atomic blocked-request accounting.
pub struct AdblockEngine {
    engine: Engine,
    enabled: AtomicBool,
    blocked_count: AtomicU64,
    allowlisted_hosts: RwLock<HashSet<String>>,
}

impl std::fmt::Debug for AdblockEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdblockEngine")
            .field("enabled", &self.is_enabled())
            .field("blocked_count", &self.blocked_count())
            .finish_non_exhaustive()
    }
}

impl AdblockEngine {
    /// Initializes the filter engine with built-in rules plus optional custom rules
    /// from `custom_filter_file` (e.g. `%LOCALAPPDATA%\Velo\filters.txt`).
    #[must_use]
    pub fn initialize(
        enabled: bool,
        custom_filter_file: Option<&Path>,
        initial_allowlist: Vec<String>,
    ) -> Self {
        let mut combined = String::from(BUILTIN_FILTER_LIST);

        if let Some(path) = custom_filter_file
            && let Ok(extra) = fs::read_to_string(path)
        {
            combined.push('\n');
            combined.push_str(&extra);
            info!(path = %path.display(), "Loaded custom EasyList filter rules");
        }

        let engine = Engine::new_with_list_text(combined);
        let allowlist: HashSet<String> = initial_allowlist
            .into_iter()
            .map(|h| normalize_host(&h))
            .filter(|h| !h.is_empty())
            .collect();

        Self {
            engine,
            enabled: AtomicBool::new(enabled),
            blocked_count: AtomicU64::new(0),
            allowlisted_hosts: RwLock::new(allowlist),
        }
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    #[must_use]
    pub fn blocked_count(&self) -> u64 {
        self.blocked_count.load(Ordering::Relaxed)
    }

    /// Returns whether adblocking is paused for `host_or_url`.
    #[must_use]
    pub fn is_site_allowlisted(&self, host_or_url: &str) -> bool {
        let host = extract_host(host_or_url);
        if host.is_empty() {
            return false;
        }
        self.allowlisted_hosts
            .read()
            .map(|set| set.contains(&host))
            .unwrap_or(false)
    }

    /// Toggles adblocking for a given site URL or hostname. Returns `true` if the site
    /// is now allowlisted (shield paused), `false` if shield is active on that site.
    pub fn toggle_site_allowlist(&self, host_or_url: &str) -> Option<(String, bool)> {
        let host = extract_host(host_or_url);
        if host.is_empty() {
            return None;
        }
        let mut guard = self.allowlisted_hosts.write().ok()?;
        let now_allowlisted = if guard.remove(&host) {
            false
        } else {
            guard.insert(host.clone());
            true
        };
        Some((host, now_allowlisted))
    }

    /// Returns a sorted snapshot of allowlisted hostnames for persistence and settings UI.
    #[must_use]
    pub fn allowlisted_hosts(&self) -> Vec<String> {
        let mut hosts: Vec<String> = self
            .allowlisted_hosts
            .read()
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default();
        hosts.sort();
        hosts
    }

    /// Evaluates whether a subresource network request should be cancelled before
    /// leaving the browser. Increments the atomic blocked counter when matched.
    #[must_use]
    pub fn check_request(
        &self,
        url: &str,
        source_url: &str,
        resource_type: &str,
    ) -> BlockDecision {
        if !self.is_enabled() {
            return BlockDecision::Allow;
        }

        // Never block top-level document navigations so websites remain accessible.
        if resource_type == "document" {
            return BlockDecision::Allow;
        }

        if self.is_site_allowlisted(source_url) {
            return BlockDecision::Allow;
        }

        let Ok(request) = Request::new(url, source_url, resource_type, "GET") else {
            return BlockDecision::Allow;
        };

        let result = self.engine.check_network_request(&request);
        if result.should_block() {
            self.blocked_count.fetch_add(1, Ordering::Relaxed);
            BlockDecision::Block
        } else {
            BlockDecision::Allow
        }
    }
}

/// Extracts and normalizes a lowercase hostname (stripping `www.` and port) from a URL or host.
#[must_use]
pub fn extract_host(url_or_host: &str) -> String {
    let trimmed = url_or_host.trim();
    if trimmed.starts_with("velo://") || trimmed.starts_with("about:") {
        return String::new();
    }
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let host_port = without_scheme.split('/').next().unwrap_or(without_scheme);
    let host = host_port.split(':').next().unwrap_or(host_port);
    normalize_host(host)
}

fn normalize_host(host: &str) -> String {
    let lower = host.trim().to_ascii_lowercase();
    lower.strip_prefix("www.").unwrap_or(&lower).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_known_ad_and_tracker_requests_and_respects_site_allowlist() {
        let shield = AdblockEngine::initialize(true, None, Vec::new());

        // Tracker script should be blocked
        assert_eq!(
            shield.check_request(
                "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
                "https://example.com/article",
                "script"
            ),
            BlockDecision::Block
        );
        assert_eq!(shield.blocked_count(), 1);

        // First-party content script should pass
        assert_eq!(
            shield.check_request(
                "https://vercel.com/_next/static/chunks/main.js",
                "https://vercel.com/",
                "script"
            ),
            BlockDecision::Allow
        );

        // Allowlisting example.com pauses shield on that site only
        let toggled = shield.toggle_site_allowlist("https://www.example.com/article");
        assert_eq!(toggled, Some((String::from("example.com"), true)));
        assert_eq!(
            shield.check_request(
                "https://doubleclick.net/pixel.gif",
                "https://example.com/article",
                "image"
            ),
            BlockDecision::Allow
        );
    }
}
