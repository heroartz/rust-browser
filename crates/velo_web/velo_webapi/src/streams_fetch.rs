//! Network, Streams, URL, Blob/File, Encoding, Base64, AbortController, Fetch, and XHR APIs.

#![allow(clippy::unnecessary_wraps)]

use crate::helpers::{
    attach_event_target_methods, bytes_to_arraybuffer, bytes_to_uint8array, def_global_host_ctor,
    def_host_fn, def_native, extract_bytes, fire_target_event, get_prop_str, get_prop_val,
    set_prop_str, set_prop_val, structured_clone_val,
};
use base64::Engine as _;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use velo_js::event_loop::{new_pending_promise, reject_promise, resolve_promise};
use velo_js::heap::ObjectPayload;
use velo_js::{JsVal, ObjId, Vm, VmError};
use velo_net::{HttpClient, HttpRequest, HttpResponse, ParsedUrl};

struct PendingFetch {
    promise_id: ObjId,
    rx: Receiver<Result<HttpResponse, String>>,
    abort_handle: tokio::task::AbortHandle,
    settled: Rc<Cell<bool>>,
    aborted: Rc<Cell<bool>>,
}

struct PendingXhr {
    xhr_id: ObjId,
    rx: Receiver<Result<HttpResponse, String>>,
    abort_handle: tokio::task::AbortHandle,
    aborted: Rc<Cell<bool>>,
}

/// Manages in-flight async `fetch()` and `XMLHttpRequest` operations on the Tokio runtime.
pub struct FetchHub {
    rt: Arc<tokio::runtime::Runtime>,
    net: Arc<HttpClient>,
    base_url: Rc<RefCell<String>>,
    pending_fetches: Vec<PendingFetch>,
    pending_xhrs: Vec<PendingXhr>,
    headers_store: HashMap<u32, Vec<(String, String)>>,
    next_headers_id: u32,
    xhr_headers: HashMap<ObjId, Vec<(String, String)>>,
    xhr_resp_headers: HashMap<ObjId, Vec<(String, String)>>,
    xhr_abort_handles: HashMap<ObjId, (tokio::task::AbortHandle, Rc<Cell<bool>>)>,
}

impl FetchHub {
    #[must_use]
    pub fn new(
        rt: Arc<tokio::runtime::Runtime>,
        net: Arc<HttpClient>,
        base_url: Rc<RefCell<String>>,
    ) -> Self {
        Self {
            rt,
            net,
            base_url,
            pending_fetches: Vec::new(),
            pending_xhrs: Vec::new(),
            headers_store: HashMap::new(),
            next_headers_id: 1,
            xhr_headers: HashMap::new(),
            xhr_resp_headers: HashMap::new(),
            xhr_abort_handles: HashMap::new(),
        }
    }

    pub fn collect_roots(&self, roots: &mut Vec<ObjId>) {
        for f in &self.pending_fetches {
            roots.push(f.promise_id);
        }
        for x in &self.pending_xhrs {
            roots.push(x.xhr_id);
        }
    }

    #[must_use]
    pub fn has_pending(&self) -> bool {
        !self.pending_fetches.is_empty() || !self.pending_xhrs.is_empty()
    }

    fn alloc_headers(&mut self, initial: Vec<(String, String)>) -> u32 {
        let id = self.next_headers_id;
        self.next_headers_id = self.next_headers_id.wrapping_add(1).max(1);
        self.headers_store.insert(id, initial);
        id
    }

    /// Polls completed background HTTP tasks and resolves/rejects their JS Promises/XHRs.
    /// Drops the `RefCell` borrow before invoking JS callbacks so re-entrant calls work safely.
    pub fn pump(hub_rc: &Rc<RefCell<Self>>, vm: &mut Vm) -> Result<usize, VmError> {
        enum FetchOutcome {
            Aborted(ObjId),
            Ok(ObjId, HttpResponse),
            Err(ObjId, String),
        }
        enum XhrOutcome {
            Ok(ObjId, HttpResponse),
            Err(ObjId),
        }

        let mut fetch_outcomes = Vec::new();
        let mut xhr_outcomes = Vec::new();

        {
            let mut this = hub_rc.borrow_mut();

            let mut remaining_fetches = Vec::with_capacity(this.pending_fetches.len());
            let fetches = std::mem::take(&mut this.pending_fetches);
            for pf in fetches {
                if pf.settled.get() {
                    pf.abort_handle.abort();
                    continue;
                }
                if pf.aborted.get() {
                    pf.abort_handle.abort();
                    pf.settled.set(true);
                    fetch_outcomes.push(FetchOutcome::Aborted(pf.promise_id));
                    continue;
                }
                match pf.rx.try_recv() {
                    Ok(Ok(resp)) => {
                        pf.settled.set(true);
                        fetch_outcomes.push(FetchOutcome::Ok(pf.promise_id, resp));
                    }
                    Ok(Err(msg)) => {
                        pf.settled.set(true);
                        fetch_outcomes.push(FetchOutcome::Err(pf.promise_id, msg));
                    }
                    Err(TryRecvError::Disconnected) => {
                        pf.settled.set(true);
                        fetch_outcomes.push(FetchOutcome::Aborted(pf.promise_id));
                    }
                    Err(TryRecvError::Empty) => remaining_fetches.push(pf),
                }
            }
            this.pending_fetches = remaining_fetches;

            let mut remaining_xhrs = Vec::with_capacity(this.pending_xhrs.len());
            let xhrs = std::mem::take(&mut this.pending_xhrs);
            for px in xhrs {
                if px.aborted.get() {
                    px.abort_handle.abort();
                    this.xhr_abort_handles.remove(&px.xhr_id);
                    continue;
                }
                match px.rx.try_recv() {
                    Ok(Ok(resp)) => {
                        this.xhr_abort_handles.remove(&px.xhr_id);
                        this.xhr_resp_headers
                            .insert(px.xhr_id, resp.headers.clone());
                        xhr_outcomes.push(XhrOutcome::Ok(px.xhr_id, resp));
                    }
                    Ok(Err(_)) | Err(TryRecvError::Disconnected) => {
                        this.xhr_abort_handles.remove(&px.xhr_id);
                        xhr_outcomes.push(XhrOutcome::Err(px.xhr_id));
                    }
                    Err(TryRecvError::Empty) => remaining_xhrs.push(px),
                }
            }
            this.pending_xhrs = remaining_xhrs;
        }

        let mut completed = 0usize;
        for outcome in fetch_outcomes {
            completed += 1;
            match outcome {
                FetchOutcome::Aborted(pid) => {
                    let err = make_abort_error(vm, JsVal::UNDEFINED);
                    reject_promise(vm, pid, err);
                }
                FetchOutcome::Ok(pid, resp) => {
                    let resp_obj = build_response_object(vm, resp, hub_rc);
                    resolve_promise(vm, pid, JsVal::from_obj(resp_obj));
                }
                FetchOutcome::Err(pid, msg) => {
                    let err_obj = vm.vm_error_to_js_val(&VmError::TypeError(msg));
                    reject_promise(vm, pid, err_obj);
                }
            }
        }

        for outcome in xhr_outcomes {
            completed += 1;
            match outcome {
                XhrOutcome::Ok(xid, resp) => {
                    let body_text = String::from_utf8_lossy(&resp.body).into_owned();
                    let status = i32::from(resp.status);
                    let status_text = status_reason(resp.status);
                    set_prop_val(vm, xid, "status", JsVal::from_i32(status));
                    set_prop_str(vm, xid, "statusText", status_text);
                    set_prop_str(vm, xid, "responseText", &body_text);
                    set_prop_str(vm, xid, "response", &body_text);
                    set_prop_val(vm, xid, "readyState", JsVal::from_i32(4));
                    let ev = make_simple_event(vm, "readystatechange");
                    fire_target_event(vm, xid, "readystatechange", ev)?;
                    let load_ev = make_simple_event(vm, "load");
                    fire_target_event(vm, xid, "load", load_ev)?;
                }
                XhrOutcome::Err(xid) => {
                    set_prop_val(vm, xid, "readyState", JsVal::from_i32(4));
                    set_prop_val(vm, xid, "status", JsVal::from_i32(0));
                    let ev = make_simple_event(vm, "readystatechange");
                    fire_target_event(vm, xid, "readystatechange", ev)?;
                    let err_ev = make_simple_event(vm, "error");
                    fire_target_event(vm, xid, "error", err_ev)?;
                }
            }
        }

        Ok(completed)
    }
}

/// Installs `atob`, `btoa`, `TextEncoder`, `TextDecoder`, `structuredClone`, `URL`,
/// `URLSearchParams`, `Blob`, `File`, `AbortController`, `AbortSignal`, `Headers`,
/// `ReadableStream`, `WritableStream`, `TransformStream`, `Request`, `Response`,
/// `fetch`, and `XMLHttpRequest`.
pub fn install_streams_and_fetch(
    vm: &mut Vm,
    rt: Arc<tokio::runtime::Runtime>,
    net: Arc<HttpClient>,
    base_url: Rc<RefCell<String>>,
) -> Rc<RefCell<FetchHub>> {
    let hub = Rc::new(RefCell::new(FetchHub::new(rt, net, base_url)));
    let hub_gc = Rc::clone(&hub);
    vm.host_root_hooks.push(Rc::new(move |roots| {
        hub_gc.borrow().collect_roots(roots);
    }));

    install_base64_and_clone(vm);
    install_text_codecs(vm);
    install_url_and_search_params(vm);
    install_blob_and_file(vm);
    install_abort_controller(vm);
    install_streams(vm);
    install_headers_request_response_fetch(vm, &hub);
    install_xhr(vm, &hub);

    hub
}

