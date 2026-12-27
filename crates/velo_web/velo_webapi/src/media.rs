//! WebIDL Media & MSE Bindings (`HTMLMediaElement`, `HTMLVideoElement`, `HTMLAudioElement`,
//! `MediaSource`, `SourceBuffer`, `URL.createObjectURL` / `URL.revokeObjectURL`) connecting
//! `velo-media`'s demuxers, MSE ring-buffer, decoder, and Audio-Master A/V clock to `velo-js`
//! DOM `<video>`/`<audio>` elements and `velo-runtime` video surface painting.

#![allow(clippy::unnecessary_wraps)]

use crate::helpers::{
    attach_event_target_methods, def_global_host_ctor, def_host_fn, extract_bytes,
    fire_target_event, get_prop_val, set_prop_str, set_prop_val,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use velo_dom::NodeId;
use velo_js::dom_bridge;
use velo_js::event_loop::{new_pending_promise, reject_promise, resolve_promise};
use velo_js::{JsVal, ObjId, Vm, VmError};
use velo_media::{
    AdaptiveVideoDecoder, AppendMode, AvSyncController, CLEARKEY_KEY_SYSTEM, CdmSessionType,
    CodecId, DecodedVideoFrame, HtmlMediaElement, InitDataType, MediaEvent,
    MediaKeySystemConfiguration, MediaKeys, MediaObjectUrlRegistry, MediaSource,
    MediaSourceReadyState, TimeRanges, VideoDecoderConfig, is_external_drm_key_system,
    open_audio_sink, request_media_key_system_access,
};
use velo_net::ParsedUrl;

/// Recorded request from a page asking for an external proprietary DRM CDM
/// (e.g. `com.widevine.alpha` or `com.microsoft.playready`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrmFallbackRequest {
    pub origin: String,
    pub url: String,
    pub key_system: String,
}

/// Decoded video surface update delivered to `velo-runtime` -> `velo-paint`.
#[derive(Debug, Clone)]
pub struct DirtyVideoFrame {
    pub node_id: NodeId,
    pub surface_id: u64,
    pub frame_seq: u64,
    pub frame: DecodedVideoFrame,
}

struct BoundMediaElement {
    element: HtmlMediaElement,
    media_source_id: Option<i32>,
    av_sync: AvSyncController,
    surface_id: u64,
    frame_seq: u64,
    current_frame: Option<DecodedVideoFrame>,
    last_fed_pts: Option<f64>,
    dirty: bool,
}

impl BoundMediaElement {
    fn new(surface_id: u64, prefer_hardware: bool) -> Self {
        let dec_cfg = VideoDecoderConfig {
            codec: CodecId::Avc1,
            width: 320,
            height: 240,
            codec_private: Vec::new(),
            prefer_hardware,
        };
        let decoder = Box::new(AdaptiveVideoDecoder::new(&dec_cfg));
        let audio = open_audio_sink(prefer_hardware);
        Self {
            element: HtmlMediaElement::new(),
            media_source_id: None,
            av_sync: AvSyncController::new(decoder, audio),
            surface_id,
            frame_seq: 0,
            current_frame: None,
            last_fed_pts: None,
            dirty: false,
        }
    }

    /// Pulls the current sample at `element.current_time` from the attached `MediaSource`,
    /// decodes it through `AvSyncController`, and updates `current_frame` if a new frame is due.
    fn decode_frame_at_current_time(&mut self) {
        let Ok(Some(sample)) = self.element.current_sample(0) else {
            return;
        };
        if self
            .last_fed_pts
            .is_some_and(|p| (p - sample.pts).abs() < 1e-5)
        {
            return;
        }
        self.last_fed_pts = Some(sample.pts);
        if self.av_sync.push_video_sample(&sample).unwrap_or(false)
            && let Some(frame) = self.av_sync.pop_due_video_frame()
        {
            self.frame_seq += 1;
            self.current_frame = Some(frame);
            self.dirty = true;
        }
    }
}

type SourceBufferEntry = (ObjId, i32, Rc<RefCell<MediaSource>>, usize);

/// Host state managing all `MediaSource`, `SourceBuffer`, `URL.createObjectURL`,
/// and bound `<video>` / `<audio>` DOM elements for a single realm.
pub struct MediaHostHub {
    next_id: i32,
    next_surface: u64,
    prefer_hardware: bool,
    url_registry: MediaObjectUrlRegistry,
    url_to_ms_id: HashMap<String, i32>,
    media_sources: HashMap<i32, (ObjId, Rc<RefCell<MediaSource>>)>,
    source_buffers: HashMap<i32, SourceBufferEntry>,
    elements: HashMap<NodeId, BoundMediaElement>,
    drm_fallback_requests: Vec<DrmFallbackRequest>,
}

