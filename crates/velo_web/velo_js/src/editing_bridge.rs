//! Forms (`FormData`, `<input>`/`<textarea>`/`<select>` live state), `Range`/`Selection`,
//! `contenteditable="true"` editing (`beforeinput`/`input`), IME (`compositionstart`/`update`/`end`),
//! and `ClipboardEvent` / `DataTransfer`.

#![allow(clippy::unnecessary_wraps)]

use crate::dom_bridge::{create_event_object, dispatch_event_object, extract_node_id, wrap_node};
use crate::heap::{Callable, NativeFn, ObjectPayload};
use crate::value::{JsVal, ObjId, StrId};
use crate::vm::{Vm, VmError};
use crate::web_components::{MutationRecordData, record_mutation};
use velo_dom::{DomRange, NodeData, NodeId};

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

/// Installs `FormData`, `Range`, `Selection`, `DataTransfer`, `InputEvent`, `CompositionEvent`,
/// `ClipboardEvent`, and `window.getSelection()`.
pub fn install_editing_builtins(vm: &mut Vm) {
    // FormData
    def_native(vm, vm.formdata_proto, "append", fd_append);
    def_native(vm, vm.formdata_proto, "set", fd_set);
    def_native(vm, vm.formdata_proto, "get", fd_get);
    def_native(vm, vm.formdata_proto, "getAll", fd_get_all);
    def_native(vm, vm.formdata_proto, "has", fd_has);
    def_native(vm, vm.formdata_proto, "delete", fd_delete);
    def_native(vm, vm.formdata_proto, "entries", fd_entries);
    let _ = def_ctor(vm, "FormData", vm.formdata_proto, fd_ctor);

    // Range
    def_native(vm, vm.range_proto, "setStart", range_set_start);
    def_native(vm, vm.range_proto, "setEnd", range_set_end);
    def_native(vm, vm.range_proto, "collapse", range_collapse);
    def_native(
        vm,
        vm.range_proto,
        "selectNodeContents",
        range_select_node_contents,
    );
    def_native(vm, vm.range_proto, "deleteContents", range_delete_contents);
    def_native(vm, vm.range_proto, "toString", range_to_string);
    let _ = def_ctor(vm, "Range", vm.range_proto, range_ctor);

    // Selection
    def_native(vm, vm.selection_proto, "collapse", sel_collapse);
    def_native(vm, vm.selection_proto, "addRange", sel_add_range);
    def_native(vm, vm.selection_proto, "getRangeAt", sel_get_range_at);
    def_native(
        vm,
        vm.selection_proto,
        "removeAllRanges",
        sel_remove_all_ranges,
    );
    def_native(vm, vm.selection_proto, "toString", sel_to_string);
    def_native(vm, vm.global, "getSelection", global_get_selection);

    // DataTransfer
    def_native(vm, vm.datatransfer_proto, "setData", dt_set_data);
    def_native(vm, vm.datatransfer_proto, "getData", dt_get_data);
    let _ = def_ctor(vm, "DataTransfer", vm.datatransfer_proto, dt_ctor);

    // InputEvent / CompositionEvent / ClipboardEvent
    let _ = def_ctor(vm, "InputEvent", vm.event_proto, input_event_ctor);
    let _ = def_ctor(
        vm,
        "CompositionEvent",
        vm.event_proto,
        composition_event_ctor,
    );
    let _ = def_ctor(vm, "ClipboardEvent", vm.event_proto, clipboard_event_ctor);
}

