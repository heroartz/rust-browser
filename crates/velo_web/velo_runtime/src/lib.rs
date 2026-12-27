//! `velo-runtime` — Single-process & multi-process orchestration (`velo-net` -> `velo-dom`
//! -> `velo-js` -> `velo-style` -> `velo-layout` -> `velo-paint` + `velo-security` Site Isolation,
//! Browsing Context Groups, `window.open`/`opener`/`postMessage`, `<iframe sandbox>`, `bfcache`,
//! and crashed-renderer recovery) bridged to `velo-engine`'s `RenderEngine`, `EngineInputSink`,
//! and `EngineStateSnapshot` traits.

pub mod browsing_context;
mod interaction;
mod loading;
pub mod multiprocess;

pub use browsing_context::{BrowsingContextGroup, BrowsingContextId, IframeSandboxFlags};
pub use interaction::CursorKind;
pub use loading::{NavigationGate, is_internal_url};
pub use multiprocess::{
    BfCacheEntry, MultiProcessOrchestrator, ProcessHealth, ProcessRole, TabNavigationOutcome,
    TabProcessStatus,
};

use interaction::{InputState, max_scroll};
use loading::{ImageLoader, LoadAbort, document_source};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use velo_core::WebColorScheme;
use velo_dom::{Document, NodeId, parse_html};
use velo_engine::{
    EngineError, EngineEvent, EngineEventCallback, EngineResult, EngineStateSnapshot, RenderEngine,
    TabRestoreSnapshot, ViewportBounds,
};
use velo_js::{JsRuntime, ModuleResolver};
use velo_layout::{
    DeterministicTextShaper, DirectWriteShaper, LayoutTree, Rect, TextShaper,
    compute_layout_with_images, hit_test,
};
use velo_net::{HttpClient, HttpRequest, ParsedUrl};
use velo_paint::{
    DamageTracker, DisplayList, Framebuffer, ImageCache, VideoFrameSurface, VideoPixelFormat,
    VideoSurfaceHandle, VideoSurfaceRegistry, build_display_list_with_video,
    rasterize_dirty_rects_with_video, rasterize_software_with_video,
};
use velo_style::{
    ElementState, MediaContext, OriginStylesheet, Rgba, StyleOrigin, StyleTree, compute_styles,
    parse_stylesheet, user_agent_stylesheet,
};
use velo_webapi::{
    DirtyCanvasSurface, DirtyVideoFrame, DrmFallbackRequest, WebApiConfig, WebApiHandle,
    install_web_apis_on_runtime,
};

const DEFAULT_IMAGE_CACHE_BYTES: usize = 32 * 1024 * 1024;
const LOW_MEMORY_IMAGE_CACHE_BYTES: usize = 4 * 1024 * 1024;

struct LoadedPage {
    url: ParsedUrl,
    /// What the address bar shows; differs from `url` for `view-source:`.
    address: String,
    title: String,
    js: JsRuntime,
    webapi: WebApiHandle,
    stylesheets: Vec<OriginStylesheet>,
    has_hover_rules: bool,
    styles: StyleTree,
    layout: LayoutTree,
    /// Decoded size of every image by `src`, kept when the pixels leave the cache.
    natural_sizes: HashMap<String, (f32, f32)>,
    video_bindings: HashMap<NodeId, (VideoSurfaceHandle, u64)>,
    display_list: DisplayList,
    framebuffer: Arc<Framebuffer>,
    script_errors: Vec<String>,
}

struct HttpModuleResolver<'a> {
    rt: &'a tokio::runtime::Runtime,
    net: &'a HttpClient,
    base_url: ParsedUrl,
}

impl ModuleResolver for HttpModuleResolver<'_> {
    fn resolve(
        &mut self,
        specifier: &str,
        referrer: Option<&str>,
    ) -> Result<(String, String), String> {
        let base = referrer
            .and_then(|r| ParsedUrl::parse(r).ok())
            .unwrap_or_else(|| self.base_url.clone());
        let resolved = base
            .resolve(specifier)
            .map_err(|e| format!("failed to resolve module `{specifier}`: {e}"))?;
        let url_str = resolved.to_string();
        let req = HttpRequest::get(&url_str)
            .map_err(|e| format!("invalid module URL `{url_str}`: {e}"))?;
        let resp = self
            .rt
            .block_on(self.net.fetch(req))
            .map_err(|e| format!("failed to fetch module `{url_str}`: {e}"))?;
        let body = String::from_utf8_lossy(&resp.body).into_owned();
        Ok((resp.final_url.to_string(), body))
    }
}

struct EngineState {
    bounds: ViewportBounds,
    /// Physical pixels per CSS pixel (monitor DPI times page zoom).
    scale: f32,
    /// Counts painted frames, so hosts only present new ones.
    frame_serial: u64,
    shaper: DirectWriteShaper,
    input: InputState,
    visible: bool,
    suspended: bool,
    color_scheme: WebColorScheme,
    scroll_x: f32,
    scroll_y: f32,
    history: Vec<String>,
    history_index: usize,
    element_states: HashMap<NodeId, ElementState>,
    image_cache: ImageCache,
    video_surfaces: VideoSurfaceRegistry,
    damage: DamageTracker,
    last_dirty_rects: Vec<Rect>,
    page: Option<LoadedPage>,
    use_deterministic_text: bool,
}

/// Pure-Rust single-process web engine implementing Velo's `RenderEngine`,
/// `EngineInputSink`, and `EngineStateSnapshot` traits.
pub struct VeloNativeEngine {
    rt: Arc<tokio::runtime::Runtime>,
    net: Arc<HttpClient>,
    on_event: Option<EngineEventCallback>,
    state: RefCell<EngineState>,
    images: RefCell<ImageLoader>,
    gate: NavigationGate,
    generation: Cell<u64>,
    requests: AtomicU64,
    defer_images: bool,
    download_dir: Option<PathBuf>,
}

/// HTTP client and I/O threads shared by every tab: one cookie jar, one cache and one
/// connection pool for the whole browser.
#[derive(Clone)]
pub struct SharedNetwork {
    rt: Arc<tokio::runtime::Runtime>,
    client: Arc<HttpClient>,
}

impl SharedNetwork {
    #[must_use]
    pub fn new(client: HttpClient) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap_or_else(|_| {
                #[allow(clippy::expect_used)]
                tokio::runtime::Runtime::new().expect("tokio runtime")
            });
        Self {
            rt: Arc::new(rt),
            client: Arc::new(client),
        }
    }

    #[must_use]
    pub fn client(&self) -> &HttpClient {
        &self.client
    }
}

impl Drop for VeloNativeEngine {
    fn drop(&mut self) {
        velo_paint::release_text_resources();
    }
}

impl Default for VeloNativeEngine {
    fn default() -> Self {
        Self::new(ViewportBounds::new(0, 0, 1280, 720), None)
    }
}

impl VeloNativeEngine {
    #[must_use]
    pub fn needs_tick(&self) -> bool {
        if self.images.borrow().pending > 0 {
            return true;
        }
        self.state.borrow().page.as_ref().is_some_and(|p| {
            p.webapi.has_active_io()
                || p.webapi.playing()
                || p.js.vm().event_loop.has_pending_work()
        })
    }

    #[must_use]
    pub fn playing(&self) -> bool {
        self.state
            .borrow()
            .page
            .as_ref()
            .is_some_and(|p| p.webapi.playing())
    }

    /// Creates a new `VeloNativeEngine` bound to `bounds` with an optional event callback.
    #[must_use]
    pub fn new(bounds: ViewportBounds, on_event: Option<EngineEventCallback>) -> Self {
        Self::with_network(bounds, on_event, &SharedNetwork::new(HttpClient::new()))
    }

    /// Creates an engine on a network stack shared with other tabs.
    #[must_use]
    pub fn with_network(
        bounds: ViewportBounds,
        on_event: Option<EngineEventCallback>,
        network: &SharedNetwork,
    ) -> Self {
        Self {
            rt: Arc::clone(&network.rt),
            net: Arc::clone(&network.client),
            on_event,
            images: RefCell::default(),
            gate: NavigationGate::default(),
            generation: Cell::new(0),
            requests: AtomicU64::new(0),
            defer_images: false,
            download_dir: None,
            state: RefCell::new(EngineState {
                bounds,
                scale: 1.0,
                frame_serial: 0,
                shaper: DirectWriteShaper::default(),
                input: InputState::default(),
                visible: true,
                suspended: false,
                color_scheme: WebColorScheme::Light,
                scroll_x: 0.0,
                scroll_y: 0.0,
                history: Vec::new(),
                history_index: 0,
                element_states: HashMap::new(),
                image_cache: ImageCache::new(DEFAULT_IMAGE_CACHE_BYTES),
                video_surfaces: VideoSurfaceRegistry::new(),
                damage: DamageTracker::new(),
                last_dirty_rects: Vec::new(),
                page: None,
                use_deterministic_text: false,
            }),
        }
    }

    /// Enables deterministic headless text metrics (used for reproducible pixel-diff tests).
    #[must_use]
    pub fn with_deterministic_text(self) -> Self {
        self.state.borrow_mut().use_deterministic_text = true;
        self
    }

    /// Paints the page before its images arrive; they appear from `tick_event_loop`.
    #[must_use]
    pub fn with_deferred_images(mut self) -> Self {
        self.defer_images = true;
        self
    }

