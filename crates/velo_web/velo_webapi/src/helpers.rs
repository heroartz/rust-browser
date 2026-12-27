//! Shared JS interop helpers, byte-buffer extraction, JSON/IDB value conversion,
//! and cyclic-safe `structuredClone`.

#![allow(clippy::unnecessary_wraps)]

use std::collections::HashMap;
use velo_js::heap::{BoundHostFn, Callable, NativeFn, ObjectPayload, TypedArrayKind};
use velo_js::{JsVal, ObjId, ValKind, Vm, VmError};

pub fn def_native(vm: &mut Vm, target: ObjId, name: &'static str, func: NativeFn) {
    let fn_obj = vm.heap.alloc(
        Some(vm.function_proto),
        ObjectPayload::Function(Callable::Native { name, func }),
    );
    let key = vm.heap.strings.intern(name);
    vm.heap
        .set_prop_ic(target, key, JsVal::from_obj(fn_obj), None);
}

pub fn def_host_fn(
    vm: &mut Vm,
    target: ObjId,
    name: &'static str,
    kept_objs: Vec<ObjId>,
    func: BoundHostFn,
) -> ObjId {
    let fn_obj = vm
        .heap
        .alloc_host_closure(Some(vm.function_proto), name, kept_objs, func);
    let key = vm.heap.strings.intern(name);
    vm.heap
        .set_prop_ic(target, key, JsVal::from_obj(fn_obj), None);
    fn_obj
}

pub fn def_global_host_ctor(
    vm: &mut Vm,
    name: &'static str,
    proto: ObjId,
    kept_objs: Vec<ObjId>,
    func: BoundHostFn,
) -> ObjId {
    let ctor = vm
        .heap
        .alloc_host_closure(Some(vm.function_proto), name, kept_objs, func);
    let pk = vm.heap.strings.intern("prototype");
    let ck = vm.heap.strings.intern("constructor");
    vm.heap.set_prop_ic(ctor, pk, JsVal::from_obj(proto), None);
    vm.heap.set_prop_ic(proto, ck, JsVal::from_obj(ctor), None);
    let gk = vm.heap.strings.intern(name);
    vm.heap
        .set_prop_ic(vm.global, gk, JsVal::from_obj(ctor), None);
    ctor
}

pub fn set_prop_str(vm: &mut Vm, target: ObjId, key: &str, val: &str) {
    let k = vm.heap.strings.intern(key);
    let v = vm.heap.strings.intern(val);
    vm.heap.set_prop_ic(target, k, JsVal::from_str(v), None);
}

pub fn set_prop_val(vm: &mut Vm, target: ObjId, key: &str, val: JsVal) {
    let k = vm.heap.strings.intern(key);
    vm.heap.set_prop_ic(target, k, val, None);
}

pub fn get_prop_str(vm: &mut Vm, target: ObjId, key: &str) -> Option<String> {
    let k = vm.heap.strings.intern(key);
    let v = vm.heap.get_prop_ic(target, k, None)?;
    if v.is_nullish() {
        None
    } else {
        Some(vm.to_string(v))
    }
}

pub fn get_prop_val(vm: &mut Vm, target: ObjId, key: &str) -> Option<JsVal> {
    let k = vm.heap.strings.intern(key);
    vm.heap.get_prop_ic(target, k, None)
}

/// Allocates a JS `ArrayBuffer` owning `bytes`.
pub fn bytes_to_arraybuffer(vm: &mut Vm, bytes: Vec<u8>) -> JsVal {
    let buf = vm.heap.alloc(
        Some(vm.arraybuffer_proto),
        ObjectPayload::ArrayBuffer(bytes),
    );
    JsVal::from_obj(buf)
}

/// Allocates a JS `Uint8Array` backed by a fresh `ArrayBuffer` containing `bytes`.
pub fn bytes_to_uint8array(vm: &mut Vm, bytes: Vec<u8>) -> JsVal {
    let len = bytes.len();
    let buf = vm.heap.alloc(
        Some(vm.arraybuffer_proto),
        ObjectPayload::ArrayBuffer(bytes),
    );
    let ta = vm.heap.alloc(
        Some(vm.typedarray_proto),
        ObjectPayload::TypedArray {
            kind: TypedArrayKind::Uint8,
            buffer: buf,
            byte_offset: 0,
            length: len,
        },
    );
    JsVal::from_obj(ta)
}

