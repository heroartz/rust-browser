//! WebIDL DOM Bridge connecting `velo-js` objects to `velo-dom::Document` without
//! introducing `Rc<RefCell<Node>>` reference cycles:
//! - Inheritance chain: `EventTarget` -> `Node` -> `Element` -> `HTMLElement` (+ `Document`, `ShadowRoot`)
//! - Shadow DOM v1 (`attachShadow`, `shadowRoot`, `host`, `mode`, `<slot>` `assignedNodes`/`assignedElements`,
//!   `slotchange`, event retargeting, `composedPath()`)
//! - DOM queries via `velo-style` selector engine (`getElementById`, `querySelector`, `querySelectorAll`)
//! - Mutations wired to `MutationObserver` microtask delivery and Custom Elements `[CEReactions]`
//! - Live form control state (`value`, `checked`, `selectedIndex`, `disabled`, `name`, `type`) and `contentEditable`.

#![allow(clippy::unnecessary_wraps)]

use crate::editing_bridge::{create_range_obj, get_editing_property, global_get_selection};
use crate::heap::{Callable, NativeFn, ObjectPayload};
use crate::value::{JsVal, ObjId, StrId};
use crate::vm::{Vm, VmError};
use crate::web_components::{
    CustomElementRegistryState, IntersectionObserverEntry, MutationObserverEntry,
    MutationRecordData, ResizeObserverEntry, compute_document_rects, notify_ce_attribute_changed,
    notify_ce_connected_subtree, notify_ce_disconnected_subtree, record_mutation, rect_to_js_obj,
    try_upgrade_element,
};
use std::collections::HashMap;
use velo_dom::{
    Document, DomRange, DomSelection, Namespace, NodeData, NodeId, ShadowRootMode, parse_fragment,
};
use velo_style::{
    AncestorBloom, ElementState, ShadowContext, matches_selector, parse_selector_list,
};

/// Live DOM bridge state attached to a `Vm` realm.
pub struct DomBridgeState {
    pub doc: Document,
    pub dirty: bool,
    pub wrappers: HashMap<NodeId, ObjId>,
    pub listeners: HashMap<(NodeId, String), Vec<ObjId>>,
    pub doc_obj: ObjId,
    pub custom_elements: CustomElementRegistryState,
    pub mutation_observers: Vec<MutationObserverEntry>,
    pub mutation_delivery_scheduled: bool,
    pub resize_observers: Vec<ResizeObserverEntry>,
    pub intersection_observers: Vec<IntersectionObserverEntry>,
    pub selection: DomSelection,
    pub active_composition: Option<(NodeId, usize, usize)>,
}

