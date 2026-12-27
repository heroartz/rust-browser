//! Built-in ECMAScript constructors, prototypes, and standard libraries:
//! `Object`, `Array`, `String`, `Math`, `Number`, `JSON`, `Map`, `Set`,
//! `WeakMap`, `WeakSet`, `ArrayBuffer`, `Uint8Array`/`Int32Array`/`Float64Array`,
//! `RegExp`, `Error`, and `console`.

#![allow(clippy::unnecessary_wraps)]

use crate::heap::{Callable, NativeFn, ObjectPayload, TypedArrayKind};
use crate::value::{JsVal, ObjId, ValKind};
use crate::vm::{Vm, VmError};
use regex::Regex;

/// Compiles a JavaScript regex pattern + flags (`i`, `m`, `s`) via Rust `regex::Regex`.
pub fn compile_js_regex(pattern: &str, flags: &str) -> Result<Regex, VmError> {
    let mut prefix = String::new();
    if flags.contains('i') {
        prefix.push('i');
    }
    if flags.contains('m') {
        prefix.push('m');
    }
    if flags.contains('s') {
        prefix.push('s');
    }
    let full = if prefix.is_empty() {
        pattern.to_owned()
    } else {
        format!("(?{prefix}){pattern}")
    };
    Regex::new(&full).map_err(|e| VmError::SyntaxError(format!("invalid RegExp: {e}")))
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

/// Installs all core ECMAScript built-in globals and prototypes onto `vm`.
pub fn install_builtins(vm: &mut Vm) {
    // Object & Object.prototype
    def_native(vm, vm.object_proto, "hasOwnProperty", obj_has_own_prop);
    let obj_ctor = def_ctor(vm, "Object", vm.object_proto, obj_ctor_fn);
    def_native(vm, obj_ctor, "keys", obj_keys);
    def_native(vm, obj_ctor, "values", obj_values);
    def_native(vm, obj_ctor, "entries", obj_entries);
    def_native(vm, obj_ctor, "assign", obj_assign);
    def_native(vm, obj_ctor, "create", obj_create);
    def_native(vm, obj_ctor, "getPrototypeOf", obj_get_proto);
    def_native(vm, obj_ctor, "setPrototypeOf", obj_set_proto);

    // Array & Array.prototype
    def_native(vm, vm.array_proto, "push", arr_push);
    def_native(vm, vm.array_proto, "pop", arr_pop);
    def_native(vm, vm.array_proto, "slice", arr_slice);
    def_native(vm, vm.array_proto, "map", arr_map);
    def_native(vm, vm.array_proto, "filter", arr_filter);
    def_native(vm, vm.array_proto, "reduce", arr_reduce);
    def_native(vm, vm.array_proto, "forEach", arr_for_each);
    def_native(vm, vm.array_proto, "includes", arr_includes);
    def_native(vm, vm.array_proto, "indexOf", arr_index_of);
    def_native(vm, vm.array_proto, "join", arr_join);
    def_native(vm, vm.array_proto, "concat", arr_concat);
    let arr_ctor = def_ctor(vm, "Array", vm.array_proto, arr_ctor_fn);
    def_native(vm, arr_ctor, "isArray", arr_is_array);
    def_native(vm, arr_ctor, "from", arr_from);

    // Map & Set
    def_native(vm, vm.map_proto, "set", map_set);
    def_native(vm, vm.map_proto, "get", map_get);
    def_native(vm, vm.map_proto, "has", map_has);
    def_native(vm, vm.map_proto, "delete", map_delete);
    def_native(vm, vm.map_proto, "clear", map_clear);
    let _ = def_ctor(vm, "Map", vm.map_proto, map_ctor);

    def_native(vm, vm.set_proto, "add", set_add);
    def_native(vm, vm.set_proto, "has", set_has);
    def_native(vm, vm.set_proto, "delete", set_delete);
    def_native(vm, vm.set_proto, "clear", set_clear);
    let _ = def_ctor(vm, "Set", vm.set_proto, set_ctor);

    // WeakMap & WeakSet
    def_native(vm, vm.weakmap_proto, "set", weakmap_set);
    def_native(vm, vm.weakmap_proto, "get", weakmap_get);
    def_native(vm, vm.weakmap_proto, "has", weakmap_has);
    def_native(vm, vm.weakmap_proto, "delete", weakmap_delete);
    let _ = def_ctor(vm, "WeakMap", vm.weakmap_proto, weakmap_ctor);

    def_native(vm, vm.weakset_proto, "add", weakset_add);
    def_native(vm, vm.weakset_proto, "has", weakset_has);
    def_native(vm, vm.weakset_proto, "delete", weakset_delete);
    let _ = def_ctor(vm, "WeakSet", vm.weakset_proto, weakset_ctor);

    // ArrayBuffer & TypedArrays
    let _ = def_ctor(vm, "ArrayBuffer", vm.arraybuffer_proto, arraybuffer_ctor);
    def_native(vm, vm.typedarray_proto, "subarray", typedarray_subarray);
    let _ = def_ctor(vm, "Uint8Array", vm.typedarray_proto, uint8array_ctor);
    let _ = def_ctor(
        vm,
        "Uint8ClampedArray",
        vm.typedarray_proto,
        uint8clampedarray_ctor,
    );
    let _ = def_ctor(vm, "Uint16Array", vm.typedarray_proto, uint16array_ctor);
    let _ = def_ctor(vm, "Int32Array", vm.typedarray_proto, int32array_ctor);
    let _ = def_ctor(vm, "Float32Array", vm.typedarray_proto, float32array_ctor);
    let _ = def_ctor(vm, "Float64Array", vm.typedarray_proto, float64array_ctor);

    // RegExp
    def_native(vm, vm.regexp_proto, "test", regexp_test);
    def_native(vm, vm.regexp_proto, "exec", regexp_exec);
    let _ = def_ctor(vm, "RegExp", vm.regexp_proto, regexp_ctor);

    // JSON
    let json_obj = vm.heap.alloc_plain(Some(vm.object_proto));
    def_native(vm, json_obj, "parse", json_parse);
    def_native(vm, json_obj, "stringify", json_stringify);
    let jk = vm.heap.strings.intern("JSON");
    vm.heap
        .set_prop_ic(vm.global, jk, JsVal::from_obj(json_obj), None);

    // Math
    let math_obj = vm.heap.alloc_plain(Some(vm.object_proto));
    def_native(vm, math_obj, "floor", math_floor);
    def_native(vm, math_obj, "ceil", math_ceil);
    def_native(vm, math_obj, "round", math_round);
    def_native(vm, math_obj, "abs", math_abs);
    def_native(vm, math_obj, "min", math_min);
    def_native(vm, math_obj, "max", math_max);
    def_native(vm, math_obj, "sqrt", math_sqrt);
    def_native(vm, math_obj, "pow", math_pow);
    def_native(vm, math_obj, "sin", math_sin);
    def_native(vm, math_obj, "cos", math_cos);
    def_native(vm, math_obj, "tan", math_tan);
    def_native(vm, math_obj, "atan2", math_atan2);
    def_native(vm, math_obj, "exp", math_exp);
    def_native(vm, math_obj, "log", math_log);
    def_native(vm, math_obj, "trunc", math_trunc);
    let pi_k = vm.heap.strings.intern("PI");
    vm.heap
        .set_prop_ic(math_obj, pi_k, JsVal::from_f64(std::f64::consts::PI), None);
    let mk = vm.heap.strings.intern("Math");
    vm.heap
        .set_prop_ic(vm.global, mk, JsVal::from_obj(math_obj), None);

    // Number & global helpers
    let num_obj = vm.heap.alloc_plain(Some(vm.object_proto));
    def_native(vm, num_obj, "isNaN", num_is_nan);
    def_native(vm, num_obj, "isFinite", num_is_finite);
    def_native(vm, num_obj, "isInteger", num_is_integer);
    let nk = vm.heap.strings.intern("Number");
    vm.heap
        .set_prop_ic(vm.global, nk, JsVal::from_obj(num_obj), None);
    let nan_k = vm.heap.strings.intern("NaN");
    let inf_k = vm.heap.strings.intern("Infinity");
    vm.heap
        .set_prop_ic(vm.global, nan_k, JsVal::from_f64(f64::NAN), None);
    vm.heap
        .set_prop_ic(vm.global, inf_k, JsVal::from_f64(f64::INFINITY), None);
    def_native(vm, vm.global, "parseInt", global_parse_int);
    def_native(vm, vm.global, "parseFloat", global_parse_float);
    def_native(vm, vm.global, "String", global_string);
    def_native(vm, vm.global, "Boolean", global_boolean);

    // Error constructors
    let err_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    let _ = def_ctor(vm, "Error", err_proto, error_ctor);
    for name in ["TypeError", "RangeError", "ReferenceError", "SyntaxError"] {
        let proto = vm.heap.alloc_plain(Some(err_proto));
        let _ = def_ctor(vm, name, proto, error_ctor);
    }

    // console
    let console_obj = vm.heap.alloc_plain(Some(vm.object_proto));
    def_native(vm, console_obj, "log", console_log);
    def_native(vm, console_obj, "warn", console_log);
    def_native(vm, console_obj, "error", console_log);
    let ck = vm.heap.strings.intern("console");
    vm.heap
        .set_prop_ic(vm.global, ck, JsVal::from_obj(console_obj), None);

    // Symbol + well-known symbols
    let sym_fn = vm.heap.alloc(
        Some(vm.function_proto),
        ObjectPayload::Function(Callable::Native {
            name: "Symbol",
            func: symbol_fn,
        }),
    );
    let k_iter = vm.heap.strings.intern("iterator");
    let k_tag = vm.heap.strings.intern("toStringTag");
    let k_has_inst = vm.heap.strings.intern("hasInstance");
    vm.heap
        .set_prop_ic(sym_fn, k_iter, JsVal::from_sym(vm.sym_iterator), None);
    vm.heap
        .set_prop_ic(sym_fn, k_tag, JsVal::from_sym(vm.sym_to_string_tag), None);
    vm.heap.set_prop_ic(
        sym_fn,
        k_has_inst,
        JsVal::from_sym(vm.sym_has_instance),
        None,
    );
    def_native(vm, sym_fn, "for", symbol_for);
    let sk = vm.heap.strings.intern("Symbol");
    vm.heap
        .set_prop_ic(vm.global, sk, JsVal::from_obj(sym_fn), None);

    // Proxy
    let proxy_ctor = vm.heap.alloc(
        Some(vm.function_proto),
        ObjectPayload::Function(Callable::Native {
            name: "Proxy",
            func: proxy_ctor_fn,
        }),
    );
    let pk = vm.heap.strings.intern("Proxy");
    vm.heap
        .set_prop_ic(vm.global, pk, JsVal::from_obj(proxy_ctor), None);

    // Reflect
    let reflect_obj = vm.heap.alloc_plain(Some(vm.object_proto));
    def_native(vm, reflect_obj, "get", reflect_get);
    def_native(vm, reflect_obj, "set", reflect_set);
    def_native(vm, reflect_obj, "has", reflect_has);
    def_native(vm, reflect_obj, "deleteProperty", reflect_delete_property);
    def_native(vm, reflect_obj, "apply", reflect_apply);
    def_native(vm, reflect_obj, "construct", reflect_construct);
    def_native(vm, reflect_obj, "ownKeys", reflect_own_keys);
    let rk = vm.heap.strings.intern("Reflect");
    vm.heap
        .set_prop_ic(vm.global, rk, JsVal::from_obj(reflect_obj), None);

    // Promise, Event Loop timers/microtasks/rAF, WebIDL DOM, Web Components/Observers, and Editing
    crate::event_loop::install_async_builtins(vm);
    crate::dom_bridge::install_dom_builtins(vm);
    crate::web_components::install_web_component_builtins(vm);
    crate::editing_bridge::install_editing_builtins(vm);
}

/// Dispatches string primitive methods (`str.slice`, `str.split`, `str.match`, etc.).
#[must_use]
pub fn lookup_string_method(name: &str) -> Option<NativeFn> {
    match name {
        "slice" => Some(str_slice),
        "split" => Some(str_split),
        "trim" => Some(str_trim),
        "toLowerCase" => Some(str_to_lower),
        "toUpperCase" => Some(str_to_upper),
        "includes" => Some(str_includes),
        "startsWith" => Some(str_starts_with),
        "endsWith" => Some(str_ends_with),
        "indexOf" => Some(str_index_of),
        "replace" => Some(str_replace),
        "match" => Some(str_match),
        "charAt" => Some(str_char_at),
        _ => None,
    }
}

// --- Object ---

fn obj_ctor_fn(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    if let Some(&v) = args.first()
        && v.as_obj().is_some()
    {
        return Ok(v);
    }
    Ok(JsVal::from_obj(vm.heap.alloc_plain(Some(vm.object_proto))))
}

fn obj_has_own_prop(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Ok(JsVal::FALSE);
    };
    let key_s = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let key = vm.heap.strings.intern(&key_s);
    Ok(JsVal::from_bool(vm.heap.get_own(oid, key).is_some()))
}

