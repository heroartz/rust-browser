//! Web content for the browser window.
//!
//! Pages render in velo-web. WebView2 exists only on demand: for sites that need
//! Widevine/PlayReady, for local files and extension pages, or when the user picked it as
//! the engine. Nothing here starts a WebView2 process before one of those happens.

mod surface;

use crate::app::LaunchOptions;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
pub use surface::{EdgePolicy, NativeTab, set_edge_policy};
use surface::{EventSink, TabSetup, place_window, to_rect};
use tracing::{info, warn};
use velo_adblock::AdblockEngine;
use velo_core::{TabId, WebColorScheme};
use velo_engine::drm_fallback::CookiePolicy;
use velo_engine::{
    DrmEnvironmentBackend, DrmOriginCache, EngineBackendKind, EngineError, EngineResult,
    NavigationRoute, RenderEngine, TabEngineEvent, TabEventCallback, TransferredCookie,
    ViewportBounds, WebView2Controller, WebView2Engine, WebView2Pool, ZeroResidueDrmManager,
};
use velo_net::{CookieJar, HttpClient, ParsedUrl, SameSite};
use velo_runtime::{SharedNetwork, is_internal_url};
use windows::Win32::Foundation::{HWND, RECT};

const ENGINE_FILE: &str = "engine.txt";

/// Profile directory this launch uses.
pub fn profile_root(opts: &LaunchOptions) -> Option<PathBuf> {
    opts.user_data_dir.clone().or_else(|| {
        velo_storage::StoragePaths::initialize_with_options(opts.portable, false)
            .ok()
            .map(|p| p.root)
    })
}

/// Remembers the web engine for the next start. Private windows leave no trace.
pub fn save_engine(opts: &LaunchOptions, engine: EngineBackendKind) {
    let name = match engine {
        EngineBackendKind::VeloNative => "velo-native",
        EngineBackendKind::WebView2DrmFallback => "webview2",
    };
    if !opts.in_private
        && let Some(root) = profile_root(opts)
        && let Err(err) = std::fs::create_dir_all(&root)
            .and_then(|()| std::fs::write(root.join(ENGINE_FILE), name))
    {
        warn!(%err, "Could not save the engine setting");
    }
}

/// The engine from `--engine`, then the saved setting, then velo-web.
#[must_use]
pub fn selected_engine(opts: &LaunchOptions) -> EngineBackendKind {
    let saved = || std::fs::read_to_string(profile_root(opts)?.join(ENGINE_FILE)).ok();
    match opts.engine.clone().or_else(saved) {
        Some(name) if name.trim().eq_ignore_ascii_case("webview2") => {
            EngineBackendKind::WebView2DrmFallback
        }
        _ => EngineBackendKind::VeloNative,
    }
}

/// Which engine shows an address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// `velo://…` and `about:…`: the browser window draws these itself.
    Internal,
    Native,
    WebView2,
}

#[must_use]
pub fn route(url: &str, engine: EngineBackendKind) -> Route {
    if is_internal_url(url) {
        return Route::Internal;
    }
    let address = url.strip_prefix("view-source:").unwrap_or(url);
    let is_web = ["http://", "https://"].iter().any(|scheme| {
        address
            .get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    });
    if is_web && engine == EngineBackendKind::VeloNative {
        Route::Native
    } else {
        Route::WebView2
    }
}

/// The visible window of a page, kept so live resizing can move it directly.
#[derive(Clone)]
pub enum PageSurface {
    Native(HWND),
    WebView2(WebView2Controller),
}

impl PageSurface {
    pub fn set_rect(&self, rect: RECT) {
        match self {
            Self::Native(hwnd) => place_window(*hwnd, rect),
            Self::WebView2(controller) => {
                WebView2Engine::apply_controller_viewport(controller, rect, false);
            }
        }
    }

    pub fn parent_moved(&self) {
        if let Self::WebView2(controller) = self {
            WebView2Engine::notify_parent_moved(controller);
        }
    }
}