/// Live property getter for `DomRange`, `DomSelection`, and `DataTransfer`.
pub fn get_editing_property(vm: &mut Vm, oid: ObjId, key: StrId) -> Option<Result<JsVal, VmError>> {
    let prop = vm.heap.strings.get(key).to_owned();
    match vm.heap.get(oid).map(|o| &o.payload) {
        Some(ObjectPayload::DomRange(r)) => {
            let r = *r;
            match prop.as_str() {
                "startContainer" => Some(Ok(wrap_node(vm, r.start_container))),
                "startOffset" => Some(Ok(JsVal::from_i32(r.start_offset as i32))),
                "endContainer" => Some(Ok(wrap_node(vm, r.end_container))),
                "endOffset" => Some(Ok(JsVal::from_i32(r.end_offset as i32))),
                "collapsed" => Some(Ok(JsVal::from_bool(r.is_collapsed()))),
                _ => None,
            }
        }
        Some(ObjectPayload::DomSelection) => {
            let range = vm.dom.as_ref().and_then(|d| d.selection.range);
            match prop.as_str() {
                "anchorNode" => Some(Ok(
                    range.map_or(JsVal::NULL, |r| wrap_node(vm, r.start_container))
                )),
                "anchorOffset" => Some(Ok(JsVal::from_i32(
                    range.map_or(0, |r| r.start_offset as i32),
                ))),
                "focusNode" => Some(Ok(
                    range.map_or(JsVal::NULL, |r| wrap_node(vm, r.end_container))
                )),
                "focusOffset" => Some(Ok(JsVal::from_i32(
                    range.map_or(0, |r| r.end_offset as i32),
                ))),
                "isCollapsed" => Some(Ok(JsVal::from_bool(range.is_none_or(|r| r.is_collapsed())))),
                "rangeCount" => Some(Ok(JsVal::from_i32(i32::from(range.is_some())))),
                _ => None,
            }
        }
        Some(ObjectPayload::DataTransfer(items)) => {
            if prop == "types" {
                let keys: Vec<String> = items.iter().map(|(k, _)| k.clone()).collect();
                let vals: Vec<JsVal> = keys
                    .into_iter()
                    .map(|k| JsVal::from_str(vm.heap.strings.intern(&k)))
                    .collect();
                return Some(Ok(JsVal::from_obj(
                    vm.heap.alloc_array(Some(vm.array_proto), vals),
                )));
            }
            None
        }
        _ => None,
    }
}

// --- FormData ---

fn fd_ctor(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let entries = if let Some(form_id) = args.first().copied().and_then(|v| extract_node_id(vm, v))
    {
        vm.dom
            .as_ref()
            .map(|d| d.doc.collect_form_data(form_id))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let obj = vm
        .heap
        .alloc(Some(vm.formdata_proto), ObjectPayload::FormData(entries));
    Ok(JsVal::from_obj(obj))
}

fn fd_append(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Ok(JsVal::UNDEFINED);
    };
    let k = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let v = vm.to_string(args.get(1).copied().unwrap_or(JsVal::UNDEFINED));
    if let Some(obj) = vm.heap.get_mut(oid)
        && let ObjectPayload::FormData(entries) = &mut obj.payload
    {
        entries.push((k, v));
    }
    Ok(JsVal::UNDEFINED)
}

fn fd_set(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Ok(JsVal::UNDEFINED);
    };
    let k = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let v = vm.to_string(args.get(1).copied().unwrap_or(JsVal::UNDEFINED));
    if let Some(obj) = vm.heap.get_mut(oid)
        && let ObjectPayload::FormData(entries) = &mut obj.payload
    {
        entries.retain(|(ek, _)| ek != &k);
        entries.push((k, v));
    }
    Ok(JsVal::UNDEFINED)
}

fn fd_get(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Ok(JsVal::NULL);
    };
    let k = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let found = vm.heap.get(oid).and_then(|o| match &o.payload {
        ObjectPayload::FormData(entries) => entries
            .iter()
            .find(|(ek, _)| ek == &k)
            .map(|(_, v)| v.clone()),
        _ => None,
    });
    Ok(found.map_or(JsVal::NULL, |s| JsVal::from_str(vm.heap.strings.intern(&s))))
}

fn fd_get_all(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Ok(JsVal::from_obj(
            vm.heap.alloc_array(Some(vm.array_proto), Vec::new()),
        ));
    };
    let k = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let matches: Vec<String> = vm
        .heap
        .get(oid)
        .and_then(|o| match &o.payload {
            ObjectPayload::FormData(entries) => Some(
                entries
                    .iter()
                    .filter(|(ek, _)| ek == &k)
                    .map(|(_, v)| v.clone())
                    .collect(),
            ),
            _ => None,
        })
        .unwrap_or_default();
    let vals: Vec<JsVal> = matches
        .into_iter()
        .map(|s| JsVal::from_str(vm.heap.strings.intern(&s)))
        .collect();
    Ok(JsVal::from_obj(
        vm.heap.alloc_array(Some(vm.array_proto), vals),
    ))
}