fn obj_keys(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = args.first().copied().and_then(JsVal::as_obj) else {
        return Ok(JsVal::from_obj(
            vm.heap.alloc_array(Some(vm.array_proto), Vec::new()),
        ));
    };
    let keys: Vec<JsVal> = vm
        .own_key_value_pairs(oid)
        .into_iter()
        .map(|(k, _)| JsVal::from_str(k))
        .collect();
    Ok(JsVal::from_obj(
        vm.heap.alloc_array(Some(vm.array_proto), keys),
    ))
}

fn obj_values(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = args.first().copied().and_then(JsVal::as_obj) else {
        return Ok(JsVal::from_obj(
            vm.heap.alloc_array(Some(vm.array_proto), Vec::new()),
        ));
    };
    let vals: Vec<JsVal> = vm
        .own_key_value_pairs(oid)
        .into_iter()
        .map(|(_, v)| v)
        .collect();
    Ok(JsVal::from_obj(
        vm.heap.alloc_array(Some(vm.array_proto), vals),
    ))
}

fn obj_entries(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = args.first().copied().and_then(JsVal::as_obj) else {
        return Ok(JsVal::from_obj(
            vm.heap.alloc_array(Some(vm.array_proto), Vec::new()),
        ));
    };
    let pairs = vm.own_key_value_pairs(oid);
    let mut out = Vec::with_capacity(pairs.len());
    for (k, v) in pairs {
        let pair = vm
            .heap
            .alloc_array(Some(vm.array_proto), vec![JsVal::from_str(k), v]);
        out.push(JsVal::from_obj(pair));
    }
    Ok(JsVal::from_obj(
        vm.heap.alloc_array(Some(vm.array_proto), out),
    ))
}

