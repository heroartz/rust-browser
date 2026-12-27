//! Custom Elements v1 (`customElements.define`/`get`/`whenDefined`/`upgrade` + `[CEReactions]`)
//! and Web Observers (`MutationObserver` with Microtask Checkpoint delivery, `ResizeObserver`,
//! and `IntersectionObserver` with viewport intersection geometry).

#![allow(clippy::unnecessary_wraps)]

use crate::dom_bridge::{extract_node_id, wrap_node};
use crate::event_loop::{new_pending_promise, promise_resolve_value, resolve_promise};
use crate::heap::{Callable, NativeFn, ObjectPayload};
use crate::value::{JsVal, ObjId};
use crate::vm::{Vm, VmError};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use velo_dom::{NodeId, is_valid_custom_element_name};
use velo_layout::{
    DeterministicTextShaper, Rect, compute_intersection_ratio, compute_layout_with_shaper,
    get_bounding_client_rect,
};
use velo_style::{
    ElementState, MediaContext, OriginStylesheet, StyleOrigin, compute_styles, parse_stylesheet,
};

/// Registered Custom Element class definition.
#[derive(Debug, Clone)]
pub struct CustomElementDef {
    pub ctor: ObjId,
    pub proto: Option<ObjId>,
    pub observed_attributes: Vec<String>,
}

/// Queued `[CEReactions]` lifecycle callback.
#[derive(Debug, Clone)]
pub enum CeReaction {
    Connected(NodeId),
    Disconnected(NodeId),
    AttributeChanged {
        node: NodeId,
        name: String,
        old_value: Option<String>,
        new_value: Option<String>,
    },
}

/// Per-Document Custom Elements registry and reaction queue.
#[derive(Debug, Default)]
pub struct CustomElementRegistryState {
    pub defs: HashMap<String, CustomElementDef>,
    pub when_defined: HashMap<String, Vec<ObjId>>,
    pub upgraded: HashSet<NodeId>,
    pub reactions: Vec<CeReaction>,
}

impl CustomElementRegistryState {
    pub fn collect_roots(&self, roots: &mut Vec<ObjId>) {
        for def in self.defs.values() {
            roots.push(def.ctor);
            if let Some(p) = def.proto {
                roots.push(p);
            }
        }
        for promises in self.when_defined.values() {
            roots.extend(promises.iter().copied());
        }
    }
}

/// Registration options for `MutationObserver.prototype.observe`.
#[derive(Debug, Clone, Default)]
pub struct MutationObserveOptions {
    pub child_list: bool,
    pub attributes: bool,
    pub character_data: bool,
    pub subtree: bool,
    pub attribute_old_value: bool,
    pub character_data_old_value: bool,
    pub attribute_filter: Option<Vec<String>>,
}

/// Recorded DOM mutation delivered in a `MutationObserver` microtask batch.
#[derive(Debug, Clone)]
pub struct MutationRecordData {
    pub kind: &'static str,
    pub target: NodeId,
    pub added: Vec<NodeId>,
    pub removed: Vec<NodeId>,
    pub attr_name: Option<String>,
    pub old_value: Option<String>,
}

/// Live `MutationObserver` instance state.
#[derive(Debug)]
pub struct MutationObserverEntry {
    pub callback: ObjId,
    pub observer_obj: ObjId,
    pub registrations: Vec<(NodeId, MutationObserveOptions)>,
    pub queue: Vec<MutationRecordData>,
}

/// Live `ResizeObserver` instance state.
#[derive(Debug)]
pub struct ResizeObserverEntry {
    pub callback: ObjId,
    pub observer_obj: ObjId,
    pub targets: Vec<NodeId>,
    pub last_sizes: HashMap<NodeId, (f32, f32)>,
}

/// Live `IntersectionObserver` instance state.
#[derive(Debug)]
pub struct IntersectionObserverEntry {
    pub callback: ObjId,
    pub observer_obj: ObjId,
    pub root: Option<NodeId>,
    pub thresholds: Vec<f32>,
    pub targets: Vec<NodeId>,
    pub last_state: HashMap<NodeId, (bool, f32)>,
    pub pending: Vec<IntersectionRecordData>,
}

/// Computed `IntersectionObserverEntry` payload.
#[derive(Debug, Clone, Copy)]
pub struct IntersectionRecordData {
    pub target: NodeId,
    pub is_intersecting: bool,
    pub intersection_ratio: f32,
    pub bounding_rect: Rect,
    pub intersection_rect: Rect,
    pub root_bounds: Rect,
}

fn def_native(vm: &mut Vm, target: ObjId, name: &'static str, func: NativeFn) {
    let fn_obj = vm.heap.alloc(
        Some(vm.function_proto),
        ObjectPayload::Function(Callable::Native { name, func }),
    );
    let key = vm.heap.strings.intern(name);
    vm.heap
        .set_prop_ic(target, key, JsVal::from_obj(fn_obj), None);
}

fn def_ctor(vm: &mut Vm, name: &'static str, proto: ObjId, func: NativeFn) -> ObjId {
    let ctor = vm.heap.alloc(
        Some(vm.function_proto),
        ObjectPayload::Function(Callable::Native { name, func }),
    );
    let pk = vm.heap.strings.intern("prototype");
    let ck = vm.heap.strings.intern("constructor");
    vm.heap.set_prop_ic(ctor, pk, JsVal::from_obj(proto), None);
    vm.heap.set_prop_ic(proto, ck, JsVal::from_obj(ctor), None);
    let gk = vm.heap.strings.intern(name);
    vm.heap
        .set_prop_ic(vm.global, gk, JsVal::from_obj(ctor), None);
    ctor
}

