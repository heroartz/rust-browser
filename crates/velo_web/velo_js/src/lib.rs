//! `velo-js` — Pure-Rust ECMAScript Bytecode Engine:
//! - 64-bit NaN-boxed `JsVal` (including `Symbol`)
//! - Interned string table (`StrPool`), Hidden Classes (`ShapeTable`), Inline Caches (`PropCache`)
//! - Mark-and-Sweep Garbage Collector with WeakMap/WeakSet ephemeron pruning
//! - Lexer (`unicode-ident`), Pratt/Recursive-Descent Parser, Bytecode Compiler, Stack VM
//! - `Promise` (`then`/`catch`/`finally`/`all`/`race`), `async`/`await`, `Proxy`/`Reflect`, `Symbol`,
//!   ES Modules (`import`/`export` with pluggable `ModuleResolver`), HTML5 Event Loop
//!   (`setTimeout`/`setInterval`/`queueMicrotask`/`requestAnimationFrame`), and WebIDL DOM bridge.

pub mod ast;
pub mod builtins;
pub mod bytecode;
pub mod compiler;
pub mod dom_bridge;
pub mod editing_bridge;
pub mod event_loop;
pub mod heap;
pub mod jit;
pub mod lexer;
pub mod modules;
pub mod parser;
pub mod value;
pub mod vm;
pub mod web_components;

pub use dom_bridge::DomBridgeState;
pub use event_loop::EventLoop;
pub use heap::{
    GcStats, Heap, PIC_CAPACITY, PicEntry, PropCache, ShapeTable, StrPool, TypedArrayKind,
};
pub use jit::JitStats;
pub use modules::{MemoryModuleResolver, ModuleResolver};
pub use value::{JsVal, ObjId, ShapeId, StrId, SymbolId, ValKind};
pub use vm::{Vm, VmError};

/// High-level JavaScript execution realm wrapping `Vm`.
pub struct JsRuntime {
    vm: Vm,
}

impl Default for JsRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl JsRuntime {
    /// Creates an isolated ECMAScript realm with core built-ins installed.
    #[must_use]
    pub fn new() -> Self {
        Self { vm: Vm::new() }
    }

    /// Evaluates a JavaScript script and returns its completion `JsVal`.
    pub fn eval_script(&mut self, source: &str) -> Result<JsVal, VmError> {
        self.vm.eval(source)
    }

    /// Converts a `JsVal` produced by this runtime into its string representation.
    #[must_use]
    pub fn format_val(&self, val: JsVal) -> String {
        self.vm.to_string(val)
    }

    /// Enables or disables the Windows x86_64 Baseline JIT tier (useful for equivalence testing).
    pub fn set_jit_enabled(&mut self, enabled: bool) {
        self.vm.jit_enabled = enabled;
    }

    /// Returns live Baseline JIT compilation, execution, and deoptimization statistics.
    #[must_use]
    pub const fn jit_stats(&self) -> JitStats {
        self.vm.jit_stats
    }

    /// Runs a Mark-and-Sweep GC cycle and returns collection statistics.
    pub fn collect_garbage(&mut self) -> GcStats {
        self.vm.collect_garbage()
    }

    /// Returns a shared reference to the underlying `Vm`.
    #[must_use]
    pub const fn vm(&self) -> &Vm {
        &self.vm
    }

    /// Returns a mutable reference to the underlying `Vm`.
    pub fn vm_mut(&mut self) -> &mut Vm {
        &mut self.vm
    }

    /// Evaluates an ES Module (resolving imports via `resolver`) and returns its namespace object.
    pub fn eval_module(
        &mut self,
        specifier: &str,
        source: &str,
        resolver: &mut dyn ModuleResolver,
    ) -> Result<ObjId, VmError> {
        modules::eval_module(&mut self.vm, specifier, source, resolver)
    }

    /// Drains all queued microtasks (Microtask Checkpoint).
    pub fn run_microtasks(&mut self) -> Result<usize, VmError> {
        self.vm.run_microtasks()
    }

    /// Runs the next due macrotask followed by a Microtask Checkpoint.
    pub fn run_next_macrotask(&mut self) -> Result<bool, VmError> {
        self.vm.run_next_macrotask()
    }

    /// Runs one `requestAnimationFrame` callback batch followed by Microtask Checkpoints.
    pub fn run_raf_frame(&mut self) -> Result<usize, VmError> {
        self.vm.run_raf_frame()
    }

    /// Drives the HTML5 Event Loop until idle or `max_turns` is reached.
    pub fn run_event_loop_until_idle(&mut self, max_turns: usize) -> Result<usize, VmError> {
        self.vm.run_event_loop_until_idle(max_turns)
    }

    /// Attaches a `velo-dom::Document` to this realm and exposes it as `document`.
    pub fn attach_dom(&mut self, doc: velo_dom::Document) {
        dom_bridge::attach_document(&mut self.vm, doc);
    }

    /// Returns a shared reference to the attached `velo-dom::Document`.
    #[must_use]
    pub fn dom_document(&self) -> Option<&velo_dom::Document> {
        self.vm.dom.as_ref().map(|d| &d.doc)
    }

    /// Returns `true` if JS has mutated the attached DOM or inline styles since the last clear.
    #[must_use]
    pub fn is_dom_dirty(&self) -> bool {
        self.vm.dom.as_ref().is_some_and(|d| d.dirty)
    }

    /// Clears the DOM dirty flag after layout & repaint.
    pub fn clear_dom_dirty(&mut self) {
        if let Some(d) = &mut self.vm.dom {
            d.dirty = false;
        }
    }