fn obj_assign(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(dst_val) = args.first().copied() else {
        return Err(VmError::TypeError(String::from(
            "Object.assign needs target",
        )));
    };
    let Some(dst_id) = dst_val.as_obj() else {
        return Err(VmError::TypeError(String::from(
            "Object.assign target must be object",
        )));
    };
    for &src in args.iter().skip(1) {
        if let Some(src_id) = src.as_obj() {
            for (k, v) in vm.own_key_value_pairs(src_id) {
                vm.heap.set_prop_ic(dst_id, k, v, None);
            }
        }
    }
    Ok(dst_val)
}

fn obj_create(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let proto = args.first().copied().and_then(JsVal::as_obj);
    Ok(JsVal::from_obj(vm.heap.alloc_plain(proto)))
}

fn obj_get_proto(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = args.first().copied().and_then(JsVal::as_obj) else {
        return Ok(JsVal::NULL);
    };
    Ok(vm
        .heap
        .get(oid)
        .and_then(|o| o.proto)
        .map_or(JsVal::NULL, JsVal::from_obj))
}

fn obj_set_proto(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(target) = args.first().copied() else {
        return Ok(JsVal::UNDEFINED);
    };
    let Some(oid) = target.as_obj() else {
        return Ok(target);
    };
    let new_proto = args.get(1).copied().and_then(JsVal::as_obj);
    if let Some(obj) = vm.heap.get_mut(oid) {
        obj.proto = new_proto;
    }
    Ok(target)
}

// --- Array ---

fn arr_ctor_fn(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let elems = if args.len() == 1
        && let Some(n) = args[0].as_i32()
        && n >= 0
    {
        vec![JsVal::UNDEFINED; n as usize]
    } else {
        args.to_vec()
    };
    Ok(JsVal::from_obj(
        vm.heap.alloc_array(Some(vm.array_proto), elems),
    ))
}

fn arr_is_array(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let is_arr = args
        .first()
        .copied()
        .and_then(JsVal::as_obj)
        .and_then(|oid| vm.heap.get(oid))
        .is_some_and(|o| matches!(o.payload, ObjectPayload::Array(_)));
    Ok(JsVal::from_bool(is_arr))
}

fn arr_from(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let src = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let items = vm.collect_iterable(src)?;
    Ok(JsVal::from_obj(
        vm.heap.alloc_array(Some(vm.array_proto), items),
    ))
}

fn arr_push(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Err(VmError::TypeError(String::from("push requires Array")));
    };
    if let Some(obj) = vm.heap.get_mut(oid)
        && let ObjectPayload::Array(elems) = &mut obj.payload
    {
        elems.extend_from_slice(args);
        return Ok(JsVal::from_i32(elems.len() as i32));
    }
    Err(VmError::TypeError(String::from("push requires Array")))
}

fn arr_pop(vm: &mut Vm, this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Ok(JsVal::UNDEFINED);
    };
    if let Some(obj) = vm.heap.get_mut(oid)
        && let ObjectPayload::Array(elems) = &mut obj.payload
    {
        return Ok(elems.pop().unwrap_or(JsVal::UNDEFINED));
    }
    Ok(JsVal::UNDEFINED)
}

fn arr_slice(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let elems = vm.collect_iterable(this)?;
    let len = elems.len() as i32;
    let norm = |idx: i32| -> usize {
        if idx < 0 {
            (len + idx).max(0) as usize
        } else {
            idx.min(len) as usize
        }
    };
    let start = args.first().map_or(0, |&v| norm(vm.to_number(v) as i32));
    let end = args
        .get(1)
        .filter(|v| !v.is_undefined())
        .map_or(elems.len(), |&v| norm(vm.to_number(v) as i32));
    let sliced = if start < end {
        elems[start..end].to_vec()
    } else {
        Vec::new()
    };
    Ok(JsVal::from_obj(
        vm.heap.alloc_array(Some(vm.array_proto), sliced),
    ))
}

fn arr_map(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let cb = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let elems = vm.collect_iterable(this)?;
    let mut out = Vec::with_capacity(elems.len());
    for (i, el) in elems.into_iter().enumerate() {
        let mapped = vm.call_value(cb, JsVal::UNDEFINED, &[el, JsVal::from_i32(i as i32), this])?;
        out.push(mapped);
    }
    Ok(JsVal::from_obj(
        vm.heap.alloc_array(Some(vm.array_proto), out),
    ))
}

fn arr_filter(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let cb = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let elems = vm.collect_iterable(this)?;
    let mut out = Vec::new();
    for (i, el) in elems.into_iter().enumerate() {
        let keep = vm.call_value(cb, JsVal::UNDEFINED, &[el, JsVal::from_i32(i as i32), this])?;
        if vm.is_truthy(keep) {
            out.push(el);
        }
    }
    Ok(JsVal::from_obj(
        vm.heap.alloc_array(Some(vm.array_proto), out),
    ))
}

fn arr_reduce(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let cb = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let elems = vm.collect_iterable(this)?;
    let (mut acc, start_idx) = if let Some(&init) = args.get(1) {
        (init, 0)
    } else {
        let first = elems
            .first()
            .copied()
            .ok_or_else(|| VmError::TypeError(String::from("reduce of empty array")))?;
        (first, 1)
    };
    for (i, &el) in elems.iter().enumerate().skip(start_idx) {
        acc = vm.call_value(
            cb,
            JsVal::UNDEFINED,
            &[acc, el, JsVal::from_i32(i as i32), this],
        )?;
    }
    Ok(acc)
}

fn arr_for_each(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let cb = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let elems = vm.collect_iterable(this)?;
    for (i, el) in elems.into_iter().enumerate() {
        let _ = vm.call_value(cb, JsVal::UNDEFINED, &[el, JsVal::from_i32(i as i32), this])?;
    }
    Ok(JsVal::UNDEFINED)
}

fn arr_includes(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let needle = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let elems = vm.collect_iterable(this)?;
    Ok(JsVal::from_bool(
        elems.iter().any(|&e| vm.strict_eq(e, needle)),
    ))
}

fn arr_index_of(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let needle = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let elems = vm.collect_iterable(this)?;
    let pos = elems
        .iter()
        .position(|&e| vm.strict_eq(e, needle))
        .map_or(-1, |i| i as i32);
    Ok(JsVal::from_i32(pos))
}

fn arr_join(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let sep = match args.first().copied() {
        Some(v) if !v.is_undefined() => vm.to_string(v),
        _ => String::from(","),
    };
    let elems = vm.collect_iterable(this)?;
    let joined = elems
        .into_iter()
        .map(|e| {
            if e.is_nullish() {
                String::new()
            } else {
                vm.to_string(e)
            }
        })
        .collect::<Vec<_>>()
        .join(&sep);
    Ok(JsVal::from_str(vm.heap.strings.intern(&joined)))
}