impl MediaHostHub {
    pub fn playback_time(&self) -> Option<f64> {
        self.elements
            .values()
            .map(|bound| bound.element.current_time)
            .max_by(f64::total_cmp)
    }
    #[must_use]
    pub fn playing(&self) -> bool {
        self.elements
            .values()
            .any(|b| !b.element.paused && !b.element.ended)
    }
    pub fn set_low_memory(&self, low: bool) {
        for (id, (_, rc)) in &self.media_sources {
            let current = self
                .elements
                .values()
                .find(|b| b.media_source_id == Some(*id))
                .map_or(0.0, |b| b.element.current_time);
            let mut source = rc.borrow_mut();
            let budget = if low {
                4 * 1024 * 1024
            } else {
                velo_media::mse::DEFAULT_SOURCE_BUFFER_BUDGET_BYTES
            };
            source.default_budget_bytes = budget;
            for buffer in &mut source.source_buffers {
                buffer.memory_budget_bytes = budget;
                if low {
                    buffer.evict_to_budget(current);
                }
            }
        }
    }
    #[must_use]
    pub fn new(prefer_hardware: bool) -> Self {
        Self {
            next_id: 0,
            next_surface: 0,
            prefer_hardware,
            url_registry: MediaObjectUrlRegistry::new(),
            url_to_ms_id: HashMap::new(),
            media_sources: HashMap::new(),
            source_buffers: HashMap::new(),
            elements: HashMap::new(),
            drm_fallback_requests: Vec::new(),
        }
    }

    /// Drains any pending external DRM fallback requests (`Widevine` / `PlayReady`).
    #[must_use]
    pub fn take_drm_fallback_requests(&mut self) -> Vec<DrmFallbackRequest> {
        std::mem::take(&mut self.drm_fallback_requests)
    }

    fn alloc_id(&mut self) -> i32 {
        self.next_id += 1;
        self.next_id
    }

    fn alloc_surface(&mut self) -> u64 {
        self.next_surface += 1;
        self.next_surface
    }

    pub fn collect_roots(&self, roots: &mut Vec<ObjId>) {
        for &(oid, _) in self.media_sources.values() {
            roots.push(oid);
        }
        for &(oid, _, _, _) in self.source_buffers.values() {
            roots.push(oid);
        }
    }

    fn ensure_element(&mut self, nid: NodeId) -> &mut BoundMediaElement {
        if !self.elements.contains_key(&nid) {
            let sid = self.alloc_surface();
            let pref = self.prefer_hardware;
            self.elements.insert(nid, BoundMediaElement::new(sid, pref));
        }
        #[allow(clippy::expect_used)]
        self.elements.get_mut(&nid).expect("just inserted")
    }

    /// Advances all playing `<video>`/`<audio>` elements by `delta_secs`, drives Audio-Master
    /// A/V synchronization, fires `timeupdate`/`ended`/`waiting` events, and returns updated frames.
    pub fn advance_all(
        hub_rc: &Rc<RefCell<Self>>,
        vm: &mut Vm,
        delta_secs: f64,
    ) -> Result<Vec<DirtyVideoFrame>, VmError> {
        let mut pending_events: Vec<(NodeId, Vec<MediaEvent>)> = Vec::new();
        {
            let mut this = hub_rc.borrow_mut();
            for (&nid, bound) in &mut this.elements {
                if !bound.element.paused && !bound.element.ended && delta_secs > 0.0 {
                    let rate = bound.element.playback_rate;
                    bound.element.advance(delta_secs);
                    bound.av_sync.advance_audio_clock(delta_secs * rate);
                    bound.decode_frame_at_current_time();
                }
                let evs = bound.element.drain_events();
                if !evs.is_empty() {
                    pending_events.push((nid, evs));
                }
            }
        }
        for (nid, evs) in pending_events {
            dispatch_media_events_to_dom(vm, nid, evs)?;
        }
        Ok(hub_rc.borrow_mut().take_dirty_frames())
    }

    /// Collects any newly decoded video frames produced by `appendBuffer`, `seek`, or `advance_all`.
    pub fn take_dirty_frames(&mut self) -> Vec<DirtyVideoFrame> {
        let mut out = Vec::new();
        for (&nid, bound) in &mut self.elements {
            if bound.dirty
                && let Some(frame) = &bound.current_frame
            {
                bound.dirty = false;
                out.push(DirtyVideoFrame {
                    node_id: nid,
                    surface_id: bound.surface_id,
                    frame_seq: bound.frame_seq,
                    frame: frame.clone(),
                });
            }
        }
        out
    }

    /// Returns A/V sync diagnostics `(presented_frames, dropped_frames, audio_clock_secs)` for `nid`.
    #[must_use]
    pub fn av_stats(&self, nid: NodeId) -> Option<(u64, u64, f64)> {
        self.elements.get(&nid).map(|b| {
            (
                b.av_sync.presented_frames,
                b.av_sync.dropped_frames,
                b.av_sync.audio_clock_secs(),
            )
        })
    }
}

