//! Browsing Context Group: `window.open()`, `window.opener`, cross-origin
//! `postMessage(data, targetOrigin)`, and `<iframe sandbox>` opaque origin isolation
//! wired directly onto live `velo-js` realms.

#![allow(clippy::unnecessary_wraps)]

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use velo_dom::parse_html;
use velo_engine::{EngineError, EngineResult};
use velo_js::{JsRuntime, JsVal, ObjId, Vm, VmError};
use velo_security::{
    CoepPolicy, CoopPolicy, OriginLock, RendererProcessId, SecurityOrigin, SiteIsolationManager,
};
use velo_webapi::helpers::{
    attach_event_target_methods, def_host_fn, fire_target_event, get_prop_val, js_to_json,
    json_to_js, set_prop_str, set_prop_val,
};
use velo_webapi::{WebApiConfig, WebApiHandle, install_web_apis_on_runtime};

/// Unique identifier for a window, popup, or iframe inside a `BrowsingContextGroup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BrowsingContextId(pub u64);

/// Parsed `<iframe sandbox="...">` permission flags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IframeSandboxFlags {
    pub sandboxed: bool,
    pub allow_scripts: bool,
    pub allow_same_origin: bool,
    pub allow_forms: bool,
    pub allow_popups: bool,
}

impl IframeSandboxFlags {
    /// Parses an HTML `sandbox` attribute string (empty string = full sandbox with opaque origin).
    #[must_use]
    pub fn parse(attr: &str) -> Self {
        let mut flags = Self {
            sandboxed: true,
            ..Self::default()
        };
        for tok in attr.split_ascii_whitespace() {
            if tok.eq_ignore_ascii_case("allow-scripts") {
                flags.allow_scripts = true;
            } else if tok.eq_ignore_ascii_case("allow-same-origin") {
                flags.allow_same_origin = true;
            } else if tok.eq_ignore_ascii_case("allow-forms") {
                flags.allow_forms = true;
            } else if tok.eq_ignore_ascii_case("allow-popups") {
                flags.allow_popups = true;
            }
        }
        flags
    }
}

#[derive(Debug, Clone)]
struct PostMessageEnvelope {
    source_ctx: BrowsingContextId,
    target_ctx: BrowsingContextId,
    source_origin: String,
    target_origin: String,
    payload: serde_json::Value,
}

#[derive(Debug, Clone)]
struct PendingOpenRequest {
    opener_ctx: BrowsingContextId,
    popup_ctx: BrowsingContextId,
    url: String,
    noopener: bool,
}

struct SharedGroupBus {
    next_ctx_id: u64,
    next_opaque_nonce: u64,
    outbox: VecDeque<PostMessageEnvelope>,
    pending_opens: VecDeque<PendingOpenRequest>,
    closed_contexts: HashMap<BrowsingContextId, bool>,
}

struct ContextSlot {
    id: BrowsingContextId,
    url: String,
    origin: SecurityOrigin,
    renderer_id: RendererProcessId,
    lock: OriginLock,
    opener: Option<BrowsingContextId>,
    parent: Option<BrowsingContextId>,
    sandbox: IframeSandboxFlags,
    js: JsRuntime,
    webapi: WebApiHandle,
}

/// Manages a group of interacting browsing contexts (top-level page, `window.open` popups,
/// and `<iframe sandbox>` subframes) with strict cross-origin `postMessage` & `OriginLock` rules.
pub struct BrowsingContextGroup {
    isolation: SiteIsolationManager,
    bus: Rc<RefCell<SharedGroupBus>>,
    contexts: HashMap<BrowsingContextId, ContextSlot>,
}

impl Default for BrowsingContextGroup {
    fn default() -> Self {
        Self::new()
    }
}

impl BrowsingContextGroup {
    #[must_use]
    pub fn new() -> Self {
        Self {
            isolation: SiteIsolationManager::new(),
            bus: Rc::new(RefCell::new(SharedGroupBus {
                next_ctx_id: 0,
                next_opaque_nonce: 1000,
                outbox: VecDeque::new(),
                pending_opens: VecDeque::new(),
                closed_contexts: HashMap::new(),
            })),
            contexts: HashMap::new(),
        }
    }