fn arr_concat(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let mut out = vm.collect_iterable(this)?;
    for &arg in args {
        let is_arr = arg
            .as_obj()
            .and_then(|o| vm.heap.get(o))
            .is_some_and(|h| matches!(h.payload, ObjectPayload::Array(_)));
        if is_arr {
            out.extend(vm.collect_iterable(arg)?);
        } else {
            out.push(arg);
        }
    }
    Ok(JsVal::from_obj(
        vm.heap.alloc_array(Some(vm.array_proto), out),
    ))
}

// --- Map / Set / WeakMap / WeakSet ---

fn same_value_zero(vm: &Vm, a: JsVal, b: JsVal) -> bool {
    if let (Some(na), Some(nb)) = (a.as_number(), b.as_number())
        && na.is_nan()
        && nb.is_nan()
    {
        return true;
    }
    vm.strict_eq(a, b)
}

fn map_ctor(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let mut entries = Vec::new();
    if let Some(&init) = args.first()
        && !init.is_nullish()
    {
        for pair in vm.collect_iterable(init)? {
            let k = vm.get_index(pair, JsVal::from_i32(0))?;
            let v = vm.get_index(pair, JsVal::from_i32(1))?;
            entries.push((k, v));
        }
    }
    let id = vm
        .heap
        .alloc(Some(vm.map_proto), ObjectPayload::Map(entries));
    Ok(JsVal::from_obj(id))
}

fn map_set(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Err(VmError::TypeError(String::from("Map.set requires Map")));
    };
    let k = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let v = args.get(1).copied().unwrap_or(JsVal::UNDEFINED);
    let existing_idx = match vm.heap.get(oid).map(|o| &o.payload) {
        Some(ObjectPayload::Map(entries)) => entries
            .iter()
            .position(|&(ek, _)| same_value_zero(vm, ek, k)),
        _ => return Err(VmError::TypeError(String::from("Map.set requires Map"))),
    };
    if let Some(obj) = vm.heap.get_mut(oid)
        && let ObjectPayload::Map(entries) = &mut obj.payload
    {
        if let Some(idx) = existing_idx {
            entries[idx].1 = v;
        } else {
            entries.push((k, v));
        }
    }
    Ok(this)
}

fn map_get(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Ok(JsVal::UNDEFINED);
    };
    let k = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    if let Some(ObjectPayload::Map(entries)) = vm.heap.get(oid).map(|o| &o.payload) {
        return Ok(entries
            .iter()
            .find(|&&(ek, _)| same_value_zero(vm, ek, k))
            .map_or(JsVal::UNDEFINED, |&(_, v)| v));
    }
    Ok(JsVal::UNDEFINED)
}

fn map_has(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Ok(JsVal::FALSE);
    };
    let k = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    if let Some(ObjectPayload::Map(entries)) = vm.heap.get(oid).map(|o| &o.payload) {
        return Ok(JsVal::from_bool(
            entries.iter().any(|&(ek, _)| same_value_zero(vm, ek, k)),
        ));
    }
    Ok(JsVal::FALSE)
}

fn map_delete(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Ok(JsVal::FALSE);
    };
    let k = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let idx = match vm.heap.get(oid).map(|o| &o.payload) {
        Some(ObjectPayload::Map(entries)) => entries
            .iter()
            .position(|&(ek, _)| same_value_zero(vm, ek, k)),
        _ => None,
    };
    if let Some(i) = idx
        && let Some(obj) = vm.heap.get_mut(oid)
        && let ObjectPayload::Map(entries) = &mut obj.payload
    {
        let _ = entries.remove(i);
        return Ok(JsVal::TRUE);
    }
    Ok(JsVal::FALSE)
}

fn map_clear(vm: &mut Vm, this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    if let Some(oid) = this.as_obj()
        && let Some(obj) = vm.heap.get_mut(oid)
        && let ObjectPayload::Map(entries) = &mut obj.payload
    {
        entries.clear();
    }
    Ok(JsVal::UNDEFINED)
}

fn set_ctor(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let mut vals: Vec<JsVal> = Vec::new();
    if let Some(&init) = args.first()
        && !init.is_nullish()
    {
        for item in vm.collect_iterable(init)? {
            if !vals.iter().any(|&v| same_value_zero(vm, v, item)) {
                vals.push(item);
            }
        }
    }
    let id = vm.heap.alloc(Some(vm.set_proto), ObjectPayload::Set(vals));
    Ok(JsVal::from_obj(id))
}

fn set_add(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Err(VmError::TypeError(String::from("Set.add requires Set")));
    };
    let val = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let exists = match vm.heap.get(oid).map(|o| &o.payload) {
        Some(ObjectPayload::Set(vals)) => vals.iter().any(|&v| same_value_zero(vm, v, val)),
        _ => return Err(VmError::TypeError(String::from("Set.add requires Set"))),
    };
    if !exists
        && let Some(obj) = vm.heap.get_mut(oid)
        && let ObjectPayload::Set(vals) = &mut obj.payload
    {
        vals.push(val);
    }
    Ok(this)
}

fn set_has(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Ok(JsVal::FALSE);
    };
    let val = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    if let Some(ObjectPayload::Set(vals)) = vm.heap.get(oid).map(|o| &o.payload) {
        return Ok(JsVal::from_bool(
            vals.iter().any(|&v| same_value_zero(vm, v, val)),
        ));
    }
    Ok(JsVal::FALSE)
}

fn set_delete(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Ok(JsVal::FALSE);
    };
    let val = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let idx = match vm.heap.get(oid).map(|o| &o.payload) {
        Some(ObjectPayload::Set(vals)) => vals.iter().position(|&v| same_value_zero(vm, v, val)),
        _ => None,
    };
    if let Some(i) = idx
        && let Some(obj) = vm.heap.get_mut(oid)
        && let ObjectPayload::Set(vals) = &mut obj.payload
    {
        let _ = vals.remove(i);
        return Ok(JsVal::TRUE);
    }
    Ok(JsVal::FALSE)
}

fn set_clear(vm: &mut Vm, this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    if let Some(oid) = this.as_obj()
        && let Some(obj) = vm.heap.get_mut(oid)
        && let ObjectPayload::Set(vals) = &mut obj.payload
    {
        vals.clear();
    }
    Ok(JsVal::UNDEFINED)
}

fn weakmap_ctor(vm: &mut Vm, _this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    let id = vm
        .heap
        .alloc(Some(vm.weakmap_proto), ObjectPayload::WeakMap(Vec::new()));
    Ok(JsVal::from_obj(id))
}

fn weakmap_set(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Err(VmError::TypeError(String::from(
            "WeakMap.set requires WeakMap",
        )));
    };
    let Some(key_obj) = args.first().copied().and_then(JsVal::as_obj) else {
        return Err(VmError::TypeError(String::from(
            "WeakMap key must be an object",
        )));
    };
    let val = args.get(1).copied().unwrap_or(JsVal::UNDEFINED);
    if let Some(obj) = vm.heap.get_mut(oid)
        && let ObjectPayload::WeakMap(entries) = &mut obj.payload
    {
        if let Some((_, slot)) = entries.iter_mut().find(|(k, _)| *k == key_obj) {
            *slot = val;
        } else {
            entries.push((key_obj, val));
        }
    }
    Ok(this)
}