/// Installs `MediaSource`, `SourceBuffer`, `HTMLMediaElement`/`HTMLVideoElement`/`HTMLAudioElement`,
/// `URL.createObjectURL`/`revokeObjectURL`, `navigator.requestMediaKeySystemAccess` (ClearKey +
/// Widevine/PlayReady DRM fallback hook), and DOM property hooks for `<video>`/`<audio>`.
pub fn install_media_apis(
    vm: &mut Vm,
    prefer_hardware: bool,
    current_url: &Rc<RefCell<String>>,
) -> Rc<RefCell<MediaHostHub>> {
    let hub = Rc::new(RefCell::new(MediaHostHub::new(prefer_hardware)));
    let hub_gc = Rc::clone(&hub);
    vm.host_root_hooks.push(Rc::new(move |roots| {
        hub_gc.borrow().collect_roots(roots);
    }));

    // Interface placeholders for `HTMLMediaElement`, `HTMLVideoElement`, `HTMLAudioElement`
    for iface in ["HTMLMediaElement", "HTMLVideoElement", "HTMLAudioElement"] {
        let proto = vm.heap.alloc_plain(Some(vm.html_element_proto));
        let ctor = def_global_host_ctor(
            vm,
            iface,
            proto,
            vec![proto],
            Rc::new(|_vm, _this, _args| {
                Err(VmError::TypeError(String::from("Illegal constructor")))
            }),
        );
        if iface == "HTMLMediaElement" {
            set_prop_val(vm, ctor, "HAVE_NOTHING", JsVal::from_i32(0));
            set_prop_val(vm, ctor, "HAVE_METADATA", JsVal::from_i32(1));
            set_prop_val(vm, ctor, "HAVE_CURRENT_DATA", JsVal::from_i32(2));
            set_prop_val(vm, ctor, "HAVE_FUTURE_DATA", JsVal::from_i32(3));
            set_prop_val(vm, ctor, "HAVE_ENOUGH_DATA", JsVal::from_i32(4));
        }
    }

    install_source_buffer_and_media_source(vm, &hub);
    install_url_object_url_bridge(vm, &hub);
    install_eme_key_system_bridge(vm, &hub, current_url);
    install_dom_media_element_hooks(vm, &hub);

    hub
}

fn install_eme_key_system_bridge(
    vm: &mut Vm,
    hub: &Rc<RefCell<MediaHostHub>>,
    current_url: &Rc<RefCell<String>>,
) {
    let Some(nav_obj) = get_prop_val(vm, vm.global, "navigator").and_then(JsVal::as_obj) else {
        return;
    };
    let h = Rc::clone(hub);
    let cu = Rc::clone(current_url);
    def_host_fn(
        vm,
        nav_obj,
        "requestMediaKeySystemAccess",
        vec![],
        Rc::new(move |vm, _this, args| {
            let promise = new_pending_promise(vm);
            let key_system = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let url = cu.borrow().clone();
            let origin = ParsedUrl::parse(&url)
                .map_or_else(|_| String::from("null"), |u| u.origin().serialize());

            // External proprietary DRM (Widevine / PlayReady): emit host fallback request + reject cleanly
            if is_external_drm_key_system(&key_system) {
                h.borrow_mut()
                    .drm_fallback_requests
                    .push(DrmFallbackRequest {
                        origin,
                        url,
                        key_system: key_system.clone(),
                    });
                let err_msg = format!(
                    "NotSupportedError: external DRM key system `{key_system}` requires host fallback"
                );
                let err = JsVal::from_str(vm.heap.strings.intern(&err_msg));
                reject_promise(vm, promise, err);
                return Ok(JsVal::from_obj(promise));
            }

            // Built-in local ClearKey CDM (`org.w3.clearkey`)
            let cfg = MediaKeySystemConfiguration {
                init_data_types: vec![InitDataType::Cenc, InitDataType::KeyIds, InitDataType::Webm],
                video_content_types: vec![String::from("video/mp4")],
                audio_content_types: vec![String::from("audio/mp4")],
                session_types: vec![CdmSessionType::Temporary],
            };
            match request_media_key_system_access(&key_system, &[cfg], None) {
                Ok(access) => {
                    let access_rc = Rc::new(access);
                    let access_obj = vm.heap.alloc_plain(Some(vm.object_proto));
                    set_prop_str(vm, access_obj, "keySystem", &access_rc.key_system);
                    let acc_for_mk = Rc::clone(&access_rc);
                    def_host_fn(
                        vm,
                        access_obj,
                        "createMediaKeys",
                        vec![],
                        Rc::new(move |vm, _this, _args| {
                            let mk_promise = new_pending_promise(vm);
                            let keys_rc = acc_for_mk.create_media_keys();
                            let mk_obj = vm.heap.alloc_plain(Some(vm.object_proto));
                            set_prop_str(vm, mk_obj, "keySystem", CLEARKEY_KEY_SYSTEM);
                            let keys_for_sess = Rc::clone(&keys_rc);
                            def_host_fn(
                                vm,
                                mk_obj,
                                "createSession",
                                vec![],
                                Rc::new(move |vm, _this, _args| {
                                    let sess = MediaKeys::create_session(
                                        &keys_for_sess,
                                        CdmSessionType::Temporary,
                                    )
                                    .map_err(|e| VmError::TypeError(e.to_string()))?;
                                    let sess_rc = Rc::new(RefCell::new(sess));
                                    let sess_obj = vm.heap.alloc_plain(Some(vm.object_proto));
                                    let sid = sess_rc.borrow().session_id.clone();
                                    set_prop_str(vm, sess_obj, "sessionId", &sid);

                                    let s_gen = Rc::clone(&sess_rc);
                                    def_host_fn(
                                        vm,
                                        sess_obj,
                                        "generateRequest",
                                        vec![],
                                        Rc::new(move |vm, _this, args| {
                                            let p = new_pending_promise(vm);
                                            let ty_str = vm.to_string(
                                                args.first().copied().unwrap_or(JsVal::UNDEFINED),
                                            );
                                            let init_data = extract_bytes(
                                                vm,
                                                args.get(1).copied().unwrap_or(JsVal::UNDEFINED),
                                            )
                                            .unwrap_or_default();
                                            let idt = match ty_str.as_str() {
                                                "keyids" => InitDataType::KeyIds,
                                                "webm" => InitDataType::Webm,
                                                _ => InitDataType::Cenc,
                                            };
                                            match s_gen
                                                .borrow_mut()
                                                .generate_request(idt, &init_data)
                                            {
                                                Ok(_) => resolve_promise(vm, p, JsVal::UNDEFINED),
                                                Err(e) => {
                                                    let msg = JsVal::from_str(
                                                        vm.heap.strings.intern(&e.to_string()),
                                                    );
                                                    reject_promise(vm, p, msg);
                                                }
                                            }
                                            Ok(JsVal::from_obj(p))
                                        }),
                                    );

                                    let s_upd = Rc::clone(&sess_rc);
                                    def_host_fn(
                                        vm,
                                        sess_obj,
                                        "update",
                                        vec![],
                                        Rc::new(move |vm, _this, args| {
                                            let p = new_pending_promise(vm);
                                            let resp = extract_bytes(
                                                vm,
                                                args.first().copied().unwrap_or(JsVal::UNDEFINED),
                                            )
                                            .unwrap_or_default();
                                            match s_upd.borrow_mut().update(&resp) {
                                                Ok(()) => resolve_promise(vm, p, JsVal::UNDEFINED),
                                                Err(e) => {
                                                    let msg = JsVal::from_str(
                                                        vm.heap.strings.intern(&e.to_string()),
                                                    );
                                                    reject_promise(vm, p, msg);
                                                }
                                            }
                                            Ok(JsVal::from_obj(p))
                                        }),
                                    );

                                    let s_cls = Rc::clone(&sess_rc);
                                    def_host_fn(
                                        vm,
                                        sess_obj,
                                        "close",
                                        vec![],
                                        Rc::new(move |vm, _this, _args| {
                                            let p = new_pending_promise(vm);
                                            let _ = s_cls.borrow_mut().close();
                                            resolve_promise(vm, p, JsVal::UNDEFINED);
                                            Ok(JsVal::from_obj(p))
                                        }),
                                    );

                                    Ok(JsVal::from_obj(sess_obj))
                                }),
                            );
                            resolve_promise(vm, mk_promise, JsVal::from_obj(mk_obj));
                            Ok(JsVal::from_obj(mk_promise))
                        }),
                    );
                    resolve_promise(vm, promise, JsVal::from_obj(access_obj));
                }
                Err(e) => {
                    let msg = JsVal::from_str(vm.heap.strings.intern(&e.to_string()));
                    reject_promise(vm, promise, msg);
                }
            }
            Ok(JsVal::from_obj(promise))
        }),
    );
}