/// Installs `customElements`, `MutationObserver`, `ResizeObserver`, and `IntersectionObserver`.
pub fn install_web_component_builtins(vm: &mut Vm) {
    // customElements global singleton
    let ce_reg = vm.heap.alloc_plain(Some(vm.object_proto));
    def_native(vm, ce_reg, "define", ce_define);
    def_native(vm, ce_reg, "get", ce_get);
    def_native(vm, ce_reg, "whenDefined", ce_when_defined);
    def_native(vm, ce_reg, "upgrade", ce_upgrade);
    let cek = vm.heap.strings.intern("customElements");
    vm.heap
        .set_prop_ic(vm.global, cek, JsVal::from_obj(ce_reg), None);

    // MutationObserver
    def_native(vm, vm.mutation_observer_proto, "observe", mo_observe);
    def_native(vm, vm.mutation_observer_proto, "disconnect", mo_disconnect);
    def_native(
        vm,
        vm.mutation_observer_proto,
        "takeRecords",
        mo_take_records,
    );
    let _ = def_ctor(vm, "MutationObserver", vm.mutation_observer_proto, mo_ctor);

    // ResizeObserver
    def_native(vm, vm.resize_observer_proto, "observe", ro_observe);
    def_native(vm, vm.resize_observer_proto, "unobserve", ro_unobserve);
    def_native(vm, vm.resize_observer_proto, "disconnect", ro_disconnect);
    let _ = def_ctor(vm, "ResizeObserver", vm.resize_observer_proto, ro_ctor);

    // IntersectionObserver
    def_native(vm, vm.intersection_observer_proto, "observe", io_observe);
    def_native(
        vm,
        vm.intersection_observer_proto,
        "unobserve",
        io_unobserve,
    );
    def_native(
        vm,
        vm.intersection_observer_proto,
        "disconnect",
        io_disconnect,
    );
    def_native(
        vm,
        vm.intersection_observer_proto,
        "takeRecords",
        io_take_records,
    );
    let _ = def_ctor(
        vm,
        "IntersectionObserver",
        vm.intersection_observer_proto,
        io_ctor,
    );
}

// =========================================================================
// Custom Elements v1 & `[CEReactions]`
// =========================================================================

fn ce_define(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let name = vm
        .to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED))
        .to_ascii_lowercase();
    if !is_valid_custom_element_name(&name) {
        return Err(VmError::SyntaxError(format!(
            "invalid custom element name `{name}`"
        )));
    }
    let Some(ctor) = args.get(1).copied().and_then(JsVal::as_obj) else {
        return Err(VmError::TypeError(String::from(
            "customElements.define requires a constructor",
        )));
    };
    if vm
        .dom
        .as_ref()
        .is_some_and(|d| d.custom_elements.defs.contains_key(&name))
    {
        return Err(VmError::TypeError(format!(
            "custom element `{name}` is already defined"
        )));
    }

    let proto_key = vm.heap.strings.intern("prototype");
    let proto = vm.heap.get_own(ctor, proto_key).and_then(JsVal::as_obj);

    // Read static `observedAttributes` (array property or static getter/method value)
    let obs_key = vm.heap.strings.intern("observedAttributes");
    let obs_val = vm.get_property(JsVal::from_obj(ctor), obs_key, None)?;
    let observed_attributes = if obs_val.as_obj().is_some() {
        vm.collect_iterable(obs_val)
            .unwrap_or_default()
            .into_iter()
            .map(|v| vm.to_string(v).to_ascii_lowercase())
            .collect()
    } else {
        Vec::new()
    };

    let def = CustomElementDef {
        ctor,
        proto,
        observed_attributes,
    };
    let pending_promises = if let Some(dom) = &mut vm.dom {
        dom.custom_elements.defs.insert(name.clone(), def);
        dom.custom_elements
            .when_defined
            .remove(&name)
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    for pid in pending_promises {
        resolve_promise(vm, pid, JsVal::from_obj(ctor));
    }

    // Upgrade all matching elements currently in the document tree (including shadow roots)
    let root = vm.dom.as_ref().map(|d| d.doc.root);
    if let Some(root_id) = root {
        upgrade_subtree(vm, root_id)?;
    }
    Ok(JsVal::UNDEFINED)
}

fn ce_get(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let name = vm
        .to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED))
        .to_ascii_lowercase();
    let ctor = vm
        .dom
        .as_ref()
        .and_then(|d| d.custom_elements.defs.get(&name))
        .map(|def| JsVal::from_obj(def.ctor));
    Ok(ctor.unwrap_or(JsVal::UNDEFINED))
}

fn ce_when_defined(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let name = vm
        .to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED))
        .to_ascii_lowercase();
    if !is_valid_custom_element_name(&name) {
        return Err(VmError::SyntaxError(format!(
            "invalid custom element name `{name}`"
        )));
    }
    if let Some(ctor) = vm
        .dom
        .as_ref()
        .and_then(|d| d.custom_elements.defs.get(&name))
        .map(|def| def.ctor)
    {
        return Ok(JsVal::from_obj(promise_resolve_value(
            vm,
            JsVal::from_obj(ctor),
        )));
    }
    let promise = new_pending_promise(vm);
    if let Some(dom) = &mut vm.dom {
        dom.custom_elements
            .when_defined
            .entry(name)
            .or_default()
            .push(promise);
    }
    Ok(JsVal::from_obj(promise))
}