    /// Saves responses that are files instead of pages into `dir`.
    #[must_use]
    pub fn with_download_dir(mut self, dir: PathBuf) -> Self {
        self.download_dir = Some(dir);
        self
    }

    /// Lets the owner cancel running loads from another thread.
    #[must_use]
    pub fn with_navigation_gate(mut self, gate: NavigationGate) -> Self {
        self.generation.set(gate.current());
        self.gate = gate;
        self
    }

    /// Marks the following navigation as belonging to `generation` of the gate.
    pub fn begin_generation(&self, generation: u64) {
        self.generation.set(generation);
    }

    /// Sets the physical-pixel viewport together with its device scale (DPI times zoom).
    pub fn set_viewport(&self, bounds: ViewportBounds, scale: f32) -> EngineResult<()> {
        let scale = scale.clamp(0.25, 8.0);
        {
            let mut st = self.state.borrow_mut();
            if st.bounds == bounds && (st.scale - scale).abs() < f32::EPSILON {
                return Ok(());
            }
            st.bounds = bounds;
            st.scale = scale;
        }
        self.restyle_and_repaint(true);
        Ok(())
    }

    /// The latest painted frame and its serial number, without copying the pixels.
    #[must_use]
    pub fn shared_frame(&self) -> Option<(u64, Arc<Framebuffer>)> {
        let st = self.state.borrow();
        let page = st.page.as_ref().filter(|_| !st.suspended)?;
        Some((st.frame_serial, Arc::clone(&page.framebuffer)))
    }

    /// Reloads the current page from the network, ignoring the HTTP cache.
    pub fn hard_reload(&self) -> EngineResult<()> {
        let url = self
            .current_url()
            .ok_or_else(|| EngineError::Render(String::from("no active URL to reload")))?;
        self.load_address(&url, false, true)
    }

    /// Tells the host again which page is loaded, for example when it returns from an error
    /// screen to the page underneath. Returns `false` when no page has loaded yet.
    pub fn announce_page(&self) -> bool {
        let page = {
            let st = self.state.borrow();
            st.page
                .as_ref()
                .map(|p| (p.title.clone(), p.address.clone()))
        };
        let Some((title, address)) = page else {
            return false;
        };
        self.emit(EngineEvent::TitleChanged(title));
        self.emit(EngineEvent::UrlChanged(address));
        self.emit(EngineEvent::LoadFinished);
        true
    }

    /// Current physical viewport and device scale.
    #[must_use]
    pub fn viewport(&self) -> (ViewportBounds, f32) {
        let st = self.state.borrow();
        (st.bounds, st.scale)
    }

    /// Attaches a custom `HttpClient` (e.g. with adblock shield or test TLS roots).
    #[must_use]
    pub fn with_http_client(mut self, client: HttpClient) -> Self {
        self.net = Arc::new(client);
        self
    }

    /// Returns a clone of the most recently rasterized RGBA `Framebuffer`.
    #[must_use]
    pub fn framebuffer(&self) -> Option<Framebuffer> {
        self.state
            .borrow()
            .page
            .as_ref()
            .map(|p| Framebuffer::clone(&p.framebuffer))
    }

    /// Returns a clone of the most recent `DisplayList`.
    #[must_use]
    pub fn display_list(&self) -> Option<DisplayList> {
        self.state
            .borrow()
            .page
            .as_ref()
            .map(|p| p.display_list.clone())
    }

    /// Returns current `(scroll_x, scroll_y)` in CSS pixels.
    #[must_use]
    pub fn scroll_offset(&self) -> (f32, f32) {
        let st = self.state.borrow();
        (st.scroll_x, st.scroll_y)
    }

    /// Performs viewport hit-testing against the currently loaded `LayoutTree`.
    #[must_use]
    pub fn hit_test_at(&self, x: f32, y: f32) -> Option<NodeId> {
        let st = self.state.borrow();
        let page = st.page.as_ref()?;
        hit_test(&page.layout, x / st.scale, y / st.scale)
    }

    /// Evaluates JavaScript in the active page realm, re-laying out and repainting if DOM changed,
    /// or dirty-rect repainting only changed `<video>`/`<canvas>` regions if surfaces updated.
    pub fn eval_script(&self, source: &str) -> EngineResult<String> {
        let (formatted, dirty, video_frames, canvas_surfaces, drm_reqs, fs_changes) = {
            let mut st = self.state.borrow_mut();
            let page = st
                .page
                .as_mut()
                .ok_or_else(|| EngineError::Render(String::from("no active page")))?;
            let val = page
                .js
                .eval_script(source)
                .map_err(|e| EngineError::Render(e.to_string()))?;
            let _ = page.js.run_microtasks();
            let text = page.js.format_val(val);
            let dirty = page.js.is_dom_dirty();
            if dirty {
                page.js.clear_dom_dirty();
            }
            let video_frames = page.webapi.take_dirty_video_frames();
            let canvas_surfaces = page.webapi.take_dirty_canvas_surfaces();
            let drm_reqs = page.webapi.take_drm_fallback_requests();
            let fs_changes = page.webapi.take_fullscreen_changes();
            (
                text,
                dirty,
                video_frames,
                canvas_surfaces,
                drm_reqs,
                fs_changes,
            )
        };
        self.emit_drm_and_fullscreen(drm_reqs, fs_changes);
        if dirty {
            self.apply_media_and_canvas_surfaces(video_frames, canvas_surfaces);
            self.restyle_and_repaint(true);
        } else if !video_frames.is_empty() || !canvas_surfaces.is_empty() {
            let _ = self.repaint_dirty_surfaces(video_frames, canvas_surfaces);
        }
        Ok(formatted)
    }

    /// Advances pending Web API I/O, JS timers, microtasks, and rAF frames and repaints if DOM
    /// or `<video>`/`<canvas>` surfaces changed.
    pub fn tick_event_loop(&self, max_turns: usize) -> EngineResult<usize> {
        let images_arrived = self.store_arrived_images();
        let (turns, dirty, video_frames, canvas_surfaces, drm_reqs, fs_changes) = {
            let mut st = self.state.borrow_mut();
            let Some(page) = st.page.as_mut() else {
                return Ok(0);
            };
            let mut turns = page
                .webapi
                .pump(page.js.vm_mut())
                .map_err(|e| EngineError::Render(e.to_string()))?;
            turns += page
                .js
                .run_event_loop_until_idle(max_turns)
                .map_err(|e| EngineError::Render(e.to_string()))?;
            let dirty = page.js.is_dom_dirty();
            if dirty {
                page.js.clear_dom_dirty();
            }
            let video_frames = page.webapi.take_dirty_video_frames();
            let canvas_surfaces = page.webapi.take_dirty_canvas_surfaces();
            let drm_reqs = page.webapi.take_drm_fallback_requests();
            let fs_changes = page.webapi.take_fullscreen_changes();
            (
                turns,
                dirty,
                video_frames,
                canvas_surfaces,
                drm_reqs,
                fs_changes,
            )
        };
        self.emit_drm_and_fullscreen(drm_reqs, fs_changes);
        if dirty {
            self.apply_media_and_canvas_surfaces(video_frames, canvas_surfaces);
            self.restyle_and_repaint(true);
        } else if images_arrived {
            self.apply_media_and_canvas_surfaces(video_frames, canvas_surfaces);
            self.restyle_and_repaint(false);
        } else if !video_frames.is_empty() || !canvas_surfaces.is_empty() {
            let _ = self.repaint_dirty_surfaces(video_frames, canvas_surfaces);
        }
        Ok(turns + usize::from(images_arrived))
    }

    /// Advances active `<video>`/`<audio>` playback by `delta_secs`, uploads newly decoded
    /// frames into `VideoSurfaceRegistry`, and repaints ONLY the dirty `<video>` rects.
    pub fn advance_media(&self, delta_secs: f64) -> EngineResult<Vec<Rect>> {
        let video_frames = {
            let mut st = self.state.borrow_mut();
            let Some(page) = st.page.as_mut() else {
                return Ok(Vec::new());
            };
            let frames = page
                .webapi
                .advance_media(page.js.vm_mut(), delta_secs)
                .map_err(|e| EngineError::Render(e.to_string()))?;
            let _ = page.js.run_microtasks();
            frames
        };
        Ok(self.repaint_dirty_surfaces(video_frames, Vec::new()))
    }

    /// Returns the dirty rects computed during the most recent display-list diff / repaint.
    #[must_use]
    pub fn last_dirty_rects(&self) -> Vec<Rect> {
        self.state.borrow().last_dirty_rects.clone()
    }

    fn emit_drm_and_fullscreen(&self, drm_reqs: Vec<DrmFallbackRequest>, fs_changes: Vec<bool>) {
        for req in drm_reqs {
            self.emit(EngineEvent::DrmFallbackRequested {
                origin: req.origin,
                url: req.url,
                key_system: req.key_system,
            });
        }
        for is_fs in fs_changes {
            self.emit(EngineEvent::FullScreenChanged(is_fs));
        }
    }

