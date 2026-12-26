//! Native Rust Ad & Tracker blocking engine powered by `adblock-rust` (Brave's
//! EasyList / EasyPrivacy engine), wired directly into WebView2 `WebResourceRequested`.
//!
//! Hot-path optimizations (zero UI/COM thread stalls):
//! - Filter compilation & serialized snapshot caching run asynchronously off the UI thread.
//! - Lock-free `OnceLock` / atomic readiness fast path (`check_request` never blocks on a Mutex).
//! - Instant scheme bypass (`velo://`, `about:`, `data:`, `blob:`, `file:`, `chrome:`) on line 1.
//! - Zero-allocation normalized host check when allowlist is empty (99% of requests).

use adblock::Engine;
use adblock::request::Request;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use thiserror::Error;
use tracing::{debug, info};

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

/// Returns `true` for internal/non-network schemes that must bypass the adblock engine immediately.
#[inline]
#[must_use]
pub fn should_bypass_scheme(url: &str) -> bool {
    let bytes = url.as_bytes();
    if bytes.len() < 5 {
        return true;
    }
    // Fast-path: normal web requests start with `http://` or `https://`.
    if url.starts_with("https://") || url.starts_with("http://") {
        return false;
    }
    // Check case-insensitive prefix only when not lowercase http(s)://.
    let prefix = url.get(..8).unwrap_or(url);
    !(prefix.eq_ignore_ascii_case("https://")
        || prefix
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("http://")))
}

/// Lock-free hot-path `adblock-rust` engine supporting background initialization,
/// serialized engine snapshot caching, global toggle, per-site allowlist, and atomic accounting.
pub struct AdblockEngine {
    /// Lock-free `OnceLock<Engine>` populated on a background thread (or synchronously in tests).
    engine: OnceLock<Engine>,
    enabled: AtomicBool,
    has_allowlist_entries: AtomicBool,
    blocked_count: AtomicU64,
    allowlisted_hosts: RwLock<HashSet<String>>,
}

impl std::fmt::Debug for AdblockEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdblockEngine")
            .field("enabled", &self.is_enabled())
            .field("ready", &self.is_ready())
            .field("blocked_count", &self.blocked_count())
            .finish_non_exhaustive()
    }
}

impl AdblockEngine {
    /// Initializes the filter engine synchronously (used in unit tests).
    #[must_use]
    pub fn initialize(
        enabled: bool,
        custom_filter_file: Option<&Path>,
        initial_allowlist: Vec<String>,
    ) -> Self {
        let engine = build_or_load_engine(custom_filter_file, None);
        let cell = OnceLock::new();
        let _ = cell.set(engine);

        let allowlist: HashSet<String> = initial_allowlist
            .into_iter()
            .map(|h| normalize_host(&h))
            .filter(|h| !h.is_empty())
            .collect();
        let has_entries = !allowlist.is_empty();

        Self {
            engine: cell,
            enabled: AtomicBool::new(enabled),
            has_allowlist_entries: AtomicBool::new(has_entries),
            blocked_count: AtomicU64::new(0),
            allowlisted_hosts: RwLock::new(allowlist),
        }
    }

    /// Initializes the adblock engine **without blocking the UI startup thread**:
    /// returns an immediately usable `Arc<Self>` and compiles or deserializes the
    /// filter snapshot on a background worker thread.
    #[must_use]
    pub fn initialize_async(
        enabled: bool,
        custom_filter_file: Option<PathBuf>,
        cache_snapshot_file: Option<PathBuf>,
        initial_allowlist: Vec<String>,
    ) -> Arc<Self> {
        let allowlist: HashSet<String> = initial_allowlist
            .into_iter()
            .map(|h| normalize_host(&h))
            .filter(|h| !h.is_empty())
            .collect();
        let has_entries = !allowlist.is_empty();

        let shared = Arc::new(Self {
            engine: OnceLock::new(),
            enabled: AtomicBool::new(enabled),
            has_allowlist_entries: AtomicBool::new(has_entries),
            blocked_count: AtomicU64::new(0),
            allowlisted_hosts: RwLock::new(allowlist),
        });

        let bg = Arc::clone(&shared);
        let _ = std::thread::Builder::new()
            .name(String::from("velo-adblock-init"))
            .spawn(move || {
                let engine = build_or_load_engine(
                    custom_filter_file.as_deref(),
                    cache_snapshot_file.as_deref(),
                );
                let _ = bg.engine.set(engine);
                debug!("Background adblock filter engine ready");
            });

        shared
    }

    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.engine.get().is_some()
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
        if !self.has_allowlist_entries.load(Ordering::Relaxed) {
            return false;
        }
        let host = extract_host(host_or_url);
        if host.is_empty() {
            return false;
        }
        self.allowlisted_hosts
            .read()
            .is_ok_and(|set| set.contains(&host))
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
        self.has_allowlist_entries
            .store(!guard.is_empty(), Ordering::Relaxed);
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
    /// leaving the browser. Completely lock-free on the common path.
    #[must_use]
    pub fn check_request(&self, url: &str, source_url: &str, resource_type: &str) -> BlockDecision {
        // Line 1 fast-path exits: disabled, internal/data/blob schemes, or document navigation.
        if !self.is_enabled() || resource_type == "document" || should_bypass_scheme(url) {
            return BlockDecision::Allow;
        }

        // Non-blocking lock-free read: if background init is still finishing, allow cleanly.
        let Some(engine) = self.engine.get() else {
            return BlockDecision::Allow;
        };

        // Zero-allocation skip when no sites are allowlisted.
        if self.has_allowlist_entries.load(Ordering::Relaxed)
            && self.is_site_allowlisted(source_url)
        {
            return BlockDecision::Allow;
        }

        let Ok(request) = Request::new(url, source_url, resource_type, "GET") else {
            return BlockDecision::Allow;
        };

        let result = engine.check_network_request(&request);
        if result.should_block() {
            self.blocked_count.fetch_add(1, Ordering::Relaxed);
            BlockDecision::Block
        } else {
            BlockDecision::Allow
        }
    }
}

