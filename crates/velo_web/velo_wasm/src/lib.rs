//! `velo-wasm` — WebAssembly 2.0 binary validator, decoder, bounded linear-memory runtime
//! (multi-value, bulk memory, reference types, SIMD128), and `WebAssembly` JS API bridge.

pub mod js_api;
pub mod memory;
pub mod module;
pub mod runtime;
pub mod types;

pub use js_api::install_webassembly;
pub use memory::{MAX_INSTANCE_PAGES, WASM_PAGE_SIZE, WasmGlobal, WasmMemory, WasmTable};
pub use module::{
    ExportDesc, ExportKind, ImportDesc, ImportKind, WasmModule, compile_module, validate_bytes,
};
pub use runtime::{ExportItem, ExternVal, HostFuncCallback, Imports, WasmInstance};
pub use types::{FuncType, GlobalType, Limits, MemoryType, TableType, ValType, WasmError, WasmVal};

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use std::rc::Rc;
    use velo_js::JsRuntime;

    #[test]
    fn validates_and_executes_multivalue_bulk_memory_and_reference_tables() {
        let wasm = wat::parse_str(
            r#"
            (module
              (memory (export "mem") 1 4)
              (table (export "tbl") 2 funcref)
              (elem (i32.const 0) $double $triple)

              (func $double (param i32) (result i32)
                local.get 0
                i32.const 2
                i32.mul)

              (func $triple (param i32) (result i32)
                local.get 0
                i32.const 3
                i32.mul)

              ;; Multi-value return: (a + b, a - b)
              (func (export "sum_diff") (param i32 i32) (result i32 i32)
                local.get 0
                local.get 1
                i32.add
                local.get 0
                local.get 1
                i32.sub)

              ;; Indirect call via table + reference check
              (func (export "apply_table") (param $idx i32) (param $x i32) (result i32)
                local.get $x
                local.get $idx
                call_indirect (param i32) (result i32))

              ;; Bulk memory fill + copy
              (func (export "fill_and_copy") (result i32)
                i32.const 0
                i32.const 7
                i32.const 16
                memory.fill
                i32.const 64
                i32.const 0
                i32.const 16
                memory.copy
                i32.const 70
                i32.load8_u)

              ;; Reference types null check
              (func (export "is_null_ref") (result i32)
                ref.null extern
                ref.is_null)
            )
            "#,
        )
        .expect("wat");

        assert!(validate_bytes(&wasm).is_ok());
        assert!(validate_bytes(b"not-valid-wasm").is_err());

        let module = Rc::new(compile_module(&wasm).expect("compile"));
        let mut dummy = ();
        let inst = WasmInstance::instantiate(module, &Imports::new(), &mut dummy).expect("inst");

        let mv = inst
            .call("sum_diff", &[WasmVal::I32(10), WasmVal::I32(4)])
            .expect("sum_diff");
        assert_eq!(mv, vec![WasmVal::I32(14), WasmVal::I32(6)]);

        assert_eq!(
            inst.call("apply_table", &[WasmVal::I32(0), WasmVal::I32(7)])
                .expect("double"),
            vec![WasmVal::I32(14)]
        );
        assert_eq!(
            inst.call("apply_table", &[WasmVal::I32(1), WasmVal::I32(7)])
                .expect("triple"),
            vec![WasmVal::I32(21)]
        );
        assert_eq!(
            inst.call("fill_and_copy", &[]).expect("bulk"),
            vec![WasmVal::I32(7)]
        );
        assert_eq!(
            inst.call("is_null_ref", &[]).expect("ref"),
            vec![WasmVal::I32(1)]
        );
    }

    #[test]
    fn enforces_linear_memory_bounds_and_executes_simd128() {
        let wasm = wat::parse_str(
            r#"
            (module
              (memory (export "mem") 1 2)

              (func (export "simd_add_mul") (param i32 i32) (result i32)
                ;; splat a into i32x4, splat b into i32x4, add, multiply by 3, extract lane 2
                local.get 0
                i32x4.splat
                local.get 1
                i32x4.splat
                i32x4.add
                i32.const 3
                i32x4.splat
                i32x4.mul
                i32x4.extract_lane 2)

              (func (export "simd_mem_roundtrip") (param f32) (result f32)
                i32.const 16
                local.get 0
                f32x4.splat
                f32x4.sqrt
                v128.store
                i32.const 16
                v128.load
                f32x4.extract_lane 3)

              (func (export "oob_read") (result i32)
                i32.const 65536
                i32.load)
            )
            "#,
        )
        .expect("wat");

        let module = Rc::new(compile_module(&wasm).expect("compile"));
        let mut dummy = ();
        let inst = WasmInstance::instantiate(module, &Imports::new(), &mut dummy).expect("inst");

        assert_eq!(
            inst.call("simd_add_mul", &[WasmVal::I32(5), WasmVal::I32(9)])
                .expect("simd"),
            vec![WasmVal::I32(42)]
        );
        assert_eq!(
            inst.call("simd_mem_roundtrip", &[WasmVal::F32(25.0)])
                .expect("simd f32"),
            vec![WasmVal::F32(5.0)]
        );
        assert_eq!(
            inst.call("oob_read", &[]),
            Err(WasmError::MemoryOutOfBounds)
        );
    }

    #[test]
    fn js_wasm_shared_memory_imports_exports_globals_and_streaming() {
        let wasm = wat::parse_str(
            r#"
            (module
              (import "env" "scale" (func $scale (param i32) (result i32)))
              (import "env" "mem" (memory 1 4))
              (global $counter (export "counter") (mut i32) (i32.const 10))

              (func (export "write_and_scale") (param $off i32) (param $val i32) (result i32)
                (local $scaled i32)
                (local.set $scaled (call $scale (local.get $val)))
                (i32.store (local.get $off) (local.get $scaled))
                (global.set $counter (i32.add (global.get $counter) (i32.const 1)))
                (local.get $scaled))

              (func (export "read_byte") (param $off i32) (result i32)
                (i32.load8_u (local.get $off)))
            )
            "#,
        )
        .expect("wat");

        let mut js = JsRuntime::new();
        install_webassembly(js.vm_mut());

        // Inject raw Wasm bytes as a JS Uint8Array
        let byte_list: String = wasm.iter().map(u8::to_string).collect::<Vec<_>>().join(",");

        let script = format!(
            r"
            const wasmBytes = new Uint8Array([{byte_list}]);
            var validOk = WebAssembly.validate(wasmBytes);
            var invalidOk = WebAssembly.validate(new Uint8Array([1, 2, 3, 4]));

            const mem = new WebAssembly.Memory({{ initial: 1, maximum: 4 }});
            const u8 = new Uint8Array(mem.buffer);
            u8[128] = 99;

            var scaledRes = 0;
            var sharedReadFromJs = 0;
            var jsWriteSeenByWasm = 0;
            var counterAfter = 0;
            var streamingOk = false;

            const imports = {{
                env: {{
                    scale: function(x) {{ return x * 4; }},
                    mem: mem
                }}
            }};

            WebAssembly.instantiate(wasmBytes, imports).then(function(res) {{
                const ex = res.instance.exports;
                scaledRes = ex.write_and_scale(0, 11);
                // Shared ArrayBuffer: Int32Array view sees Wasm's store immediately!
                const i32 = new Int32Array(mem.buffer);
                sharedReadFromJs = i32[0];
                // Wasm sees JS's earlier write at offset 128!
                jsWriteSeenByWasm = ex.read_byte(128);
                counterAfter = ex.counter.value;
            }});

            // Test instantiateStreaming hook with a duck-typed Response Promise
            const fakeResp = Promise.resolve({{
                arrayBuffer: function() {{ return Promise.resolve(wasmBytes.buffer); }}
            }});
            WebAssembly.instantiateStreaming(fakeResp, imports).then(function(res) {{
                streamingOk = res.instance.exports.read_byte(128) === 99;
            }});
            "
        );

        js.eval_script(&script).expect("eval wasm js");
        let _ = js.run_event_loop_until_idle(32).expect("microtasks");

        let eval = |js: &mut JsRuntime, expr: &str| {
            let v = js.eval_script(expr).expect("expr");
            js.format_val(v)
        };
        assert_eq!(eval(&mut js, "validOk"), "true");
        assert_eq!(eval(&mut js, "invalidOk"), "false");
        assert_eq!(eval(&mut js, "scaledRes"), "44");
        assert_eq!(eval(&mut js, "sharedReadFromJs"), "44");
        assert_eq!(eval(&mut js, "jsWriteSeenByWasm"), "99");
        assert_eq!(eval(&mut js, "counterAfter"), "11");
        assert_eq!(eval(&mut js, "streamingOk"), "true");
    }
}