    fn apply_media_and_canvas_surfaces(
        &self,
        video_frames: Vec<DirtyVideoFrame>,
        canvas_surfaces: Vec<DirtyCanvasSurface>,
    ) {
        if video_frames.is_empty() && canvas_surfaces.is_empty() {
            return;
        }
        let mut st = self.state.borrow_mut();
        let mut new_bindings = Vec::with_capacity(video_frames.len() + canvas_surfaces.len());
        for f in video_frames {
            let handle = VideoSurfaceHandle(f.surface_id);
            let format = match f.frame.format {
                velo_media::PixelFormat::Rgba8 => VideoPixelFormat::Rgba8,
                velo_media::PixelFormat::Nv12 => VideoPixelFormat::Nv12,
            };
            st.video_surfaces.upsert(
                handle,
                VideoFrameSurface {
                    width: f.frame.width,
                    height: f.frame.height,
                    format,
                    data: f.frame.data,
                    dxgi_handle: f.frame.dxgi_handle,
                    frame_seq: f.frame_seq,
                },
            );
            new_bindings.push((f.node_id, (handle, f.frame_seq)));
        }
        for c in canvas_surfaces {
            let handle = VideoSurfaceHandle(c.surface_id);
            st.video_surfaces.upsert(
                handle,
                VideoFrameSurface {
                    width: c.width,
                    height: c.height,
                    format: VideoPixelFormat::Rgba8,
                    data: c.rgba,
                    dxgi_handle: None,
                    frame_seq: c.frame_seq,
                },
            );
            new_bindings.push((c.node_id, (handle, c.frame_seq)));
        }
        if let Some(page) = st.page.as_mut() {
            for (nid, binding) in new_bindings {
                page.video_bindings.insert(nid, binding);
            }
        }
    }

    fn repaint_dirty_surfaces(
        &self,
        video_frames: Vec<DirtyVideoFrame>,
        canvas_surfaces: Vec<DirtyCanvasSurface>,
    ) -> Vec<Rect> {
        if video_frames.is_empty() && canvas_surfaces.is_empty() {
            return Vec::new();
        }
        self.apply_media_and_canvas_surfaces(video_frames, canvas_surfaces);
        let mut st = self.state.borrow_mut();
        if st.suspended {
            return Vec::new();
        }
        let Some(mut page) = st.page.take() else {
            return Vec::new();
        };
        let clear = EngineState::canvas_color(&page);
        st.build_display_list(&mut page);
        let dirty = st.damage.diff_and_update(&page.display_list);
        if !dirty.is_empty() {
            rasterize_dirty_rects_with_video(
                Arc::make_mut(&mut page.framebuffer),
                &page.display_list,
                &st.image_cache,
                &st.video_surfaces,
                clear,
                &dirty,
            );
            st.frame_serial += 1;
        }
        st.last_dirty_rects.clone_from(&dirty);
        st.page = Some(page);
        dirty
    }

    /// Returns any non-fatal script errors recorded while loading the active page.
    #[must_use]
    pub fn script_errors(&self) -> Vec<String> {
        self.state
            .borrow()
            .page
            .as_ref()
            .map(|p| p.script_errors.clone())
            .unwrap_or_default()
    }

    fn emit(&self, event: EngineEvent) {
        if let Some(cb) = &self.on_event {
            cb(event);
        }
    }

    fn load_url(&self, url: &str, push_history: bool) -> EngineResult<()> {
        self.load_address(url, push_history, false)
    }

    fn load_address(&self, url: &str, push_history: bool, bypass_cache: bool) -> EngineResult<()> {
        if is_internal_url(url) {
            // The shell renders these itself. Refuse before anything touches the network.
            return Err(EngineError::NavigationFailed {
                url: url.to_owned(),
                reason: String::from("internal page"),
            });
        }
        let (address, view_source) = match url.strip_prefix(VIEW_SOURCE) {
            Some(address) => (address, true),
            None => (url, false),
        };
        match HttpRequest::get(address) {
            Ok(mut request) => {
                request.bypass_cache = bypass_cache;
                self.load_request(request, push_history, view_source)
            }
            Err(e) => self.fail_load(url, LoadAbort::from_net(&e)),
        }
    }

    /// Reports a failed load to the shell. A cancelled load is silent: its replacement
    /// is already running.
    fn fail_load(&self, url: &str, abort: LoadAbort) -> EngineResult<()> {
        if let LoadAbort::Failed { kind, detail } = &abort {
            self.emit(EngineEvent::LoadFailed {
                url: url.to_owned(),
                kind: *kind,
                detail: detail.clone(),
            });
        }
        Err(abort.into_engine_error(url))
    }

    fn load_request(
        &self,
        request: HttpRequest,
        push_history: bool,
        view_source: bool,
    ) -> EngineResult<()> {
        let prefix = if view_source { VIEW_SOURCE } else { "" };
        let url = format!("{prefix}{}", request.url);
        self.emit(EngineEvent::LoadStarted);
        self.load_document(request, push_history, view_source)
            .or_else(|abort| self.fail_load(&url, abort))
    }

