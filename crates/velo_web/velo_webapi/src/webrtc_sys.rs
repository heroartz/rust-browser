//! WebRTC (`RTCPeerConnection`, `RTCDataChannel`, `RTCSessionDescription`, `RTCIceCandidate`,
//! `MediaStream`, `MediaStreamTrack`, `navigator.mediaDevices.getUserMedia`),
//! WebAuthn (`navigator.credentials.create`/`get`, `PublicKeyCredential` with Windows
//! `webauthn.dll` dynamic bridge + software FIDO2 test provider), Fullscreen API, and
//! Page Visibility API (`document.visibilityState`, `document.hidden`, `visibilitychange`).

#![allow(clippy::unnecessary_wraps)]

use crate::helpers::{
    attach_event_target_methods, bytes_to_arraybuffer, def_global_host_ctor, def_host_fn,
    extract_bytes, fire_target_event, get_prop_str, get_prop_val, set_prop_str, set_prop_val,
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use velo_dom::NodeId;
use velo_js::dom_bridge;
use velo_js::event_loop::{new_pending_promise, reject_promise, resolve_promise};
use velo_js::{JsVal, ObjId, Vm, VmError};
use velo_net::ParsedUrl;

// =========================================================================
// WebRTC Loopback Peer & DataChannel Router
// =========================================================================

struct RtcChannelState {
    id: i32,
    label: String,
    js_obj: ObjId,
    remote_channel: Option<i32>,
    ready_state: &'static str,
}

struct RtcPeerState {
    id: i32,
    js_obj: ObjId,
    ufrag: String,
    fingerprint: String,
    remote_ufrag: Option<String>,
    paired_peer: Option<i32>,
    local_sdp: Option<String>,
    remote_sdp: Option<String>,
    channels: Vec<i32>,
    connected: bool,
}

enum RtcPendingDelivery {
    ChannelOpen(ObjId),
    DataChannelCreated {
        target_pc: ObjId,
        channel_obj: ObjId,
    },
    ChannelMessageText {
        target_dc: ObjId,
        text: String,
    },
    ChannelMessageBinary {
        target_dc: ObjId,
        bytes: Vec<u8>,
    },
    IceCandidate {
        target_pc: ObjId,
        candidate_sdp: String,
    },
}

type WebAuthnCredentialRecord = (Vec<u8>, Vec<u8>);

/// Host state for WebRTC loopback signaling/datachannels, WebAuthn software/Windows bridge,
/// Page Visibility, and Fullscreen API notifications.
pub struct RtcAndSystemHub {
    next_id: i32,
    peers: HashMap<i32, RtcPeerState>,
    channels: HashMap<i32, RtcChannelState>,
    pending_rtc: VecDeque<RtcPendingDelivery>,
    dc_proto: ObjId,
    sdp_proto: ObjId,
    ice_proto: ObjId,
    stream_proto: ObjId,
    track_proto: ObjId,
    // WebAuthn mock/software credential store (rpId -> (cred_id, pkcs8_key_bytes))
    webauthn_mock_enabled: bool,
    webauthn_creds: HashMap<String, Vec<WebAuthnCredentialRecord>>,
    // Page Visibility & Fullscreen
    visible: bool,
    fullscreen_node: Option<NodeId>,
    fullscreen_changes: Vec<bool>,
}

impl RtcAndSystemHub {
    fn alloc_id(&mut self) -> i32 {
        self.next_id += 1;
        self.next_id
    }

    pub fn collect_roots(&self, roots: &mut Vec<ObjId>) {
        roots.push(self.dc_proto);
        roots.push(self.sdp_proto);
        roots.push(self.ice_proto);
        roots.push(self.stream_proto);
        roots.push(self.track_proto);
        for pc in self.peers.values() {
            roots.push(pc.js_obj);
        }
        for ch in self.channels.values() {
            roots.push(ch.js_obj);
        }
    }

    pub fn pump(hub_rc: &Rc<RefCell<Self>>, vm: &mut Vm) -> Result<usize, VmError> {
        let deliveries: Vec<RtcPendingDelivery> =
            hub_rc.borrow_mut().pending_rtc.drain(..).collect();
        let count = deliveries.len();
        for item in deliveries {
            match item {
                RtcPendingDelivery::ChannelOpen(dc_obj) => {
                    set_prop_str(vm, dc_obj, "readyState", "open");
                    let ev = vm.heap.alloc_plain(Some(vm.object_proto));
                    set_prop_str(vm, ev, "type", "open");
                    fire_target_event(vm, dc_obj, "open", JsVal::from_obj(ev))?;
                }
                RtcPendingDelivery::DataChannelCreated {
                    target_pc,
                    channel_obj,
                } => {
                    let ev = vm.heap.alloc_plain(Some(vm.object_proto));
                    set_prop_str(vm, ev, "type", "datachannel");
                    set_prop_val(vm, ev, "channel", JsVal::from_obj(channel_obj));
                    fire_target_event(vm, target_pc, "datachannel", JsVal::from_obj(ev))?;
                }
                RtcPendingDelivery::ChannelMessageText { target_dc, text } => {
                    let ev = vm.heap.alloc_plain(Some(vm.object_proto));
                    set_prop_str(vm, ev, "type", "message");
                    set_prop_str(vm, ev, "data", &text);
                    fire_target_event(vm, target_dc, "message", JsVal::from_obj(ev))?;
                }
                RtcPendingDelivery::ChannelMessageBinary { target_dc, bytes } => {
                    let ev = vm.heap.alloc_plain(Some(vm.object_proto));
                    set_prop_str(vm, ev, "type", "message");
                    let ab = bytes_to_arraybuffer(vm, bytes);
                    set_prop_val(vm, ev, "data", ab);
                    fire_target_event(vm, target_dc, "message", JsVal::from_obj(ev))?;
                }
                RtcPendingDelivery::IceCandidate {
                    target_pc,
                    candidate_sdp,
                } => {
                    let cand = vm.heap.alloc_plain(Some(hub_rc.borrow().ice_proto));
                    set_prop_str(vm, cand, "candidate", &candidate_sdp);
                    set_prop_str(vm, cand, "sdpMid", "0");
                    set_prop_val(vm, cand, "sdpMLineIndex", JsVal::from_i32(0));
                    let ev = vm.heap.alloc_plain(Some(vm.object_proto));
                    set_prop_str(vm, ev, "type", "icecandidate");
                    set_prop_val(vm, ev, "candidate", JsVal::from_obj(cand));
                    fire_target_event(vm, target_pc, "icecandidate", JsVal::from_obj(ev))?;
                }
            }
        }
        Ok(count)
    }

    #[must_use]
    pub fn has_pending(&self) -> bool {
        !self.pending_rtc.is_empty()
    }

    pub fn set_visibility(
        hub_rc: &Rc<RefCell<Self>>,
        vm: &mut Vm,
        visible: bool,
    ) -> Result<(), VmError> {
        let changed = {
            let mut st = hub_rc.borrow_mut();
            if st.visible == visible {
                false
            } else {
                st.visible = visible;
                true
            }
        };
        if changed && let Some(doc_obj) = vm.dom.as_ref().map(|d| d.doc_obj) {
            set_prop_str(
                vm,
                doc_obj,
                "visibilityState",
                if visible { "visible" } else { "hidden" },
            );
            set_prop_val(vm, doc_obj, "hidden", JsVal::from_bool(!visible));
            if let Some(root) = vm.dom.as_ref().map(|d| d.doc.root) {
                let _ = dom_bridge::dispatch_dom_event_by_name(vm, root, "visibilitychange")?;
            }
            let ev = vm.heap.alloc_plain(Some(vm.object_proto));
            set_prop_str(vm, ev, "type", "visibilitychange");
            fire_target_event(vm, doc_obj, "visibilitychange", JsVal::from_obj(ev))?;
        }
        Ok(())
    }

    pub fn take_fullscreen_changes(&mut self) -> Vec<bool> {
        std::mem::take(&mut self.fullscreen_changes)
    }
}

/// Probes whether Windows `webauthn.dll` platform API is available on this OS.
#[must_use]
pub fn probe_windows_webauthn_api_version() -> Option<u32> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::FreeLibrary;
        use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        use windows_core::{s, w};
        // SAFETY: Dynamically loads standard OS `webauthn.dll`, resolves optional
        // `WebAuthNGetApiVersionNumber`, invokes it with zero args, and frees the module handle.
        unsafe {
            let module = LoadLibraryW(w!("webauthn.dll")).ok()?;
            let proc = GetProcAddress(module, s!("WebAuthNGetApiVersionNumber"));
            let version = proc.map(|func| {
                let typed: unsafe extern "system" fn() -> u32 = std::mem::transmute(func);
                typed()
            });
            let _ = FreeLibrary(module);
            version
        }
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Installs WebRTC, MediaDevices/MediaStream, WebAuthn (`navigator.credentials`),
/// Fullscreen API, and Page Visibility API onto `vm`.
pub fn install_rtc_and_system_apis(
    vm: &mut Vm,
    current_url: &Rc<RefCell<String>>,
) -> Rc<RefCell<RtcAndSystemHub>> {
    let dc_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    attach_event_target_methods(vm, dc_proto);
    let sdp_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    let ice_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    let stream_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    let track_proto = vm.heap.alloc_plain(Some(vm.object_proto));

    let hub = Rc::new(RefCell::new(RtcAndSystemHub {
        next_id: 0,
        peers: HashMap::new(),
        channels: HashMap::new(),
        pending_rtc: VecDeque::new(),
        dc_proto,
        sdp_proto,
        ice_proto,
        stream_proto,
        track_proto,
        webauthn_mock_enabled: true,
        webauthn_creds: HashMap::new(),
        visible: true,
        fullscreen_node: None,
        fullscreen_changes: Vec::new(),
    }));

    let hub_gc = Rc::clone(&hub);
    vm.host_root_hooks.push(Rc::new(move |roots| {
        hub_gc.borrow().collect_roots(roots);
    }));

    install_webrtc(vm, &hub, dc_proto, sdp_proto, ice_proto);
    install_media_devices(vm, &hub, stream_proto, track_proto);
    install_webauthn(vm, &hub, current_url);
    install_visibility_and_fullscreen(vm, &hub);

    hub
}

fn install_webrtc(
    vm: &mut Vm,
    hub: &Rc<RefCell<RtcAndSystemHub>>,
    dc_proto: ObjId,
    sdp_proto: ObjId,
    ice_proto: ObjId,
) {
    // RTCSessionDescription
    let _ = def_global_host_ctor(
        vm,
        "RTCSessionDescription",
        sdp_proto,
        vec![sdp_proto],
        Rc::new(move |vm, _this, args| {
            let obj = vm.heap.alloc_plain(Some(sdp_proto));
            if let Some(init) = args.first().copied().and_then(JsVal::as_obj) {
                let ty = get_prop_str(vm, init, "type").unwrap_or_default();
                let sdp = get_prop_str(vm, init, "sdp").unwrap_or_default();
                set_prop_str(vm, obj, "type", &ty);
                set_prop_str(vm, obj, "sdp", &sdp);
            }
            Ok(JsVal::from_obj(obj))
        }),
    );

    // RTCIceCandidate
    let _ = def_global_host_ctor(
        vm,
        "RTCIceCandidate",
        ice_proto,
        vec![ice_proto],
        Rc::new(move |vm, _this, args| {
            let obj = vm.heap.alloc_plain(Some(ice_proto));
            if let Some(init) = args.first().copied().and_then(JsVal::as_obj) {
                let cand = get_prop_str(vm, init, "candidate").unwrap_or_default();
                let mid = get_prop_str(vm, init, "sdpMid").unwrap_or_else(|| String::from("0"));
                let mline =
                    get_prop_val(vm, init, "sdpMLineIndex").map_or(0, |v| vm.to_number(v) as i32);
                set_prop_str(vm, obj, "candidate", &cand);
                set_prop_str(vm, obj, "sdpMid", &mid);
                set_prop_val(vm, obj, "sdpMLineIndex", JsVal::from_i32(mline));
            }
            Ok(JsVal::from_obj(obj))
        }),
    );

    // RTCDataChannel.prototype.send / close
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        dc_proto,
        "send",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(oid) = this.as_obj() else {
                return Ok(JsVal::UNDEFINED);
            };
            let Some(dc_id) = get_prop_val(vm, oid, "__velo_dc_id").and_then(JsVal::as_i32) else {
                return Ok(JsVal::UNDEFINED);
            };
            let payload = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            let mut st = h.borrow_mut();
            let Some(remote_id) = st.channels.get(&dc_id).and_then(|c| c.remote_channel) else {
                return Err(VmError::TypeError(String::from(
                    "InvalidStateError: RTCDataChannel is not open",
                )));
            };
            let Some(target_dc) = st.channels.get(&remote_id).map(|c| c.js_obj) else {
                return Ok(JsVal::UNDEFINED);
            };
            if let Some(sid) = payload.as_str() {
                let text = vm.heap.strings.get(sid).to_owned();
                st.pending_rtc
                    .push_back(RtcPendingDelivery::ChannelMessageText { target_dc, text });
            } else {
                let bytes = extract_bytes(vm, payload)?;
                st.pending_rtc
                    .push_back(RtcPendingDelivery::ChannelMessageBinary { target_dc, bytes });
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        dc_proto,
        "close",
        vec![],
        Rc::new(move |vm, this, _args| {
            if let Some(oid) = this.as_obj()
                && let Some(dc_id) = get_prop_val(vm, oid, "__velo_dc_id").and_then(JsVal::as_i32)
            {
                if let Some(ch) = h.borrow_mut().channels.get_mut(&dc_id) {
                    ch.ready_state = "closed";
                }
                set_prop_str(vm, oid, "readyState", "closed");
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    // RTCPeerConnection.prototype
    let pc_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    attach_event_target_methods(vm, pc_proto);

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        pc_proto,
        "createDataChannel",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(pc_oid) = this.as_obj() else {
                return Err(VmError::TypeError(String::from(
                    "invalid RTCPeerConnection",
                )));
            };
            let Some(pc_id) = get_prop_val(vm, pc_oid, "__velo_pc_id").and_then(JsVal::as_i32)
            else {
                return Err(VmError::TypeError(String::from(
                    "invalid RTCPeerConnection",
                )));
            };
            let label = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let dc_obj = alloc_data_channel_js(vm, &h, &label, "connecting");
            let dc_id = get_prop_val(vm, dc_obj, "__velo_dc_id")
                .and_then(JsVal::as_i32)
                .unwrap_or(0);
            let mut st = h.borrow_mut();
            if let Some(pc) = st.peers.get_mut(&pc_id) {
                pc.channels.push(dc_id);
            }
            // If already connected to a loopback peer, pair and open immediately!
            let paired = st.peers.get(&pc_id).and_then(|p| p.paired_peer);
            drop(st);
            if let Some(other_pc_id) = paired {
                pair_peer_channels(vm, &h, pc_id, other_pc_id);
            }
            Ok(JsVal::from_obj(dc_obj))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        pc_proto,
        "createOffer",
        vec![],
        Rc::new(move |vm, this, _args| create_sdp_promise(vm, this, &h, "offer")),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        pc_proto,
        "createAnswer",
        vec![],
        Rc::new(move |vm, this, _args| create_sdp_promise(vm, this, &h, "answer")),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        pc_proto,
        "setLocalDescription",
        vec![],
        Rc::new(move |vm, this, args| {
            let promise = new_pending_promise(vm);
            if let Some(pc_oid) = this.as_obj()
                && let Some(pc_id) =
                    get_prop_val(vm, pc_oid, "__velo_pc_id").and_then(JsVal::as_i32)
            {
                let sdp_str = args
                    .first()
                    .copied()
                    .and_then(JsVal::as_obj)
                    .and_then(|o| get_prop_str(vm, o, "sdp"))
                    .unwrap_or_default();
                let cand = {
                    let mut st = h.borrow_mut();
                    let ufrag = st
                        .peers
                        .get(&pc_id)
                        .map(|p| p.ufrag.clone())
                        .unwrap_or_default();
                    if let Some(pc) = st.peers.get_mut(&pc_id) {
                        pc.local_sdp = Some(sdp_str);
                    }
                    format!("candidate:1 1 udp 2122260223 127.0.0.1 54321 typ host ufrag {ufrag}")
                };
                if let Some(desc) = args.first().copied() {
                    set_prop_val(vm, pc_oid, "localDescription", desc);
                }
                h.borrow_mut()
                    .pending_rtc
                    .push_back(RtcPendingDelivery::IceCandidate {
                        target_pc: pc_oid,
                        candidate_sdp: cand,
                    });
            }
            resolve_promise(vm, promise, JsVal::UNDEFINED);
            Ok(JsVal::from_obj(promise))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        pc_proto,
        "setRemoteDescription",
        vec![],
        Rc::new(move |vm, this, args| {
            let promise = new_pending_promise(vm);
            if let Some(pc_oid) = this.as_obj()
                && let Some(pc_id) =
                    get_prop_val(vm, pc_oid, "__velo_pc_id").and_then(JsVal::as_i32)
            {
                let sdp_str = args
                    .first()
                    .copied()
                    .and_then(JsVal::as_obj)
                    .and_then(|o| get_prop_str(vm, o, "sdp"))
                    .unwrap_or_default();
                if let Some(desc) = args.first().copied() {
                    set_prop_val(vm, pc_oid, "remoteDescription", desc);
                }
                let remote_ufrag = extract_sdp_ufrag(&sdp_str);
                let paired_id = {
                    let mut st = h.borrow_mut();
                    let found_peer = remote_ufrag.as_deref().and_then(|uf| {
                        st.peers
                            .values()
                            .find(|p| p.id != pc_id && p.ufrag == uf)
                            .map(|p| p.id)
                    });
                    if let Some(pc) = st.peers.get_mut(&pc_id) {
                        pc.remote_sdp = Some(sdp_str);
                        pc.remote_ufrag = remote_ufrag;
                        pc.paired_peer = found_peer;
                    }
                    // Complete handshake if the remote peer already paired with us
                    if let Some(other_id) = found_peer {
                        let both_ready = st
                            .peers
                            .get(&other_id)
                            .is_some_and(|op| op.paired_peer == Some(pc_id));
                        if both_ready {
                            if let Some(pc) = st.peers.get_mut(&pc_id) {
                                pc.connected = true;
                            }
                            if let Some(other) = st.peers.get_mut(&other_id) {
                                other.connected = true;
                            }
                            Some(other_id)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                };
                if let Some(other_id) = paired_id {
                    let other_oid = h.borrow().peers.get(&other_id).map(|p| p.js_obj);
                    for oid in [Some(pc_oid), other_oid].into_iter().flatten() {
                        set_prop_str(vm, oid, "iceConnectionState", "connected");
                        set_prop_str(vm, oid, "connectionState", "connected");
                        set_prop_str(vm, oid, "signalingState", "stable");
                    }
                    pair_peer_channels(vm, &h, other_id, pc_id);
                    pair_peer_channels(vm, &h, pc_id, other_id);
                }
            }
            resolve_promise(vm, promise, JsVal::UNDEFINED);
            Ok(JsVal::from_obj(promise))
        }),
    );

    def_host_fn(
        vm,
        pc_proto,
        "addIceCandidate",
        vec![],
        Rc::new(|vm, _this, _args| {
            let promise = new_pending_promise(vm);
            resolve_promise(vm, promise, JsVal::UNDEFINED);
            Ok(JsVal::from_obj(promise))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        pc_proto,
        "close",
        vec![],
        Rc::new(move |vm, this, _args| {
            if let Some(pc_oid) = this.as_obj()
                && let Some(pc_id) =
                    get_prop_val(vm, pc_oid, "__velo_pc_id").and_then(JsVal::as_i32)
            {
                if let Some(pc) = h.borrow_mut().peers.get_mut(&pc_id) {
                    pc.connected = false;
                }
                set_prop_str(vm, pc_oid, "iceConnectionState", "closed");
                set_prop_str(vm, pc_oid, "connectionState", "closed");
                set_prop_str(vm, pc_oid, "signalingState", "closed");
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    let _ = def_global_host_ctor(
        vm,
        "RTCPeerConnection",
        pc_proto,
        vec![pc_proto],
        Rc::new(move |vm, _this, _args| {
            let obj = vm.heap.alloc_plain(Some(pc_proto));
            let pc_id = {
                let mut st = h.borrow_mut();
                let id = st.alloc_id();
                let ufrag = format!("veloufrag{id:04}");
                let fp = format!(
                    "AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:{:02X}:{:02X}",
                    (id >> 8) & 0xFF,
                    id & 0xFF
                );
                st.peers.insert(
                    id,
                    RtcPeerState {
                        id,
                        js_obj: obj,
                        ufrag,
                        fingerprint: fp,
                        remote_ufrag: None,
                        paired_peer: None,
                        local_sdp: None,
                        remote_sdp: None,
                        channels: Vec::new(),
                        connected: false,
                    },
                );
                id
            };
            set_prop_val(vm, obj, "__velo_pc_id", JsVal::from_i32(pc_id));
            set_prop_str(vm, obj, "signalingState", "stable");
            set_prop_str(vm, obj, "iceConnectionState", "new");
            set_prop_str(vm, obj, "connectionState", "new");
            Ok(JsVal::from_obj(obj))
        }),
    );
}

fn alloc_data_channel_js(
    vm: &mut Vm,
    hub: &Rc<RefCell<RtcAndSystemHub>>,
    label: &str,
    ready_state: &'static str,
) -> ObjId {
    let proto = hub.borrow().dc_proto;
    let obj = vm.heap.alloc_plain(Some(proto));
    let dc_id = {
        let mut st = hub.borrow_mut();
        let id = st.alloc_id();
        st.channels.insert(
            id,
            RtcChannelState {
                id,
                label: label.to_owned(),
                js_obj: obj,
                remote_channel: None,
                ready_state,
            },
        );
        id
    };
    set_prop_val(vm, obj, "__velo_dc_id", JsVal::from_i32(dc_id));
    set_prop_str(vm, obj, "label", label);
    set_prop_str(vm, obj, "readyState", ready_state);
    set_prop_str(vm, obj, "binaryType", "arraybuffer");
    obj
}

fn pair_peer_channels(
    vm: &mut Vm,
    hub: &Rc<RefCell<RtcAndSystemHub>>,
    src_pc_id: i32,
    dst_pc_id: i32,
) {
    let unpaired: Vec<(i32, String, ObjId)> = {
        let st = hub.borrow();
        let Some(pc) = st.peers.get(&src_pc_id) else {
            return;
        };
        pc.channels
            .iter()
            .filter_map(|cid| st.channels.get(cid))
            .filter(|ch| ch.remote_channel.is_none())
            .map(|ch| (ch.id, ch.label.clone(), ch.js_obj))
            .collect()
    };
    let Some(dst_pc_obj) = hub.borrow().peers.get(&dst_pc_id).map(|p| p.js_obj) else {
        return;
    };
    for (src_dc_id, label, src_dc_obj) in unpaired {
        let dst_dc_obj = alloc_data_channel_js(vm, hub, &label, "open");
        let dst_dc_id = get_prop_val(vm, dst_dc_obj, "__velo_dc_id")
            .and_then(JsVal::as_i32)
            .unwrap_or(0);
        let mut st = hub.borrow_mut();
        if let Some(src_ch) = st.channels.get_mut(&src_dc_id) {
            src_ch.remote_channel = Some(dst_dc_id);
            src_ch.ready_state = "open";
        }
        if let Some(dst_ch) = st.channels.get_mut(&dst_dc_id) {
            dst_ch.remote_channel = Some(src_dc_id);
            dst_ch.ready_state = "open";
        }
        if let Some(dst_pc) = st.peers.get_mut(&dst_pc_id) {
            dst_pc.channels.push(dst_dc_id);
        }
        st.pending_rtc
            .push_back(RtcPendingDelivery::DataChannelCreated {
                target_pc: dst_pc_obj,
                channel_obj: dst_dc_obj,
            });
        st.pending_rtc
            .push_back(RtcPendingDelivery::ChannelOpen(src_dc_obj));
        st.pending_rtc
            .push_back(RtcPendingDelivery::ChannelOpen(dst_dc_obj));
    }
}

fn create_sdp_promise(
    vm: &mut Vm,
    this: JsVal,
    hub: &Rc<RefCell<RtcAndSystemHub>>,
    sdp_type: &str,
) -> Result<JsVal, VmError> {
    let promise = new_pending_promise(vm);
    let Some(pc_oid) = this.as_obj() else {
        resolve_promise(vm, promise, JsVal::NULL);
        return Ok(JsVal::from_obj(promise));
    };
    let Some(pc_id) = get_prop_val(vm, pc_oid, "__velo_pc_id").and_then(JsVal::as_i32) else {
        resolve_promise(vm, promise, JsVal::NULL);
        return Ok(JsVal::from_obj(promise));
    };
    let (sdp_text, sdp_proto) = {
        let st = hub.borrow();
        let Some(pc) = st.peers.get(&pc_id) else {
            resolve_promise(vm, promise, JsVal::NULL);
            return Ok(JsVal::from_obj(promise));
        };
        let setup = if sdp_type == "offer" {
            "actpass"
        } else {
            "active"
        };
        let sdp = format!(
            "v=0\r\no=- {id} 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\nc=IN IP4 0.0.0.0\r\na=ice-ufrag:{ufrag}\r\na=ice-pwd:velopwd{id:016}\r\na=fingerprint:sha-256 {fp}\r\na=setup:{setup}\r\na=mid:0\r\na=sctp-port:5000\r\n",
            id = pc.id,
            ufrag = pc.ufrag,
            fp = pc.fingerprint,
        );
        (sdp, st.sdp_proto)
    };
    let desc = vm.heap.alloc_plain(Some(sdp_proto));
    set_prop_str(vm, desc, "type", sdp_type);
    set_prop_str(vm, desc, "sdp", &sdp_text);
    resolve_promise(vm, promise, JsVal::from_obj(desc));
    Ok(JsVal::from_obj(promise))
}

fn extract_sdp_ufrag(sdp: &str) -> Option<String> {
    for line in sdp.lines() {
        if let Some(val) = line.trim().strip_prefix("a=ice-ufrag:") {
            return Some(val.trim().to_owned());
        }
    }
    None
}

// =========================================================================
// MediaStream / MediaStreamTrack / navigator.mediaDevices.getUserMedia
// =========================================================================

fn install_media_devices(
    vm: &mut Vm,
    hub: &Rc<RefCell<RtcAndSystemHub>>,
    stream_proto: ObjId,
    track_proto: ObjId,
) {
    def_host_fn(
        vm,
        track_proto,
        "stop",
        vec![],
        Rc::new(|vm, this, _args| {
            if let Some(oid) = this.as_obj() {
                set_prop_str(vm, oid, "readyState", "ended");
                set_prop_val(vm, oid, "enabled", JsVal::FALSE);
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    def_host_fn(
        vm,
        stream_proto,
        "getTracks",
        vec![],
        Rc::new(|vm, this, _args| {
            let tracks = this
                .as_obj()
                .and_then(|o| get_prop_val(vm, o, "__velo_tracks"))
                .unwrap_or_else(|| {
                    JsVal::from_obj(vm.heap.alloc_array(Some(vm.array_proto), Vec::new()))
                });
            Ok(tracks)
        }),
    );

    def_host_fn(
        vm,
        stream_proto,
        "getAudioTracks",
        vec![],
        Rc::new(|vm, this, _args| filter_stream_tracks(vm, this, "audio")),
    );

    def_host_fn(
        vm,
        stream_proto,
        "getVideoTracks",
        vec![],
        Rc::new(|vm, this, _args| filter_stream_tracks(vm, this, "video")),
    );

    let _ = def_global_host_ctor(
        vm,
        "MediaStream",
        stream_proto,
        vec![stream_proto],
        Rc::new(move |vm, _this, _args| {
            let obj = vm.heap.alloc_plain(Some(stream_proto));
            let arr = vm.heap.alloc_array(Some(vm.array_proto), Vec::new());
            set_prop_val(vm, obj, "__velo_tracks", JsVal::from_obj(arr));
            set_prop_val(vm, obj, "active", JsVal::TRUE);
            Ok(JsVal::from_obj(obj))
        }),
    );

    if let Some(nav_obj) = get_prop_val(vm, vm.global, "navigator").and_then(JsVal::as_obj) {
        let md_obj = vm.heap.alloc_plain(Some(vm.object_proto));
        let h = Rc::clone(hub);
        def_host_fn(
            vm,
            md_obj,
            "getUserMedia",
            vec![stream_proto, track_proto],
            Rc::new(move |vm, _this, args| {
                let promise = new_pending_promise(vm);
                let constraints = args.first().copied().and_then(JsVal::as_obj);
                let want_audio = constraints
                    .and_then(|o| get_prop_val(vm, o, "audio"))
                    .is_some_and(|v| vm.is_truthy(v));
                let want_video = constraints
                    .and_then(|o| get_prop_val(vm, o, "video"))
                    .is_some_and(|v| vm.is_truthy(v));
                let mut tracks = Vec::new();
                if want_audio {
                    tracks.push(alloc_track(vm, &h, track_proto, "audio"));
                }
                if want_video {
                    tracks.push(alloc_track(vm, &h, track_proto, "video"));
                }
                let stream = vm.heap.alloc_plain(Some(stream_proto));
                let sid = h.borrow_mut().alloc_id();
                set_prop_str(vm, stream, "id", &format!("velo-stream-{sid}"));
                set_prop_val(vm, stream, "active", JsVal::TRUE);
                let arr = vm.heap.alloc_array(Some(vm.array_proto), tracks);
                set_prop_val(vm, stream, "__velo_tracks", JsVal::from_obj(arr));
                resolve_promise(vm, promise, JsVal::from_obj(stream));
                Ok(JsVal::from_obj(promise))
            }),
        );
        set_prop_val(vm, nav_obj, "mediaDevices", JsVal::from_obj(md_obj));
    }
}

fn alloc_track(vm: &mut Vm, hub: &Rc<RefCell<RtcAndSystemHub>>, proto: ObjId, kind: &str) -> JsVal {
    let tid = hub.borrow_mut().alloc_id();
    let obj = vm.heap.alloc_plain(Some(proto));
    set_prop_str(vm, obj, "id", &format!("velo-track-{kind}-{tid}"));
    set_prop_str(vm, obj, "kind", kind);
    set_prop_str(vm, obj, "readyState", "live");
    set_prop_val(vm, obj, "enabled", JsVal::TRUE);
    JsVal::from_obj(obj)
}

fn filter_stream_tracks(vm: &mut Vm, this: JsVal, kind: &str) -> Result<JsVal, VmError> {
    let mut matched = Vec::new();
    if let Some(oid) = this.as_obj()
        && let Some(arr_val) = get_prop_val(vm, oid, "__velo_tracks")
        && let Ok(items) = vm.collect_iterable(arr_val)
    {
        for item in items {
            if let Some(tid) = item.as_obj()
                && get_prop_str(vm, tid, "kind").as_deref() == Some(kind)
            {
                matched.push(item);
            }
        }
    }
    Ok(JsVal::from_obj(
        vm.heap.alloc_array(Some(vm.array_proto), matched),
    ))
}

// =========================================================================
// WebAuthn (`navigator.credentials.create` / `get`, Windows webauthn.dll + mock)
// =========================================================================

fn install_webauthn(
    vm: &mut Vm,
    hub: &Rc<RefCell<RtcAndSystemHub>>,
    current_url: &Rc<RefCell<String>>,
) {
    let pkc_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    let pkc_ctor = def_global_host_ctor(
        vm,
        "PublicKeyCredential",
        pkc_proto,
        vec![pkc_proto],
        Rc::new(|_vm, _this, _args| Err(VmError::TypeError(String::from("Illegal constructor")))),
    );
    def_host_fn(
        vm,
        pkc_ctor,
        "isUserVerifyingPlatformAuthenticatorAvailable",
        vec![],
        Rc::new(|vm, _this, _args| {
            let p = new_pending_promise(vm);
            let avail = probe_windows_webauthn_api_version().is_some();
            resolve_promise(vm, p, JsVal::from_bool(avail));
            Ok(JsVal::from_obj(p))
        }),
    );

    let Some(nav_obj) = get_prop_val(vm, vm.global, "navigator").and_then(JsVal::as_obj) else {
        return;
    };
    let creds_obj = vm.heap.alloc_plain(Some(vm.object_proto));

    // navigator.credentials.create({ publicKey: { rp, user, challenge, ... } })
    let h = Rc::clone(hub);
    let cu = Rc::clone(current_url);
    def_host_fn(
        vm,
        creds_obj,
        "create",
        vec![pkc_proto],
        Rc::new(move |vm, _this, args| {
            let promise = new_pending_promise(vm);
            let Some(opts) = args.first().copied().and_then(JsVal::as_obj) else {
                let err = JsVal::from_str(vm.heap.strings.intern("TypeError: missing options"));
                reject_promise(vm, promise, err);
                return Ok(JsVal::from_obj(promise));
            };
            let Some(pk) = get_prop_val(vm, opts, "publicKey").and_then(JsVal::as_obj) else {
                let err = JsVal::from_str(vm.heap.strings.intern("NotSupportedError"));
                reject_promise(vm, promise, err);
                return Ok(JsVal::from_obj(promise));
            };
            let url_str = cu.borrow().clone();
            let parsed = ParsedUrl::parse(&url_str).ok();
            let origin = parsed.as_ref().map_or_else(
                || String::from("https://localhost"),
                |u| u.origin().serialize(),
            );
            let default_rp = parsed
                .as_ref()
                .map_or_else(|| String::from("localhost"), |u| u.host.clone());
            let rp_id = get_prop_val(vm, pk, "rp")
                .and_then(JsVal::as_obj)
                .and_then(|rp| get_prop_str(vm, rp, "id"))
                .unwrap_or(default_rp);
            let challenge_bytes = get_prop_val(vm, pk, "challenge")
                .and_then(|v| extract_bytes(vm, v).ok())
                .unwrap_or_default();

            if !h.borrow().webauthn_mock_enabled {
                let err = JsVal::from_str(
                    vm.heap
                        .strings
                        .intern("NotAllowedError: interactive WebAuthn prompt required"),
                );
                reject_promise(vm, promise, err);
                return Ok(JsVal::from_obj(promise));
            }

            let rng = SystemRandom::new();
            let Ok(pkcs8_doc) = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
            else {
                let err = JsVal::from_str(vm.heap.strings.intern("OperationError"));
                reject_promise(vm, promise, err);
                return Ok(JsVal::from_obj(promise));
            };
            let mut cred_id = [0_u8; 16];
            let _ = rng.fill(&mut cred_id);
            let pub_bytes =
                EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8_doc.as_ref(), &rng)
                    .map(|kp| kp.public_key().as_ref().to_vec())
                    .unwrap_or_default();
            h.borrow_mut()
                .webauthn_creds
                .entry(rp_id.clone())
                .or_default()
                .push((cred_id.to_vec(), pkcs8_doc.as_ref().to_vec()));

            let client_data_json = format!(
                r#"{{"type":"webauthn.create","challenge":"{}","origin":"{}"}}"#,
                URL_SAFE_NO_PAD.encode(&challenge_bytes),
                origin
            );
            let rp_hash = digest(&SHA256, rp_id.as_bytes());
            let mut auth_data = Vec::with_capacity(37 + 16 + 2 + cred_id.len() + pub_bytes.len());
            auth_data.extend_from_slice(rp_hash.as_ref());
            auth_data.push(0x45); // UP | UV | AT
            auth_data.extend_from_slice(&1_u32.to_be_bytes());
            auth_data.extend_from_slice(&[0_u8; 16]); // AAGUID
            auth_data.extend_from_slice(&(cred_id.len() as u16).to_be_bytes());
            auth_data.extend_from_slice(&cred_id);
            auth_data.extend_from_slice(&pub_bytes);

            let cred_obj = vm.heap.alloc_plain(Some(pkc_proto));
            set_prop_str(vm, cred_obj, "type", "public-key");
            set_prop_str(vm, cred_obj, "id", &URL_SAFE_NO_PAD.encode(cred_id));
            let raw_ab = bytes_to_arraybuffer(vm, cred_id.to_vec());
            set_prop_val(vm, cred_obj, "rawId", raw_ab);
            let resp_obj = vm.heap.alloc_plain(Some(vm.object_proto));
            let cdj_ab = bytes_to_arraybuffer(vm, client_data_json.into_bytes());
            let att_ab = bytes_to_arraybuffer(vm, auth_data);
            set_prop_val(vm, resp_obj, "clientDataJSON", cdj_ab);
            set_prop_val(vm, resp_obj, "attestationObject", att_ab);
            set_prop_val(vm, cred_obj, "response", JsVal::from_obj(resp_obj));

            resolve_promise(vm, promise, JsVal::from_obj(cred_obj));
            Ok(JsVal::from_obj(promise))
        }),
    );

    // navigator.credentials.get({ publicKey: { rpId, challenge } })
    let h = Rc::clone(hub);
    let cu = Rc::clone(current_url);
    def_host_fn(
        vm,
        creds_obj,
        "get",
        vec![pkc_proto],
        Rc::new(move |vm, _this, args| {
            let promise = new_pending_promise(vm);
            let Some(opts) = args.first().copied().and_then(JsVal::as_obj) else {
                let err = JsVal::from_str(vm.heap.strings.intern("TypeError: missing options"));
                reject_promise(vm, promise, err);
                return Ok(JsVal::from_obj(promise));
            };
            let Some(pk) = get_prop_val(vm, opts, "publicKey").and_then(JsVal::as_obj) else {
                let err = JsVal::from_str(vm.heap.strings.intern("NotSupportedError"));
                reject_promise(vm, promise, err);
                return Ok(JsVal::from_obj(promise));
            };
            let url_str = cu.borrow().clone();
            let parsed = ParsedUrl::parse(&url_str).ok();
            let origin = parsed.as_ref().map_or_else(
                || String::from("https://localhost"),
                |u| u.origin().serialize(),
            );
            let default_rp = parsed
                .as_ref()
                .map_or_else(|| String::from("localhost"), |u| u.host.clone());
            let rp_id = get_prop_str(vm, pk, "rpId").unwrap_or(default_rp);
            let challenge_bytes = get_prop_val(vm, pk, "challenge")
                .and_then(|v| extract_bytes(vm, v).ok())
                .unwrap_or_default();

            let found = h
                .borrow()
                .webauthn_creds
                .get(&rp_id)
                .and_then(|list| list.last().cloned());
            let Some((cred_id, pkcs8_bytes)) = found else {
                let err = JsVal::from_str(
                    vm.heap
                        .strings
                        .intern("NotAllowedError: no matching WebAuthn credential"),
                );
                reject_promise(vm, promise, err);
                return Ok(JsVal::from_obj(promise));
            };

            let client_data_json = format!(
                r#"{{"type":"webauthn.get","challenge":"{}","origin":"{}"}}"#,
                URL_SAFE_NO_PAD.encode(&challenge_bytes),
                origin
            );
            let cdj_hash = digest(&SHA256, client_data_json.as_bytes());
            let rp_hash = digest(&SHA256, rp_id.as_bytes());
            let mut auth_data = Vec::with_capacity(37);
            auth_data.extend_from_slice(rp_hash.as_ref());
            auth_data.push(0x05); // UP | UV
            auth_data.extend_from_slice(&2_u32.to_be_bytes());

            let mut signed_payload = auth_data.clone();
            signed_payload.extend_from_slice(cdj_hash.as_ref());
            let rng = SystemRandom::new();
            let sig_bytes =
                EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &pkcs8_bytes, &rng)
                    .ok()
                    .and_then(|kp| kp.sign(&rng, &signed_payload).ok())
                    .map(|s| s.as_ref().to_vec())
                    .unwrap_or_default();

            let cred_obj = vm.heap.alloc_plain(Some(pkc_proto));
            set_prop_str(vm, cred_obj, "type", "public-key");
            set_prop_str(vm, cred_obj, "id", &URL_SAFE_NO_PAD.encode(&cred_id));
            let raw_ab = bytes_to_arraybuffer(vm, cred_id);
            set_prop_val(vm, cred_obj, "rawId", raw_ab);
            let resp_obj = vm.heap.alloc_plain(Some(vm.object_proto));
            let cdj_ab = bytes_to_arraybuffer(vm, client_data_json.into_bytes());
            let ad_ab = bytes_to_arraybuffer(vm, auth_data);
            let sig_ab = bytes_to_arraybuffer(vm, sig_bytes);
            set_prop_val(vm, resp_obj, "clientDataJSON", cdj_ab);
            set_prop_val(vm, resp_obj, "authenticatorData", ad_ab);
            set_prop_val(vm, resp_obj, "signature", sig_ab);
            set_prop_val(vm, cred_obj, "response", JsVal::from_obj(resp_obj));

            resolve_promise(vm, promise, JsVal::from_obj(cred_obj));
            Ok(JsVal::from_obj(promise))
        }),
    );

    set_prop_val(vm, nav_obj, "credentials", JsVal::from_obj(creds_obj));
}

// =========================================================================
// Page Visibility API & Fullscreen API
// =========================================================================

fn install_visibility_and_fullscreen(vm: &mut Vm, hub: &Rc<RefCell<RtcAndSystemHub>>) {
    if let Some(doc_obj) = vm.dom.as_ref().map(|d| d.doc_obj) {
        set_prop_str(vm, doc_obj, "visibilityState", "visible");
        set_prop_val(vm, doc_obj, "hidden", JsVal::FALSE);
        set_prop_val(vm, doc_obj, "fullscreenEnabled", JsVal::TRUE);
        set_prop_val(vm, doc_obj, "fullscreenElement", JsVal::NULL);

        let h = Rc::clone(hub);
        def_host_fn(
            vm,
            doc_obj,
            "exitFullscreen",
            vec![doc_obj],
            Rc::new(move |vm, _this, _args| {
                let promise = new_pending_promise(vm);
                let prev = h.borrow_mut().fullscreen_node.take();
                if prev.is_some() {
                    h.borrow_mut().fullscreen_changes.push(false);
                    set_prop_val(vm, doc_obj, "fullscreenElement", JsVal::NULL);
                    if let Some(root) = vm.dom.as_ref().map(|d| d.doc.root) {
                        let _ =
                            dom_bridge::dispatch_dom_event_by_name(vm, root, "fullscreenchange");
                    }
                    let ev = vm.heap.alloc_plain(Some(vm.object_proto));
                    set_prop_str(vm, ev, "type", "fullscreenchange");
                    let _ = fire_target_event(vm, doc_obj, "fullscreenchange", JsVal::from_obj(ev));
                }
                resolve_promise(vm, promise, JsVal::UNDEFINED);
                Ok(JsVal::from_obj(promise))
            }),
        );
    }

    // Element.prototype.requestFullscreen()
    let h = Rc::clone(hub);
    let doc_opt = vm.dom.as_ref().map(|d| d.doc_obj);
    def_host_fn(
        vm,
        vm.element_proto,
        "requestFullscreen",
        doc_opt.into_iter().collect(),
        Rc::new(move |vm, this, _args| {
            let promise = new_pending_promise(vm);
            if let Some(oid) = this.as_obj()
                && let Some(velo_js::heap::ObjectPayload::DomNode(nid)) =
                    vm.heap.get(oid).map(|o| &o.payload)
            {
                let nid = *nid;
                {
                    let mut st = h.borrow_mut();
                    st.fullscreen_node = Some(nid);
                    st.fullscreen_changes.push(true);
                }
                if let Some(doc_obj) = doc_opt {
                    set_prop_val(vm, doc_obj, "fullscreenElement", this);
                    let ev = vm.heap.alloc_plain(Some(vm.object_proto));
                    set_prop_str(vm, ev, "type", "fullscreenchange");
                    let _ = fire_target_event(vm, doc_obj, "fullscreenchange", JsVal::from_obj(ev));
                }
                let _ = dom_bridge::dispatch_dom_event_by_name(vm, nid, "fullscreenchange");
            }
            resolve_promise(vm, promise, JsVal::UNDEFINED);
            Ok(JsVal::from_obj(promise))
        }),
    );
}