fn ce_upgrade(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    if let Some(root) = args.first().copied().and_then(|v| extract_node_id(vm, v)) {
        upgrade_subtree(vm, root)?;
    }
    Ok(JsVal::UNDEFINED)
}

/// Upgrades all matching un-upgraded custom elements in the subtree rooted at `root`.
pub fn upgrade_subtree(vm: &mut Vm, root: NodeId) -> Result<(), VmError> {
    let mut nodes = Vec::new();
    if let Some(dom) = &vm.dom {
        collect_subtree_nodes(&dom.doc, root, &mut nodes);
    }
    for nid in nodes {
        try_upgrade_element(vm, nid)?;
    }
    flush_ce_reactions(vm)
}

fn collect_subtree_nodes(doc: &velo_dom::Document, node: NodeId, out: &mut Vec<NodeId>) {
    out.push(node);
    if let Some(sr) = doc.shadow_root(node) {
        collect_subtree_nodes(doc, sr, out);
    }
    for child in doc.children(node) {
        collect_subtree_nodes(doc, child, out);
    }
}

/// Attempts to upgrade a single element if its tag name is registered in `customElements`.
pub fn try_upgrade_element(vm: &mut Vm, nid: NodeId) -> Result<(), VmError> {
    let upgrade_info = {
        let Some(dom) = &vm.dom else {
            return Ok(());
        };
        if dom.custom_elements.upgraded.contains(&nid) {
            return Ok(());
        }
        let Some(tag) = dom.doc.tag_name(nid) else {
            return Ok(());
        };
        let Some(def) = dom.custom_elements.defs.get(tag) else {
            return Ok(());
        };
        let initial_attrs: Vec<(String, String)> = def
            .observed_attributes
            .iter()
            .filter_map(|attr| {
                dom.doc
                    .get_attribute(nid, attr)
                    .map(|v| (attr.clone(), v.to_owned()))
            })
            .collect();
        let connected = dom.doc.is_connected(nid);
        Some((def.ctor, def.proto, initial_attrs, connected))
    };

    let Some((ctor, proto, initial_attrs, connected)) = upgrade_info else {
        return Ok(());
    };

    let wrapper = wrap_node(vm, nid);
    if let (Some(oid), Some(custom_proto)) = (wrapper.as_obj(), proto)
        && let Some(obj) = vm.heap.get_mut(oid)
    {
        obj.proto = Some(custom_proto);
    }
    if let Some(dom) = &mut vm.dom {
        dom.custom_elements.upgraded.insert(nid);
    }

    // Invoke custom element constructor bound to the existing element wrapper
    let _ = vm.call_value(JsVal::from_obj(ctor), wrapper, &[])?;

    // Queue initial observed attributes & connectedCallback onto `[CEReactions]`
    if let Some(dom) = &mut vm.dom {
        for (name, val) in initial_attrs {
            dom.custom_elements
                .reactions
                .push(CeReaction::AttributeChanged {
                    node: nid,
                    name,
                    old_value: None,
                    new_value: Some(val),
                });
        }
        if connected {
            dom.custom_elements
                .reactions
                .push(CeReaction::Connected(nid));
        }
    }
    Ok(())
}

/// Queues `connectedCallback` (and upgrades if needed) when a subtree becomes connected.
pub fn notify_ce_connected_subtree(vm: &mut Vm, root: NodeId) -> Result<(), VmError> {
    let mut nodes = Vec::new();
    if let Some(dom) = &vm.dom {
        if !dom.doc.is_connected(root) {
            return Ok(());
        }
        collect_subtree_nodes(&dom.doc, root, &mut nodes);
    }
    for nid in nodes {
        let already_upgraded = vm
            .dom
            .as_ref()
            .is_some_and(|d| d.custom_elements.upgraded.contains(&nid));
        if already_upgraded {
            if let Some(dom) = &mut vm.dom {
                dom.custom_elements
                    .reactions
                    .push(CeReaction::Connected(nid));
            }
        } else {
            try_upgrade_element(vm, nid)?;
        }
    }
    flush_ce_reactions(vm)
}

/// Queues `disconnectedCallback` when a previously connected subtree is detached.
pub fn notify_ce_disconnected_subtree(vm: &mut Vm, root: NodeId) -> Result<(), VmError> {
    let mut nodes = Vec::new();
    if let Some(dom) = &vm.dom {
        collect_subtree_nodes(&dom.doc, root, &mut nodes);
    }
    if let Some(dom) = &mut vm.dom {
        for nid in nodes {
            if dom.custom_elements.upgraded.contains(&nid) {
                dom.custom_elements
                    .reactions
                    .push(CeReaction::Disconnected(nid));
            }
        }
    }
    flush_ce_reactions(vm)
}

/// Queues `attributeChangedCallback` if `nid` is an upgraded custom element observing `attr_name`.
pub fn notify_ce_attribute_changed(
    vm: &mut Vm,
    nid: NodeId,
    attr_name: &str,
    old_value: Option<String>,
    new_value: Option<String>,
) -> Result<(), VmError> {
    let observed = vm.dom.as_ref().is_some_and(|dom| {
        if !dom.custom_elements.upgraded.contains(&nid) {
            return false;
        }
        dom.doc
            .tag_name(nid)
            .and_then(|tag| dom.custom_elements.defs.get(tag))
            .is_some_and(|def| {
                def.observed_attributes
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case(attr_name))
            })
    });
    if observed {
        if let Some(dom) = &mut vm.dom {
            dom.custom_elements
                .reactions
                .push(CeReaction::AttributeChanged {
                    node: nid,
                    name: attr_name.to_owned(),
                    old_value,
                    new_value,
                });
        }
        flush_ce_reactions(vm)?;
    }
    Ok(())
}