/// A loaded page, whichever engine runs it.
pub enum Page<'a> {
    Native(&'a NativeTab),
    WebView2(&'a WebView2Engine),
}

impl Page<'_> {
    pub fn go_back(&self) -> EngineResult<()> {
        match self {
            Self::Native(tab) => tab.go_back(),
            Self::WebView2(engine) => engine.go_back()?,
        }
        Ok(())
    }

    pub fn go_forward(&self) -> EngineResult<()> {
        match self {
            Self::Native(tab) => tab.go_forward(),
            Self::WebView2(engine) => engine.go_forward()?,
        }
        Ok(())
    }

    pub fn reload(&self) -> EngineResult<()> {
        match self {
            Self::Native(tab) => tab.reload(false),
            Self::WebView2(engine) => engine.reload()?,
        }
        Ok(())
    }

    pub fn hard_reload(&self) -> EngineResult<()> {
        match self {
            Self::Native(tab) => tab.reload(true),
            Self::WebView2(engine) => engine.hard_reload()?,
        }
        Ok(())
    }

    pub fn set_low_memory_mode(&self, low: bool) {
        match self {
            Self::Native(tab) => tab.set_low_memory(low),
            Self::WebView2(engine) => {
                let _ = engine.set_low_memory_mode(low);
            }
        }
    }

    pub fn adjust_zoom(&self, delta: Option<f64>) -> EngineResult<u16> {
        match self {
            Self::Native(tab) => Ok(tab.adjust_zoom(delta)),
            Self::WebView2(engine) => engine.adjust_zoom(delta),
        }
    }

    pub fn set_zoom_factor(&self, factor: f64) {
        match self {
            Self::Native(tab) => tab.set_zoom(factor),
            Self::WebView2(engine) => {
                let _ = engine.set_zoom_factor(factor);
            }
        }
    }

    /// velo-web has no audio output, so only WebView2 pages have something to mute.
    pub fn set_muted(&self, muted: bool) {
        if let Self::WebView2(engine) = self {
            let _ = engine.set_muted(muted);
        }
    }

    pub fn find_in_page(&self, query: &str, forward: bool) {
        match self {
            Self::Native(tab) => tab.find(query, forward),
            Self::WebView2(engine) => engine.find_in_page(query, forward),
        }
    }

    pub fn clear_find(&self) {
        match self {
            Self::Native(tab) => tab.find("", true),
            Self::WebView2(engine) => engine.clear_find(),
        }
    }

    pub fn open_devtools(&self) -> EngineResult<()> {
        match self {
            Self::Native(_) => Err(EngineError::backend(
                "open_devtools",
                "velo-web has no developer tools",
            )),
            Self::WebView2(engine) => engine.open_devtools(),
        }
    }
}

/// WebView2 as the on-demand backend of the DRM manager.
struct Fallback {
    pool: WebView2Pool,
    bounds: ViewportBounds,
    scheme: WebColorScheme,
}

impl DrmEnvironmentBackend for Fallback {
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
            .open_with_cookies(tab_id, url, self.bounds, self.scheme, cookies)
    }

    fn close_drm_tab(&mut self, tab_id: TabId) -> bool {
        self.pool.discard(tab_id)
    }

    fn release_environment(&mut self) {
        let _ = self.pool.release_environment_if_idle();
    }
}

pub struct WebHostConfig {
    pub parent: HWND,
    pub engine: EngineBackendKind,
    pub pool: WebView2Pool,
    pub adblock: Arc<AdblockEngine>,
    pub cookies: CookieJar,
    pub download_dir: Option<PathBuf>,
    /// Profile directory WebView2 uses when it does run.
    pub webview2_data: PathBuf,
    pub on_event: TabEventCallback,
}

pub struct WebHost {
    parent: HWND,
    engine: EngineBackendKind,
    drm: ZeroResidueDrmManager<Fallback>,
    tabs: HashMap<TabId, NativeTab>,
    glance: Option<(TabId, NativeTab)>,
    /// Created with the first page, so an empty window has no network threads.
    network: Option<SharedNetwork>,
    adblock: Arc<AdblockEngine>,
    cookies: Arc<CookieJar>,
    download_dir: Option<PathBuf>,
    webview2_data: PathBuf,
    on_event: TabEventCallback,
}