impl DomBridgeState {
    pub fn collect_roots(&self, roots: &mut Vec<ObjId>) {
        roots.push(self.doc_obj);
        roots.extend(self.wrappers.values().copied());
        for list in self.listeners.values() {
            roots.extend(list.iter().copied());
        }
        self.custom_elements.collect_roots(roots);
        for mo in &self.mutation_observers {
            roots.push(mo.callback);
            roots.push(mo.observer_obj);
        }
        for ro in &self.resize_observers {
            roots.push(ro.callback);
            roots.push(ro.observer_obj);
        }
        for io in &self.intersection_observers {
            roots.push(io.callback);
            roots.push(io.observer_obj);
        }
    }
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

fn def_iface_ctor(vm: &mut Vm, name: &'static str, proto: ObjId, func: NativeFn) -> ObjId {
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

/// Installs the WebIDL DOM prototype chain (`EventTarget -> Node -> Element -> HTMLElement`,
/// `Document`, `ShadowRoot`, `Event`, `CustomEvent`, and `window === globalThis`) onto `vm`.
pub fn install_dom_builtins(vm: &mut Vm) {
    // EventTarget.prototype
    def_native(
        vm,
        vm.event_target_proto,
        "addEventListener",
        et_add_event_listener,
    );
    def_native(
        vm,
        vm.event_target_proto,
        "removeEventListener",
        et_remove_event_listener,
    );
    def_native(
        vm,
        vm.event_target_proto,
        "dispatchEvent",
        et_dispatch_event,
    );

    // Node.prototype (inherits EventTarget.prototype)
    def_native(vm, vm.node_proto, "appendChild", node_append_child);
    def_native(vm, vm.node_proto, "removeChild", node_remove_child);
    def_native(vm, vm.node_proto, "remove", node_remove);

    // Element.prototype (inherits Node.prototype)
    def_native(vm, vm.element_proto, "setAttribute", elem_set_attribute);
    def_native(vm, vm.element_proto, "getAttribute", elem_get_attribute);
    def_native(
        vm,
        vm.element_proto,
        "removeAttribute",
        elem_remove_attribute,
    );
    def_native(vm, vm.element_proto, "hasAttribute", elem_has_attribute);
    def_native(vm, vm.element_proto, "querySelector", elem_query_selector);
    def_native(
        vm,
        vm.element_proto,
        "querySelectorAll",
        elem_query_selector_all,
    );
    def_native(vm, vm.element_proto, "attachShadow", elem_attach_shadow);
    def_native(vm, vm.element_proto, "assignedNodes", slot_assigned_nodes);
    def_native(
        vm,
        vm.element_proto,
        "assignedElements",
        slot_assigned_elements,
    );
    def_native(
        vm,
        vm.element_proto,
        "getBoundingClientRect",
        elem_get_bounding_client_rect,
    );

    // ShadowRoot.prototype (inherits Node.prototype)
    def_native(
        vm,
        vm.shadow_root_proto,
        "querySelector",
        elem_query_selector,
    );
    def_native(
        vm,
        vm.shadow_root_proto,
        "querySelectorAll",
        elem_query_selector_all,
    );
    def_native(
        vm,
        vm.shadow_root_proto,
        "getElementById",
        shadow_get_element_by_id,
    );

    // Document.prototype (inherits Node.prototype)
    def_native(
        vm,
        vm.document_proto,
        "getElementById",
        doc_get_element_by_id,
    );
    def_native(vm, vm.document_proto, "querySelector", doc_query_selector);
    def_native(
        vm,
        vm.document_proto,
        "querySelectorAll",
        doc_query_selector_all,
    );
    def_native(vm, vm.document_proto, "createElement", doc_create_element);
    def_native(
        vm,
        vm.document_proto,
        "createTextNode",
        doc_create_text_node,
    );
    def_native(vm, vm.document_proto, "createRange", doc_create_range);
    def_native(vm, vm.document_proto, "getSelection", global_get_selection);

    // classList prototype
    def_native(vm, vm.classlist_proto, "add", classlist_add);
    def_native(vm, vm.classlist_proto, "remove", classlist_remove);
    def_native(vm, vm.classlist_proto, "toggle", classlist_toggle);
    def_native(vm, vm.classlist_proto, "contains", classlist_contains);

    // Event.prototype
    def_native(vm, vm.event_proto, "preventDefault", event_prevent_default);
    def_native(
        vm,
        vm.event_proto,
        "stopPropagation",
        event_stop_propagation,
    );
    def_native(vm, vm.event_proto, "composedPath", event_composed_path);

    // Interface constructors (`HTMLElement` allows `class MyEl extends HTMLElement { constructor() { super(); } }`)
    let _ = def_iface_ctor(vm, "EventTarget", vm.event_target_proto, illegal_ctor);
    let _ = def_iface_ctor(vm, "Node", vm.node_proto, illegal_ctor);
    let _ = def_iface_ctor(vm, "Element", vm.element_proto, illegal_ctor);
    let _ = def_iface_ctor(vm, "HTMLElement", vm.html_element_proto, html_element_ctor);
    let _ = def_iface_ctor(vm, "Document", vm.document_proto, illegal_ctor);
    let _ = def_iface_ctor(vm, "ShadowRoot", vm.shadow_root_proto, illegal_ctor);
    let _ = def_iface_ctor(vm, "Event", vm.event_proto, event_ctor);
    let _ = def_iface_ctor(vm, "CustomEvent", vm.event_proto, custom_event_ctor);

    // Expose `window` and `globalThis`
    let wk = vm.heap.strings.intern("window");
    let gtk = vm.heap.strings.intern("globalThis");
    vm.heap
        .set_prop_ic(vm.global, wk, JsVal::from_obj(vm.global), None);
    vm.heap
        .set_prop_ic(vm.global, gtk, JsVal::from_obj(vm.global), None);
}

/// Attaches a `velo-dom::Document` to `vm` and installs the live `document` global.
pub fn attach_document(vm: &mut Vm, doc: Document) {
    let doc_obj = vm
        .heap
        .alloc(Some(vm.document_proto), ObjectPayload::DomDocument);
    let dk = vm.heap.strings.intern("document");
    vm.heap
        .set_prop_ic(vm.global, dk, JsVal::from_obj(doc_obj), None);

    vm.dom = Some(DomBridgeState {
        doc,
        dirty: false,
        wrappers: HashMap::new(),
        listeners: HashMap::new(),
        doc_obj,
        custom_elements: CustomElementRegistryState::default(),
        mutation_observers: Vec::new(),
        mutation_delivery_scheduled: false,
        resize_observers: Vec::new(),
        intersection_observers: Vec::new(),
        selection: DomSelection::default(),
        active_composition: None,
    });
}

/// Returns (or creates and caches) the JS wrapper `ObjId` for a DOM `NodeId`.
pub fn wrap_node(vm: &mut Vm, nid: NodeId) -> JsVal {
    if let Some(dom) = &vm.dom {
        if nid == dom.doc.root {
            return JsVal::from_obj(dom.doc_obj);
        }
        if let Some(&existing) = dom.wrappers.get(&nid) {
            return JsVal::from_obj(existing);
        }
    }

    let proto = vm
        .dom
        .as_ref()
        .map_or(vm.node_proto, |dom| match &dom.doc.node(nid).data {
            NodeData::Element(el) if el.namespace == Namespace::Html => vm.html_element_proto,
            NodeData::Element(_) => vm.element_proto,
            NodeData::ShadowRoot(_) => vm.shadow_root_proto,
            NodeData::Document => vm.document_proto,
            _ => vm.node_proto,
        });
    let obj = vm.heap.alloc(Some(proto), ObjectPayload::DomNode(nid));
    if let Some(dom) = &mut vm.dom {
        dom.wrappers.insert(nid, obj);
    }
    JsVal::from_obj(obj)
}

pub(crate) fn extract_node_id(vm: &Vm, val: JsVal) -> Option<NodeId> {
    let oid = val.as_obj()?;
    match vm.heap.get(oid)?.payload {
        ObjectPayload::DomNode(nid) => Some(nid),
        ObjectPayload::DomDocument => vm.dom.as_ref().map(|d| d.doc.root),
        _ => None,
    }
}

/// Intercepts live WebIDL property reads on DOM, Range, Selection, and DataTransfer objects.
pub fn get_dom_property(vm: &mut Vm, oid: ObjId, key: StrId) -> Option<Result<JsVal, VmError>> {
    if let Some(res) = get_editing_property(vm, oid, key) {
        return Some(res);
    }

    let payload = match vm.heap.get(oid).map(|o| &o.payload) {
        Some(ObjectPayload::DomDocument) => DomTarget::Doc,
        Some(ObjectPayload::DomNode(nid)) => DomTarget::Node(*nid),
        Some(ObjectPayload::DomStyle(nid)) => DomTarget::Style(*nid),
        _ => return None,
    };
    let prop = vm.heap.strings.get(key).to_owned();

    match payload {
        DomTarget::Doc => match prop.as_str() {
            "body" => {
                let body = vm
                    .dom
                    .as_ref()
                    .and_then(|d| d.doc.find_first_tag(d.doc.root, "body"));
                Some(Ok(body.map_or(JsVal::NULL, |id| wrap_node(vm, id))))
            }
            "documentElement" => {
                let html = vm
                    .dom
                    .as_ref()
                    .and_then(|d| d.doc.find_first_tag(d.doc.root, "html"));
                Some(Ok(html.map_or(JsVal::NULL, |id| wrap_node(vm, id))))
            }
            "head" => {
                let head = vm
                    .dom
                    .as_ref()
                    .and_then(|d| d.doc.find_first_tag(d.doc.root, "head"));
                Some(Ok(head.map_or(JsVal::NULL, |id| wrap_node(vm, id))))
            }
            "title" => {
                let t = vm
                    .dom
                    .as_ref()
                    .and_then(|d| {
                        d.doc
                            .find_first_tag(d.doc.root, "title")
                            .map(|tid| d.doc.text_content(tid))
                    })
                    .unwrap_or_default();
                Some(Ok(JsVal::from_str(vm.heap.strings.intern(&t))))
            }
            "nodeType" => Some(Ok(JsVal::from_i32(9))),
            _ => None,
        },
        DomTarget::Node(nid) => match prop.as_str() {
            "nodeType" => {
                let nt = vm.dom.as_ref().map_or(0, |d| match d.doc.node(nid).data {
                    NodeData::Element(_) => 1,
                    NodeData::Text(_) => 3,
                    NodeData::Comment(_) => 8,
                    NodeData::Document => 9,
                    NodeData::DocumentType { .. } => 10,
                    NodeData::DocumentFragment | NodeData::ShadowRoot(_) => 11,
                });
                Some(Ok(JsVal::from_i32(nt)))
            }
            "tagName" | "nodeName" => {
                let name = vm.dom.as_ref().map_or_else(
                    || String::from("#text"),
                    |d| match &d.doc.node(nid).data {
                        NodeData::Element(_) => d
                            .doc
                            .tag_name(nid)
                            .map_or_else(String::new, str::to_ascii_uppercase),
                        NodeData::ShadowRoot(_) | NodeData::DocumentFragment => {
                            String::from("#document-fragment")
                        }
                        NodeData::Document => String::from("#document"),
                        _ => String::from("#text"),
                    },
                );
                Some(Ok(JsVal::from_str(vm.heap.strings.intern(&name))))
            }
            "isConnected" => {
                let conn = vm.dom.as_ref().is_some_and(|d| d.doc.is_connected(nid));
                Some(Ok(JsVal::from_bool(conn)))
            }
            "shadowRoot" => {
                let open_sr = vm.dom.as_ref().and_then(|d| {
                    let sr = d.doc.shadow_root(nid)?;
                    let data = d.doc.shadow_root_data(sr)?;
                    (data.mode == ShadowRootMode::Open).then_some(sr)
                });
                Some(Ok(open_sr.map_or(JsVal::NULL, |sr| wrap_node(vm, sr))))
            }
            "host" => {
                let host = vm
                    .dom
                    .as_ref()
                    .and_then(|d| d.doc.shadow_root_data(nid))
                    .map(|sr| sr.host);
                host.map(|h| Ok(wrap_node(vm, h)))
            }
            "mode" => {
                let mode = vm
                    .dom
                    .as_ref()
                    .and_then(|d| d.doc.shadow_root_data(nid))
                    .map(|sr| match sr.mode {
                        ShadowRootMode::Open => "open",
                        ShadowRootMode::Closed => "closed",
                    });
                mode.map(|m| Ok(JsVal::from_str(vm.heap.strings.intern(m))))
            }
            "assignedSlot" => {
                let slot = vm.dom.as_ref().and_then(|d| {
                    let s = d.doc.assigned_slot(nid)?;
                    let sr = d.doc.containing_shadow_root(s)?;
                    let data = d.doc.shadow_root_data(sr)?;
                    (data.mode == ShadowRootMode::Open).then_some(s)
                });
                Some(Ok(slot.map_or(JsVal::NULL, |s| wrap_node(vm, s))))
            }
            "id" => {
                let val = vm
                    .dom
                    .as_ref()
                    .and_then(|d| d.doc.get_attribute(nid, "id"))
                    .unwrap_or("")
                    .to_owned();
                Some(Ok(JsVal::from_str(vm.heap.strings.intern(&val))))
            }
            "className" => {
                let val = vm
                    .dom
                    .as_ref()
                    .and_then(|d| d.doc.get_attribute(nid, "class"))
                    .unwrap_or("")
                    .to_owned();
                Some(Ok(JsVal::from_str(vm.heap.strings.intern(&val))))
            }
            "textContent" => {
                let txt = vm
                    .dom
                    .as_ref()
                    .map(|d| d.doc.text_content(nid))
                    .unwrap_or_default();
                Some(Ok(JsVal::from_str(vm.heap.strings.intern(&txt))))
            }
            "innerHTML" => {
                let html = vm
                    .dom
                    .as_ref()
                    .map(|d| d.doc.inner_html(nid))
                    .unwrap_or_default();
                Some(Ok(JsVal::from_str(vm.heap.strings.intern(&html))))
            }
            "outerHTML" => {
                let html = vm
                    .dom
                    .as_ref()
                    .map(|d| d.doc.outer_html(nid))
                    .unwrap_or_default();
                Some(Ok(JsVal::from_str(vm.heap.strings.intern(&html))))
            }
            "parentNode" | "parentElement" => {
                let parent = vm.dom.as_ref().and_then(|d| d.doc.node(nid).parent);
                Some(Ok(parent.map_or(JsVal::NULL, |pid| wrap_node(vm, pid))))
            }
            "firstChild" => {
                let fc = vm.dom.as_ref().and_then(|d| d.doc.node(nid).first_child);
                Some(Ok(fc.map_or(JsVal::NULL, |c| wrap_node(vm, c))))
            }
            "lastChild" => {
                let lc = vm.dom.as_ref().and_then(|d| d.doc.node(nid).last_child);
                Some(Ok(lc.map_or(JsVal::NULL, |c| wrap_node(vm, c))))
            }
            "nextSibling" => {
                let ns = vm.dom.as_ref().and_then(|d| d.doc.node(nid).next_sibling);
                Some(Ok(ns.map_or(JsVal::NULL, |c| wrap_node(vm, c))))
            }
            "previousSibling" => {
                let ps = vm.dom.as_ref().and_then(|d| d.doc.node(nid).prev_sibling);
                Some(Ok(ps.map_or(JsVal::NULL, |c| wrap_node(vm, c))))
            }
            "children" => {
                let kids: Vec<NodeId> = vm
                    .dom
                    .as_ref()
                    .map(|d| {
                        d.doc
                            .children(nid)
                            .into_iter()
                            .filter(|&c| matches!(d.doc.node(c).data, NodeData::Element(_)))
                            .collect()
                    })
                    .unwrap_or_default();
                let elems: Vec<JsVal> = kids.into_iter().map(|c| wrap_node(vm, c)).collect();
                Some(Ok(JsVal::from_obj(
                    vm.heap.alloc_array(Some(vm.array_proto), elems),
                )))
            }
            "childNodes" => {
                let kids: Vec<NodeId> = vm
                    .dom
                    .as_ref()
                    .map(|d| d.doc.children(nid))
                    .unwrap_or_default();
                let elems: Vec<JsVal> = kids.into_iter().map(|c| wrap_node(vm, c)).collect();
                Some(Ok(JsVal::from_obj(
                    vm.heap.alloc_array(Some(vm.array_proto), elems),
                )))
            }
            "classList" => {
                let cl = vm
                    .heap
                    .alloc(Some(vm.classlist_proto), ObjectPayload::DomClassList(nid));
                Some(Ok(JsVal::from_obj(cl)))
            }
            "style" => {
                let st = vm
                    .heap
                    .alloc(Some(vm.object_proto), ObjectPayload::DomStyle(nid));
                Some(Ok(JsVal::from_obj(st)))
            }
            // Live form control properties & contenteditable
            "value" => {
                let is_ctrl = vm.dom.as_ref().is_some_and(|d| {
                    matches!(
                        d.doc.tag_name(nid),
                        Some("input" | "textarea" | "select" | "option")
                    )
                });
                if !is_ctrl {
                    return None;
                }
                let val = vm
                    .dom
                    .as_ref()
                    .map(|d| {
                        if d.doc.tag_name(nid) == Some("option") {
                            d.doc
                                .get_attribute(nid, "value")
                                .map_or_else(|| d.doc.text_content(nid), str::to_owned)
                        } else {
                            d.doc.control_value(nid)
                        }
                    })
                    .unwrap_or_default();
                Some(Ok(JsVal::from_str(vm.heap.strings.intern(&val))))
            }
            "checked" => {
                let is_input = vm
                    .dom
                    .as_ref()
                    .is_some_and(|d| d.doc.tag_name(nid) == Some("input"));
                if !is_input {
                    return None;
                }
                let c = vm.dom.as_ref().is_some_and(|d| d.doc.control_checked(nid));
                Some(Ok(JsVal::from_bool(c)))
            }
            "selectedIndex" => {
                let is_sel = vm
                    .dom
                    .as_ref()
                    .is_some_and(|d| d.doc.tag_name(nid) == Some("select"));
                if !is_sel {
                    return None;
                }
                let idx = vm
                    .dom
                    .as_ref()
                    .map_or(0, |d| d.doc.select_selected_index(nid));
                Some(Ok(JsVal::from_i32(idx as i32)))
            }
            "disabled" => {
                let dis = vm
                    .dom
                    .as_ref()
                    .is_some_and(|d| d.doc.get_attribute(nid, "disabled").is_some());
                Some(Ok(JsVal::from_bool(dis)))
            }
            "name" => {
                let is_named = vm.dom.as_ref().is_some_and(|d| {
                    matches!(
                        d.doc.tag_name(nid),
                        Some("input" | "textarea" | "select" | "button" | "form" | "slot")
                    )
                });
                if !is_named {
                    return None;
                }
                let val = vm
                    .dom
                    .as_ref()
                    .and_then(|d| d.doc.get_attribute(nid, "name"))
                    .unwrap_or("")
                    .to_owned();
                Some(Ok(JsVal::from_str(vm.heap.strings.intern(&val))))
            }
            "type" => {
                let is_typed = vm
                    .dom
                    .as_ref()
                    .is_some_and(|d| matches!(d.doc.tag_name(nid), Some("input" | "button")));
                if !is_typed {
                    return None;
                }
                let val = vm
                    .dom
                    .as_ref()
                    .and_then(|d| d.doc.get_attribute(nid, "type"))
                    .unwrap_or("text")
                    .to_owned();
                Some(Ok(JsVal::from_str(vm.heap.strings.intern(&val))))
            }
            "contentEditable" => {
                let val = vm
                    .dom
                    .as_ref()
                    .and_then(|d| d.doc.get_attribute(nid, "contenteditable"))
                    .unwrap_or("inherit")
                    .to_owned();
                Some(Ok(JsVal::from_str(vm.heap.strings.intern(&val))))
            }
            "isContentEditable" => {
                let ed = vm
                    .dom
                    .as_ref()
                    .is_some_and(|d| d.doc.is_content_editable(nid));
                Some(Ok(JsVal::from_bool(ed)))
            }
            _ => None,
        },
        DomTarget::Style(nid) => {
            let raw = vm
                .dom
                .as_ref()
                .and_then(|d| d.doc.get_attribute(nid, "style"))
                .unwrap_or("")
                .to_owned();
            if prop == "cssText" {
                return Some(Ok(JsVal::from_str(vm.heap.strings.intern(&raw))));
            }
            let css_prop = camel_to_kebab(&prop);
            let val = parse_inline_style(&raw)
                .into_iter()
                .rev()
                .find(|(k, _)| k.eq_ignore_ascii_case(&css_prop))
                .map_or_else(String::new, |(_, v)| v);
            Some(Ok(JsVal::from_str(vm.heap.strings.intern(&val))))
        }
    }
}

/// Intercepts live WebIDL property writes on `DomDocument`, `DomNode`, and `DomStyle`.
pub fn set_dom_property(
    vm: &mut Vm,
    oid: ObjId,
    key: StrId,
    val: JsVal,
) -> Option<Result<(), VmError>> {
    let payload = match vm.heap.get(oid).map(|o| &o.payload) {
        Some(ObjectPayload::DomDocument) => DomTarget::Doc,
        Some(ObjectPayload::DomNode(nid)) => DomTarget::Node(*nid),
        Some(ObjectPayload::DomStyle(nid)) => DomTarget::Style(*nid),
        _ => return None,
    };
    let prop = vm.heap.strings.get(key).to_owned();

    match payload {
        DomTarget::Doc => {
            if prop == "title" {
                let val_str = vm.to_string(val);
                if let Some(dom) = &mut vm.dom
                    && let Some(tid) = dom.doc.find_first_tag(dom.doc.root, "title")
                {
                    set_node_text_content(&mut dom.doc, tid, &val_str);
                    dom.dirty = true;
                }
                return Some(Ok(()));
            }
            None
        }
        DomTarget::Node(nid) => match prop.as_str() {
            "id" => {
                let val_str = vm.to_string(val);
                Some(set_attribute_with_hooks(vm, nid, "id", val_str))
            }
            "className" => {
                let val_str = vm.to_string(val);
                Some(set_attribute_with_hooks(vm, nid, "class", val_str))
            }
            "name" => {
                let val_str = vm.to_string(val);
                Some(set_attribute_with_hooks(vm, nid, "name", val_str))
            }
            "contentEditable" => {
                let val_str = vm.to_string(val);
                Some(set_attribute_with_hooks(
                    vm,
                    nid,
                    "contenteditable",
                    val_str,
                ))
            }
            "value" => {
                let is_ctrl = vm.dom.as_ref().is_some_and(|d| {
                    matches!(d.doc.tag_name(nid), Some("input" | "textarea" | "select"))
                });
                if !is_ctrl {
                    return None;
                }
                let val_str = vm.to_string(val);
                if let Some(dom) = &mut vm.dom {
                    dom.doc.set_control_value(nid, val_str);
                    dom.dirty = true;
                }
                Some(Ok(()))
            }
            "checked" => {
                let is_input = vm
                    .dom
                    .as_ref()
                    .is_some_and(|d| d.doc.tag_name(nid) == Some("input"));
                if !is_input {
                    return None;
                }
                let b = vm.is_truthy(val);
                if let Some(dom) = &mut vm.dom {
                    dom.doc.set_control_checked(nid, b);
                    dom.dirty = true;
                }
                Some(Ok(()))
            }
            "selectedIndex" => {
                let is_sel = vm
                    .dom
                    .as_ref()
                    .is_some_and(|d| d.doc.tag_name(nid) == Some("select"));
                if !is_sel {
                    return None;
                }
                let idx = vm.to_number(val).max(0.0) as usize;
                if let Some(dom) = &mut vm.dom {
                    dom.doc.set_select_selected_index(nid, idx);
                    dom.dirty = true;
                }
                Some(Ok(()))
            }
            "disabled" => {
                let b = vm.is_truthy(val);
                if b {
                    Some(set_attribute_with_hooks(vm, nid, "disabled", String::new()))
                } else {
                    Some(remove_attribute_with_hooks(vm, nid, "disabled"))
                }
            }
            "textContent" => {
                let val_str = vm.to_string(val);
                let mut removed = Vec::new();
                let mut added = Vec::new();
                let mut is_text_node = false;
                let mut old_text = String::new();
                if let Some(dom) = &mut vm.dom {
                    if let NodeData::Text(t) = &dom.doc.node(nid).data {
                        is_text_node = true;
                        old_text.clone_from(t);
                    } else {
                        removed = dom.doc.children(nid);
                    }
                    set_node_text_content(&mut dom.doc, nid, &val_str);
                    if !is_text_node {
                        added = dom.doc.children(nid);
                    }
                    dom.dirty = true;
                }
                if is_text_node {
                    record_mutation(
                        vm,
                        &MutationRecordData {
                            kind: "characterData",
                            target: nid,
                            added: Vec::new(),
                            removed: Vec::new(),
                            attr_name: None,
                            old_value: Some(old_text),
                        },
                    );
                } else {
                    record_mutation(
                        vm,
                        &MutationRecordData {
                            kind: "childList",
                            target: nid,
                            added,
                            removed,
                            attr_name: None,
                            old_value: None,
                        },
                    );
                }
                Some(Ok(()))
            }
            "innerHTML" => {
                let val_str = vm.to_string(val);
                let (removed, added, host_to_notify) = if let Some(dom) = &mut vm.dom {
                    let context_tag = dom.doc.tag_name(nid).unwrap_or("div").to_owned();
                    let old_kids = dom.doc.children(nid);
                    for &child in &old_kids {
                        dom.doc.detach(child);
                    }
                    let (frag_doc, frag_root) = parse_fragment(&context_tag, &val_str);
                    let root_children = frag_doc.children(frag_root);
                    for c in root_children {
                        clone_subtree_into(&frag_doc, c, &mut dom.doc, nid);
                    }
                    let new_kids = dom.doc.children(nid);
                    dom.dirty = true;
                    let host_notify = dom.doc.shadow_root(nid).map(|_| nid);
                    (old_kids, new_kids, host_notify)
                } else {
                    (Vec::new(), Vec::new(), None)
                };

                record_mutation(
                    vm,
                    &MutationRecordData {
                        kind: "childList",
                        target: nid,
                        added: added.clone(),
                        removed,
                        attr_name: None,
                        old_value: None,
                    },
                );
                for &child in &added {
                    if let Err(e) = notify_ce_connected_subtree(vm, child) {
                        return Some(Err(e));
                    }
                }
                if let Some(host_id) = host_to_notify
                    && let Err(e) = notify_slotchange(vm, host_id)
                {
                    return Some(Err(e));
                }
                Some(Ok(()))
            }
            _ => None,
        },
        DomTarget::Style(nid) => {
            let val_str = vm.to_string(val);
            let new_style = if prop == "cssText" {
                val_str
            } else {
                let css_prop = camel_to_kebab(&prop);
                let existing = vm
                    .dom
                    .as_ref()
                    .and_then(|d| d.doc.get_attribute(nid, "style"))
                    .unwrap_or("")
                    .to_owned();
                let mut decls = parse_inline_style(&existing);
                decls.retain(|(k, _)| !k.eq_ignore_ascii_case(&css_prop));
                let trimmed = val_str.trim();
                if !trimmed.is_empty() {
                    decls.push((css_prop, trimmed.to_owned()));
                }
                decls
                    .into_iter()
                    .map(|(k, v)| format!("{k}: {v}"))
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            Some(set_attribute_with_hooks(vm, nid, "style", new_style))
        }
    }
}

fn set_attribute_with_hooks(
    vm: &mut Vm,
    nid: NodeId,
    name: &str,
    val: String,
) -> Result<(), VmError> {
    let lower = name.to_ascii_lowercase();
    let (old_val, host_for_slot) = if let Some(dom) = &mut vm.dom {
        let old = dom.doc.get_attribute(nid, &lower).map(str::to_owned);
        dom.doc.set_attribute(nid, &lower, val.clone());
        dom.dirty = true;
        let host = if lower == "slot" {
            dom.doc
                .node(nid)
                .parent
                .filter(|&p| dom.doc.shadow_root(p).is_some())
        } else {
            None
        };
        (old, host)
    } else {
        (None, None)
    };

    record_mutation(
        vm,
        &MutationRecordData {
            kind: "attributes",
            target: nid,
            added: Vec::new(),
            removed: Vec::new(),
            attr_name: Some(lower.clone()),
            old_value: old_val.clone(),
        },
    );
    notify_ce_attribute_changed(vm, nid, &lower, old_val, Some(val))?;
    if let Some(host_id) = host_for_slot {
        notify_slotchange(vm, host_id)?;
    }
    Ok(())
}

fn remove_attribute_with_hooks(vm: &mut Vm, nid: NodeId, name: &str) -> Result<(), VmError> {
    let lower = name.to_ascii_lowercase();
    let (old_val, host_for_slot) = if let Some(dom) = &mut vm.dom {
        let old = dom.doc.get_attribute(nid, &lower).map(str::to_owned);
        if let Some(atom) = dom.doc.atoms.get(&lower)
            && let NodeData::Element(el) = &mut dom.doc.node_mut(nid).data
        {
            el.attributes.retain(|a| a.name != atom);
            dom.dirty = true;
        }
        let host = if lower == "slot" {
            dom.doc
                .node(nid)
                .parent
                .filter(|&p| dom.doc.shadow_root(p).is_some())
        } else {
            None
        };
        (old, host)
    } else {
        (None, None)
    };

    if old_val.is_some() {
        record_mutation(
            vm,
            &MutationRecordData {
                kind: "attributes",
                target: nid,
                added: Vec::new(),
                removed: Vec::new(),
                attr_name: Some(lower.clone()),
                old_value: old_val.clone(),
            },
        );
        notify_ce_attribute_changed(vm, nid, &lower, old_val, None)?;
    }
    if let Some(host_id) = host_for_slot {
        notify_slotchange(vm, host_id)?;
    }
    Ok(())
}

fn notify_slotchange(vm: &mut Vm, host_id: NodeId) -> Result<(), VmError> {
    let slots = vm
        .dom
        .as_ref()
        .and_then(|d| d.doc.shadow_root(host_id).map(|sr| d.doc.shadow_slots(sr)))
        .unwrap_or_default();
    for slot_id in slots {
        let ev = create_event_object(vm, "slotchange", true, false, false, JsVal::NULL);
        let _ = dispatch_event_object(vm, slot_id, ev)?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum DomTarget {
    Doc,
    Node(NodeId),
    Style(NodeId),
}

fn set_node_text_content(doc: &mut Document, nid: NodeId, text: &str) {
    if let NodeData::Text(existing) = &mut doc.node_mut(nid).data {
        existing.clear();
        existing.push_str(text);
        return;
    }
    for child in doc.children(nid) {
        doc.detach(child);
    }
    if !text.is_empty() {
        let tn = doc.create_text(text);
        doc.append_child(nid, tn);
    }
}

fn clone_subtree_into(src: &Document, src_id: NodeId, dst: &mut Document, dst_parent: NodeId) {
    let new_id = match &src.node(src_id).data {
        NodeData::Element(el) => {
            let tag = src.atoms.resolve(el.tag);
            let attrs: Vec<(String, String)> = el
                .attributes
                .iter()
                .map(|a| (src.atoms.resolve(a.name).to_owned(), a.value.clone()))
                .collect();
            let id = dst.create_element(tag, el.namespace, &attrs);
            dst.append_child(dst_parent, id);
            Some(id)
        }
        NodeData::Text(t) => {
            let id = dst.create_text(t.clone());
            dst.append_child(dst_parent, id);
            None
        }
        NodeData::Comment(c) => {
            let id = dst.create_comment(c.clone());
            dst.append_child(dst_parent, id);
            None
        }
        _ => None,
    };
    if let Some(parent_id) = new_id {
        for child in src.children(src_id) {
            clone_subtree_into(src, child, dst, parent_id);
        }
    }
}

fn camel_to_kebab(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for ch in s.chars() {
        if ch.is_ascii_uppercase() {
            out.push('-');
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn parse_inline_style(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for part in raw.split(';') {
        if let Some((k, v)) = part.split_once(':') {
            let kt = k.trim();
            let vt = v.trim();
            if !kt.is_empty() && !vt.is_empty() {
                out.push((kt.to_owned(), vt.to_owned()));
            }
        }
    }
    out
}

/// Dispatches a synthetic DOM event (e.g. `"click"`) on `target` with Shadow DOM retargeting
/// and bubbling, returning `true` if `event.preventDefault()` was called.
pub fn dispatch_dom_event_by_name(
    vm: &mut Vm,
    target: NodeId,
    event_type: &str,
) -> Result<bool, VmError> {
    let ev = create_event_object(vm, event_type, true, true, true, JsVal::NULL);
    dispatch_event_object(vm, target, ev)
}

pub(crate) fn create_event_object(
    vm: &mut Vm,
    event_type: &str,
    bubbles: bool,
    cancelable: bool,
    composed: bool,
    detail: JsVal,
) -> ObjId {
    let ev = vm.heap.alloc_plain(Some(vm.event_proto));
    let k_type = vm.heap.strings.intern("type");
    let v_type = vm.heap.strings.intern(event_type);
    let k_bub = vm.heap.strings.intern("bubbles");
    let k_can = vm.heap.strings.intern("cancelable");
    let k_comp = vm.heap.strings.intern("composed");
    let k_dp = vm.heap.strings.intern("defaultPrevented");
    let k_stop = vm.heap.strings.intern("__stopped");
    let k_det = vm.heap.strings.intern("detail");
    vm.heap
        .set_prop_ic(ev, k_type, JsVal::from_str(v_type), None);
    vm.heap
        .set_prop_ic(ev, k_bub, JsVal::from_bool(bubbles), None);
    vm.heap
        .set_prop_ic(ev, k_can, JsVal::from_bool(cancelable), None);
    vm.heap
        .set_prop_ic(ev, k_comp, JsVal::from_bool(composed), None);
    vm.heap.set_prop_ic(ev, k_dp, JsVal::FALSE, None);
    vm.heap.set_prop_ic(ev, k_stop, JsVal::FALSE, None);
    vm.heap.set_prop_ic(ev, k_det, detail, None);
    ev
}

pub(crate) fn dispatch_event_object(
    vm: &mut Vm,
    target: NodeId,
    ev: ObjId,
) -> Result<bool, VmError> {
    let k_type = vm.heap.strings.intern("type");
    let k_bub = vm.heap.strings.intern("bubbles");
    let k_comp = vm.heap.strings.intern("composed");
    let k_target = vm.heap.strings.intern("target");
    let k_cur = vm.heap.strings.intern("currentTarget");
    let k_orig = vm.heap.strings.intern("__origTargetId");
    let k_stop = vm.heap.strings.intern("__stopped");
    let k_dp = vm.heap.strings.intern("defaultPrevented");

    let event_type = vm
        .heap
        .get_own(ev, k_type)
        .map(|v| vm.to_string(v))
        .unwrap_or_default();
    let bubbles = vm.heap.get_own(ev, k_bub).is_some_and(|v| vm.is_truthy(v));
    let composed = vm.heap.get_own(ev, k_comp).is_some_and(|v| vm.is_truthy(v));

    vm.heap
        .set_prop_ic(ev, k_orig, JsVal::from_i32(target.0 as i32), None);

    let full_path: Vec<NodeId> = vm
        .dom
        .as_ref()
        .map_or_else(|| vec![target], |d| d.doc.composed_path(target, composed));
    let dispatch_path: Vec<NodeId> = if bubbles { full_path } else { vec![target] };

    for node_id in dispatch_path {
        let stopped = vm.heap.get_own(ev, k_stop).is_some_and(|v| vm.is_truthy(v));
        if stopped {
            break;
        }
        let listeners: Vec<ObjId> = vm
            .dom
            .as_ref()
            .and_then(|d| d.listeners.get(&(node_id, event_type.clone())))
            .cloned()
            .unwrap_or_default();
        if listeners.is_empty() {
            continue;
        }
        // WHATWG Shadow DOM retargeting relative to `node_id` (currentTarget)
        let retargeted = vm
            .dom
            .as_ref()
            .map_or(target, |d| d.doc.retarget(target, node_id));
        let target_val = wrap_node(vm, retargeted);
        let cur_val = wrap_node(vm, node_id);
        vm.heap.set_prop_ic(ev, k_target, target_val, None);
        vm.heap.set_prop_ic(ev, k_cur, cur_val, None);
        for cb_id in listeners {
            let _ = vm.call_value(JsVal::from_obj(cb_id), cur_val, &[JsVal::from_obj(ev)])?;
        }
    }

    let prevented = vm.heap.get_own(ev, k_dp).is_some_and(|v| vm.is_truthy(v));
    Ok(prevented)
}

// --- Selector query helpers ---

fn query_selector_in_subtree(
    doc: &Document,
    root: NodeId,
    sel_str: &str,
    first_only: bool,
) -> Vec<NodeId> {
    let selectors = parse_selector_list(sel_str);
    if selectors.is_empty() {
        return Vec::new();
    }
    let states: HashMap<NodeId, ElementState> = HashMap::new();
    let mut out = Vec::new();
    let base_bloom = compute_bloom_above(doc, root);
    let start_bloom = if matches!(doc.node(root).data, NodeData::Element(_)) {
        base_bloom.with_element(doc, root)
    } else {
        base_bloom
    };
    for child in doc.children(root) {
        if collect_matching(
            doc,
            child,
            &selectors,
            start_bloom,
            &states,
            first_only,
            &mut out,
        ) && first_only
        {
            break;
        }
    }
    out
}

fn compute_bloom_above(doc: &Document, node: NodeId) -> AncestorBloom {
    let mut chain = Vec::new();
    let mut cur = doc.node(node).parent;
    while let Some(p) = cur {
        chain.push(p);
        cur = doc.node(p).parent;
    }
    let mut bloom = AncestorBloom::empty();
    for anc in chain.into_iter().rev() {
        if matches!(doc.node(anc).data, NodeData::Element(_)) {
            bloom = bloom.with_element(doc, anc);
        }
    }
    bloom
}

fn collect_matching(
    doc: &Document,
    node: NodeId,
    selectors: &[velo_style::Selector],
    ancestor_bloom: AncestorBloom,
    states: &HashMap<NodeId, ElementState>,
    first_only: bool,
    out: &mut Vec<NodeId>,
) -> bool {
    if matches!(doc.node(node).data, NodeData::Element(_)) {
        let matched = selectors.iter().any(|sel| {
            matches_selector(
                doc,
                node,
                sel,
                ancestor_bloom,
                states,
                ShadowContext::default(),
            )
        });
        if matched {
            out.push(node);
            if first_only {
                return true;
            }
        }
    }
    let next_bloom = if matches!(doc.node(node).data, NodeData::Element(_)) {
        ancestor_bloom.with_element(doc, node)
    } else {
        ancestor_bloom
    };
    for child in doc.children(node) {
        if collect_matching(doc, child, selectors, next_bloom, states, first_only, out)
            && first_only
        {
            return true;
        }
    }
    false
}

fn find_by_id(doc: &Document, node: NodeId, target_id: &str) -> Option<NodeId> {
    if doc.get_attribute(node, "id") == Some(target_id) {
        return Some(node);
    }
    for child in doc.children(node) {
        if let Some(found) = find_by_id(doc, child, target_id) {
            return Some(found);
        }
    }
    None
}

// --- Native WebIDL Methods ---

fn illegal_ctor(_vm: &mut Vm, _this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    Err(VmError::TypeError(String::from("Illegal constructor")))
}

fn html_element_ctor(_vm: &mut Vm, this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    Ok(this)
}

fn event_ctor(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let ev_type = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let mut bubbles = false;
    let mut cancelable = false;
    let mut composed = false;
    if let Some(init) = args.get(1).copied().and_then(JsVal::as_obj) {
        let kb = vm.heap.strings.intern("bubbles");
        let kc = vm.heap.strings.intern("cancelable");
        let kcomp = vm.heap.strings.intern("composed");
        bubbles = vm.heap.get_own(init, kb).is_some_and(|v| vm.is_truthy(v));
        cancelable = vm.heap.get_own(init, kc).is_some_and(|v| vm.is_truthy(v));
        composed = vm
            .heap
            .get_own(init, kcomp)
            .is_some_and(|v| vm.is_truthy(v));
    }
    Ok(JsVal::from_obj(create_event_object(
        vm,
        &ev_type,
        bubbles,
        cancelable,
        composed,
        JsVal::NULL,
    )))
}

fn custom_event_ctor(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let ev_type = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let mut bubbles = false;
    let mut cancelable = false;
    let mut composed = false;
    let mut detail = JsVal::NULL;
    if let Some(init) = args.get(1).copied().and_then(JsVal::as_obj) {
        let kb = vm.heap.strings.intern("bubbles");
        let kc = vm.heap.strings.intern("cancelable");
        let kcomp = vm.heap.strings.intern("composed");
        let kd = vm.heap.strings.intern("detail");
        bubbles = vm.heap.get_own(init, kb).is_some_and(|v| vm.is_truthy(v));
        cancelable = vm.heap.get_own(init, kc).is_some_and(|v| vm.is_truthy(v));
        composed = vm
            .heap
            .get_own(init, kcomp)
            .is_some_and(|v| vm.is_truthy(v));
        detail = vm.heap.get_own(init, kd).unwrap_or(JsVal::NULL);
    }
    Ok(JsVal::from_obj(create_event_object(
        vm, &ev_type, bubbles, cancelable, composed, detail,
    )))
}

fn event_prevent_default(vm: &mut Vm, this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    if let Some(ev) = this.as_obj() {
        let k_can = vm.heap.strings.intern("cancelable");
        let k_dp = vm.heap.strings.intern("defaultPrevented");
        if vm.heap.get_own(ev, k_can).is_some_and(|v| vm.is_truthy(v)) {
            vm.heap.set_prop_ic(ev, k_dp, JsVal::TRUE, None);
        }
    }
    Ok(JsVal::UNDEFINED)
}

fn event_stop_propagation(vm: &mut Vm, this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    if let Some(ev) = this.as_obj() {
        let k_stop = vm.heap.strings.intern("__stopped");
        vm.heap.set_prop_ic(ev, k_stop, JsVal::TRUE, None);
    }
    Ok(JsVal::UNDEFINED)
}

fn event_composed_path(vm: &mut Vm, this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(ev) = this.as_obj() else {
        return Ok(JsVal::from_obj(
            vm.heap.alloc_array(Some(vm.array_proto), Vec::new()),
        ));
    };
    let k_orig = vm.heap.strings.intern("__origTargetId");
    let k_comp = vm.heap.strings.intern("composed");
    let k_cur = vm.heap.strings.intern("currentTarget");
    let Some(orig_id) = vm
        .heap
        .get_own(ev, k_orig)
        .and_then(JsVal::as_i32)
        .map(|i| NodeId(i as u32))
    else {
        return Ok(JsVal::from_obj(
            vm.heap.alloc_array(Some(vm.array_proto), Vec::new()),
        ));
    };
    let composed = vm.heap.get_own(ev, k_comp).is_some_and(|v| vm.is_truthy(v));
    let cur_node = vm
        .heap
        .get_own(ev, k_cur)
        .and_then(|v| extract_node_id(vm, v));

    let visible_ids: Vec<NodeId> = vm
        .dom
        .as_ref()
        .map(|d| {
            let full = d.doc.composed_path(orig_id, composed);
            full.into_iter()
                .filter(|&nid| {
                    // Hide nodes inside a closed ShadowRoot unless listener is inside that closed tree
                    let Some(sr) = d.doc.containing_shadow_root(nid) else {
                        return true;
                    };
                    let Some(sr_data) = d.doc.shadow_root_data(sr) else {
                        return true;
                    };
                    if sr_data.mode == ShadowRootMode::Open {
                        return true;
                    }
                    cur_node
                        .is_some_and(|cur| d.doc.is_shadow_including_inclusive_ancestor(sr, cur))
                })
                .collect()
        })
        .unwrap_or_default();

    let vals: Vec<JsVal> = visible_ids.into_iter().map(|n| wrap_node(vm, n)).collect();
    Ok(JsVal::from_obj(
        vm.heap.alloc_array(Some(vm.array_proto), vals),
    ))
}

fn et_add_event_listener(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(nid) = extract_node_id(vm, this) else {
        return Ok(JsVal::UNDEFINED);
    };
    let ev_type = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let Some(cb_id) = args.get(1).copied().and_then(JsVal::as_obj) else {
        return Ok(JsVal::UNDEFINED);
    };
    if let Some(dom) = &mut vm.dom {
        let list = dom.listeners.entry((nid, ev_type)).or_default();
        if !list.contains(&cb_id) {
            list.push(cb_id);
        }
    }
    Ok(JsVal::UNDEFINED)
}

fn et_remove_event_listener(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(nid) = extract_node_id(vm, this) else {
        return Ok(JsVal::UNDEFINED);
    };
    let ev_type = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let Some(cb_id) = args.get(1).copied().and_then(JsVal::as_obj) else {
        return Ok(JsVal::UNDEFINED);
    };
    if let Some(dom) = &mut vm.dom
        && let Some(list) = dom.listeners.get_mut(&(nid, ev_type))
    {
        list.retain(|&id| id != cb_id);
    }
    Ok(JsVal::UNDEFINED)
}

fn et_dispatch_event(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(nid) = extract_node_id(vm, this) else {
        return Ok(JsVal::FALSE);
    };
    let Some(ev_id) = args.first().copied().and_then(JsVal::as_obj) else {
        return Err(VmError::TypeError(String::from(
            "dispatchEvent requires an Event object",
        )));
    };
    let prevented = dispatch_event_object(vm, nid, ev_id)?;
    Ok(JsVal::from_bool(!prevented))
}

fn node_append_child(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(parent_id) = extract_node_id(vm, this) else {
        return Err(VmError::TypeError(String::from("appendChild on non-Node")));
    };
    let child_val = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let Some(child_id) = extract_node_id(vm, child_val) else {
        return Err(VmError::TypeError(String::from(
            "appendChild argument is not a Node",
        )));
    };
    let (was_connected, old_parent, host_to_notify) = if let Some(dom) = &mut vm.dom {
        let was_conn = dom.doc.is_connected(child_id);
        let old_p = dom.doc.node(child_id).parent;
        dom.doc.append_child(parent_id, child_id);
        dom.dirty = true;
        let host = dom.doc.shadow_root(parent_id).map(|_| parent_id);
        (was_conn, old_p, host)
    } else {
        (false, None, None)
    };

    if let Some(op) = old_parent {
        record_mutation(
            vm,
            &MutationRecordData {
                kind: "childList",
                target: op,
                added: Vec::new(),
                removed: vec![child_id],
                attr_name: None,
                old_value: None,
            },
        );
    }
    record_mutation(
        vm,
        &MutationRecordData {
            kind: "childList",
            target: parent_id,
            added: vec![child_id],
            removed: Vec::new(),
            attr_name: None,
            old_value: None,
        },
    );

    let now_connected = vm
        .dom
        .as_ref()
        .is_some_and(|d| d.doc.is_connected(child_id));
    if !was_connected && now_connected {
        notify_ce_connected_subtree(vm, child_id)?;
    }
    if let Some(host_id) = host_to_notify {
        notify_slotchange(vm, host_id)?;
    }
    Ok(child_val)
}

fn node_remove_child(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let child_val = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    if let Some(child_id) = extract_node_id(vm, child_val) {
        detach_node_with_hooks(vm, child_id)?;
    }
    Ok(child_val)
}

fn node_remove(vm: &mut Vm, this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    if let Some(nid) = extract_node_id(vm, this) {
        detach_node_with_hooks(vm, nid)?;
    }
    Ok(JsVal::UNDEFINED)
}

fn detach_node_with_hooks(vm: &mut Vm, nid: NodeId) -> Result<(), VmError> {
    let (was_connected, old_parent, host_to_notify) = if let Some(dom) = &mut vm.dom {
        let was_conn = dom.doc.is_connected(nid);
        let old_p = dom.doc.node(nid).parent;
        dom.doc.detach(nid);
        dom.dirty = true;
        let host = old_p.filter(|&p| dom.doc.shadow_root(p).is_some());
        (was_conn, old_p, host)
    } else {
        (false, None, None)
    };
    if let Some(op) = old_parent {
        record_mutation(
            vm,
            &MutationRecordData {
                kind: "childList",
                target: op,
                added: Vec::new(),
                removed: vec![nid],
                attr_name: None,
                old_value: None,
            },
        );
    }
    if was_connected {
        notify_ce_disconnected_subtree(vm, nid)?;
    }
    if let Some(host_id) = host_to_notify {
        notify_slotchange(vm, host_id)?;
    }
    Ok(())
}

fn elem_set_attribute(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(nid) = extract_node_id(vm, this) else {
        return Ok(JsVal::UNDEFINED);
    };
    let name = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let val = vm.to_string(args.get(1).copied().unwrap_or(JsVal::UNDEFINED));
    set_attribute_with_hooks(vm, nid, &name, val)?;
    Ok(JsVal::UNDEFINED)
}

fn elem_get_attribute(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(nid) = extract_node_id(vm, this) else {
        return Ok(JsVal::NULL);
    };
    let name = vm
        .to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED))
        .to_ascii_lowercase();
    let attr = vm
        .dom
        .as_ref()
        .and_then(|d| d.doc.get_attribute(nid, &name))
        .map(str::to_owned);
    Ok(match attr {
        Some(v) => JsVal::from_str(vm.heap.strings.intern(&v)),
        None => JsVal::NULL,
    })
}

fn elem_remove_attribute(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(nid) = extract_node_id(vm, this) else {
        return Ok(JsVal::UNDEFINED);
    };
    let name = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    remove_attribute_with_hooks(vm, nid, &name)?;
    Ok(JsVal::UNDEFINED)
}

fn elem_has_attribute(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(nid) = extract_node_id(vm, this) else {
        return Ok(JsVal::FALSE);
    };
    let name = vm
        .to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED))
        .to_ascii_lowercase();
    let has = vm
        .dom
        .as_ref()
        .is_some_and(|d| d.doc.get_attribute(nid, &name).is_some());
    Ok(JsVal::from_bool(has))
}

fn elem_attach_shadow(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(host) = extract_node_id(vm, this) else {
        return Err(VmError::TypeError(String::from(
            "attachShadow requires an Element",
        )));
    };
    let Some(init) = args.first().copied().and_then(JsVal::as_obj) else {
        return Err(VmError::TypeError(String::from(
            "attachShadow requires an options object with `mode`",
        )));
    };
    let mk = vm.heap.strings.intern("mode");
    let mode_str = vm
        .heap
        .get_own(init, mk)
        .map(|v| vm.to_string(v))
        .unwrap_or_default();
    let mode = match mode_str.as_str() {
        "open" => ShadowRootMode::Open,
        "closed" => ShadowRootMode::Closed,
        _ => {
            return Err(VmError::TypeError(format!(
                "invalid attachShadow mode `{mode_str}` (expected `open` or `closed`)"
            )));
        }
    };
    let sr_id = {
        let Some(dom) = &mut vm.dom else {
            return Err(VmError::TypeError(String::from("no attached Document")));
        };
        let sr = dom
            .doc
            .attach_shadow(host, mode)
            .map_err(|e| VmError::TypeError(e.to_owned()))?;
        dom.dirty = true;
        sr
    };
    Ok(wrap_node(vm, sr_id))
}

fn slot_assigned_nodes(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(slot_id) = extract_node_id(vm, this) else {
        return Ok(JsVal::from_obj(
            vm.heap.alloc_array(Some(vm.array_proto), Vec::new()),
        ));
    };
    let flatten = args
        .first()
        .copied()
        .and_then(JsVal::as_obj)
        .is_some_and(|opts| {
            let fk = vm.heap.strings.intern("flatten");
            vm.heap.get_own(opts, fk).is_some_and(|v| vm.is_truthy(v))
        });
    let ids = vm
        .dom
        .as_ref()
        .map(|d| d.doc.assigned_nodes(slot_id, flatten))
        .unwrap_or_default();
    let vals: Vec<JsVal> = ids.into_iter().map(|id| wrap_node(vm, id)).collect();
    Ok(JsVal::from_obj(
        vm.heap.alloc_array(Some(vm.array_proto), vals),
    ))
}

fn slot_assigned_elements(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(slot_id) = extract_node_id(vm, this) else {
        return Ok(JsVal::from_obj(
            vm.heap.alloc_array(Some(vm.array_proto), Vec::new()),
        ));
    };
    let flatten = args
        .first()
        .copied()
        .and_then(JsVal::as_obj)
        .is_some_and(|opts| {
            let fk = vm.heap.strings.intern("flatten");
            vm.heap.get_own(opts, fk).is_some_and(|v| vm.is_truthy(v))
        });
    let ids = vm
        .dom
        .as_ref()
        .map(|d| d.doc.assigned_elements(slot_id, flatten))
        .unwrap_or_default();
    let vals: Vec<JsVal> = ids.into_iter().map(|id| wrap_node(vm, id)).collect();
    Ok(JsVal::from_obj(
        vm.heap.alloc_array(Some(vm.array_proto), vals),
    ))
}

fn elem_get_bounding_client_rect(
    vm: &mut Vm,
    this: JsVal,
    _args: &[JsVal],
) -> Result<JsVal, VmError> {
    let rect = extract_node_id(vm, this)
        .and_then(|nid| {
            let rects = compute_document_rects(vm, 1280.0, 720.0, 0.0, 0.0);
            rects.get(&nid).copied()
        })
        .unwrap_or_default();
    Ok(rect_to_js_obj(vm, rect))
}

fn shadow_get_element_by_id(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(sr_id) = extract_node_id(vm, this) else {
        return Ok(JsVal::NULL);
    };
    let target_id = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let found = vm
        .dom
        .as_ref()
        .and_then(|d| find_by_id(&d.doc, sr_id, &target_id));
    Ok(found.map_or(JsVal::NULL, |id| wrap_node(vm, id)))
}

fn elem_query_selector(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(nid) = extract_node_id(vm, this) else {
        return Ok(JsVal::NULL);
    };
    let sel = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let found = vm.dom.as_ref().and_then(|d| {
        query_selector_in_subtree(&d.doc, nid, &sel, true)
            .into_iter()
            .next()
    });
    Ok(found.map_or(JsVal::NULL, |id| wrap_node(vm, id)))
}

fn elem_query_selector_all(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(nid) = extract_node_id(vm, this) else {
        return Ok(JsVal::from_obj(
            vm.heap.alloc_array(Some(vm.array_proto), Vec::new()),
        ));
    };
    let sel = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let ids = vm
        .dom
        .as_ref()
        .map(|d| query_selector_in_subtree(&d.doc, nid, &sel, false))
        .unwrap_or_default();
    let vals: Vec<JsVal> = ids.into_iter().map(|id| wrap_node(vm, id)).collect();
    Ok(JsVal::from_obj(
        vm.heap.alloc_array(Some(vm.array_proto), vals),
    ))
}

fn doc_get_element_by_id(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let target_id = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let found = vm
        .dom
        .as_ref()
        .and_then(|d| find_by_id(&d.doc, d.doc.root, &target_id));
    Ok(found.map_or(JsVal::NULL, |id| wrap_node(vm, id)))
}

fn doc_query_selector(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let sel = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let found = vm.dom.as_ref().and_then(|d| {
        query_selector_in_subtree(&d.doc, d.doc.root, &sel, true)
            .into_iter()
            .next()
    });
    Ok(found.map_or(JsVal::NULL, |id| wrap_node(vm, id)))
}

fn doc_query_selector_all(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let sel = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let ids = vm
        .dom
        .as_ref()
        .map(|d| query_selector_in_subtree(&d.doc, d.doc.root, &sel, false))
        .unwrap_or_default();
    let vals: Vec<JsVal> = ids.into_iter().map(|id| wrap_node(vm, id)).collect();
    Ok(JsVal::from_obj(
        vm.heap.alloc_array(Some(vm.array_proto), vals),
    ))
}

fn doc_create_element(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let tag = vm
        .to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED))
        .to_ascii_lowercase();
    let Some(nid) = vm
        .dom
        .as_mut()
        .map(|d| d.doc.create_element(&tag, Namespace::Html, &[]))
    else {
        return Err(VmError::TypeError(String::from("no attached Document")));
    };
    try_upgrade_element(vm, nid)?;
    Ok(wrap_node(vm, nid))
}

fn doc_create_text_node(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let text = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let Some(nid) = vm.dom.as_mut().map(|d| d.doc.create_text(text)) else {
        return Err(VmError::TypeError(String::from("no attached Document")));
    };
    Ok(wrap_node(vm, nid))
}

fn doc_create_range(vm: &mut Vm, _this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    let root = vm.dom.as_ref().map_or(NodeId(0), |d| d.doc.root);
    Ok(create_range_obj(vm, DomRange::collapsed(root, 0)))
}

// --- classList methods ---

fn extract_classlist_node(vm: &Vm, this: JsVal) -> Option<NodeId> {
    let oid = this.as_obj()?;
    match vm.heap.get(oid)?.payload {
        ObjectPayload::DomClassList(nid) => Some(nid),
        _ => None,
    }
}

fn classlist_add(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(nid) = extract_classlist_node(vm, this) else {
        return Ok(JsVal::UNDEFINED);
    };
    let to_add: Vec<String> = args.iter().map(|&a| vm.to_string(a)).collect();
    let mut classes: Vec<String> = vm
        .dom
        .as_ref()
        .and_then(|d| d.doc.get_attribute(nid, "class"))
        .unwrap_or("")
        .split_ascii_whitespace()
        .map(str::to_owned)
        .collect();
    for cls in to_add {
        if !cls.is_empty() && !classes.contains(&cls) {
            classes.push(cls);
        }
    }
    set_attribute_with_hooks(vm, nid, "class", classes.join(" "))?;
    Ok(JsVal::UNDEFINED)
}

fn classlist_remove(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(nid) = extract_classlist_node(vm, this) else {
        return Ok(JsVal::UNDEFINED);
    };
    let to_remove: Vec<String> = args.iter().map(|&a| vm.to_string(a)).collect();
    let mut classes: Vec<String> = vm
        .dom
        .as_ref()
        .and_then(|d| d.doc.get_attribute(nid, "class"))
        .unwrap_or("")
        .split_ascii_whitespace()
        .map(str::to_owned)
        .collect();
    classes.retain(|c| !to_remove.contains(c));
    set_attribute_with_hooks(vm, nid, "class", classes.join(" "))?;
    Ok(JsVal::UNDEFINED)
}

fn classlist_toggle(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(nid) = extract_classlist_node(vm, this) else {
        return Ok(JsVal::FALSE);
    };
    let cls = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let force = args.get(1).copied().map(|v| vm.is_truthy(v));
    let mut classes: Vec<String> = vm
        .dom
        .as_ref()
        .and_then(|d| d.doc.get_attribute(nid, "class"))
        .unwrap_or("")
        .split_ascii_whitespace()
        .map(str::to_owned)
        .collect();
    let has = classes.contains(&cls);
    let should_have = force.unwrap_or(!has);
    if should_have && !has {
        classes.push(cls);
    } else if !should_have && has {
        classes.retain(|c| c != &cls);
    }
    set_attribute_with_hooks(vm, nid, "class", classes.join(" "))?;
    Ok(JsVal::from_bool(should_have))
}

fn classlist_contains(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(nid) = extract_classlist_node(vm, this) else {
        return Ok(JsVal::FALSE);
    };
    let cls = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let has = vm.dom.as_ref().is_some_and(|d| {
        d.doc
            .get_attribute(nid, "class")
            .unwrap_or("")
            .split_ascii_whitespace()
            .any(|c| c == cls)
    });
    Ok(JsVal::from_bool(has))
}
