//! Zero-residue WebView2 DRM fallback manager for dual-engine (`velo-web` + on-demand WebView2)
//! operation:
//! - Default `EngineBackendKind::VeloNative` NEVER pre-warms `CoreWebView2Environment`
//!   (0 MB extra RAM, 0 ms startup latency).
//! - On `EngineEvent::DrmFallbackRequested { origin, url, key_system }`, transfers ONLY that tab
//!   and its origin cookies into WebView2 and caches `origin -> key_system` locally so future
//!   visits open directly without double-loading.
//! - When the last active DRM tab closes or navigates to a non-DRM site, BOTH the `Controller`
//!   AND the `Environment` reference are released (`active_drm_tabs == 0` => `env_loaded == false`).

use crate::pool::WebView2Pool;
use crate::traits::{EngineResult, ViewportBounds};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use velo_core::{TabId, WebColorScheme};

/// Active engine backend selected for browser startup or an individual tab.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EngineBackendKind {
    #[default]
    VeloNative,
    WebView2DrmFallback,
}

/// Serializable cookie snapshot handed off from `velo-net` to WebView2 during a DRM fallback
/// transition so the user's authenticated session carries over seamlessly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferredCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    pub expires_unix: Option<i64>,
    pub same_site: CookiePolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CookiePolicy {
    Strict,
    Lax,
    None,
}

/// Persistent / in-memory cache of origins known to require proprietary DRM (Widevine / PlayReady)
/// so subsequent visits route straight to WebView2 without double-loading in `velo-web`.
#[derive(Debug, Clone, Default)]
pub struct DrmOriginCache {
    origins: HashMap<String, String>,
}

impl DrmOriginCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads cached `origin=key_system` lines from `path` (best-effort, empty on missing file).
    #[must_use]
    pub fn load_from_file(path: &Path) -> Self {
        let mut cache = Self::new();
        if let Ok(text) = std::fs::read_to_string(path) {
            for line in text.lines() {
                if let Some((origin, ks)) = line.split_once('\t') {
                    let o = origin.trim();
                    let k = ks.trim();
                    if !o.is_empty() && !k.is_empty() {
                        cache.origins.insert(o.to_owned(), k.to_owned());
                    }
                }
            }
        }
        cache
    }

    /// Saves cached DRM origins to `path`.
    pub fn save_to_file(&self, path: &Path) -> std::io::Result<()> {
        let mut lines: Vec<String> = self
            .origins
            .iter()
            .map(|(o, k)| format!("{o}\t{k}"))
            .collect();
        lines.sort();
        std::fs::write(path, lines.join("\n"))
    }

    pub fn record(&mut self, origin: impl Into<String>, key_system: impl Into<String>) {
        self.origins
            .insert(origin.into().to_ascii_lowercase(), key_system.into());
    }

    #[must_use]
    pub fn lookup(&self, origin: &str) -> Option<&str> {
        self.origins
            .get(&origin.to_ascii_lowercase())
            .map(String::as_str)
    }

    #[must_use]
    pub fn contains(&self, origin: &str) -> bool {
        self.lookup(origin).is_some()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.origins.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.origins.is_empty()
    }
}

/// Lifecycle contract for an on-demand DRM WebView2 backend allowing deterministic testing
/// and zero-residue environment teardown when `active_drm_tabs == 0`.
pub trait DrmEnvironmentBackend {
    /// Returns `true` iff `ICoreWebView2Environment` is currently resident in memory.
    fn is_env_loaded(&self) -> bool;
    /// Lazily initializes `ICoreWebView2Environment` (if not yet loaded), transfers origin cookies,
    /// and opens/navigates the tab controller for `url`.
    fn open_drm_tab(
        &mut self,
        tab_id: TabId,
        url: &str,
        cookies: &[TransferredCookie],
    ) -> EngineResult<()>;
    /// Closes and drops the WebView2 controller for `tab_id`.
    fn close_drm_tab(&mut self, tab_id: TabId) -> bool;
    /// Releases `ICoreWebView2Environment` and any lingering process handles completely (0 MB RAM).
    fn release_environment(&mut self);
}