fn weakmap_get(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let (Some(oid), Some(key_obj)) = (this.as_obj(), args.first().copied().and_then(JsVal::as_obj))
    else {
        return Ok(JsVal::UNDEFINED);
    };
    if let Some(ObjectPayload::WeakMap(entries)) = vm.heap.get(oid).map(|o| &o.payload) {
        return Ok(entries
            .iter()
            .find(|&&(k, _)| k == key_obj)
            .map_or(JsVal::UNDEFINED, |&(_, v)| v));
    }
    Ok(JsVal::UNDEFINED)
}

fn weakmap_has(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let (Some(oid), Some(key_obj)) = (this.as_obj(), args.first().copied().and_then(JsVal::as_obj))
    else {
        return Ok(JsVal::FALSE);
    };
    if let Some(ObjectPayload::WeakMap(entries)) = vm.heap.get(oid).map(|o| &o.payload) {
        return Ok(JsVal::from_bool(entries.iter().any(|&(k, _)| k == key_obj)));
    }
    Ok(JsVal::FALSE)
}

fn weakmap_delete(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let (Some(oid), Some(key_obj)) = (this.as_obj(), args.first().copied().and_then(JsVal::as_obj))
    else {
        return Ok(JsVal::FALSE);
    };
    if let Some(obj) = vm.heap.get_mut(oid)
        && let ObjectPayload::WeakMap(entries) = &mut obj.payload
        && let Some(pos) = entries.iter().position(|&(k, _)| k == key_obj)
    {
        let _ = entries.remove(pos);
        return Ok(JsVal::TRUE);
    }
    Ok(JsVal::FALSE)
}

fn weakset_ctor(vm: &mut Vm, _this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    let id = vm
        .heap
        .alloc(Some(vm.weakset_proto), ObjectPayload::WeakSet(Vec::new()));
    Ok(JsVal::from_obj(id))
}

fn weakset_add(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Err(VmError::TypeError(String::from(
            "WeakSet.add requires WeakSet",
        )));
    };
    let Some(key_obj) = args.first().copied().and_then(JsVal::as_obj) else {
        return Err(VmError::TypeError(String::from(
            "WeakSet value must be an object",
        )));
    };
    if let Some(obj) = vm.heap.get_mut(oid)
        && let ObjectPayload::WeakSet(entries) = &mut obj.payload
        && !entries.contains(&key_obj)
    {
        entries.push(key_obj);
    }
    Ok(this)
}

fn weakset_has(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let (Some(oid), Some(key_obj)) = (this.as_obj(), args.first().copied().and_then(JsVal::as_obj))
    else {
        return Ok(JsVal::FALSE);
    };
    if let Some(ObjectPayload::WeakSet(entries)) = vm.heap.get(oid).map(|o| &o.payload) {
        return Ok(JsVal::from_bool(entries.contains(&key_obj)));
    }
    Ok(JsVal::FALSE)
}

fn weakset_delete(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let (Some(oid), Some(key_obj)) = (this.as_obj(), args.first().copied().and_then(JsVal::as_obj))
    else {
        return Ok(JsVal::FALSE);
    };
    if let Some(obj) = vm.heap.get_mut(oid)
        && let ObjectPayload::WeakSet(entries) = &mut obj.payload
        && let Some(pos) = entries.iter().position(|&k| k == key_obj)
    {
        let _ = entries.remove(pos);
        return Ok(JsVal::TRUE);
    }
    Ok(JsVal::FALSE)
}

// --- ArrayBuffer & TypedArrays ---

fn arraybuffer_ctor(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let len = args
        .first()
        .map_or(0, |&v| vm.to_number(v).max(0.0) as usize);
    let id = vm.heap.alloc(
        Some(vm.arraybuffer_proto),
        ObjectPayload::ArrayBuffer(vec![0_u8; len]),
    );
    Ok(JsVal::from_obj(id))
}

fn make_typed_array(vm: &mut Vm, kind: TypedArrayKind, args: &[JsVal]) -> Result<JsVal, VmError> {
    let first = args.first().copied().unwrap_or(JsVal::from_i32(0));
    // Construct over existing `ArrayBuffer` or `SharedArrayBuffer`
    if let Some(buf_id) = first.as_obj()
        && let Some(total_bytes) = vm.heap.get(buf_id).and_then(|o| match &o.payload {
            ObjectPayload::ArrayBuffer(buf) => Some(buf.len()),
            ObjectPayload::SharedArrayBuffer(buf) => Some(buf.borrow().len()),
            _ => None,
        })
    {
        let byte_offset = args
            .get(1)
            .map_or(0, |&v| vm.to_number(v).max(0.0) as usize);
        let elem_sz = kind.element_bytes();
        if byte_offset > total_bytes || !byte_offset.is_multiple_of(elem_sz) {
            return Err(VmError::RangeError(String::from(
                "invalid TypedArray offset",
            )));
        }
        let max_elems = (total_bytes - byte_offset) / elem_sz;
        let length = args
            .get(2)
            .filter(|v| !v.is_undefined())
            .map_or(max_elems, |&v| {
                (vm.to_number(v).max(0.0) as usize).min(max_elems)
            });
        let ta = vm.heap.alloc(
            Some(vm.typedarray_proto),
            ObjectPayload::TypedArray {
                kind,
                buffer: buf_id,
                byte_offset,
                length,
            },
        );
        return Ok(JsVal::from_obj(ta));
    }

    // Construct from iterable (e.g. `new Uint8Array([1, 2, 3])`)
    if first.as_obj().is_some() {
        let items = vm.collect_iterable(first)?;
        let len = items.len();
        let buf = vm.heap.alloc(
            Some(vm.arraybuffer_proto),
            ObjectPayload::ArrayBuffer(vec![0_u8; len * kind.element_bytes()]),
        );
        let ta = vm.heap.alloc(
            Some(vm.typedarray_proto),
            ObjectPayload::TypedArray {
                kind,
                buffer: buf,
                byte_offset: 0,
                length: len,
            },
        );
        for (i, v) in items.into_iter().enumerate() {
            vm.set_index(JsVal::from_obj(ta), JsVal::from_i32(i as i32), v)?;
        }
        return Ok(JsVal::from_obj(ta));
    }

    // Construct by length
    let len = vm.to_number(first).max(0.0) as usize;
    let buf = vm.heap.alloc(
        Some(vm.arraybuffer_proto),
        ObjectPayload::ArrayBuffer(vec![0_u8; len * kind.element_bytes()]),
    );
    let ta = vm.heap.alloc(
        Some(vm.typedarray_proto),
        ObjectPayload::TypedArray {
            kind,
            buffer: buf,
            byte_offset: 0,
            length: len,
        },
    );
    Ok(JsVal::from_obj(ta))
}

fn uint8array_ctor(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    make_typed_array(vm, TypedArrayKind::Uint8, args)
}

fn uint8clampedarray_ctor(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    make_typed_array(vm, TypedArrayKind::Uint8Clamped, args)
}

fn uint16array_ctor(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    make_typed_array(vm, TypedArrayKind::Uint16, args)
}

