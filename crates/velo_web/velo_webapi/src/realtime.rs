//! Realtime & Parallelism Web APIs:
//! - `WebSocket` (RFC 6455 text/binary/close over `velo_net::ws`)
//! - `EventSource` (WHATWG SSE over `velo_net::sse`)
//! - Dedicated `Worker` (isolated OS thread + `velo_js::JsRuntime` + Transferable `ArrayBuffer`)
//! - `MessageChannel` / `MessagePort` and origin-scoped `BroadcastChannel`

#![allow(clippy::unnecessary_wraps)]

use crate::crypto::install_crypto;
use crate::helpers::{
    attach_event_target_methods, bytes_to_arraybuffer, def_global_host_ctor, def_host_fn,
    def_native, detach_array_buffer, extract_bytes, fire_target_event, get_prop_val, js_to_json,
    json_to_js, set_prop_str, set_prop_val,
};
use crate::streams_fetch::install_worker_basics;
use base64::Engine as _;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::Duration;
use velo_js::heap::ObjectPayload;
use velo_js::{JsRuntime, JsVal, ObjId, ValKind, Vm, VmError};
use velo_net::{
    HttpClient, HttpRequest, ParsedUrl, SseClient, SseEvent, WebSocketClient, WsMessage,
};

// ---------------------------------------------------------------------------
// Wire messages for WebSocket, SSE, and Worker threads
// ---------------------------------------------------------------------------

enum WsCmd {
    Text(String),
    Binary(Vec<u8>),
    Close(Option<u16>, String),
}

enum WsHostEvent {
    Open,
    Text(String),
    Binary(Vec<u8>),
    Close(u16, String),
    Error(String),
}

enum SseHostEvent {
    Open,
    Event(SseEvent),
    Error(String),
    Closed,
}

#[derive(Debug)]
struct TransferEnvelope {
    json: serde_json::Value,
    buffers: Vec<Vec<u8>>,
}

enum ToWorker {
    Message(TransferEnvelope),
    Terminate,
}

enum FromWorker {
    Message(TransferEnvelope),
    Error(String),
    Closed,
}

struct ActiveSocket {
    ws_id: ObjId,
    cmd_tx: tokio::sync::mpsc::UnboundedSender<WsCmd>,
    ev_rx: Receiver<WsHostEvent>,
    closed: bool,
}

struct ActiveSse {
    es_id: ObjId,
    origin: String,
    abort_handle: tokio::task::AbortHandle,
    ev_rx: Receiver<SseHostEvent>,
    closed: bool,
}

struct ActiveWorker {
    worker_id: ObjId,
    to_worker: Sender<ToWorker>,
    from_worker: Receiver<FromWorker>,
    terminated: bool,
}

/// Manages active `WebSocket`, `EventSource`, Dedicated `Worker`, and `BroadcastChannel` instances.
pub struct RealtimeHub {
    rt: Arc<tokio::runtime::Runtime>,
    net: Arc<HttpClient>,
    base_url: Rc<RefCell<String>>,
    origin: String,
    sockets: Vec<ActiveSocket>,
    event_sources: Vec<ActiveSse>,
    workers: Vec<ActiveWorker>,
    broadcast_channels: Vec<(String, ObjId)>,
}

impl RealtimeHub {
    #[must_use]
    pub fn new(
        rt: Arc<tokio::runtime::Runtime>,
        net: Arc<HttpClient>,
        base_url: Rc<RefCell<String>>,
        origin: String,
    ) -> Self {
        Self {
            rt,
            net,
            base_url,
            origin,
            sockets: Vec::new(),
            event_sources: Vec::new(),
            workers: Vec::new(),
            broadcast_channels: Vec::new(),
        }
    }

    pub fn collect_roots(&self, roots: &mut Vec<ObjId>) {
        for s in &self.sockets {
            if !s.closed {
                roots.push(s.ws_id);
            }
        }
        for e in &self.event_sources {
            if !e.closed {
                roots.push(e.es_id);
            }
        }
        for w in &self.workers {
            if !w.terminated {
                roots.push(w.worker_id);
            }
        }
        for (_, ch_id) in &self.broadcast_channels {
            roots.push(*ch_id);
        }
    }

    #[must_use]
    pub fn has_active(&self) -> bool {
        self.sockets.iter().any(|s| !s.closed)
            || self.event_sources.iter().any(|e| !e.closed)
            || self.workers.iter().any(|w| !w.terminated)
    }