    fn alloc_ctx_id(&self) -> BrowsingContextId {
        let mut bus = self.bus.borrow_mut();
        bus.next_ctx_id += 1;
        BrowsingContextId(bus.next_ctx_id)
    }

    /// Creates a top-level browsing context for `url` with initial HTML content.
    pub fn create_top_level(
        &mut self,
        url: &str,
        html: &str,
        coop: CoopPolicy,
        coep: CoepPolicy,
    ) -> EngineResult<BrowsingContextId> {
        let id = self.alloc_ctx_id();
        self.init_context(
            id,
            url,
            html,
            coop,
            coep,
            None,
            None,
            IframeSandboxFlags::default(),
        )?;
        Ok(id)
    }

    /// Opens a popup browsing context (explicitly or triggered by `window.open`), honoring
    /// COOP/COEP `clear_opener` and `noopener` feature flags.
    pub fn open_popup(
        &mut self,
        opener: BrowsingContextId,
        url: &str,
        html: &str,
        coop: CoopPolicy,
        coep: CoepPolicy,
        noopener: bool,
    ) -> EngineResult<BrowsingContextId> {
        let id = self.alloc_ctx_id();
        self.attach_popup_with_id(id, opener, url, html, coop, coep, noopener)?;
        Ok(id)
    }

    /// Creates a child `<iframe>` browsing context, applying `<iframe sandbox>` opaque-origin
    /// isolation when `sandbox` is set without `allow-same-origin`.
    pub fn create_iframe(
        &mut self,
        parent: BrowsingContextId,
        url: &str,
        html: &str,
        sandbox: IframeSandboxFlags,
    ) -> EngineResult<BrowsingContextId> {
        let id = self.alloc_ctx_id();
        self.init_context(
            id,
            url,
            html,
            CoopPolicy::UnsafeNone,
            CoepPolicy::UnsafeNone,
            None,
            Some(parent),
            sandbox,
        )?;
        Ok(id)
    }

    fn attach_popup_with_id(
        &mut self,
        popup_id: BrowsingContextId,
        opener: BrowsingContextId,
        url: &str,
        html: &str,
        coop: CoopPolicy,
        coep: CoepPolicy,
        noopener: bool,
    ) -> EngineResult<()> {
        let (opener_rid, opener_origin) = self.contexts.get(&opener).map_or((None, None), |c| {
            (Some(c.renderer_id), Some(c.origin.clone()))
        });
        let target_origin =
            SecurityOrigin::from_url_str(url).map_err(|e| EngineError::NavigationFailed {
                url: url.to_owned(),
                reason: e.to_string(),
            })?;
        let assign = self.isolation.assign_for_navigation(
            opener_rid,
            opener_origin.as_ref(),
            &target_origin,
            coop,
            coep,
        );
        let effective_opener = if noopener || assign.clear_opener {
            None
        } else {
            Some(opener)
        };
        self.init_context_with_assignment(
            popup_id,
            url,
            html,
            target_origin,
            assign.renderer_id,
            assign.lock,
            effective_opener,
            None,
            IframeSandboxFlags::default(),
        )
    }

    fn init_context(
        &mut self,
        id: BrowsingContextId,
        url: &str,
        html: &str,
        coop: CoopPolicy,
        coep: CoepPolicy,
        opener: Option<BrowsingContextId>,
        parent: Option<BrowsingContextId>,
        sandbox: IframeSandboxFlags,
    ) -> EngineResult<()> {
        let effective_origin = if sandbox.sandboxed && !sandbox.allow_same_origin {
            let mut bus = self.bus.borrow_mut();
            bus.next_opaque_nonce += 1;
            SecurityOrigin::opaque(bus.next_opaque_nonce)
        } else {
            SecurityOrigin::from_url_str(url).map_err(|e| EngineError::NavigationFailed {
                url: url.to_owned(),
                reason: e.to_string(),
            })?
        };

        let assign =
            self.isolation
                .assign_for_navigation(None, None, &effective_origin, coop, coep);
        self.init_context_with_assignment(
            id,
            url,
            html,
            effective_origin,
            assign.renderer_id,
            assign.lock,
            opener,
            parent,
            sandbox,
        )
    }