fn fd_has(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Ok(JsVal::FALSE);
    };
    let k = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let has = vm.heap.get(oid).is_some_and(|o| match &o.payload {
        ObjectPayload::FormData(entries) => entries.iter().any(|(ek, _)| ek == &k),
        _ => false,
    });
    Ok(JsVal::from_bool(has))
}

fn fd_delete(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Ok(JsVal::UNDEFINED);
    };
    let k = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    if let Some(obj) = vm.heap.get_mut(oid)
        && let ObjectPayload::FormData(entries) = &mut obj.payload
    {
        entries.retain(|(ek, _)| ek != &k);
    }
    Ok(JsVal::UNDEFINED)
}

fn fd_entries(vm: &mut Vm, this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    let pairs: Vec<(String, String)> = this
        .as_obj()
        .and_then(|oid| vm.heap.get(oid))
        .and_then(|o| match &o.payload {
            ObjectPayload::FormData(e) => Some(e.clone()),
            _ => None,
        })
        .unwrap_or_default();
    let mut out = Vec::with_capacity(pairs.len());
    for (k, v) in pairs {
        let ks = JsVal::from_str(vm.heap.strings.intern(&k));
        let vs = JsVal::from_str(vm.heap.strings.intern(&v));
        let pair = vm.heap.alloc_array(Some(vm.array_proto), vec![ks, vs]);
        out.push(JsVal::from_obj(pair));
    }
    Ok(JsVal::from_obj(
        vm.heap.alloc_array(Some(vm.array_proto), out),
    ))
}

// --- Range & Selection ---

pub fn create_range_obj(vm: &mut Vm, range: DomRange) -> JsVal {
    let obj = vm
        .heap
        .alloc(Some(vm.range_proto), ObjectPayload::DomRange(range));
    JsVal::from_obj(obj)
}

fn range_ctor(vm: &mut Vm, _this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    let root = vm.dom.as_ref().map_or(NodeId(0), |d| d.doc.root);
    Ok(create_range_obj(vm, DomRange::collapsed(root, 0)))
}

fn range_set_start(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let (Some(oid), Some(node)) = (
        this.as_obj(),
        args.first().copied().and_then(|v| extract_node_id(vm, v)),
    ) else {
        return Ok(JsVal::UNDEFINED);
    };
    let off = args
        .get(1)
        .map_or(0, |&v| vm.to_number(v).max(0.0) as usize);
    if let Some(obj) = vm.heap.get_mut(oid)
        && let ObjectPayload::DomRange(r) = &mut obj.payload
    {
        r.start_container = node;
        r.start_offset = off;
    }
    Ok(JsVal::UNDEFINED)
}

fn range_set_end(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let (Some(oid), Some(node)) = (
        this.as_obj(),
        args.first().copied().and_then(|v| extract_node_id(vm, v)),
    ) else {
        return Ok(JsVal::UNDEFINED);
    };
    let off = args
        .get(1)
        .map_or(0, |&v| vm.to_number(v).max(0.0) as usize);
    if let Some(obj) = vm.heap.get_mut(oid)
        && let ObjectPayload::DomRange(r) = &mut obj.payload
    {
        r.end_container = node;
        r.end_offset = off;
    }
    Ok(JsVal::UNDEFINED)
}

fn range_collapse(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let to_start = args.first().copied().is_some_and(|v| vm.is_truthy(v));
    if let Some(oid) = this.as_obj()
        && let Some(obj) = vm.heap.get_mut(oid)
        && let ObjectPayload::DomRange(r) = &mut obj.payload
    {
        if to_start {
            r.end_container = r.start_container;
            r.end_offset = r.start_offset;
        } else {
            r.start_container = r.end_container;
            r.start_offset = r.end_offset;
        }
    }
    Ok(JsVal::UNDEFINED)
}

fn range_select_node_contents(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let (Some(oid), Some(node)) = (
        this.as_obj(),
        args.first().copied().and_then(|v| extract_node_id(vm, v)),
    ) else {
        return Ok(JsVal::UNDEFINED);
    };
    let end_off = vm.dom.as_ref().map_or(0, |d| match &d.doc.node(node).data {
        NodeData::Text(t) => t.chars().count(),
        _ => d.doc.children(node).len(),
    });
    if let Some(obj) = vm.heap.get_mut(oid)
        && let ObjectPayload::DomRange(r) = &mut obj.payload
    {
        r.start_container = node;
        r.start_offset = 0;
        r.end_container = node;
        r.end_offset = end_off;
    }
    Ok(JsVal::UNDEFINED)
}