/// Production adapter binding `ZeroResidueDrmManager` directly onto `WebView2Pool`.
pub struct WebView2PoolDrmAdapter<'a> {
    pool: &'a mut WebView2Pool,
    bounds: ViewportBounds,
    color_scheme: WebColorScheme,
}

impl<'a> WebView2PoolDrmAdapter<'a> {
    #[must_use]
    pub fn new(
        pool: &'a mut WebView2Pool,
        bounds: ViewportBounds,
        color_scheme: WebColorScheme,
    ) -> Self {
        Self {
            pool,
            bounds,
            color_scheme,
        }
    }
}

impl DrmEnvironmentBackend for WebView2PoolDrmAdapter<'_> {
    fn is_env_loaded(&self) -> bool {
        self.pool.has_shared_environment()
    }

    fn open_drm_tab(
        &mut self,
        tab_id: TabId,
        url: &str,
        cookies: &[TransferredCookie],
    ) -> EngineResult<()> {
        self.pool
            .open_with_cookies(tab_id, url, self.bounds, self.color_scheme, cookies)?;
        let _ = self.pool.show_only(Some(tab_id), self.bounds);
        Ok(())
    }

    fn close_drm_tab(&mut self, tab_id: TabId) -> bool {
        self.pool.discard(tab_id)
    }

    fn release_environment(&mut self) {
        let _ = self.pool.release_environment_if_idle();
    }
}

/// Decision produced when routing a tab navigation through `ZeroResidueDrmManager`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavigationRoute {
    /// Handle directly in native `velo-web` (WebView2 stays unloaded / 0 MB).
    VeloNative,
    /// Origin is already in `DrmOriginCache`: open directly in WebView2 without double-loading.
    DirectDrmFallback { key_system: String },
}

/// Coordinates lazy on-demand WebView2 DRM handoffs, origin caching, cookie transfer, and
/// guaranteed zero-residue `Environment` teardown when the last DRM tab leaves DRM mode.
pub struct ZeroResidueDrmManager<B: DrmEnvironmentBackend> {
    default_backend: EngineBackendKind,
    backend: B,
    cache: DrmOriginCache,
    active_drm_tabs: HashSet<TabId>,
    transferred_cookies: HashMap<TabId, Vec<TransferredCookie>>,
    total_fallback_handoffs: u64,
    total_env_releases: u64,
}

impl<B: DrmEnvironmentBackend> ZeroResidueDrmManager<B> {
    /// Creates a new manager. When `default_backend == EngineBackendKind::VeloNative`,
    /// the DRM backend is NEVER initialized or pre-warmed at startup.
    #[must_use]
    pub fn new(default_backend: EngineBackendKind, backend: B, cache: DrmOriginCache) -> Self {
        Self {
            default_backend,
            backend,
            cache,
            active_drm_tabs: HashSet::new(),
            transferred_cookies: HashMap::new(),
            total_fallback_handoffs: 0,
            total_env_releases: 0,
        }
    }

    #[must_use]
    pub const fn default_backend(&self) -> EngineBackendKind {
        self.default_backend
    }

    #[must_use]
    pub fn active_drm_tabs(&self) -> usize {
        self.active_drm_tabs.len()
    }

    #[must_use]
    pub fn env_loaded(&self) -> bool {
        self.backend.is_env_loaded()
    }

    #[must_use]
    pub fn is_tab_in_drm(&self, tab_id: TabId) -> bool {
        self.active_drm_tabs.contains(&tab_id)
    }

    #[must_use]
    pub const fn cache(&self) -> &DrmOriginCache {
        &self.cache
    }