    fn load_document(
        &self,
        request: HttpRequest,
        push_history: bool,
        view_source: bool,
    ) -> Result<(), LoadAbort> {
        let resp = self.fetch_document(request)?;
        if !view_source && self.save_download(&resp)? {
            self.emit(EngineEvent::LoadFinished);
            return Ok(());
        }

        let final_url = resp.final_url.clone();
        let prefix = if view_source { VIEW_SOURCE } else { "" };
        let address = format!("{prefix}{final_url}");
        let parsed = parse_html(&document_source(&resp, view_source));
        let doc = parsed.document;

        // Collect render-blocking resources in document order, then fetch them together.
        let mut blocking: Vec<(ParsedUrl, &'static str)> = Vec::new();
        let mut sheet_slots: Vec<Result<String, usize>> = Vec::new();
        for node in doc.nodes.iter().map(|n| n.id) {
            match doc.tag_name(node) {
                Some("style") => sheet_slots.push(Ok(doc.text_content(node))),
                Some("link") => {
                    let is_sheet = doc.get_attribute(node, "rel").is_some_and(|r| {
                        r.split_ascii_whitespace()
                            .any(|w| w.eq_ignore_ascii_case("stylesheet"))
                    });
                    if is_sheet
                        && let Some(href) = doc.get_attribute(node, "href")
                        && let Ok(resolved) = final_url.resolve(href)
                    {
                        sheet_slots.push(Err(blocking.len()));
                        blocking.push((resolved, "stylesheet"));
                    }
                }
                _ => {}
            }
        }
        let mut script_errors = Vec::new();
        let mut script_slots = Vec::with_capacity(parsed.scripts.len());
        for script in &parsed.scripts {
            script_slots.push(script.src.as_ref().map(|src| {
                final_url.resolve(src).map(|resolved| {
                    blocking.push((resolved, "script"));
                    blocking.len() - 1
                })
            }));
        }
        let fetched = self.fetch_blocking_resources(&final_url, &blocking)?;

        let mut sheets = vec![user_agent_stylesheet()];
        for slot in sheet_slots {
            let css_text = match slot {
                Ok(inline) => inline,
                Err(index) => match &fetched[index] {
                    Ok(css) => String::from_utf8_lossy(&css.body).into_owned(),
                    Err(_) => continue,
                },
            };
            sheets.push(OriginStylesheet {
                origin: StyleOrigin::Author,
                sheet: parse_stylesheet(&css_text),
            });
        }

        // The old page's images are irrelevant now; dropping the loader aborts them.
        *self.images.borrow_mut() = ImageLoader::default();
        self.request_images(&final_url, image_sources(&doc));
        if !self.defer_images {
            self.wait_for_images()?;
        }

        // Attach DOM and Web Platform APIs to `velo-js`, then execute page `<script>` elements
        let initial_media = media_context_from_state(&self.state.borrow());
        let mut js = JsRuntime::new();
        js.attach_dom(doc);
        let webapi = install_web_apis_on_runtime(
            &mut js,
            WebApiConfig {
                url: final_url.to_string(),
                storage_path: None,
                media: initial_media,
                http_client: Arc::clone(&self.net),
                runtime: Arc::clone(&self.rt),
            },
        )
        .map_err(|e| LoadAbort::render(format!("failed to init web APIs: {e}")))?;
        let mut mod_resolver = HttpModuleResolver {
            rt: &self.rt,
            net: &self.net,
            base_url: final_url.clone(),
        };

        for (idx, (script, slot)) in parsed.scripts.iter().zip(script_slots).enumerate() {
            let (spec_url, source) = match slot {
                Some(Ok(index)) => match &fetched[index] {
                    Ok(resp) => (
                        resp.final_url.to_string(),
                        String::from_utf8_lossy(&resp.body).into_owned(),
                    ),
                    Err(e) => {
                        script_errors
                            .push(format!("script fetch `{}` failed: {e}", blocking[index].0));
                        continue;
                    }
                },
                Some(Err(e)) => {
                    script_errors.push(format!("script URL failed: {e}"));
                    continue;
                }
                None => (
                    format!("{final_url}#inline-script-{idx}"),
                    script.inline_source.clone(),
                ),
            };

            if source.trim().is_empty() {
                continue;
            }
            let exec_res = if script.is_module {
                js.eval_module(&spec_url, &source, &mut mod_resolver)
                    .map(|_| ())
            } else {
                js.eval_script(&source).map(|_| ())
            };
            if let Err(err) = exec_res {
                script_errors.push(err.to_string());
            }
            if let Err(err) = js.run_microtasks() {
                script_errors.push(err.to_string());
            }
        }
        let vm = js.vm_mut();
        let event = vm.heap.alloc_plain(Some(vm.object_proto));
        velo_webapi::helpers::set_prop_str(vm, event, "type", "load");
        velo_webapi::helpers::set_prop_val(
            vm,
            event,
            "target",
            velo_js::JsVal::from_obj(vm.global),
        );
        if let Err(err) = velo_webapi::helpers::fire_target_event(
            vm,
            vm.global,
            "load",
            velo_js::JsVal::from_obj(event),
        ) {
            script_errors.push(err.to_string());
        }
        js.clear_dom_dirty();
        // Scripts can run for a while; a newer navigation wins over their result.
        if self.gate.current() != self.generation.get() {
            return Err(LoadAbort::Cancelled);
        }

        let title = js.dom_document().and_then(|d| {
            d.find_first_tag(d.root, "title")
                .map(|tid| d.text_content(tid).trim().to_owned())
                .filter(|t| !t.is_empty())
        });
        let video_frames = webapi.take_dirty_video_frames();
        let canvas_surfaces = webapi.take_dirty_canvas_surfaces();
        let init_drm_reqs = webapi.take_drm_fallback_requests();
        let init_fs_changes = webapi.take_fullscreen_changes();
        let has_hover_rules = sheets.iter().skip(1).any(|s| uses_hover(&s.sheet.rules));

        {
            let mut st = self.state.borrow_mut();
            st.suspended = false;
            st.scroll_x = 0.0;
            st.scroll_y = 0.0;
            st.element_states.clear();
            st.input = InputState::default();

            if push_history {
                let url_str = address.clone();
                let keep_len = st.history_index + 1;
                if !st.history.is_empty() && keep_len < st.history.len() {
                    st.history.truncate(keep_len);
                }
                if st.history.last().map(String::as_str) != Some(url_str.as_str()) {
                    st.history.push(url_str);
                }
                st.history_index = st.history.len().saturating_sub(1);
            }

            let viewport = st.css_viewport();
            st.page = Some(LoadedPage {
                url: final_url.clone(),
                address: address.clone(),
                title: if view_source {
                    address.clone()
                } else {
                    title.unwrap_or_else(|| final_url.host.clone())
                },
                js,
                webapi,
                stylesheets: sheets,
                has_hover_rules,
                styles: StyleTree::default(),
                layout: LayoutTree::new(viewport, 0.0, 0.0),
                natural_sizes: HashMap::new(),
                video_bindings: HashMap::new(),
                display_list: DisplayList::default(),
                framebuffer: Arc::new(Framebuffer::new(1, 1, Rgba::WHITE)),
                script_errors,
            });
        }
        self.store_arrived_images();
        self.apply_media_and_canvas_surfaces(video_frames, canvas_surfaces);
        self.restyle_and_repaint(true);
        if let Some(fragment) = &final_url.fragment {
            self.scroll_to_fragment(fragment);
        }

        self.emit_drm_and_fullscreen(init_drm_reqs, init_fs_changes);
        self.announce_page();
        Ok(())
    }

    /// Moves decoded images from the loader into the cache. Returns whether any arrived.
    fn store_arrived_images(&self) -> bool {
        let arrived = self.images.borrow_mut().drain();
        let mut stored = false;
        let mut blocked = 0;
        {
            let mut st = self.state.borrow_mut();
            for result in arrived {
                blocked += usize::from(result.blocked);
                let Some(image) = result.image else {
                    continue;
                };
                stored = true;
                if let Some(page) = st.page.as_mut() {
                    page.natural_sizes.insert(
                        result.key.clone(),
                        (image.width as f32, image.height as f32),
                    );
                }
                st.image_cache.insert(result.key, image);
            }
        }
        for _ in 0..blocked {
            self.emit(EngineEvent::AdBlocked);
        }
        stored
    }

    fn restyle_and_repaint(&self, recompute_style: bool) {
        self.repaint(if recompute_style {
            Repaint::Style
        } else {
            Repaint::Layout
        });
    }

    fn repaint(&self, level: Repaint) {
        let mut new_images = Vec::new();
        {
            let mut st = self.state.borrow_mut();
            if st.suspended {
                return;
            }
            let Some(mut page) = st.page.take() else {
                return;
            };
            st.refresh(&mut page, level);
            if level == Repaint::Style
                && let Some(doc) = page.js.dom_document()
            {
                new_images = image_sources(doc);
            }
            st.page = Some(page);
        }
        if !new_images.is_empty()
            && let Some(url) = self.state.borrow().page.as_ref().map(|p| p.url.clone())
        {
            self.request_images(&url, new_images);
        }
    }
}

const VIEW_SOURCE: &str = "view-source:";

/// How much of the pipeline has to run again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Repaint {
    Paint,
    Layout,
    Style,
}

impl EngineState {
    /// CSS-pixel viewport: the physical content area divided by the device scale.
    fn css_viewport(&self) -> Rect {
        Rect::new(
            0.0,
            0.0,
            self.bounds.width.max(1) as f32 / self.scale,
            self.bounds.height.max(1) as f32 / self.scale,
        )
    }

    fn refresh(&mut self, page: &mut LoadedPage, level: Repaint) {
        let media = media_context_from_state(self);
        page.webapi.set_media_context(media);
        let viewport = self.css_viewport();
        {
            let Some(doc) = page.js.dom_document() else {
                return;
            };
            if level >= Repaint::Style {
                page.styles = compute_styles(doc, &page.stylesheets, media, &self.element_states);
            }
            if level >= Repaint::Layout {
                let mut images = HashMap::new();
                for node in doc.find_all_tags(doc.root, "img") {
                    if let Some(size) = doc
                        .get_attribute(node, "src")
                        .and_then(|src| page.natural_sizes.get(src))
                    {
                        images.insert(node, *size);
                    }
                }
                let shaper: &dyn TextShaper = if self.use_deterministic_text {
                    &DeterministicTextShaper
                } else {
                    &self.shaper
                };
                let scroll = (self.scroll_x, self.scroll_y);
                page.layout = compute_layout_with_images(
                    doc,
                    &page.styles,
                    viewport,
                    scroll,
                    shaper,
                    &images,
                );
                // A shorter page or taller window must not leave the view past the end.
                let limit = max_scroll(&page.layout);
                let clamped = (scroll.0.min(limit.0), scroll.1.min(limit.1));
                if clamped != scroll {
                    (self.scroll_x, self.scroll_y) = clamped;
                    page.layout = compute_layout_with_images(
                        doc,
                        &page.styles,
                        viewport,
                        clamped,
                        shaper,
                        &images,
                    );
                }
                self.input.reveal_caret(doc, &mut page.layout, shaper);
            }
        }
        page.layout.scroll_x = self.scroll_x;
        page.layout.scroll_y = self.scroll_y;
        self.build_display_list(page);
        self.last_dirty_rects = self.damage.diff_and_update(&page.display_list);
        page.framebuffer = Arc::new(rasterize_software_with_video(
            &page.display_list,
            &self.image_cache,
            &self.video_surfaces,
            Self::canvas_color(page),
        ));
        self.frame_serial += 1;
    }

    /// Rebuilds the display list in physical pixels.
    fn build_display_list(&self, page: &mut LoadedPage) {
        let Some(doc) = page.js.dom_document() else {
            return;
        };
        let mut list =
            build_display_list_with_video(doc, &page.styles, &page.layout, &page.video_bindings);
        let shaper: &dyn TextShaper = if self.use_deterministic_text {
            &DeterministicTextShaper
        } else {
            &self.shaper
        };
        self.input
            .paint_overlay(doc, &page.layout, shaper, &mut list.commands);
        page.display_list = list.scaled(self.scale);
        // Cover the whole surface even when the scaled size is not a whole number.
        page.display_list.viewport = Rect::new(
            0.0,
            0.0,
            self.bounds.width.max(1) as f32,
            self.bounds.height.max(1) as f32,
        );
    }

    /// The root background covers the whole canvas, as CSS requires; white otherwise.
    fn canvas_color(page: &LoadedPage) -> Rgba {
        let Some(doc) = page.js.dom_document() else {
            return Rgba::WHITE;
        };
        ["html", "body"]
            .iter()
            .filter_map(|tag| doc.find_first_tag(doc.root, tag))
            .filter_map(|node| page.styles.get(node))
            .map(|style| style.box_props.background_color)
            .find(|color| color.a == 255)
            .unwrap_or(Rgba::WHITE)
    }
}