    fn init_context_with_assignment(
        &mut self,
        id: BrowsingContextId,
        url: &str,
        html: &str,
        origin: SecurityOrigin,
        renderer_id: RendererProcessId,
        lock: OriginLock,
        opener: Option<BrowsingContextId>,
        parent: Option<BrowsingContextId>,
        sandbox: IframeSandboxFlags,
    ) -> EngineResult<()> {
        let parsed = parse_html(html);
        let mut js = JsRuntime::new();
        js.attach_dom(parsed.document);
        let webapi = install_web_apis_on_runtime(&mut js, WebApiConfig::for_url(url))
            .map_err(|e| EngineError::Render(e.to_string()))?;

        install_window_messaging_bindings(
            js.vm_mut(),
            id,
            &origin.serialize(),
            opener,
            parent,
            &self.bus,
        );

        // Execute inline scripts unless `<iframe sandbox>` forbids scripts
        if !sandbox.sandboxed || sandbox.allow_scripts {
            for script in &parsed.scripts {
                if script.src.is_none() && !script.inline_source.trim().is_empty() {
                    let _ = js.eval_script(&script.inline_source);
                    let _ = js.run_microtasks();
                }
            }
        }

        self.bus.borrow_mut().closed_contexts.insert(id, false);
        self.contexts.insert(
            id,
            ContextSlot {
                id,
                url: url.to_owned(),
                origin,
                renderer_id,
                lock,
                opener,
                parent,
                sandbox,
                js,
                webapi,
            },
        );
        Ok(())
    }

    /// Evaluates JS inside `ctx_id` and immediately drains any queued cross-origin `postMessage`s.
    pub fn eval(&mut self, ctx_id: BrowsingContextId, source: &str) -> EngineResult<String> {
        let formatted = {
            let slot = self
                .contexts
                .get_mut(&ctx_id)
                .ok_or_else(|| EngineError::Render(String::from("unknown browsing context")))?;
            if slot.sandbox.sandboxed && !slot.sandbox.allow_scripts {
                return Err(EngineError::Render(String::from(
                    "SecurityError: scripts blocked by iframe sandbox",
                )));
            }
            let val = slot
                .js
                .eval_script(source)
                .map_err(|e| EngineError::Render(e.to_string()))?;
            let _ = slot.js.run_microtasks();
            slot.js.format_val(val)
        };
        let _ = self.pump_messages()?;
        Ok(formatted)
    }

    /// Resolves any pending `window.open(...)` requests from JS by loading their HTML via `loader`.
    pub fn fulfill_pending_opens<F>(
        &mut self,
        mut loader: F,
    ) -> EngineResult<Vec<BrowsingContextId>>
    where
        F: FnMut(&str) -> (String, CoopPolicy, CoepPolicy),
    {
        let reqs: Vec<PendingOpenRequest> = self.bus.borrow_mut().pending_opens.drain(..).collect();
        let mut opened = Vec::with_capacity(reqs.len());
        for req in reqs {
            let (html, coop, coep) = loader(&req.url);
            self.attach_popup_with_id(
                req.popup_ctx,
                req.opener_ctx,
                &req.url,
                &html,
                coop,
                coep,
                req.noopener,
            )?;
            opened.push(req.popup_ctx);
        }
        let _ = self.pump_messages()?;
        Ok(opened)
    }