fn install_url_object_url_bridge(vm: &mut Vm, hub: &Rc<RefCell<MediaHostHub>>) {
    let Some(url_ctor) = get_prop_val(vm, vm.global, "URL").and_then(JsVal::as_obj) else {
        return;
    };

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        url_ctor,
        "createObjectURL",
        vec![],
        Rc::new(move |vm, _this, args| {
            let target = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            if let Some(oid) = target.as_obj()
                && let Some(ms_id) = get_prop_val(vm, oid, "__velo_ms_id").and_then(JsVal::as_i32)
            {
                let mut st = h.borrow_mut();
                if let Some((_, ms_rc)) = st.media_sources.get(&ms_id).cloned() {
                    let url = st.url_registry.create_object_url(ms_rc);
                    st.url_to_ms_id.insert(url.clone(), ms_id);
                    return Ok(JsVal::from_str(vm.heap.strings.intern(&url)));
                }
            }
            Err(VmError::TypeError(String::from(
                "URL.createObjectURL expects a MediaSource or Blob",
            )))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        url_ctor,
        "revokeObjectURL",
        vec![],
        Rc::new(move |vm, _this, args| {
            let url = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let mut st = h.borrow_mut();
            let _ = st.url_registry.revoke_object_url(&url);
            let _ = st.url_to_ms_id.remove(&url);
            Ok(JsVal::UNDEFINED)
        }),
    );
}

fn install_source_buffer_and_media_source(vm: &mut Vm, hub: &Rc<RefCell<MediaHostHub>>) {
    let sb_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    attach_event_target_methods(vm, sb_proto);

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        sb_proto,
        "appendBuffer",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(sb_obj) = this.as_obj() else {
                return Err(VmError::TypeError(String::from("invalid SourceBuffer")));
            };
            let sb_handle = get_prop_val(vm, sb_obj, "__velo_sb_id")
                .and_then(JsVal::as_i32)
                .ok_or_else(|| VmError::TypeError(String::from("invalid SourceBuffer handle")))?;
            let bytes = extract_bytes(vm, args.first().copied().unwrap_or(JsVal::UNDEFINED))?;

            let (ms_id, ms_rc, sb_idx) = {
                let st = h.borrow();
                let (_, ms_id, ms_rc, sb_idx) = st
                    .source_buffers
                    .get(&sb_handle)
                    .cloned()
                    .ok_or_else(|| VmError::TypeError(String::from("unknown SourceBuffer")))?;
                (ms_id, ms_rc, sb_idx)
            };

            let playback_time = h
                .borrow()
                .elements
                .values()
                .find(|e| e.media_source_id == Some(ms_id))
                .map_or(0.0, |e| e.element.current_time);

            let mode_str = crate::helpers::get_prop_str(vm, sb_obj, "mode");
            let ts_off = get_prop_val(vm, sb_obj, "timestampOffset").map(|v| vm.to_number(v));

            {
                let mut ms = ms_rc.borrow_mut();
                let sb = ms
                    .source_buffers
                    .get_mut(sb_idx)
                    .ok_or_else(|| VmError::TypeError(String::from("removed SourceBuffer")))?;
                if let Some(m) = mode_str {
                    let _ = sb.set_mode(if m == "sequence" {
                        AppendMode::Sequence
                    } else {
                        AppendMode::Segments
                    });
                }
                if let Some(off) = ts_off
                    && off.is_finite()
                {
                    let _ = sb.set_timestamp_offset(off);
                }
                sb.append_buffer(&bytes, playback_time)
                    .map_err(|e| VmError::TypeError(e.to_string()))?;
            }

            sync_sb_js_props(vm, sb_obj, &ms_rc.borrow().source_buffers[sb_idx]);
            sync_elements_bound_to_ms(vm, &h, ms_id)?;

            // Fire `update` and `updateend` on the SourceBuffer
            let upd = make_event_obj(vm, "update");
            fire_target_event(vm, sb_obj, "update", upd)?;
            let upd_end = make_event_obj(vm, "updateend");
            fire_target_event(vm, sb_obj, "updateend", upd_end)?;
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        sb_proto,
        "remove",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(sb_obj) = this.as_obj() else {
                return Ok(JsVal::UNDEFINED);
            };
            let Some(sb_handle) = get_prop_val(vm, sb_obj, "__velo_sb_id").and_then(JsVal::as_i32)
            else {
                return Ok(JsVal::UNDEFINED);
            };
            let start = vm.to_number(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let end = vm.to_number(args.get(1).copied().unwrap_or(JsVal::UNDEFINED));
            let (ms_id, ms_rc, sb_idx) = {
                let st = h.borrow();
                let Some((_, ms_id, ms_rc, sb_idx)) = st.source_buffers.get(&sb_handle).cloned()
                else {
                    return Ok(JsVal::UNDEFINED);
                };
                (ms_id, ms_rc, sb_idx)
            };
            ms_rc.borrow_mut().source_buffers[sb_idx]
                .remove(start, end)
                .map_err(|e| VmError::TypeError(e.to_string()))?;
            sync_sb_js_props(vm, sb_obj, &ms_rc.borrow().source_buffers[sb_idx]);
            sync_elements_bound_to_ms(vm, &h, ms_id)?;
            let upd_end = make_event_obj(vm, "updateend");
            fire_target_event(vm, sb_obj, "updateend", upd_end)?;
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        sb_proto,
        "abort",
        vec![],
        Rc::new(move |vm, this, _args| {
            if let Some(sb_obj) = this.as_obj()
                && let Some(sb_handle) =
                    get_prop_val(vm, sb_obj, "__velo_sb_id").and_then(JsVal::as_i32)
            {
                let pair = h
                    .borrow()
                    .source_buffers
                    .get(&sb_handle)
                    .map(|(_, _, ms, idx)| (Rc::clone(ms), *idx));
                if let Some((ms_rc, sb_idx)) = pair {
                    ms_rc.borrow_mut().source_buffers[sb_idx].abort();
                }
                let ev = make_event_obj(vm, "abort");
                fire_target_event(vm, sb_obj, "abort", ev)?;
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    // MediaSource
    let ms_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    attach_event_target_methods(vm, ms_proto);

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        ms_proto,
        "addSourceBuffer",
        vec![sb_proto],
        Rc::new(move |vm, this, args| {
            let Some(ms_obj) = this.as_obj() else {
                return Err(VmError::TypeError(String::from("invalid MediaSource")));
            };
            let ms_id = get_prop_val(vm, ms_obj, "__velo_ms_id")
                .and_then(JsVal::as_i32)
                .ok_or_else(|| VmError::TypeError(String::from("invalid MediaSource handle")))?;
            let mime = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let ms_rc = h
                .borrow()
                .media_sources
                .get(&ms_id)
                .map(|(_, r)| Rc::clone(r))
                .ok_or_else(|| VmError::TypeError(String::from("unknown MediaSource")))?;

            let sb_idx = ms_rc
                .borrow_mut()
                .add_source_buffer(&mime)
                .map_err(|e| VmError::TypeError(e.to_string()))?;

            let sb_handle = h.borrow_mut().alloc_id();
            let sb_obj = vm.heap.alloc_plain(Some(sb_proto));
            set_prop_val(vm, sb_obj, "__velo_sb_id", JsVal::from_i32(sb_handle));
            set_prop_str(vm, sb_obj, "mode", "segments");
            set_prop_val(vm, sb_obj, "timestampOffset", JsVal::from_f64(0.0));
            sync_sb_js_props(vm, sb_obj, &ms_rc.borrow().source_buffers[sb_idx]);

            h.borrow_mut()
                .source_buffers
                .insert(sb_handle, (sb_obj, ms_id, ms_rc, sb_idx));
            Ok(JsVal::from_obj(sb_obj))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        ms_proto,
        "endOfStream",
        vec![],
        Rc::new(move |vm, this, _args| {
            if let Some(ms_obj) = this.as_obj()
                && let Some(ms_id) =
                    get_prop_val(vm, ms_obj, "__velo_ms_id").and_then(JsVal::as_i32)
            {
                let ms_rc = h
                    .borrow()
                    .media_sources
                    .get(&ms_id)
                    .map(|(_, r)| Rc::clone(r));
                if let Some(ms_rc) = ms_rc {
                    ms_rc
                        .borrow_mut()
                        .end_of_stream()
                        .map_err(|e| VmError::TypeError(e.to_string()))?;
                    set_prop_str(vm, ms_obj, "readyState", "ended");
                    let dur = ms_rc.borrow().duration;
                    set_prop_val(vm, ms_obj, "duration", JsVal::from_f64(dur));
                    sync_elements_bound_to_ms(vm, &h, ms_id)?;
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    let ms_ctor = def_global_host_ctor(
        vm,
        "MediaSource",
        ms_proto,
        vec![ms_proto],
        Rc::new(move |vm, _this, _args| {
            let ms_id = h.borrow_mut().alloc_id();
            let ms_rc = Rc::new(RefCell::new(MediaSource::new()));
            let ms_obj = vm.heap.alloc_plain(Some(ms_proto));
            set_prop_val(vm, ms_obj, "__velo_ms_id", JsVal::from_i32(ms_id));
            set_prop_str(vm, ms_obj, "readyState", "closed");
            set_prop_val(vm, ms_obj, "duration", JsVal::from_f64(f64::NAN));
            h.borrow_mut().media_sources.insert(ms_id, (ms_obj, ms_rc));
            Ok(JsVal::from_obj(ms_obj))
        }),
    );

    def_host_fn(
        vm,
        ms_ctor,
        "isTypeSupported",
        vec![],
        Rc::new(|vm, _this, args| {
            let mime = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            Ok(JsVal::from_bool(MediaSource::is_type_supported(&mime)))
        }),
    );
}

fn install_dom_media_element_hooks(vm: &mut Vm, hub: &Rc<RefCell<MediaHostHub>>) {
    let h_get = Rc::clone(hub);
    vm.host_dom_get_hooks.push(Rc::new(move |vm, nid, prop| {
        let is_media = vm
            .dom
            .as_ref()
            .and_then(|d| d.doc.tag_name(nid))
            .is_some_and(|t| t == "video" || t == "audio");
        if !is_media {
            return None;
        }
        match prop {
            "src" => {
                let s = h_get.borrow_mut().ensure_element(nid).element.src.clone();
                Some(Ok(JsVal::from_str(vm.heap.strings.intern(&s))))
            }
            "readyState" => {
                let rs = h_get.borrow_mut().ensure_element(nid).element.ready_state as i32;
                Some(Ok(JsVal::from_i32(rs)))
            }
            "networkState" => {
                let ns = h_get.borrow_mut().ensure_element(nid).element.network_state as i32;
                Some(Ok(JsVal::from_i32(ns)))
            }
            "currentTime" => {
                let ct = h_get.borrow_mut().ensure_element(nid).element.current_time;
                Some(Ok(JsVal::from_f64(ct)))
            }
            "duration" => {
                let d = h_get.borrow_mut().ensure_element(nid).element.duration;
                Some(Ok(JsVal::from_f64(d)))
            }
            "paused" => {
                let p = h_get.borrow_mut().ensure_element(nid).element.paused;
                Some(Ok(JsVal::from_bool(p)))
            }
            "ended" => {
                let e = h_get.borrow_mut().ensure_element(nid).element.ended;
                Some(Ok(JsVal::from_bool(e)))
            }
            "seeking" => {
                let s = h_get.borrow_mut().ensure_element(nid).element.seeking;
                Some(Ok(JsVal::from_bool(s)))
            }
            "volume" => {
                let v = h_get.borrow_mut().ensure_element(nid).element.volume;
                Some(Ok(JsVal::from_f64(v)))
            }
            "muted" => {
                let m = h_get.borrow_mut().ensure_element(nid).element.muted;
                Some(Ok(JsVal::from_bool(m)))
            }
            "playbackRate" => {
                let r = h_get.borrow_mut().ensure_element(nid).element.playback_rate;
                Some(Ok(JsVal::from_f64(r)))
            }
            "videoWidth" => {
                let w = h_get
                    .borrow_mut()
                    .ensure_element(nid)
                    .current_frame
                    .as_ref()
                    .map_or(0, |f| f.width as i32);
                Some(Ok(JsVal::from_i32(w)))
            }
            "videoHeight" => {
                let h_px = h_get
                    .borrow_mut()
                    .ensure_element(nid)
                    .current_frame
                    .as_ref()
                    .map_or(0, |f| f.height as i32);
                Some(Ok(JsVal::from_i32(h_px)))
            }
            "buffered" => {
                let tr = h_get.borrow_mut().ensure_element(nid).element.buffered();
                Some(Ok(JsVal::from_obj(build_time_ranges_obj(vm, tr))))
            }
            "seekable" => {
                let tr = h_get.borrow_mut().ensure_element(nid).element.seekable();
                Some(Ok(JsVal::from_obj(build_time_ranges_obj(vm, tr))))
            }
            "play" => {
                let hh = Rc::clone(&h_get);
                let fn_obj = vm.heap.alloc_host_closure(
                    Some(vm.function_proto),
                    "play",
                    vec![],
                    Rc::new(move |vm, _this, _args| {
                        let p = new_pending_promise(vm);
                        let evs = {
                            let mut st = hh.borrow_mut();
                            let b = st.ensure_element(nid);
                            let _ = b.element.play();
                            b.av_sync.play();
                            b.decode_frame_at_current_time();
                            b.element.drain_events()
                        };
                        dispatch_media_events_to_dom(vm, nid, evs)?;
                        resolve_promise(vm, p, JsVal::UNDEFINED);
                        Ok(JsVal::from_obj(p))
                    }),
                );
                Some(Ok(JsVal::from_obj(fn_obj)))
            }
            "pause" => {
                let hh = Rc::clone(&h_get);
                let fn_obj = vm.heap.alloc_host_closure(
                    Some(vm.function_proto),
                    "pause",
                    vec![],
                    Rc::new(move |vm, _this, _args| {
                        let evs = {
                            let mut st = hh.borrow_mut();
                            let b = st.ensure_element(nid);
                            b.element.pause();
                            b.av_sync.pause();
                            b.element.drain_events()
                        };
                        dispatch_media_events_to_dom(vm, nid, evs)?;
                        Ok(JsVal::UNDEFINED)
                    }),
                );
                Some(Ok(JsVal::from_obj(fn_obj)))
            }
            "canPlayType" => {
                let fn_obj = vm.heap.alloc_host_closure(
                    Some(vm.function_proto),
                    "canPlayType",
                    vec![],
                    Rc::new(|vm, _this, args| {
                        let mime = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
                        let res = if MediaSource::is_type_supported(&mime) {
                            "probably"
                        } else {
                            ""
                        };
                        Ok(JsVal::from_str(vm.heap.strings.intern(res)))
                    }),
                );
                Some(Ok(JsVal::from_obj(fn_obj)))
            }
            _ => None,
        }
    }));

    let h_set = Rc::clone(hub);
    vm.host_dom_set_hooks
        .push(Rc::new(move |vm, nid, prop, val| {
            let is_media = vm
                .dom
                .as_ref()
                .and_then(|d| d.doc.tag_name(nid))
                .is_some_and(|t| t == "video" || t == "audio");
            if !is_media {
                return None;
            }
            match prop {
                "src" => {
                    let url = vm.to_string(val);
                    let opened_ms_obj = {
                        let mut st = h_set.borrow_mut();
                        let ms_id = st.url_to_ms_id.get(&url).copied();
                        let ms_pair = ms_id
                            .and_then(|id| st.media_sources.get(&id).cloned())
                            .map(|(obj, rc)| (id_or_zero(ms_id), obj, rc));
                        if let Some((mid, ms_obj, ms_rc)) = ms_pair {
                            let bound = st.ensure_element(nid);
                            url.clone_into(&mut bound.element.src);
                            bound.element.attach_media_source(ms_rc);
                            bound.media_source_id = Some(mid);
                            Some(ms_obj)
                        } else {
                            let bound = st.ensure_element(nid);
                            bound.element.src = url;
                            None
                        }
                    };
                    if let Some(ms_obj) = opened_ms_obj {
                        set_prop_str(vm, ms_obj, "readyState", "open");
                        let job = vm.heap.alloc_host_closure(
                            Some(vm.function_proto),
                            "dispatchSourceOpen",
                            vec![ms_obj],
                            Rc::new(move |vm, _this, _args| {
                                let ev = make_event_obj(vm, "sourceopen");
                                fire_target_event(vm, ms_obj, "sourceopen", ev)?;
                                Ok(JsVal::UNDEFINED)
                            }),
                        );
                        vm.event_loop
                            .enqueue_microtask(JsVal::from_obj(job), Vec::new());
                    }
                    Some(Ok(()))
                }
                "currentTime" => {
                    let target = vm.to_number(val);
                    let evs = {
                        let mut st = h_set.borrow_mut();
                        let b = st.ensure_element(nid);
                        if let Err(e) = b.element.seek(target) {
                            return Some(Err(VmError::RangeError(e.to_string())));
                        }
                        b.av_sync.flush_on_seek(b.element.current_time);
                        b.last_fed_pts = None;
                        b.decode_frame_at_current_time();
                        b.element.drain_events()
                    };
                    Some(dispatch_media_events_to_dom(vm, nid, evs))
                }
                "volume" => {
                    let v = vm.to_number(val);
                    let mut st = h_set.borrow_mut();
                    let b = st.ensure_element(nid);
                    if let Err(e) = b.element.set_volume(v) {
                        return Some(Err(VmError::RangeError(e.to_string())));
                    }
                    b.av_sync.set_volume(v);
                    Some(Ok(()))
                }
                "muted" => {
                    let m = vm.is_truthy(val);
                    let mut st = h_set.borrow_mut();
                    let b = st.ensure_element(nid);
                    b.element.set_muted(m);
                    b.av_sync.set_muted(m);
                    Some(Ok(()))
                }
                "playbackRate" => {
                    let r = vm.to_number(val);
                    let mut st = h_set.borrow_mut();
                    let b = st.ensure_element(nid);
                    if let Err(e) = b.element.set_playback_rate(r) {
                        return Some(Err(VmError::RangeError(e.to_string())));
                    }
                    Some(Ok(()))
                }
                _ => None,
            }
        }));
}

fn id_or_zero(id: Option<i32>) -> i32 {
    id.unwrap_or(0)
}

fn sync_elements_bound_to_ms(
    vm: &mut Vm,
    hub: &Rc<RefCell<MediaHostHub>>,
    ms_id: i32,
) -> Result<(), VmError> {
    let mut pending: Vec<(NodeId, Vec<MediaEvent>)> = Vec::new();
    {
        let mut st = hub.borrow_mut();
        for (&nid, bound) in &mut st.elements {
            if bound.media_source_id == Some(ms_id) {
                bound.element.sync_from_media_source();
                bound.decode_frame_at_current_time();
                let evs = bound.element.drain_events();
                if !evs.is_empty() {
                    pending.push((nid, evs));
                }
            }
        }
    }
    for (nid, evs) in pending {
        dispatch_media_events_to_dom(vm, nid, evs)?;
    }
    Ok(())
}

fn dispatch_media_events_to_dom(
    vm: &mut Vm,
    nid: NodeId,
    events: Vec<MediaEvent>,
) -> Result<(), VmError> {
    for ev in events {
        let name = match ev {
            MediaEvent::LoadedMetadata => "loadedmetadata",
            MediaEvent::LoadedData => "loadeddata",
            MediaEvent::CanPlay => "canplay",
            MediaEvent::Playing => "playing",
            MediaEvent::Pause => "pause",
            MediaEvent::Waiting => "waiting",
            MediaEvent::Seeking => "seeking",
            MediaEvent::Seeked => "seeked",
            MediaEvent::TimeUpdate => "timeupdate",
            MediaEvent::Ended => "ended",
            MediaEvent::Encrypted { .. } => "encrypted",
            MediaEvent::Error(_) => "error",
        };
        let _ = dom_bridge::dispatch_dom_event_by_name(vm, nid, name)?;
        // Also invoke inline `el.on<name>` property if attached directly on the wrapper
        let wrapper = dom_bridge::wrap_node(vm, nid);
        if let Some(wid) = wrapper.as_obj() {
            let on_prop = format!("on{name}");
            if let Some(cb) = get_prop_val(vm, wid, &on_prop)
                && cb.as_obj().is_some()
            {
                let js_ev = make_event_obj(vm, name);
                let _ = vm.call_value(cb, wrapper, &[js_ev])?;
            }
        }
    }
    Ok(())
}

fn sync_sb_js_props(vm: &mut Vm, sb_obj: ObjId, sb: &velo_media::SourceBuffer) {
    set_prop_val(vm, sb_obj, "updating", JsVal::from_bool(sb.updating));
    let tr_obj = build_time_ranges_obj(vm, sb.buffered.clone());
    set_prop_val(vm, sb_obj, "buffered", JsVal::from_obj(tr_obj));
}

fn build_time_ranges_obj(vm: &mut Vm, ranges: TimeRanges) -> ObjId {
    let obj = vm.heap.alloc_plain(Some(vm.object_proto));
    set_prop_val(vm, obj, "length", JsVal::from_i32(ranges.len() as i32));
    let rc = Rc::new(ranges);
    let r1 = Rc::clone(&rc);
    def_host_fn(
        vm,
        obj,
        "start",
        vec![],
        Rc::new(move |vm, _this, args| {
            let idx = args
                .first()
                .copied()
                .map_or(0, |v| vm.to_number(v) as usize);
            let s = r1
                .start(idx)
                .ok_or_else(|| VmError::RangeError(String::from("TimeRanges.start index OOB")))?;
            Ok(JsVal::from_f64(s))
        }),
    );
    def_host_fn(
        vm,
        obj,
        "end",
        vec![],
        Rc::new(move |vm, _this, args| {
            let idx = args
                .first()
                .copied()
                .map_or(0, |v| vm.to_number(v) as usize);
            let e = rc
                .end(idx)
                .ok_or_else(|| VmError::RangeError(String::from("TimeRanges.end index OOB")))?;
            Ok(JsVal::from_f64(e))
        }),
    );
    obj
}

fn make_event_obj(vm: &mut Vm, ev_type: &str) -> JsVal {
    let ev = vm.heap.alloc_plain(Some(vm.object_proto));
    set_prop_str(vm, ev, "type", ev_type);
    JsVal::from_obj(ev)
}

#[allow(dead_code)]
fn ms_ready_state_str(rs: MediaSourceReadyState) -> &'static str {
    match rs {
        MediaSourceReadyState::Closed => "closed",
        MediaSourceReadyState::Open => "open",
        MediaSourceReadyState::Ended => "ended",
    }
}