/// Extracts raw bytes from an `ArrayBuffer`, `TypedArray`, `String` (UTF-8), or byte `Array`.
pub fn extract_bytes(vm: &Vm, val: JsVal) -> Result<Vec<u8>, VmError> {
    if let Some(sid) = val.as_str() {
        return Ok(vm.heap.strings.get(sid).as_bytes().to_vec());
    }
    let Some(oid) = val.as_obj() else {
        return Err(VmError::TypeError(String::from(
            "expected ArrayBuffer, TypedArray, or string",
        )));
    };
    let Some(obj) = vm.heap.get(oid) else {
        return Err(VmError::TypeError(String::from("invalid buffer object")));
    };
    match &obj.payload {
        ObjectPayload::ArrayBuffer(b) => Ok(b.clone()),
        ObjectPayload::SharedArrayBuffer(b) => Ok(b.borrow().clone()),
        ObjectPayload::TypedArray {
            kind,
            buffer,
            byte_offset,
            length,
        } => {
            let byte_len = length * kind.element_bytes();
            let slice_from = |buf: &[u8]| {
                let end = byte_offset.saturating_add(byte_len).min(buf.len());
                if *byte_offset <= end {
                    buf[*byte_offset..end].to_vec()
                } else {
                    Vec::new()
                }
            };
            match vm.heap.get(*buffer).map(|o| &o.payload) {
                Some(ObjectPayload::ArrayBuffer(buf)) => Ok(slice_from(buf)),
                Some(ObjectPayload::SharedArrayBuffer(shared)) => Ok(slice_from(&shared.borrow())),
                _ => Ok(Vec::new()),
            }
        }
        ObjectPayload::Array(elems) => Ok(elems
            .iter()
            .map(|&v| vm.to_number(v) as i64 as u8)
            .collect()),
        _ => Err(VmError::TypeError(String::from(
            "value is not a BufferSource",
        ))),
    }
}

/// Transfers (neuters) an `ArrayBuffer`, returning its owned bytes and emptying the original.
pub fn detach_array_buffer(vm: &mut Vm, buf_id: ObjId) -> Option<Vec<u8>> {
    let obj = vm.heap.get_mut(buf_id)?;
    if let ObjectPayload::ArrayBuffer(bytes) = &mut obj.payload {
        Some(std::mem::take(bytes))
    } else {
        None
    }
}

/// Converts a `JsVal` into a `serde_json::Value` (for IndexedDB persistence & worker messaging).
pub fn js_to_json(vm: &Vm, val: JsVal) -> Result<serde_json::Value, VmError> {
    let mut visited = Vec::new();
    js_to_json_inner(vm, val, &mut visited)
}