    /// Dispatches a bubbling DOM event (e.g. `"click"`) on `target`, returning `true` if `preventDefault()` was called.
    pub fn dispatch_dom_event(
        &mut self,
        target: velo_dom::NodeId,
        event_type: &str,
    ) -> Result<bool, VmError> {
        dom_bridge::dispatch_dom_event_by_name(&mut self.vm, target, event_type)
    }

    /// Computes live layout geometry and delivers changed `ResizeObserver` and `IntersectionObserver` entries.
    pub fn flush_layout_observers(
        &mut self,
        viewport_width: f32,
        viewport_height: f32,
        scroll_x: f32,
        scroll_y: f32,
    ) -> Result<(), VmError> {
        web_components::flush_layout_observers(
            &mut self.vm,
            viewport_width,
            viewport_height,
            scroll_x,
            scroll_y,
        )
    }

    /// Inserts text at the active `Selection` inside a `contenteditable="true"` host (`beforeinput` -> mutate -> `input`).
    pub fn edit_insert_text(&mut self, text: &str) -> Result<bool, VmError> {
        editing_bridge::edit_insert_text(&mut self.vm, text, "insertText")
    }

    /// Deletes backward at the active `Selection` inside a `contenteditable="true"` host (`beforeinput` -> mutate -> `input`).
    pub fn edit_delete_backward(&mut self) -> Result<bool, VmError> {
        editing_bridge::edit_delete_backward(&mut self.vm)
    }

    /// Starts an IME composition session (`compositionstart`).
    pub fn composition_start(&mut self, data: &str) -> Result<bool, VmError> {
        editing_bridge::composition_start(&mut self.vm, data)
    }

    /// Updates active IME composition text (`compositionupdate` + composing `input`).
    pub fn composition_update(&mut self, data: &str) -> Result<bool, VmError> {
        editing_bridge::composition_update(&mut self.vm, data)
    }

    /// Commits active IME composition text (`compositionend` + final `input`).
    pub fn composition_end(&mut self, data: &str) -> Result<bool, VmError> {
        editing_bridge::composition_end(&mut self.vm, data)
    }

    /// Dispatches a `ClipboardEvent("paste")` with `text/plain` data (inserting into `contenteditable` unless prevented).
    pub fn dispatch_paste(&mut self, text: &str) -> Result<bool, VmError> {
        editing_bridge::dispatch_paste(&mut self.vm, text)
    }

    /// Returns lines captured via `console.log` / `console.warn` / `console.error`.
    #[must_use]
    pub fn console_output(&self) -> &[String] {
        &self.vm.console_output
    }

