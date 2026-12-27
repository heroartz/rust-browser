//! `velo-runtime` — Single-process & multi-process orchestration (`velo-net` -> `velo-dom`
//! -> `velo-js` -> `velo-style` -> `velo-layout` -> `velo-paint` + `velo-security` Site Isolation,
//! Browsing Context Groups, `window.open`/`opener`/`postMessage`, `<iframe sandbox>`, `bfcache`,
//! and crashed-renderer recovery) bridged to `velo-engine`'s `RenderEngine`, `EngineInputSink`,
//! and `EngineStateSnapshot` traits.

pub mod browsing_context;
pub mod multiprocess;

pub use browsing_context::{BrowsingContextGroup, BrowsingContextId, IframeSandboxFlags};
pub use multiprocess::{
    BfCacheEntry, MultiProcessOrchestrator, ProcessHealth, ProcessRole, TabNavigationOutcome,
    TabProcessStatus,
};

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use velo_core::WebColorScheme;
use velo_dom::{Document, NodeId, parse_html};
use velo_engine::{
    EngineError, EngineEvent, EngineEventCallback, EngineInputSink, EngineResult,
    EngineStateSnapshot, MouseButton, RenderEngine, TabRestoreSnapshot, ViewportBounds,
};
use velo_js::{JsRuntime, ModuleResolver};
use velo_layout::{
    DeterministicTextShaper, DirectWriteShaper, LayoutTree, Rect, TextShaper,
    compute_layout_with_shaper, hit_test,
};
use velo_net::{HttpClient, HttpRequest, ParsedUrl};
use velo_paint::{
    DamageTracker, DisplayList, Framebuffer, ImageCache, VideoFrameSurface, VideoPixelFormat,
    VideoSurfaceHandle, VideoSurfaceRegistry, build_display_list_with_video, decode_image,
    rasterize_dirty_rects_with_video, rasterize_software_with_video,
};
use velo_style::{
    ElementState, MediaContext, OriginStylesheet, Rgba, StyleOrigin, StyleTree, compute_styles,
    parse_stylesheet,
};
use velo_webapi::{
    DirtyCanvasSurface, DirtyVideoFrame, DrmFallbackRequest, WebApiConfig, WebApiHandle,
    install_web_apis_on_runtime,
};

const DEFAULT_IMAGE_CACHE_BYTES: usize = 32 * 1024 * 1024;
const LOW_MEMORY_IMAGE_CACHE_BYTES: usize = 4 * 1024 * 1024;

struct LoadedPage {
    url: ParsedUrl,
    js: JsRuntime,
    webapi: WebApiHandle,
    stylesheets: Vec<OriginStylesheet>,
    styles: StyleTree,
    layout: LayoutTree,
    video_bindings: HashMap<NodeId, (VideoSurfaceHandle, u64)>,
    display_list: DisplayList,
    framebuffer: Framebuffer,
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
}

impl Default for VeloNativeEngine {
    fn default() -> Self {
        Self::new(ViewportBounds::new(0, 0, 1280, 720), None)
    }
}