    /// Drains all queued events from background WebSockets, EventSources, and Workers
    /// and dispatches them onto `vm` after releasing the `RefCell` borrow.
    pub fn pump(hub_rc: &Rc<RefCell<Self>>, vm: &mut Vm) -> Result<usize, VmError> {
        let mut ws_events: Vec<(ObjId, WsHostEvent)> = Vec::new();
        let mut sse_events: Vec<(ObjId, String, SseHostEvent)> = Vec::new();
        let mut worker_events: Vec<(ObjId, FromWorker)> = Vec::new();

        {
            let mut this = hub_rc.borrow_mut();

            for sock in &mut this.sockets {
                if sock.closed {
                    continue;
                }
                loop {
                    match sock.ev_rx.try_recv() {
                        Ok(ev) => {
                            let is_end =
                                matches!(ev, WsHostEvent::Close(..) | WsHostEvent::Error(..));
                            ws_events.push((sock.ws_id, ev));
                            if is_end {
                                sock.closed = true;
                                break;
                            }
                        }
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            sock.closed = true;
                            break;
                        }
                    }
                }
            }
            this.sockets.retain(|s| !s.closed);

            for es in &mut this.event_sources {
                if es.closed {
                    continue;
                }
                loop {
                    match es.ev_rx.try_recv() {
                        Ok(ev) => {
                            let is_end =
                                matches!(ev, SseHostEvent::Error(..) | SseHostEvent::Closed);
                            sse_events.push((es.es_id, es.origin.clone(), ev));
                            if is_end {
                                es.closed = true;
                                break;
                            }
                        }
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            es.closed = true;
                            break;
                        }
                    }
                }
            }
            this.event_sources.retain(|e| !e.closed);

            for w in &mut this.workers {
                if w.terminated {
                    continue;
                }
                loop {
                    match w.from_worker.try_recv() {
                        Ok(ev) => {
                            let is_end = matches!(ev, FromWorker::Closed);
                            worker_events.push((w.worker_id, ev));
                            if is_end {
                                w.terminated = true;
                                break;
                            }
                        }
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            w.terminated = true;
                            break;
                        }
                    }
                }
            }
            this.workers.retain(|w| !w.terminated);
        }

        let mut dispatched = 0usize;
        for (ws_id, ev) in ws_events {
            dispatched += 1;
            match ev {
                WsHostEvent::Open => {
                    set_prop_val(vm, ws_id, "readyState", JsVal::from_i32(1));
                    let js_ev = vm.heap.alloc_plain(Some(vm.object_proto));
                    set_prop_str(vm, js_ev, "type", "open");
                    fire_target_event(vm, ws_id, "open", JsVal::from_obj(js_ev))?;
                }
                WsHostEvent::Text(text) => {
                    let js_ev = vm.heap.alloc_plain(Some(vm.object_proto));
                    set_prop_str(vm, js_ev, "type", "message");
                    set_prop_str(vm, js_ev, "data", &text);
                    fire_target_event(vm, ws_id, "message", JsVal::from_obj(js_ev))?;
                }
                WsHostEvent::Binary(bytes) => {
                    let ab = bytes_to_arraybuffer(vm, bytes);
                    let js_ev = vm.heap.alloc_plain(Some(vm.object_proto));
                    set_prop_str(vm, js_ev, "type", "message");
                    set_prop_val(vm, js_ev, "data", ab);
                    fire_target_event(vm, ws_id, "message", JsVal::from_obj(js_ev))?;
                }
                WsHostEvent::Close(code, reason) => {
                    set_prop_val(vm, ws_id, "readyState", JsVal::from_i32(3));
                    let js_ev = vm.heap.alloc_plain(Some(vm.object_proto));
                    set_prop_str(vm, js_ev, "type", "close");
                    set_prop_val(vm, js_ev, "code", JsVal::from_i32(i32::from(code)));
                    set_prop_str(vm, js_ev, "reason", &reason);
                    set_prop_val(vm, js_ev, "wasClean", JsVal::from_bool(code == 1000));
                    fire_target_event(vm, ws_id, "close", JsVal::from_obj(js_ev))?;
                }
                WsHostEvent::Error(msg) => {
                    set_prop_val(vm, ws_id, "readyState", JsVal::from_i32(3));
                    let js_ev = vm.heap.alloc_plain(Some(vm.object_proto));
                    set_prop_str(vm, js_ev, "type", "error");
                    set_prop_str(vm, js_ev, "message", &msg);
                    fire_target_event(vm, ws_id, "error", JsVal::from_obj(js_ev))?;
                }
            }
        }

        for (es_id, origin, ev) in sse_events {
            dispatched += 1;
            match ev {
                SseHostEvent::Open => {
                    set_prop_val(vm, es_id, "readyState", JsVal::from_i32(1));
                    let js_ev = vm.heap.alloc_plain(Some(vm.object_proto));
                    set_prop_str(vm, js_ev, "type", "open");
                    fire_target_event(vm, es_id, "open", JsVal::from_obj(js_ev))?;
                }
                SseHostEvent::Event(sev) => {
                    let ev_type = if sev.event_type.is_empty() {
                        "message"
                    } else {
                        sev.event_type.as_str()
                    };
                    let js_ev = vm.heap.alloc_plain(Some(vm.object_proto));
                    set_prop_str(vm, js_ev, "type", ev_type);
                    set_prop_str(vm, js_ev, "data", &sev.data);
                    set_prop_str(vm, js_ev, "lastEventId", &sev.id);
                    set_prop_str(vm, js_ev, "origin", &origin);
                    fire_target_event(vm, es_id, ev_type, JsVal::from_obj(js_ev))?;
                }
                SseHostEvent::Error(msg) => {
                    set_prop_val(vm, es_id, "readyState", JsVal::from_i32(2));
                    let js_ev = vm.heap.alloc_plain(Some(vm.object_proto));
                    set_prop_str(vm, js_ev, "type", "error");
                    set_prop_str(vm, js_ev, "message", &msg);
                    fire_target_event(vm, es_id, "error", JsVal::from_obj(js_ev))?;
                }
                SseHostEvent::Closed => {
                    set_prop_val(vm, es_id, "readyState", JsVal::from_i32(2));
                }
            }
        }

        for (wid, ev) in worker_events {
            dispatched += 1;
            match ev {
                FromWorker::Message(mut env) => {
                    let data = deserialize_with_transfers(vm, &env.json, &mut env.buffers);
                    let js_ev = vm.heap.alloc_plain(Some(vm.object_proto));
                    set_prop_str(vm, js_ev, "type", "message");
                    set_prop_val(vm, js_ev, "data", data);
                    fire_target_event(vm, wid, "message", JsVal::from_obj(js_ev))?;
                }
                FromWorker::Error(msg) => {
                    let js_ev = vm.heap.alloc_plain(Some(vm.object_proto));
                    set_prop_str(vm, js_ev, "type", "error");
                    set_prop_str(vm, js_ev, "message", &msg);
                    fire_target_event(vm, wid, "error", JsVal::from_obj(js_ev))?;
                }
                FromWorker::Closed => {}
            }
        }

        Ok(dispatched)
    }
}