impl WebHost {
    #[must_use]
    pub fn new(config: WebHostConfig) -> Self {
        Self {
            parent: config.parent,
            engine: config.engine,
            drm: ZeroResidueDrmManager::new(
                config.engine,
                Fallback {
                    pool: config.pool,
                    bounds: ViewportBounds::new(0, 0, 1, 1),
                    scheme: WebColorScheme::Auto,
                },
                DrmOriginCache::new(),
            ),
            tabs: HashMap::new(),
            glance: None,
            network: None,
            adblock: config.adblock,
            cookies: Arc::new(config.cookies),
            download_dir: config.download_dir,
            webview2_data: config.webview2_data,
            on_event: config.on_event,
        }
    }

    #[must_use]
    pub const fn engine(&self) -> EngineBackendKind {
        self.engine
    }

    const fn pool(&self) -> &WebView2Pool {
        &self.drm.backend().pool
    }

    fn pool_mut(&mut self) -> &mut WebView2Pool {
        &mut self.drm.backend_mut().pool
    }

    /// Whether this tab was handed to WebView2 because its site needs DRM.
    #[must_use]
    pub fn is_drm_tab(&self, tab_id: TabId) -> bool {
        self.drm.is_tab_in_drm(tab_id)
    }

    fn open_native(
        &mut self,
        tab_id: TabId,
        bounds: ViewportBounds,
        scheme: WebColorScheme,
    ) -> EngineResult<NativeTab> {
        let network = self.network.get_or_insert_with(|| {
            SharedNetwork::new(
                HttpClient::new()
                    .with_adblock(Arc::clone(&self.adblock))
                    .with_cookie_jar(Arc::clone(&self.cookies)),
            )
        });
        let on_event = Arc::clone(&self.on_event);
        let events: EventSink = Arc::new(move |event| on_event(TabEngineEvent { tab_id, event }));
        NativeTab::open(TabSetup {
            parent: self.parent,
            bounds,
            scheme,
            network,
            download_dir: self.download_dir.clone(),
            events,
        })
    }

    /// Makes sure `tab_id` has a live page for `url`. Returns `true` if one was created.
    pub fn ensure_tab(
        &mut self,
        tab_id: TabId,
        url: &str,
        bounds: ViewportBounds,
        scheme: WebColorScheme,
        navigate_if_existing: bool,
    ) -> EngineResult<bool> {
        let target = route(url, self.engine);
        if target == Route::Internal {
            return Err(EngineError::NavigationFailed {
                url: url.to_owned(),
                reason: String::from("internal pages do not use a web engine"),
            });
        }
        if self.page(tab_id).is_some() && !navigate_if_existing {
            return Ok(false);
        }
        let fallback = self.drm.backend_mut();
        (fallback.bounds, fallback.scheme) = (bounds, scheme);

        if target == Route::WebView2 {
            self.tabs.remove(&tab_id);
            return self
                .pool_mut()
                .ensure_tab(tab_id, url, bounds, scheme, navigate_if_existing);
        }

        let cookies = cookies_for(&self.cookies, url);
        if let NavigationRoute::DirectDrmFallback { key_system } =
            self.drm.route_navigation(tab_id, url, cookies)?
        {
            info!(%key_system, "Known DRM origin opened directly in WebView2");
            self.tabs.remove(&tab_id);
            return Ok(true);
        }
        if self.pool_mut().discard(tab_id) {
            self.release_idle_webview2();
        }
        if let Some(tab) = self.tabs.get(&tab_id) {
            tab.navigate(url);
            return Ok(false);
        }
        let tab = self.open_native(tab_id, bounds, scheme)?;
        tab.navigate(url);
        self.tabs.insert(tab_id, tab);
        Ok(true)
    }

    /// Moves a tab to WebView2 after its page asked for a proprietary key system.
    pub fn open_drm_fallback(
        &mut self,
        tab_id: TabId,
        origin: &str,
        url: &str,
        key_system: &str,
        bounds: ViewportBounds,
        scheme: WebColorScheme,
    ) -> EngineResult<()> {
        if !self.tabs.contains_key(&tab_id) {
            // The page that asked is already gone.
            return Ok(());
        }
        let fallback = self.drm.backend_mut();
        (fallback.bounds, fallback.scheme) = (bounds, scheme);
        let cookies = cookies_for(&self.cookies, url);
        self.drm
            .on_drm_fallback_requested(tab_id, origin, url, key_system, cookies)?;
        self.tabs.remove(&tab_id);
        Ok(())
    }