fn build_or_load_engine(custom_filter_file: Option<&Path>, cache_file: Option<&Path>) -> Engine {
    let custom_rules = custom_filter_file
        .and_then(|path| {
            fs::read_to_string(path).ok().inspect(|_| {
                info!(path = %path.display(), "Loaded custom EasyList filter rules");
            })
        })
        .unwrap_or_default();

    // Only reuse cached serialized engine when no custom filters file overrides it
    // (or cache is newer than custom filters).
    let can_use_cache = cache_file.is_some_and(|c| {
        if !c.exists() {
            return false;
        }
        match custom_filter_file.and_then(|f| fs::metadata(f).ok()) {
            None => true,
            Some(custom_meta) => fs::metadata(c)
                .ok()
                .and_then(|cm| cm.modified().ok())
                .zip(custom_meta.modified().ok())
                .is_some_and(|(cache_t, custom_t)| cache_t >= custom_t),
        }
    });

    if can_use_cache
        && let Some(cache_path) = cache_file
        && let Ok(bytes) = fs::read(cache_path)
    {
        let mut engine = Engine::default();
        if engine.deserialize(&bytes).is_ok() {
            debug!(
                bytes = bytes.len(),
                "Loaded adblock engine from snapshot cache"
            );
            return engine;
        }
    }

    let mut combined = String::with_capacity(BUILTIN_FILTER_LIST.len() + custom_rules.len() + 2);
    combined.push_str(BUILTIN_FILTER_LIST);
    if !custom_rules.is_empty() {
        combined.push('\n');
        combined.push_str(&custom_rules);
    }

    let engine = Engine::new_with_list_text(combined);
    if let Some(cache_path) = cache_file {
        let bytes = engine.serialize();
        if !bytes.is_empty() {
            let _ = fs::write(cache_path, &bytes);
        }
    }
    engine
}

/// Extracts and normalizes a lowercase hostname (stripping `www.` and port) from a URL or host.
#[must_use]
pub fn extract_host(url_or_host: &str) -> String {
    let trimmed = url_or_host.trim();
    if should_bypass_scheme(trimmed) && trimmed.contains(':') && !trimmed.contains('.') {
        return String::new();
    }
    if trimmed.starts_with("velo://")
        || trimmed.starts_with("about:")
        || trimmed.starts_with("data:")
        || trimmed.starts_with("blob:")
    {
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
    use std::time::Instant;

    #[test]
    fn bypasses_internal_and_non_network_schemes_immediately() {
        assert!(should_bypass_scheme("velo://settings"));
        assert!(should_bypass_scheme("about:blank"));
        assert!(should_bypass_scheme("data:image/png;base64,AAAA"));
        assert!(should_bypass_scheme("blob:https://example.com/1234"));
        assert!(should_bypass_scheme("file:///C:/test.html"));
        assert!(!should_bypass_scheme("https://doubleclick.net/ad.js"));
        assert!(!should_bypass_scheme("http://example.com/a.js"));
    }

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

        // Internal/data/blob URLs must always be allowed without incrementing counter
        assert_eq!(
            shield.check_request("velo://newtab", "velo://newtab", "script"),
            BlockDecision::Allow
        );
        assert_eq!(
            shield.check_request(
                "data:text/javascript,alert(1)",
                "https://example.com",
                "script"
            ),
            BlockDecision::Allow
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

    #[test]
    fn hot_path_matching_handles_thousands_of_checks_quickly() {
        let shield = AdblockEngine::initialize(true, None, Vec::new());
        let start = Instant::now();
        for _ in 0..2_000 {
            let _ = shield.check_request(
                "https://cdn.example.com/assets/app.js",
                "https://example.com/",
                "script",
            );
            let _ =
                shield.check_request("data:image/svg+xml,<svg/>", "https://example.com/", "image");
        }
        assert!(
            start.elapsed().as_millis() < 500,
            "4000 hot-path adblock checks took too long: {:?}",
            start.elapsed()
        );
    }
}