fn js_to_json_inner(
    vm: &Vm,
    val: JsVal,
    visited: &mut Vec<ObjId>,
) -> Result<serde_json::Value, VmError> {
    match val.kind() {
        ValKind::Undefined | ValKind::Null | ValKind::Sym(_) => Ok(serde_json::Value::Null),
        ValKind::Bool(b) => Ok(serde_json::Value::Bool(b)),
        ValKind::Int(i) => Ok(serde_json::Value::Number(serde_json::Number::from(i))),
        ValKind::Float(f) => Ok(serde_json::Number::from_f64(f)
            .map_or(serde_json::Value::Null, serde_json::Value::Number)),
        ValKind::Str(sid) => Ok(serde_json::Value::String(
            vm.heap.strings.get(sid).to_owned(),
        )),
        ValKind::Obj(oid) => {
            if visited.contains(&oid) {
                return Err(VmError::TypeError(String::from(
                    "cyclic object cannot be serialized",
                )));
            }
            visited.push(oid);
            let res = match vm.heap.get(oid).map(|o| &o.payload) {
                Some(ObjectPayload::Array(elems)) => {
                    let mut out = Vec::with_capacity(elems.len());
                    for &e in elems {
                        out.push(js_to_json_inner(vm, e, visited)?);
                    }
                    Ok(serde_json::Value::Array(out))
                }
                Some(ObjectPayload::ArrayBuffer(bytes)) => {
                    let mut map = serde_json::Map::new();
                    map.insert(
                        String::from("__velo_ab"),
                        serde_json::Value::Array(
                            bytes
                                .iter()
                                .map(|&b| serde_json::Value::Number(serde_json::Number::from(b)))
                                .collect(),
                        ),
                    );
                    Ok(serde_json::Value::Object(map))
                }
                _ => {
                    let mut map = serde_json::Map::new();
                    for (k, v) in vm.own_key_value_pairs(oid) {
                        if !v.is_undefined() {
                            map.insert(
                                vm.heap.strings.get(k).to_owned(),
                                js_to_json_inner(vm, v, visited)?,
                            );
                        }
                    }
                    Ok(serde_json::Value::Object(map))
                }
            };
            let _ = visited.pop();
            res
        }
    }
}

/// Converts a `serde_json::Value` back into a heap `JsVal`.
pub fn json_to_js(vm: &mut Vm, val: &serde_json::Value) -> JsVal {
    match val {
        serde_json::Value::Null => JsVal::NULL,
        serde_json::Value::Bool(b) => JsVal::from_bool(*b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64()
                && let Ok(i32_v) = i32::try_from(i)
            {
                return JsVal::from_i32(i32_v);
            }
            JsVal::from_f64(n.as_f64().unwrap_or(0.0))
        }
        serde_json::Value::String(s) => JsVal::from_str(vm.heap.strings.intern(s)),
        serde_json::Value::Array(items) => {
            let elems: Vec<JsVal> = items.iter().map(|i| json_to_js(vm, i)).collect();
            JsVal::from_obj(vm.heap.alloc_array(Some(vm.array_proto), elems))
        }
        serde_json::Value::Object(map) => {
            if map.len() == 1
                && let Some(serde_json::Value::Array(arr)) = map.get("__velo_ab")
            {
                let bytes: Vec<u8> = arr.iter().map(|v| v.as_u64().unwrap_or(0) as u8).collect();
                return bytes_to_arraybuffer(vm, bytes);
            }
            let obj = vm.heap.alloc_plain(Some(vm.object_proto));
            for (k, v) in map {
                let kid = vm.heap.strings.intern(k);
                let jv = json_to_js(vm, v);
                vm.heap.set_prop_ic(obj, kid, jv, None);
            }
            JsVal::from_obj(obj)
        }
    }
}

/// WHATWG `structuredClone(value)` supporting cyclic graphs, Array, Object, Map, Set,
/// ArrayBuffer, TypedArray, and RegExp.
pub fn structured_clone_val(vm: &mut Vm, val: JsVal) -> Result<JsVal, VmError> {
    let mut seen: HashMap<ObjId, ObjId> = HashMap::new();
    clone_inner(vm, val, &mut seen)
}

enum CloneKindSnap {
    Plain(Vec<(velo_js::StrId, JsVal)>),
    Array(Vec<JsVal>),
    Map(Vec<(JsVal, JsVal)>),
    Set(Vec<JsVal>),
    ArrayBuffer(Vec<u8>),
    TypedArray(TypedArrayKind, ObjId, usize, usize),
    RegExp(String, String),
    Uncloneable,
}

