//! WebAssembly JS API Bridge installed onto `velo-js`'s global realm:
//! `WebAssembly.{Module, Instance, Memory, Table, Global, validate, compile, instantiate,
//! compileStreaming, instantiateStreaming, CompileError, LinkError, RuntimeError}`.

#![allow(clippy::unnecessary_wraps)]

use crate::memory::{WasmGlobal, WasmMemory, WasmTable};
use crate::module::{ImportKind, WasmModule, compile_module, validate_bytes};
use crate::runtime::{ExportItem, ExternVal, HostFuncCallback, Imports, WasmInstance};
use crate::types::{
    FuncType, GlobalType, Limits, MemoryType, TableType, ValType, WasmError, WasmVal,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use velo_js::event_loop::{new_pending_promise, reject_promise, resolve_promise};
use velo_js::heap::ObjectPayload;
use velo_js::{JsVal, ObjId, Vm, VmError};

#[derive(Default)]
struct WasmJsStore {
    next_id: i32,
    modules: HashMap<i32, Rc<WasmModule>>,
    instances: HashMap<i32, Rc<WasmInstance>>,
    memories: HashMap<i32, WasmMemory>,
    tables: HashMap<i32, WasmTable>,
    globals: HashMap<i32, (ObjId, WasmGlobal)>,
    host_funcs: Vec<ObjId>,
}

impl WasmJsStore {
    fn next_handle(&mut self) -> i32 {
        self.next_id += 1;
        self.next_id
    }

    fn collect_roots(&self, roots: &mut Vec<ObjId>) {
        for &(oid, _) in self.globals.values() {
            roots.push(oid);
        }
        roots.extend_from_slice(&self.host_funcs);
    }
}

/// Installs the global `WebAssembly` namespace object onto `vm`.
pub fn install_webassembly(vm: &mut Vm) {
    let store = Rc::new(RefCell::new(WasmJsStore::default()));
    let store_gc = Rc::clone(&store);
    vm.host_root_hooks.push(Rc::new(move |roots| {
        store_gc.borrow().collect_roots(roots);
    }));

    let wasm_ns = vm.heap.alloc_plain(Some(vm.object_proto));

    // Error classes
    for err_name in ["CompileError", "LinkError", "RuntimeError"] {
        let proto = vm.heap.alloc_plain(Some(vm.object_proto));
        let ctor = vm.heap.alloc_host_closure(
            Some(vm.function_proto),
            err_name,
            vec![proto],
            Rc::new(move |vm, _this, args| {
                let msg = args
                    .first()
                    .copied()
                    .filter(|v| !v.is_undefined())
                    .map_or_else(String::new, |v| vm.to_string(v));
                let obj = vm.heap.alloc_plain(Some(proto));
                set_prop_str(vm, obj, "name", err_name);
                set_prop_str(vm, obj, "message", &msg);
                Ok(JsVal::from_obj(obj))
            }),
        );
        set_prop_val(vm, ctor, "prototype", JsVal::from_obj(proto));
        set_prop_val(vm, wasm_ns, err_name, JsVal::from_obj(ctor));
    }

    // Prototypes
    let mod_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    let inst_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    let mem_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    let tbl_proto = vm.heap.alloc_plain(Some(vm.object_proto));
    let glob_proto = vm.heap.alloc_plain(Some(vm.object_proto));

    // WebAssembly.validate(bytes)
    def_host_fn(
        vm,
        wasm_ns,
        "validate",
        vec![],
        Rc::new(|vm, _this, args| {
            let Ok(bytes) =
                extract_wasm_bytes(vm, args.first().copied().unwrap_or(JsVal::UNDEFINED))
            else {
                return Ok(JsVal::FALSE);
            };
            Ok(JsVal::from_bool(validate_bytes(&bytes).is_ok()))
        }),
    );

    // WebAssembly.Memory
    let st = Rc::clone(&store);
    def_host_fn(
        vm,
        mem_proto,
        "grow",
        vec![],
        Rc::new(move |vm, this, args| {
            let Some(oid) = this.as_obj() else {
                return Err(VmError::TypeError(String::from(
                    "invalid WebAssembly.Memory",
                )));
            };
            let delta = args
                .first()
                .copied()
                .map_or(0_u32, |v| vm.to_number(v) as u32);
            let Some(hid) = get_prop_val(vm, oid, "__wasm_mem_id").and_then(JsVal::as_i32) else {
                return Err(VmError::TypeError(String::from(
                    "invalid WebAssembly.Memory",
                )));
            };
            let mem =
                st.borrow().memories.get(&hid).cloned().ok_or_else(|| {
                    VmError::TypeError(String::from("unknown WebAssembly.Memory"))
                })?;
            let old = mem.grow(delta);
            if old < 0 {
                return Err(VmError::RangeError(String::from(
                    "WebAssembly.Memory.grow failed",
                )));
            }
            // Refresh `.buffer` property (shares the exact resized backing `Rc<RefCell<Vec<u8>>>`)
            let buf_obj = vm.heap.alloc(
                Some(vm.arraybuffer_proto),
                ObjectPayload::SharedArrayBuffer(Rc::clone(&mem.data)),
            );
            set_prop_val(vm, oid, "buffer", JsVal::from_obj(buf_obj));
            Ok(JsVal::from_i32(old))
        }),
    );

    let st = Rc::clone(&store);
    let mem_ctor = vm.heap.alloc_host_closure(
        Some(vm.function_proto),
        "Memory",
        vec![mem_proto],
        Rc::new(move |vm, _this, args| {
            let desc = args
                .first()
                .copied()
                .and_then(JsVal::as_obj)
                .ok_or_else(|| VmError::TypeError(String::from("Memory descriptor required")))?;
            let initial =
                get_prop_val(vm, desc, "initial").map_or(0_u32, |v| vm.to_number(v) as u32);
            let maximum = get_prop_val(vm, desc, "maximum")
                .filter(|v| !v.is_undefined())
                .map(|v| vm.to_number(v) as u32);
            let mem = WasmMemory::new(MemoryType {
                limits: Limits { initial, maximum },
            })
            .map_err(wasm_err_to_vm)?;
            Ok(JsVal::from_obj(wrap_memory(vm, &st, mem_proto, mem)))
        }),
    );
    set_prop_val(vm, mem_ctor, "prototype", JsVal::from_obj(mem_proto));
    set_prop_val(vm, wasm_ns, "Memory", JsVal::from_obj(mem_ctor));

    // WebAssembly.Table
    let st = Rc::clone(&store);
    def_host_fn(
        vm,
        tbl_proto,
        "get",
        vec![],
        Rc::new(move |vm, this, args| {
            let idx = args
                .first()
                .copied()
                .map_or(0_u32, |v| vm.to_number(v) as u32);
            let tbl = lookup_table(vm, &st, this)?;
            let val = tbl.get(idx).map_err(wasm_err_to_vm)?;
            Ok(wasm_val_to_js(vm, val))
        }),
    );

    let st = Rc::clone(&store);
    def_host_fn(
        vm,
        tbl_proto,
        "set",
        vec![],
        Rc::new(move |vm, this, args| {
            let idx = args
                .first()
                .copied()
                .map_or(0_u32, |v| vm.to_number(v) as u32);
            let tbl = lookup_table(vm, &st, this)?;
            let val = js_to_wasm_val(
                vm,
                args.get(1).copied().unwrap_or(JsVal::NULL),
                tbl.elem_type,
            );
            tbl.set(idx, val).map_err(wasm_err_to_vm)?;
            Ok(JsVal::UNDEFINED)
        }),
    );

    let st = Rc::clone(&store);
    def_host_fn(
        vm,
        tbl_proto,
        "grow",
        vec![],
        Rc::new(move |vm, this, args| {
            let delta = args
                .first()
                .copied()
                .map_or(0_u32, |v| vm.to_number(v) as u32);
            let tbl = lookup_table(vm, &st, this)?;
            let init = args.get(1).copied().map_or_else(
                || tbl.elem_type.default_val(),
                |v| js_to_wasm_val(vm, v, tbl.elem_type),
            );
            let old = tbl.grow(delta, init);
            if old < 0 {
                return Err(VmError::RangeError(String::from("Table.grow failed")));
            }
            if let Some(oid) = this.as_obj() {
                set_prop_val(vm, oid, "length", JsVal::from_i32(tbl.size() as i32));
            }
            Ok(JsVal::from_i32(old))
        }),
    );

    let st = Rc::clone(&store);
    let tbl_ctor = vm.heap.alloc_host_closure(
        Some(vm.function_proto),
        "Table",
        vec![tbl_proto],
        Rc::new(move |vm, _this, args| {
            let desc = args
                .first()
                .copied()
                .and_then(JsVal::as_obj)
                .ok_or_else(|| VmError::TypeError(String::from("Table descriptor required")))?;
            let elem_str =
                get_prop_str(vm, desc, "element").unwrap_or_else(|| String::from("funcref"));
            let elem_type = match elem_str.as_str() {
                "anyfunc" | "funcref" => ValType::FuncRef,
                "externref" => ValType::ExternRef,
                _ => {
                    return Err(VmError::TypeError(format!(
                        "invalid table element `{elem_str}`"
                    )));
                }
            };
            let initial =
                get_prop_val(vm, desc, "initial").map_or(0_u32, |v| vm.to_number(v) as u32);
            let maximum = get_prop_val(vm, desc, "maximum")
                .filter(|v| !v.is_undefined())
                .map(|v| vm.to_number(v) as u32);
            let init = args
                .get(1)
                .copied()
                .filter(|v| !v.is_undefined())
                .map_or_else(
                    || elem_type.default_val(),
                    |v| js_to_wasm_val(vm, v, elem_type),
                );
            let tbl = WasmTable::new(
                TableType {
                    elem_type,
                    limits: Limits { initial, maximum },
                },
                init,
            )
            .map_err(wasm_err_to_vm)?;
            Ok(JsVal::from_obj(wrap_table(vm, &st, tbl_proto, tbl)))
        }),
    );
    set_prop_val(vm, tbl_ctor, "prototype", JsVal::from_obj(tbl_proto));
    set_prop_val(vm, wasm_ns, "Table", JsVal::from_obj(tbl_ctor));

    // WebAssembly.Global
    let st = Rc::clone(&store);
    def_host_fn(
        vm,
        glob_proto,
        "valueOf",
        vec![],
        Rc::new(move |vm, this, _args| {
            let Some(hid) = this
                .as_obj()
                .and_then(|o| get_prop_val(vm, o, "__wasm_glob_id"))
                .and_then(JsVal::as_i32)
            else {
                return Ok(JsVal::UNDEFINED);
            };
            let val = st.borrow().globals.get(&hid).map(|(_, g)| g.get());
            Ok(val.map_or(JsVal::UNDEFINED, |v| wasm_val_to_js(vm, v)))
        }),
    );

    let st = Rc::clone(&store);
    let glob_ctor = vm.heap.alloc_host_closure(
        Some(vm.function_proto),
        "Global",
        vec![glob_proto],
        Rc::new(move |vm, _this, args| {
            let desc = args
                .first()
                .copied()
                .and_then(JsVal::as_obj)
                .ok_or_else(|| VmError::TypeError(String::from("Global descriptor required")))?;
            let val_str = get_prop_str(vm, desc, "value").unwrap_or_else(|| String::from("i32"));
            let val_type = match val_str.as_str() {
                "i32" => ValType::I32,
                "i64" => ValType::I64,
                "f32" => ValType::F32,
                "f64" => ValType::F64,
                "funcref" | "anyfunc" => ValType::FuncRef,
                "externref" => ValType::ExternRef,
                _ => {
                    return Err(VmError::TypeError(format!(
                        "invalid global type `{val_str}`"
                    )));
                }
            };
            let mutable = get_prop_val(vm, desc, "mutable").is_some_and(|v| vm.is_truthy(v));
            let init_val = args
                .get(1)
                .copied()
                .filter(|v| !v.is_undefined())
                .map_or_else(
                    || val_type.default_val(),
                    |v| js_to_wasm_val(vm, v, val_type),
                );
            let glob = WasmGlobal::new(GlobalType { val_type, mutable }, init_val);
            Ok(JsVal::from_obj(wrap_global(vm, &st, glob_proto, glob)))
        }),
    );
    set_prop_val(vm, glob_ctor, "prototype", JsVal::from_obj(glob_proto));
    set_prop_val(vm, wasm_ns, "Global", JsVal::from_obj(glob_ctor));

    // WebAssembly.Module
    let st = Rc::clone(&store);
    let mod_ctor = vm.heap.alloc_host_closure(
        Some(vm.function_proto),
        "Module",
        vec![mod_proto],
        Rc::new(move |vm, _this, args| {
            let bytes = extract_wasm_bytes(vm, args.first().copied().unwrap_or(JsVal::UNDEFINED))?;
            let compiled = Rc::new(compile_module(&bytes).map_err(wasm_err_to_vm)?);
            Ok(JsVal::from_obj(wrap_module(vm, &st, mod_proto, compiled)))
        }),
    );
    set_prop_val(vm, mod_ctor, "prototype", JsVal::from_obj(mod_proto));
    set_prop_val(vm, wasm_ns, "Module", JsVal::from_obj(mod_ctor));

    // WebAssembly.Instance
    let st = Rc::clone(&store);
    let inst_ctor = vm.heap.alloc_host_closure(
        Some(vm.function_proto),
        "Instance",
        vec![inst_proto, mem_proto, tbl_proto, glob_proto],
        Rc::new(move |vm, _this, args| {
            let mod_val = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            let module = lookup_module(vm, &st, mod_val)?;
            let import_obj = args.get(1).copied().and_then(JsVal::as_obj);
            let inst_obj = instantiate_js_module(
                vm, &st, &module, import_obj, inst_proto, mem_proto, tbl_proto, glob_proto,
            )?;
            Ok(JsVal::from_obj(inst_obj))
        }),
    );
    set_prop_val(vm, inst_ctor, "prototype", JsVal::from_obj(inst_proto));
    set_prop_val(vm, wasm_ns, "Instance", JsVal::from_obj(inst_ctor));

    // WebAssembly.compile(bytes) -> Promise<Module>
    let st = Rc::clone(&store);
    def_host_fn(
        vm,
        wasm_ns,
        "compile",
        vec![mod_proto],
        Rc::new(move |vm, _this, args| {
            let p = new_pending_promise(vm);
            match extract_wasm_bytes(vm, args.first().copied().unwrap_or(JsVal::UNDEFINED))
                .and_then(|b| compile_module(&b).map_err(wasm_err_to_vm))
            {
                Ok(m) => {
                    let m_obj = wrap_module(vm, &st, mod_proto, Rc::new(m));
                    resolve_promise(vm, p, JsVal::from_obj(m_obj));
                }
                Err(e) => {
                    let ev = vm.vm_error_to_js_val(&e);
                    reject_promise(vm, p, ev);
                }
            }
            Ok(JsVal::from_obj(p))
        }),
    );

    // WebAssembly.instantiate(bytesOrModule, importObject?) -> Promise<{module, instance} | Instance>
    let st = Rc::clone(&store);
    def_host_fn(
        vm,
        wasm_ns,
        "instantiate",
        vec![mod_proto, inst_proto, mem_proto, tbl_proto, glob_proto],
        Rc::new(move |vm, _this, args| {
            let p = new_pending_promise(vm);
            let first = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            let import_obj = args.get(1).copied().and_then(JsVal::as_obj);

            if let Ok(module) = lookup_module(vm, &st, first) {
                match instantiate_js_module(
                    vm, &st, &module, import_obj, inst_proto, mem_proto, tbl_proto, glob_proto,
                ) {
                    Ok(inst_obj) => resolve_promise(vm, p, JsVal::from_obj(inst_obj)),
                    Err(e) => {
                        let ev = vm.vm_error_to_js_val(&e);
                        reject_promise(vm, p, ev);
                    }
                }
                return Ok(JsVal::from_obj(p));
            }

            let res = extract_wasm_bytes(vm, first)
                .and_then(|b| compile_module(&b).map_err(wasm_err_to_vm))
                .and_then(|compiled| {
                    let rc_mod = Rc::new(compiled);
                    let mod_obj = wrap_module(vm, &st, mod_proto, Rc::clone(&rc_mod));
                    let inst_obj = instantiate_js_module(
                        vm, &st, &rc_mod, import_obj, inst_proto, mem_proto, tbl_proto, glob_proto,
                    )?;
                    let pair = vm.heap.alloc_plain(Some(vm.object_proto));
                    set_prop_val(vm, pair, "module", JsVal::from_obj(mod_obj));
                    set_prop_val(vm, pair, "instance", JsVal::from_obj(inst_obj));
                    Ok(JsVal::from_obj(pair))
                });
            match res {
                Ok(v) => resolve_promise(vm, p, v),
                Err(e) => {
                    let ev = vm.vm_error_to_js_val(&e);
                    reject_promise(vm, p, ev);
                }
            }
            Ok(JsVal::from_obj(p))
        }),
    );

    // Streaming hooks (`compileStreaming` / `instantiateStreaming`) bridging `velo-webapi` Response / Promise<Response>
    let st = Rc::clone(&store);
    def_host_fn(
        vm,
        wasm_ns,
        "compileStreaming",
        vec![wasm_ns, mod_proto],
        Rc::new(move |vm, _this, args| {
            let source = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            chain_streaming_response(
                vm, source, wasm_ns, None, &st, mod_proto, inst_proto, mem_proto, tbl_proto,
                glob_proto, false,
            )
        }),
    );

    let st = Rc::clone(&store);
    def_host_fn(
        vm,
        wasm_ns,
        "instantiateStreaming",
        vec![
            wasm_ns, mod_proto, inst_proto, mem_proto, tbl_proto, glob_proto,
        ],
        Rc::new(move |vm, _this, args| {
            let source = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            let import_obj = args.get(1).copied().and_then(JsVal::as_obj);
            chain_streaming_response(
                vm, source, wasm_ns, import_obj, &st, mod_proto, inst_proto, mem_proto, tbl_proto,
                glob_proto, true,
            )
        }),
    );

    set_prop_val(vm, vm.global, "WebAssembly", JsVal::from_obj(wasm_ns));
}

fn chain_streaming_response(
    vm: &mut Vm,
    source: JsVal,
    wasm_ns: ObjId,
    import_obj: Option<ObjId>,
    store: &Rc<RefCell<WasmJsStore>>,
    mod_proto: ObjId,
    inst_proto: ObjId,
    mem_proto: ObjId,
    tbl_proto: ObjId,
    glob_proto: ObjId,
    do_instantiate: bool,
) -> Result<JsVal, VmError> {
    let out_promise = new_pending_promise(vm);

    // Wrap `source` in a resolved Promise if it isn't already a Promise-like with `.then`
    let resp_promise = if let Some(oid) = source.as_obj()
        && get_prop_val(vm, oid, "then").is_some_and(|v| v.as_obj().is_some())
    {
        oid
    } else {
        let p = new_pending_promise(vm);
        resolve_promise(vm, p, source);
        p
    };

    let st = Rc::clone(store);
    let mut kept = vec![
        out_promise,
        wasm_ns,
        mod_proto,
        inst_proto,
        mem_proto,
        tbl_proto,
        glob_proto,
    ];
    if let Some(io) = import_obj {
        kept.push(io);
    }

    let on_resp = vm.heap.alloc_host_closure(
        Some(vm.function_proto),
        "wasmStreamingResp",
        kept.clone(),
        Rc::new(move |vm, _this, args| {
            let resp = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            let Some(resp_id) = resp.as_obj() else {
                let err = vm.vm_error_to_js_val(&VmError::TypeError(String::from(
                    "streaming source did not resolve to a Response",
                )));
                reject_promise(vm, out_promise, err);
                return Ok(JsVal::UNDEFINED);
            };
            let Some(ab_fn) = get_prop_val(vm, resp_id, "arrayBuffer") else {
                let err = vm.vm_error_to_js_val(&VmError::TypeError(String::from(
                    "Response missing arrayBuffer()",
                )));
                reject_promise(vm, out_promise, err);
                return Ok(JsVal::UNDEFINED);
            };
            let ab_prom = vm.call_value(ab_fn, JsVal::from_obj(resp_id), &[])?;
            let Some(ab_prom_id) = ab_prom.as_obj() else {
                let err = vm.vm_error_to_js_val(&VmError::TypeError(String::from(
                    "arrayBuffer() did not return a Promise",
                )));
                reject_promise(vm, out_promise, err);
                return Ok(JsVal::UNDEFINED);
            };

            let st2 = Rc::clone(&st);
            let on_buf = vm.heap.alloc_host_closure(
                Some(vm.function_proto),
                "wasmStreamingBuf",
                kept.clone(),
                Rc::new(move |vm, _this, bargs| {
                    let buf_val = bargs.first().copied().unwrap_or(JsVal::UNDEFINED);
                    let res = extract_wasm_bytes(vm, buf_val)
                        .and_then(|b| compile_module(&b).map_err(wasm_err_to_vm))
                        .and_then(|compiled| {
                            let rc_mod = Rc::new(compiled);
                            let mod_obj = wrap_module(vm, &st2, mod_proto, Rc::clone(&rc_mod));
                            if !do_instantiate {
                                return Ok(JsVal::from_obj(mod_obj));
                            }
                            let inst_obj = instantiate_js_module(
                                vm, &st2, &rc_mod, import_obj, inst_proto, mem_proto, tbl_proto,
                                glob_proto,
                            )?;
                            let pair = vm.heap.alloc_plain(Some(vm.object_proto));
                            set_prop_val(vm, pair, "module", JsVal::from_obj(mod_obj));
                            set_prop_val(vm, pair, "instance", JsVal::from_obj(inst_obj));
                            Ok(JsVal::from_obj(pair))
                        });
                    match res {
                        Ok(v) => resolve_promise(vm, out_promise, v),
                        Err(e) => {
                            let ev = vm.vm_error_to_js_val(&e);
                            reject_promise(vm, out_promise, ev);
                        }
                    }
                    Ok(JsVal::UNDEFINED)
                }),
            );
            let on_rej = vm.heap.alloc_host_closure(
                Some(vm.function_proto),
                "wasmStreamingReject",
                vec![out_promise],
                Rc::new(move |vm, _this, rargs| {
                    reject_promise(
                        vm,
                        out_promise,
                        rargs.first().copied().unwrap_or(JsVal::UNDEFINED),
                    );
                    Ok(JsVal::UNDEFINED)
                }),
            );
            if let Some(then_fn) = get_prop_val(vm, ab_prom_id, "then") {
                let _ = vm.call_value(
                    then_fn,
                    JsVal::from_obj(ab_prom_id),
                    &[JsVal::from_obj(on_buf), JsVal::from_obj(on_rej)],
                )?;
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let on_rej = vm.heap.alloc_host_closure(
        Some(vm.function_proto),
        "wasmStreamingOuterReject",
        vec![out_promise],
        Rc::new(move |vm, _this, rargs| {
            reject_promise(
                vm,
                out_promise,
                rargs.first().copied().unwrap_or(JsVal::UNDEFINED),
            );
            Ok(JsVal::UNDEFINED)
        }),
    );
    if let Some(then_fn) = get_prop_val(vm, resp_promise, "then") {
        let _ = vm.call_value(
            then_fn,
            JsVal::from_obj(resp_promise),
            &[JsVal::from_obj(on_resp), JsVal::from_obj(on_rej)],
        )?;
    }

    Ok(JsVal::from_obj(out_promise))
}

fn instantiate_js_module(
    vm: &mut Vm,
    store: &Rc<RefCell<WasmJsStore>>,
    module: &Rc<WasmModule>,
    import_obj: Option<ObjId>,
    inst_proto: ObjId,
    mem_proto: ObjId,
    tbl_proto: ObjId,
    glob_proto: ObjId,
) -> Result<ObjId, VmError> {
    let mut imports = Imports::new();
    for imp in &module.imports {
        let mod_obj = import_obj
            .and_then(|io| get_prop_val(vm, io, &imp.module))
            .and_then(JsVal::as_obj)
            .ok_or_else(|| {
                VmError::TypeError(format!("LinkError: missing import module `{}`", imp.module))
            })?;
        let val = get_prop_val(vm, mod_obj, &imp.name).ok_or_else(|| {
            VmError::TypeError(format!(
                "LinkError: missing import `{}.{}`",
                imp.module, imp.name
            ))
        })?;
        let ext = match &imp.kind {
            ImportKind::Func(type_idx) => {
                let fn_obj = val.as_obj().ok_or_else(|| {
                    VmError::TypeError(format!(
                        "LinkError: import `{}.{}` is not a function",
                        imp.module, imp.name
                    ))
                })?;
                store.borrow_mut().host_funcs.push(fn_obj);
                let ft = module.types[*type_idx as usize].clone();
                let res_types = ft.results.clone();
                let st_cb = Rc::clone(store);
                let cb: HostFuncCallback = Rc::new(move |args, ctx| {
                    let Some(vm) = ctx.downcast_mut::<Vm>() else {
                        return Err(WasmError::Trap(String::from("missing JS VM context")));
                    };
                    sync_globals_to_js(vm, &st_cb);
                    let js_args: Vec<JsVal> = args.iter().map(|&v| wasm_val_to_js(vm, v)).collect();
                    let ret = vm
                        .call_value(JsVal::from_obj(fn_obj), JsVal::UNDEFINED, &js_args)
                        .map_err(|e| WasmError::Trap(e.to_string()))?;
                    sync_globals_from_js(vm, &st_cb);
                    let mut out = Vec::with_capacity(res_types.len());
                    if res_types.len() == 1 {
                        out.push(js_to_wasm_val(vm, ret, res_types[0]));
                    } else if res_types.len() > 1 {
                        for (i, &rt) in res_types.iter().enumerate() {
                            let elem = ret
                                .as_obj()
                                .and_then(|aid| vm.heap.get(aid))
                                .and_then(|o| match &o.payload {
                                    ObjectPayload::Array(elems) => elems.get(i).copied(),
                                    _ => None,
                                })
                                .unwrap_or(JsVal::UNDEFINED);
                            out.push(js_to_wasm_val(vm, elem, rt));
                        }
                    }
                    Ok(out)
                });
                ExternVal::Func {
                    ty: ft,
                    callback: cb,
                }
            }
            ImportKind::Memory(_) => {
                let hid = val
                    .as_obj()
                    .and_then(|o| get_prop_val(vm, o, "__wasm_mem_id"))
                    .and_then(JsVal::as_i32)
                    .ok_or_else(|| {
                        VmError::TypeError(format!(
                            "LinkError: import `{}.{}` is not a WebAssembly.Memory",
                            imp.module, imp.name
                        ))
                    })?;
                let mem = store
                    .borrow()
                    .memories
                    .get(&hid)
                    .cloned()
                    .ok_or_else(|| VmError::TypeError(String::from("unknown Memory import")))?;
                ExternVal::Memory(mem)
            }
            ImportKind::Table(_) => {
                let tbl = lookup_table(vm, store, val)?;
                ExternVal::Table(tbl)
            }
            ImportKind::Global(gty) => {
                let glob = if let Some(hid) = val
                    .as_obj()
                    .and_then(|o| get_prop_val(vm, o, "__wasm_glob_id"))
                    .and_then(JsVal::as_i32)
                    && let Some((_, g)) = store.borrow().globals.get(&hid)
                {
                    g.clone()
                } else {
                    WasmGlobal::new(*gty, js_to_wasm_val(vm, val, gty.val_type))
                };
                ExternVal::Global(glob)
            }
        };
        imports.insert(imp.module.clone(), imp.name.clone(), ext);
    }

    sync_globals_from_js(vm, store);
    let instance =
        WasmInstance::instantiate(Rc::clone(module), &imports, vm).map_err(wasm_err_to_vm)?;
    sync_globals_to_js(vm, store);

    let inst_id = store.borrow_mut().next_handle();
    store
        .borrow_mut()
        .instances
        .insert(inst_id, Rc::clone(&instance));

    let exports_obj = vm.heap.alloc_plain(Some(vm.object_proto));
    for exp in &module.exports {
        let Some(item) = instance.export(&exp.name) else {
            continue;
        };
        let js_val = match item {
            ExportItem::Func(func_idx) => {
                let fidx = *func_idx;
                let sig = instance.func_type(fidx).cloned().unwrap_or(FuncType {
                    params: Vec::new(),
                    results: Vec::new(),
                });
                let inst_rc = Rc::clone(&instance);
                let st_call = Rc::clone(store);
                let fn_obj = vm.heap.alloc_host_closure(
                    Some(vm.function_proto),
                    "wasmExport",
                    vec![],
                    Rc::new(move |vm, _this, args| {
                        sync_globals_from_js(vm, &st_call);
                        let mut wargs = Vec::with_capacity(sig.params.len());
                        for (i, &pty) in sig.params.iter().enumerate() {
                            let jv = args.get(i).copied().unwrap_or(JsVal::UNDEFINED);
                            wargs.push(js_to_wasm_val(vm, jv, pty));
                        }
                        let results = inst_rc
                            .call_func_index(fidx, &wargs, vm, 0)
                            .map_err(wasm_err_to_vm)?;
                        sync_globals_to_js(vm, &st_call);
                        Ok(match results.len() {
                            0 => JsVal::UNDEFINED,
                            1 => wasm_val_to_js(vm, results[0]),
                            _ => {
                                let elems: Vec<JsVal> =
                                    results.into_iter().map(|r| wasm_val_to_js(vm, r)).collect();
                                JsVal::from_obj(vm.heap.alloc_array(Some(vm.array_proto), elems))
                            }
                        })
                    }),
                );
                JsVal::from_obj(fn_obj)
            }
            ExportItem::Memory(mem) => {
                JsVal::from_obj(wrap_memory(vm, store, mem_proto, mem.clone()))
            }
            ExportItem::Table(tbl) => {
                JsVal::from_obj(wrap_table(vm, store, tbl_proto, tbl.clone()))
            }
            ExportItem::Global(glob) => {
                JsVal::from_obj(wrap_global(vm, store, glob_proto, glob.clone()))
            }
        };
        set_prop_val(vm, exports_obj, &exp.name, js_val);
    }

    let inst_obj = vm.heap.alloc_plain(Some(inst_proto));
    set_prop_val(vm, inst_obj, "__wasm_inst_id", JsVal::from_i32(inst_id));
    set_prop_val(vm, inst_obj, "exports", JsVal::from_obj(exports_obj));
    Ok(inst_obj)
}

fn wrap_module(
    vm: &mut Vm,
    store: &Rc<RefCell<WasmJsStore>>,
    mod_proto: ObjId,
    module: Rc<WasmModule>,
) -> ObjId {
    let hid = store.borrow_mut().next_handle();
    store.borrow_mut().modules.insert(hid, module);
    let obj = vm.heap.alloc_plain(Some(mod_proto));
    set_prop_val(vm, obj, "__wasm_mod_id", JsVal::from_i32(hid));
    obj
}

fn wrap_memory(
    vm: &mut Vm,
    store: &Rc<RefCell<WasmJsStore>>,
    mem_proto: ObjId,
    mem: WasmMemory,
) -> ObjId {
    let hid = store.borrow_mut().next_handle();
    let shared_buf = vm.heap.alloc(
        Some(vm.arraybuffer_proto),
        ObjectPayload::SharedArrayBuffer(Rc::clone(&mem.data)),
    );
    store.borrow_mut().memories.insert(hid, mem);
    let obj = vm.heap.alloc_plain(Some(mem_proto));
    set_prop_val(vm, obj, "__wasm_mem_id", JsVal::from_i32(hid));
    set_prop_val(vm, obj, "buffer", JsVal::from_obj(shared_buf));
    obj
}

fn wrap_table(
    vm: &mut Vm,
    store: &Rc<RefCell<WasmJsStore>>,
    tbl_proto: ObjId,
    tbl: WasmTable,
) -> ObjId {
    let hid = store.borrow_mut().next_handle();
    let len = tbl.size() as i32;
    store.borrow_mut().tables.insert(hid, tbl);
    let obj = vm.heap.alloc_plain(Some(tbl_proto));
    set_prop_val(vm, obj, "__wasm_tbl_id", JsVal::from_i32(hid));
    set_prop_val(vm, obj, "length", JsVal::from_i32(len));
    obj
}

fn wrap_global(
    vm: &mut Vm,
    store: &Rc<RefCell<WasmJsStore>>,
    glob_proto: ObjId,
    glob: WasmGlobal,
) -> ObjId {
    let hid = store.borrow_mut().next_handle();
    let obj = vm.heap.alloc_plain(Some(glob_proto));
    let jv = wasm_val_to_js(vm, glob.get());
    set_prop_val(vm, obj, "__wasm_glob_id", JsVal::from_i32(hid));
    set_prop_val(vm, obj, "value", jv);
    store.borrow_mut().globals.insert(hid, (obj, glob));
    obj
}

fn sync_globals_from_js(vm: &mut Vm, store: &Rc<RefCell<WasmJsStore>>) {
    let pairs: Vec<(ObjId, WasmGlobal)> = store.borrow().globals.values().cloned().collect();
    for (oid, glob) in pairs {
        if glob.ty.mutable
            && let Some(jv) = get_prop_val(vm, oid, "value")
        {
            let _ = glob.set(js_to_wasm_val(vm, jv, glob.ty.val_type));
        }
    }
}

fn sync_globals_to_js(vm: &mut Vm, store: &Rc<RefCell<WasmJsStore>>) {
    let pairs: Vec<(ObjId, WasmGlobal)> = store.borrow().globals.values().cloned().collect();
    for (oid, glob) in pairs {
        let jv = wasm_val_to_js(vm, glob.get());
        set_prop_val(vm, oid, "value", jv);
    }
}

fn lookup_module(
    vm: &mut Vm,
    store: &Rc<RefCell<WasmJsStore>>,
    val: JsVal,
) -> Result<Rc<WasmModule>, VmError> {
    let hid = val
        .as_obj()
        .and_then(|o| get_prop_val(vm, o, "__wasm_mod_id"))
        .and_then(JsVal::as_i32)
        .ok_or_else(|| VmError::TypeError(String::from("expected WebAssembly.Module")))?;
    store
        .borrow()
        .modules
        .get(&hid)
        .cloned()
        .ok_or_else(|| VmError::TypeError(String::from("unknown WebAssembly.Module")))
}

fn lookup_table(
    vm: &mut Vm,
    store: &Rc<RefCell<WasmJsStore>>,
    val: JsVal,
) -> Result<WasmTable, VmError> {
    let hid = val
        .as_obj()
        .and_then(|o| get_prop_val(vm, o, "__wasm_tbl_id"))
        .and_then(JsVal::as_i32)
        .ok_or_else(|| VmError::TypeError(String::from("expected WebAssembly.Table")))?;
    store
        .borrow()
        .tables
        .get(&hid)
        .cloned()
        .ok_or_else(|| VmError::TypeError(String::from("unknown WebAssembly.Table")))
}

fn extract_wasm_bytes(vm: &Vm, val: JsVal) -> Result<Vec<u8>, VmError> {
    let Some(oid) = val.as_obj() else {
        return Err(VmError::TypeError(String::from(
            "expected ArrayBuffer or TypedArray for Wasm binary",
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
            .map(|&e| vm.to_number(e) as i64 as u8)
            .collect()),
        _ => Err(VmError::TypeError(String::from(
            "expected BufferSource for WebAssembly binary",
        ))),
    }
}

fn js_to_wasm_val(vm: &Vm, val: JsVal, target: ValType) -> WasmVal {
    match target {
        ValType::I32 => WasmVal::I32(vm.to_number(val) as i64 as i32),
        ValType::I64 => WasmVal::I64(vm.to_number(val) as i64),
        ValType::F32 => WasmVal::F32(vm.to_number(val) as f32),
        ValType::F64 => WasmVal::F64(vm.to_number(val)),
        ValType::V128 => WasmVal::V128(0),
        ValType::FuncRef => WasmVal::FuncRef(val.as_i32().map(|i| i as u32)),
        ValType::ExternRef => {
            if val.is_nullish() {
                WasmVal::ExternRef(None)
            } else {
                WasmVal::ExternRef(Some(val.raw_bits()))
            }
        }
    }
}

fn wasm_val_to_js(_vm: &Vm, val: WasmVal) -> JsVal {
    match val {
        WasmVal::I32(v) => JsVal::from_i32(v),
        WasmVal::I64(v) => JsVal::from_f64(v as f64),
        WasmVal::F32(v) => JsVal::from_f64(f64::from(v)),
        WasmVal::F64(v) => JsVal::from_f64(v),
        WasmVal::V128(_) => JsVal::UNDEFINED,
        WasmVal::FuncRef(Some(idx)) => JsVal::from_i32(idx as i32),
        WasmVal::FuncRef(None) | WasmVal::ExternRef(None) => JsVal::NULL,
        WasmVal::ExternRef(Some(bits)) => JsVal::from_raw_bits(bits),
    }
}

fn wasm_err_to_vm(err: WasmError) -> VmError {
    match err {
        WasmError::Decode(m) | WasmError::Validation(m) => {
            VmError::TypeError(format!("CompileError: {m}"))
        }
        WasmError::Link(m) => VmError::TypeError(format!("LinkError: {m}")),
        other => VmError::RangeError(format!("RuntimeError: {other}")),
    }
}

fn def_host_fn(
    vm: &mut Vm,
    target: ObjId,
    name: &'static str,
    kept_objs: Vec<ObjId>,
    func: velo_js::heap::BoundHostFn,
) {
    let fn_obj = vm
        .heap
        .alloc_host_closure(Some(vm.function_proto), name, kept_objs, func);
    let key = vm.heap.strings.intern(name);
    vm.heap
        .set_prop_ic(target, key, JsVal::from_obj(fn_obj), None);
}

fn set_prop_str(vm: &mut Vm, target: ObjId, key: &str, val: &str) {
    let k = vm.heap.strings.intern(key);
    let v = vm.heap.strings.intern(val);
    vm.heap.set_prop_ic(target, k, JsVal::from_str(v), None);
}

fn set_prop_val(vm: &mut Vm, target: ObjId, key: &str, val: JsVal) {
    let k = vm.heap.strings.intern(key);
    vm.heap.set_prop_ic(target, k, val, None);
}

fn get_prop_val(vm: &mut Vm, target: ObjId, key: &str) -> Option<JsVal> {
    let k = vm.heap.strings.intern(key);
    vm.heap.get_prop_ic(target, k, None)
}

fn get_prop_str(vm: &mut Vm, target: ObjId, key: &str) -> Option<String> {
    let v = get_prop_val(vm, target, key)?;
    if v.is_nullish() {
        None
    } else {
        Some(vm.to_string(v))
    }
}