/// Installs worker-safe subset (`atob`, `btoa`, `structuredClone`, `TextEncoder`/`Decoder`, `URL`, `URLSearchParams`, `Blob`).
pub fn install_worker_basics(vm: &mut Vm) {
    install_base64_and_clone(vm);
    install_text_codecs(vm);
    install_url_and_search_params(vm);
    install_blob_and_file(vm);
}

// ---------------------------------------------------------------------------
// Base64 & structuredClone
// ---------------------------------------------------------------------------

fn install_base64_and_clone(vm: &mut Vm) {
    def_native(vm, vm.global, "btoa", |vm, _this, args| {
        let s = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
        let mut latin1 = Vec::with_capacity(s.len());
        for ch in s.chars() {
            let code = ch as u32;
            if code > 0xFF {
                return Err(VmError::TypeError(String::from(
                    "InvalidCharacterError: btoa input contains character outside Latin1 range",
                )));
            }
            latin1.push(code as u8);
        }
        let encoded = base64::engine::general_purpose::STANDARD.encode(&latin1);
        Ok(JsVal::from_str(vm.heap.strings.intern(&encoded)))
    });

    def_native(vm, vm.global, "atob", |vm, _this, args| {
        let s = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
        let cleaned: String = s.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(cleaned.as_bytes())
            .map_err(|_| {
                VmError::TypeError(String::from(
                    "InvalidCharacterError: atob input is not valid base64",
                ))
            })?;
        let out: String = bytes.into_iter().map(char::from).collect();
        Ok(JsVal::from_str(vm.heap.strings.intern(&out)))
    });

    def_native(vm, vm.global, "structuredClone", |vm, _this, args| {
        let val = args.first().copied().unwrap_or(JsVal::UNDEFINED);
        structured_clone_val(vm, val)
    });
}

// ---------------------------------------------------------------------------
// TextEncoder & TextDecoder
// ---------------------------------------------------------------------------

fn install_text_codecs(vm: &mut Vm) {
    let enc_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    set_prop_str(vm, enc_proto, "encoding", "utf-8");
    def_native(vm, enc_proto, "encode", |vm, _this, args| {
        let s = match args.first().copied() {
            None => String::new(),
            Some(v) if v.is_undefined() => String::new(),
            Some(v) => vm.to_string(v),
        };
        Ok(bytes_to_uint8array(vm, s.into_bytes()))
    });
    def_global_host_ctor(
        vm,
        "TextEncoder",
        enc_proto,
        vec![enc_proto],
        Rc::new(move |vm, _this, _args| {
            let obj = vm.heap.alloc_plain(Some(enc_proto));
            set_prop_str(vm, obj, "encoding", "utf-8");
            Ok(JsVal::from_obj(obj))
        }),
    );

    let dec_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    set_prop_str(vm, dec_proto, "encoding", "utf-8");
    def_native(vm, dec_proto, "decode", |vm, _this, args| {
        let Some(arg) = args.first().copied() else {
            return Ok(JsVal::from_str(vm.heap.strings.intern("")));
        };
        if arg.is_undefined() {
            return Ok(JsVal::from_str(vm.heap.strings.intern("")));
        }
        let bytes = extract_bytes(vm, arg)?;
        let s = String::from_utf8_lossy(&bytes).into_owned();
        Ok(JsVal::from_str(vm.heap.strings.intern(&s)))
    });
    def_global_host_ctor(
        vm,
        "TextDecoder",
        dec_proto,
        vec![dec_proto],
        Rc::new(move |vm, _this, args| {
            let enc = args
                .first()
                .copied()
                .filter(|v| !v.is_undefined())
                .map_or_else(|| String::from("utf-8"), |v| vm.to_string(v));
            let obj = vm.heap.alloc_plain(Some(dec_proto));
            set_prop_str(vm, obj, "encoding", &enc.to_ascii_lowercase());
            Ok(JsVal::from_obj(obj))
        }),
    );
}

// ---------------------------------------------------------------------------
// URL & URLSearchParams
// ---------------------------------------------------------------------------

fn percent_decode_form(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
                    && let Ok(v) = u8::from_str_radix(hex, 16)
                {
                    out.push(v);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn percent_encode_form(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            other => {
                let _ = std::fmt::Write::write_fmt(&mut out, format_args!("%{other:02X}"));
            }
        }
    }
    out
}

fn parse_query_pairs(raw: &str) -> Vec<(String, String)> {
    let stripped = raw.strip_prefix('?').unwrap_or(raw);
    if stripped.is_empty() {
        return Vec::new();
    }
    let mut pairs = Vec::new();
    for seg in stripped.split('&') {
        if seg.is_empty() {
            continue;
        }
        let (k, v) = seg.split_once('=').unwrap_or((seg, ""));
        pairs.push((percent_decode_form(k), percent_decode_form(v)));
    }
    pairs
}

fn serialize_query_pairs(pairs: &[(String, String)]) -> String {
    let mut out = String::new();
    for (idx, (k, v)) in pairs.iter().enumerate() {
        if idx > 0 {
            out.push('&');
        }
        out.push_str(&percent_encode_form(k));
        out.push('=');
        out.push_str(&percent_encode_form(v));
    }
    out
}

fn build_search_params_object(vm: &mut Vm, proto: ObjId, initial: Vec<(String, String)>) -> ObjId {
    let pairs = Rc::new(RefCell::new(initial));
    let obj = vm.heap.alloc_plain(Some(proto));
    set_prop_val(
        vm,
        obj,
        "size",
        JsVal::from_i32(pairs.borrow().len() as i32),
    );

    let p = Rc::clone(&pairs);
    def_host_fn(
        vm,
        obj,
        "get",
        vec![],
        Rc::new(move |vm, _this, args| {
            let key = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let res = p
                .borrow()
                .iter()
                .find(|(k, _)| k == &key)
                .map(|(_, v)| v.clone());
            Ok(res.map_or(JsVal::NULL, |v| JsVal::from_str(vm.heap.strings.intern(&v))))
        }),
    );

    let p = Rc::clone(&pairs);
    def_host_fn(
        vm,
        obj,
        "getAll",
        vec![],
        Rc::new(move |vm, _this, args| {
            let key = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let elems: Vec<JsVal> = p
                .borrow()
                .iter()
                .filter(|(k, _)| k == &key)
                .map(|(_, v)| JsVal::from_str(vm.heap.strings.intern(v)))
                .collect();
            Ok(JsVal::from_obj(
                vm.heap.alloc_array(Some(vm.array_proto), elems),
            ))
        }),
    );

    let p = Rc::clone(&pairs);
    def_host_fn(
        vm,
        obj,
        "has",
        vec![],
        Rc::new(move |vm, _this, args| {
            let key = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let val_filter = args
                .get(1)
                .copied()
                .filter(|v| !v.is_undefined())
                .map(|v| vm.to_string(v));
            let found = p
                .borrow()
                .iter()
                .any(|(k, v)| k == &key && val_filter.as_ref().is_none_or(|vf| vf == v));
            Ok(JsVal::from_bool(found))
        }),
    );

    let p = Rc::clone(&pairs);
    def_host_fn(
        vm,
        obj,
        "append",
        vec![obj],
        Rc::new(move |vm, _this, args| {
            let k = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let v = vm.to_string(args.get(1).copied().unwrap_or(JsVal::UNDEFINED));
            p.borrow_mut().push((k, v));
            set_prop_val(vm, obj, "size", JsVal::from_i32(p.borrow().len() as i32));
            Ok(JsVal::UNDEFINED)
        }),
    );

    let p = Rc::clone(&pairs);
    def_host_fn(
        vm,
        obj,
        "set",
        vec![obj],
        Rc::new(move |vm, _this, args| {
            let k = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let v = vm.to_string(args.get(1).copied().unwrap_or(JsVal::UNDEFINED));
            let mut list = p.borrow_mut();
            let mut replaced = false;
            list.retain_mut(|(ek, ev)| {
                if ek == &k {
                    if replaced {
                        false
                    } else {
                        ev.clone_from(&v);
                        replaced = true;
                        true
                    }
                } else {
                    true
                }
            });
            if !replaced {
                list.push((k, v));
            }
            let len = list.len() as i32;
            drop(list);
            set_prop_val(vm, obj, "size", JsVal::from_i32(len));
            Ok(JsVal::UNDEFINED)
        }),
    );

    let p = Rc::clone(&pairs);
    def_host_fn(
        vm,
        obj,
        "delete",
        vec![obj],
        Rc::new(move |vm, _this, args| {
            let k = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            p.borrow_mut().retain(|(ek, _)| ek != &k);
            set_prop_val(vm, obj, "size", JsVal::from_i32(p.borrow().len() as i32));
            Ok(JsVal::UNDEFINED)
        }),
    );

    let p = Rc::clone(&pairs);
    def_host_fn(
        vm,
        obj,
        "entries",
        vec![],
        Rc::new(move |vm, _this, _args| {
            let items: Vec<JsVal> = p
                .borrow()
                .iter()
                .map(|(k, v)| {
                    let ks = JsVal::from_str(vm.heap.strings.intern(k));
                    let vs = JsVal::from_str(vm.heap.strings.intern(v));
                    JsVal::from_obj(vm.heap.alloc_array(Some(vm.array_proto), vec![ks, vs]))
                })
                .collect();
            Ok(JsVal::from_obj(
                vm.heap.alloc_array(Some(vm.array_proto), items),
            ))
        }),
    );

    let p = Rc::clone(&pairs);
    def_host_fn(
        vm,
        obj,
        "toString",
        vec![],
        Rc::new(move |vm, _this, _args| {
            let s = serialize_query_pairs(&p.borrow());
            Ok(JsVal::from_str(vm.heap.strings.intern(&s)))
        }),
    );

    obj
}