/// Distinct `<img src>` values in document order.
fn image_sources(doc: &Document) -> Vec<String> {
    doc.find_all_tags(doc.root, "img")
        .into_iter()
        .filter_map(|node| doc.get_attribute(node, "src"))
        .filter(|src| !src.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Without `:hover` rules, moving the mouse never has to restyle the page.
fn uses_hover(rules: &[velo_style::Rule]) -> bool {
    format!("{rules:?}").contains("Hover")
}

fn media_context_from_state(st: &EngineState) -> MediaContext {
    let viewport = st.css_viewport();
    MediaContext {
        viewport_width: viewport.width,
        viewport_height: viewport.height,
        prefers_dark: matches!(st.color_scheme, WebColorScheme::Dark),
    }
}

impl RenderEngine for VeloNativeEngine {
    fn navigate(&self, url: &str) -> EngineResult<()> {
        self.load_url(url, true)
    }

    fn reload(&self) -> EngineResult<()> {
        let url = self
            .current_url()
            .ok_or_else(|| EngineError::Render(String::from("no active URL to reload")))?;
        self.load_url(&url, false)
    }

    fn go_back(&self) -> EngineResult<()> {
        let target = {
            let mut st = self.state.borrow_mut();
            if st.history_index == 0 || st.history.is_empty() {
                return Ok(());
            }
            st.history_index -= 1;
            st.history[st.history_index].clone()
        };
        self.load_url(&target, false)
    }

    fn go_forward(&self) -> EngineResult<()> {
        let target = {
            let mut st = self.state.borrow_mut();
            if st.history.is_empty() || st.history_index + 1 >= st.history.len() {
                return Ok(());
            }
            st.history_index += 1;
            st.history[st.history_index].clone()
        };
        self.load_url(&target, false)
    }

    fn set_bounds(&self, bounds: ViewportBounds) -> EngineResult<()> {
        let scale = self.state.borrow().scale;
        self.set_viewport(bounds, scale)
    }

    fn set_visible(&self, visible: bool) -> EngineResult<()> {
        let mut st = self.state.borrow_mut();
        st.visible = visible;
        if let Some(page) = st.page.as_mut() {
            let _ = page.webapi.set_visibility(page.js.vm_mut(), visible);
        }
        Ok(())
    }

    fn set_color_scheme(&self, scheme: WebColorScheme) -> EngineResult<()> {
        self.state.borrow_mut().color_scheme = scheme;
        self.restyle_and_repaint(true);
        Ok(())
    }

    fn set_low_memory_mode(&self, low_memory: bool) -> EngineResult<()> {
        let budget = if low_memory {
            LOW_MEMORY_IMAGE_CACHE_BYTES
        } else {
            DEFAULT_IMAGE_CACHE_BYTES
        };
        let mut st = self.state.borrow_mut();
        st.image_cache.set_budget(budget);
        if let Some(page) = &mut st.page {
            page.webapi.set_low_memory(low_memory);
            if low_memory {
                let _ = page.js.collect_garbage();
            }
        }
        Ok(())
    }

    fn try_suspend(&self) -> EngineResult<()> {
        let mut st = self.state.borrow_mut();
        st.suspended = true;
        st.image_cache.clear();
        if let Some(page) = &mut st.page {
            page.framebuffer = Arc::new(Framebuffer::new(1, 1, Rgba::WHITE));
        }
        Ok(())
    }

    fn resume(&self) -> EngineResult<()> {
        let page = {
            let mut st = self.state.borrow_mut();
            st.suspended = false;
            st.page.as_ref().and_then(|p| {
                let doc = p.js.dom_document()?;
                Some((p.url.clone(), image_sources(doc)))
            })
        };
        // Suspending dropped the decoded pixels; the HTTP cache usually still has them.
        if let Some((url, sources)) = page {
            *self.images.borrow_mut() = ImageLoader::default();
            self.request_images(&url, sources);
        }
        self.restyle_and_repaint(false);
        Ok(())
    }

    fn browser_process_id(&self) -> Option<u32> {
        Some(std::process::id())
    }

    fn current_url(&self) -> Option<String> {
        self.state.borrow().page.as_ref().map(|p| p.address.clone())
    }
}

impl EngineStateSnapshot for VeloNativeEngine {
    fn capture_snapshot(&self) -> EngineResult<TabRestoreSnapshot> {
        let st = self.state.borrow();
        let url = st
            .page
            .as_ref()
            .map(|p| p.url.to_string())
            .unwrap_or_default();
        let mut controls = Vec::new();
        if let Some(doc) = st.page.as_ref().and_then(|p| p.js.dom_document()) {
            for tag in ["input", "textarea", "select"] {
                for (index, node) in doc.find_all_tags(doc.root, tag).into_iter().enumerate() {
                    let Some(state) = doc.form_states.get(&node) else {
                        continue;
                    };
                    let attr = |key| doc.get_attribute(node, key).unwrap_or_default().to_owned();
                    let kind = attr("type").to_ascii_lowercase();
                    if matches!(kind.as_str(), "password" | "file" | "hidden")
                        || attr("autocomplete").eq_ignore_ascii_case("off")
                    {
                        continue;
                    }
                    controls.push(velo_engine::traits::RestoreControl {
                        tag: tag.into(),
                        index,
                        id: attr("id"),
                        name: attr("name"),
                        kind,
                        value: state.value.clone(),
                        checked: state.checked,
                        selected: state.selected_index,
                    });
                }
            }
        }
        Ok(TabRestoreSnapshot {
            controls,
            url,
            scroll_x: st.scroll_x,
            scroll_y: st.scroll_y,
            media_time_secs: st.page.as_ref().and_then(|p| p.webapi.playback_time()),
            history_urls: st.history.clone(),
            history_index: st.history_index,
        })
    }

    fn restore_snapshot(&self, snapshot: &TabRestoreSnapshot) -> EngineResult<()> {
        {
            let mut st = self.state.borrow_mut();
            st.history.clone_from(&snapshot.history_urls);
            st.history_index = snapshot.history_index;
        }
        if !snapshot.url.is_empty() {
            self.load_url(&snapshot.url, false)?;
        }
        {
            let mut st = self.state.borrow_mut();
            if let Some(page) = &mut st.page {
                if page.url.to_string() != snapshot.url {
                    return Ok(());
                }
                if let Some(dom) = &mut page.js.vm_mut().dom {
                    let doc = &mut dom.doc;
                    for c in &snapshot.controls {
                        let Some(&node) = doc.find_all_tags(doc.root, &c.tag).get(c.index) else {
                            continue;
                        };
                        if doc.get_attribute(node, "id").unwrap_or_default() != c.id
                            || doc.get_attribute(node, "name").unwrap_or_default() != c.name
                            || !doc
                                .get_attribute(node, "type")
                                .unwrap_or_default()
                                .eq_ignore_ascii_case(&c.kind)
                        {
                            continue;
                        }
                        if let Some(v) = &c.value {
                            doc.set_control_value(node, v.clone());
                        }
                        if let Some(v) = c.checked {
                            doc.set_control_checked(node, v);
                        }
                        if let Some(v) = c.selected {
                            doc.set_select_selected_index(node, v);
                        }
                    }
                }
                if let Some(time) = snapshot.media_time_secs.filter(|t| t.is_finite()) {
                    page.js.eval_script(&format!("(function(){{ const el=document.querySelector('video') || document.querySelector('audio'); if(el) el.currentTime={time}; }})();")).map_err(|e|EngineError::Render(e.to_string()))?;
                }
            }
            st.scroll_x = snapshot.scroll_x;
            st.scroll_y = snapshot.scroll_y;
        }
        self.restyle_and_repaint(false);
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use velo_engine::{EngineInputSink, MouseButton};

    fn encode_solid_png(color: [u8; 4]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut buf, 2, 2);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().expect("png header");
            let mut pixels = Vec::with_capacity(16);
            for _ in 0..4 {
                pixels.extend_from_slice(&color);
            }
            writer.write_image_data(&pixels).expect("png data");
        }
        buf
    }

    fn spawn_local_site() -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let port = listener.local_addr().expect("addr").port();
        let png_bytes = encode_solid_png([0, 200, 255, 255]);

        let page1 = r#"<!DOCTYPE html>
<html>
<head>
  <title>Velo Page 1</title>
  <link rel="stylesheet" href="/style.css">
</head>
<body>
  <header id="hdr">
    <div id="brand"></div>
    <a id="next" href="/page2">Next</a>
  </header>
  <main id="grid">
    <div id="card"></div>
    <img id="badge" src="/badge.png">
  </main>
</body>
</html>"#;

        let css = r"
            body { margin: 0px; }
            #hdr { display: flex; width: 320px; height: 40px; }
            #brand { width: 120px; height: 40px; background-color: #ff0000; }
            #next { display: block; width: 200px; height: 40px; background-color: #0000ff; color: #ffffff; }
            #grid { display: grid; width: 320px; grid-template-columns: 160px 160px; grid-template-rows: 100px; }
            #card { background-color: #ffaa00; }
            #badge { width: 160px; height: 100px; }
        ";

        let page2 = r#"<!DOCTYPE html>
<html>
<head><title>Velo Page 2</title></head>
<body style="margin: 0px;">
  <div id="banner" style="width: 320px; height: 140px; background-color: #00cc44;">Page 2</div><script>var loaded = ""; window.addEventListener("load", () => { loaded = encodeURIComponent("a/b"); });</script><input id="draft"><input type="password" id="secret">
</body>
</html>"#;

        let handle = thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut req_buf = [0_u8; 2048];
                let Ok(n) = stream.read(&mut req_buf) else {
                    continue;
                };
                if n == 0 {
                    continue;
                }
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                let path = req_str
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");

                let (ctype, body): (&str, &[u8]) = match path {
                    "/style.css" => ("text/css", css.as_bytes()),
                    "/badge.png" => ("image/png", &png_bytes),
                    "/page2" => ("text/html; charset=utf-8", page2.as_bytes()),
                    "/quit" => {
                        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                        break;
                    }
                    _ => ("text/html; charset=utf-8", page1.as_bytes()),
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
                let _ = stream.flush();
            }
        });

        (format!("http://127.0.0.1:{port}"), handle)
    }

    #[test]
    fn local_html_css_flex_grid_image_renders_pixels_scrolls_and_navigates_links() {
        let (base, server) = spawn_local_site();
        let events: Arc<Mutex<Vec<EngineEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_cb = Arc::clone(&events);

        let engine = VeloNativeEngine::new(
            ViewportBounds::new(0, 0, 320, 100),
            Some(Arc::new(move |ev| {
                if let Ok(mut list) = events_cb.lock() {
                    list.push(ev);
                }
            })),
        )
        .with_deterministic_text();

        // 1. Navigate to Page 1 (HTML + external CSS + Flex + Grid + HTTP PNG image)
        engine
            .navigate(&format!("{base}/"))
            .expect("navigate page1");
        let fb1 = engine.framebuffer().expect("page1 framebuffer");

        // Flex header left (#brand): red at (50, 20)
        assert_eq!(fb1.pixel(50, 20), [255, 0, 0, 255]);
        // Flex header right (#next link): blue background at (250, 20)
        assert_eq!(fb1.pixel(250, 20), [0, 0, 255, 255]);
        // Grid col 0 (#card): orange (#ffaa00) at (50, 90)
        assert_eq!(fb1.pixel(50, 90), [255, 170, 0, 255]);
        // Grid col 1 (#badge decoded PNG): cyan [0, 200, 255, 255] at (240, 90)
        assert_eq!(fb1.pixel(240, 90), [0, 200, 255, 255]);

        // 2. Scroll down 40px -> grid card shifts up into y=20!
        engine.on_wheel(0.0, 40.0).expect("scroll");
        assert_eq!(engine.scroll_offset(), (0.0, 40.0));
        let fb_scrolled = engine.framebuffer().expect("scrolled fb");
        assert_eq!(fb_scrolled.pixel(50, 20), [255, 170, 0, 255]);

        // Scroll back to top and click link `#next` via hit_test -> navigates to /page2!
        engine.on_wheel(0.0, -40.0).expect("scroll back");
        engine
            .on_pointer_down(200.0, 20.0, MouseButton::Primary)
            .expect("click link");
        assert_eq!(
            engine.current_url().as_deref(),
            Some(format!("{base}/page2").as_str())
        );

        assert_eq!(engine.eval_script("loaded").expect("window load"), "a%2Fb");
        let fb2 = engine.framebuffer().expect("page2 framebuffer");
        assert_eq!(fb2.pixel(200, 70), [0, 204, 68, 255]);

        // 3. History back & forward
        engine.go_back().expect("go back");
        assert_eq!(
            engine.current_url().as_deref(),
            Some(format!("{base}/").as_str())
        );
        engine.go_forward().expect("go forward");
        assert_eq!(
            engine.current_url().as_deref(),
            Some(format!("{base}/page2").as_str())
        );

        // 4. Snapshot & restore (hard-discard contract)
        engine.eval_script("document.getElementById('draft').value='hello';document.getElementById('secret').value='private';").expect("input");
        engine.set_low_memory_mode(true).expect("trim");
        let snap = engine.capture_snapshot().expect("capture snapshot");
        assert_eq!(snap.controls.len(), 1);
        assert_eq!(snap.history_urls.len(), 2);
        engine.try_suspend().expect("suspend");
        engine.resume().expect("resume");
        engine.restore_snapshot(&snap).expect("restore snapshot");
        assert_eq!(engine.current_url().as_deref(), Some(snap.url.as_str()));
        assert_eq!(
            engine
                .eval_script("document.getElementById('draft').value")
                .expect("read"),
            "hello"
        );

        // Shut down local server cleanly
        let _ = engine.navigate(&format!("{base}/quit"));
        let _ = server.join();
    }

    #[test]
    fn script_click_mutates_dom_and_style_color_into_rendered_pixels() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind js test server");
        let port = listener.local_addr().expect("addr").port();

        let html = r#"<!DOCTYPE html>