impl Drop for RealtimeHub {
    fn drop(&mut self) {
        for es in &self.event_sources {
            es.abort_handle.abort();
        }
        for w in &self.workers {
            let _ = w.to_worker.send(ToWorker::Terminate);
        }
    }
}

/// Installs `WebSocket`, `EventSource`, `Worker`, `MessageChannel`, and `BroadcastChannel`.
pub fn install_realtime_and_workers(
    vm: &mut Vm,
    rt: Arc<tokio::runtime::Runtime>,
    net: Arc<HttpClient>,
    base_url: Rc<RefCell<String>>,
    origin: String,
) -> Rc<RefCell<RealtimeHub>> {
    let hub = Rc::new(RefCell::new(RealtimeHub::new(rt, net, base_url, origin)));
    let hub_gc = Rc::clone(&hub);
    vm.host_root_hooks.push(Rc::new(move |roots| {
        hub_gc.borrow().collect_roots(roots);
    }));

    install_websocket(vm, &hub);
    install_event_source(vm, &hub);
    install_worker(vm, &hub);
    install_message_channel(vm);
    install_broadcast_channel(vm, &hub);

    hub
}

// ---------------------------------------------------------------------------
// Transferable ArrayBuffer serialization helpers
// ---------------------------------------------------------------------------

fn collect_transfer_ids(vm: &Vm, transfer_arg: Option<JsVal>) -> Vec<ObjId> {
    let Some(arr_id) = transfer_arg.and_then(JsVal::as_obj) else {
        return Vec::new();
    };
    let Some(ObjectPayload::Array(elems)) = vm.heap.get(arr_id).map(|o| &o.payload) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for &e in elems {
        if let Some(oid) = e.as_obj()
            && matches!(
                vm.heap.get(oid).map(|o| &o.payload),
                Some(ObjectPayload::ArrayBuffer(_))
            )
            && !out.contains(&oid)
        {
            out.push(oid);
        }
    }
    out
}