    #[must_use]
    pub const fn backend(&self) -> &B {
        &self.backend
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    #[must_use]
    pub const fn total_fallback_handoffs(&self) -> u64 {
        self.total_fallback_handoffs
    }

    #[must_use]
    pub const fn total_env_releases(&self) -> u64 {
        self.total_env_releases
    }

    #[must_use]
    pub fn transferred_cookies_for(&self, tab_id: TabId) -> &[TransferredCookie] {
        self.transferred_cookies
            .get(&tab_id)
            .map_or(&[], Vec::as_slice)
    }

    /// Handles `EngineEvent::DrmFallbackRequested { origin, url, key_system }`:
    /// caches the origin, lazily boots WebView2 ONLY for `tab_id`, and transfers `origin` cookies.
    pub fn on_drm_fallback_requested(
        &mut self,
        tab_id: TabId,
        origin: &str,
        url: &str,
        key_system: &str,
        cookies: Vec<TransferredCookie>,
    ) -> EngineResult<()> {
        if let Err(err) = self.backend.open_drm_tab(tab_id, url, &cookies) {
            self.release_env_if_no_drm_tabs();
            return Err(err);
        }
        self.cache.record(origin, key_system);
        self.active_drm_tabs.insert(tab_id);
        self.transferred_cookies.insert(tab_id, cookies);
        self.total_fallback_handoffs += 1;
        Ok(())
    }

    /// Routes a tab navigation:
    /// - Known DRM origin -> opens directly on WebView2 (zero double-load in `velo-web`).
    /// - Non-DRM origin -> runs in `velo-web`; if this tab previously used DRM, releases its
    ///   WebView2 controller and (if it was the last DRM tab) drops the `Environment` completely!
    pub fn route_navigation(
        &mut self,
        tab_id: TabId,
        url: &str,
        cookies: Vec<TransferredCookie>,
    ) -> EngineResult<NavigationRoute> {
        let origin = extract_origin_from_url(url);
        if let Some(key_system) = origin.as_deref().and_then(|o| self.cache.lookup(o)) {
            let ks = key_system.to_owned();
            self.backend.open_drm_tab(tab_id, url, &cookies)?;
            self.active_drm_tabs.insert(tab_id);
            self.transferred_cookies.insert(tab_id, cookies);
            return Ok(NavigationRoute::DirectDrmFallback { key_system: ks });
        }

        // Navigating to a normal (non-DRM) site exits WebView2 for this tab immediately
        if self.active_drm_tabs.remove(&tab_id) {
            self.transferred_cookies.remove(&tab_id);
            let _ = self.backend.close_drm_tab(tab_id);
            self.release_env_if_no_drm_tabs();
        }
        Ok(NavigationRoute::VeloNative)
    }

    /// Called when any tab closes. Releases both the tab's controller and (when the last DRM tab
    /// closes) the shared `ICoreWebView2Environment` so zero WebView2 processes/RAM remain.
    pub fn on_tab_closed(&mut self, tab_id: TabId) {
        if self.active_drm_tabs.remove(&tab_id) {
            self.transferred_cookies.remove(&tab_id);
            let _ = self.backend.close_drm_tab(tab_id);
            self.release_env_if_no_drm_tabs();
        }
    }

    fn release_env_if_no_drm_tabs(&mut self) {
        if self.active_drm_tabs.is_empty() && self.backend.is_env_loaded() {
            self.backend.release_environment();
            self.total_env_releases += 1;
        }
    }
}

/// Extracts `scheme://host[:port]` from an `http://` or `https://` URL string.
#[must_use]
pub fn extract_origin_from_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let (scheme, rest) = trimmed.split_once("://")?;
    let scheme_low = scheme.to_ascii_lowercase();
    if scheme_low != "http" && scheme_low != "https" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() {
        return None;
    }
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, hp)| hp)
        .to_ascii_lowercase();
    // Strip default port if explicitly specified
    let cleaned = if scheme_low == "https" {
        host_port.strip_suffix(":443").unwrap_or(&host_port)
    } else {
        host_port.strip_suffix(":80").unwrap_or(&host_port)
    };
    Some(format!("{scheme_low}://{cleaned}"))
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct MockDrmBackend {
        env_loaded: bool,
        open_tabs: HashMap<TabId, (String, Vec<TransferredCookie>)>,
        env_init_count: u32,
        env_release_count: u32,
    }

    impl DrmEnvironmentBackend for MockDrmBackend {
        fn is_env_loaded(&self) -> bool {
            self.env_loaded
        }

        fn open_drm_tab(
            &mut self,
            tab_id: TabId,
            url: &str,
            cookies: &[TransferredCookie],
        ) -> EngineResult<()> {
            if !self.env_loaded {
                self.env_loaded = true;
                self.env_init_count += 1;
            }
            self.open_tabs
                .insert(tab_id, (url.to_owned(), cookies.to_vec()));
            Ok(())
        }

        fn close_drm_tab(&mut self, tab_id: TabId) -> bool {
            self.open_tabs.remove(&tab_id).is_some()
        }

        fn release_environment(&mut self) {
            self.open_tabs.clear();
            self.env_loaded = false;
            self.env_release_count += 1;
        }
    }

    #[test]
    fn zero_residue_drm_manager_never_prewarms_caches_origin_transfers_cookies_and_releases_env() {
        let mut mgr = ZeroResidueDrmManager::new(
            EngineBackendKind::VeloNative,
            MockDrmBackend::default(),
            DrmOriginCache::new(),
        );

        // 1. Startup invariant: default velo-web NEVER pre-warms WebView2 Environment
        assert_eq!(mgr.default_backend(), EngineBackendKind::VeloNative);
        assert!(!mgr.env_loaded());
        assert_eq!(mgr.active_drm_tabs(), 0);
        assert_eq!(mgr.backend().env_init_count, 0);

        // Normal navigation stays in velo-web (still 0 MB WebView2)
        let tab1 = TabId::next();
        let tab2 = TabId::next();
        assert_eq!(
            mgr.route_navigation(tab1, "https://docs.velo.test/", Vec::new())
                .expect("route normal"),
            NavigationRoute::VeloNative
        );
        assert!(!mgr.env_loaded());

        // 2. DrmFallbackRequested activates WebView2 ONLY for tab1, transfers cookies, caches origin
        let session_cookie = TransferredCookie {
            name: String::from("sid"),
            value: String::from("tok-123"),
            domain: String::from("stream.velo.test"),
            path: String::from("/"),
            secure: true,
            http_only: true,
            expires_unix: None,
            same_site: CookiePolicy::Lax,
        };
        mgr.on_drm_fallback_requested(
            tab1,
            "https://stream.velo.test",
            "https://stream.velo.test/watch/42",
            "com.widevine.alpha",
            vec![session_cookie.clone()],
        )
        .expect("drm handoff");
        assert!(mgr.env_loaded());
        assert_eq!(mgr.active_drm_tabs(), 1);
        assert!(mgr.is_tab_in_drm(tab1));
        assert!(!mgr.is_tab_in_drm(tab2));
        assert_eq!(
            mgr.transferred_cookies_for(tab1),
            std::slice::from_ref(&session_cookie)
        );
        assert_eq!(
            mgr.cache().lookup("https://stream.velo.test"),
            Some("com.widevine.alpha")
        );

        // 3. Subsequent visit in tab2 to cached DRM origin routes DIRECTLY without double-load!
        let route2 = mgr
            .route_navigation(
                tab2,
                "https://stream.velo.test/watch/99",
                vec![session_cookie],
            )
            .expect("direct drm route");
        assert_eq!(
            route2,
            NavigationRoute::DirectDrmFallback {
                key_system: String::from("com.widevine.alpha")
            }
        );
        assert_eq!(mgr.active_drm_tabs(), 2);
        assert_eq!(mgr.backend().env_init_count, 1); // reused same environment

        // 4. Closing tab1 leaves tab2 active -> environment stays loaded
        mgr.on_tab_closed(tab1);
        assert_eq!(mgr.active_drm_tabs(), 1);
        assert!(mgr.env_loaded());

        // 5. Navigating tab2 (the last DRM tab) back to a normal site drops Controller AND Environment!
        let back_to_normal = mgr
            .route_navigation(tab2, "https://news.velo.test/", Vec::new())
            .expect("back to normal");
        assert_eq!(back_to_normal, NavigationRoute::VeloNative);
        assert_eq!(mgr.active_drm_tabs(), 0);
        assert!(!mgr.env_loaded());
        assert_eq!(mgr.total_env_releases(), 1);
        assert_eq!(mgr.backend().env_release_count, 1);
    }
}