    /// Delivers all queued cross-origin `postMessage` envelopes, enforcing strict `targetOrigin`
    /// verification before dispatching `MessageEvent` into the target JS realm.
    pub fn pump_messages(&mut self) -> EngineResult<usize> {
        let mut delivered = 0usize;
        // Loop to allow ping-pong replies (e.g. popup -> opener -> popup)
        for _ in 0..16 {
            let batch: Vec<PostMessageEnvelope> = self.bus.borrow_mut().outbox.drain(..).collect();
            if batch.is_empty() {
                break;
            }
            for env in batch {
                let Some(target) = self.contexts.get_mut(&env.target_ctx) else {
                    continue;
                };
                if target.sandbox.sandboxed && !target.sandbox.allow_scripts {
                    continue;
                }
                let actual_target_origin = target.origin.serialize();
                if env.target_origin != "*" && env.target_origin != actual_target_origin {
                    // Per HTML spec, mismatched targetOrigin silently drops the message!
                    continue;
                }
                let bus_rc = Rc::clone(&self.bus);
                let target_origin_str = actual_target_origin;
                let target_id = target.id;
                let vm = target.js.vm_mut();
                let ev = vm.heap.alloc_plain(Some(vm.object_proto));
                set_prop_str(vm, ev, "type", "message");
                set_prop_str(vm, ev, "origin", &env.source_origin);
                let data_js = json_to_js(vm, &env.payload);
                set_prop_val(vm, ev, "data", data_js);
                let src_proxy =
                    alloc_window_proxy(vm, target_id, env.source_ctx, &target_origin_str, &bus_rc);
                set_prop_val(vm, ev, "source", JsVal::from_obj(src_proxy));
                let global = vm.global;
                fire_target_event(vm, global, "message", JsVal::from_obj(ev))
                    .map_err(|e| EngineError::Render(e.to_string()))?;
                let _ = target.js.run_microtasks();
                let _ = target.webapi.pump(target.js.vm_mut());
                delivered += 1;
            }
        }
        Ok(delivered)
    }

    #[must_use]
    pub fn origin_of(&self, ctx_id: BrowsingContextId) -> Option<&SecurityOrigin> {
        self.contexts.get(&ctx_id).map(|c| &c.origin)
    }

    #[must_use]
    pub fn renderer_of(&self, ctx_id: BrowsingContextId) -> Option<RendererProcessId> {
        self.contexts.get(&ctx_id).map(|c| c.renderer_id)
    }

    #[must_use]
    pub fn lock_of(&self, ctx_id: BrowsingContextId) -> Option<&OriginLock> {
        self.contexts.get(&ctx_id).map(|c| &c.lock)
    }

    #[must_use]
    pub fn opener_of(&self, ctx_id: BrowsingContextId) -> Option<BrowsingContextId> {
        self.contexts.get(&ctx_id).and_then(|c| c.opener)
    }

    #[must_use]
    pub fn url_of(&self, ctx_id: BrowsingContextId) -> Option<&str> {
        self.contexts.get(&ctx_id).map(|c| c.url.as_str())
    }

    #[must_use]
    pub fn parent_of(&self, ctx_id: BrowsingContextId) -> Option<BrowsingContextId> {
        self.contexts.get(&ctx_id).and_then(|c| c.parent)
    }
}