fn int32array_ctor(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    make_typed_array(vm, TypedArrayKind::Int32, args)
}

fn float32array_ctor(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    make_typed_array(vm, TypedArrayKind::Float32, args)
}

fn float64array_ctor(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    make_typed_array(vm, TypedArrayKind::Float64, args)
}

fn typedarray_subarray(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Err(VmError::TypeError(String::from(
            "subarray requires TypedArray",
        )));
    };
    let Some(ObjectPayload::TypedArray {
        kind,
        buffer,
        byte_offset,
        length,
    }) = vm.heap.get(oid).map(|o| &o.payload)
    else {
        return Err(VmError::TypeError(String::from(
            "subarray requires TypedArray",
        )));
    };
    let (kind, buffer, byte_offset, length) = (*kind, *buffer, *byte_offset, *length);
    let start = args
        .first()
        .map_or(0, |&v| (vm.to_number(v).max(0.0) as usize).min(length));
    let end = args
        .get(1)
        .filter(|v| !v.is_undefined())
        .map_or(length, |&v| (vm.to_number(v).max(0.0) as usize).min(length));
    let new_len = end.saturating_sub(start);
    let sub = vm.heap.alloc(
        Some(vm.typedarray_proto),
        ObjectPayload::TypedArray {
            kind,
            buffer,
            byte_offset: byte_offset + start * kind.element_bytes(),
            length: new_len,
        },
    );
    Ok(JsVal::from_obj(sub))
}

// --- RegExp ---

fn regexp_ctor(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let pat = args
        .first()
        .filter(|v| !v.is_undefined())
        .map_or_else(String::new, |&v| vm.to_string(v));
    let flags = args
        .get(1)
        .filter(|v| !v.is_undefined())
        .map_or_else(String::new, |&v| vm.to_string(v));
    let compiled = compile_js_regex(&pat, &flags)?;
    let id = vm.heap.alloc(
        Some(vm.regexp_proto),
        ObjectPayload::RegExp {
            pattern: pat,
            flags,
            compiled,
            last_index: 0,
        },
    );
    Ok(JsVal::from_obj(id))
}

fn regexp_test(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Err(VmError::TypeError(String::from(
            "RegExp.test requires RegExp",
        )));
    };
    let hay = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let matched = match vm.heap.get(oid).map(|o| &o.payload) {
        Some(ObjectPayload::RegExp { compiled, .. }) => compiled.is_match(&hay),
        _ => {
            return Err(VmError::TypeError(String::from(
                "RegExp.test requires RegExp",
            )));
        }
    };
    Ok(JsVal::from_bool(matched))
}

fn regexp_exec(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = this.as_obj() else {
        return Err(VmError::TypeError(String::from(
            "RegExp.exec requires RegExp",
        )));
    };
    let hay = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let captures: Option<(Vec<Option<String>>, usize)> = match vm.heap.get(oid).map(|o| &o.payload)
    {
        Some(ObjectPayload::RegExp { compiled, .. }) => compiled.captures(&hay).map(|caps| {
            let start = caps.get(0).map_or(0, |m| m.start());
            let list = caps
                .iter()
                .map(|m| m.map(|mat| mat.as_str().to_owned()))
                .collect();
            (list, start)
        }),
        _ => {
            return Err(VmError::TypeError(String::from(
                "RegExp.exec requires RegExp",
            )));
        }
    };

    let Some((groups, match_index)) = captures else {
        return Ok(JsVal::NULL);
    };
    let elems: Vec<JsVal> = groups
        .into_iter()
        .map(|g| match g {
            Some(s) => JsVal::from_str(vm.heap.strings.intern(&s)),
            None => JsVal::UNDEFINED,
        })
        .collect();
    let arr = vm.heap.alloc_array(Some(vm.array_proto), elems);
    let ik = vm.heap.strings.intern("index");
    vm.heap
        .set_prop_ic(arr, ik, JsVal::from_i32(match_index as i32), None);
    Ok(JsVal::from_obj(arr))
}

// --- JSON ---

fn json_parse(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let raw = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let parsed: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| VmError::SyntaxError(format!("JSON.parse: {e}")))?;
    Ok(serde_to_js(vm, &parsed))
}

fn serde_to_js(vm: &mut Vm, v: &serde_json::Value) -> JsVal {
    match v {
        serde_json::Value::Null => JsVal::NULL,
        serde_json::Value::Bool(b) => JsVal::from_bool(*b),
        serde_json::Value::Number(n) => JsVal::from_f64(n.as_f64().unwrap_or(0.0)),
        serde_json::Value::String(s) => JsVal::from_str(vm.heap.strings.intern(s)),
        serde_json::Value::Array(items) => {
            let elems: Vec<JsVal> = items.iter().map(|i| serde_to_js(vm, i)).collect();
            JsVal::from_obj(vm.heap.alloc_array(Some(vm.array_proto), elems))
        }
        serde_json::Value::Object(map) => {
            let obj = vm.heap.alloc_plain(Some(vm.object_proto));
            for (k, val) in map {
                let kid = vm.heap.strings.intern(k);
                let jv = serde_to_js(vm, val);
                vm.heap.set_prop_ic(obj, kid, jv, None);
            }
            JsVal::from_obj(obj)
        }
    }
}

fn json_stringify(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let val = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let mut visited = Vec::new();
    let Some(jv) = js_to_serde(vm, val, &mut visited)? else {
        return Ok(JsVal::UNDEFINED);
    };
    let s = serde_json::to_string(&jv)
        .map_err(|e| VmError::TypeError(format!("JSON.stringify: {e}")))?;
    Ok(JsVal::from_str(vm.heap.strings.intern(&s)))
}

fn js_to_serde(
    vm: &Vm,
    val: JsVal,
    visited: &mut Vec<ObjId>,
) -> Result<Option<serde_json::Value>, VmError> {
    match val.kind() {
        ValKind::Undefined | ValKind::Sym(_) => Ok(None),
        ValKind::Null => Ok(Some(serde_json::Value::Null)),
        ValKind::Bool(b) => Ok(Some(serde_json::Value::Bool(b))),
        ValKind::Int(i) => Ok(Some(serde_json::Value::Number(serde_json::Number::from(i)))),
        ValKind::Float(f) => Ok(Some(
            serde_json::Number::from_f64(f)
                .map_or(serde_json::Value::Null, serde_json::Value::Number),
        )),
        ValKind::Str(sid) => Ok(Some(serde_json::Value::String(
            vm.heap.strings.get(sid).to_owned(),
        ))),
        ValKind::Obj(oid) => {
            if visited.contains(&oid) {
                return Err(VmError::TypeError(String::from(
                    "Converting circular structure to JSON",
                )));
            }
            visited.push(oid);
            let res = match vm.heap.get(oid).map(|o| &o.payload) {
                Some(ObjectPayload::Function(_)) => Ok(None),
                Some(ObjectPayload::Array(elems)) => {
                    let mut arr = Vec::with_capacity(elems.len());
                    for &el in elems {
                        let sv = js_to_serde(vm, el, visited)?.unwrap_or(serde_json::Value::Null);
                        arr.push(sv);
                    }
                    Ok(Some(serde_json::Value::Array(arr)))
                }
                _ => {
                    let mut map = serde_json::Map::new();
                    for (k, v) in vm.own_key_value_pairs(oid) {
                        if let Some(sv) = js_to_serde(vm, v, visited)? {
                            map.insert(vm.heap.strings.get(k).to_owned(), sv);
                        }
                    }
                    Ok(Some(serde_json::Value::Object(map)))
                }
            };
            let _ = visited.pop();
            res
        }
    }
}