    fn release_idle_webview2(&mut self) {
        if self.engine == EngineBackendKind::VeloNative {
            let _ = self.pool_mut().release_environment_if_idle();
        }
    }

    #[must_use]
    pub fn page(&self, tab_id: TabId) -> Option<Page<'_>> {
        self.tabs
            .get(&tab_id)
            .map(Page::Native)
            .or_else(|| self.pool().get(tab_id).map(Page::WebView2))
    }

    /// The velo-web page that receives keyboard input for `tab_id`.
    #[must_use]
    pub fn native_page(&self, tab_id: TabId) -> Option<&NativeTab> {
        self.tabs.get(&tab_id)
    }

    #[must_use]
    pub fn glance_page(&self) -> Option<&NativeTab> {
        self.glance.as_ref().map(|(_, tab)| tab)
    }

    #[must_use]
    pub fn glance_id(&self) -> Option<TabId> {
        self.glance.as_ref().map(|(id, _)| *id)
    }

    fn show_native(&self, visible: &[(TabId, ViewportBounds)]) {
        for (id, tab) in &self.tabs {
            if let Some((_, bounds)) = visible.iter().find(|(v, _)| v == id) {
                tab.show(*bounds);
            } else {
                tab.hide();
                tab.set_low_memory(true);
            }
        }
        if let Some((_, glance)) = &self.glance {
            glance.hide();
        }
    }

    pub fn show_only(&self, tab_id: TabId, bounds: ViewportBounds) -> Option<PageSurface> {
        self.show_native(&[(tab_id, bounds)]);
        let webview = self.pool().show_only(Some(tab_id), bounds);
        self.surface(tab_id)
            .or_else(|| webview.map(PageSurface::WebView2))
    }

    fn surface(&self, tab_id: TabId) -> Option<PageSurface> {
        self.tabs
            .get(&tab_id)
            .map(|tab| PageSurface::Native(tab.window()))
    }

    pub fn show_split(
        &self,
        primary: Option<(TabId, ViewportBounds)>,
        secondary: Option<(TabId, ViewportBounds)>,
    ) -> (Option<PageSurface>, Option<PageSurface>) {
        let visible: Vec<_> = primary.into_iter().chain(secondary).collect();
        self.show_native(&visible);
        let (first, second) = self.pool().show_split(primary, secondary);
        let pick = |pane: Option<(TabId, ViewportBounds)>, webview: Option<WebView2Controller>| {
            pane.and_then(|(id, _)| self.surface(id))
                .or_else(|| webview.map(PageSurface::WebView2))
        };
        (pick(primary, first), pick(secondary, second))
    }

    pub fn hide_all(&self) {
        self.show_native(&[]);
        self.pool().hide_all();
    }

    pub fn demote_workspace_tabs(&self, tab_ids: &[TabId]) {
        for id in tab_ids {
            if let Some(tab) = self.tabs.get(id) {
                tab.hide();
                tab.set_low_memory(true);
            }
        }
        self.pool().demote_workspace_tabs(tab_ids);
    }

    pub fn open_glance(
        &mut self,
        url: &str,
        bounds: ViewportBounds,
        scheme: WebColorScheme,
    ) -> EngineResult<PageSurface> {
        self.hide_all();
        if route(url, self.engine) != Route::Native {
            return self
                .pool_mut()
                .open_glance(url, bounds, scheme)
                .map(PageSurface::WebView2);
        }
        let (id, tab) = if let Some(open) = self.glance.take() {
            open
        } else {
            let id = TabId::next();
            (id, self.open_native(id, bounds, scheme)?)
        };
        tab.navigate(url);
        tab.show(bounds);
        let surface = PageSurface::Native(tab.window());
        self.glance = Some((id, tab));
        Ok(surface)
    }

    /// Shows the open preview at `bounds`, or hides it while `None`.
    pub fn show_glance(&self, bounds: Option<ViewportBounds>) {
        match (&self.glance, bounds) {
            (Some((_, tab)), Some(bounds)) => tab.show(bounds),
            (Some((_, tab)), None) => tab.hide(),
            (None, Some(bounds)) => self.pool().show_glance(bounds),
            (None, None) => {}
        }
    }

    pub fn close_glance(&mut self) {
        self.glance = None;
        self.pool_mut().close_glance();
        self.release_idle_webview2();
    }

    pub fn open_extension_popup(
        &mut self,
        url: &str,
        bounds: ViewportBounds,
        scheme: WebColorScheme,
    ) -> EngineResult<PageSurface> {
        self.pool_mut()
            .open_extension_popup(url, bounds, scheme)
            .map(PageSurface::WebView2)
    }

    pub fn close_extension_popup(&mut self) {
        self.pool_mut().close_extension_popup();
        self.release_idle_webview2();
    }

    pub fn set_startup_extensions(&mut self, extensions: Vec<(String, PathBuf)>) {
        self.pool_mut().set_startup_extensions(extensions);
    }

    pub fn load_extension(&mut self, local_id: String, dir: PathBuf) {
        self.pool_mut().load_extension(local_id, dir);
    }

    pub fn set_extension_enabled(&self, runtime_id: &str, enabled: bool) {
        self.pool().set_extension_enabled(runtime_id, enabled);
    }

    pub fn remove_extension(&self, runtime_id: &str) {
        self.pool().remove_extension(runtime_id);
    }

    pub fn set_all_low_memory(&self, low: bool) {
        for tab in self.tabs.values() {
            tab.set_low_memory(low);
        }
        self.pool().set_all_low_memory(low);
    }

    pub fn soft_suspend(&self, tab_id: TabId) -> EngineResult<bool> {
        if let Some(tab) = self.tabs.get(&tab_id) {
            tab.suspend();
            return Ok(true);
        }
        self.pool().soft_suspend(tab_id)
    }

    /// Unloads a page completely. Returns whether the tab had one.
    pub fn discard(&mut self, tab_id: TabId) -> bool {
        let native = self.tabs.remove(&tab_id).is_some();
        self.drm.on_tab_closed(tab_id);
        let webview = self.pool_mut().discard(tab_id);
        self.release_idle_webview2();
        native || webview
    }

    pub fn close_all(&mut self) {
        self.tabs.clear();
        self.glance = None;
        self.pool_mut().close_all();
    }

    /// Clears cookies and caches of both engines.
    pub fn clear_browsing_data(&self) {
        self.cookies.clear();
        if let Some(network) = &self.network {
            network.client().cache().clear();
        }
        if self.pool().live_count() > 0 {
            self.pool().clear_browsing_data_all();
        } else {
            // WebView2 is not running, so its files are free to delete. Extension data in
            // the same profile stays.
            clear_webview2_site_data(&self.webview2_data);
        }
    }

    pub fn clear_site_data(&self, tab_id: TabId, url: &str) {
        if let Ok(parsed) = ParsedUrl::parse(url) {
            self.cookies.remove_for_site(&parsed);
        }
        if let Some(engine) = self.pool().get(tab_id) {
            engine.clear_site_data(url);
        }
    }

    pub fn set_color_scheme_all(&self, scheme: WebColorScheme) {
        for tab in self.tabs.values() {
            tab.set_color_scheme(scheme);
        }
        self.pool().set_color_scheme_all(scheme);
    }

    /// Process id of the WebView2 browser process, if one is running.
    #[must_use]
    pub const fn webview2_process_id(&self) -> Option<u32> {
        self.pool().browser_process_id()
    }

    #[must_use]
    pub fn live_count(&self) -> usize {
        self.tabs.len() + self.pool().live_count()
    }
}