fn install_window_messaging_bindings(
    vm: &mut Vm,
    self_id: BrowsingContextId,
    self_origin: &str,
    opener: Option<BrowsingContextId>,
    parent: Option<BrowsingContextId>,
    bus: &Rc<RefCell<SharedGroupBus>>,
) {
    let g = vm.global;
    if get_prop_val(vm, g, "addEventListener").is_none() {
        attach_event_target_methods(vm, g);
    }

    // window.opener
    if let Some(op_id) = opener {
        let proxy = alloc_window_proxy(vm, self_id, op_id, self_origin, bus);
        set_prop_val(vm, g, "opener", JsVal::from_obj(proxy));
    } else {
        set_prop_val(vm, g, "opener", JsVal::NULL);
    }

    // window.parent
    if let Some(par_id) = parent {
        let proxy = alloc_window_proxy(vm, self_id, par_id, self_origin, bus);
        set_prop_val(vm, g, "parent", JsVal::from_obj(proxy));
    } else {
        set_prop_val(vm, g, "parent", JsVal::from_obj(g));
    }

    // window.postMessage(data, targetOrigin) -> posts to self
    let bus_pm = Rc::clone(bus);
    let src_orig = self_origin.to_owned();
    def_host_fn(
        vm,
        g,
        "postMessage",
        vec![],
        Rc::new(move |vm, _this, args| {
            let data = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            let target_origin = args
                .get(1)
                .copied()
                .filter(|v| !v.is_undefined())
                .map_or_else(|| String::from("*"), |v| vm.to_string(v));
            let payload = js_to_json(vm, data)?;
            bus_pm.borrow_mut().outbox.push_back(PostMessageEnvelope {
                source_ctx: self_id,
                target_ctx: self_id,
                source_origin: src_orig.clone(),
                target_origin,
                payload,
            });
            Ok(JsVal::UNDEFINED)
        }),
    );

    // window.open(url, targetName, features) -> queues popup & returns live WindowProxy
    let bus_open = Rc::clone(bus);
    let src_orig = self_origin.to_owned();
    def_host_fn(
        vm,
        g,
        "open",
        vec![],
        Rc::new(move |vm, _this, args| {
            let url = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
            let features = args
                .get(2)
                .copied()
                .filter(|v| !v.is_nullish())
                .map(|v| vm.to_string(v))
                .unwrap_or_default();
            let noopener = features
                .split(',')
                .any(|f| f.trim().eq_ignore_ascii_case("noopener"));
            let popup_id = {
                let mut b = bus_open.borrow_mut();
                b.next_ctx_id += 1;
                let pid = BrowsingContextId(b.next_ctx_id);
                b.pending_opens.push_back(PendingOpenRequest {
                    opener_ctx: self_id,
                    popup_ctx: pid,
                    url,
                    noopener,
                });
                pid
            };
            if noopener {
                Ok(JsVal::NULL)
            } else {
                let proxy = alloc_window_proxy(vm, self_id, popup_id, &src_orig, &bus_open);
                Ok(JsVal::from_obj(proxy))
            }
        }),
    );

    // window.close()
    let bus_close = Rc::clone(bus);
    def_host_fn(
        vm,
        g,
        "close",
        vec![],
        Rc::new(move |_vm, _this, _args| {
            bus_close.borrow_mut().closed_contexts.insert(self_id, true);
            Ok(JsVal::UNDEFINED)
        }),
    );
}

fn alloc_window_proxy(
    vm: &mut Vm,
    sender_ctx: BrowsingContextId,
    target_ctx: BrowsingContextId,
    sender_origin: &str,
    bus: &Rc<RefCell<SharedGroupBus>>,
) -> ObjId {
    let proxy = vm.heap.alloc_plain(Some(vm.object_proto));
    let is_closed = bus
        .borrow()
        .closed_contexts
        .get(&target_ctx)
        .copied()
        .unwrap_or(false);
    set_prop_val(vm, proxy, "closed", JsVal::from_bool(is_closed));
    let b = Rc::clone(bus);
    let orig = sender_origin.to_owned();
    def_host_fn(
        vm,
        proxy,
        "postMessage",
        vec![],
        Rc::new(move |vm, _this, args| {
            let data = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            let target_origin = args
                .get(1)
                .copied()
                .filter(|v| !v.is_undefined())
                .map_or_else(
                    || Err(VmError::TypeError(String::from("targetOrigin required"))),
                    |v| Ok(vm.to_string(v)),
                )?;
            let payload = js_to_json(vm, data)?;
            b.borrow_mut().outbox.push_back(PostMessageEnvelope {
                source_ctx: sender_ctx,
                target_ctx,
                source_origin: orig.clone(),
                target_origin,
                payload,
            });
            Ok(JsVal::UNDEFINED)
        }),
    );
    proxy
}