fn install_url_and_search_params(vm: &mut Vm) {
    let sp_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    def_global_host_ctor(
        vm,
        "URLSearchParams",
        sp_proto,
        vec![sp_proto],
        Rc::new(move |vm, _this, args| {
            let mut pairs = Vec::new();
            if let Some(arg) = args.first().copied()
                && !arg.is_nullish()
            {
                if let Some(sid) = arg.as_str() {
                    pairs = parse_query_pairs(vm.heap.strings.get(sid));
                } else if let Some(oid) = arg.as_obj() {
                    if let Some(ObjectPayload::Array(elems)) = vm.heap.get(oid).map(|o| &o.payload)
                    {
                        let elems_clone = elems.clone();
                        for e in elems_clone {
                            if let Some(pid) = e.as_obj()
                                && let Some(ObjectPayload::Array(kv)) =
                                    vm.heap.get(pid).map(|o| &o.payload)
                                && kv.len() >= 2
                            {
                                let k = vm.to_string(kv[0]);
                                let v = vm.to_string(kv[1]);
                                pairs.push((k, v));
                            }
                        }
                    } else {
                        for (k, v) in vm.own_key_value_pairs(oid) {
                            let ks = vm.heap.strings.get(k).to_owned();
                            let vs = vm.to_string(v);
                            pairs.push((ks, vs));
                        }
                    }
                } else {
                    pairs = parse_query_pairs(&vm.to_string(arg));
                }
            }
            Ok(JsVal::from_obj(build_search_params_object(
                vm, sp_proto, pairs,
            )))
        }),
    );

    let url_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    def_native(vm, url_proto, "toString", |vm, this, _args| {
        let href = this
            .as_obj()
            .and_then(|oid| get_prop_str(vm, oid, "href"))
            .unwrap_or_default();
        Ok(JsVal::from_str(vm.heap.strings.intern(&href)))
    });

    def_global_host_ctor(
        vm,
        "URL",
        url_proto,
        vec![url_proto, sp_proto],
        Rc::new(move |vm, _this, args| {
            let raw = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let parsed = if let Some(base_val) = args.get(1).copied().filter(|v| !v.is_undefined())
            {
                let base_str = vm.to_string(base_val);
                let base = ParsedUrl::parse(&base_str)
                    .map_err(|e| VmError::TypeError(format!("Invalid base URL: {e}")))?;
                base.resolve(&raw)
                    .map_err(|e| VmError::TypeError(format!("Invalid URL: {e}")))?
            } else {
                ParsedUrl::parse(&raw)
                    .map_err(|e| VmError::TypeError(format!("Invalid URL: {e}")))?
            };

            let obj = vm.heap.alloc_plain(Some(url_proto));
            populate_url_props(vm, obj, &parsed, Some(sp_proto));
            Ok(JsVal::from_obj(obj))
        }),
    );
}

/// Populates standard WHATWG URL properties (`href`, `origin`, `protocol`, `host`,
/// `hostname`, `port`, `pathname`, `search`, `hash`, optional `searchParams`) on `target`.
pub fn populate_url_props(vm: &mut Vm, target: ObjId, parsed: &ParsedUrl, sp_proto: Option<ObjId>) {
    let href = parsed.to_string();
    let origin = parsed.origin().serialize();
    let protocol = format!("{}:", parsed.scheme.as_str());
    let is_default_port = parsed.port == parsed.scheme.default_port();
    let port = if is_default_port {
        String::new()
    } else {
        parsed.port.to_string()
    };
    let host = if is_default_port {
        parsed.host.clone()
    } else {
        format!("{}:{}", parsed.host, parsed.port)
    };
    let search = parsed
        .query
        .as_deref()
        .filter(|q| !q.is_empty())
        .map_or_else(String::new, |q| format!("?{q}"));
    let hash = parsed
        .fragment
        .as_deref()
        .filter(|f| !f.is_empty())
        .map_or_else(String::new, |f| format!("#{f}"));

    set_prop_str(vm, target, "href", &href);
    set_prop_str(vm, target, "origin", &origin);
    set_prop_str(vm, target, "protocol", &protocol);
    set_prop_str(vm, target, "host", &host);
    set_prop_str(vm, target, "hostname", &parsed.host);
    set_prop_str(vm, target, "port", &port);
    set_prop_str(vm, target, "pathname", &parsed.path);
    set_prop_str(vm, target, "search", &search);
    set_prop_str(vm, target, "hash", &hash);

    if let Some(proto) = sp_proto {
        let pairs = parsed
            .query
            .as_deref()
            .map_or_else(Vec::new, parse_query_pairs);
        let sp = build_search_params_object(vm, proto, pairs);
        set_prop_val(vm, target, "searchParams", JsVal::from_obj(sp));
    }
}

// ---------------------------------------------------------------------------
// Blob & File
// ---------------------------------------------------------------------------

fn collect_blob_bytes(vm: &mut Vm, parts_arg: Option<JsVal>) -> Result<Vec<u8>, VmError> {
    let mut out = Vec::new();
    let Some(parts_val) = parts_arg else {
        return Ok(out);
    };
    let Some(arr_id) = parts_val.as_obj() else {
        return Ok(out);
    };
    let Some(ObjectPayload::Array(elems)) = vm.heap.get(arr_id).map(|o| &o.payload) else {
        return Ok(out);
    };
    let elems_clone = elems.clone();
    for item in elems_clone {
        if let Some(sid) = item.as_str() {
            out.extend_from_slice(vm.heap.strings.get(sid).as_bytes());
        } else if let Some(oid) = item.as_obj() {
            if let Some(data_buf) = get_prop_val(vm, oid, "__blob_data") {
                out.extend_from_slice(&extract_bytes(vm, data_buf)?);
            } else if let Ok(bytes) = extract_bytes(vm, item) {
                out.extend_from_slice(&bytes);
            } else {
                out.extend_from_slice(vm.to_string(item).as_bytes());
            }
        } else {
            out.extend_from_slice(vm.to_string(item).as_bytes());
        }
    }
    Ok(out)
}

fn make_blob_object(vm: &mut Vm, blob_proto: ObjId, bytes: Vec<u8>, mime_type: &str) -> ObjId {
    let size = bytes.len() as i32;
    let ab = bytes_to_arraybuffer(vm, bytes);
    let obj = vm.heap.alloc_plain(Some(blob_proto));
    set_prop_val(vm, obj, "__blob_data", ab);
    set_prop_val(vm, obj, "size", JsVal::from_i32(size));
    set_prop_str(vm, obj, "type", &mime_type.to_ascii_lowercase());
    obj
}

fn install_blob_and_file(vm: &mut Vm) {
    let blob_proto = vm.heap.alloc_plain(Some(vm.object_proto));

    def_native(vm, blob_proto, "text", |vm, this, _args| {
        let bytes = this
            .as_obj()
            .and_then(|oid| get_prop_val(vm, oid, "__blob_data"))
            .map(|b| extract_bytes(vm, b))
            .transpose()?
            .unwrap_or_default();
        let p = new_pending_promise(vm);
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let val = JsVal::from_str(vm.heap.strings.intern(&text));
        resolve_promise(vm, p, val);
        Ok(JsVal::from_obj(p))
    });

    def_native(vm, blob_proto, "arrayBuffer", |vm, this, _args| {
        let bytes = this
            .as_obj()
            .and_then(|oid| get_prop_val(vm, oid, "__blob_data"))
            .map(|b| extract_bytes(vm, b))
            .transpose()?
            .unwrap_or_default();
        let p = new_pending_promise(vm);
        let ab = bytes_to_arraybuffer(vm, bytes);
        resolve_promise(vm, p, ab);
        Ok(JsVal::from_obj(p))
    });

    def_host_fn(
        vm,
        blob_proto,
        "slice",
        vec![blob_proto],
        Rc::new(move |vm, this, args| {
            let bytes = this
                .as_obj()
                .and_then(|oid| get_prop_val(vm, oid, "__blob_data"))
                .map(|b| extract_bytes(vm, b))
                .transpose()?
                .unwrap_or_default();
            let len = bytes.len() as i64;
            let raw_start = args
                .first()
                .copied()
                .filter(|v| !v.is_undefined())
                .map_or(0_i64, |v| vm.to_number(v) as i64);
            let raw_end = args
                .get(1)
                .copied()
                .filter(|v| !v.is_undefined())
                .map_or(len, |v| vm.to_number(v) as i64);
            let start = if raw_start < 0 {
                (len + raw_start).max(0)
            } else {
                raw_start.min(len)
            } as usize;
            let end = if raw_end < 0 {
                (len + raw_end).max(0)
            } else {
                raw_end.min(len)
            } as usize;
            let sliced = if start < end {
                bytes[start..end].to_vec()
            } else {
                Vec::new()
            };
            let mime = args
                .get(2)
                .copied()
                .filter(|v| !v.is_undefined())
                .map_or_else(String::new, |v| vm.to_string(v));
            Ok(JsVal::from_obj(make_blob_object(
                vm, blob_proto, sliced, &mime,
            )))
        }),
    );

    def_global_host_ctor(
        vm,
        "Blob",
        blob_proto,
        vec![blob_proto],
        Rc::new(move |vm, _this, args| {
            let bytes = collect_blob_bytes(vm, args.first().copied())?;
            let mime = args
                .get(1)
                .copied()
                .and_then(JsVal::as_obj)
                .and_then(|oid| get_prop_str(vm, oid, "type"))
                .unwrap_or_default();
            Ok(JsVal::from_obj(make_blob_object(
                vm, blob_proto, bytes, &mime,
            )))
        }),
    );

    let file_proto = vm.heap.alloc_plain(Some(blob_proto));
    def_global_host_ctor(
        vm,
        "File",
        file_proto,
        vec![file_proto],
        Rc::new(move |vm, _this, args| {
            let bytes = collect_blob_bytes(vm, args.first().copied())?;
            let name = vm.to_string(args.get(1).copied().unwrap_or(JsVal::UNDEFINED));
            let opts = args.get(2).copied().and_then(JsVal::as_obj);
            let mime = opts
                .and_then(|oid| get_prop_str(vm, oid, "type"))
                .unwrap_or_default();
            let last_modified = opts
                .and_then(|oid| get_prop_val(vm, oid, "lastModified"))
                .map_or_else(
                    || {
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0.0, |d| d.as_millis() as f64)
                    },
                    |v| vm.to_number(v),
                );
            let obj = make_blob_object(vm, file_proto, bytes, &mime);
            set_prop_str(vm, obj, "name", &name);
            set_prop_val(vm, obj, "lastModified", JsVal::from_f64(last_modified));
            Ok(JsVal::from_obj(obj))
        }),
    );
}