fn range_delete_contents(vm: &mut Vm, this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Ok(JsVal::UNDEFINED);
    };
    let Some(range) = vm.heap.get(oid).and_then(|o| match o.payload {
        ObjectPayload::DomRange(r) => Some(r),
        _ => None,
    }) else {
        return Ok(JsVal::UNDEFINED);
    };
    if let Some(dom) = &mut vm.dom {
        let collapsed = dom.doc.range_delete_contents(range);
        dom.dirty = true;
        if let Some(obj) = vm.heap.get_mut(oid)
            && let ObjectPayload::DomRange(r) = &mut obj.payload
        {
            *r = collapsed;
        }
    }
    Ok(JsVal::UNDEFINED)
}

fn range_to_string(vm: &mut Vm, this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(range) = this
        .as_obj()
        .and_then(|oid| vm.heap.get(oid))
        .and_then(|o| match o.payload {
            ObjectPayload::DomRange(r) => Some(r),
            _ => None,
        })
    else {
        return Ok(JsVal::from_str(vm.heap.strings.intern("")));
    };
    let s = vm
        .dom
        .as_ref()
        .map(|d| d.doc.range_to_string(range))
        .unwrap_or_default();
    Ok(JsVal::from_str(vm.heap.strings.intern(&s)))
}

pub fn global_get_selection(vm: &mut Vm, _this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    let obj = vm
        .heap
        .alloc(Some(vm.selection_proto), ObjectPayload::DomSelection);
    Ok(JsVal::from_obj(obj))
}

fn sel_collapse(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(node) = args.first().copied().and_then(|v| extract_node_id(vm, v)) else {
        return Ok(JsVal::UNDEFINED);
    };
    let off = args
        .get(1)
        .map_or(0, |&v| vm.to_number(v).max(0.0) as usize);
    if let Some(dom) = &mut vm.dom {
        dom.selection.range = Some(DomRange::collapsed(node, off));
    }
    Ok(JsVal::UNDEFINED)
}

fn sel_add_range(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(range) = args
        .first()
        .copied()
        .and_then(JsVal::as_obj)
        .and_then(|oid| vm.heap.get(oid))
        .and_then(|o| match o.payload {
            ObjectPayload::DomRange(r) => Some(r),
            _ => None,
        })
    else {
        return Ok(JsVal::UNDEFINED);
    };
    if let Some(dom) = &mut vm.dom {
        dom.selection.range = Some(range);
    }
    Ok(JsVal::UNDEFINED)
}

fn sel_get_range_at(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let idx = args.first().map_or(0, |&v| vm.to_number(v) as usize);
    if idx == 0
        && let Some(range) = vm.dom.as_ref().and_then(|d| d.selection.range)
    {
        return Ok(create_range_obj(vm, range));
    }
    Err(VmError::RangeError(String::from(
        "Selection range index out of bounds",
    )))
}

fn sel_remove_all_ranges(vm: &mut Vm, _this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    if let Some(dom) = &mut vm.dom {
        dom.selection.range = None;
    }
    Ok(JsVal::UNDEFINED)
}

fn sel_to_string(vm: &mut Vm, _this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    let s = vm
        .dom
        .as_ref()
        .and_then(|d| d.selection.range.map(|r| d.doc.range_to_string(r)))
        .unwrap_or_default();
    Ok(JsVal::from_str(vm.heap.strings.intern(&s)))
}

// --- DataTransfer & Editing Events ---

fn dt_ctor(vm: &mut Vm, _this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    let obj = vm.heap.alloc(
        Some(vm.datatransfer_proto),
        ObjectPayload::DataTransfer(Vec::new()),
    );
    Ok(JsVal::from_obj(obj))
}

fn dt_set_data(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Ok(JsVal::UNDEFINED);
    };
    let fmt = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let data = vm.to_string(args.get(1).copied().unwrap_or(JsVal::UNDEFINED));
    if let Some(obj) = vm.heap.get_mut(oid)
        && let ObjectPayload::DataTransfer(items) = &mut obj.payload
    {
        items.retain(|(k, _)| k != &fmt);
        items.push((fmt, data));
    }
    Ok(JsVal::UNDEFINED)
}