fn clear_webview2_site_data(user_data: &std::path::Path) {
    let profile = user_data.join("EBWebView").join("Default");
    for name in [
        "Network",
        "Cache",
        "Code Cache",
        "Local Storage",
        "Session Storage",
        "IndexedDB",
        "Service Worker",
        "WebStorage",
    ] {
        let dir = profile.join(name);
        if dir.is_dir()
            && let Err(err) = std::fs::remove_dir_all(&dir)
        {
            warn!(%err, name, "Could not clear WebView2 site data");
        }
    }
}

/// Cookies of a site in the form WebView2 imports, so a DRM hand-off stays signed in.
pub fn cookies_for(jar: &CookieJar, url: &str) -> Vec<TransferredCookie> {
    let Ok(parsed) = ParsedUrl::parse(url) else {
        return Vec::new();
    };
    jar.navigation_cookies(&parsed)
        .into_iter()
        .map(|c| TransferredCookie {
            name: c.name,
            value: c.value,
            domain: if c.host_only {
                c.domain
            } else {
                format!(".{}", c.domain)
            },
            path: c.path,
            http_only: c.http_only,
            secure: c.secure,
            expires_unix: c.expires_unix,
            same_site: match c.same_site {
                SameSite::Strict => CookiePolicy::Strict,
                SameSite::Lax => CookiePolicy::Lax,
                SameSite::None => CookiePolicy::None,
            },
        })
        .collect()
}