/// Drains the `[CEReactions]` queue synchronously before returning to script.
pub fn flush_ce_reactions(vm: &mut Vm) -> Result<(), VmError> {
    loop {
        let batch: Vec<CeReaction> = match &mut vm.dom {
            Some(dom) if !dom.custom_elements.reactions.is_empty() => {
                std::mem::take(&mut dom.custom_elements.reactions)
            }
            _ => break,
        };
        for reaction in batch {
            match reaction {
                CeReaction::Connected(nid) => {
                    invoke_ce_callback(vm, nid, "connectedCallback", &[])?;
                }
                CeReaction::Disconnected(nid) => {
                    invoke_ce_callback(vm, nid, "disconnectedCallback", &[])?;
                }
                CeReaction::AttributeChanged {
                    node,
                    name,
                    old_value,
                    new_value,
                } => {
                    let name_val = JsVal::from_str(vm.heap.strings.intern(&name));
                    let old_val = old_value
                        .map_or(JsVal::NULL, |s| JsVal::from_str(vm.heap.strings.intern(&s)));
                    let new_val = new_value
                        .map_or(JsVal::NULL, |s| JsVal::from_str(vm.heap.strings.intern(&s)));
                    invoke_ce_callback(
                        vm,
                        node,
                        "attributeChangedCallback",
                        &[name_val, old_val, new_val],
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn invoke_ce_callback(
    vm: &mut Vm,
    nid: NodeId,
    method_name: &str,
    args: &[JsVal],
) -> Result<(), VmError> {
    let wrapper = wrap_node(vm, nid);
    let key = vm.heap.strings.intern(method_name);
    let method = vm.get_property(wrapper, key, None)?;
    if !method.is_nullish() {
        let _ = vm.call_value(method, wrapper, args)?;
    }
    Ok(())
}

// =========================================================================
// MutationObserver (Microtask Checkpoint delivery)
// =========================================================================

fn mo_ctor(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(cb) = args.first().copied().and_then(JsVal::as_obj) else {
        return Err(VmError::TypeError(String::from(
            "MutationObserver requires a callback function",
        )));
    };
    let idx = vm.dom.as_ref().map_or(0, |d| d.mutation_observers.len());
    let obj = vm.heap.alloc(
        Some(vm.mutation_observer_proto),
        ObjectPayload::MutationObserver(idx),
    );
    if let Some(dom) = &mut vm.dom {
        dom.mutation_observers.push(MutationObserverEntry {
            callback: cb,
            observer_obj: obj,
            registrations: Vec::new(),
            queue: Vec::new(),
        });
    }
    Ok(JsVal::from_obj(obj))
}

fn mo_observe(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(obs_idx) = this
        .as_obj()
        .and_then(|o| vm.heap.get(o))
        .and_then(|h| match h.payload {
            ObjectPayload::MutationObserver(i) => Some(i),
            _ => None,
        })
    else {
        return Err(VmError::TypeError(String::from(
            "observe called on non-MutationObserver",
        )));
    };
    let Some(target) = args.first().copied().and_then(|v| extract_node_id(vm, v)) else {
        return Err(VmError::TypeError(String::from(
            "MutationObserver.observe requires a DOM Node target",
        )));
    };

    let mut opts = MutationObserveOptions::default();
    if let Some(init_val) = args.get(1).copied()
        && init_val.as_obj().is_some()
    {
        let read_bool = |vm: &mut Vm, name: &str| -> bool {
            let k = vm.heap.strings.intern(name);
            vm.get_property(init_val, k, None)
                .is_ok_and(|v| vm.is_truthy(v))
        };
        opts.child_list = read_bool(vm, "childList");
        opts.attributes = read_bool(vm, "attributes");
        opts.character_data = read_bool(vm, "characterData");
        opts.subtree = read_bool(vm, "subtree");
        opts.attribute_old_value = read_bool(vm, "attributeOldValue");
        opts.character_data_old_value = read_bool(vm, "characterDataOldValue");
        if opts.attribute_old_value {
            opts.attributes = true;
        }
        if opts.character_data_old_value {
            opts.character_data = true;
        }
        let af_k = vm.heap.strings.intern("attributeFilter");
        if let Ok(af_val) = vm.get_property(init_val, af_k, None)
            && af_val.as_obj().is_some()
        {
            opts.attributes = true;
            opts.attribute_filter = Some(
                vm.collect_iterable(af_val)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|v| vm.to_string(v).to_ascii_lowercase())
                    .collect(),
            );
        }
    }

    if let Some(dom) = &mut vm.dom
        && let Some(entry) = dom.mutation_observers.get_mut(obs_idx)
    {
        if let Some((_, existing)) = entry.registrations.iter_mut().find(|(t, _)| *t == target) {
            *existing = opts;
        } else {
            entry.registrations.push((target, opts));
        }
    }
    Ok(JsVal::UNDEFINED)
}

fn mo_disconnect(vm: &mut Vm, this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    if let Some(obs_idx) =
        this.as_obj()
            .and_then(|o| vm.heap.get(o))
            .and_then(|h| match h.payload {
                ObjectPayload::MutationObserver(i) => Some(i),
                _ => None,
            })
        && let Some(dom) = &mut vm.dom
        && let Some(entry) = dom.mutation_observers.get_mut(obs_idx)
    {
        entry.registrations.clear();
        entry.queue.clear();
    }
    Ok(JsVal::UNDEFINED)
}

fn mo_take_records(vm: &mut Vm, this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(obs_idx) = this
        .as_obj()
        .and_then(|o| vm.heap.get(o))
        .and_then(|h| match h.payload {
            ObjectPayload::MutationObserver(i) => Some(i),
            _ => None,
        })
    else {
        return Ok(JsVal::from_obj(
            vm.heap.alloc_array(Some(vm.array_proto), Vec::new()),
        ));
    };
    let records = vm
        .dom
        .as_mut()
        .and_then(|d| d.mutation_observers.get_mut(obs_idx))
        .map(|e| std::mem::take(&mut e.queue))
        .unwrap_or_default();
    Ok(records_to_js_array(vm, records))
}

/// Records a DOM mutation into matching `MutationObserver` queues and schedules
/// a Microtask Checkpoint delivery if not already queued.
pub fn record_mutation(vm: &mut Vm, record: &MutationRecordData) {
    let should_schedule = {
        let Some(dom) = &mut vm.dom else {
            return;
        };
        if dom.mutation_observers.is_empty() {
            return;
        }

        // Collect inclusive ancestors within the same tree (without crossing ShadowRoot unless observed)
        let mut ancestors = vec![record.target];
        let mut cur = dom.doc.node(record.target).parent;
        while let Some(p) = cur {
            ancestors.push(p);
            cur = dom.doc.node(p).parent;
        }

        let mut any_queued = false;
        for obs in &mut dom.mutation_observers {
            let mut matched_opts: Option<&MutationObserveOptions> = None;
            for (reg_target, opts) in &obs.registrations {
                let is_target = *reg_target == record.target;
                let in_subtree = opts.subtree && ancestors.contains(reg_target);
                if !is_target && !in_subtree {
                    continue;
                }
                let kind_ok = match record.kind {
                    "childList" => opts.child_list,
                    "attributes" => {
                        opts.attributes
                            && opts.attribute_filter.as_ref().is_none_or(|f| {
                                record
                                    .attr_name
                                    .as_deref()
                                    .is_some_and(|n| f.iter().any(|x| x == n))
                            })
                    }
                    "characterData" => opts.character_data,
                    _ => false,
                };
                if kind_ok {
                    matched_opts = Some(opts);
                    break;
                }
            }

            if let Some(opts) = matched_opts {
                let mut cloned = record.clone();
                if (cloned.kind == "attributes" && !opts.attribute_old_value)
                    || (cloned.kind == "characterData" && !opts.character_data_old_value)
                {
                    cloned.old_value = None;
                }
                obs.queue.push(cloned);
                any_queued = true;
            }
        }

        if any_queued && !dom.mutation_delivery_scheduled {
            dom.mutation_delivery_scheduled = true;
            true
        } else {
            false
        }
    };

    if should_schedule {
        let deliver_fn = vm.heap.alloc_host_closure(
            Some(vm.function_proto),
            "deliver_mutation_observers",
            Vec::new(),
            Rc::new(|vm, _this, _args| {
                deliver_mutation_observers(vm)?;
                Ok(JsVal::UNDEFINED)
            }),
        );
        vm.event_loop
            .enqueue_microtask(JsVal::from_obj(deliver_fn), Vec::new());
    }
}

fn deliver_mutation_observers(vm: &mut Vm) -> Result<(), VmError> {
    let deliveries: Vec<(ObjId, ObjId, Vec<MutationRecordData>)> = {
        let Some(dom) = &mut vm.dom else {
            return Ok(());
        };
        dom.mutation_delivery_scheduled = false;
        dom.mutation_observers
            .iter_mut()
            .filter_map(|obs| {
                if obs.queue.is_empty() {
                    None
                } else {
                    Some((
                        obs.callback,
                        obs.observer_obj,
                        std::mem::take(&mut obs.queue),
                    ))
                }
            })
            .collect()
    };

    for (cb, obs_obj, records) in deliveries {
        let arr = records_to_js_array(vm, records);
        let _ = vm.call_value(
            JsVal::from_obj(cb),
            JsVal::from_obj(obs_obj),
            &[arr, JsVal::from_obj(obs_obj)],
        )?;
    }
    Ok(())
}

fn records_to_js_array(vm: &mut Vm, records: Vec<MutationRecordData>) -> JsVal {
    let k_type = vm.heap.strings.intern("type");
    let k_target = vm.heap.strings.intern("target");
    let k_added = vm.heap.strings.intern("addedNodes");
    let k_removed = vm.heap.strings.intern("removedNodes");
    let k_attr = vm.heap.strings.intern("attributeName");
    let k_old = vm.heap.strings.intern("oldValue");

    let mut js_records = Vec::with_capacity(records.len());
    for r in records {
        let obj = vm.heap.alloc_plain(Some(vm.object_proto));
        let tv = vm.heap.strings.intern(r.kind);
        let target_v = wrap_node(vm, r.target);
        let added_vals: Vec<JsVal> = r.added.into_iter().map(|n| wrap_node(vm, n)).collect();
        let removed_vals: Vec<JsVal> = r.removed.into_iter().map(|n| wrap_node(vm, n)).collect();
        let added_arr = vm.heap.alloc_array(Some(vm.array_proto), added_vals);
        let removed_arr = vm.heap.alloc_array(Some(vm.array_proto), removed_vals);
        let attr_v = r
            .attr_name
            .map_or(JsVal::NULL, |s| JsVal::from_str(vm.heap.strings.intern(&s)));
        let old_v = r
            .old_value
            .map_or(JsVal::NULL, |s| JsVal::from_str(vm.heap.strings.intern(&s)));

        vm.heap.set_prop_ic(obj, k_type, JsVal::from_str(tv), None);
        vm.heap.set_prop_ic(obj, k_target, target_v, None);
        vm.heap
            .set_prop_ic(obj, k_added, JsVal::from_obj(added_arr), None);
        vm.heap
            .set_prop_ic(obj, k_removed, JsVal::from_obj(removed_arr), None);
        vm.heap.set_prop_ic(obj, k_attr, attr_v, None);
        vm.heap.set_prop_ic(obj, k_old, old_v, None);
        js_records.push(JsVal::from_obj(obj));
    }
    JsVal::from_obj(vm.heap.alloc_array(Some(vm.array_proto), js_records))
}

// =========================================================================
// ResizeObserver & IntersectionObserver (layout-backed viewport calculation)
// =========================================================================

fn ro_ctor(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(cb) = args.first().copied().and_then(JsVal::as_obj) else {
        return Err(VmError::TypeError(String::from(
            "ResizeObserver requires a callback function",
        )));
    };
    let idx = vm.dom.as_ref().map_or(0, |d| d.resize_observers.len());
    let obj = vm.heap.alloc(
        Some(vm.resize_observer_proto),
        ObjectPayload::ResizeObserver(idx),
    );
    if let Some(dom) = &mut vm.dom {
        dom.resize_observers.push(ResizeObserverEntry {
            callback: cb,
            observer_obj: obj,
            targets: Vec::new(),
            last_sizes: HashMap::new(),
        });
    }
    Ok(JsVal::from_obj(obj))
}

fn ro_observe(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(idx) = this
        .as_obj()
        .and_then(|o| vm.heap.get(o))
        .and_then(|h| match h.payload {
            ObjectPayload::ResizeObserver(i) => Some(i),
            _ => None,
        })
    else {
        return Ok(JsVal::UNDEFINED);
    };
    if let Some(target) = args.first().copied().and_then(|v| extract_node_id(vm, v))
        && let Some(dom) = &mut vm.dom
        && let Some(obs) = dom.resize_observers.get_mut(idx)
        && !obs.targets.contains(&target)
    {
        obs.targets.push(target);
    }
    Ok(JsVal::UNDEFINED)
}

fn ro_unobserve(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(idx) = this
        .as_obj()
        .and_then(|o| vm.heap.get(o))
        .and_then(|h| match h.payload {
            ObjectPayload::ResizeObserver(i) => Some(i),
            _ => None,
        })
    else {
        return Ok(JsVal::UNDEFINED);
    };
    if let Some(target) = args.first().copied().and_then(|v| extract_node_id(vm, v))
        && let Some(dom) = &mut vm.dom
        && let Some(obs) = dom.resize_observers.get_mut(idx)
    {
        obs.targets.retain(|&t| t != target);
        obs.last_sizes.remove(&target);
    }
    Ok(JsVal::UNDEFINED)
}

fn ro_disconnect(vm: &mut Vm, this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    if let Some(idx) = this
        .as_obj()
        .and_then(|o| vm.heap.get(o))
        .and_then(|h| match h.payload {
            ObjectPayload::ResizeObserver(i) => Some(i),
            _ => None,
        })
        && let Some(dom) = &mut vm.dom
        && let Some(obs) = dom.resize_observers.get_mut(idx)
    {
        obs.targets.clear();
        obs.last_sizes.clear();
    }
    Ok(JsVal::UNDEFINED)
}

fn io_ctor(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(cb) = args.first().copied().and_then(JsVal::as_obj) else {
        return Err(VmError::TypeError(String::from(
            "IntersectionObserver requires a callback function",
        )));
    };
    let mut root = None;
    let mut thresholds = vec![0.0_f32];
    if let Some(init_val) = args.get(1).copied()
        && init_val.as_obj().is_some()
    {
        let rk = vm.heap.strings.intern("root");
        if let Ok(rv) = vm.get_property(init_val, rk, None) {
            root = extract_node_id(vm, rv);
        }
        let tk = vm.heap.strings.intern("threshold");
        if let Ok(tv) = vm.get_property(init_val, tk, None)
            && !tv.is_nullish()
        {
            if tv.as_obj().is_some() {
                let list: Vec<f32> = vm
                    .collect_iterable(tv)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|v| (vm.to_number(v) as f32).clamp(0.0, 1.0))
                    .collect();
                if !list.is_empty() {
                    thresholds = list;
                }
            } else if let Some(n) = tv.as_number() {
                thresholds = vec![(n as f32).clamp(0.0, 1.0)];
            }
        }
    }

    let idx = vm
        .dom
        .as_ref()
        .map_or(0, |d| d.intersection_observers.len());
    let obj = vm.heap.alloc(
        Some(vm.intersection_observer_proto),
        ObjectPayload::IntersectionObserver(idx),
    );
    if let Some(dom) = &mut vm.dom {
        dom.intersection_observers.push(IntersectionObserverEntry {
            callback: cb,
            observer_obj: obj,
            root,
            thresholds,
            targets: Vec::new(),
            last_state: HashMap::new(),
            pending: Vec::new(),
        });
    }
    Ok(JsVal::from_obj(obj))
}

fn io_observe(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(idx) = this
        .as_obj()
        .and_then(|o| vm.heap.get(o))
        .and_then(|h| match h.payload {
            ObjectPayload::IntersectionObserver(i) => Some(i),
            _ => None,
        })
    else {
        return Ok(JsVal::UNDEFINED);
    };
    if let Some(target) = args.first().copied().and_then(|v| extract_node_id(vm, v))
        && let Some(dom) = &mut vm.dom
        && let Some(obs) = dom.intersection_observers.get_mut(idx)
        && !obs.targets.contains(&target)
    {
        obs.targets.push(target);
    }
    Ok(JsVal::UNDEFINED)
}

fn io_unobserve(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(idx) = this
        .as_obj()
        .and_then(|o| vm.heap.get(o))
        .and_then(|h| match h.payload {
            ObjectPayload::IntersectionObserver(i) => Some(i),
            _ => None,
        })
    else {
        return Ok(JsVal::UNDEFINED);
    };
    if let Some(target) = args.first().copied().and_then(|v| extract_node_id(vm, v))
        && let Some(dom) = &mut vm.dom
        && let Some(obs) = dom.intersection_observers.get_mut(idx)
    {
        obs.targets.retain(|&t| t != target);
        obs.last_state.remove(&target);
    }
    Ok(JsVal::UNDEFINED)
}

fn io_disconnect(vm: &mut Vm, this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    if let Some(idx) = this
        .as_obj()
        .and_then(|o| vm.heap.get(o))
        .and_then(|h| match h.payload {
            ObjectPayload::IntersectionObserver(i) => Some(i),
            _ => None,
        })
        && let Some(dom) = &mut vm.dom
        && let Some(obs) = dom.intersection_observers.get_mut(idx)
    {
        obs.targets.clear();
        obs.last_state.clear();
        obs.pending.clear();
    }
    Ok(JsVal::UNDEFINED)
}

fn io_take_records(vm: &mut Vm, this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(idx) = this
        .as_obj()
        .and_then(|o| vm.heap.get(o))
        .and_then(|h| match h.payload {
            ObjectPayload::IntersectionObserver(i) => Some(i),
            _ => None,
        })
    else {
        return Ok(JsVal::from_obj(
            vm.heap.alloc_array(Some(vm.array_proto), Vec::new()),
        ));
    };
    let recs = vm
        .dom
        .as_mut()
        .and_then(|d| d.intersection_observers.get_mut(idx))
        .map(|o| std::mem::take(&mut o.pending))
        .unwrap_or_default();
    Ok(intersection_records_to_js_array(vm, recs))
}

/// Computes live layout geometry for the attached `Document` (including `<style>` blocks and
/// Shadow DOM flat tree) and delivers changed `ResizeObserver` and `IntersectionObserver` entries.
pub fn flush_layout_observers(
    vm: &mut Vm,
    viewport_width: f32,
    viewport_height: f32,
    scroll_x: f32,
    scroll_y: f32,
) -> Result<(), VmError> {
    let rects = compute_document_rects(vm, viewport_width, viewport_height, scroll_x, scroll_y);
    let viewport = Rect::new(0.0, 0.0, viewport_width, viewport_height);
    deliver_resize_observers(vm, &rects)?;
    deliver_intersection_observers(vm, viewport, &rects)?;
    Ok(())
}

/// Computes viewport-relative bounding rects for every laid-out element in the attached `Document`.
#[must_use]
pub fn compute_document_rects(
    vm: &Vm,
    viewport_width: f32,
    viewport_height: f32,
    scroll_x: f32,
    scroll_y: f32,
) -> HashMap<NodeId, Rect> {
    let Some(dom) = &vm.dom else {
        return HashMap::new();
    };
    let mut sheets = Vec::new();
    for style_node in dom.doc.find_all_tags(dom.doc.root, "style") {
        let css = dom.doc.text_content(style_node);
        sheets.push(OriginStylesheet {
            origin: StyleOrigin::Author,
            sheet: parse_stylesheet(&css),
        });
    }
    let media = MediaContext {
        viewport_width,
        viewport_height,
        prefers_dark: false,
    };
    let states: HashMap<NodeId, ElementState> = HashMap::new();
    let styles = compute_styles(&dom.doc, &sheets, media, &states);
    let layout = compute_layout_with_shaper(
        &dom.doc,
        &styles,
        viewport_width,
        viewport_height,
        scroll_x,
        scroll_y,
        &DeterministicTextShaper,
    );
    let mut out = HashMap::new();
    for &nid in layout.node_to_box.keys() {
        if let Some(r) = get_bounding_client_rect(&layout, nid) {
            out.insert(nid, r);
        }
    }
    out
}

type ResizeDeliveryBatch = (ObjId, ObjId, Vec<(NodeId, Rect)>);

/// Delivers `ResizeObserver` notifications for any observed target whose size changed.
pub fn deliver_resize_observers<S: std::hash::BuildHasher>(
    vm: &mut Vm,
    rects: &HashMap<NodeId, Rect, S>,
) -> Result<(), VmError> {
    let batches: Vec<ResizeDeliveryBatch> = {
        let Some(dom) = &mut vm.dom else {
            return Ok(());
        };
        let mut out = Vec::new();
        for obs in &mut dom.resize_observers {
            let mut changed = Vec::new();
            for &target in &obs.targets {
                let rect = rects.get(&target).copied().unwrap_or_default();
                let size = (rect.width, rect.height);
                let prev = obs.last_sizes.get(&target).copied();
                let diff = prev.is_none_or(|(pw, ph)| {
                    (pw - size.0).abs() > 0.25 || (ph - size.1).abs() > 0.25
                });
                if diff {
                    obs.last_sizes.insert(target, size);
                    changed.push((target, rect));
                }
            }
            if !changed.is_empty() {
                out.push((obs.callback, obs.observer_obj, changed));
            }
        }
        out
    };

    for (cb, obs_obj, entries) in batches {
        let mut js_entries = Vec::with_capacity(entries.len());
        let k_target = vm.heap.strings.intern("target");
        let k_rect = vm.heap.strings.intern("contentRect");
        for (nid, rect) in entries {
            let entry = vm.heap.alloc_plain(Some(vm.object_proto));
            let target_val = wrap_node(vm, nid);
            let rect_obj = rect_to_js_obj(vm, rect);
            vm.heap.set_prop_ic(entry, k_target, target_val, None);
            vm.heap.set_prop_ic(entry, k_rect, rect_obj, None);
            js_entries.push(JsVal::from_obj(entry));
        }
        let arr = vm.heap.alloc_array(Some(vm.array_proto), js_entries);
        let _ = vm.call_value(
            JsVal::from_obj(cb),
            JsVal::from_obj(obs_obj),
            &[JsVal::from_obj(arr), JsVal::from_obj(obs_obj)],
        )?;
    }
    Ok(())
}

/// Delivers `IntersectionObserver` notifications for targets whose viewport/root intersection changed.
pub fn deliver_intersection_observers<S: std::hash::BuildHasher>(
    vm: &mut Vm,
    viewport: Rect,
    rects: &HashMap<NodeId, Rect, S>,
) -> Result<(), VmError> {
    let batches: Vec<(ObjId, ObjId, Vec<IntersectionRecordData>)> = {
        let Some(dom) = &mut vm.dom else {
            return Ok(());
        };
        let mut out = Vec::new();
        for obs in &mut dom.intersection_observers {
            let root_rect = obs
                .root
                .and_then(|r| rects.get(&r).copied())
                .unwrap_or(viewport);
            let mut changed = Vec::new();
            for &target in &obs.targets {
                let target_rect = rects.get(&target).copied().unwrap_or_default();
                let (is_inter, inter_rect, ratio) =
                    compute_intersection_ratio(target_rect, root_rect);
                let prev = obs.last_state.get(&target).copied();
                let crossed = match prev {
                    None => true,
                    Some((was_inter, prev_ratio)) => {
                        was_inter != is_inter
                            || obs.thresholds.iter().any(|&t| {
                                (prev_ratio < t && ratio >= t) || (prev_ratio >= t && ratio < t)
                            })
                    }
                };
                if crossed {
                    obs.last_state.insert(target, (is_inter, ratio));
                    changed.push(IntersectionRecordData {
                        target,
                        is_intersecting: is_inter,
                        intersection_ratio: ratio,
                        bounding_rect: target_rect,
                        intersection_rect: inter_rect,
                        root_bounds: root_rect,
                    });
                }
            }
            if !changed.is_empty() {
                out.push((obs.callback, obs.observer_obj, changed));
            }
        }
        out
    };

    for (cb, obs_obj, entries) in batches {
        let arr = intersection_records_to_js_array(vm, entries);
        let _ = vm.call_value(
            JsVal::from_obj(cb),
            JsVal::from_obj(obs_obj),
            &[arr, JsVal::from_obj(obs_obj)],
        )?;
    }
    Ok(())
}

fn intersection_records_to_js_array(vm: &mut Vm, entries: Vec<IntersectionRecordData>) -> JsVal {
    let k_target = vm.heap.strings.intern("target");
    let k_is = vm.heap.strings.intern("isIntersecting");
    let k_ratio = vm.heap.strings.intern("intersectionRatio");
    let k_bcr = vm.heap.strings.intern("boundingClientRect");
    let k_ir = vm.heap.strings.intern("intersectionRect");
    let k_rb = vm.heap.strings.intern("rootBounds");

    let mut js_entries = Vec::with_capacity(entries.len());
    for e in entries {
        let obj = vm.heap.alloc_plain(Some(vm.object_proto));
        let tv = wrap_node(vm, e.target);
        let bcr = rect_to_js_obj(vm, e.bounding_rect);
        let ir = rect_to_js_obj(vm, e.intersection_rect);
        let rb = rect_to_js_obj(vm, e.root_bounds);
        vm.heap.set_prop_ic(obj, k_target, tv, None);
        vm.heap
            .set_prop_ic(obj, k_is, JsVal::from_bool(e.is_intersecting), None);
        vm.heap.set_prop_ic(
            obj,
            k_ratio,
            JsVal::from_f64(f64::from(e.intersection_ratio)),
            None,
        );
        vm.heap.set_prop_ic(obj, k_bcr, bcr, None);
        vm.heap.set_prop_ic(obj, k_ir, ir, None);
        vm.heap.set_prop_ic(obj, k_rb, rb, None);
        js_entries.push(JsVal::from_obj(obj));
    }
    JsVal::from_obj(vm.heap.alloc_array(Some(vm.array_proto), js_entries))
}

/// Converts a `velo_layout::Rect` into a DOMRect-compatible plain JS object.
pub fn rect_to_js_obj(vm: &mut Vm, r: Rect) -> JsVal {
    let obj = vm.heap.alloc_plain(Some(vm.object_proto));
    for (name, val) in [
        ("x", r.x),
        ("y", r.y),
        ("width", r.width),
        ("height", r.height),
        ("top", r.y),
        ("left", r.x),
        ("right", r.x + r.width),
        ("bottom", r.y + r.height),
    ] {
        let k = vm.heap.strings.intern(name);
        vm.heap
            .set_prop_ic(obj, k, JsVal::from_f64(f64::from(val)), None);
    }
    JsVal::from_obj(obj)
}