// ---------------------------------------------------------------------------
// AbortController & AbortSignal
// ---------------------------------------------------------------------------

fn make_abort_error(vm: &mut Vm, reason: JsVal) -> JsVal {
    if !reason.is_undefined() {
        return reason;
    }
    let err = vm.heap.alloc_plain(Some(vm.object_proto));
    set_prop_str(vm, err, "name", "AbortError");
    set_prop_str(vm, err, "message", "The operation was aborted.");
    JsVal::from_obj(err)
}

fn make_simple_event(vm: &mut Vm, ev_type: &str) -> JsVal {
    let ev = vm.heap.alloc_plain(Some(vm.object_proto));
    set_prop_str(vm, ev, "type", ev_type);
    JsVal::from_obj(ev)
}

fn install_abort_controller(vm: &mut Vm) {
    let signal_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    attach_event_target_methods(vm, signal_proto);
    def_native(vm, signal_proto, "throwIfAborted", |vm, this, _args| {
        if let Some(oid) = this.as_obj()
            && get_prop_val(vm, oid, "aborted").and_then(JsVal::as_bool) == Some(true)
        {
            let reason = get_prop_val(vm, oid, "reason").unwrap_or(JsVal::UNDEFINED);
            return Err(VmError::Thrown(make_abort_error(vm, reason)));
        }
        Ok(JsVal::UNDEFINED)
    });

    let signal_ctor = def_global_host_ctor(
        vm,
        "AbortSignal",
        signal_proto,
        vec![signal_proto],
        Rc::new(move |vm, _this, _args| {
            let s = vm.heap.alloc_plain(Some(signal_proto));
            set_prop_val(vm, s, "aborted", JsVal::FALSE);
            set_prop_val(vm, s, "reason", JsVal::UNDEFINED);
            Ok(JsVal::from_obj(s))
        }),
    );

    def_host_fn(
        vm,
        signal_ctor,
        "abort",
        vec![signal_proto],
        Rc::new(move |vm, _this, args| {
            let s = vm.heap.alloc_plain(Some(signal_proto));
            let reason = make_abort_error(vm, args.first().copied().unwrap_or(JsVal::UNDEFINED));
            set_prop_val(vm, s, "aborted", JsVal::TRUE);
            set_prop_val(vm, s, "reason", reason);
            Ok(JsVal::from_obj(s))
        }),
    );

    let ctrl_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    def_native(vm, ctrl_proto, "abort", |vm, this, args| {
        let Some(cid) = this.as_obj() else {
            return Ok(JsVal::UNDEFINED);
        };
        let Some(sid) = get_prop_val(vm, cid, "signal").and_then(JsVal::as_obj) else {
            return Ok(JsVal::UNDEFINED);
        };
        if get_prop_val(vm, sid, "aborted").and_then(JsVal::as_bool) == Some(true) {
            return Ok(JsVal::UNDEFINED);
        }
        let reason = make_abort_error(vm, args.first().copied().unwrap_or(JsVal::UNDEFINED));
        set_prop_val(vm, sid, "aborted", JsVal::TRUE);
        set_prop_val(vm, sid, "reason", reason);
        let ev = make_simple_event(vm, "abort");
        fire_target_event(vm, sid, "abort", ev)?;
        Ok(JsVal::UNDEFINED)
    });

    def_global_host_ctor(
        vm,
        "AbortController",
        ctrl_proto,
        vec![ctrl_proto, signal_proto],
        Rc::new(move |vm, _this, _args| {
            let sig = vm.heap.alloc_plain(Some(signal_proto));
            set_prop_val(vm, sig, "aborted", JsVal::FALSE);
            set_prop_val(vm, sig, "reason", JsVal::UNDEFINED);
            let ctrl = vm.heap.alloc_plain(Some(ctrl_proto));
            set_prop_val(vm, ctrl, "signal", JsVal::from_obj(sig));
            Ok(JsVal::from_obj(ctrl))
        }),
    );
}

// ---------------------------------------------------------------------------
// WHATWG Streams: ReadableStream, WritableStream, TransformStream
// ---------------------------------------------------------------------------

fn make_read_result(vm: &mut Vm, value: JsVal, done: bool) -> JsVal {
    let obj = vm.heap.alloc_plain(Some(vm.object_proto));
    set_prop_val(vm, obj, "value", value);
    set_prop_val(vm, obj, "done", JsVal::from_bool(done));
    JsVal::from_obj(obj)
}