fn clone_inner(
    vm: &mut Vm,
    val: JsVal,
    seen: &mut HashMap<ObjId, ObjId>,
) -> Result<JsVal, VmError> {
    let Some(oid) = val.as_obj() else {
        return Ok(val);
    };
    if let Some(&cloned) = seen.get(&oid) {
        return Ok(JsVal::from_obj(cloned));
    }

    let snap = match vm.heap.get(oid).map(|o| &o.payload) {
        Some(ObjectPayload::Plain) => CloneKindSnap::Plain(vm.own_key_value_pairs(oid)),
        Some(ObjectPayload::Array(e)) => CloneKindSnap::Array(e.clone()),
        Some(ObjectPayload::Map(e)) => CloneKindSnap::Map(e.clone()),
        Some(ObjectPayload::Set(e)) => CloneKindSnap::Set(e.clone()),
        Some(ObjectPayload::ArrayBuffer(b)) => CloneKindSnap::ArrayBuffer(b.clone()),
        Some(ObjectPayload::TypedArray {
            kind,
            buffer,
            byte_offset,
            length,
        }) => CloneKindSnap::TypedArray(*kind, *buffer, *byte_offset, *length),
        Some(ObjectPayload::RegExp { pattern, flags, .. }) => {
            CloneKindSnap::RegExp(pattern.clone(), flags.clone())
        }
        _ => CloneKindSnap::Uncloneable,
    };

    match snap {
        CloneKindSnap::Plain(pairs) => {
            let dst = vm.heap.alloc_plain(Some(vm.object_proto));
            seen.insert(oid, dst);
            for (k, v) in pairs {
                let cv = clone_inner(vm, v, seen)?;
                vm.heap.set_prop_ic(dst, k, cv, None);
            }
            Ok(JsVal::from_obj(dst))
        }
        CloneKindSnap::Array(elems) => {
            let dst = vm.heap.alloc_array(Some(vm.array_proto), Vec::new());
            seen.insert(oid, dst);
            let mut cloned_elems = Vec::with_capacity(elems.len());
            for e in elems {
                cloned_elems.push(clone_inner(vm, e, seen)?);
            }
            if let Some(o) = vm.heap.get_mut(dst)
                && let ObjectPayload::Array(slot) = &mut o.payload
            {
                *slot = cloned_elems;
            }
            Ok(JsVal::from_obj(dst))
        }
        CloneKindSnap::Map(entries) => {
            let dst = vm
                .heap
                .alloc(Some(vm.map_proto), ObjectPayload::Map(Vec::new()));
            seen.insert(oid, dst);
            let mut cloned_entries = Vec::with_capacity(entries.len());
            for (k, v) in entries {
                let ck = clone_inner(vm, k, seen)?;
                let cv = clone_inner(vm, v, seen)?;
                cloned_entries.push((ck, cv));
            }
            if let Some(o) = vm.heap.get_mut(dst)
                && let ObjectPayload::Map(slot) = &mut o.payload
            {
                *slot = cloned_entries;
            }
            Ok(JsVal::from_obj(dst))
        }
        CloneKindSnap::Set(entries) => {
            let dst = vm
                .heap
                .alloc(Some(vm.set_proto), ObjectPayload::Set(Vec::new()));
            seen.insert(oid, dst);
            let mut cloned_entries = Vec::with_capacity(entries.len());
            for v in entries {
                cloned_entries.push(clone_inner(vm, v, seen)?);
            }
            if let Some(o) = vm.heap.get_mut(dst)
                && let ObjectPayload::Set(slot) = &mut o.payload
            {
                *slot = cloned_entries;
            }
            Ok(JsVal::from_obj(dst))
        }
        CloneKindSnap::ArrayBuffer(bytes) => {
            let dst = vm.heap.alloc(
                Some(vm.arraybuffer_proto),
                ObjectPayload::ArrayBuffer(bytes),
            );
            seen.insert(oid, dst);
            Ok(JsVal::from_obj(dst))
        }
        CloneKindSnap::TypedArray(kind, buf, off, len) => {
            let cloned_buf = clone_inner(vm, JsVal::from_obj(buf), seen)?
                .as_obj()
                .ok_or_else(|| VmError::TypeError(String::from("clone ArrayBuffer failed")))?;
            let dst = vm.heap.alloc(
                Some(vm.typedarray_proto),
                ObjectPayload::TypedArray {
                    kind,
                    buffer: cloned_buf,
                    byte_offset: off,
                    length: len,
                },
            );
            seen.insert(oid, dst);
            Ok(JsVal::from_obj(dst))
        }
        CloneKindSnap::RegExp(pattern, flags) => {
            let compiled = velo_js::builtins::compile_js_regex(&pattern, &flags)?;
            let dst = vm.heap.alloc(
                Some(vm.regexp_proto),
                ObjectPayload::RegExp {
                    pattern,
                    flags,
                    compiled,
                    last_index: 0,
                },
            );
            seen.insert(oid, dst);
            Ok(JsVal::from_obj(dst))
        }
        CloneKindSnap::Uncloneable => Err(VmError::TypeError(String::from(
            "DataCloneError: value could not be cloned",
        ))),
    }
}