fn dt_get_data(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Ok(JsVal::from_str(vm.heap.strings.intern("")));
    };
    let fmt = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let found = vm
        .heap
        .get(oid)
        .and_then(|o| match &o.payload {
            ObjectPayload::DataTransfer(items) => items
                .iter()
                .find(|(k, _)| k == &fmt)
                .map(|(_, v)| v.clone()),
            _ => None,
        })
        .unwrap_or_default();
    Ok(JsVal::from_str(vm.heap.strings.intern(&found)))
}

fn input_event_ctor(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let ev_type = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let mut bubbles = true;
    let mut cancelable = ev_type == "beforeinput";
    let mut input_type = String::new();
    let mut data: Option<String> = None;
    let mut is_composing = false;
    if let Some(init) = args.get(1).copied().and_then(JsVal::as_obj) {
        let kb = vm.heap.strings.intern("bubbles");
        let kc = vm.heap.strings.intern("cancelable");
        let kit = vm.heap.strings.intern("inputType");
        let kd = vm.heap.strings.intern("data");
        let kic = vm.heap.strings.intern("isComposing");
        if let Some(v) = vm.heap.get_own(init, kb) {
            bubbles = vm.is_truthy(v);
        }
        if let Some(v) = vm.heap.get_own(init, kc) {
            cancelable = vm.is_truthy(v);
        }
        if let Some(v) = vm.heap.get_own(init, kit) {
            input_type = vm.to_string(v);
        }
        if let Some(v) = vm.heap.get_own(init, kd)
            && !v.is_nullish()
        {
            data = Some(vm.to_string(v));
        }
        if let Some(v) = vm.heap.get_own(init, kic) {
            is_composing = vm.is_truthy(v);
        }
    }
    Ok(JsVal::from_obj(create_input_event(
        vm,
        &ev_type,
        bubbles,
        cancelable,
        &input_type,
        data.as_deref(),
        is_composing,
    )))
}

fn composition_event_ctor(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let ev_type = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let mut data = String::new();
    if let Some(init) = args.get(1).copied().and_then(JsVal::as_obj) {
        let kd = vm.heap.strings.intern("data");
        if let Some(v) = vm.heap.get_own(init, kd)
            && !v.is_nullish()
        {
            data = vm.to_string(v);
        }
    }
    Ok(JsVal::from_obj(create_composition_event(
        vm, &ev_type, &data,
    )))
}

fn clipboard_event_ctor(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let ev_type = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let mut dt_obj = None;
    if let Some(init) = args.get(1).copied().and_then(JsVal::as_obj) {
        let kcd = vm.heap.strings.intern("clipboardData");
        dt_obj = vm.heap.get_own(init, kcd).and_then(JsVal::as_obj);
    }
    let dt = dt_obj.unwrap_or_else(|| {
        vm.heap.alloc(
            Some(vm.datatransfer_proto),
            ObjectPayload::DataTransfer(Vec::new()),
        )
    });
    Ok(JsVal::from_obj(create_clipboard_event(vm, &ev_type, dt)))
}

fn create_input_event(
    vm: &mut Vm,
    ev_type: &str,
    bubbles: bool,
    cancelable: bool,
    input_type: &str,
    data: Option<&str>,
    is_composing: bool,
) -> ObjId {
    let ev = create_event_object(vm, ev_type, bubbles, cancelable, true, JsVal::NULL);
    let kit = vm.heap.strings.intern("inputType");
    let vit = vm.heap.strings.intern(input_type);
    let kd = vm.heap.strings.intern("data");
    let vd = data.map_or(JsVal::NULL, |s| JsVal::from_str(vm.heap.strings.intern(s)));
    let kic = vm.heap.strings.intern("isComposing");
    vm.heap.set_prop_ic(ev, kit, JsVal::from_str(vit), None);
    vm.heap.set_prop_ic(ev, kd, vd, None);
    vm.heap
        .set_prop_ic(ev, kic, JsVal::from_bool(is_composing), None);
    ev
}

fn create_composition_event(vm: &mut Vm, ev_type: &str, data: &str) -> ObjId {
    let ev = create_event_object(
        vm,
        ev_type,
        true,
        ev_type == "compositionstart",
        true,
        JsVal::NULL,
    );
    let kd = vm.heap.strings.intern("data");
    let vd = vm.heap.strings.intern(data);
    vm.heap.set_prop_ic(ev, kd, JsVal::from_str(vd), None);
    ev
}