fn make_readable_stream_controller(vm: &mut Vm, stream_id: ObjId) -> ObjId {
    let ctrl = vm.heap.alloc_plain(Some(vm.object_proto));

    def_host_fn(
        vm,
        ctrl,
        "enqueue",
        vec![stream_id],
        Rc::new(move |vm, _this, args| {
            let chunk = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            let pending_id = get_prop_val(vm, stream_id, "__pending_reads").and_then(JsVal::as_obj);
            let next_promise = pending_id.and_then(|pid| {
                if let Some(o) = vm.heap.get_mut(pid)
                    && let ObjectPayload::Array(list) = &mut o.payload
                    && !list.is_empty()
                {
                    return list.remove(0).as_obj();
                }
                None
            });
            if let Some(prom_id) = next_promise {
                let res = make_read_result(vm, chunk, false);
                resolve_promise(vm, prom_id, res);
            } else if let Some(cid) =
                get_prop_val(vm, stream_id, "__chunks").and_then(JsVal::as_obj)
                && let Some(o) = vm.heap.get_mut(cid)
                && let ObjectPayload::Array(list) = &mut o.payload
            {
                list.push(chunk);
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    def_host_fn(
        vm,
        ctrl,
        "close",
        vec![stream_id],
        Rc::new(move |vm, _this, _args| {
            set_prop_val(vm, stream_id, "__closed", JsVal::TRUE);
            let drained: Vec<ObjId> = get_prop_val(vm, stream_id, "__pending_reads")
                .and_then(JsVal::as_obj)
                .and_then(|pid| {
                    vm.heap.get_mut(pid).and_then(|o| match &mut o.payload {
                        ObjectPayload::Array(list) => Some(
                            std::mem::take(list)
                                .into_iter()
                                .filter_map(JsVal::as_obj)
                                .collect(),
                        ),
                        _ => None,
                    })
                })
                .unwrap_or_default();
            for prom_id in drained {
                let res = make_read_result(vm, JsVal::UNDEFINED, true);
                resolve_promise(vm, prom_id, res);
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    def_host_fn(
        vm,
        ctrl,
        "error",
        vec![stream_id],
        Rc::new(move |vm, _this, args| {
            let err = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            set_prop_val(vm, stream_id, "__errored", err);
            let drained: Vec<ObjId> = get_prop_val(vm, stream_id, "__pending_reads")
                .and_then(JsVal::as_obj)
                .and_then(|pid| {
                    vm.heap.get_mut(pid).and_then(|o| match &mut o.payload {
                        ObjectPayload::Array(list) => Some(
                            std::mem::take(list)
                                .into_iter()
                                .filter_map(JsVal::as_obj)
                                .collect(),
                        ),
                        _ => None,
                    })
                })
                .unwrap_or_default();
            for prom_id in drained {
                reject_promise(vm, prom_id, err);
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    ctrl
}

fn create_readable_stream_internal(vm: &mut Vm, rs_proto: ObjId) -> (ObjId, ObjId) {
    let stream = vm.heap.alloc_plain(Some(rs_proto));
    let chunks = vm.heap.alloc_array(Some(vm.array_proto), Vec::new());
    let pending = vm.heap.alloc_array(Some(vm.array_proto), Vec::new());
    set_prop_val(vm, stream, "__chunks", JsVal::from_obj(chunks));
    set_prop_val(vm, stream, "__pending_reads", JsVal::from_obj(pending));
    set_prop_val(vm, stream, "__closed", JsVal::FALSE);
    set_prop_val(vm, stream, "__errored", JsVal::UNDEFINED);
    set_prop_val(vm, stream, "locked", JsVal::FALSE);
    let ctrl = make_readable_stream_controller(vm, stream);
    set_prop_val(vm, stream, "__controller", JsVal::from_obj(ctrl));
    (stream, ctrl)
}

fn readable_stream_read_next(vm: &mut Vm, stream_id: ObjId) -> Result<ObjId, VmError> {
    let p = new_pending_promise(vm);
    let next_chunk = get_prop_val(vm, stream_id, "__chunks")
        .and_then(JsVal::as_obj)
        .and_then(|cid| {
            vm.heap.get_mut(cid).and_then(|o| match &mut o.payload {
                ObjectPayload::Array(list) if !list.is_empty() => Some(list.remove(0)),
                _ => None,
            })
        });
    if let Some(chunk) = next_chunk {
        let res = make_read_result(vm, chunk, false);
        resolve_promise(vm, p, res);
        return Ok(p);
    }
    if let Some(err) = get_prop_val(vm, stream_id, "__errored")
        && !err.is_undefined()
    {
        reject_promise(vm, p, err);
        return Ok(p);
    }
    if get_prop_val(vm, stream_id, "__closed").and_then(JsVal::as_bool) == Some(true) {
        let res = make_read_result(vm, JsVal::UNDEFINED, true);
        resolve_promise(vm, p, res);
        return Ok(p);
    }
    if let Some(pid) = get_prop_val(vm, stream_id, "__pending_reads").and_then(JsVal::as_obj)
        && let Some(o) = vm.heap.get_mut(pid)
        && let ObjectPayload::Array(list) = &mut o.payload
    {
        list.push(JsVal::from_obj(p));
    }
    Ok(p)
}

fn pipe_reader_to_writer(
    vm: &mut Vm,
    reader: ObjId,
    writer: ObjId,
    done_promise: ObjId,
) -> Result<(), VmError> {
    let read_fn = get_prop_val(vm, reader, "read").unwrap_or(JsVal::UNDEFINED);
    let read_prom = vm.call_value(read_fn, JsVal::from_obj(reader), &[])?;
    let Some(read_prom_id) = read_prom.as_obj() else {
        resolve_promise(vm, done_promise, JsVal::UNDEFINED);
        return Ok(());
    };
    let then_fn = get_prop_val(vm, read_prom_id, "then").unwrap_or(JsVal::UNDEFINED);
    let on_fulfill = vm.heap.alloc_host_closure(
        Some(vm.function_proto),
        "pipeStep",
        vec![reader, writer, done_promise],
        Rc::new(move |vm, _this, args| {
            let res = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            let done = res
                .as_obj()
                .and_then(|rid| get_prop_val(vm, rid, "done"))
                .and_then(JsVal::as_bool)
                == Some(true);
            if done {
                if let Some(close_fn) = get_prop_val(vm, writer, "close") {
                    let _ = vm.call_value(close_fn, JsVal::from_obj(writer), &[])?;
                }
                resolve_promise(vm, done_promise, JsVal::UNDEFINED);
                return Ok(JsVal::UNDEFINED);
            }
            let val = res
                .as_obj()
                .and_then(|rid| get_prop_val(vm, rid, "value"))
                .unwrap_or(JsVal::UNDEFINED);
            if let Some(write_fn) = get_prop_val(vm, writer, "write") {
                let _ = vm.call_value(write_fn, JsVal::from_obj(writer), &[val])?;
            }
            pipe_reader_to_writer(vm, reader, writer, done_promise)?;
            Ok(JsVal::UNDEFINED)
        }),
    );
    let on_reject = vm.heap.alloc_host_closure(
        Some(vm.function_proto),
        "pipeReject",
        vec![done_promise],
        Rc::new(move |vm, _this, args| {
            let err = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            reject_promise(vm, done_promise, err);
            Ok(JsVal::UNDEFINED)
        }),
    );
    let _ = vm.call_value(
        then_fn,
        JsVal::from_obj(read_prom_id),
        &[JsVal::from_obj(on_fulfill), JsVal::from_obj(on_reject)],
    )?;
    Ok(())
}

fn install_streams(vm: &mut Vm) {
    let rs_proto = vm.heap.alloc_plain(Some(vm.object_proto));

    def_native(vm, rs_proto, "getReader", |vm, this, _args| {
        let Some(stream_id) = this.as_obj() else {
            return Err(VmError::TypeError(String::from("invalid ReadableStream")));
        };
        set_prop_val(vm, stream_id, "locked", JsVal::TRUE);
        let reader = vm.heap.alloc_plain(Some(vm.object_proto));
        def_host_fn(
            vm,
            reader,
            "read",
            vec![stream_id],
            Rc::new(move |vm, _this, _args| {
                Ok(JsVal::from_obj(readable_stream_read_next(vm, stream_id)?))
            }),
        );
        def_host_fn(
            vm,
            reader,
            "cancel",
            vec![stream_id],
            Rc::new(move |vm, _this, _args| {
                set_prop_val(vm, stream_id, "__closed", JsVal::TRUE);
                let p = new_pending_promise(vm);
                resolve_promise(vm, p, JsVal::UNDEFINED);
                Ok(JsVal::from_obj(p))
            }),
        );
        def_host_fn(
            vm,
            reader,
            "releaseLock",
            vec![stream_id],
            Rc::new(move |vm, _this, _args| {
                set_prop_val(vm, stream_id, "locked", JsVal::FALSE);
                Ok(JsVal::UNDEFINED)
            }),
        );
        Ok(JsVal::from_obj(reader))
    });

    def_native(vm, rs_proto, "pipeTo", |vm, this, args| {
        let Some(stream_id) = this.as_obj() else {
            return Err(VmError::TypeError(String::from("invalid ReadableStream")));
        };
        let Some(writable_id) = args.first().copied().and_then(JsVal::as_obj) else {
            return Err(VmError::TypeError(String::from(
                "pipeTo expects WritableStream",
            )));
        };
        let get_reader = get_prop_val(vm, stream_id, "getReader").unwrap_or(JsVal::UNDEFINED);
        let reader = vm
            .call_value(get_reader, JsVal::from_obj(stream_id), &[])?
            .as_obj()
            .ok_or_else(|| VmError::TypeError(String::from("getReader failed")))?;
        let get_writer = get_prop_val(vm, writable_id, "getWriter").unwrap_or(JsVal::UNDEFINED);
        let writer = vm
            .call_value(get_writer, JsVal::from_obj(writable_id), &[])?
            .as_obj()
            .ok_or_else(|| VmError::TypeError(String::from("getWriter failed")))?;
        let done = new_pending_promise(vm);
        pipe_reader_to_writer(vm, reader, writer, done)?;
        Ok(JsVal::from_obj(done))
    });

    def_native(vm, rs_proto, "pipeThrough", |vm, this, args| {
        let Some(stream_id) = this.as_obj() else {
            return Err(VmError::TypeError(String::from("invalid ReadableStream")));
        };
        let Some(transform_id) = args.first().copied().and_then(JsVal::as_obj) else {
            return Err(VmError::TypeError(String::from(
                "pipeThrough expects { readable, writable }",
            )));
        };
        let readable = get_prop_val(vm, transform_id, "readable").unwrap_or(JsVal::UNDEFINED);
        let writable = get_prop_val(vm, transform_id, "writable").unwrap_or(JsVal::UNDEFINED);
        let pipe_to = get_prop_val(vm, stream_id, "pipeTo").unwrap_or(JsVal::UNDEFINED);
        let _ = vm.call_value(pipe_to, JsVal::from_obj(stream_id), &[writable])?;
        Ok(readable)
    });

    def_global_host_ctor(
        vm,
        "ReadableStream",
        rs_proto,
        vec![rs_proto],
        Rc::new(move |vm, _this, args| {
            let (stream, ctrl) = create_readable_stream_internal(vm, rs_proto);
            if let Some(src_id) = args.first().copied().and_then(JsVal::as_obj)
                && let Some(start_fn) = get_prop_val(vm, src_id, "start")
                && start_fn.as_obj().is_some()
            {
                let _ =
                    vm.call_value(start_fn, JsVal::from_obj(src_id), &[JsVal::from_obj(ctrl)])?;
            }
            Ok(JsVal::from_obj(stream))
        }),
    );

    let ws_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    def_native(vm, ws_proto, "getWriter", |vm, this, _args| {
        let Some(ws_id) = this.as_obj() else {
            return Err(VmError::TypeError(String::from("invalid WritableStream")));
        };
        let sink = get_prop_val(vm, ws_id, "__sink").unwrap_or(JsVal::UNDEFINED);
        let writer = vm.heap.alloc_plain(Some(vm.object_proto));
        set_prop_val(vm, writer, "__sink", sink);

        def_host_fn(
            vm,
            writer,
            "write",
            vec![ws_id],
            Rc::new(move |vm, _this, args| {
                let chunk = args.first().copied().unwrap_or(JsVal::UNDEFINED);
                let p = new_pending_promise(vm);
                if let Some(sink_id) = get_prop_val(vm, ws_id, "__sink").and_then(JsVal::as_obj)
                    && let Some(write_fn) = get_prop_val(vm, sink_id, "write")
                    && write_fn.as_obj().is_some()
                {
                    match vm.call_value(write_fn, JsVal::from_obj(sink_id), &[chunk]) {
                        Ok(val) => resolve_promise(vm, p, val),
                        Err(e) => {
                            let ev = vm.vm_error_to_js_val(&e);
                            reject_promise(vm, p, ev);
                        }
                    }
                } else {
                    resolve_promise(vm, p, JsVal::UNDEFINED);
                }
                Ok(JsVal::from_obj(p))
            }),
        );

        def_host_fn(
            vm,
            writer,
            "close",
            vec![ws_id],
            Rc::new(move |vm, _this, _args| {
                let p = new_pending_promise(vm);
                if let Some(sink_id) = get_prop_val(vm, ws_id, "__sink").and_then(JsVal::as_obj)
                    && let Some(close_fn) = get_prop_val(vm, sink_id, "close")
                    && close_fn.as_obj().is_some()
                {
                    let _ = vm.call_value(close_fn, JsVal::from_obj(sink_id), &[])?;
                }
                resolve_promise(vm, p, JsVal::UNDEFINED);
                Ok(JsVal::from_obj(p))
            }),
        );

        def_native(vm, writer, "releaseLock", |_vm, _this, _args| {
            Ok(JsVal::UNDEFINED)
        });
        Ok(JsVal::from_obj(writer))
    });

    def_global_host_ctor(
        vm,
        "WritableStream",
        ws_proto,
        vec![ws_proto],
        Rc::new(move |vm, _this, args| {
            let ws = vm.heap.alloc_plain(Some(ws_proto));
            let sink = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            set_prop_val(vm, ws, "__sink", sink);
            Ok(JsVal::from_obj(ws))
        }),
    );

    let ts_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    def_global_host_ctor(
        vm,
        "TransformStream",
        ts_proto,
        vec![ts_proto, rs_proto, ws_proto],
        Rc::new(move |vm, _this, args| {
            let transformer = args.first().copied().and_then(JsVal::as_obj);
            let (readable, ctrl) = create_readable_stream_internal(vm, rs_proto);
            let sink = vm.heap.alloc_plain(Some(vm.object_proto));
            let mut kept = vec![ctrl];
            if let Some(tid) = transformer {
                kept.push(tid);
            }
            def_host_fn(
                vm,
                sink,
                "write",
                kept.clone(),
                Rc::new(move |vm, _this, wargs| {
                    let chunk = wargs.first().copied().unwrap_or(JsVal::UNDEFINED);
                    if let Some(tid) = transformer
                        && let Some(tf) = get_prop_val(vm, tid, "transform")
                        && tf.as_obj().is_some()
                    {
                        let _ = vm.call_value(
                            tf,
                            JsVal::from_obj(tid),
                            &[chunk, JsVal::from_obj(ctrl)],
                        )?;
                    } else if let Some(enq) = get_prop_val(vm, ctrl, "enqueue") {
                        let _ = vm.call_value(enq, JsVal::from_obj(ctrl), &[chunk])?;
                    }
                    Ok(JsVal::UNDEFINED)
                }),
            );
            def_host_fn(
                vm,
                sink,
                "close",
                kept,
                Rc::new(move |vm, _this, _wargs| {
                    if let Some(tid) = transformer
                        && let Some(ff) = get_prop_val(vm, tid, "flush")
                        && ff.as_obj().is_some()
                    {
                        let _ =
                            vm.call_value(ff, JsVal::from_obj(tid), &[JsVal::from_obj(ctrl)])?;
                    }
                    if let Some(cf) = get_prop_val(vm, ctrl, "close") {
                        let _ = vm.call_value(cf, JsVal::from_obj(ctrl), &[])?;
                    }
                    Ok(JsVal::UNDEFINED)
                }),
            );
            let writable = vm.heap.alloc_plain(Some(ws_proto));
            set_prop_val(vm, writable, "__sink", JsVal::from_obj(sink));

            let ts = vm.heap.alloc_plain(Some(ts_proto));
            set_prop_val(vm, ts, "readable", JsVal::from_obj(readable));
            set_prop_val(vm, ts, "writable", JsVal::from_obj(writable));
            Ok(JsVal::from_obj(ts))
        }),
    );
}

// ---------------------------------------------------------------------------
// Headers, Request, Response, fetch()
// ---------------------------------------------------------------------------

fn build_headers_object(
    vm: &mut Vm,
    headers_proto: ObjId,
    hub: &Rc<RefCell<FetchHub>>,
    initial: Vec<(String, String)>,
) -> ObjId {
    let hid = hub.borrow_mut().alloc_headers(initial);
    let obj = vm.heap.alloc_plain(Some(headers_proto));
    set_prop_val(vm, obj, "__headers_id", JsVal::from_i32(hid as i32));
    obj
}

fn read_headers_pairs(
    vm: &mut Vm,
    hub: &Rc<RefCell<FetchHub>>,
    val: JsVal,
) -> Vec<(String, String)> {
    let Some(oid) = val.as_obj() else {
        return Vec::new();
    };
    if let Some(hid) = get_prop_val(vm, oid, "__headers_id").and_then(JsVal::as_i32) {
        return hub
            .borrow()
            .headers_store
            .get(&(hid as u32))
            .cloned()
            .unwrap_or_default();
    }
    if let Some(ObjectPayload::Array(elems)) = vm.heap.get(oid).map(|o| &o.payload) {
        let mut out = Vec::new();
        for &e in elems {
            if let Some(pid) = e.as_obj()
                && let Some(ObjectPayload::Array(kv)) = vm.heap.get(pid).map(|o| &o.payload)
                && kv.len() >= 2
            {
                out.push((vm.to_string(kv[0]), vm.to_string(kv[1])));
            }
        }
        return out;
    }
    vm.own_key_value_pairs(oid)
        .into_iter()
        .map(|(k, v)| (vm.heap.strings.get(k).to_owned(), vm.to_string(v)))
        .collect()
}

fn status_reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "",
    }
}

fn build_response_object(vm: &mut Vm, resp: HttpResponse, hub: &Rc<RefCell<FetchHub>>) -> ObjId {
    let resp_proto = get_prop_val(vm, vm.global, "Response")
        .and_then(JsVal::as_obj)
        .and_then(|c| get_prop_val(vm, c, "prototype"))
        .and_then(JsVal::as_obj)
        .unwrap_or(vm.object_proto);
    let headers_proto = get_prop_val(vm, vm.global, "Headers")
        .and_then(JsVal::as_obj)
        .and_then(|c| get_prop_val(vm, c, "prototype"))
        .and_then(JsVal::as_obj)
        .unwrap_or(vm.object_proto);
    let rs_proto = get_prop_val(vm, vm.global, "ReadableStream")
        .and_then(JsVal::as_obj)
        .and_then(|c| get_prop_val(vm, c, "prototype"))
        .and_then(JsVal::as_obj)
        .unwrap_or(vm.object_proto);

    let obj = vm.heap.alloc_plain(Some(resp_proto));
    let headers_obj = build_headers_object(vm, headers_proto, hub, resp.headers);
    let (stream, ctrl) = create_readable_stream_internal(vm, rs_proto);
    if !resp.body.is_empty() {
        let chunk = bytes_to_uint8array(vm, resp.body.clone());
        if let Some(enq) = get_prop_val(vm, ctrl, "enqueue") {
            let _ = vm.call_value(enq, JsVal::from_obj(ctrl), &[chunk]);
        }
    }
    if let Some(cls) = get_prop_val(vm, ctrl, "close") {
        let _ = vm.call_value(cls, JsVal::from_obj(ctrl), &[]);
    }

    let raw_ab = bytes_to_arraybuffer(vm, resp.body);
    set_prop_val(vm, obj, "__raw_body", raw_ab);
    set_prop_val(vm, obj, "status", JsVal::from_i32(i32::from(resp.status)));
    set_prop_val(
        vm,
        obj,
        "ok",
        JsVal::from_bool((200..300).contains(&resp.status)),
    );
    set_prop_str(vm, obj, "statusText", status_reason(resp.status));
    set_prop_str(vm, obj, "url", &resp.final_url.to_string());
    set_prop_val(vm, obj, "headers", JsVal::from_obj(headers_obj));
    set_prop_val(vm, obj, "body", JsVal::from_obj(stream));
    set_prop_val(vm, obj, "bodyUsed", JsVal::FALSE);
    obj
}

fn install_headers_request_response_fetch(vm: &mut Vm, hub: &Rc<RefCell<FetchHub>>) {
    // Headers
    let headers_proto = vm.heap.alloc_plain(Some(vm.object_proto));

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        headers_proto,
        "append",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(hid) = this
                .as_obj()
                .and_then(|o| get_prop_val(vm, o, "__headers_id"))
                .and_then(JsVal::as_i32)
            else {
                return Ok(JsVal::UNDEFINED);
            };
            let k = vm
                .to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED))
                .to_ascii_lowercase();
            let v = vm.to_string(args.get(1).copied().unwrap_or(JsVal::UNDEFINED));
            if let Some(list) = h.borrow_mut().headers_store.get_mut(&(hid as u32)) {
                list.push((k, v));
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        headers_proto,
        "set",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(hid) = this
                .as_obj()
                .and_then(|o| get_prop_val(vm, o, "__headers_id"))
                .and_then(JsVal::as_i32)
            else {
                return Ok(JsVal::UNDEFINED);
            };
            let k = vm
                .to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED))
                .to_ascii_lowercase();
            let v = vm.to_string(args.get(1).copied().unwrap_or(JsVal::UNDEFINED));
            if let Some(list) = h.borrow_mut().headers_store.get_mut(&(hid as u32)) {
                list.retain(|(ek, _)| !ek.eq_ignore_ascii_case(&k));
                list.push((k, v));
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        headers_proto,
        "get",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(hid) = this
                .as_obj()
                .and_then(|o| get_prop_val(vm, o, "__headers_id"))
                .and_then(JsVal::as_i32)
            else {
                return Ok(JsVal::NULL);
            };
            let k = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let vals: Vec<String> = h
                .borrow()
                .headers_store
                .get(&(hid as u32))
                .map(|list| {
                    list.iter()
                        .filter(|(ek, _)| ek.eq_ignore_ascii_case(&k))
                        .map(|(_, v)| v.clone())
                        .collect()
                })
                .unwrap_or_default();
            if vals.is_empty() {
                Ok(JsVal::NULL)
            } else {
                let joined = vals.join(", ");
                Ok(JsVal::from_str(vm.heap.strings.intern(&joined)))
            }
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        headers_proto,
        "has",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(hid) = this
                .as_obj()
                .and_then(|o| get_prop_val(vm, o, "__headers_id"))
                .and_then(JsVal::as_i32)
            else {
                return Ok(JsVal::FALSE);
            };
            let k = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let found = h
                .borrow()
                .headers_store
                .get(&(hid as u32))
                .is_some_and(|list| list.iter().any(|(ek, _)| ek.eq_ignore_ascii_case(&k)));
            Ok(JsVal::from_bool(found))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        headers_proto,
        "delete",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(hid) = this
                .as_obj()
                .and_then(|o| get_prop_val(vm, o, "__headers_id"))
                .and_then(JsVal::as_i32)
            else {
                return Ok(JsVal::UNDEFINED);
            };
            let k = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            if let Some(list) = h.borrow_mut().headers_store.get_mut(&(hid as u32)) {
                list.retain(|(ek, _)| !ek.eq_ignore_ascii_case(&k));
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        headers_proto,
        "entries",
        vec![],
        Rc::new(move |vm, this, _args| {
            let pairs = this
                .as_obj()
                .and_then(|o| get_prop_val(vm, o, "__headers_id"))
                .and_then(JsVal::as_i32)
                .and_then(|hid| h.borrow().headers_store.get(&(hid as u32)).cloned())
                .unwrap_or_default();
            let elems: Vec<JsVal> = pairs
                .into_iter()
                .map(|(k, v)| {
                    let ks = JsVal::from_str(vm.heap.strings.intern(&k));
                    let vs = JsVal::from_str(vm.heap.strings.intern(&v));
                    JsVal::from_obj(vm.heap.alloc_array(Some(vm.array_proto), vec![ks, vs]))
                })
                .collect();
            Ok(JsVal::from_obj(
                vm.heap.alloc_array(Some(vm.array_proto), elems),
            ))
        }),
    );

    let h = Rc::clone(hub);
    def_global_host_ctor(
        vm,
        "Headers",
        headers_proto,
        vec![headers_proto],
        Rc::new(move |vm, _this, args| {
            let init = args
                .first()
                .copied()
                .map_or_else(Vec::new, |v| read_headers_pairs(vm, &h, v));
            Ok(JsVal::from_obj(build_headers_object(
                vm,
                headers_proto,
                &h,
                init,
            )))
        }),
    );

    // Request
    let req_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    let h = Rc::clone(hub);
    def_global_host_ctor(
        vm,
        "Request",
        req_proto,
        vec![req_proto, headers_proto],
        Rc::new(move |vm, _this, args| {
            let url = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let init = args.get(1).copied().and_then(JsVal::as_obj);
            let method = init
                .and_then(|i| get_prop_str(vm, i, "method"))
                .unwrap_or_else(|| String::from("GET"))
                .to_ascii_uppercase();
            let hdr_pairs = init
                .and_then(|i| get_prop_val(vm, i, "headers"))
                .map_or_else(Vec::new, |v| read_headers_pairs(vm, &h, v));
            let body = init
                .and_then(|i| get_prop_val(vm, i, "body"))
                .unwrap_or(JsVal::NULL);
            let hdr_obj = build_headers_object(vm, headers_proto, &h, hdr_pairs);
            let obj = vm.heap.alloc_plain(Some(req_proto));
            set_prop_str(vm, obj, "url", &url);
            set_prop_str(vm, obj, "method", &method);
            set_prop_val(vm, obj, "headers", JsVal::from_obj(hdr_obj));
            set_prop_val(vm, obj, "body", body);
            Ok(JsVal::from_obj(obj))
        }),
    );

    // Response
    let resp_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    def_native(vm, resp_proto, "text", |vm, this, _args| {
        let bytes = this
            .as_obj()
            .and_then(|o| get_prop_val(vm, o, "__raw_body"))
            .map(|b| extract_bytes(vm, b))
            .transpose()?
            .unwrap_or_default();
        if let Some(o) = this.as_obj() {
            set_prop_val(vm, o, "bodyUsed", JsVal::TRUE);
        }
        let p = new_pending_promise(vm);
        let s = String::from_utf8_lossy(&bytes).into_owned();
        let val = JsVal::from_str(vm.heap.strings.intern(&s));
        resolve_promise(vm, p, val);
        Ok(JsVal::from_obj(p))
    });

    def_native(vm, resp_proto, "arrayBuffer", |vm, this, _args| {
        let bytes = this
            .as_obj()
            .and_then(|o| get_prop_val(vm, o, "__raw_body"))
            .map(|b| extract_bytes(vm, b))
            .transpose()?
            .unwrap_or_default();
        if let Some(o) = this.as_obj() {
            set_prop_val(vm, o, "bodyUsed", JsVal::TRUE);
        }
        let p = new_pending_promise(vm);
        let ab = bytes_to_arraybuffer(vm, bytes);
        resolve_promise(vm, p, ab);
        Ok(JsVal::from_obj(p))
    });

    def_native(vm, resp_proto, "json", |vm, this, _args| {
        let bytes = this
            .as_obj()
            .and_then(|o| get_prop_val(vm, o, "__raw_body"))
            .map(|b| extract_bytes(vm, b))
            .transpose()?
            .unwrap_or_default();
        if let Some(o) = this.as_obj() {
            set_prop_val(vm, o, "bodyUsed", JsVal::TRUE);
        }
        let p = new_pending_promise(vm);
        let s = String::from_utf8_lossy(&bytes);
        match serde_json::from_str::<serde_json::Value>(&s) {
            Ok(v) => {
                let jv = crate::helpers::json_to_js(vm, &v);
                resolve_promise(vm, p, jv);
            }
            Err(e) => {
                let err = vm.vm_error_to_js_val(&VmError::SyntaxError(e.to_string()));
                reject_promise(vm, p, err);
            }
        }
        Ok(JsVal::from_obj(p))
    });

    def_native(vm, resp_proto, "blob", |vm, this, _args| {
        let bytes = this
            .as_obj()
            .and_then(|o| get_prop_val(vm, o, "__raw_body"))
            .map(|b| extract_bytes(vm, b))
            .transpose()?
            .unwrap_or_default();
        let blob_proto = get_prop_val(vm, vm.global, "Blob")
            .and_then(JsVal::as_obj)
            .and_then(|c| get_prop_val(vm, c, "prototype"))
            .and_then(JsVal::as_obj)
            .unwrap_or(vm.object_proto);
        let blob = make_blob_object(vm, blob_proto, bytes, "");
        let p = new_pending_promise(vm);
        resolve_promise(vm, p, JsVal::from_obj(blob));
        Ok(JsVal::from_obj(p))
    });

    let h = Rc::clone(hub);
    def_global_host_ctor(
        vm,
        "Response",
        resp_proto,
        vec![resp_proto, headers_proto],
        Rc::new(move |vm, _this, args| {
            let body_bytes = args
                .first()
                .copied()
                .filter(|v| !v.is_nullish())
                .map(|v| extract_bytes(vm, v))
                .transpose()?
                .unwrap_or_default();
            let init = args.get(1).copied().and_then(JsVal::as_obj);
            let status = init
                .and_then(|i| get_prop_val(vm, i, "status"))
                .map_or(200_u16, |v| vm.to_number(v) as u16);
            let hdr_pairs = init
                .and_then(|i| get_prop_val(vm, i, "headers"))
                .map_or_else(Vec::new, |v| read_headers_pairs(vm, &h, v));
            let resp = HttpResponse {
                status,
                version: velo_net::HttpVersion::Http11,
                final_url: ParsedUrl::parse("http://localhost/").unwrap_or_else(|_| ParsedUrl {
                    scheme: velo_net::Scheme::Http,
                    host: String::from("localhost"),
                    port: 80,
                    path: String::from("/"),
                    query: None,
                    fragment: None,
                }),
                headers: hdr_pairs,
                body: body_bytes,
                content_range: None,
                from_cache: false,
                redirect_count: 0,
            };
            Ok(JsVal::from_obj(build_response_object(vm, resp, &h)))
        }),
    );

    // fetch(input, init?)
    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        vm.global,
        "fetch",
        vec![],
        Rc::new(move |vm, _this, args| {
            let promise_id = new_pending_promise(vm);
            let input = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            let init = args.get(1).copied().and_then(JsVal::as_obj);

            let (raw_url, mut method, mut headers, mut body_val) = if let Some(req_id) =
                input.as_obj()
                && let Some(u) = get_prop_str(vm, req_id, "url")
            {
                let m = get_prop_str(vm, req_id, "method").unwrap_or_else(|| String::from("GET"));
                let hdrs = get_prop_val(vm, req_id, "headers")
                    .map_or_else(Vec::new, |v| read_headers_pairs(vm, &h, v));
                let b = get_prop_val(vm, req_id, "body").filter(|v| !v.is_nullish());
                (u, m, hdrs, b)
            } else {
                (vm.to_string(input), String::from("GET"), Vec::new(), None)
            };

            if let Some(init_id) = init {
                if let Some(m) = get_prop_str(vm, init_id, "method") {
                    method = m.to_ascii_uppercase();
                }
                if let Some(hv) = get_prop_val(vm, init_id, "headers")
                    && !hv.is_nullish()
                {
                    headers = read_headers_pairs(vm, &h, hv);
                }
                if let Some(bv) = get_prop_val(vm, init_id, "body")
                    && !bv.is_nullish()
                {
                    body_val = Some(bv);
                }
            }

            // Check AbortSignal
            let signal_id = init
                .and_then(|i| get_prop_val(vm, i, "signal"))
                .and_then(JsVal::as_obj);
            if let Some(sid) = signal_id
                && get_prop_val(vm, sid, "aborted").and_then(JsVal::as_bool) == Some(true)
            {
                let reason = get_prop_val(vm, sid, "reason").unwrap_or(JsVal::UNDEFINED);
                let err = make_abort_error(vm, reason);
                reject_promise(vm, promise_id, err);
                return Ok(JsVal::from_obj(promise_id));
            }

            let resolved_url = resolve_against_base(&raw_url, &h.borrow().base_url.borrow());
            let parsed = match resolved_url {
                Ok(u) => u,
                Err(e) => {
                    let err = vm.vm_error_to_js_val(&VmError::TypeError(e));
                    reject_promise(vm, promise_id, err);
                    return Ok(JsVal::from_obj(promise_id));
                }
            };

            let body_bytes = match body_val {
                Some(bv) => match extract_bytes(vm, bv) {
                    Ok(b) => b,
                    Err(_) => vm.to_string(bv).into_bytes(),
                },
                None => Vec::new(),
            };

            let mut req = match HttpRequest::get(&parsed.to_string()) {
                Ok(r) => r,
                Err(e) => {
                    let err = vm.vm_error_to_js_val(&VmError::TypeError(e.to_string()));
                    reject_promise(vm, promise_id, err);
                    return Ok(JsVal::from_obj(promise_id));
                }
            };
            req.method = method;
            req.headers = headers;
            req.body = body_bytes;
            req.mode = velo_net::RequestMode::NoCors;

            let (tx, rx) = mpsc::channel();
            let net = Arc::clone(&h.borrow().net);
            let join = h.borrow().rt.spawn(async move {
                let res = net.fetch(req).await.map_err(|e| e.to_string());
                let _ = tx.send(res);
            });
            let abort_handle = join.abort_handle();
            let settled = Rc::new(Cell::new(false));
            let aborted = Rc::new(Cell::new(false));

            if let Some(sid) = signal_id {
                let ah = abort_handle.clone();
                let ab = Rc::clone(&aborted);
                let st = Rc::clone(&settled);
                let on_abort = vm.heap.alloc_host_closure(
                    Some(vm.function_proto),
                    "fetchAbort",
                    vec![promise_id, sid],
                    Rc::new(move |vm, _this, _args| {
                        ab.set(true);
                        ah.abort();
                        if !st.get() {
                            st.set(true);
                            let reason =
                                get_prop_val(vm, sid, "reason").unwrap_or(JsVal::UNDEFINED);
                            let err = make_abort_error(vm, reason);
                            reject_promise(vm, promise_id, err);
                        }
                        Ok(JsVal::UNDEFINED)
                    }),
                );
                if let Some(add_fn) = get_prop_val(vm, sid, "addEventListener") {
                    let ev_name = JsVal::from_str(vm.heap.strings.intern("abort"));
                    let _ = vm.call_value(
                        add_fn,
                        JsVal::from_obj(sid),
                        &[ev_name, JsVal::from_obj(on_abort)],
                    )?;
                }
            }

            h.borrow_mut().pending_fetches.push(PendingFetch {
                promise_id,
                rx,
                abort_handle,
                settled,
                aborted,
            });
            Ok(JsVal::from_obj(promise_id))
        }),
    );
}

fn resolve_against_base(raw: &str, base_str: &str) -> Result<ParsedUrl, String> {
    if raw.starts_with("http://") || raw.starts_with("https://") {
        return ParsedUrl::parse(raw).map_err(|e| format!("Invalid URL `{raw}`: {e}"));
    }
    let base =
        ParsedUrl::parse(base_str).map_err(|e| format!("Invalid base URL `{base_str}`: {e}"))?;
    base.resolve(raw)
        .map_err(|e| format!("Invalid relative URL `{raw}`: {e}"))
}

// ---------------------------------------------------------------------------
// XMLHttpRequest
// ---------------------------------------------------------------------------

fn install_xhr(vm: &mut Vm, hub: &Rc<RefCell<FetchHub>>) {
    let xhr_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    attach_event_target_methods(vm, xhr_proto);

    def_native(vm, xhr_proto, "open", |vm, this, args| {
        let Some(xid) = this.as_obj() else {
            return Ok(JsVal::UNDEFINED);
        };
        let method = vm
            .to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED))
            .to_ascii_uppercase();
        let url = vm.to_string(args.get(1).copied().unwrap_or(JsVal::UNDEFINED));
        set_prop_str(vm, xid, "__method", &method);
        set_prop_str(vm, xid, "__url", &url);
        set_prop_val(vm, xid, "readyState", JsVal::from_i32(1));
        let ev = make_simple_event(vm, "readystatechange");
        fire_target_event(vm, xid, "readystatechange", ev)?;
        Ok(JsVal::UNDEFINED)
    });

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        xhr_proto,
        "setRequestHeader",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(xid) = this.as_obj() else {
                return Ok(JsVal::UNDEFINED);
            };
            let k = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let v = vm.to_string(args.get(1).copied().unwrap_or(JsVal::UNDEFINED));
            h.borrow_mut()
                .xhr_headers
                .entry(xid)
                .or_default()
                .push((k, v));
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        xhr_proto,
        "getResponseHeader",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(xid) = this.as_obj() else {
                return Ok(JsVal::NULL);
            };
            let k = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let found = h.borrow().xhr_resp_headers.get(&xid).and_then(|list| {
                list.iter()
                    .find(|(ek, _)| ek.eq_ignore_ascii_case(&k))
                    .map(|(_, v)| v.clone())
            });
            Ok(found.map_or(JsVal::NULL, |v| JsVal::from_str(vm.heap.strings.intern(&v))))
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        xhr_proto,
        "send",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(xid) = this.as_obj() else {
                return Ok(JsVal::UNDEFINED);
            };
            let method = get_prop_str(vm, xid, "__method").unwrap_or_else(|| String::from("GET"));
            let raw_url = get_prop_str(vm, xid, "__url").unwrap_or_default();
            let parsed = resolve_against_base(&raw_url, &h.borrow().base_url.borrow())
                .map_err(VmError::TypeError)?;
            let body = args
                .first()
                .copied()
                .filter(|v| !v.is_nullish())
                .map_or_else(Vec::new, |v| {
                    extract_bytes(vm, v).unwrap_or_else(|_| vm.to_string(v).into_bytes())
                });
            let mut req = HttpRequest::get(&parsed.to_string())
                .map_err(|e| VmError::TypeError(e.to_string()))?;
            req.method = method;
            req.body = body;
            req.headers = h.borrow_mut().xhr_headers.remove(&xid).unwrap_or_default();
            req.mode = velo_net::RequestMode::NoCors;

            let (tx, rx) = mpsc::channel();
            let net = Arc::clone(&h.borrow().net);
            let join = h.borrow().rt.spawn(async move {
                let res = net.fetch(req).await.map_err(|e| e.to_string());
                let _ = tx.send(res);
            });
            let abort_handle = join.abort_handle();
            let aborted = Rc::new(Cell::new(false));
            h.borrow_mut()
                .xhr_abort_handles
                .insert(xid, (abort_handle.clone(), Rc::clone(&aborted)));
            h.borrow_mut().pending_xhrs.push(PendingXhr {
                xhr_id: xid,
                rx,
                abort_handle,
                aborted,
            });
            Ok(JsVal::UNDEFINED)
        }),
    );

    let h = Rc::clone(hub);
    def_host_fn(
        vm,
        xhr_proto,
        "abort",
        vec![],
        Rc::new(move |vm, this, _args| {
            let Some(xid) = this.as_obj() else {
                return Ok(JsVal::UNDEFINED);
            };
            if let Some((ah, ab)) = h.borrow_mut().xhr_abort_handles.remove(&xid) {
                ab.set(true);
                ah.abort();
            }
            set_prop_val(vm, xid, "readyState", JsVal::from_i32(0));
            let ev = make_simple_event(vm, "abort");
            fire_target_event(vm, xid, "abort", ev)?;
            Ok(JsVal::UNDEFINED)
        }),
    );

    let ctor = def_global_host_ctor(
        vm,
        "XMLHttpRequest",
        xhr_proto,
        vec![xhr_proto],
        Rc::new(move |vm, _this, _args| {
            let x = vm.heap.alloc_plain(Some(xhr_proto));
            set_prop_val(vm, x, "readyState", JsVal::from_i32(0));
            set_prop_val(vm, x, "status", JsVal::from_i32(0));
            set_prop_str(vm, x, "statusText", "");
            set_prop_str(vm, x, "responseText", "");
            set_prop_str(vm, x, "response", "");
            Ok(JsVal::from_obj(x))
        }),
    );
    set_prop_val(vm, ctor, "UNSENT", JsVal::from_i32(0));
    set_prop_val(vm, ctor, "OPENED", JsVal::from_i32(1));
    set_prop_val(vm, ctor, "HEADERS_RECEIVED", JsVal::from_i32(2));
    set_prop_val(vm, ctor, "LOADING", JsVal::from_i32(3));
    set_prop_val(vm, ctor, "DONE", JsVal::from_i32(4));
}