/// Physical rectangle as engine bounds.
#[must_use]
pub fn bounds_of(rect: RECT) -> ViewportBounds {
    ViewportBounds::new(
        rect.left,
        rect.top,
        u32::try_from(rect.right - rect.left).unwrap_or(0),
        u32::try_from(rect.bottom - rect.top).unwrap_or(0),
    )
}

#[must_use]
pub const fn rect_of(bounds: ViewportBounds) -> RECT {
    to_rect(bounds)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use velo_engine::{EngineEvent, LoadErrorKind};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
    };
    use windows_core::w;

    type Events = Arc<Mutex<Vec<TabEngineEvent>>>;

    struct Browser {
        host: WebHost,
        events: Events,
        window: HWND,
        data: PathBuf,
    }

    impl Browser {
        /// A host in a real, hidden top-level window.
        fn open(name: &str) -> Self {
            // SAFETY: a plain system-class window owned by the test thread.
            let window = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("STATIC"),
                    None,
                    WS_OVERLAPPEDWINDOW,
                    0,
                    0,
                    1000,
                    700,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .expect("test window");
            let data =
                std::env::temp_dir().join(format!("velo-web-host-{name}-{}", std::process::id()));
            let events = Events::default();
            let sink = Arc::clone(&events);
            let on_event: TabEventCallback = Arc::new(move |event| {
                sink.lock().expect("events").push(event);
            });
            let adblock = Arc::new(AdblockEngine::initialize(true, None, Vec::new()));
            let host = WebHost::new(WebHostConfig {
                parent: window,
                engine: EngineBackendKind::VeloNative,
                pool: WebView2Pool::new(
                    window,
                    data.clone(),
                    false,
                    1,
                    true,
                    true,
                    Arc::clone(&adblock),
                    Arc::clone(&on_event),
                ),
                adblock,
                cookies: CookieJar::in_memory(),
                download_dir: None,
                webview2_data: data.clone(),
                on_event,
            });
            Self {
                host,
                events,
                window,
                data,
            }
        }

        fn wait_for(&self, what: &str, done: impl Fn(&Self) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done(self) {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn saw(&self, wanted: impl Fn(&EngineEvent) -> bool) -> bool {
            let events = self.events.lock().expect("events");
            events.iter().any(|e| wanted(&e.event))
        }

        fn webview2_untouched(&self) -> bool {
            self.host.webview2_process_id().is_none()
                && !self.host.pool().has_shared_environment()
                && !self.data.exists()
        }
    }

    impl Drop for Browser {
        fn drop(&mut self) {
            self.host.close_all();
            // SAFETY: created by `open` on this thread.
            unsafe {
                let _ = DestroyWindow(self.window);
            }
        }
    }

    fn serve_page(body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("address");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let _ = stream.read(&mut [0; 4096]);
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        format!("http://{address}/")
    }

    const BOUNDS: ViewportBounds = ViewportBounds {
        x: 10,
        y: 80,
        width: 640,
        height: 400,
    };

    #[test]
    fn addresses_go_to_the_right_engine() {
        use EngineBackendKind::{VeloNative, WebView2DrmFallback};
        for url in [
            "velo://newtab",
            "velo://settings",
            "about:blank",
            "chrome://history",
        ] {
            assert_eq!(route(url, VeloNative), Route::Internal, "{url}");
            assert_eq!(route(url, WebView2DrmFallback), Route::Internal, "{url}");
        }
        for url in [
            "https://example.com",
            "HTTP://localhost:3000",
            "view-source:https://a.b",
        ] {
            assert_eq!(route(url, VeloNative), Route::Native, "{url}");
            assert_eq!(route(url, WebView2DrmFallback), Route::WebView2, "{url}");
        }
        for url in ["file:///C:/a.html", "chrome-extension://abc/popup.html"] {
            assert_eq!(route(url, VeloNative), Route::WebView2, "{url}");
        }
    }

    #[test]
    fn newtab_starts_no_engine_no_network_and_no_webview2() {
        let mut browser = Browser::open("newtab");
        let tab = TabId::next();
        for url in ["velo://newtab", "about:blank"] {
            assert!(
                browser
                    .host
                    .ensure_tab(tab, url, BOUNDS, WebColorScheme::Dark, true)
                    .is_err()
            );
        }
        assert_eq!(browser.host.live_count(), 0);
        assert!(browser.host.network.is_none());
        assert!(browser.webview2_untouched());
        assert!(!browser.saw(|_| true));
    }

    #[test]
    fn resizing_the_window_resizes_the_page_to_the_whole_client_area() {
        let mut browser = Browser::open("resize");
        let url = serve_page("<title>Hi</title><p>content");
        let tab = TabId::next();
        browser
            .host
            .ensure_tab(tab, &url, BOUNDS, WebColorScheme::Light, true)
            .expect("open");
        let surface = browser.host.show_only(tab, BOUNDS).expect("surface");
        let size = |b: &Browser| b.host.native_page(tab).and_then(NativeTab::frame_size);
        browser.wait_for("first frame", |b| size(b) == Some((640, 400)));

        // Maximize, restore and an odd size: the frame always matches the new WM_SIZE.
        for (width, height) in [(1913, 1007), (640, 400), (777, 333)] {
            surface.set_rect(RECT {
                left: 0,
                top: 82,
                right: width,
                bottom: 82 + height,
            });
            let wanted = (width as u32, height as u32);
            browser.wait_for("resized frame", |b| size(b) == Some(wanted));
        }
        assert!(browser.webview2_untouched());
    }

    #[test]
    fn an_unreachable_site_reports_a_failure_and_the_tab_recovers() {
        let mut browser = Browser::open("failure");
        let tab = TabId::next();
        // Nothing listens on this port once the listener is dropped.
        let closed = {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
            format!("http://{}/", listener.local_addr().expect("address"))
        };
        browser
            .host
            .ensure_tab(tab, &closed, BOUNDS, WebColorScheme::Dark, true)
            .expect("open");
        browser.wait_for("failure", |b| {
            b.saw(|e| {
                matches!(e, EngineEvent::LoadFailed { url, kind, .. }
                    if *url == closed && *kind == LoadErrorKind::ConnectionFailed)
            })
        });
        assert!(!browser.saw(|e| matches!(e, EngineEvent::TitleChanged(_))));

        let url = serve_page("<title>Back online</title>");
        browser
            .host
            .ensure_tab(tab, &url, BOUNDS, WebColorScheme::Dark, true)
            .expect("retry");
        browser.wait_for("recovery", |b| {
            b.saw(|e| *e == EngineEvent::TitleChanged(String::from("Back online")))
        });
        assert!(browser.webview2_untouched());
    }

    #[test]
    fn keyboard_reaches_the_page_and_closing_a_tab_frees_it() {
        let mut browser = Browser::open("keys");
        let url = serve_page("<title>Tall</title><div style='height:5000px'>x</div>");
        let tab = TabId::next();
        browser
            .host
            .ensure_tab(tab, &url, BOUNDS, WebColorScheme::Light, true)
            .expect("open");
        browser.wait_for("load", |b| b.saw(|e| *e == EngineEvent::LoadFinished));
        let page = browser.host.native_page(tab).expect("page");
        page.key("PageDown");
        page.find("x", true);
        browser.wait_for("find result", |b| {
            b.saw(|e| {
                matches!(
                    e,
                    EngineEvent::FindResult {
                        total_matches: 1,
                        ..
                    }
                )
            })
        });
        assert!(browser.host.discard(tab));
        assert_eq!(browser.host.live_count(), 0);
        assert!(!browser.host.discard(tab));
    }
}