impl VeloNativeEngine {
    #[must_use]
    pub fn needs_tick(&self) -> bool {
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
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap_or_else(|_| {
                    #[allow(clippy::expect_used)]
                    tokio::runtime::Runtime::new().expect("tokio runtime")
                }),
        );
        Self {
            rt,
            net: Arc::new(HttpClient::new()),
            on_event,
            state: RefCell::new(EngineState {
                bounds,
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
            .map(|p| p.framebuffer.clone())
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
        hit_test(&page.layout, x, y)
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
        } else if !video_frames.is_empty() || !canvas_surfaces.is_empty() {
            let _ = self.repaint_dirty_surfaces(video_frames, canvas_surfaces);
        }
        Ok(turns)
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
        let clear = page_clear_color(st.color_scheme);
        let Some(mut page) = st.page.take() else {
            return Vec::new();
        };
        let dirty = if let Some(doc_ref) = page.js.dom_document() {
            page.display_list = build_display_list_with_video(
                doc_ref,
                &page.styles,
                &page.layout,
                &page.video_bindings,
            );
            let dirty = st.damage.diff_and_update(&page.display_list);
            if !dirty.is_empty() {
                rasterize_dirty_rects_with_video(
                    &mut page.framebuffer,
                    &page.display_list,
                    &st.image_cache,
                    &st.video_surfaces,
                    clear,
                    &dirty,
                );
            }
            dirty
        } else {
            Vec::new()
        };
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
        self.emit(EngineEvent::LoadStarted);

        let req = HttpRequest::get(url).map_err(|e| EngineError::NavigationFailed {
            url: url.to_owned(),
            reason: e.to_string(),
        })?;
        let resp = self
            .rt
            .block_on(self.net.fetch(req))
            .map_err(|e| EngineError::Transport(e.to_string()))?;

        let final_url = resp.final_url.clone();
        let html = String::from_utf8_lossy(&resp.body).into_owned();
        let parsed = parse_html(&html);
        let doc = parsed.document;

        let mut sheets = Vec::new();
        for style_node in doc.find_all_tags(doc.root, "style") {
            let css_text = doc.text_content(style_node);
            sheets.push(OriginStylesheet {
                origin: StyleOrigin::Author,
                sheet: parse_stylesheet(&css_text),
            });
        }
        for link_node in doc.find_all_tags(doc.root, "link") {
            let is_sheet = doc.get_attribute(link_node, "rel").is_some_and(|r| {
                r.split_ascii_whitespace()
                    .any(|w| w.eq_ignore_ascii_case("stylesheet"))
            });
            if !is_sheet {
                continue;
            }
            if let Some(href) = doc.get_attribute(link_node, "href")
                && let Ok(resolved) = final_url.resolve(href)
                && let Ok(css_req) = HttpRequest::get(&resolved.to_string())
                && let Ok(css_resp) = self.rt.block_on(self.net.fetch(css_req))
            {
                let css_text = String::from_utf8_lossy(&css_resp.body);
                sheets.push(OriginStylesheet {
                    origin: StyleOrigin::Author,
                    sheet: parse_stylesheet(&css_text),
                });
            }
        }

        let mut fetched_images = Vec::new();
        for img_node in doc.find_all_tags(doc.root, "img") {
            if let Some(src) = doc.get_attribute(img_node, "src")
                && !src.is_empty()
                && let Ok(resolved) = final_url.resolve(src)
                && let Ok(mut img_req) = HttpRequest::get(&resolved.to_string())
            {
                img_req.resource_type = String::from("image");
                img_req.initiator_origin = Some(final_url.origin());
                if let Ok(img_resp) = self.rt.block_on(self.net.fetch(img_req))
                    && let Ok(decoded) = decode_image(&img_resp.body)
                {
                    fetched_images.push((src.to_owned(), decoded));
                }
            }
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
        .map_err(|e| EngineError::Render(format!("failed to init web APIs: {e}")))?;
        let mut script_errors = Vec::new();
        let mut mod_resolver = HttpModuleResolver {
            rt: &self.rt,
            net: &self.net,
            base_url: final_url.clone(),
        };

        for (idx, script) in parsed.scripts.iter().enumerate() {
            let (spec_url, source) = if let Some(src_attr) = &script.src {
                match final_url.resolve(src_attr) {
                    Ok(resolved) => {
                        let url_s = resolved.to_string();
                        match HttpRequest::get(&url_s)
                            .and_then(|r| self.rt.block_on(self.net.fetch(r)))
                        {
                            Ok(resp) => (
                                resp.final_url.to_string(),
                                String::from_utf8_lossy(&resp.body).into_owned(),
                            ),
                            Err(e) => {
                                script_errors.push(format!("script fetch `{url_s}` failed: {e}"));
                                continue;
                            }
                        }
                    }
                    Err(e) => {
                        script_errors.push(format!("script URL `{src_attr}` failed: {e}"));
                        continue;
                    }
                }
            } else {
                (
                    format!("{final_url}#inline-script-{idx}"),
                    script.inline_source.clone(),
                )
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

        let title = js.dom_document().and_then(|d| {
            d.find_first_tag(d.root, "title")
                .map(|tid| d.text_content(tid).trim().to_owned())
                .filter(|t| !t.is_empty())
        });

        let pending_init_events = {
            let mut st = self.state.borrow_mut();
            st.suspended = false;
            st.scroll_x = 0.0;
            st.scroll_y = 0.0;
            st.element_states.clear();

            for (key, img) in fetched_images {
                st.image_cache.insert(key, img);
            }

            if push_history {
                let url_str = final_url.to_string();
                let keep_len = st.history_index + 1;
                if !st.history.is_empty() && keep_len < st.history.len() {
                    st.history.truncate(keep_len);
                }
                if st.history.last().map(String::as_str) != Some(url_str.as_str()) {
                    st.history.push(url_str);
                }
                st.history_index = st.history.len().saturating_sub(1);
            }

            let mut video_bindings = HashMap::new();
            for f in webapi.take_dirty_video_frames() {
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
                video_bindings.insert(f.node_id, (handle, f.frame_seq));
            }
            for c in webapi.take_dirty_canvas_surfaces() {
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
                video_bindings.insert(c.node_id, (handle, c.frame_seq));
            }
            let init_drm_reqs = webapi.take_drm_fallback_requests();
            let init_fs_changes = webapi.take_fullscreen_changes();

            let media = media_context_from_state(&st);
            let clear = page_clear_color(st.color_scheme);
            let doc_ref = js
                .dom_document()
                .ok_or_else(|| EngineError::Render(String::from("missing attached DOM")))?;
            let styles = compute_styles(doc_ref, &sheets, media, &st.element_states);
            let layout = run_layout_with_state(doc_ref, &styles, &st);
            let display_list =
                build_display_list_with_video(doc_ref, &styles, &layout, &video_bindings);
            st.last_dirty_rects = st.damage.diff_and_update(&display_list);
            let framebuffer = rasterize_software_with_video(
                &display_list,
                &st.image_cache,
                &st.video_surfaces,
                clear,
            );

            st.page = Some(LoadedPage {
                url: final_url.clone(),
                js,
                webapi,
                stylesheets: sheets,
                styles,
                layout,
                video_bindings,
                display_list,
                framebuffer,
                script_errors,
            });
            (init_drm_reqs, init_fs_changes)
        };

        self.emit_drm_and_fullscreen(pending_init_events.0, pending_init_events.1);
        self.emit(EngineEvent::UrlChanged(final_url.to_string()));
        if let Some(t) = title {
            self.emit(EngineEvent::TitleChanged(t));
        }
        self.emit(EngineEvent::LoadFinished);
        Ok(())
    }

    fn restyle_and_repaint(&self, recompute_style: bool) {
        let mut st = self.state.borrow_mut();
        if st.suspended {
            return;
        }
        let media = media_context_from_state(&st);
        let clear = page_clear_color(st.color_scheme);
        let use_det = st.use_deterministic_text;
        let vw = st.bounds.width.max(1) as f32;
        let vh = st.bounds.height.max(1) as f32;
        let sx = st.scroll_x;
        let sy = st.scroll_y;
        let states_clone = st.element_states.clone();

        let Some(mut page) = st.page.take() else {
            return;
        };
        page.webapi.set_media_context(media);
        if let Some(doc_ref) = page.js.dom_document() {
            if recompute_style {
                page.styles = compute_styles(doc_ref, &page.stylesheets, media, &states_clone);
            }
            page.layout = if use_det {
                compute_layout_with_shaper(
                    doc_ref,
                    &page.styles,
                    vw,
                    vh,
                    sx,
                    sy,
                    &DeterministicTextShaper,
                )
            } else {
                let dw = DirectWriteShaper::default();
                compute_layout_with_shaper(doc_ref, &page.styles, vw, vh, sx, sy, &dw)
            };
            page.display_list = build_display_list_with_video(
                doc_ref,
                &page.styles,
                &page.layout,
                &page.video_bindings,
            );
            st.last_dirty_rects = st.damage.diff_and_update(&page.display_list);
            page.framebuffer = rasterize_software_with_video(
                &page.display_list,
                &st.image_cache,
                &st.video_surfaces,
                clear,
            );
        }
        st.page = Some(page);
    }
}

fn media_context_from_state(st: &EngineState) -> MediaContext {
    MediaContext {
        viewport_width: st.bounds.width.max(1) as f32,
        viewport_height: st.bounds.height.max(1) as f32,
        prefers_dark: matches!(st.color_scheme, WebColorScheme::Dark),
    }
}

fn page_clear_color(scheme: WebColorScheme) -> Rgba {
    match scheme {
        WebColorScheme::Dark => Rgba::new(18, 18, 18, 255),
        WebColorScheme::Light | WebColorScheme::Auto => Rgba::WHITE,
    }
}

fn run_layout_with_state(doc: &Document, styles: &StyleTree, st: &EngineState) -> LayoutTree {
    let vw = st.bounds.width.max(1) as f32;
    let vh = st.bounds.height.max(1) as f32;
    if st.use_deterministic_text {
        let shaper: &dyn TextShaper = &DeterministicTextShaper;
        compute_layout_with_shaper(doc, styles, vw, vh, st.scroll_x, st.scroll_y, shaper)
    } else {
        let dw = DirectWriteShaper::default();
        compute_layout_with_shaper(doc, styles, vw, vh, st.scroll_x, st.scroll_y, &dw)
    }
}

fn find_anchor_href(doc: &Document, start: NodeId) -> Option<String> {
    let mut cur = Some(start);
    while let Some(id) = cur {
        if doc.tag_name(id) == Some("a")
            && let Some(href) = doc.get_attribute(id, "href")
            && !href.trim().is_empty()
        {
            return Some(href.trim().to_owned());
        }
        cur = doc.node(id).parent;
    }
    None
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
        self.state.borrow_mut().bounds = bounds;
        self.restyle_and_repaint(true);
        Ok(())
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
            page.framebuffer.pixels.clear();
            page.framebuffer.pixels.shrink_to_fit();
        }
        Ok(())
    }

    fn resume(&self) -> EngineResult<()> {
        self.state.borrow_mut().suspended = false;
        self.restyle_and_repaint(false);
        Ok(())
    }

    fn browser_process_id(&self) -> Option<u32> {
        Some(std::process::id())
    }

    fn current_url(&self) -> Option<String> {
        self.state.borrow().page.as_ref().map(|p| p.url.to_string())
    }
}

impl EngineInputSink for VeloNativeEngine {
    fn on_pointer_move(&self, x: f32, y: f32) -> EngineResult<()> {
        let changed = {
            let mut st = self.state.borrow_mut();
            let hovered = st.page.as_ref().and_then(|p| hit_test(&p.layout, x, y));
            let prev_hover = st
                .element_states
                .iter()
                .find_map(|(&id, s)| s.hover.then_some(id));
            if prev_hover == hovered {
                false
            } else {
                for state in st.element_states.values_mut() {
                    state.hover = false;
                }
                if let Some(id) = hovered {
                    st.element_states.entry(id).or_default().hover = true;
                }
                true
            }
        };
        if changed {
            self.restyle_and_repaint(true);
        }
        Ok(())
    }

    fn on_pointer_down(&self, x: f32, y: f32, button: MouseButton) -> EngineResult<()> {
        if button != MouseButton::Primary {
            return Ok(());
        }
        let (dom_dirty, nav_target) = {
            let mut st = self.state.borrow_mut();
            let Some(page) = st.page.as_mut() else {
                return Ok(());
            };
            let Some(nid) = hit_test(&page.layout, x, y) else {
                return Ok(());
            };

            let default_prevented = match page.js.dispatch_dom_event(nid, "click") {
                Ok(prevented) => prevented,
                Err(err) => {
                    page.script_errors.push(err.to_string());
                    false
                }
            };
            if let Err(err) = page.js.run_microtasks() {
                page.script_errors.push(err.to_string());
            }

            let dirty = page.js.is_dom_dirty();
            if dirty {
                page.js.clear_dom_dirty();
            }

            let nav = if default_prevented {
                None
            } else {
                page.js
                    .dom_document()
                    .and_then(|d| find_anchor_href(d, nid))
                    .and_then(|href| page.url.resolve(&href).ok())
                    .map(|u| u.to_string())
            };
            (dirty, nav)
        };

        if let Some(target_url) = nav_target {
            self.navigate(&target_url)?;
        } else if dom_dirty {
            self.restyle_and_repaint(true);
        }
        Ok(())
    }

    fn on_pointer_up(&self, _x: f32, _y: f32, _button: MouseButton) -> EngineResult<()> {
        Ok(())
    }

    fn on_wheel(&self, delta_x: f32, delta_y: f32) -> EngineResult<()> {
        {
            let mut st = self.state.borrow_mut();
            st.scroll_x = (st.scroll_x + delta_x).max(0.0);
            st.scroll_y = (st.scroll_y + delta_y).max(0.0);
        }
        self.restyle_and_repaint(false);
        Ok(())
    }

    fn on_key(&self, _key: &str, _pressed: bool) -> EngineResult<()> {
        Ok(())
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
            ViewportBounds::new(0, 0, 320, 140),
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