fn create_clipboard_event(vm: &mut Vm, ev_type: &str, dt: ObjId) -> ObjId {
    let ev = create_event_object(vm, ev_type, true, true, true, JsVal::NULL);
    let kcd = vm.heap.strings.intern("clipboardData");
    vm.heap.set_prop_ic(ev, kcd, JsVal::from_obj(dt), None);
    ev
}

// --- High-level `contenteditable` editing, IME & Clipboard pipelines ---

fn editable_target_for_range(vm: &Vm, range: DomRange) -> Option<NodeId> {
    let dom = vm.dom.as_ref()?;
    let target = match dom.doc.node(range.start_container).data {
        NodeData::Text(_) => dom.doc.node(range.start_container).parent?,
        _ => range.start_container,
    };
    dom.doc.is_content_editable(target).then_some(target)
}

/// Inserts text at the active `Selection` inside a `contenteditable="true"` host,
/// dispatching cancelable `beforeinput`, updating text & caret, recording `MutationObserver`
/// `characterData`, and dispatching `input`.
pub fn edit_insert_text(vm: &mut Vm, text: &str, input_type: &str) -> Result<bool, VmError> {
    let Some(range) = vm.dom.as_ref().and_then(|d| d.selection.range) else {
        return Ok(false);
    };
    let Some(target) = editable_target_for_range(vm, range) else {
        return Ok(false);
    };

    let before_ev =
        create_input_event(vm, "beforeinput", true, true, input_type, Some(text), false);
    let prevented = dispatch_event_object(vm, target, before_ev)?;
    if prevented {
        return Ok(false);
    }

    let Some((next_range, text_node, old_text)) = vm.dom.as_mut().map(|dom| {
        let res = dom.doc.edit_insert_text(range, text);
        dom.selection.range = Some(res.0);
        dom.dirty = true;
        res
    }) else {
        return Ok(false);
    };

    let _ = next_range;
    record_mutation(
        vm,
        &MutationRecordData {
            kind: "characterData",
            target: text_node,
            added: Vec::new(),
            removed: Vec::new(),
            attr_name: None,
            old_value: Some(old_text),
        },
    );

    let input_ev = create_input_event(vm, "input", true, false, input_type, Some(text), false);
    let _ = dispatch_event_object(vm, target, input_ev)?;
    Ok(true)
}

/// Deletes one character backward (or active selection) inside a `contenteditable="true"` host,
/// firing `beforeinput` (`deleteContentBackward`) and `input`.
pub fn edit_delete_backward(vm: &mut Vm) -> Result<bool, VmError> {
    let Some(range) = vm.dom.as_ref().and_then(|d| d.selection.range) else {
        return Ok(false);
    };
    let Some(target) = editable_target_for_range(vm, range) else {
        return Ok(false);
    };

    let before_ev = create_input_event(
        vm,
        "beforeinput",
        true,
        true,
        "deleteContentBackward",
        None,
        false,
    );
    let prevented = dispatch_event_object(vm, target, before_ev)?;
    if prevented {
        return Ok(false);
    }

    let Some((_, text_node, old_text)) = vm.dom.as_mut().map(|dom| {
        let res = dom.doc.edit_delete_backward(range);
        dom.selection.range = Some(res.0);
        dom.dirty = true;
        res
    }) else {
        return Ok(false);
    };

    record_mutation(
        vm,
        &MutationRecordData {
            kind: "characterData",
            target: text_node,
            added: Vec::new(),
            removed: Vec::new(),
            attr_name: None,
            old_value: Some(old_text),
        },
    );

    let input_ev = create_input_event(
        vm,
        "input",
        true,
        false,
        "deleteContentBackward",
        None,
        false,
    );
    let _ = dispatch_event_object(vm, target, input_ev)?;
    Ok(true)
}

/// Begins an IME composition session at the active `Selection` (`compositionstart`).
pub fn composition_start(vm: &mut Vm, initial_data: &str) -> Result<bool, VmError> {
    let Some(range) = vm.dom.as_ref().and_then(|d| d.selection.range) else {
        return Ok(false);
    };
    let Some(target) = editable_target_for_range(vm, range) else {
        return Ok(false);
    };
    let (tn, off) = match &mut vm.dom {
        Some(dom) => {
            let collapsed = dom.doc.range_delete_contents(range);
            let (tn, off) = dom
                .doc
                .ensure_editable_text_node(collapsed.start_container, collapsed.start_offset);
            dom.active_composition = Some((tn, off, 0));
            dom.selection.range = Some(DomRange::collapsed(tn, off));
            (tn, off)
        }
        None => return Ok(false),
    };
    let _ = (tn, off);
    let ev = create_composition_event(vm, "compositionstart", initial_data);
    let _ = dispatch_event_object(vm, target, ev)?;
    Ok(true)
}