<html>
<head><title>JS Click Test</title></head>
<body style="margin: 0px;">
  <div id="box" style="width: 200px; height: 100px; background-color: #ff0000;">Idle</div>
  <script type="module">
    import { attachToggle } from "/toggle.js";
    attachToggle(document.getElementById("box"));
  </script>
</body>
</html>"#;

        let toggle_js = r##"
            export function attachToggle(el) {
                el.addEventListener("click", () => {
                    el.style.backgroundColor = "#00ff00";
                    el.textContent = "Clicked";
                    el.setAttribute("data-clicked", "yes");
                });
            }
        "##;

        let server = thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut buf = [0_u8; 2048];
                let Ok(n) = stream.read(&mut buf) else {
                    continue;
                };
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (ctype, body): (&str, &[u8]) = match path {
                    "/toggle.js" => ("application/javascript", toggle_js.as_bytes()),
                    "/quit" => {
                        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                        break;
                    }
                    _ => ("text/html; charset=utf-8", html.as_bytes()),
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
                let _ = stream.flush();
            }
        });

        let base = format!("http://127.0.0.1:{port}");
        let engine = VeloNativeEngine::new(ViewportBounds::new(0, 0, 200, 100), None)
            .with_deterministic_text();
        engine.navigate(&format!("{base}/")).expect("navigate");
        assert_eq!(engine.script_errors(), Vec::<String>::new());

        // Before click: `#box` is rendered red `[255, 0, 0, 255]`
        let fb_before = engine.framebuffer().expect("fb before");
        assert_eq!(fb_before.pixel(150, 50), [255, 0, 0, 255]);
        assert_eq!(
            engine
                .eval_script(r#"document.getElementById("box").textContent"#)
                .expect("read text before"),
            "Idle"
        );

        // Dispatch click at (150, 50) -> JS handler mutates style.backgroundColor + textContent -> auto repaint!
        engine
            .on_pointer_down(150.0, 50.0, MouseButton::Primary)
            .expect("click box");
        assert_eq!(engine.script_errors(), Vec::<String>::new());

        let fb_after = engine.framebuffer().expect("fb after");
        assert_eq!(fb_after.pixel(150, 50), [0, 255, 0, 255]);
        assert_eq!(
            engine
                .eval_script(
                    r#"const b = document.getElementById("box"); b.textContent + "|" + b.getAttribute("data-clicked")"#
                )
                .expect("read dom after"),
            "Clicked|yes"
        );

        let _ = engine.navigate(&format!("{base}/quit"));
        let _ = server.join();
    }

    fn mp4_box(fourcc: [u8; 4], payload: &[u8]) -> Vec<u8> {
        let size = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(size as usize);
        out.extend_from_slice(&size.to_be_bytes());
        out.extend_from_slice(&fourcc);
        out.extend_from_slice(payload);
        out
    }

    fn mp4_full_box(fourcc: [u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
        let mut body = Vec::with_capacity(4 + payload.len());
        body.push(version);
        body.extend_from_slice(&flags.to_be_bytes()[1..4]);
        body.extend_from_slice(payload);
        mp4_box(fourcc, &body)
    }

    fn make_fmp4_init_segment(timescale: u32, duration_ticks: u32) -> Vec<u8> {
        let mut ftyp_body = Vec::new();
        ftyp_body.extend_from_slice(b"isom");
        ftyp_body.extend_from_slice(&0_u32.to_be_bytes());
        ftyp_body.extend_from_slice(b"isommp41");
        let ftyp = mp4_box(*b"ftyp", &ftyp_body);

        let mut mvhd_body = vec![0_u8; 8];
        mvhd_body.extend_from_slice(&timescale.to_be_bytes());
        mvhd_body.extend_from_slice(&duration_ticks.to_be_bytes());
        let mvhd = mp4_full_box(*b"mvhd", 0, 0, &mvhd_body);

        let mut tkhd_body = vec![0_u8; 8];
        tkhd_body.extend_from_slice(&1_u32.to_be_bytes());
        let tkhd = mp4_full_box(*b"tkhd", 0, 3, &tkhd_body);

        let mut mdhd_body = vec![0_u8; 8];
        mdhd_body.extend_from_slice(&timescale.to_be_bytes());
        mdhd_body.extend_from_slice(&duration_ticks.to_be_bytes());
        let mdhd = mp4_full_box(*b"mdhd", 0, 0, &mdhd_body);

        let mut hdlr_body = vec![0_u8; 4];
        hdlr_body.extend_from_slice(b"vide");
        hdlr_body.extend_from_slice(&[0_u8; 12]);
        let hdlr = mp4_full_box(*b"hdlr", 0, 0, &hdlr_body);

        let mut avc1_body = vec![0_u8; 24];
        avc1_body.extend_from_slice(&2_u16.to_be_bytes());
        avc1_body.extend_from_slice(&2_u16.to_be_bytes());
        let avc1 = mp4_box(*b"avc1", &avc1_body);

        let mut stsd_body = Vec::new();
        stsd_body.extend_from_slice(&1_u32.to_be_bytes());
        stsd_body.extend_from_slice(&avc1);
        let stsd = mp4_full_box(*b"stsd", 0, 0, &stsd_body);

        let stbl = mp4_box(*b"stbl", &stsd);
        let minf = mp4_box(*b"minf", &stbl);
        let mut mdia_body = Vec::new();
        mdia_body.extend_from_slice(&mdhd);
        mdia_body.extend_from_slice(&hdlr);
        mdia_body.extend_from_slice(&minf);
        let mdia = mp4_box(*b"mdia", &mdia_body);

        let mut trak_body = Vec::new();
        trak_body.extend_from_slice(&tkhd);
        trak_body.extend_from_slice(&mdia);
        let trak = mp4_box(*b"trak", &trak_body);

        let mut moov_body = Vec::new();
        moov_body.extend_from_slice(&mvhd);
        moov_body.extend_from_slice(&trak);
        let moov = mp4_box(*b"moov", &moov_body);

        let mut out = ftyp;
        out.extend_from_slice(&moov);
        out
    }

    fn make_vraw_2x2_payload(rgba: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + 16);
        out.extend_from_slice(b"VRAW");
        out.extend_from_slice(&2_u16.to_be_bytes());
        out.extend_from_slice(&2_u16.to_be_bytes());
        for _ in 0..4 {
            out.extend_from_slice(&rgba);
        }
        out
    }

    fn make_fmp4_media_segment(
        seq: u32,
        base_decode_time: u32,
        sample_duration: u32,
        payload: &[u8],
    ) -> Vec<u8> {
        let mfhd = mp4_full_box(*b"mfhd", 0, 0, &seq.to_be_bytes());
        let tfhd = mp4_full_box(*b"tfhd", 0, 0, &1_u32.to_be_bytes());
        let tfdt = mp4_full_box(*b"tfdt", 0, 0, &base_decode_time.to_be_bytes());

        let mut trun_body = Vec::new();
        trun_body.extend_from_slice(&1_u32.to_be_bytes()); // sample_count = 1
        trun_body.extend_from_slice(&sample_duration.to_be_bytes());
        trun_body.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        let trun = mp4_full_box(*b"trun", 0, 0x0000_0300, &trun_body);

        let mut traf_body = Vec::new();
        traf_body.extend_from_slice(&tfhd);
        traf_body.extend_from_slice(&tfdt);
        traf_body.extend_from_slice(&trun);
        let traf = mp4_box(*b"traf", &traf_body);

        let mut moof_body = Vec::new();
        moof_body.extend_from_slice(&mfhd);
        moof_body.extend_from_slice(&traf);
        let moof = mp4_box(*b"moof", &moof_body);
        let mdat = mp4_box(*b"mdat", payload);

        let mut out = moof;
        out.extend_from_slice(&mdat);
        out
    }

    #[test]
    fn mse_fmp4_video_playback_av_sync_seek_and_dirty_rect_paint() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mse test server");
        let port = listener.local_addr().expect("addr").port();

        let init_seg = make_fmp4_init_segment(1000, 3000);
        let seg0 = make_fmp4_media_segment(1, 0, 1000, &make_vraw_2x2_payload([255, 0, 0, 255]));
        let seg1 = make_fmp4_media_segment(2, 1000, 1000, &make_vraw_2x2_payload([0, 255, 0, 255]));
        let seg2 = make_fmp4_media_segment(3, 2000, 1000, &make_vraw_2x2_payload([0, 0, 255, 255]));

        let html = r#"<!DOCTYPE html>