// --- String methods ---

fn str_slice(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let s = vm.to_string(this);
    let chars: Vec<char> = s.chars().collect();
    let len = chars.len() as i32;
    let norm = |idx: i32| -> usize {
        if idx < 0 {
            (len + idx).max(0) as usize
        } else {
            idx.min(len) as usize
        }
    };
    let start = args.first().map_or(0, |&v| norm(vm.to_number(v) as i32));
    let end = args
        .get(1)
        .filter(|v| !v.is_undefined())
        .map_or(chars.len(), |&v| norm(vm.to_number(v) as i32));
    let out: String = if start < end {
        chars[start..end].iter().collect()
    } else {
        String::new()
    };
    Ok(JsVal::from_str(vm.heap.strings.intern(&out)))
}

fn str_split(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let s = vm.to_string(this);
    let sep = args
        .first()
        .filter(|v| !v.is_undefined())
        .map(|&v| vm.to_string(v));
    let parts: Vec<String> = match sep {
        None => vec![s],
        Some(sep_s) if sep_s.is_empty() => s.chars().map(|c| c.to_string()).collect(),
        Some(sep_s) => s.split(&sep_s).map(str::to_owned).collect(),
    };
    let elems: Vec<JsVal> = parts
        .into_iter()
        .map(|p| JsVal::from_str(vm.heap.strings.intern(&p)))
        .collect();
    Ok(JsVal::from_obj(
        vm.heap.alloc_array(Some(vm.array_proto), elems),
    ))
}

fn str_trim(vm: &mut Vm, this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    let s = vm.to_string(this).trim().to_owned();
    Ok(JsVal::from_str(vm.heap.strings.intern(&s)))
}

fn str_to_lower(vm: &mut Vm, this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    let s = vm.to_string(this).to_lowercase();
    Ok(JsVal::from_str(vm.heap.strings.intern(&s)))
}

fn str_to_upper(vm: &mut Vm, this: JsVal, _args: &[JsVal]) -> Result<JsVal, VmError> {
    let s = vm.to_string(this).to_uppercase();
    Ok(JsVal::from_str(vm.heap.strings.intern(&s)))
}

fn str_includes(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let s = vm.to_string(this);
    let sub = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    Ok(JsVal::from_bool(s.contains(&sub)))
}

fn str_starts_with(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let s = vm.to_string(this);
    let sub = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    Ok(JsVal::from_bool(s.starts_with(&sub)))
}

fn str_ends_with(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let s = vm.to_string(this);
    let sub = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    Ok(JsVal::from_bool(s.ends_with(&sub)))
}

fn str_index_of(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let s = vm.to_string(this);
    let sub = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let idx = s.find(&sub).map_or(-1, |b| s[..b].chars().count() as i32);
    Ok(JsVal::from_i32(idx))
}

fn str_replace(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let s = vm.to_string(this);
    let pat = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let rep = vm.to_string(args.get(1).copied().unwrap_or(JsVal::UNDEFINED));
    if let Some(oid) = pat.as_obj()
        && let Some(ObjectPayload::RegExp {
            compiled, flags, ..
        }) = vm.heap.get(oid).map(|o| &o.payload)
    {
        let out = if flags.contains('g') {
            compiled.replace_all(&s, rep.as_str()).into_owned()
        } else {
            compiled.replace(&s, rep.as_str()).into_owned()
        };
        return Ok(JsVal::from_str(vm.heap.strings.intern(&out)));
    }
    let pat_s = vm.to_string(pat);
    let out = s.replacen(&pat_s, &rep, 1);
    Ok(JsVal::from_str(vm.heap.strings.intern(&out)))
}

fn str_match(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let s = vm.to_string(this);
    let arg = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    if let Some(oid) = arg.as_obj()
        && let Some(ObjectPayload::RegExp {
            compiled, flags, ..
        }) = vm.heap.get(oid).map(|o| &o.payload)
    {
        if flags.contains('g') {
            let matches: Vec<String> = compiled
                .find_iter(&s)
                .map(|m| m.as_str().to_owned())
                .collect();
            if matches.is_empty() {
                return Ok(JsVal::NULL);
            }
            let elems: Vec<JsVal> = matches
                .into_iter()
                .map(|m| JsVal::from_str(vm.heap.strings.intern(&m)))
                .collect();
            return Ok(JsVal::from_obj(
                vm.heap.alloc_array(Some(vm.array_proto), elems),
            ));
        }
        return regexp_exec(vm, arg, &[this]);
    }
    Ok(JsVal::NULL)
}

fn str_char_at(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let s = vm.to_string(this);
    let idx = args
        .first()
        .map_or(0, |&v| vm.to_number(v).max(0.0) as usize);
    let out = s
        .chars()
        .nth(idx)
        .map_or_else(String::new, |c| c.to_string());
    Ok(JsVal::from_str(vm.heap.strings.intern(&out)))
}

// --- Math / Number / Error / console ---

fn math_floor(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    Ok(JsVal::from_f64(
        vm.to_number(args.first().copied().unwrap_or(JsVal::UNDEFINED))
            .floor(),
    ))
}

fn math_ceil(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    Ok(JsVal::from_f64(
        vm.to_number(args.first().copied().unwrap_or(JsVal::UNDEFINED))
            .ceil(),
    ))
}

fn math_round(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    Ok(JsVal::from_f64(
        vm.to_number(args.first().copied().unwrap_or(JsVal::UNDEFINED))
            .round(),
    ))
}

fn math_abs(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    Ok(JsVal::from_f64(
        vm.to_number(args.first().copied().unwrap_or(JsVal::UNDEFINED))
            .abs(),
    ))
}

fn math_min(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let mut best = f64::INFINITY;
    for &a in args {
        let n = vm.to_number(a);
        if n.is_nan() {
            return Ok(JsVal::from_f64(f64::NAN));
        }
        best = best.min(n);
    }
    Ok(JsVal::from_f64(best))
}

fn math_max(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let mut best = f64::NEG_INFINITY;
    for &a in args {
        let n = vm.to_number(a);
        if n.is_nan() {
            return Ok(JsVal::from_f64(f64::NAN));
        }
        best = best.max(n);
    }
    Ok(JsVal::from_f64(best))
}

fn math_sqrt(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    Ok(JsVal::from_f64(
        vm.to_number(args.first().copied().unwrap_or(JsVal::UNDEFINED))
            .sqrt(),
    ))
}