/// Updates the active IME composition span in place (`compositionupdate` + composing `input`).
pub fn composition_update(vm: &mut Vm, data: &str) -> Result<bool, VmError> {
    let Some((tn, start_off, old_len)) = vm.dom.as_ref().and_then(|d| d.active_composition) else {
        return Ok(false);
    };
    let span = DomRange {
        start_container: tn,
        start_offset: start_off,
        end_container: tn,
        end_offset: start_off + old_len,
    };
    let Some(target) = editable_target_for_range(vm, span) else {
        return Ok(false);
    };

    let old_text = match &mut vm.dom {
        Some(dom) => {
            let (next_r, _, old) = dom.doc.edit_insert_text(span, data);
            dom.active_composition = Some((tn, start_off, data.chars().count()));
            dom.selection.range = Some(next_r);
            dom.dirty = true;
            old
        }
        None => return Ok(false),
    };
    record_mutation(
        vm,
        &MutationRecordData {
            kind: "characterData",
            target: tn,
            added: Vec::new(),
            removed: Vec::new(),
            attr_name: None,
            old_value: Some(old_text),
        },
    );

    let comp_ev = create_composition_event(vm, "compositionupdate", data);
    let _ = dispatch_event_object(vm, target, comp_ev)?;
    let inp_ev = create_input_event(
        vm,
        "input",
        true,
        false,
        "insertCompositionText",
        Some(data),
        true,
    );
    let _ = dispatch_event_object(vm, target, inp_ev)?;
    Ok(true)
}

/// Commits the active IME composition text (`compositionend` + final `input`).
pub fn composition_end(vm: &mut Vm, final_data: &str) -> Result<bool, VmError> {
    let Some((tn, start_off, old_len)) = vm.dom.as_mut().and_then(|d| d.active_composition.take())
    else {
        return Ok(false);
    };
    let span = DomRange {
        start_container: tn,
        start_offset: start_off,
        end_container: tn,
        end_offset: start_off + old_len,
    };
    let Some(target) = editable_target_for_range(vm, span) else {
        return Ok(false);
    };

    let old_text = match &mut vm.dom {
        Some(dom) => {
            let (next_r, _, old) = dom.doc.edit_insert_text(span, final_data);
            dom.selection.range = Some(next_r);
            dom.dirty = true;
            old
        }
        None => return Ok(false),
    };
    record_mutation(
        vm,
        &MutationRecordData {
            kind: "characterData",
            target: tn,
            added: Vec::new(),
            removed: Vec::new(),
            attr_name: None,
            old_value: Some(old_text),
        },
    );

    let comp_ev = create_composition_event(vm, "compositionend", final_data);
    let _ = dispatch_event_object(vm, target, comp_ev)?;
    let inp_ev = create_input_event(
        vm,
        "input",
        true,
        false,
        "insertFromComposition",
        Some(final_data),
        false,
    );
    let _ = dispatch_event_object(vm, target, inp_ev)?;
    Ok(true)
}

/// Dispatches a cancelable `ClipboardEvent("paste")` with `text/plain` payload; if not
/// prevented and the selection is inside `contenteditable`, inserts the pasted text.
pub fn dispatch_paste(vm: &mut Vm, text: &str) -> Result<bool, VmError> {
    let Some(range) = vm.dom.as_ref().and_then(|d| d.selection.range) else {
        return Ok(false);
    };
    let Some(target) = editable_target_for_range(vm, range) else {
        return Ok(false);
    };
    let dt = vm.heap.alloc(
        Some(vm.datatransfer_proto),
        ObjectPayload::DataTransfer(vec![(String::from("text/plain"), text.to_owned())]),
    );
    let ev = create_clipboard_event(vm, "paste", dt);
    let prevented = dispatch_event_object(vm, target, ev)?;
    if prevented {
        return Ok(false);
    }
    edit_insert_text(vm, text, "insertFromPaste")
}