<html>
<head><title>MSE Video Test</title></head>
<body style="margin: 0px;">
  <video id="v" style="position: absolute; left: 10px; top: 10px; width: 80px; height: 60px;"></video>
  <div id="side" style="position: absolute; left: 100px; top: 10px; width: 40px; height: 40px; background-color: #333333;"></div>
  <script>
    var events = [];
    var mseDone = false;
    var v = document.getElementById("v");
    v.addEventListener("loadedmetadata", () => events.push("loadedmetadata"));
    v.addEventListener("canplay", () => events.push("canplay"));
    v.addEventListener("seeked", () => events.push("seeked"));

    var ms = new MediaSource();
    ms.addEventListener("sourceopen", async () => {
      const sb = ms.addSourceBuffer('video/mp4; codecs="avc1.42E01E"');
      for (const path of ["/init.mp4", "/seg0.m4s", "/seg1.m4s", "/seg2.m4s"]) {
        const resp = await fetch(path);
        const buf = await resp.arrayBuffer();
        sb.appendBuffer(buf);
      }
      ms.endOfStream();
      await v.play();
      mseDone = true;
    });
    v.src = URL.createObjectURL(ms);
  </script>
</body>
</html>"#;

        let server = thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut buf = [0_u8; 2048];
                let Ok(n) = stream.read(&mut buf) else {
                    continue;
                };
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (ctype, body): (&str, &[u8]) = match path {
                    "/init.mp4" => ("video/mp4", &init_seg),
                    "/seg0.m4s" => ("video/mp4", &seg0),
                    "/seg1.m4s" => ("video/mp4", &seg1),
                    "/seg2.m4s" => ("video/mp4", &seg2),
                    "/quit" => {
                        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                        break;
                    }
                    _ => ("text/html; charset=utf-8", html.as_bytes()),
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
                let _ = stream.flush();
            }
        });

        let base = format!("http://127.0.0.1:{port}");
        let engine = VeloNativeEngine::new(ViewportBounds::new(0, 0, 160, 80), None)
            .with_deterministic_text();
        engine.navigate(&format!("{base}/")).expect("navigate mse");

        for _ in 0..200 {
            let _ = engine.tick_event_loop(16).expect("tick");
            if engine.eval_script("mseDone").expect("read mseDone") == "true" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(engine.script_errors(), Vec::<String>::new());
        assert_eq!(engine.eval_script("mseDone").expect("mseDone"), "true");

        let ev_log = engine.eval_script("events.join(',')").expect("events");
        assert!(
            ev_log.contains("loadedmetadata"),
            "expected loadedmetadata in `{ev_log}`"
        );
        assert!(ev_log.contains("canplay"), "expected canplay in `{ev_log}`");

        // Frame 0 (t=0.0s): red inside `<video>` at (40, 40); `#side` box intact at (120, 30)
        let fb0 = engine.framebuffer().expect("fb0");
        assert_eq!(fb0.pixel(40, 40), [255, 0, 0, 255]);
        assert_eq!(fb0.pixel(120, 30), [0x33, 0x33, 0x33, 255]);

        // Advance A/V clock by 1.1s -> selects Frame 1 (green) and repaints ONLY the `<video>` rect!
        let dirty1 = engine.advance_media(1.1).expect("advance media");
        assert_eq!(dirty1, vec![Rect::new(10.0, 10.0, 80.0, 60.0)]);
        let fb1 = engine.framebuffer().expect("fb1");
        assert_eq!(fb1.pixel(40, 40), [0, 255, 0, 255]);
        assert_eq!(fb1.pixel(120, 30), [0x33, 0x33, 0x33, 255]);

        // Seek via JS `v.currentTime = 2.1` -> flushes decoder/audio, fires `seeked`, paints Frame 2 (blue) in video rect only!
        let _ = engine.eval_script("v.currentTime = 2.1").expect("seek");
        assert_eq!(
            engine.last_dirty_rects(),
            vec![Rect::new(10.0, 10.0, 80.0, 60.0)]
        );
        let ev_after_seek = engine.eval_script("events.join(',')").expect("events2");
        assert!(
            ev_after_seek.contains("seeked"),
            "expected seeked in `{ev_after_seek}`"
        );
        let fb2 = engine.framebuffer().expect("fb2");
        assert_eq!(fb2.pixel(40, 40), [0, 0, 255, 255]);
        assert_eq!(fb2.pixel(120, 30), [0x33, 0x33, 0x33, 255]);

        let _ = engine.navigate(&format!("{base}/quit"));
        let _ = server.join();
    }

    #[test]
    fn canvas_paints_into_velo_paint_and_widevine_emits_drm_fallback_event() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind canvas/drm server");
        let port = listener.local_addr().expect("addr").port();

        let html = r##"<!DOCTYPE html>
<html>
<head><title>Canvas + DRM Test</title></head>
<body style="margin: 0px;">
  <canvas id="c2d" width="40" height="40" style="position: absolute; left: 10px; top: 10px; width: 40px; height: 40px;"></canvas>
  <script>
    var drmRejected = "";
    var clearkeyOk = false;
    var visLog = [];
    document.addEventListener("visibilitychange", () => visLog.push(document.visibilityState));

    const ctx = document.getElementById("c2d").getContext("2d");
    ctx.fillStyle = "#ff8800";
    ctx.fillRect(0, 0, 40, 40);

    navigator.requestMediaKeySystemAccess("com.widevine.alpha", [{
      initDataTypes: ["cenc"],
      videoCapabilities: [{ contentType: 'video/mp4; codecs="avc1.42E01E"' }]
    }]).catch(err => { drmRejected = String(err); });

    navigator.requestMediaKeySystemAccess("org.w3.clearkey", [{
      initDataTypes: ["keyids"]
    }]).then(acc => {
      clearkeyOk = (acc.keySystem === "org.w3.clearkey");
    });
  </script>