fn math_pow(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let base = vm.to_number(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let exp = vm.to_number(args.get(1).copied().unwrap_or(JsVal::UNDEFINED));
    Ok(JsVal::from_f64(base.powf(exp)))
}

fn math_sin(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    Ok(JsVal::from_f64(
        vm.to_number(args.first().copied().unwrap_or(JsVal::UNDEFINED))
            .sin(),
    ))
}

fn math_cos(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    Ok(JsVal::from_f64(
        vm.to_number(args.first().copied().unwrap_or(JsVal::UNDEFINED))
            .cos(),
    ))
}

fn math_tan(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    Ok(JsVal::from_f64(
        vm.to_number(args.first().copied().unwrap_or(JsVal::UNDEFINED))
            .tan(),
    ))
}

fn math_atan2(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let y = vm.to_number(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let x = vm.to_number(args.get(1).copied().unwrap_or(JsVal::UNDEFINED));
    Ok(JsVal::from_f64(y.atan2(x)))
}

fn math_exp(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    Ok(JsVal::from_f64(
        vm.to_number(args.first().copied().unwrap_or(JsVal::UNDEFINED))
            .exp(),
    ))
}

fn math_log(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    Ok(JsVal::from_f64(
        vm.to_number(args.first().copied().unwrap_or(JsVal::UNDEFINED))
            .ln(),
    ))
}

fn math_trunc(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    Ok(JsVal::from_f64(
        vm.to_number(args.first().copied().unwrap_or(JsVal::UNDEFINED))
            .trunc(),
    ))
}

fn num_is_nan(_vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let is_nan = args
        .first()
        .copied()
        .and_then(JsVal::as_number)
        .is_some_and(f64::is_nan);
    Ok(JsVal::from_bool(is_nan))
}

fn num_is_finite(_vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let is_fin = args
        .first()
        .copied()
        .and_then(JsVal::as_number)
        .is_some_and(f64::is_finite);
    Ok(JsVal::from_bool(is_fin))
}

fn num_is_integer(_vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let is_int = args
        .first()
        .copied()
        .and_then(JsVal::as_number)
        .is_some_and(|n| n.is_finite() && n.fract() == 0.0);
    Ok(JsVal::from_bool(is_int))
}

fn global_parse_int(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let raw = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let radix = args
        .get(1)
        .filter(|v| !v.is_undefined())
        .map_or(10_u32, |&v| (vm.to_number(v) as u32).clamp(2, 36));
    let trimmed = raw.trim();
    let val = i64::from_str_radix(trimmed, radix).map_or(f64::NAN, |n| n as f64);
    Ok(JsVal::from_f64(val))
}

fn global_parse_float(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let raw = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    let val = raw.trim().parse::<f64>().unwrap_or(f64::NAN);
    Ok(JsVal::from_f64(val))
}

fn global_string(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let s = args
        .first()
        .copied()
        .map_or_else(String::new, |v| vm.to_string(v));
    Ok(JsVal::from_str(vm.heap.strings.intern(&s)))
}

fn global_boolean(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let b = args.first().copied().is_some_and(|v| vm.is_truthy(v));
    Ok(JsVal::from_bool(b))
}

fn error_ctor(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let obj = this
        .as_obj()
        .unwrap_or_else(|| vm.heap.alloc_plain(Some(vm.object_proto)));
    let msg = args
        .first()
        .filter(|v| !v.is_undefined())
        .map_or_else(String::new, |&v| vm.to_string(v));
    let mk = vm.heap.strings.intern("message");
    let mv = vm.heap.strings.intern(&msg);
    vm.heap.set_prop_ic(obj, mk, JsVal::from_str(mv), None);
    Ok(JsVal::from_obj(obj))
}

fn console_log(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let line = args
        .iter()
        .map(|&v| vm.to_string(v))
        .collect::<Vec<_>>()
        .join(" ");
    vm.console_output.push(line);
    Ok(JsVal::UNDEFINED)
}

// --- Symbol / Proxy / Reflect ---

fn symbol_fn(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let desc = args
        .first()
        .filter(|v| !v.is_undefined())
        .map(|&v| vm.to_string(v));
    let id = vm.heap.alloc_symbol(desc);
    Ok(JsVal::from_sym(id))
}

fn symbol_for(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let key = vm.to_string(args.first().copied().unwrap_or(JsVal::UNDEFINED));
    if let Some(&id) = vm.symbol_registry.get(&key) {
        return Ok(JsVal::from_sym(id));
    }
    let id = vm.heap.alloc_symbol(Some(key.clone()));
    vm.symbol_registry.insert(key, id);
    Ok(JsVal::from_sym(id))
}

fn proxy_ctor_fn(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let (Some(target), Some(handler)) = (
        args.first().copied().and_then(JsVal::as_obj),
        args.get(1).copied().and_then(JsVal::as_obj),
    ) else {
        return Err(VmError::TypeError(String::from(
            "Cannot create proxy with a non-object as target or handler",
        )));
    };
    let proxy = vm.heap.alloc(
        Some(vm.object_proto),
        ObjectPayload::Proxy { target, handler },
    );
    Ok(JsVal::from_obj(proxy))
}

fn reflect_get(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let target = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    if target.as_obj().is_none() {
        return Err(VmError::TypeError(String::from(
            "Reflect.get called on non-object",
        )));
    }
    let key_val = args.get(1).copied().unwrap_or(JsVal::UNDEFINED);
    let key = vm.to_property_key(key_val);
    vm.get_property(target, key, None)
}

fn reflect_set(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let target = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    if target.as_obj().is_none() {
        return Err(VmError::TypeError(String::from(
            "Reflect.set called on non-object",
        )));
    }
    let key_val = args.get(1).copied().unwrap_or(JsVal::UNDEFINED);
    let val = args.get(2).copied().unwrap_or(JsVal::UNDEFINED);
    let key = vm.to_property_key(key_val);
    vm.set_property(target, key, val, None)?;
    Ok(JsVal::TRUE)
}

fn reflect_has(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let target = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let key_val = args.get(1).copied().unwrap_or(JsVal::UNDEFINED);
    let has = vm.has_property(target, key_val)?;
    Ok(JsVal::from_bool(has))
}

fn reflect_delete_property(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let target = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    if target.as_obj().is_none() {
        return Err(VmError::TypeError(String::from(
            "Reflect.deleteProperty called on non-object",
        )));
    }
    let key_val = args.get(1).copied().unwrap_or(JsVal::UNDEFINED);
    let key = vm.to_property_key(key_val);
    let ok = vm.delete_property(target, key)?;
    Ok(JsVal::from_bool(ok))
}

fn reflect_apply(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let target = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let this_arg = args.get(1).copied().unwrap_or(JsVal::UNDEFINED);
    let args_list = args.get(2).copied().unwrap_or(JsVal::UNDEFINED);
    let call_args = vm.collect_iterable(args_list)?;
    vm.call_value(target, this_arg, &call_args)
}

fn reflect_construct(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let target = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let args_list = args.get(1).copied().unwrap_or(JsVal::UNDEFINED);
    let call_args = vm.collect_iterable(args_list)?;
    vm.construct_value(target, &call_args)
}

fn reflect_own_keys(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(oid) = args.first().copied().and_then(JsVal::as_obj) else {
        return Err(VmError::TypeError(String::from(
            "Reflect.ownKeys called on non-object",
        )));
    };
    let keys: Vec<JsVal> = vm
        .own_key_value_pairs(oid)
        .into_iter()
        .map(|(k, _)| JsVal::from_str(k))
        .collect();
    Ok(JsVal::from_obj(
        vm.heap.alloc_array(Some(vm.array_proto), keys),
    ))
}