    /// Enable the baseline compiler on supported hosts.
    pub fn enable_baseline_jit(&mut self) {
        self.set_jit_enabled(true);
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn implicit_derived_constructor_forwards_arguments() -> Result<(), VmError> {
        let mut js = JsRuntime::new();
        let result = js.eval_script("class Base { constructor(a,b){ this.sum = a+b; } } class Mid extends Base {} class Child extends Mid { read(){ return this.sum; } } 1 + new Child(20,21).read();")?;
        assert_eq!(js.format_val(result), "42");
        Ok(())
    }

    #[test]
    fn arithmetic_precedence_optional_chaining_nullish_and_templates() {
        let mut rt = JsRuntime::new();
        let res = rt
            .eval_script(
                r"
                let a = 2 + 3 * 4 - (10 / 2) + 2 ** 3;
                const obj = { nested: { val: 42 } };
                const miss = null;
                const x = miss?.nested?.val ?? obj?.nested?.val ?? 0;
                const label = `sum=${a},x=${x}`;
                label
                ",
            )
            .expect("eval");
        assert_eq!(rt.format_val(res), "sum=17,x=42");
    }

    #[test]
    fn closures_capture_mutable_upvalues_and_arrows_keep_lexical_this() {
        let mut rt = JsRuntime::new();
        let res = rt
            .eval_script(
                r"
                function makeCounter(start) {
                    let count = start;
                    return {
                        inc: () => { count += 1; return count; },
                        get: () => count
                    };
                }
                const c = makeCounter(10);
                c.inc();
                c.inc();

                const box = {
                    factor: 3,
                    scaleAll(arr) {
                        return arr.map(n => n * this.factor);
                    }
                };
                const scaled = box.scaleAll([1, 2, c.get()]);
                scaled[0] + scaled[1] + scaled[2]
                ",
            )
            .expect("eval");
        // (1 + 2 + 12) * 3 = 45
        assert_eq!(res.as_i32(), Some(45));
    }

    #[test]
    fn prototype_chain_and_class_extends_super_static_inheritance() {
        let mut rt = JsRuntime::new();
        let res = rt
            .eval_script(
                r#"
                class Animal {
                    constructor(name) {
                        this.name = name;
                    }
                    speak() {
                        return this.name + " makes a sound";
                    }
                    static kind() {
                        return "creature";
                    }
                }
                class Dog extends Animal {
                    constructor(name, breed) {
                        super(name);
                        this.breed = breed;
                    }
                    speak() {
                        return super.speak() + " (woof)";
                    }
                }
                const d = new Dog("Rex", "Husky");
                const isDog = d instanceof Dog;
                const isAnimal = d instanceof Animal;
                const protoBase = { greeting: "hi" };
                const child = Object.create(protoBase);
                `${isDog}|${isAnimal}|${Dog.kind()}|${d.speak()}|${child.greeting}`
                "#,
            )
            .expect("eval");
        assert_eq!(
            rt.format_val(res),
            "true|true|creature|Rex makes a sound (woof)|hi"
        );
    }

    #[test]
    fn destructuring_defaults_rest_spread_and_for_of() {
        let mut rt = JsRuntime::new();
        let res = rt
            .eval_script(
                r"
                const [first, second = 20, ...tail] = [10, undefined, 30, 40];
                const { a, b: renamed = 5, ...others } = { a: 1, c: 3, d: 4 };
                const merged = [first, second, ...tail];
                const objMerged = { ...others, e: 5 };
                function sumAll(...nums) {
                    let total = 0;
                    for (const n of nums) {
                        total += n;
                    }
                    return total;
                }
                sumAll(...merged) + a + renamed + objMerged.c + objMerged.d + objMerged.e
                ",
            )
            .expect("eval");
        // sumAll(10, 20, 30, 40) = 100; + 1 + 5 + 3 + 4 + 5 = 118
        assert_eq!(res.as_i32(), Some(118));
    }

    #[test]
    fn try_catch_finally_and_throw_unwind_across_calls() {
        let mut rt = JsRuntime::new();
        let res = rt
            .eval_script(
                r#"
                let log = "";
                function boom() {
                    throw new Error("kaboom");
                }
                try {
                    log += "try:";
                    boom();
                    log += "unreachable";
                } catch (e) {
                    log += e.message + ":";
                } finally {
                    log += "finally";
                }
                log
                "#,
            )
            .expect("eval");
        assert_eq!(rt.format_val(res), "try:kaboom:finally");
    }

    #[test]
    fn map_set_weakmap_and_weakset_work_and_prune_on_gc() {
        let mut rt = JsRuntime::new();
        let res = rt
            .eval_script(
                r#"
                const m = new Map([["a", 1]]);
                m.set("b", 2);
                m.set("a", 10);
                const s = new Set([1, 2, 2, 3]);
                s.add(4);
                let setSum = 0;
                for (const v of s) { setSum += v; }

                const wm = new WeakMap();
                const ws = new WeakSet();
                let keepKey = { id: 1 };
                wm.set(keepKey, 99);
                ws.add(keepKey);
                {
                    let tempKey = { id: 2 };
                    wm.set(tempKey, 777);
                    ws.add(tempKey);
                }
                `${m.size}|${m.get("a") + m.get("b")}|${s.size}|${setSum}|${wm.get(keepKey)}|${ws.has(keepKey)}`
                "#,
            )
            .expect("eval");
        assert_eq!(rt.format_val(res), "2|12|4|10|99|true");

        let stats = rt.collect_garbage();
        assert!(
            stats.swept >= 1,
            "temporary WeakMap/WeakSet key should be swept"
        );
    }

    #[test]
    fn arraybuffer_and_typedarrays_share_underlying_bytes() {
        let mut rt = JsRuntime::new();
        let res = rt
            .eval_script(
                r"
                const buf = new ArrayBuffer(16);
                const u8 = new Uint8Array(buf);
                u8[0] = 0x78;
                u8[1] = 0x56;
                u8[2] = 0x34;
                u8[3] = 0x12;
                const i32 = new Int32Array(buf);
                const f64 = new Float64Array(buf, 8, 1);
                f64[0] = 3.5;
                const sub = u8.subarray(1, 3);
                `${buf.byteLength}|${i32[0]}|${f64[0]}|${sub.length}|${sub[0]}|${sub[1]}`
                ",
            )
            .expect("eval");
        // 0x12345678 = 305419896
        assert_eq!(rt.format_val(res), "16|305419896|3.5|2|86|52");
    }

    #[test]
    fn json_parse_stringify_and_cycle_rejection() {
        let mut rt = JsRuntime::new();
        let res = rt
            .eval_script(
                r#"
                const parsed = JSON.parse('{"name":"Velo","ver":2,"tags":["rust","fast"],"ok":true}');
                parsed.ver = 3;
                const encoded = JSON.stringify(parsed);

                let cycleCaught = false;
                const cyc = {};
                cyc.self = cyc;
                try {
                    JSON.stringify(cyc);
                } catch (e) {
                    cycleCaught = true;
                }
                `${encoded}|${cycleCaught}`
                "#,
            )
            .expect("eval");
        assert_eq!(
            rt.format_val(res),
            r#"{"name":"Velo","ok":true,"tags":["rust","fast"],"ver":3}|true"#
        );
    }

    #[test]
    fn regexp_literals_test_exec_match_and_replace() {
        let mut rt = JsRuntime::new();
        let res = rt
            .eval_script(
                r#"
                const re = /velo-(\d+)/i;
                const ok = re.test("VELO-2026");
                const caps = re.exec("engine Velo-42 ready");
                const allNums = "a1 b22 c333".match(/\d+/g);
                const replaced = "foo bar foo".replace(/foo/g, "baz");
                `${ok}|${caps[1]}|${allNums.join("-")}|${replaced}`
                "#,
            )
            .expect("eval");
        assert_eq!(rt.format_val(res), "true|42|1-22-333|baz bar baz");
    }

    #[test]
    fn gc_reclaims_cyclic_object_graphs_and_shapes_are_shared() {
        let mut rt = JsRuntime::new();
        // Verify two objects created with the same keys share the exact same Hidden Class ShapeId
        let _ = rt
            .eval_script(
                r"
                var p1 = { x: 1, y: 2 };
                var p2 = { x: 10, y: 20 };
                ",
            )
            .expect("eval points");
        let k1 = rt.vm_mut().heap.strings.intern("p1");
        let k2 = rt.vm_mut().heap.strings.intern("p2");
        let g = rt.vm().global;
        let o1 = rt
            .vm()
            .heap
            .get_own(g, k1)
            .and_then(JsVal::as_obj)
            .expect("p1");
        let o2 = rt
            .vm()
            .heap
            .get_own(g, k2)
            .and_then(JsVal::as_obj)
            .expect("p2");
        assert_eq!(
            rt.vm().heap.get(o1).expect("o1").shape,
            rt.vm().heap.get(o2).expect("o2").shape
        );

        let baseline = rt.collect_garbage().live;
        let _ = rt
            .eval_script(
                r"
                function makeCycles() {
                    for (let i = 0; i < 50; i++) {
                        let a = { id: i };
                        let b = { id: i + 100 };
                        a.peer = b;
                        b.peer = a;
                    }
                }
                makeCycles();
                ",
            )
            .expect("eval cycles");
        let after = rt.collect_garbage();
        assert!(
            after.swept >= 100,
            "expected >= 100 cyclic objects swept, got {}",
            after.swept
        );
        // Live objects return cleanly near baseline (only function `makeCycles` + its prototype remain)
        assert!(after.live <= baseline + 5);
    }

    #[test]
    fn event_loop_enforces_macrotask_microtask_and_raf_ordering() {
        let mut rt = JsRuntime::new();
        let _ = rt
            .eval_script(
                r#"
                const order = [];
                order.push("sync-1");
                setTimeout(() => {
                    order.push("macro-1");
                    queueMicrotask(() => order.push("macro-1-micro"));
                }, 0);
                setTimeout(() => {
                    order.push("macro-2");
                }, 10);
                let ticks = 0;
                const iv = setInterval(() => {
                    ticks += 1;
                    order.push("interval-" + ticks);
                    if (ticks >= 2) {
                        clearInterval(iv);
                    }
                }, 5);
                requestAnimationFrame((ts) => {
                    order.push("raf");
                });
                queueMicrotask(() => order.push("micro-1"));
                Promise.resolve().then(() => order.push("promise-micro"));
                order.push("sync-2");
                "#,
            )
            .expect("eval");

        let _ = rt.run_event_loop_until_idle(20).expect("event loop");
        let joined = rt.eval_script(r#"order.join(",")"#).expect("read order");
        assert_eq!(
            rt.format_val(joined),
            "sync-1,sync-2,micro-1,promise-micro,macro-1,macro-1-micro,interval-1,macro-2,interval-2,raf"
        );
    }

    #[test]
    fn promises_then_catch_finally_all_race_and_async_await() {
        let mut rt = JsRuntime::new();
        let _ = rt
            .eval_script(
                r#"
                const log = [];

                Promise.resolve(10)
                    .then(x => x * 2)
                    .then(x => Promise.resolve(x + 5))
                    .finally(() => log.push("fin-ok"))
                    .then(v => log.push("chain=" + v));

                Promise.reject("boom")
                    .catch(e => "recovered:" + e)
                    .then(v => log.push(v));

                Promise.all([Promise.resolve(1), 2, Promise.resolve(3)])
                    .then(arr => log.push("all=" + arr.join("+")));

                const slow = new Promise(res => setTimeout(() => res("slow"), 50));
                const fast = Promise.resolve("fast");
                Promise.race([slow, fast]).then(v => log.push("race=" + v));

                async function compute(n) {
                    const a = await Promise.resolve(n + 1);
                    let caught = "";
                    try {
                        await Promise.reject("bad");
                    } catch (e) {
                        caught = e;
                    }
                    const b = await new Promise(res => setTimeout(() => res(a * 10), 1));
                    return `${b}:${caught}`;
                }

                compute(4).then(v => log.push("async=" + v));
                "#,
            )
            .expect("eval");

        let _ = rt.run_event_loop_until_idle(20).expect("event loop");
        let out = rt.eval_script(r#"log.join("|")"#).expect("read log");
        let s = rt.format_val(out);
        assert!(s.contains("fin-ok"), "missing finally: {s}");
        assert!(s.contains("chain=25"), "missing chain: {s}");
        assert!(s.contains("recovered:boom"), "missing catch: {s}");
        assert!(s.contains("all=1+2+3"), "missing Promise.all: {s}");
        assert!(s.contains("race=fast"), "missing Promise.race: {s}");
        assert!(s.contains("async=50:bad"), "missing async/await: {s}");
    }

    #[test]
    fn proxy_reflect_and_well_known_symbols_work_end_to_end() {
        let mut rt = JsRuntime::new();
        let res = rt
            .eval_script(
                r#"
                const symA = Symbol("tag");
                const symB = Symbol("tag");
                const globalSym1 = Symbol.for("shared");
                const globalSym2 = Symbol.for("shared");

                const range = {
                    from: 1,
                    to: 3,
                    [Symbol.iterator]() {
                        let cur = this.from;
                        const end = this.to;
                        return {
                            next() {
                                if (cur <= end) {
                                    return { value: cur++, done: false };
                                }
                                return { done: true };
                            }
                        };
                    }
                };
                const rangeSum = [...range].reduce((a, b) => a + b, 0);

                const target = { x: 10, secret: 99 };
                const log = [];
                const p = new Proxy(target, {
                    get(t, prop) {
                        log.push("get:" + prop);
                        return prop === "x" ? Reflect.get(t, prop) * 2 : Reflect.get(t, prop);
                    },
                    set(t, prop, val) {
                        log.push("set:" + prop);
                        return Reflect.set(t, prop, val + 1);
                    },
                    has(t, prop) {
                        if (prop === "secret") return false;
                        return Reflect.has(t, prop);
                    },
                    deleteProperty(t, prop) {
                        log.push("del:" + prop);
                        return Reflect.deleteProperty(t, prop);
                    }
                });
                p.y = 4;
                const vx = p.x;
                const vy = p.y;
                const hasSecret = "secret" in p;
                const hasX = "x" in p;
                delete p.y;

                const fnProxy = new Proxy((a, b) => a + b, {
                    apply(t, thisArg, args) {
                        return Reflect.apply(t, thisArg, args) * 10;
                    }
                });

                `${typeof symA}|${symA === symB}|${globalSym1 === globalSym2}|${rangeSum}|${vx}|${vy}|${hasSecret}|${hasX}|${"y" in target}|${fnProxy(2, 3)}|${log.join(",")}`
                "#,
            )
            .expect("eval");
        assert_eq!(
            rt.format_val(res),
            "symbol|false|true|6|20|5|false|true|false|50|set:y,get:x,get:y,del:y"
        );
    }

    #[test]
    fn es_modules_resolve_default_named_namespace_and_cache_single_eval() {
        let mut rt = JsRuntime::new();
        let mut resolver = MemoryModuleResolver::new();
        resolver.insert(
            "app/counter.js",
            r#"
            globalThis.__counterLoads = (globalThis.__counterLoads || 0) + 1;
            let count = 0;
            export function inc() { count += 1; return count; }
            export const FACTOR = 10;
            export default function label(n) { return "v=" + n; }
            "#,
        );
        resolver.insert(
            "app/helper.js",
            r#"
            import * as C from "./counter.js";
            export function stepScaled() {
                return C.inc() * C.FACTOR;
            }
            "#,
        );
        let main_src = r#"
            import makeLabel, { inc as bump } from "./counter.js";
            import { stepScaled } from "./helper.js";
            const a = bump();
            const b = stepScaled();
            export const summary = makeLabel(a + b) + "|loads=" + globalThis.__counterLoads;
        "#;

        let ns = rt
            .eval_module("app/main.js", main_src, &mut resolver)
            .expect("eval module");
        let k = rt.vm_mut().heap.strings.intern("summary");
        let val = rt.vm().heap.get_own(ns, k).expect("summary export");
        // bump() -> 1; stepScaled() -> inc()(2) * 10 = 20; 1 + 20 = 21; counter evaluated only once!
        assert_eq!(rt.format_val(val), "v=21|loads=1");
    }

    #[test]
    fn webidl_dom_bridge_inheritance_queries_mutations_and_event_bubbling() {
        let parsed = velo_dom::parse_html(
            r#"<!DOCTYPE html>
            <html><body>
              <div id="wrap" class="box">
                <button id="btn" class="primary">Initial</button>
              </div>
            </body></html>"#,
        );
        let mut rt = JsRuntime::new();
        rt.attach_dom(parsed.document);

        let res = rt
            .eval_script(
                r##"
                const wrap = document.getElementById("wrap");
                const btn = document.querySelector("#wrap > button.primary");
                const chainOk = (btn instanceof HTMLElement)
                    && (btn instanceof Element)
                    && (btn instanceof Node)
                    && (btn instanceof EventTarget);

                btn.textContent = "Updated";
                btn.setAttribute("data-state", "ready");
                btn.classList.add("active");
                btn.classList.toggle("primary");
                btn.style.backgroundColor = "#00ff00";

                const span = document.createElement("span");
                span.innerHTML = "<b>hi</b>";
                wrap.appendChild(span);
                const boldCount = document.querySelectorAll("b").length;

                const events = [];
                const onWrap = (e) => events.push("wrap:" + e.target.id + ":" + e.currentTarget.id);
                const onBtn = (e) => events.push("btn:" + e.type);
                wrap.addEventListener("click", onWrap);
                btn.addEventListener("click", onBtn);
                btn.dispatchEvent(new Event("click", { bubbles: true }));

                // Remove listener and verify it no longer fires
                wrap.removeEventListener("click", onWrap);
                btn.dispatchEvent(new Event("click", { bubbles: true }));

                span.remove();
                const afterRemove = document.querySelectorAll("span").length;
                console.log("dom-ok");

                `${chainOk}|${btn.textContent}|${btn.getAttribute("data-state")}|${btn.classList.contains("active")}|${btn.classList.contains("primary")}|${btn.style.backgroundColor}|${boldCount}|${afterRemove}|${events.join(",")}`
                "##,
            )
            .expect("eval dom");

        assert_eq!(
            rt.format_val(res),
            "true|Updated|ready|true|false|#00ff00|1|0|btn:click,wrap:btn:wrap,btn:click"
        );
        assert!(rt.is_dom_dirty());
        assert_eq!(rt.console_output(), &["dom-ok"]);
    }

    #[test]
    fn shadow_dom_slots_slotchange_retargeting_and_composed_path() {
        let parsed = velo_dom::parse_html(
            r#"<!DOCTYPE html><html><body>
                <div id="openHost"><span id="light1" slot="hdr">Title</span></div>
                <div id="closedHost"></div>
            </body></html>"#,
        );
        let mut rt = JsRuntime::new();
        rt.attach_dom(parsed.document);

        let res = rt
            .eval_script(
                r#"
                const openHost = document.getElementById("openHost");
                const sr = openHost.attachShadow({ mode: "open" });
                sr.innerHTML = '<slot name="hdr"></slot><slot></slot><button id="sbtn">Click</button>';

                const closedHost = document.getElementById("closedHost");
                const closedSr = closedHost.attachShadow({ mode: "closed" });
                closedSr.innerHTML = '<button id="cbtn">Secret</button>';

                const hdrSlot = sr.querySelector('slot[name="hdr"]');
                const assignedBefore = hdrSlot.assignedElements().length;

                let slotChanged = 0;
                hdrSlot.addEventListener("slotchange", () => { slotChanged += 1; });
                const extra = document.createElement("span");
                extra.setAttribute("slot", "hdr");
                openHost.appendChild(extra);
                const assignedAfter = hdrSlot.assignedElements().length;

                // Shadow DOM event retargeting & composedPath
                const log = [];
                const sbtn = sr.getElementById("sbtn");
                sbtn.addEventListener("click", (e) => {
                    log.push("inner:" + e.target.id + ":pathHasBtn=" + e.composedPath().includes(sbtn));
                });
                openHost.addEventListener("click", (e) => {
                    log.push("host:" + e.target.id + ":pathHasSr=" + e.composedPath().includes(sr));
                });
                sbtn.dispatchEvent(new Event("click", { bubbles: true, composed: true }));

                // Closed shadow root hides internals from outer composedPath and `.shadowRoot`
                let closedPathHidInternals = false;
                const cbtn = closedSr.getElementById("cbtn");
                closedHost.addEventListener("click", (e) => {
                    closedPathHidInternals = (e.target === closedHost)
                        && !e.composedPath().includes(closedSr)
                        && !e.composedPath().includes(cbtn);
                });
                cbtn.dispatchEvent(new Event("click", { bubbles: true, composed: true }));

                `${openHost.shadowRoot === sr}|${sr.host === openHost}|${closedHost.shadowRoot === null}|${assignedBefore}->${assignedAfter}|slotchg=${slotChanged}|${log.join(";")}|closedHid=${closedPathHidInternals}`
                "#,
            )
            .expect("eval shadow dom");

        assert_eq!(
            rt.format_val(res),
            "true|true|true|1->2|slotchg=1|inner:sbtn:pathHasBtn=true;host:openHost:pathHasSr=true|closedHid=true"
        );
    }

    #[test]
    fn custom_elements_v1_define_upgrade_when_defined_and_ce_reactions() {
        let parsed = velo_dom::parse_html(
            r#"<!DOCTYPE html><html><body><yt-chip id="pre" label="Music"></yt-chip></body></html>"#,
        );
        let mut rt = JsRuntime::new();
        rt.attach_dom(parsed.document);

        let _ = rt
            .eval_script(
                r#"
                const trace = [];
                customElements.whenDefined("yt-chip").then((ctor) => {
                    trace.push("whenDefined:" + (ctor === YtChip));
                });

                class YtChip extends HTMLElement {
                    constructor() {
                        super();
                        trace.push("ctor:" + this.id);
                    }
                    connectedCallback() {
                        trace.push("connected:" + this.id);
                    }
                    disconnectedCallback() {
                        trace.push("disconnected:" + this.id);
                    }
                    attributeChangedCallback(name, oldVal, newVal) {
                        trace.push(`attr:${this.id}:${name}:${oldVal}->${newVal}`);
                    }
                    ping() {
                        return "chip:" + this.getAttribute("label");
                    }
                }
                YtChip.observedAttributes = ["label"];

                customElements.define("yt-chip", YtChip);
                const pre = document.getElementById("pre");
                pre.setAttribute("label", "Gaming");
                const isInst = pre instanceof YtChip;
                const pingRes = pre.ping();
                pre.remove();

                const dyn = document.createElement("yt-chip");
                dyn.id = "dyn";
                document.body.appendChild(dyn);
                dyn.setAttribute("label", "Live");
                const regOk = customElements.get("yt-chip") === YtChip;
                globalThis.__ceResult = `${regOk}|${isInst}|${pingRes}|${trace.join(",")}`;
                "#,
            )
            .expect("eval ce");

        let _ = rt.run_microtasks().expect("microtasks");
        let final_trace = rt
            .eval_script(r#"globalThis.__ceResult + "|after=" + trace[trace.length - 1]"#)
            .expect("read trace");
        assert_eq!(
            rt.format_val(final_trace),
            "true|true|chip:Gaming|ctor:pre,attr:pre:label:null->Music,connected:pre,attr:pre:label:Music->Gaming,disconnected:pre,ctor:,connected:dyn,attr:dyn:label:null->Live|after=whenDefined:true"
        );
    }

    #[test]
    fn mutation_resize_and_intersection_observers_deliver_accurately() {
        let parsed = velo_dom::parse_html(
            r#"<!DOCTYPE html><html><head><style>
                body { margin: 0px; }
                #box { width: 120px; height: 80px; }
                #far { margin-top: 400px; width: 100px; height: 100px; }
            </style></head><body>
                <div id="box" data-mode="a"></div>
                <div id="far"></div>
            </body></html>"#,
        );
        let mut rt = JsRuntime::new();
        rt.attach_dom(parsed.document);

        let _ = rt
            .eval_script(
                r#"
                const mutLog = [];
                const box = document.getElementById("box");
                const far = document.getElementById("far");

                const mo = new MutationObserver((records) => {
                    for (const r of records) {
                        mutLog.push(`${r.type}:${r.attributeName ?? r.addedNodes.length}:${r.oldValue ?? ""}`);
                    }
                });
                mo.observe(box, {
                    childList: true,
                    attributes: true,
                    attributeOldValue: true,
                    attributeFilter: ["data-mode"]
                });
                box.setAttribute("data-mode", "b");
                box.setAttribute("data-ignored", "x");
                box.appendChild(document.createElement("span"));

                const resizeLog = [];
                const ro = new ResizeObserver((entries) => {
                    for (const e of entries) {
                        resizeLog.push(`${e.target.id}:${e.contentRect.width}x${e.contentRect.height}`);
                    }
                });
                ro.observe(box);

                const interLog = [];
                const io = new IntersectionObserver((entries) => {
                    for (const e of entries) {
                        interLog.push(`${e.target.id}:${e.isIntersecting}:${e.intersectionRatio}`);
                    }
                }, { threshold: [0, 0.5, 1] });
                io.observe(box);
                io.observe(far);
                "#,
            )
            .expect("eval observers");

        // Microtask checkpoint delivers batched MutationObserver records
        let _ = rt.run_microtasks().expect("microtasks");
        // Layout pass 1 at scroll_y = 0 (viewport 400x200): #box is inside, #far is off-screen (y=480)
        rt.flush_layout_observers(400.0, 200.0, 0.0, 0.0)
            .expect("flush observers 1");

        // Resize #box and scroll down to y=330 (viewport 330..530) so #far (480..580) is 50% visible!
        let _ = rt
            .eval_script(r#"box.style.width = "200px";"#)
            .expect("resize box");
        rt.flush_layout_observers(400.0, 200.0, 0.0, 330.0)
            .expect("flush observers 2");

        let summary = rt
            .eval_script(
                r#"`mut=${mutLog.join(",")}|ro=${resizeLog.join(",")}|io=${interLog.join(",")}`"#,
            )
            .expect("read observer summary");
        assert_eq!(
            rt.format_val(summary),
            "mut=attributes:data-mode:a,childList:1:|ro=box:120x80,box:200x80|io=box:true:1,far:false:0,box:false:0,far:true:0.5"
        );
    }

    #[test]
    fn forms_range_selection_contenteditable_ime_and_clipboard_events() {
        let parsed = velo_dom::parse_html(
            r#"<!DOCTYPE html><html><body>
                <form id="frm">
                    <input id="inp" name="msg" value="hi">
                    <textarea id="ta" name="notes">draft</textarea>
                    <select id="sel" name="role">
                        <option value="viewer">Viewer</option>
                        <option value="admin">Admin</option>
                    </select>
                </form>
                <div id="composer" contenteditable="true">Hello</div>
            </body></html>"#,
        );
        let mut rt = JsRuntime::new();
        rt.attach_dom(parsed.document);

        let _ = rt
            .eval_script(
                r#"
                const inp = document.getElementById("inp");
                const ta = document.getElementById("ta");
                const sel = document.getElementById("sel");
                inp.value = "hello";
                ta.value = "updated";
                sel.selectedIndex = 1;
                const fd = new FormData(document.getElementById("frm"));
                globalThis.__formSummary = `${fd.get("msg")}|${fd.get("notes")}|${fd.get("role")}|${sel.value}`;

                const composer = document.getElementById("composer");
                const edLog = [];
                composer.addEventListener("beforeinput", (e) => {
                    edLog.push("bi:" + e.inputType + ":" + (e.data ?? ""));
                    if (e.data === "BLOCKED") {
                        e.preventDefault();
                    }
                });
                composer.addEventListener("input", (e) => {
                    edLog.push("in:" + e.inputType + ":" + (e.data ?? "") + ":" + e.isComposing);
                });
                composer.addEventListener("compositionstart", () => edLog.push("cstart"));
                composer.addEventListener("compositionupdate", (e) => edLog.push("cupd:" + e.data));
                composer.addEventListener("compositionend", (e) => edLog.push("cend:" + e.data));
                composer.addEventListener("paste", (e) => {
                    edLog.push("paste:" + e.clipboardData.getData("text/plain"));
                });

                // Place caret at end of "Hello" (offset 5)
                const selObj = window.getSelection();
                selObj.collapse(composer.firstChild, 5);
                "#,
            )
            .expect("setup editing");

        // 1. Insert " World" and delete "d"
        assert!(rt.edit_insert_text(" World").expect("insert"));
        assert!(rt.edit_delete_backward().expect("backspace"));
        // 2. Cancelable `beforeinput` blocks "BLOCKED"
        assert!(!rt.edit_insert_text("BLOCKED").expect("blocked insert"));
        // 3. IME composition sequence ("ni" -> "你")
        assert!(rt.composition_start("").expect("comp start"));
        assert!(rt.composition_update("ni").expect("comp update"));
        assert!(rt.composition_end("你").expect("comp end"));
        // 4. Clipboard paste event
        assert!(rt.dispatch_paste("!").expect("paste"));

        let out = rt
            .eval_script(
                r#"
                const c = document.getElementById("composer");
                const r = document.createRange();
                r.selectNodeContents(c.firstChild);
                `${globalThis.__formSummary}||text=${c.textContent}|range=${r.toString()}|ed=${c.isContentEditable}|log=${edLog.join(",")}`
                "#,
            )
            .expect("read editing result");

        assert_eq!(
            rt.format_val(out),
            "hello|updated|admin|admin||text=Hello Worl你!|range=Hello Worl你!|ed=true|log=bi:insertText: World,in:insertText: World:false,bi:deleteContentBackward:,in:deleteContentBackward::false,bi:insertText:BLOCKED,cstart,cupd:ni,in:insertCompositionText:ni:true,cend:你,in:insertFromComposition:你:false,paste:!,bi:insertFromPaste:!,in:insertFromPaste:!:false"
        );
    }

    #[test]
    fn polymorphic_inline_cache_handles_4_shapes_and_transitions_to_megamorphic() {
        let mut heap = Heap::new();
        let proto = heap.alloc_plain(None);
        let k_x = heap.strings.intern("x");
        let k_a = heap.strings.intern("a");
        let k_b = heap.strings.intern("b");
        let k_c = heap.strings.intern("c");
        let k_d = heap.strings.intern("d");

        // 5 distinct object shapes all containing property `x` at different slot offsets
        let o1 = heap.alloc_plain(Some(proto));
        heap.set_prop_ic(o1, k_x, JsVal::from_i32(10), None);

        let o2 = heap.alloc_plain(Some(proto));
        heap.set_prop_ic(o2, k_a, JsVal::from_i32(0), None);
        heap.set_prop_ic(o2, k_x, JsVal::from_i32(20), None);

        let o3 = heap.alloc_plain(Some(proto));
        heap.set_prop_ic(o3, k_b, JsVal::from_i32(0), None);
        heap.set_prop_ic(o3, k_x, JsVal::from_i32(30), None);

        let o4 = heap.alloc_plain(Some(proto));
        heap.set_prop_ic(o4, k_c, JsVal::from_i32(0), None);
        heap.set_prop_ic(o4, k_x, JsVal::from_i32(40), None);

        let o5 = heap.alloc_plain(Some(proto));
        heap.set_prop_ic(o5, k_d, JsVal::from_i32(0), None);
        heap.set_prop_ic(o5, k_x, JsVal::from_i32(50), None);

        let mut ic = PropCache::default();
        // Warm up 4 polymorphic shapes (4 misses)
        for (obj, expected) in [(o1, 10), (o2, 20), (o3, 30), (o4, 40)] {
            assert_eq!(
                heap.get_prop_ic(obj, k_x, Some(&mut ic)),
                Some(JsVal::from_i32(expected))
            );
        }
        assert_eq!(usize::from(ic.len), PIC_CAPACITY);
        assert!(!ic.megamorphic);
        assert_eq!(ic.misses, 4);
        assert_eq!(ic.hits, 0);

        // Re-access all 4 shapes: 100% PIC hits!
        for _ in 0..5 {
            for (obj, expected) in [(o1, 10), (o2, 20), (o3, 30), (o4, 40)] {
                assert_eq!(
                    heap.get_prop_ic(obj, k_x, Some(&mut ic)),
                    Some(JsVal::from_i32(expected))
                );
            }
        }
        assert_eq!(ic.hits, 20);
        assert_eq!(ic.misses, 4);

        // 5th distinct shape transitions IC cleanly to megamorphic while still returning exact value
        assert_eq!(
            heap.get_prop_ic(o5, k_x, Some(&mut ic)),
            Some(JsVal::from_i32(50))
        );
        assert!(ic.megamorphic);
    }

    #[test]
    fn x86_64_baseline_jit_matches_interpreter_and_deopts_safely() {
        let program = r#"
            function sumLoop(n) {
                let acc = 0;
                let i = 1;
                while (i <= n) {
                    acc = acc + i;
                    i = i + 1;
                }
                return acc;
            }

            function arithMix(a, b) {
                let x = ((a * 3) - b) + (a & 7) + ((b | 2) ^ 5);
                let y = (x << 1) >> 1;
                if (y > 20 && !(a === b)) {
                    return y / 2;
                }
                return -y + (~b);
            }

            function addTwo(a, b) {
                return a + b;
            }

            function withObject(x) {
                let o = { v: x };
                return o.v + 1;
            }

            let results = [];
            // Warm past hot call threshold (16) so JIT compiles & executes hot functions
            for (let k = 0; k < 24; k++) {
                results.push(sumLoop(k));
                results.push(arithMix(k + 5, k + 1));
                results.push(addTwo(k, k * 2));
                results.push(withObject(k));
            }
            // Trigger JIT deopt paths:
            // 1. Signed 32-bit overflow -> IEEE-754 f64
            let overflow = addTwo(2000000000, 2000000000);
            // 2. Non-exact division inside arithMix (odd / 2 -> .5)
            let nonExactDiv = arithMix(11, 2);
            // 3. Type guard deopt (string concat on hot int function)
            let strConcat = addTwo("velo-", "jit");
            // 4. Negative zero deopt (`1 / -0 === -Infinity`)
            let negZero = addTwo(-0, -0);

            `${results.join(",")}|ov=${overflow}|div=${nonExactDiv}|str=${strConcat}|nz=${(1 / negZero) < 0}`
        "#;

        // Run with Interpreter only
        let mut interp = JsRuntime::new();
        interp.set_jit_enabled(false);
        let expected_val = interp.eval_script(program).expect("interpreter eval");
        let expected_str = interp.format_val(expected_val);
        assert_eq!(interp.jit_stats().compilations, 0);
        assert_eq!(interp.jit_stats().executions, 0);

        // Run with Windows x86_64 Baseline JIT enabled
        let mut jitted = JsRuntime::new();
        jitted.set_jit_enabled(false);
        jitted.enable_baseline_jit();
        let actual_val = jitted.eval_script(program).expect("jit eval");
        let actual_str = jitted.format_val(actual_val);

        assert_eq!(actual_str, expected_str);

        #[cfg(all(windows, target_arch = "x86_64"))]
        {
            let stats = jitted.jit_stats();
            assert!(
                stats.compilations >= 3,
                "expected at least 3 JIT compilations, got {stats:?}"
            );
            assert!(
                stats.executions >= 20,
                "expected JIT native executions, got {stats:?}"
            );
            assert!(
                stats.deopts >= 2,
                "expected safe deopts on overflow/div/type mismatch, got {stats:?}"
            );
            assert!(
                stats.unsupported_bails >= 1,
                "expected unsupported opcode bail on withObject, got {stats:?}"
            );
        }
    }
}