</body>
</html>"##;

        let server = thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut buf = [0_u8; 2048];
                let Ok(n) = stream.read(&mut buf) else {
                    continue;
                };
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                if path == "/quit" {
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                    break;
                }
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    html.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(html.as_bytes());
                let _ = stream.flush();
            }
        });

        let events: Arc<Mutex<Vec<EngineEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let ev_cb = Arc::clone(&events);
        let base = format!("http://127.0.0.1:{port}");
        let engine = VeloNativeEngine::new(
            ViewportBounds::new(0, 0, 100, 100),
            Some(Arc::new(move |ev| {
                if let Ok(mut list) = ev_cb.lock() {
                    list.push(ev);
                }
            })),
        )
        .with_deterministic_text();

        engine.navigate(&format!("{base}/watch")).expect("navigate");
        let _ = engine.tick_event_loop(16).expect("tick");
        assert_eq!(engine.script_errors(), Vec::<String>::new());

        // 1. `<canvas>` 2D orange fill `#ff8800` painted directly into `velo-paint` framebuffer!
        let fb = engine.framebuffer().expect("fb");
        assert_eq!(fb.pixel(25, 25), [0xff, 0x88, 0x00, 255]);

        // 2. Widevine emitted `EngineEvent::DrmFallbackRequested` while ClearKey succeeded locally!
        assert_eq!(engine.eval_script("clearkeyOk").expect("ck"), "true");
        assert!(
            engine
                .eval_script("drmRejected")
                .expect("drm")
                .contains("NotSupportedError")
        );
        let captured = events.lock().expect("lock").clone();
        assert!(captured.iter().any(|ev| matches!(
            ev,
            EngineEvent::DrmFallbackRequested { origin, url, key_system }
                if origin == &base
                    && url == &format!("{base}/watch")
                    && key_system == "com.widevine.alpha"
        )));

        // 3. `set_visible(false)` updates Page Visibility API
        engine.set_visible(false).expect("hide");
        assert_eq!(
            engine.eval_script("document.visibilityState").expect("vis"),
            "hidden"
        );
        assert_eq!(
            engine.eval_script("visLog.join(',')").expect("log"),
            "hidden"
        );

        let _ = engine.navigate(&format!("{base}/quit"));
        let _ = server.join();
    }

    #[test]
    fn cross_origin_window_open_opener_postmessage_and_sandboxed_iframe_isolation() {
        let mut group = BrowsingContextGroup::new();

        // 1. Main OAuth app on `https://app.velo.test` opens a popup on `https://auth.bank.test`
        let app_ctx = group
            .create_top_level(
                "https://app.velo.test/dashboard",
                r#"<script>
                    var receivedToken = "";
                    var receivedOrigin = "";
                    var rejectedCount = 0;
                    window.addEventListener("message", function(e) {
                        receivedToken = e.data.token;
                        receivedOrigin = e.origin;
                        e.source.postMessage({ ack: "ok-" + e.data.token }, "https://auth.bank.test");
                    });
                    var popup = window.open("https://auth.bank.test/login", "oauth");
                </script>"#,
                velo_security::CoopPolicy::UnsafeNone,
                velo_security::CoepPolicy::UnsafeNone,
            )
            .expect("create app");

        // Fulfill `window.open` popup load (cross-origin auth provider replying via `window.opener.postMessage`)
        let popups = group
            .fulfill_pending_opens(|_url| {
                (
                    String::from(
                        r#"<script>
                            var openerAck = "";
                            window.addEventListener("message", function(e) {
                                openerAck = e.origin + ":" + e.data.ack;
                            });
                            // Wrong targetOrigin MUST be silently dropped
                            window.opener.postMessage({ token: "LEAKED" }, "https://evil.test");
                            // Exact targetOrigin MUST be delivered
                            window.opener.postMessage({ token: "oauth-xyz" }, "https://app.velo.test");
                        </script>"#,
                    ),
                    velo_security::CoopPolicy::UnsafeNone,
                    velo_security::CoepPolicy::UnsafeNone,
                )
            })
            .expect("open popup");
        assert_eq!(popups.len(), 1);
        let auth_ctx = popups[0];

        // Cross-site isolation: app and auth popup run in distinct isolated renderers!
        assert_ne!(group.renderer_of(app_ctx), group.renderer_of(auth_ctx));
        assert_eq!(group.opener_of(auth_ctx), Some(app_ctx));
        assert_eq!(
            group.eval(app_ctx, "receivedToken").expect("token"),
            "oauth-xyz"
        );
        assert_eq!(
            group.eval(app_ctx, "receivedOrigin").expect("origin"),
            "https://auth.bank.test"
        );
        assert_eq!(
            group.eval(auth_ctx, "openerAck").expect("ack"),
            "https://app.velo.test:ok-oauth-xyz"
        );

        // 2. COOP: same-origin popup severs `window.opener` (null!)
        let coop_popup = group
            .open_popup(
                app_ctx,
                "https://strict.bank.test/vault",
                "<script>var hasOpener = (window.opener !== null);</script>",
                velo_security::CoopPolicy::SameOrigin,
                velo_security::CoepPolicy::RequireCorp,
                false,
            )
            .expect("coop popup");
        assert_eq!(group.opener_of(coop_popup), None);
        assert_eq!(
            group.eval(coop_popup, "hasOpener").expect("hasOpener"),
            "false"
        );

        // 3. `<iframe sandbox="allow-scripts">` (without `allow-same-origin`) gets opaque origin + separate lock!
        let iframe_ctx = group
            .create_iframe(
                app_ctx,
                "https://app.velo.test/untrusted-widget",
                "<script>var msg = 'isolated';</script>",
                IframeSandboxFlags::parse("allow-scripts"),
            )
            .expect("sandbox iframe");
        assert_ne!(group.renderer_of(app_ctx), group.renderer_of(iframe_ctx));
        assert!(matches!(
            group.origin_of(iframe_ctx),
            Some(velo_security::SecurityOrigin::Opaque(_))
        ));
        assert!(matches!(
            group.lock_of(iframe_ctx),
            Some(velo_security::OriginLock::Opaque(_))
        ));
    }

    #[test]
    fn multiprocess_site_isolation_bfcache_renderer_crash_and_one_click_recovery() {
        let mut orch = MultiProcessOrchestrator::default();
        let tab_a = velo_core::TabId::next();
        let tab_b = velo_core::TabId::next();

        // Tab A loads site A, scrolls, navigates to page 2 on same site -> bfcache stores page 1
        let nav_a1 = orch
            .navigate_tab(
                tab_a,
                "https://docs.velo.test/p1",
                velo_security::CoopPolicy::UnsafeNone,
                velo_security::CoepPolicy::UnsafeNone,
            )
            .expect("nav a1");
        orch.set_tab_scroll(tab_a, 0.0, 420.0);
        let nav_a2 = orch
            .navigate_tab(
                tab_a,
                "https://docs.velo.test/p2",
                velo_security::CoopPolicy::UnsafeNone,
                velo_security::CoepPolicy::UnsafeNone,
            )
            .expect("nav a2");
        assert_eq!(nav_a1.renderer_id, nav_a2.renderer_id);

        // Back navigation hits `bfcache` instantaneously and restores scroll Y = 420.0!
        let back = orch.go_back(tab_a).expect("go_back").expect("some");
        assert!(back.restored_from_bfcache);
        assert_eq!(orch.tab_scroll(tab_a), Some((0.0, 420.0)));

        // Tab B loads a different site -> gets its own isolated renderer process
        let nav_b = orch
            .navigate_tab(
                tab_b,
                "https://chat.other.test/room",
                velo_security::CoopPolicy::UnsafeNone,
                velo_security::CoepPolicy::UnsafeNone,
            )
            .expect("nav b");
        assert_ne!(nav_a1.renderer_id, nav_b.renderer_id);

        // Attach a real OS child process inside Tab A's Win32 Job Object sandbox
        #[cfg(windows)]
        {
            orch.attach_real_sandboxed_child(
                nav_a1.renderer_id,
                "ping.exe",
                &["-n", "30", "127.0.0.1"],
            )
            .expect("attach child in job");
        }

        // Crash Tab A's renderer -> Broker, Network, GPU, and sibling Tab B MUST stay 100% healthy!
        let crashed_tabs = orch.simulate_renderer_crash(nav_a1.renderer_id, "renderer OOM crash");
        assert_eq!(crashed_tabs, vec![tab_a]);
        assert_eq!(
            orch.service_health(ProcessRole::Broker),
            ProcessHealth::Running
        );
        assert_eq!(
            orch.service_health(ProcessRole::Network),
            ProcessHealth::Running
        );
        assert_eq!(
            orch.service_health(ProcessRole::GpuCompositor),
            ProcessHealth::Running
        );
        assert_eq!(
            orch.service_health(ProcessRole::SiteRenderer(nav_b.renderer_id)),
            ProcessHealth::Running
        );
        assert!(matches!(
            orch.tab_status(tab_a),
            Some(TabProcessStatus::Crashed { .. })
        ));
        assert!(matches!(
            orch.tab_status(tab_b),
            Some(TabProcessStatus::Running { .. })
        ));

        // One-click recovery spawns a brand-new isolated renderer for Tab A and restores it!
        let recovered = orch.recover_crashed_tab(tab_a).expect("recover tab_a");
        assert_ne!(recovered.renderer_id, nav_a1.renderer_id);
        assert_ne!(recovered.renderer_id, nav_b.renderer_id);
        assert!(matches!(
            orch.tab_status(tab_a),
            Some(TabProcessStatus::Running { ref url, .. }) if url == "https://docs.velo.test/p1"
        ));
    }
}