/// Helper to create a simple `EventTarget`-like JS object with `addEventListener`, `removeEventListener`,
/// and `dispatchEvent` backed by an internal listeners property.
pub fn attach_event_target_methods(vm: &mut Vm, proto: ObjId) {
    def_native(vm, proto, "addEventListener", et_add);
    def_native(vm, proto, "removeEventListener", et_remove);
    def_native(vm, proto, "dispatchEvent", et_dispatch);
}

fn et_add(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Ok(JsVal::UNDEFINED);
    };
    let ev_type = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let cb = args.get(1).copied().unwrap_or(JsVal::UNDEFINED);
    if cb.as_obj().is_none() {
        return Ok(JsVal::UNDEFINED);
    }
    let key = format!("__ev_{ev_type}");
    let k = vm.heap.strings.intern(&key);
    let arr_id = if let Some(existing) = vm.heap.get_own(oid, k).and_then(JsVal::as_obj) {
        existing
    } else {
        let a = vm.heap.alloc_array(Some(vm.array_proto), Vec::new());
        vm.heap.set_prop_ic(oid, k, JsVal::from_obj(a), None);
        a
    };
    if let Some(obj) = vm.heap.get_mut(arr_id)
        && let ObjectPayload::Array(list) = &mut obj.payload
        && !list.contains(&cb)
    {
        list.push(cb);
    }
    Ok(JsVal::UNDEFINED)
}

fn et_remove(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Ok(JsVal::UNDEFINED);
    };
    let ev_type = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let cb = args.get(1).copied().unwrap_or(JsVal::UNDEFINED);
    let key = format!("__ev_{ev_type}");
    let k = vm.heap.strings.intern(&key);
    if let Some(arr_id) = vm.heap.get_own(oid, k).and_then(JsVal::as_obj)
        && let Some(obj) = vm.heap.get_mut(arr_id)
        && let ObjectPayload::Array(list) = &mut obj.payload
    {
        list.retain(|&x| x != cb);
    }
    Ok(JsVal::UNDEFINED)
}

fn et_dispatch(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Ok(JsVal::FALSE);
    };
    let ev = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let ev_type = ev
        .as_obj()
        .and_then(|eid| get_prop_str(vm, eid, "type"))
        .unwrap_or_default();
    fire_target_event(vm, oid, &ev_type, ev)?;
    Ok(JsVal::TRUE)
}

/// Fires both `target.on<type>` handler and all `addEventListener(type, ...)` listeners.
pub fn fire_target_event(
    vm: &mut Vm,
    target: ObjId,
    ev_type: &str,
    event_val: JsVal,
) -> Result<(), VmError> {
    let on_prop = format!("on{ev_type}");
    if let Some(cb) = get_prop_val(vm, target, &on_prop)
        && cb.as_obj().is_some()
    {
        let _ = vm.call_value(cb, JsVal::from_obj(target), &[event_val])?;
    }
    let key = format!("__ev_{ev_type}");
    let k = vm.heap.strings.intern(&key);
    let listeners: Vec<JsVal> = vm
        .heap
        .get_own(target, k)
        .and_then(JsVal::as_obj)
        .and_then(|aid| vm.heap.get(aid))
        .and_then(|o| match &o.payload {
            ObjectPayload::Array(list) => Some(list.clone()),
            _ => None,
        })
        .unwrap_or_default();
    for cb in listeners {
        let _ = vm.call_value(cb, JsVal::from_obj(target), &[event_val])?;
    }
    Ok(())
}