fn js_to_transfer_json(
    vm: &Vm,
    val: JsVal,
    transfer_index: &HashMap<ObjId, usize>,
    visited: &mut Vec<ObjId>,
) -> Result<serde_json::Value, VmError> {
    match val.kind() {
        ValKind::Obj(oid) => {
            if let Some(&idx) = transfer_index.get(&oid) {
                let mut m = serde_json::Map::new();
                m.insert(
                    String::from("__velo_xfer"),
                    serde_json::Value::Number(serde_json::Number::from(idx)),
                );
                return Ok(serde_json::Value::Object(m));
            }
            if visited.contains(&oid) {
                return Err(VmError::TypeError(String::from(
                    "cyclic object in postMessage",
                )));
            }
            visited.push(oid);
            let res = match vm.heap.get(oid).map(|o| &o.payload) {
                Some(ObjectPayload::Array(elems)) => {
                    let mut out = Vec::with_capacity(elems.len());
                    for &e in elems {
                        out.push(js_to_transfer_json(vm, e, transfer_index, visited)?);
                    }
                    Ok(serde_json::Value::Array(out))
                }
                Some(ObjectPayload::ArrayBuffer(bytes)) => {
                    let mut m = serde_json::Map::new();
                    m.insert(
                        String::from("__velo_ab"),
                        serde_json::Value::Array(
                            bytes
                                .iter()
                                .map(|&b| serde_json::Value::Number(serde_json::Number::from(b)))
                                .collect(),
                        ),
                    );
                    Ok(serde_json::Value::Object(m))
                }
                Some(ObjectPayload::TypedArray {
                    kind,
                    buffer,
                    byte_offset,
                    length,
                }) => {
                    let buf_val =
                        js_to_transfer_json(vm, JsVal::from_obj(*buffer), transfer_index, visited)?;
                    let mut m = serde_json::Map::new();
                    m.insert(String::from("__velo_ta_buf"), buf_val);
                    m.insert(
                        String::from("__velo_ta_kind"),
                        serde_json::Value::String(format!("{kind:?}")),
                    );
                    m.insert(
                        String::from("__velo_ta_off"),
                        serde_json::Value::Number(serde_json::Number::from(*byte_offset)),
                    );
                    m.insert(
                        String::from("__velo_ta_len"),
                        serde_json::Value::Number(serde_json::Number::from(*length)),
                    );
                    Ok(serde_json::Value::Object(m))
                }
                _ => {
                    let mut m = serde_json::Map::new();
                    for (k, v) in vm.own_key_value_pairs(oid) {
                        if !v.is_undefined() {
                            m.insert(
                                vm.heap.strings.get(k).to_owned(),
                                js_to_transfer_json(vm, v, transfer_index, visited)?,
                            );
                        }
                    }
                    Ok(serde_json::Value::Object(m))
                }
            };
            let _ = visited.pop();
            res
        }
        _ => js_to_json(vm, val),
    }
}

fn serialize_with_transfers(
    vm: &mut Vm,
    data: JsVal,
    transfer_arg: Option<JsVal>,
) -> Result<TransferEnvelope, VmError> {
    let xfer_ids = collect_transfer_ids(vm, transfer_arg);
    let mut xfer_map = HashMap::new();
    for (idx, &oid) in xfer_ids.iter().enumerate() {
        xfer_map.insert(oid, idx);
    }
    let mut visited = Vec::new();
    let json = js_to_transfer_json(vm, data, &xfer_map, &mut visited)?;
    let mut buffers = Vec::with_capacity(xfer_ids.len());
    for oid in xfer_ids {
        let bytes = detach_array_buffer(vm, oid).unwrap_or_default();
        buffers.push(bytes);
    }
    Ok(TransferEnvelope { json, buffers })
}

fn deserialize_with_transfers(
    vm: &mut Vm,
    val: &serde_json::Value,
    buffers: &mut [Vec<u8>],
) -> JsVal {
    match val {
        serde_json::Value::Object(map) => {
            if map.len() == 1
                && let Some(idx) = map.get("__velo_xfer").and_then(serde_json::Value::as_u64)
            {
                let bytes = buffers
                    .get_mut(idx as usize)
                    .map(std::mem::take)
                    .unwrap_or_default();
                return bytes_to_arraybuffer(vm, bytes);
            }
            if map.contains_key("__velo_ta_buf")
                && let Some(buf_v) = map.get("__velo_ta_buf")
                && let Some(buf_id) = deserialize_with_transfers(vm, buf_v, buffers).as_obj()
            {
                let kind = match map
                    .get("__velo_ta_kind")
                    .and_then(serde_json::Value::as_str)
                {
                    Some("Int32") => velo_js::TypedArrayKind::Int32,
                    Some("Float64") => velo_js::TypedArrayKind::Float64,
                    _ => velo_js::TypedArrayKind::Uint8,
                };
                let off = map
                    .get("__velo_ta_off")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0) as usize;
                let len = map
                    .get("__velo_ta_len")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0) as usize;
                let ta = vm.heap.alloc(
                    Some(vm.typedarray_proto),
                    ObjectPayload::TypedArray {
                        kind,
                        buffer: buf_id,
                        byte_offset: off,
                        length: len,
                    },
                );
                return JsVal::from_obj(ta);
            }
            if map.len() == 1 && map.contains_key("__velo_ab") {
                return json_to_js(vm, val);
            }
            let obj = vm.heap.alloc_plain(Some(vm.object_proto));
            for (k, v) in map {
                let kid = vm.heap.strings.intern(k);
                let jv = deserialize_with_transfers(vm, v, buffers);
                vm.heap.set_prop_ic(obj, kid, jv, None);
            }
            JsVal::from_obj(obj)
        }
        serde_json::Value::Array(items) => {
            let elems: Vec<JsVal> = items
                .iter()
                .map(|i| deserialize_with_transfers(vm, i, buffers))
                .collect();
            JsVal::from_obj(vm.heap.alloc_array(Some(vm.array_proto), elems))
        }
        _ => json_to_js(vm, val),
    }
}

// ---------------------------------------------------------------------------
// WebSocket
// ---------------------------------------------------------------------------

fn install_websocket(vm: &mut Vm, hub: &Rc<RefCell<RealtimeHub>>) {
    let ws_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    attach_event_target_methods(vm, ws_proto);

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        ws_proto,
        "send",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(ws_id) = this.as_obj() else {
                return Ok(JsVal::UNDEFINED);
            };
            let arg = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            let cmd = if let Some(sid) = arg.as_str() {
                WsCmd::Text(vm.heap.strings.get(sid).to_owned())
            } else {
                WsCmd::Binary(extract_bytes(vm, arg)?)
            };
            if let Some(sock) = h.borrow().sockets.iter().find(|s| s.ws_id == ws_id) {
                let _ = sock.cmd_tx.send(cmd);
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        ws_proto,
        "close",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(ws_id) = this.as_obj() else {
                return Ok(JsVal::UNDEFINED);
            };
            let code = args
                .first()
                .copied()
                .filter(|v| !v.is_undefined())
                .map(|v| vm.to_number(v) as u16)
                .or(Some(1000));
            let reason = args
                .get(1)
                .copied()
                .filter(|v| !v.is_undefined())
                .map_or_else(String::new, |v| vm.to_string(v));
            set_prop_val(vm, ws_id, "readyState", JsVal::from_i32(2));
            if let Some(sock) = h.borrow().sockets.iter().find(|s| s.ws_id == ws_id) {
                let _ = sock.cmd_tx.send(WsCmd::Close(code, reason));
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    let ctor = def_global_host_ctor(
        vm,
        "WebSocket",
        ws_proto,
        vec![ws_proto],
        Rc::new(move |vm, _this, args| {
            let url = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let ws_obj = vm.heap.alloc_plain(Some(ws_proto));
            set_prop_str(vm, ws_obj, "url", &url);
            set_prop_val(vm, ws_obj, "readyState", JsVal::from_i32(0));
            set_prop_str(vm, ws_obj, "binaryType", "arraybuffer");
            set_prop_str(vm, ws_obj, "protocol", "");

            let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<WsCmd>();
            let (ev_tx, ev_rx) = mpsc::channel::<WsHostEvent>();
            let url_clone = url.clone();

            h.borrow().rt.spawn(async move {
                let mut client = match WebSocketClient::connect(&url_clone).await {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = ev_tx.send(WsHostEvent::Error(e.to_string()));
                        return;
                    }
                };
                if ev_tx.send(WsHostEvent::Open).is_err() {
                    return;
                }
                loop {
                    tokio::select! {
                        maybe_cmd = cmd_rx.recv() => {
                            match maybe_cmd {
                                Some(WsCmd::Text(t)) => {
                                    if let Err(e) = client.send_text(&t).await {
                                        let _ = ev_tx.send(WsHostEvent::Error(e.to_string()));
                                        break;
                                    }
                                }
                                Some(WsCmd::Binary(b)) => {
                                    if let Err(e) = client.send_binary(&b).await {
                                        let _ = ev_tx.send(WsHostEvent::Error(e.to_string()));
                                        break;
                                    }
                                }
                                Some(WsCmd::Close(code, reason)) => {
                                    let _ = client.send_close(code, &reason).await;
                                    let _ = ev_tx.send(WsHostEvent::Close(code.unwrap_or(1000), reason));
                                    break;
                                }
                                None => {
                                    let _ = client.send_close(Some(1000), "").await;
                                    break;
                                }
                            }
                        }
                        recv_res = client.recv() => {
                            match recv_res {
                                Ok(WsMessage::Text(t)) => {
                                    let _ = ev_tx.send(WsHostEvent::Text(t));
                                }
                                Ok(WsMessage::Binary(b)) => {
                                    let _ = ev_tx.send(WsHostEvent::Binary(b));
                                }
                                Ok(WsMessage::Close(info)) => {
                                    let (c, r) = info.unwrap_or((1000, String::new()));
                                    let _ = ev_tx.send(WsHostEvent::Close(c, r));
                                    break;
                                }
                                Ok(WsMessage::Ping(_) | WsMessage::Pong(_)) => {}
                                Err(e) => {
                                    let _ = ev_tx.send(WsHostEvent::Error(e.to_string()));
                                    break;
                                }
                            }
                        }
                    }
                }
            });

            h.borrow_mut().sockets.push(ActiveSocket {
                ws_id: ws_obj,
                cmd_tx,
                ev_rx,
                closed: false,
            });
            Ok(JsVal::from_obj(ws_obj))
        }),
    );

    set_prop_val(vm, ctor, "CONNECTING", JsVal::from_i32(0));
    set_prop_val(vm, ctor, "OPEN", JsVal::from_i32(1));
    set_prop_val(vm, ctor, "CLOSING", JsVal::from_i32(2));
    set_prop_val(vm, ctor, "CLOSED", JsVal::from_i32(3));
}

// ---------------------------------------------------------------------------
// EventSource (SSE)
// ---------------------------------------------------------------------------

fn install_event_source(vm: &mut Vm, hub: &Rc<RefCell<RealtimeHub>>) {
    let es_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    attach_event_target_methods(vm, es_proto);

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        es_proto,
        "close",
        vec![],
        Rc::new(move |vm, this, _args| {
            let Some(es_id) = this.as_obj() else {
                return Ok(JsVal::UNDEFINED);
            };
            set_prop_val(vm, es_id, "readyState", JsVal::from_i32(2));
            for es in &mut h.borrow_mut().event_sources {
                if es.es_id == es_id {
                    es.abort_handle.abort();
                    es.closed = true;
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    let ctor = def_global_host_ctor(
        vm,
        "EventSource",
        es_proto,
        vec![es_proto],
        Rc::new(move |vm, _this, args| {
            let raw = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let resolved = if raw.starts_with("http://") || raw.starts_with("https://") {
                ParsedUrl::parse(&raw)
            } else {
                ParsedUrl::parse(&h.borrow().base_url.borrow()).and_then(|b| b.resolve(&raw))
            }
            .map_err(|e| VmError::TypeError(format!("Invalid EventSource URL: {e}")))?;

            let url_str = resolved.to_string();
            let origin = resolved.origin().serialize();
            let es_obj = vm.heap.alloc_plain(Some(es_proto));
            set_prop_str(vm, es_obj, "url", &url_str);
            set_prop_val(vm, es_obj, "readyState", JsVal::from_i32(0));
            set_prop_val(vm, es_obj, "withCredentials", JsVal::FALSE);

            let (ev_tx, ev_rx) = mpsc::channel::<SseHostEvent>();
            let join = h.borrow().rt.spawn(async move {
                let mut client = match SseClient::connect(&url_str, None, &[], &[]).await {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = ev_tx.send(SseHostEvent::Error(e.to_string()));
                        return;
                    }
                };
                if ev_tx.send(SseHostEvent::Open).is_err() {
                    return;
                }
                loop {
                    match client.next_event().await {
                        Ok(Some(ev)) => {
                            if ev_tx.send(SseHostEvent::Event(ev)).is_err() {
                                break;
                            }
                        }
                        Ok(None) => {
                            let _ = ev_tx.send(SseHostEvent::Closed);
                            break;
                        }
                        Err(e) => {
                            let _ = ev_tx.send(SseHostEvent::Error(e.to_string()));
                            break;
                        }
                    }
                }
            });

            h.borrow_mut().event_sources.push(ActiveSse {
                es_id: es_obj,
                origin,
                abort_handle: join.abort_handle(),
                ev_rx,
                closed: false,
            });
            Ok(JsVal::from_obj(es_obj))
        }),
    );

    set_prop_val(vm, ctor, "CONNECTING", JsVal::from_i32(0));
    set_prop_val(vm, ctor, "OPEN", JsVal::from_i32(1));
    set_prop_val(vm, ctor, "CLOSED", JsVal::from_i32(2));
}

// ---------------------------------------------------------------------------
// Dedicated Worker
// ---------------------------------------------------------------------------

fn decode_data_script(url: &str) -> Option<String> {
    let rest = url.strip_prefix("data:")?;
    let (meta, body) = rest.split_once(',')?;
    if meta.ends_with(";base64") {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(body.as_bytes())
            .ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    } else {
        Some(percent_decode_utf8(body))
    }
}

fn percent_decode_utf8(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(h) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(v) = u8::from_str_radix(h, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn run_worker_thread(
    script_spec: String,
    base_url: &str,
    net: &HttpClient,
    rt: &tokio::runtime::Runtime,
    to_worker: &Receiver<ToWorker>,
    from_worker: &Sender<FromWorker>,
) {
    let source = if let Some(inline) = decode_data_script(&script_spec) {
        inline
    } else if script_spec.starts_with("http://") || script_spec.starts_with("https://") {
        match HttpRequest::get(&script_spec).and_then(|req| rt.block_on(net.fetch(req))) {
            Ok(resp) => String::from_utf8_lossy(&resp.body).into_owned(),
            Err(e) => {
                let _ = from_worker.send(FromWorker::Error(e.to_string()));
                let _ = from_worker.send(FromWorker::Closed);
                return;
            }
        }
    } else if let Ok(base) = ParsedUrl::parse(base_url)
        && let Ok(resolved) = base.resolve(&script_spec)
        && let Ok(req) = HttpRequest::get(&resolved.to_string())
        && let Ok(resp) = rt.block_on(net.fetch(req))
    {
        String::from_utf8_lossy(&resp.body).into_owned()
    } else {
        // Fallback: treat raw JS source directly if not a URL
        script_spec
    };

    let mut js = JsRuntime::new();
    let closed = Rc::new(Cell::new(false));
    {
        let vm = js.vm_mut();
        let g = vm.global;
        set_prop_val(vm, g, "self", JsVal::from_obj(g));
        attach_event_target_methods(vm, g);
        install_crypto(vm);
        install_worker_basics(vm);

        let tx = from_worker.clone();
        def_host_fn(
            vm,
            g,
            "postMessage",
            vec![],
            Rc::new(move |vm, _this, args| {
                let data = args.first().copied().unwrap_or(JsVal::UNDEFINED);
                let env = serialize_with_transfers(vm, data, args.get(1).copied())?;
                let _ = tx.send(FromWorker::Message(env));
                Ok(JsVal::UNDEFINED)
            }),
        );

        let cl = Rc::clone(&closed);
        def_host_fn(
            vm,
            g,
            "close",
            vec![],
            Rc::new(move |_vm, _this, _args| {
                cl.set(true);
                Ok(JsVal::UNDEFINED)
            }),
        );
    }

    if let Err(e) = js.eval_script(&source) {
        let _ = from_worker.send(FromWorker::Error(e.to_string()));
        let _ = from_worker.send(FromWorker::Closed);
        return;
    }
    let _ = js.run_event_loop_until_idle(64);

    while !closed.get() {
        match to_worker.recv_timeout(Duration::from_millis(5)) {
            Ok(ToWorker::Message(mut env)) => {
                let vm = js.vm_mut();
                let data = deserialize_with_transfers(vm, &env.json, &mut env.buffers);
                let ev = vm.heap.alloc_plain(Some(vm.object_proto));
                set_prop_str(vm, ev, "type", "message");
                set_prop_val(vm, ev, "data", data);
                let global = vm.global;
                if let Err(e) = fire_target_event(vm, global, "message", JsVal::from_obj(ev)) {
                    let _ = from_worker.send(FromWorker::Error(e.to_string()));
                }
                let _ = js.run_event_loop_until_idle(64);
            }
            Ok(ToWorker::Terminate) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if js.vm().event_loop.has_pending_work() {
                    let _ = js.run_event_loop_until_idle(16);
                }
            }
        }
    }
    let _ = from_worker.send(FromWorker::Closed);
}

fn install_worker(vm: &mut Vm, hub: &Rc<RefCell<RealtimeHub>>) {
    let worker_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    attach_event_target_methods(vm, worker_proto);

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        worker_proto,
        "postMessage",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(wid) = this.as_obj() else {
                return Ok(JsVal::UNDEFINED);
            };
            let data = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            let env = serialize_with_transfers(vm, data, args.get(1).copied())?;
            if let Some(w) = h.borrow().workers.iter().find(|w| w.worker_id == wid) {
                let _ = w.to_worker.send(ToWorker::Message(env));
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        worker_proto,
        "terminate",
        vec![],
        Rc::new(move |_vm, this, _args| {
            let Some(wid) = this.as_obj() else {
                return Ok(JsVal::UNDEFINED);
            };
            for w in &mut h.borrow_mut().workers {
                if w.worker_id == wid {
                    let _ = w.to_worker.send(ToWorker::Terminate);
                    w.terminated = true;
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_global_host_ctor(
        vm,
        "Worker",
        worker_proto,
        vec![worker_proto],
        Rc::new(move |vm, _this, args| {
            let spec = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let worker_obj = vm.heap.alloc_plain(Some(worker_proto));
            let (to_tx, to_rx) = mpsc::channel::<ToWorker>();
            let (from_tx, from_rx) = mpsc::channel::<FromWorker>();
            let base = h.borrow().base_url.borrow().clone();
            let net = Arc::clone(&h.borrow().net);
            let rt = Arc::clone(&h.borrow().rt);

            let _ = std::thread::Builder::new()
                .name(String::from("velo-worker"))
                .spawn(move || {
                    run_worker_thread(spec, &base, &net, &rt, &to_rx, &from_tx);
                });

            h.borrow_mut().workers.push(ActiveWorker {
                worker_id: worker_obj,
                to_worker: to_tx,
                from_worker: from_rx,
                terminated: false,
            });
            Ok(JsVal::from_obj(worker_obj))
        }),
    );
}

// ---------------------------------------------------------------------------
// MessageChannel & MessagePort
// ---------------------------------------------------------------------------

fn wire_message_port(
    vm: &mut Vm,
    port: ObjId,
    peer: ObjId,
    closed: Rc<Cell<bool>>,
    peer_closed: Rc<Cell<bool>>,
) {
    let cl = Rc::clone(&closed);
    def_host_fn(
        vm,
        port,
        "postMessage",
        vec![peer],
        Rc::new(move |vm, _this, args| {
            if cl.get() || peer_closed.get() {
                return Ok(JsVal::UNDEFINED);
            }
            let data = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            let mut env = serialize_with_transfers(vm, data, args.get(1).copied())?;
            let received = deserialize_with_transfers(vm, &env.json, &mut env.buffers);
            let mut kept = vec![peer];
            if let Some(oid) = received.as_obj() {
                kept.push(oid);
            }
            let deliver = vm.heap.alloc_host_closure(
                Some(vm.function_proto),
                "portDeliver",
                kept,
                Rc::new(move |vm, _this, _args| {
                    let ev = vm.heap.alloc_plain(Some(vm.object_proto));
                    set_prop_str(vm, ev, "type", "message");
                    set_prop_val(vm, ev, "data", received);
                    fire_target_event(vm, peer, "message", JsVal::from_obj(ev))?;
                    Ok(JsVal::UNDEFINED)
                }),
            );
            vm.event_loop
                .enqueue_microtask(JsVal::from_obj(deliver), Vec::new());
            Ok(JsVal::UNDEFINED)
        }),
    );

    def_native(vm, port, "start", |_vm, _this, _args| Ok(JsVal::UNDEFINED));

    def_host_fn(
        vm,
        port,
        "close",
        vec![],
        Rc::new(move |_vm, _this, _args| {
            closed.set(true);
            Ok(JsVal::UNDEFINED)
        }),
    );
}

fn install_message_channel(vm: &mut Vm) {
    let port_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    attach_event_target_methods(vm, port_proto);
    let mc_proto = vm.heap.alloc_plain(Some(vm.object_proto));

    def_global_host_ctor(
        vm,
        "MessageChannel",
        mc_proto,
        vec![mc_proto, port_proto],
        Rc::new(move |vm, _this, _args| {
            let p1 = vm.heap.alloc_plain(Some(port_proto));
            let p2 = vm.heap.alloc_plain(Some(port_proto));
            let c1 = Rc::new(Cell::new(false));
            let c2 = Rc::new(Cell::new(false));
            wire_message_port(vm, p1, p2, Rc::clone(&c1), Rc::clone(&c2));
            wire_message_port(vm, p2, p1, c2, c1);
            let ch = vm.heap.alloc_plain(Some(mc_proto));
            set_prop_val(vm, ch, "port1", JsVal::from_obj(p1));
            set_prop_val(vm, ch, "port2", JsVal::from_obj(p2));
            Ok(JsVal::from_obj(ch))
        }),
    );
}

// ---------------------------------------------------------------------------
// BroadcastChannel (origin-isolated)
// ---------------------------------------------------------------------------

fn install_broadcast_channel(vm: &mut Vm, hub: &Rc<RefCell<RealtimeHub>>) {
    let bc_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    attach_event_target_methods(vm, bc_proto);

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        bc_proto,
        "postMessage",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(sender_id) = this.as_obj() else {
                return Ok(JsVal::UNDEFINED);
            };
            let name = get_prop_val(vm, sender_id, "name")
                .map(|v| vm.to_string(v))
                .unwrap_or_default();
            let origin = h.borrow().origin.clone();
            let targets: Vec<ObjId> = h
                .borrow()
                .broadcast_channels
                .iter()
                .filter(|(n, id)| n == &name && *id != sender_id)
                .map(|(_, id)| *id)
                .collect();
            let data = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            for target_id in targets {
                let mut env = serialize_with_transfers(vm, data, None)?;
                let cloned = deserialize_with_transfers(vm, &env.json, &mut env.buffers);
                let orig = origin.clone();
                let mut kept = vec![target_id];
                if let Some(oid) = cloned.as_obj() {
                    kept.push(oid);
                }
                let deliver = vm.heap.alloc_host_closure(
                    Some(vm.function_proto),
                    "bcDeliver",
                    kept,
                    Rc::new(move |vm, _this, _args| {
                        let ev = vm.heap.alloc_plain(Some(vm.object_proto));
                        set_prop_str(vm, ev, "type", "message");
                        set_prop_val(vm, ev, "data", cloned);
                        set_prop_str(vm, ev, "origin", &orig);
                        fire_target_event(vm, target_id, "message", JsVal::from_obj(ev))?;
                        Ok(JsVal::UNDEFINED)
                    }),
                );
                vm.event_loop
                    .enqueue_microtask(JsVal::from_obj(deliver), Vec::new());
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        bc_proto,
        "close",
        vec![],
        Rc::new(move |_vm, this, _args| {
            if let Some(cid) = this.as_obj() {
                h.borrow_mut()
                    .broadcast_channels
                    .retain(|(_, id)| *id != cid);
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_global_host_ctor(
        vm,
        "BroadcastChannel",
        bc_proto,
        vec![bc_proto],
        Rc::new(move |vm, _this, args| {
            let name = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let ch = vm.heap.alloc_plain(Some(bc_proto));
            set_prop_str(vm, ch, "name", &name);
            h.borrow_mut().broadcast_channels.push((name, ch));
            Ok(JsVal::from_obj(ch))
        }),
    );
}
