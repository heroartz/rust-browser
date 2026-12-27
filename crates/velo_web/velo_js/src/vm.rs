//! Stack-based bytecode Virtual Machine with Hidden Class Inline Caches,
//! lexical closure upvalues, prototype inheritance, `try`/`catch`/`finally`,
//! and Mark-and-Sweep GC root scanning.

use crate::ast::{BinOp, UnaryOp};
use crate::builtins::{self, compile_js_regex, lookup_string_method};
use crate::bytecode::{Chunk, Op};
use crate::compiler::{CompileError, compile_program};
use crate::dom_bridge::{self, DomBridgeState};
use crate::event_loop::{self, EventLoop};
use crate::heap::{Callable, GcStats, Heap, ObjectPayload, PropCache, TypedArrayKind};
use crate::jit::{
    self, JIT_HOT_CALL_THRESHOLD, JIT_HOT_LOOP_THRESHOLD, JitOutcome, JitStats, JitTierState,
};
use crate::parser::{ParseError, parse_script};
use crate::value::{JsVal, ObjId, StrId, SymbolId, ValKind};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum VmError {
    #[error("parse error: {0}")]
    Parse(#[from] ParseError),
    #[error("compile error: {0}")]
    Compile(#[from] CompileError),
    #[error("uncaught JS exception: {0}")]
    Uncaught(String),
    #[error("thrown JS value")]
    Thrown(JsVal),
    #[error("TypeError: {0}")]
    TypeError(String),
    #[error("ReferenceError: {0}")]
    ReferenceError(String),
    #[error("RangeError: {0}")]
    RangeError(String),
    #[error("SyntaxError: {0}")]
    SyntaxError(String),
    #[error("call stack overflow")]
    StackOverflow,
}

#[derive(Debug, Clone, Copy)]
struct TryHandler {
    catch_ip: Option<u32>,
    finally_ip: Option<u32>,
    stack_depth: usize,
}

struct CallFrame {
    chunk: Rc<Chunk>,
    ip: usize,
    locals: Vec<JsVal>,
    upvalues: Vec<ObjId>,
    this_val: JsVal,
    super_proto: Option<ObjId>,
    is_constructor: bool,
    constructed_this: Option<ObjId>,
    try_stack: Vec<TryHandler>,
    pending_throw: Option<JsVal>,
    async_promise: Option<ObjId>,
    stack_base: usize,
}

impl CallFrame {
    fn collect_roots(&self, roots: &mut Vec<ObjId>) {
        for &v in &self.locals {
            if let Some(o) = v.as_obj() {
                roots.push(o);
            }
        }
        for &u in &self.upvalues {
            roots.push(u);
        }
        if let Some(o) = self.this_val.as_obj() {
            roots.push(o);
        }
        if let Some(o) = self.super_proto {
            roots.push(o);
        }
        if let Some(o) = self.constructed_this {
            roots.push(o);
        }
        if let Some(o) = self.pending_throw.and_then(JsVal::as_obj) {
            roots.push(o);
        }
        if let Some(o) = self.async_promise {
            roots.push(o);
        }
    }
}

/// Self-contained ECMAScript execution realm.
pub struct Vm {
    pub heap: Heap,
    pub global: ObjId,
    pub object_proto: ObjId,
    pub array_proto: ObjId,
    pub function_proto: ObjId,
    pub map_proto: ObjId,
    pub set_proto: ObjId,
    pub weakmap_proto: ObjId,
    pub weakset_proto: ObjId,
    pub arraybuffer_proto: ObjId,
    pub typedarray_proto: ObjId,
    pub regexp_proto: ObjId,
    pub promise_proto: ObjId,
    pub event_target_proto: ObjId,
    pub node_proto: ObjId,
    pub element_proto: ObjId,
    pub html_element_proto: ObjId,
    pub document_proto: ObjId,
    pub shadow_root_proto: ObjId,
    pub classlist_proto: ObjId,
    pub event_proto: ObjId,
    pub mutation_observer_proto: ObjId,
    pub resize_observer_proto: ObjId,
    pub intersection_observer_proto: ObjId,
    pub formdata_proto: ObjId,
    pub range_proto: ObjId,
    pub selection_proto: ObjId,
    pub datatransfer_proto: ObjId,
    pub sym_iterator: SymbolId,
    pub sym_to_string_tag: SymbolId,
    pub sym_has_instance: SymbolId,
    pub symbol_registry: HashMap<String, SymbolId>,
    pub event_loop: EventLoop,
    pub module_cache: HashMap<String, ObjId>,
    pub dom: Option<DomBridgeState>,
    pub console_output: Vec<String>,
    pub host_root_hooks: Vec<HostRootHook>,
    pub host_dom_get_hooks: Vec<HostDomGetHook>,
    pub host_dom_set_hooks: Vec<HostDomSetHook>,
    pub jit_enabled: bool,
    pub jit_stats: JitStats,
    stack: Vec<JsVal>,
    frames: Vec<CallFrame>,
}

/// Callback invoked during GC marking so host crates can keep rooted heap objects alive.
pub type HostRootHook = Rc<dyn Fn(&mut Vec<ObjId>)>;
/// Callback allowing host Web API crates (e.g. `<video>`/`<audio>`) to extend DOM node getters.
pub type HostDomGetHook =
    Rc<dyn Fn(&mut Vm, velo_dom::NodeId, &str) -> Option<Result<JsVal, VmError>>>;
/// Callback allowing host Web API crates to intercept DOM node property setters.
pub type HostDomSetHook =
    Rc<dyn Fn(&mut Vm, velo_dom::NodeId, &str, JsVal) -> Option<Result<(), VmError>>>;

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

impl Vm {
    #[must_use]
    pub fn new() -> Self {
        let mut heap = Heap::new();
        let object_proto = heap.alloc_plain(None);
        let array_proto = heap.alloc_plain(Some(object_proto));
        let function_proto = heap.alloc_plain(Some(object_proto));
        let map_proto = heap.alloc_plain(Some(object_proto));
        let set_proto = heap.alloc_plain(Some(object_proto));
        let weakmap_proto = heap.alloc_plain(Some(object_proto));
        let weakset_proto = heap.alloc_plain(Some(object_proto));
        let arraybuffer_proto = heap.alloc_plain(Some(object_proto));
        let typedarray_proto = heap.alloc_plain(Some(object_proto));
        let regexp_proto = heap.alloc_plain(Some(object_proto));
        let promise_proto = heap.alloc_plain(Some(object_proto));
        let event_target_proto = heap.alloc_plain(Some(object_proto));
        let node_proto = heap.alloc_plain(Some(event_target_proto));
        let element_proto = heap.alloc_plain(Some(node_proto));
        let html_element_proto = heap.alloc_plain(Some(element_proto));
        let document_proto = heap.alloc_plain(Some(node_proto));
        let shadow_root_proto = heap.alloc_plain(Some(node_proto));
        let classlist_proto = heap.alloc_plain(Some(object_proto));
        let event_proto = heap.alloc_plain(Some(object_proto));
        let mutation_observer_proto = heap.alloc_plain(Some(object_proto));
        let resize_observer_proto = heap.alloc_plain(Some(object_proto));
        let intersection_observer_proto = heap.alloc_plain(Some(object_proto));
        let formdata_proto = heap.alloc_plain(Some(object_proto));
        let range_proto = heap.alloc_plain(Some(object_proto));
        let selection_proto = heap.alloc_plain(Some(object_proto));
        let datatransfer_proto = heap.alloc_plain(Some(object_proto));
        let global = heap.alloc_plain(Some(object_proto));

        let sym_iterator = heap.alloc_symbol(Some(String::from("Symbol.iterator")));
        let sym_to_string_tag = heap.alloc_symbol(Some(String::from("Symbol.toStringTag")));
        let sym_has_instance = heap.alloc_symbol(Some(String::from("Symbol.hasInstance")));

        let mut vm = Self {
            heap,
            global,
            object_proto,
            array_proto,
            function_proto,
            map_proto,
            set_proto,
            weakmap_proto,
            weakset_proto,
            arraybuffer_proto,
            typedarray_proto,
            regexp_proto,
            promise_proto,
            event_target_proto,
            node_proto,
            element_proto,
            html_element_proto,
            document_proto,
            shadow_root_proto,
            classlist_proto,
            event_proto,
            mutation_observer_proto,
            resize_observer_proto,
            intersection_observer_proto,
            formdata_proto,
            range_proto,
            selection_proto,
            datatransfer_proto,
            sym_iterator,
            sym_to_string_tag,
            sym_has_instance,
            symbol_registry: HashMap::new(),
            event_loop: EventLoop::new(),
            module_cache: HashMap::new(),
            dom: None,
            console_output: Vec::new(),
            host_root_hooks: Vec::new(),
            host_dom_get_hooks: Vec::new(),
            host_dom_set_hooks: Vec::new(),
            jit_enabled: true,
            jit_stats: JitStats::default(),
            stack: Vec::with_capacity(256),
            frames: Vec::with_capacity(32),
        };
        builtins::install_builtins(&mut vm);
        vm
    }

    /// Parses, compiles, and executes a JavaScript script in this realm.
    pub fn eval(&mut self, source: &str) -> Result<JsVal, VmError> {
        let stmts = parse_script(source)?;
        let chunk = compile_program(&stmts, &mut self.heap.strings)?;
        chunk.profile.borrow_mut().ensure_ic_slots(chunk.ic_count);
        let frame = CallFrame {
            locals: vec![JsVal::UNDEFINED; usize::from(chunk.local_count)],
            upvalues: Vec::new(),
            this_val: JsVal::from_obj(self.global),
            super_proto: None,
            is_constructor: false,
            constructed_this: None,
            try_stack: Vec::new(),
            pending_throw: None,
            async_promise: None,
            stack_base: self.stack.len(),
            chunk,
            ip: 0,
        };
        let base_frames = self.frames.len();
        self.frames.push(frame);
        match self.execute_until(base_frames) {
            Ok(v) => Ok(v),
            Err(VmError::Thrown(val)) => Err(VmError::Uncaught(self.to_string(val))),
            Err(other) => Err(other),
        }
    }

    /// Drains all queued microtasks (HTML5 Microtask Checkpoint).
    pub fn run_microtasks(&mut self) -> Result<usize, VmError> {
        let mut ran = 0_usize;
        while let Some(job) = self.event_loop.microtasks.pop_front() {
            ran += 1;
            match self.call_value(job.callback, JsVal::UNDEFINED, &job.args) {
                Ok(_) => {}
                Err(VmError::Thrown(v)) => return Err(VmError::Uncaught(self.to_string(v))),
                Err(other) => return Err(other),
            }
        }
        Ok(ran)
    }

    /// Executes the next earliest due Macrotask (`setTimeout`/`setInterval`), followed immediately
    /// by a full Microtask Checkpoint.
    pub fn run_next_macrotask(&mut self) -> Result<bool, VmError> {
        self.event_loop.macrotasks.retain(|t| !t.cancelled);
        let next_idx = self
            .event_loop
            .macrotasks
            .iter()
            .enumerate()
            .min_by_key(|(_, t)| t.due_ms)
            .map(|(i, _)| i);
        let Some(idx) = next_idx else {
            return Ok(false);
        };
        let task = self.event_loop.macrotasks.remove(idx);
        self.event_loop.now_ms = self.event_loop.now_ms.max(task.due_ms);

        if let Some(interval) = task.interval_ms {
            self.event_loop.macrotasks.push(event_loop::Macrotask {
                id: task.id,
                due_ms: self.event_loop.now_ms.saturating_add(interval),
                interval_ms: Some(interval),
                callback: task.callback,
                args: task.args.clone(),
                cancelled: false,
            });
        }

        match self.call_value(task.callback, JsVal::UNDEFINED, &task.args) {
            Ok(_) => {}
            Err(VmError::Thrown(v)) => return Err(VmError::Uncaught(self.to_string(v))),
            Err(other) => return Err(other),
        }
        let _ = self.run_microtasks()?;
        Ok(true)
    }

    /// Runs one animation frame (`requestAnimationFrame` snapshot) followed by Microtask Checkpoints.
    pub fn run_raf_frame(&mut self) -> Result<usize, VmError> {
        let batch: Vec<_> = self
            .event_loop
            .raf_queue
            .drain(..)
            .filter(|r| !r.cancelled)
            .collect();
        if batch.is_empty() {
            return Ok(0);
        }
        self.event_loop.now_ms = self.event_loop.now_ms.saturating_add(16);
        let ts = JsVal::from_f64(self.event_loop.now_ms as f64);
        let mut ran = 0_usize;
        for entry in batch {
            ran += 1;
            match self.call_value(entry.callback, JsVal::UNDEFINED, &[ts]) {
                Ok(_) => {}
                Err(VmError::Thrown(v)) => return Err(VmError::Uncaught(self.to_string(v))),
                Err(other) => return Err(other),
            }
            let _ = self.run_microtasks()?;
        }
        Ok(ran)
    }

    /// Drives the HTML5 Event Loop until idle (or `max_turns` macrotasks/frames reached):
    /// initial Microtask Checkpoint -> Macrotasks (each with Microtask Checkpoint) -> rAF frames.
    pub fn run_event_loop_until_idle(&mut self, max_turns: usize) -> Result<usize, VmError> {
        let _ = self.run_microtasks()?;
        let mut turns = 0_usize;
        while turns < max_turns {
            if self.run_next_macrotask()? {
                turns += 1;
                continue;
            }
            if self.run_raf_frame()? > 0 {
                turns += 1;
                continue;
            }
            break;
        }
        Ok(turns)
    }

    /// Triggers a full Mark-and-Sweep GC cycle from all live VM roots.
    pub fn collect_garbage(&mut self) -> GcStats {
        let mut roots = vec![
            self.global,
            self.object_proto,
            self.array_proto,
            self.function_proto,
            self.map_proto,
            self.set_proto,
            self.weakmap_proto,
            self.weakset_proto,
            self.arraybuffer_proto,
            self.typedarray_proto,
            self.regexp_proto,
            self.promise_proto,
            self.event_target_proto,
            self.node_proto,
            self.element_proto,
            self.html_element_proto,
            self.document_proto,
            self.shadow_root_proto,
            self.classlist_proto,
            self.event_proto,
            self.mutation_observer_proto,
            self.resize_observer_proto,
            self.intersection_observer_proto,
            self.formdata_proto,
            self.range_proto,
            self.selection_proto,
            self.datatransfer_proto,
        ];
        for &v in &self.stack {
            if let Some(o) = v.as_obj() {
                roots.push(o);
            }
        }
        for f in &self.frames {
            f.collect_roots(&mut roots);
        }
        self.event_loop.collect_roots(&mut roots);
        roots.extend(self.module_cache.values().copied());
        if let Some(dom) = &self.dom {
            dom.collect_roots(&mut roots);
        }
        for hook in &self.host_root_hooks {
            hook(&mut roots);
        }
        self.heap.collect_garbage(&roots)
    }

    /// Converts any `JsVal` to a Rust `String` per ECMAScript `ToString` rules.
    #[must_use]
    pub fn to_string(&self, val: JsVal) -> String {
        match val.kind() {
            ValKind::Undefined => String::from("undefined"),
            ValKind::Null => String::from("null"),
            ValKind::Bool(true) => String::from("true"),
            ValKind::Bool(false) => String::from("false"),
            ValKind::Int(i) => i.to_string(),
            ValKind::Float(f) => {
                if f.is_nan() {
                    String::from("NaN")
                } else if f.is_infinite() {
                    if f.is_sign_positive() {
                        String::from("Infinity")
                    } else {
                        String::from("-Infinity")
                    }
                } else if f == 0.0 {
                    String::from("0")
                } else {
                    format!("{f}")
                }
            }
            ValKind::Str(sid) => self.heap.strings.get(sid).to_owned(),
            ValKind::Sym(sym_id) => match self.heap.symbol_desc(sym_id) {
                Some(desc) => format!("Symbol({desc})"),
                None => String::from("Symbol()"),
            },
            ValKind::Obj(oid) => match self.heap.get(oid).map(|o| &o.payload) {
                Some(ObjectPayload::Array(elems)) => elems
                    .iter()
                    .map(|&e| {
                        if e.is_nullish() {
                            String::new()
                        } else {
                            self.to_string(e)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(","),
                Some(ObjectPayload::RegExp { pattern, flags, .. }) => format!("/{pattern}/{flags}"),
                Some(ObjectPayload::Function(_)) => String::from("[Function]"),
                _ => {
                    if let Some(msg_id) = self.heap.strings.find("message")
                        && let Some(msg_val) = self.heap.get_own(oid, msg_id)
                    {
                        let name = self
                            .heap
                            .strings
                            .find("name")
                            .and_then(|nid| self.heap.get_own(oid, nid))
                            .map_or_else(|| String::from("Error"), |v| self.to_string(v));
                        return format!("{name}: {}", self.to_string(msg_val));
                    }
                    String::from("[object Object]")
                }
            },
        }
    }

    #[must_use]
    pub fn is_truthy(&self, val: JsVal) -> bool {
        match val.kind() {
            ValKind::Undefined | ValKind::Null => false,
            ValKind::Bool(b) => b,
            ValKind::Int(i) => i != 0,
            ValKind::Float(f) => f != 0.0 && !f.is_nan(),
            ValKind::Str(sid) => !self.heap.strings.get(sid).is_empty(),
            ValKind::Sym(_) | ValKind::Obj(_) => true,
        }
    }

    #[must_use]
    pub fn to_number(&self, val: JsVal) -> f64 {
        match val.kind() {
            ValKind::Undefined | ValKind::Sym(_) | ValKind::Obj(_) => f64::NAN,
            ValKind::Null | ValKind::Bool(false) => 0.0,
            ValKind::Bool(true) => 1.0,
            ValKind::Int(i) => f64::from(i),
            ValKind::Float(f) => f,
            ValKind::Str(sid) => {
                let s = self.heap.strings.get(sid).trim();
                if s.is_empty() {
                    0.0
                } else {
                    s.parse::<f64>().unwrap_or(f64::NAN)
                }
            }
        }
    }

    #[must_use]
    pub fn strict_eq(&self, a: JsVal, b: JsVal) -> bool {
        match (a.kind(), b.kind()) {
            (ValKind::Undefined, ValKind::Undefined) | (ValKind::Null, ValKind::Null) => true,
            (ValKind::Bool(x), ValKind::Bool(y)) => x == y,
            (ValKind::Str(x), ValKind::Str(y)) => x == y,
            (ValKind::Sym(x), ValKind::Sym(y)) => x == y,
            (ValKind::Obj(x), ValKind::Obj(y)) => x == y,
            (ValKind::Int(x), ValKind::Int(y)) => x == y,
            (ValKind::Int(_) | ValKind::Float(_), ValKind::Int(_) | ValKind::Float(_)) => {
                let na = a.as_number().unwrap_or(f64::NAN);
                let nb = b.as_number().unwrap_or(f64::NAN);
                na == nb
            }
            _ => false,
        }
    }

    #[must_use]
    pub fn abstract_eq(&self, a: JsVal, b: JsVal) -> bool {
        if a.is_nullish() && b.is_nullish() {
            return true;
        }
        match (a.kind(), b.kind()) {
            (ValKind::Str(_), ValKind::Int(_) | ValKind::Float(_))
            | (ValKind::Int(_) | ValKind::Float(_), ValKind::Str(_))
            | (ValKind::Bool(_), _)
            | (_, ValKind::Bool(_)) => self.to_number(a) == self.to_number(b),
            _ => self.strict_eq(a, b),
        }
    }

    /// Converts a property key (`Str`, `Sym`, or coercible value) into an interned `StrId`.
    pub fn to_property_key(&mut self, val: JsVal) -> StrId {
        if let Some(sym) = val.as_sym() {
            let encoded = format!("\u{0000}sym:{}", sym.0);
            return self.heap.strings.intern(&encoded);
        }
        let s = self.to_string(val);
        self.heap.strings.intern(&s)
    }

    fn key_to_js_val(&self, key: StrId) -> JsVal {
        let s = self.heap.strings.get(key);
        if let Some(raw_id) = s.strip_prefix("\u{0000}sym:")
            && let Ok(num) = raw_id.parse::<u32>()
        {
            return JsVal::from_sym(SymbolId(num));
        }
        JsVal::from_str(key)
    }

    /// Invokes a JS closure, native function, host closure, or `Proxy` with `apply` trap.
    pub fn call_value(
        &mut self,
        callee: JsVal,
        this_val: JsVal,
        args: &[JsVal],
    ) -> Result<JsVal, VmError> {
        let Some(oid) = callee.as_obj() else {
            return Err(VmError::TypeError(format!(
                "{} is not a function",
                self.to_string(callee)
            )));
        };

        // Proxy `apply` trap
        if let Some(ObjectPayload::Proxy { target, handler }) =
            self.heap.get(oid).map(|o| &o.payload)
        {
            let (target, handler) = (*target, *handler);
            let apply_key = self.heap.strings.intern("apply");
            if let Some(trap) = self.heap.get_prop_ic(handler, apply_key, None)
                && !trap.is_nullish()
            {
                let args_arr = self.heap.alloc_array(Some(self.array_proto), args.to_vec());
                return self.call_value(
                    trap,
                    JsVal::from_obj(handler),
                    &[JsVal::from_obj(target), this_val, JsVal::from_obj(args_arr)],
                );
            }
            return self.call_value(JsVal::from_obj(target), this_val, args);
        }

        let callable = match self.heap.get(oid).map(|o| &o.payload) {
            Some(ObjectPayload::Function(c)) => c.clone(),
            _ => {
                return Err(VmError::TypeError(format!(
                    "{} is not a function",
                    self.to_string(callee)
                )));
            }
        };

        match callable {
            Callable::Native { func, .. } => func(self, this_val, args),
            Callable::HostClosure { func, .. } => func(self, this_val, args),
            Callable::Closure {
                chunk,
                upvalues,
                super_proto,
                is_arrow,
                bound_this,
            } => {
                let effective_this = if is_arrow {
                    bound_this.unwrap_or(JsVal::UNDEFINED)
                } else {
                    this_val
                };
                self.invoke_closure(
                    chunk,
                    upvalues,
                    super_proto,
                    effective_this,
                    args,
                    false,
                    None,
                )
            }
        }
    }

    pub(crate) fn invoke_chunk(
        &mut self,
        chunk: Rc<Chunk>,
        upvalues: Vec<ObjId>,
        super_proto: Option<ObjId>,
        this_val: JsVal,
        args: &[JsVal],
    ) -> Result<JsVal, VmError> {
        self.invoke_closure(chunk, upvalues, super_proto, this_val, args, false, None)
    }

    /// Constructs a new object via `new Ctor(...args)`.
    pub fn construct_value(&mut self, callee: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
        let Some(ctor_id) = callee.as_obj() else {
            return Err(VmError::TypeError(String::from(
                "target is not a constructor",
            )));
        };
        let proto_key = self.heap.strings.intern("prototype");
        let inst_proto = self
            .heap
            .get_own(ctor_id, proto_key)
            .and_then(JsVal::as_obj)
            .or(Some(self.object_proto));

        let callable = match self.heap.get(ctor_id).map(|o| &o.payload) {
            Some(ObjectPayload::Function(c)) => c.clone(),
            _ => {
                return Err(VmError::TypeError(String::from(
                    "target is not a constructor",
                )));
            }
        };

        match callable {
            Callable::Native { func, .. } => {
                let instance = self.heap.alloc_plain(inst_proto);
                let res = func(self, JsVal::from_obj(instance), args)?;
                if res.as_obj().is_some() {
                    Ok(res)
                } else {
                    Ok(JsVal::from_obj(instance))
                }
            }
            Callable::HostClosure { func, .. } => {
                let instance = self.heap.alloc_plain(inst_proto);
                let res = func(self, JsVal::from_obj(instance), args)?;
                if res.as_obj().is_some() {
                    Ok(res)
                } else {
                    Ok(JsVal::from_obj(instance))
                }
            }
            Callable::Closure {
                chunk,
                upvalues,
                super_proto,
                ..
            } => {
                let instance = self.heap.alloc_plain(inst_proto);
                let res = self.invoke_closure(
                    chunk,
                    upvalues,
                    super_proto,
                    JsVal::from_obj(instance),
                    args,
                    true,
                    Some(instance),
                )?;
                if res.as_obj().is_some() {
                    Ok(res)
                } else {
                    Ok(JsVal::from_obj(instance))
                }
            }
        }
    }

    fn invoke_closure(
        &mut self,
        chunk: Rc<Chunk>,
        upvalues: Vec<ObjId>,
        super_proto: Option<ObjId>,
        this_val: JsVal,
        args: &[JsVal],
        is_constructor: bool,
        constructed_this: Option<ObjId>,
    ) -> Result<JsVal, VmError> {
        if self.frames.len() >= 128 {
            return Err(VmError::StackOverflow);
        }

        // Hot-function profiling & Windows x86_64 Baseline JIT tier-up
        let mut compiled_jit = None;
        {
            let mut prof = chunk.profile.borrow_mut();
            prof.ensure_ic_slots(chunk.ic_count);
            prof.call_count = prof.call_count.saturating_add(1);
            if self.jit_enabled && !is_constructor && !chunk.is_async && upvalues.is_empty() {
                match &prof.jit {
                    JitTierState::Compiled(code) => {
                        compiled_jit = Some(Rc::clone(code));
                    }
                    JitTierState::Interpreted
                        if prof.call_count >= JIT_HOT_CALL_THRESHOLD
                            || prof.loop_backedges >= JIT_HOT_LOOP_THRESHOLD =>
                    {
                        if let Some(code) = jit::compile_chunk(&chunk) {
                            let rc = Rc::new(code);
                            prof.jit = JitTierState::Compiled(Rc::clone(&rc));
                            self.jit_stats.compilations += 1;
                            compiled_jit = Some(rc);
                        } else {
                            prof.jit = JitTierState::Unsupported;
                            self.jit_stats.unsupported_bails += 1;
                        }
                    }
                    JitTierState::Interpreted | JitTierState::Unsupported => {}
                }
            }
        }

        if let Some(jit_fn) = compiled_jit {
            let mut raw_locals = vec![JsVal::UNDEFINED.raw_bits(); usize::from(chunk.local_count)];
            let fixed_params = usize::from(chunk.param_count);
            for (i, slot) in raw_locals.iter_mut().take(fixed_params).enumerate() {
                if let Some(&arg) = args.get(i) {
                    *slot = arg.raw_bits();
                }
            }
            match jit_fn.execute(&mut raw_locals) {
                JitOutcome::Ok(val) => {
                    self.jit_stats.executions += 1;
                    return Ok(val);
                }
                JitOutcome::Deopt => {
                    self.jit_stats.deopts += 1;
                    // Fall through safely to bytecode interpreter (pure JIT has zero side effects)
                }
            }
        }

        let mut locals = vec![JsVal::UNDEFINED; usize::from(chunk.local_count)];
        let fixed_params = usize::from(chunk.param_count);
        for (i, slot) in locals.iter_mut().take(fixed_params).enumerate() {
            if let Some(&arg) = args.get(i) {
                *slot = arg;
            }
        }
        if chunk.has_rest_param && fixed_params < locals.len() {
            let rest_elems = if args.len() > fixed_params {
                args[fixed_params..].to_vec()
            } else {
                Vec::new()
            };
            let rest_arr = self.heap.alloc_array(Some(self.array_proto), rest_elems);
            locals[fixed_params] = JsVal::from_obj(rest_arr);
        }

        let async_promise = chunk
            .is_async
            .then(|| event_loop::new_pending_promise(self));
        let base_frames = self.frames.len();
        let stack_base = self.stack.len();
        self.frames.push(CallFrame {
            locals,
            upvalues,
            this_val,
            super_proto,
            is_constructor,
            constructed_this,
            try_stack: Vec::new(),
            pending_throw: None,
            async_promise,
            stack_base,
            chunk,
            ip: 0,
        });
        match self.execute_until(base_frames) {
            Ok(v) => Ok(v),
            Err(err) => {
                if let Some(pid) = async_promise {
                    let reason = match err {
                        VmError::Thrown(tv) => tv,
                        other => self.vm_error_to_js_val(&other),
                    };
                    event_loop::reject_promise(self, pid, reason);
                    return Ok(JsVal::from_obj(pid));
                }
                Err(err)
            }
        }
    }

    fn resume_async_frame(
        &mut self,
        mut frame: CallFrame,
        saved_stack: Vec<JsVal>,
        is_fulfilled: bool,
        settled_val: JsVal,
    ) -> Result<JsVal, VmError> {
        let result_promise = frame.async_promise;
        let base_frames = self.frames.len();
        let new_base = self.stack.len();
        let delta = new_base as isize - frame.stack_base as isize;
        for h in &mut frame.try_stack {
            h.stack_depth = (h.stack_depth as isize + delta).max(0) as usize;
        }
        frame.stack_base = new_base;
        self.stack.extend(saved_stack);
        self.frames.push(frame);

        if is_fulfilled {
            self.stack.push(settled_val);
        } else if !self.unwind_exception(settled_val, base_frames) {
            if let Some(pid) = result_promise {
                event_loop::reject_promise(self, pid, settled_val);
            }
            return Ok(JsVal::UNDEFINED);
        }

        match self.execute_until(base_frames) {
            Ok(_) => Ok(JsVal::UNDEFINED),
            Err(err) => {
                if let Some(pid) = result_promise {
                    let reason = match err {
                        VmError::Thrown(tv) => tv,
                        other => self.vm_error_to_js_val(&other),
                    };
                    event_loop::reject_promise(self, pid, reason);
                    return Ok(JsVal::UNDEFINED);
                }
                Err(err)
            }
        }
    }

    pub fn get_property(
        &mut self,
        target: JsVal,
        key: StrId,
        ic: Option<&mut PropCache>,
    ) -> Result<JsVal, VmError> {
        if target.is_nullish() {
            let k = self.heap.strings.get(key).to_owned();
            return Err(VmError::TypeError(format!(
                "cannot read property `{k}` of {}",
                self.to_string(target)
            )));
        }
        if let Some(sid) = target.as_str() {
            let prop_name = self.heap.strings.get(key).to_owned();
            if prop_name == "length" {
                let len = self.heap.strings.get(sid).chars().count() as i32;
                return Ok(JsVal::from_i32(len));
            }
            if let Some(method_fn) = lookup_string_method(&prop_name) {
                let fn_obj = self.heap.alloc(
                    Some(self.function_proto),
                    ObjectPayload::Function(Callable::Native {
                        name: "string_method",
                        func: method_fn,
                    }),
                );
                return Ok(JsVal::from_obj(fn_obj));
            }
            return Ok(JsVal::UNDEFINED);
        }
        let Some(oid) = target.as_obj() else {
            return Ok(JsVal::UNDEFINED);
        };

        // Proxy `get` trap
        if let Some(ObjectPayload::Proxy {
            target: inner,
            handler,
        }) = self.heap.get(oid).map(|o| &o.payload)
        {
            let (inner, handler) = (*inner, *handler);
            let get_k = self.heap.strings.intern("get");
            if let Some(trap) = self.heap.get_prop_ic(handler, get_k, None)
                && !trap.is_nullish()
            {
                let key_val = self.key_to_js_val(key);
                return self.call_value(
                    trap,
                    JsVal::from_obj(handler),
                    &[JsVal::from_obj(inner), key_val, target],
                );
            }
            return self.get_property(JsVal::from_obj(inner), key, None);
        }

        // Live WebIDL DOM property getters
        if let Some(res) = dom_bridge::get_dom_property(self, oid, key) {
            return res;
        }
        if !self.host_dom_get_hooks.is_empty()
            && let Some(ObjectPayload::DomNode(nid)) = self.heap.get(oid).map(|o| &o.payload)
        {
            let nid = *nid;
            let prop_name = self.heap.strings.get(key).to_owned();
            let hooks = self.host_dom_get_hooks.clone();
            for hook in hooks {
                if let Some(res) = hook(self, nid, &prop_name) {
                    return res;
                }
            }
        }

        let prop_name = self.heap.strings.get(key).to_owned();
        if let Some(obj) = self.heap.get(oid) {
            match &obj.payload {
                ObjectPayload::Array(elems) if prop_name == "length" => {
                    return Ok(JsVal::from_i32(elems.len() as i32));
                }
                ObjectPayload::Map(entries) if prop_name == "size" => {
                    return Ok(JsVal::from_i32(entries.len() as i32));
                }
                ObjectPayload::Set(entries) if prop_name == "size" => {
                    return Ok(JsVal::from_i32(entries.len() as i32));
                }
                ObjectPayload::ArrayBuffer(buf) if prop_name == "byteLength" => {
                    return Ok(JsVal::from_i32(buf.len() as i32));
                }
                ObjectPayload::SharedArrayBuffer(buf) if prop_name == "byteLength" => {
                    return Ok(JsVal::from_i32(buf.borrow().len() as i32));
                }
                ObjectPayload::TypedArray {
                    kind,
                    buffer,
                    byte_offset,
                    length,
                } => match prop_name.as_str() {
                    "length" => return Ok(JsVal::from_i32(*length as i32)),
                    "byteLength" => {
                        return Ok(JsVal::from_i32((*length * kind.element_bytes()) as i32));
                    }
                    "byteOffset" => return Ok(JsVal::from_i32(*byte_offset as i32)),
                    "buffer" => return Ok(JsVal::from_obj(*buffer)),
                    _ => {}
                },
                ObjectPayload::RegExp { pattern, flags, .. } => match prop_name.as_str() {
                    "source" => {
                        let sid = self.heap.strings.intern(&pattern.clone());
                        return Ok(JsVal::from_str(sid));
                    }
                    "flags" => {
                        let sid = self.heap.strings.intern(&flags.clone());
                        return Ok(JsVal::from_str(sid));
                    }
                    _ => {}
                },
                _ => {}
            }
        }

        Ok(self
            .heap
            .get_prop_ic(oid, key, ic)
            .unwrap_or(JsVal::UNDEFINED))
    }

    pub fn set_property(
        &mut self,
        target: JsVal,
        key: StrId,
        val: JsVal,
        ic: Option<&mut PropCache>,
    ) -> Result<(), VmError> {
        let Some(oid) = target.as_obj() else {
            return Err(VmError::TypeError(String::from(
                "cannot set property on non-object",
            )));
        };

        // Proxy `set` trap
        if let Some(ObjectPayload::Proxy {
            target: inner,
            handler,
        }) = self.heap.get(oid).map(|o| &o.payload)
        {
            let (inner, handler) = (*inner, *handler);
            let set_k = self.heap.strings.intern("set");
            if let Some(trap) = self.heap.get_prop_ic(handler, set_k, None)
                && !trap.is_nullish()
            {
                let key_val = self.key_to_js_val(key);
                let _ = self.call_value(
                    trap,
                    JsVal::from_obj(handler),
                    &[JsVal::from_obj(inner), key_val, val, target],
                )?;
                return Ok(());
            }
            return self.set_property(JsVal::from_obj(inner), key, val, None);
        }

        // Live WebIDL DOM property setters
        if let Some(res) = dom_bridge::set_dom_property(self, oid, key, val) {
            return res;
        }
        if !self.host_dom_set_hooks.is_empty()
            && let Some(ObjectPayload::DomNode(nid)) = self.heap.get(oid).map(|o| &o.payload)
        {
            let nid = *nid;
            let prop_name = self.heap.strings.get(key).to_owned();
            let hooks = self.host_dom_set_hooks.clone();
            for hook in hooks {
                if let Some(res) = hook(self, nid, &prop_name, val) {
                    return res;
                }
            }
        }

        self.heap.set_prop_ic(oid, key, val, ic);
        Ok(())
    }

    pub fn has_property(&mut self, target: JsVal, key_val: JsVal) -> Result<bool, VmError> {
        let Some(oid) = target.as_obj() else {
            return Err(VmError::TypeError(String::from(
                "right-hand side of `in` must be an object",
            )));
        };
        if let Some(ObjectPayload::Proxy {
            target: inner,
            handler,
        }) = self.heap.get(oid).map(|o| &o.payload)
        {
            let (inner, handler) = (*inner, *handler);
            let has_k = self.heap.strings.intern("has");
            if let Some(trap) = self.heap.get_prop_ic(handler, has_k, None)
                && !trap.is_nullish()
            {
                let res = self.call_value(
                    trap,
                    JsVal::from_obj(handler),
                    &[JsVal::from_obj(inner), key_val],
                )?;
                return Ok(self.is_truthy(res));
            }
            return self.has_property(JsVal::from_obj(inner), key_val);
        }
        let kid = self.to_property_key(key_val);
        Ok(self.heap.get_prop_ic(oid, kid, None).is_some())
    }

    pub fn delete_property(&mut self, target: JsVal, key: StrId) -> Result<bool, VmError> {
        let Some(oid) = target.as_obj() else {
            return Ok(true);
        };
        if let Some(ObjectPayload::Proxy {
            target: inner,
            handler,
        }) = self.heap.get(oid).map(|o| &o.payload)
        {
            let (inner, handler) = (*inner, *handler);
            let del_k = self.heap.strings.intern("deleteProperty");
            if let Some(trap) = self.heap.get_prop_ic(handler, del_k, None)
                && !trap.is_nullish()
            {
                let key_val = self.key_to_js_val(key);
                let res = self.call_value(
                    trap,
                    JsVal::from_obj(handler),
                    &[JsVal::from_obj(inner), key_val],
                )?;
                return Ok(self.is_truthy(res));
            }
            return self.delete_property(JsVal::from_obj(inner), key);
        }
        let _ = self.heap.delete_own(oid, key);
        Ok(true)
    }

    pub fn get_index(&mut self, target: JsVal, index: JsVal) -> Result<JsVal, VmError> {
        if target.is_nullish() {
            return Err(VmError::TypeError(String::from(
                "cannot index null or undefined",
            )));
        }
        if let Some(sid) = target.as_str()
            && let Some(idx) = index.as_i32()
            && idx >= 0
        {
            let ch_str = self
                .heap
                .strings
                .get(sid)
                .chars()
                .nth(idx as usize)
                .map(|c| c.to_string());
            return Ok(match ch_str {
                Some(s) => JsVal::from_str(self.heap.strings.intern(&s)),
                None => JsVal::UNDEFINED,
            });
        }

        if let Some(oid) = target.as_obj()
            && let Some(idx) = index.as_i32()
            && idx >= 0
        {
            let uidx = idx as usize;
            if let Some(obj) = self.heap.get(oid) {
                match &obj.payload {
                    ObjectPayload::Array(elems) => {
                        return Ok(elems.get(uidx).copied().unwrap_or(JsVal::UNDEFINED));
                    }
                    ObjectPayload::TypedArray {
                        kind,
                        buffer,
                        byte_offset,
                        length,
                    } => {
                        if uidx >= *length {
                            return Ok(JsVal::UNDEFINED);
                        }
                        let (kind, buffer, byte_offset) = (*kind, *buffer, *byte_offset);
                        return Ok(self.read_typed_array_elem(kind, buffer, byte_offset, uidx));
                    }
                    _ => {}
                }
            }
        }

        let key_id = self.to_property_key(index);
        self.get_property(target, key_id, None)
    }

    pub fn set_index(&mut self, target: JsVal, index: JsVal, val: JsVal) -> Result<(), VmError> {
        let Some(oid) = target.as_obj() else {
            return Err(VmError::TypeError(String::from(
                "cannot assign index on non-object",
            )));
        };
        if let Some(idx) = index.as_i32()
            && idx >= 0
        {
            let uidx = idx as usize;
            let ta_info = match self.heap.get(oid).map(|o| &o.payload) {
                Some(ObjectPayload::TypedArray {
                    kind,
                    buffer,
                    byte_offset,
                    length,
                }) => Some((*kind, *buffer, *byte_offset, *length)),
                _ => None,
            };
            if let Some((kind, buffer, byte_offset, length)) = ta_info {
                if uidx < length {
                    let num = self.to_number(val);
                    self.write_typed_array_elem(kind, buffer, byte_offset, uidx, num);
                }
                return Ok(());
            }
            if let Some(obj) = self.heap.get_mut(oid)
                && let ObjectPayload::Array(elems) = &mut obj.payload
            {
                if uidx >= elems.len() {
                    elems.resize(uidx + 1, JsVal::UNDEFINED);
                }
                elems[uidx] = val;
                return Ok(());
            }
        }
        let key_id = self.to_property_key(index);
        self.set_property(target, key_id, val, None)
    }

    fn read_typed_array_elem(
        &self,
        kind: TypedArrayKind,
        buffer: ObjId,
        byte_offset: usize,
        index: usize,
    ) -> JsVal {
        let read_from = |bytes: &[u8]| -> JsVal {
            let off = byte_offset + index * kind.element_bytes();
            match kind {
                TypedArrayKind::Uint8 | TypedArrayKind::Uint8Clamped => bytes
                    .get(off)
                    .map_or(JsVal::UNDEFINED, |&b| JsVal::from_i32(i32::from(b))),
                TypedArrayKind::Uint16 => bytes
                    .get(off..off + 2)
                    .and_then(|s| <[u8; 2]>::try_from(s).ok())
                    .map_or(JsVal::UNDEFINED, |a| {
                        JsVal::from_i32(i32::from(u16::from_le_bytes(a)))
                    }),
                TypedArrayKind::Int32 => bytes
                    .get(off..off + 4)
                    .and_then(|s| <[u8; 4]>::try_from(s).ok())
                    .map_or(JsVal::UNDEFINED, |a| JsVal::from_i32(i32::from_le_bytes(a))),
                TypedArrayKind::Float32 => bytes
                    .get(off..off + 4)
                    .and_then(|s| <[u8; 4]>::try_from(s).ok())
                    .map_or(JsVal::UNDEFINED, |a| {
                        JsVal::from_f64(f64::from(f32::from_le_bytes(a)))
                    }),
                TypedArrayKind::Float64 => bytes
                    .get(off..off + 8)
                    .and_then(|s| <[u8; 8]>::try_from(s).ok())
                    .map_or(JsVal::UNDEFINED, |a| JsVal::from_f64(f64::from_le_bytes(a))),
            }
        };
        match self.heap.get(buffer).map(|o| &o.payload) {
            Some(ObjectPayload::ArrayBuffer(bytes)) => read_from(bytes),
            Some(ObjectPayload::SharedArrayBuffer(shared)) => read_from(&shared.borrow()),
            _ => JsVal::UNDEFINED,
        }
    }

    fn write_typed_array_elem(
        &mut self,
        kind: TypedArrayKind,
        buffer: ObjId,
        byte_offset: usize,
        index: usize,
        num: f64,
    ) {
        let write_into = |bytes: &mut [u8]| {
            let off = byte_offset + index * kind.element_bytes();
            match kind {
                TypedArrayKind::Uint8 => {
                    if let Some(slot) = bytes.get_mut(off) {
                        let v = if num.is_nan() || num.is_infinite() {
                            0_u8
                        } else {
                            num as i64 as u8
                        };
                        *slot = v;
                    }
                }
                TypedArrayKind::Uint8Clamped => {
                    if let Some(slot) = bytes.get_mut(off) {
                        let v = if num.is_nan() || num <= 0.0 {
                            0_u8
                        } else if num >= 255.0 {
                            255_u8
                        } else {
                            num.round() as u8
                        };
                        *slot = v;
                    }
                }
                TypedArrayKind::Uint16 => {
                    if let Some(slice) = bytes.get_mut(off..off + 2) {
                        let v = if num.is_nan() || num.is_infinite() {
                            0_u16
                        } else {
                            num as i64 as u16
                        };
                        slice.copy_from_slice(&v.to_le_bytes());
                    }
                }
                TypedArrayKind::Int32 => {
                    if let Some(slice) = bytes.get_mut(off..off + 4) {
                        let v = if num.is_nan() || num.is_infinite() {
                            0_i32
                        } else {
                            num as i64 as i32
                        };
                        slice.copy_from_slice(&v.to_le_bytes());
                    }
                }
                TypedArrayKind::Float32 => {
                    if let Some(slice) = bytes.get_mut(off..off + 4) {
                        let v = num as f32;
                        slice.copy_from_slice(&v.to_le_bytes());
                    }
                }
                TypedArrayKind::Float64 => {
                    if let Some(slice) = bytes.get_mut(off..off + 8) {
                        slice.copy_from_slice(&num.to_le_bytes());
                    }
                }
            }
        };
        match self.heap.get_mut(buffer).map(|o| &mut o.payload) {
            Some(ObjectPayload::ArrayBuffer(bytes)) => write_into(bytes),
            Some(ObjectPayload::SharedArrayBuffer(shared)) => write_into(&mut shared.borrow_mut()),
            _ => {}
        }
    }

    fn pop(&mut self) -> Result<JsVal, VmError> {
        self.stack
            .pop()
            .ok_or_else(|| VmError::TypeError(String::from("VM operand stack underflow")))
    }

    fn execute_until(&mut self, target_depth: usize) -> Result<JsVal, VmError> {
        while self.frames.len() > target_depth {
            if self.heap.live_objects() > self.heap.gc_threshold {
                let _ = self.collect_garbage();
            }

            let op = {
                let frame = self
                    .frames
                    .last_mut()
                    .ok_or_else(|| VmError::TypeError(String::from("missing call frame")))?;
                if frame.ip >= frame.chunk.code.len() {
                    Op::Return
                } else {
                    let next = frame.chunk.code[frame.ip].clone();
                    frame.ip += 1;
                    next
                }
            };

            let step_result = self.exec_op(op, target_depth);
            match step_result {
                Ok(Some(ret_val)) => return Ok(ret_val),
                Ok(None) => {}
                Err(err) => {
                    let thrown_val = match err {
                        VmError::Thrown(v) => v,
                        ref other => self.vm_error_to_js_val(other),
                    };
                    if !self.unwind_exception(thrown_val, target_depth) {
                        return Err(err);
                    }
                }
            }
        }
        Ok(JsVal::UNDEFINED)
    }

    pub fn vm_error_to_js_val(&mut self, err: &VmError) -> JsVal {
        let msg = err.to_string();
        let kind = match err {
            VmError::TypeError(_) => "TypeError",
            VmError::RangeError(_) | VmError::StackOverflow => "RangeError",
            VmError::ReferenceError(_) => "ReferenceError",
            VmError::SyntaxError(_) | VmError::Parse(_) | VmError::Compile(_) => "SyntaxError",
            _ => "Error",
        };
        let key = self.heap.strings.intern(kind);
        let proto_key = self.heap.strings.intern("prototype");
        let proto = self
            .heap
            .get_own(self.global, key)
            .and_then(JsVal::as_obj)
            .and_then(|ctor| self.heap.get_own(ctor, proto_key))
            .and_then(JsVal::as_obj);
        let obj = self
            .heap
            .alloc_plain(Some(proto.unwrap_or(self.object_proto)));
        let k_msg = self.heap.strings.intern("message");
        let v_msg = self.heap.strings.intern(&msg);
        self.heap
            .set_prop_ic(obj, k_msg, JsVal::from_str(v_msg), None);
        JsVal::from_obj(obj)
    }

    fn unwind_exception(&mut self, thrown: JsVal, min_depth: usize) -> bool {
        while self.frames.len() > min_depth {
            let handler = self.frames.last_mut().and_then(|f| f.try_stack.pop());
            if let Some(h) = handler {
                self.stack.truncate(h.stack_depth);
                if let Some(catch_ip) = h.catch_ip {
                    self.stack.push(thrown);
                    if let Some(f) = self.frames.last_mut() {
                        f.ip = catch_ip as usize;
                    }
                    return true;
                }
                if let Some(finally_ip) = h.finally_ip {
                    if let Some(f) = self.frames.last_mut() {
                        f.pending_throw = Some(thrown);
                        f.ip = finally_ip as usize;
                    }
                    return true;
                }
            }
            let _ = self.frames.pop();
        }
        false
    }

    fn read_frame_ic(&self, ic: u16) -> PropCache {
        self.frames
            .last()
            .and_then(|f| {
                f.chunk
                    .profile
                    .borrow()
                    .ic_slots
                    .get(usize::from(ic))
                    .copied()
            })
            .unwrap_or_default()
    }

    fn write_frame_ic(&self, ic: u16, cache: PropCache) {
        if let Some(f) = self.frames.last() {
            let mut prof = f.chunk.profile.borrow_mut();
            prof.ensure_ic_slots(usize::from(ic) + 1);
            prof.ic_slots[usize::from(ic)] = cache;
        }
    }

    fn exec_op(&mut self, op: Op, target_depth: usize) -> Result<Option<JsVal>, VmError> {
        match op {
            Op::Const(idx) => {
                let val = self
                    .frames
                    .last()
                    .map_or(JsVal::UNDEFINED, |f| f.chunk.constants[usize::from(idx)]);
                self.stack.push(val);
            }
            Op::Undefined => self.stack.push(JsVal::UNDEFINED),
            Op::Null => self.stack.push(JsVal::NULL),
            Op::True => self.stack.push(JsVal::TRUE),
            Op::False => self.stack.push(JsVal::FALSE),
            Op::Pop => {
                let _ = self.pop()?;
            }
            Op::Dup => {
                let top = *self
                    .stack
                    .last()
                    .ok_or_else(|| VmError::TypeError(String::from("empty stack on Dup")))?;
                self.stack.push(top);
            }
            Op::GetLocal(slot) => {
                let v = self
                    .frames
                    .last()
                    .map_or(JsVal::UNDEFINED, |f| f.locals[usize::from(slot)]);
                self.stack.push(v);
            }
            Op::SetLocal(slot) => {
                let v = *self
                    .stack
                    .last()
                    .ok_or_else(|| VmError::TypeError(String::from("empty stack on SetLocal")))?;
                if let Some(f) = self.frames.last_mut() {
                    f.locals[usize::from(slot)] = v;
                }
            }
            Op::BoxLocal(slot) => {
                let cell = self.heap.alloc_upvalue(JsVal::UNDEFINED);
                if let Some(f) = self.frames.last_mut() {
                    f.locals[usize::from(slot)] = JsVal::from_obj(cell);
                }
            }
            Op::GetBoxed(slot) => {
                let cell_id = self
                    .frames
                    .last()
                    .and_then(|f| f.locals[usize::from(slot)].as_obj());
                let val = cell_id
                    .and_then(|cid| self.heap.get(cid))
                    .and_then(|o| match &o.payload {
                        ObjectPayload::Upvalue(u) => Some(u.value),
                        _ => None,
                    })
                    .unwrap_or(JsVal::UNDEFINED);
                self.stack.push(val);
            }
            Op::SetBoxed(slot) => {
                let val = *self
                    .stack
                    .last()
                    .ok_or_else(|| VmError::TypeError(String::from("empty stack on SetBoxed")))?;
                let cell_id = self
                    .frames
                    .last()
                    .and_then(|f| f.locals[usize::from(slot)].as_obj());
                if let Some(cid) = cell_id
                    && let Some(obj) = self.heap.get_mut(cid)
                    && let ObjectPayload::Upvalue(u) = &mut obj.payload
                {
                    u.value = val;
                }
            }
            Op::GetUpval(idx) => {
                let cid = self
                    .frames
                    .last()
                    .and_then(|f| f.upvalues.get(usize::from(idx)).copied());
                let val = cid
                    .and_then(|id| self.heap.get(id))
                    .and_then(|o| match &o.payload {
                        ObjectPayload::Upvalue(u) => Some(u.value),
                        _ => None,
                    })
                    .unwrap_or(JsVal::UNDEFINED);
                self.stack.push(val);
            }
            Op::SetUpval(idx) => {
                let val = *self
                    .stack
                    .last()
                    .ok_or_else(|| VmError::TypeError(String::from("empty stack on SetUpval")))?;
                let cid = self
                    .frames
                    .last()
                    .and_then(|f| f.upvalues.get(usize::from(idx)).copied());
                if let Some(id) = cid
                    && let Some(obj) = self.heap.get_mut(id)
                    && let ObjectPayload::Upvalue(u) = &mut obj.payload
                {
                    u.value = val;
                }
            }
            Op::GetGlobal(key) => {
                if let Some(v) = self.heap.get_prop_ic(self.global, key, None) {
                    self.stack.push(v);
                } else {
                    let name = self.heap.strings.get(key).to_owned();
                    return Err(VmError::ReferenceError(format!("{name} is not defined")));
                }
            }
            Op::SetGlobal(key) | Op::DefGlobal(key) => {
                let val = *self
                    .stack
                    .last()
                    .ok_or_else(|| VmError::TypeError(String::from("empty stack on SetGlobal")))?;
                self.heap.set_prop_ic(self.global, key, val, None);
            }
            Op::GetThis => {
                let t = self.frames.last().map_or(JsVal::UNDEFINED, |f| f.this_val);
                self.stack.push(t);
            }
            Op::NewObject => {
                let obj = self.heap.alloc_plain(Some(self.object_proto));
                self.stack.push(JsVal::from_obj(obj));
            }
            Op::NewArray(n) => {
                let count = usize::from(n);
                let start = self.stack.len().saturating_sub(count);
                let elems: Vec<JsVal> = self.stack.drain(start..).collect();
                let arr = self.heap.alloc_array(Some(self.array_proto), elems);
                self.stack.push(JsVal::from_obj(arr));
            }
            Op::ArrayPush => {
                let elem = self.pop()?;
                let arr_val = *self
                    .stack
                    .last()
                    .ok_or_else(|| VmError::TypeError(String::from("missing array")))?;
                if let Some(oid) = arr_val.as_obj()
                    && let Some(obj) = self.heap.get_mut(oid)
                    && let ObjectPayload::Array(elems) = &mut obj.payload
                {
                    elems.push(elem);
                }
            }
            Op::ArraySpread => {
                let iter_val = self.pop()?;
                let items = self.collect_iterable(iter_val)?;
                let arr_val = *self
                    .stack
                    .last()
                    .ok_or_else(|| VmError::TypeError(String::from("missing array")))?;
                if let Some(oid) = arr_val.as_obj()
                    && let Some(obj) = self.heap.get_mut(oid)
                    && let ObjectPayload::Array(elems) = &mut obj.payload
                {
                    elems.extend(items);
                }
            }
            Op::ObjectSpread => {
                let src_val = self.pop()?;
                let dst_val = *self
                    .stack
                    .last()
                    .ok_or_else(|| VmError::TypeError(String::from("missing target object")))?;
                if let (Some(src_id), Some(dst_id)) = (src_val.as_obj(), dst_val.as_obj()) {
                    let pairs = self.own_key_value_pairs(src_id);
                    for (k, v) in pairs {
                        self.heap.set_prop_ic(dst_id, k, v, None);
                    }
                }
            }
            Op::ArraySliceFrom(start_idx) => {
                let arr_val = self.pop()?;
                let items = self.collect_iterable(arr_val)?;
                let rest = if usize::from(start_idx) < items.len() {
                    items[usize::from(start_idx)..].to_vec()
                } else {
                    Vec::new()
                };
                let rest_obj = self.heap.alloc_array(Some(self.array_proto), rest);
                self.stack.push(JsVal::from_obj(rest_obj));
            }
            Op::ObjectRest(excluded) => {
                let src_val = self.pop()?;
                let out = self.heap.alloc_plain(Some(self.object_proto));
                if let Some(src_id) = src_val.as_obj() {
                    for (k, v) in self.own_key_value_pairs(src_id) {
                        if !excluded.contains(&k) {
                            self.heap.set_prop_ic(out, k, v, None);
                        }
                    }
                }
                self.stack.push(JsVal::from_obj(out));
            }
            Op::NewRegex { pattern, flags } => {
                let pat_s = self.heap.strings.get(pattern).to_owned();
                let flg_s = self.heap.strings.get(flags).to_owned();
                let compiled = compile_js_regex(&pat_s, &flg_s)?;
                let re_obj = self.heap.alloc(
                    Some(self.regexp_proto),
                    ObjectPayload::RegExp {
                        pattern: pat_s,
                        flags: flg_s,
                        compiled,
                        last_index: 0,
                    },
                );
                self.stack.push(JsVal::from_obj(re_obj));
            }
            Op::GetPropIc { key, ic } => {
                let obj_val = self.pop()?;
                let mut cache = self.read_frame_ic(ic);
                let res = self.get_property(obj_val, key, Some(&mut cache))?;
                self.write_frame_ic(ic, cache);
                self.stack.push(res);
            }
            Op::SetPropIc { key, ic } => {
                let val = self.pop()?;
                let obj_val = self.pop()?;
                let mut cache = self.read_frame_ic(ic);
                self.set_property(obj_val, key, val, Some(&mut cache))?;
                self.write_frame_ic(ic, cache);
                self.stack.push(val);
            }
            Op::GetIndex => {
                let idx = self.pop()?;
                let obj = self.pop()?;
                let res = self.get_index(obj, idx)?;
                self.stack.push(res);
            }
            Op::SetIndex => {
                let val = self.pop()?;
                let idx = self.pop()?;
                let obj = self.pop()?;
                self.set_index(obj, idx, val)?;
                self.stack.push(val);
            }
            Op::DeleteProp(key) => {
                let obj = self.pop()?;
                let ok = self.delete_property(obj, key)?;
                self.stack.push(JsVal::from_bool(ok));
            }
            Op::DeleteIndex => {
                let idx = self.pop()?;
                let obj = self.pop()?;
                let kid = self.to_property_key(idx);
                let ok = self.delete_property(obj, kid)?;
                self.stack.push(JsVal::from_bool(ok));
            }
            Op::GetSuperProp(key) => {
                let sp = self.frames.last().and_then(|f| f.super_proto);
                let val = sp
                    .and_then(|pid| self.heap.get_prop_ic(pid, key, None))
                    .unwrap_or(JsVal::UNDEFINED);
                self.stack.push(val);
            }
            Op::CallSuper(argc) => {
                let n = usize::from(argc);
                let start = self.stack.len().saturating_sub(n);
                let args: Vec<JsVal> = self.stack.drain(start..).collect();
                let (this_val, sp) = self
                    .frames
                    .last()
                    .map_or((JsVal::UNDEFINED, None), |f| (f.this_val, f.super_proto));
                let ctor_key = self.heap.strings.intern("constructor");
                let super_ctor = sp.and_then(|pid| self.heap.get_prop_ic(pid, ctor_key, None));
                let res = if let Some(sc) = super_ctor {
                    self.call_value(sc, this_val, &args)?
                } else {
                    this_val
                };
                self.stack.push(res);
            }
            Op::CallSuperMethod { key, argc } => {
                let n = usize::from(argc);
                let start = self.stack.len().saturating_sub(n);
                let args: Vec<JsVal> = self.stack.drain(start..).collect();
                let (this_val, sp) = self
                    .frames
                    .last()
                    .map_or((JsVal::UNDEFINED, None), |f| (f.this_val, f.super_proto));
                let method = sp
                    .and_then(|pid| self.heap.get_prop_ic(pid, key, None))
                    .unwrap_or(JsVal::UNDEFINED);
                let res = self.call_value(method, this_val, &args)?;
                self.stack.push(res);
            }
            Op::Unary(uop) => {
                let v = self.pop()?;
                let out = self.eval_unary(uop, v);
                self.stack.push(out);
            }
            Op::Binary(bop) => {
                let r = self.pop()?;
                let l = self.pop()?;
                let out = self.eval_binary(bop, l, r)?;
                self.stack.push(out);
            }
            Op::Jump(target) => {
                if let Some(f) = self.frames.last_mut() {
                    if (target as usize) <= f.ip {
                        let mut prof = f.chunk.profile.borrow_mut();
                        prof.loop_backedges = prof.loop_backedges.saturating_add(1);
                    }
                    f.ip = target as usize;
                }
            }
            Op::JumpIfFalse(target) => {
                let v = self.pop()?;
                if !self.is_truthy(v)
                    && let Some(f) = self.frames.last_mut()
                {
                    f.ip = target as usize;
                }
            }
            Op::JumpIfTrue(target) => {
                let v = self.pop()?;
                if self.is_truthy(v)
                    && let Some(f) = self.frames.last_mut()
                {
                    f.ip = target as usize;
                }
            }
            Op::JumpIfNullish(target) => {
                let v = self.pop()?;
                if v.is_nullish()
                    && let Some(f) = self.frames.last_mut()
                {
                    f.ip = target as usize;
                }
            }
            Op::JumpIfNotNullish(target) => {
                let v = self.pop()?;
                if !v.is_nullish()
                    && let Some(f) = self.frames.last_mut()
                {
                    f.ip = target as usize;
                }
            }
            Op::MakeClosure(sub_idx) => {
                let obj_id = self.make_closure_from_current(sub_idx, None);
                self.stack.push(JsVal::from_obj(obj_id));
            }
            Op::Call(argc) => {
                let n = usize::from(argc);
                let start = self.stack.len().saturating_sub(n);
                let args: Vec<JsVal> = self.stack.drain(start..).collect();
                let callee = self.pop()?;
                let res = self.call_value(callee, JsVal::UNDEFINED, &args)?;
                self.stack.push(res);
            }
            Op::CallMethod { key, argc, ic } => {
                let n = usize::from(argc);
                let start = self.stack.len().saturating_sub(n);
                let args: Vec<JsVal> = self.stack.drain(start..).collect();
                let receiver = self.pop()?;
                let mut cache = self.read_frame_ic(ic);
                let method = self.get_property(receiver, key, Some(&mut cache))?;
                self.write_frame_ic(ic, cache);
                let res = self.call_value(method, receiver, &args)?;
                self.stack.push(res);
            }
            Op::CallSpread => {
                let args_arr = self.pop()?;
                let callee = self.pop()?;
                let args = self.collect_iterable(args_arr)?;
                let res = self.call_value(callee, JsVal::UNDEFINED, &args)?;
                self.stack.push(res);
            }
            Op::CallMethodSpread { key, ic } => {
                let args_arr = self.pop()?;
                let receiver = self.pop()?;
                let args = self.collect_iterable(args_arr)?;
                let mut cache = self.read_frame_ic(ic);
                let method = self.get_property(receiver, key, Some(&mut cache))?;
                self.write_frame_ic(ic, cache);
                let res = self.call_value(method, receiver, &args)?;
                self.stack.push(res);
            }
            Op::New(argc) => {
                let n = usize::from(argc);
                let start = self.stack.len().saturating_sub(n);
                let args: Vec<JsVal> = self.stack.drain(start..).collect();
                let callee = self.pop()?;
                let inst = self.construct_value(callee, &args)?;
                self.stack.push(inst);
            }
            Op::NewSpread => {
                let args_arr = self.pop()?;
                let callee = self.pop()?;
                let args = self.collect_iterable(args_arr)?;
                let inst = self.construct_value(callee, &args)?;
                self.stack.push(inst);
            }
            Op::BuildClass {
                name: _,
                has_super,
                ctor_chunk,
                methods,
            } => {
                let super_ctor = if has_super { Some(self.pop()?) } else { None };
                let proto_key = self.heap.strings.intern("prototype");
                let super_proto = super_ctor
                    .and_then(JsVal::as_obj)
                    .and_then(|sid| self.heap.get_own(sid, proto_key))
                    .and_then(JsVal::as_obj);

                let class_proto = self
                    .heap
                    .alloc_plain(Some(super_proto.unwrap_or(self.object_proto)));

                let ctor_obj = if let Some(cidx) = ctor_chunk {
                    self.make_closure_from_current(cidx, super_proto)
                } else {
                    // Capture the base itself. Its prototype.constructor is writable.
                    self.heap.alloc_host_closure(
                        Some(self.function_proto),
                        "default constructor",
                        super_ctor.and_then(JsVal::as_obj).into_iter().collect(),
                        Rc::new(move |vm, receiver, args| {
                            if let Some(base) = super_ctor {
                                let result = vm.call_value(base, receiver, args)?;
                                if result.as_obj().is_some() {
                                    return Ok(result);
                                }
                            }
                            Ok(receiver)
                        }),
                    )
                };

                // Link static inheritance `Class.__proto__ = SuperClass`
                if let Some(sc_id) = super_ctor.and_then(JsVal::as_obj)
                    && let Some(c_obj) = self.heap.get_mut(ctor_obj)
                {
                    c_obj.proto = Some(sc_id);
                }

                let ctor_key = self.heap.strings.intern("constructor");
                self.heap
                    .set_prop_ic(ctor_obj, proto_key, JsVal::from_obj(class_proto), None);
                self.heap
                    .set_prop_ic(class_proto, ctor_key, JsVal::from_obj(ctor_obj), None);

                for m in methods {
                    let m_fn = self.make_closure_from_current(m.chunk_idx, super_proto);
                    let target = if m.is_static { ctor_obj } else { class_proto };
                    self.heap
                        .set_prop_ic(target, m.name, JsVal::from_obj(m_fn), None);
                }
                self.stack.push(JsVal::from_obj(ctor_obj));
            }
            Op::Return => {
                let ret = self.pop().unwrap_or(JsVal::UNDEFINED);
                let finished = self.frames.pop();
                let mut final_val = if let Some(ref f) = finished
                    && f.is_constructor
                    && ret.as_obj().is_none()
                    && let Some(inst) = f.constructed_this
                {
                    JsVal::from_obj(inst)
                } else {
                    ret
                };
                if let Some(ref f) = finished
                    && let Some(pid) = f.async_promise
                {
                    event_loop::resolve_promise(self, pid, final_val);
                    final_val = JsVal::from_obj(pid);
                }
                if self.frames.len() <= target_depth {
                    return Ok(Some(final_val));
                }
                self.stack.push(final_val);
            }
            Op::Await => {
                let awaited = self.pop()?;
                let Some(frame) = self.frames.pop() else {
                    return Err(VmError::TypeError(String::from("await outside frame")));
                };
                let saved_stack: Vec<JsVal> = self.stack.drain(frame.stack_base..).collect();
                let result_promise = frame
                    .async_promise
                    .unwrap_or_else(|| event_loop::new_pending_promise(self));
                let awaited_promise = event_loop::promise_resolve_value(self, awaited);

                let mut kept = vec![result_promise, awaited_promise];
                frame.collect_roots(&mut kept);
                for &v in &saved_stack {
                    if let Some(o) = v.as_obj() {
                        kept.push(o);
                    }
                }

                let shared = Rc::new(RefCell::new(Some((frame, saved_stack))));
                let sh_ok = Rc::clone(&shared);
                let on_ok = self.heap.alloc_host_closure(
                    Some(self.function_proto),
                    "async_resume_ok",
                    kept.clone(),
                    Rc::new(move |vm, _this, args| {
                        let val = args.first().copied().unwrap_or(JsVal::UNDEFINED);
                        if let Some((f, s)) = sh_ok.borrow_mut().take() {
                            return vm.resume_async_frame(f, s, true, val);
                        }
                        Ok(JsVal::UNDEFINED)
                    }),
                );
                let sh_err = Rc::clone(&shared);
                let on_err = self.heap.alloc_host_closure(
                    Some(self.function_proto),
                    "async_resume_err",
                    kept,
                    Rc::new(move |vm, _this, args| {
                        let reason = args.first().copied().unwrap_or(JsVal::UNDEFINED);
                        if let Some((f, s)) = sh_err.borrow_mut().take() {
                            return vm.resume_async_frame(f, s, false, reason);
                        }
                        Ok(JsVal::UNDEFINED)
                    }),
                );
                let _ = event_loop::promise_then(
                    self,
                    awaited_promise,
                    Some(JsVal::from_obj(on_ok)),
                    Some(JsVal::from_obj(on_err)),
                );
                return Ok(Some(JsVal::from_obj(result_promise)));
            }
            Op::IterInit => {
                let iter_val = self.pop()?;
                let items = self.collect_iterable(iter_val)?;
                let arr = self.heap.alloc_array(Some(self.array_proto), items);
                self.stack.push(JsVal::from_obj(arr));
                self.stack.push(JsVal::from_i32(0));
            }
            Op::IterNext(exit_ip) => {
                let idx_val = self.pop()?;
                let arr_val = self.pop()?;
                let idx = idx_val.as_i32().unwrap_or(0) as usize;
                let next_item = arr_val.as_obj().and_then(|oid| {
                    if let Some(ObjectPayload::Array(elems)) =
                        self.heap.get(oid).map(|o| &o.payload)
                    {
                        elems.get(idx).copied()
                    } else {
                        None
                    }
                });
                if let Some(elem) = next_item {
                    self.stack.push(arr_val);
                    self.stack.push(JsVal::from_i32((idx + 1) as i32));
                    self.stack.push(elem);
                } else if let Some(f) = self.frames.last_mut() {
                    f.ip = exit_ip as usize;
                }
            }
            Op::IterClose => {
                let _ = self.pop()?;
                let _ = self.pop()?;
            }
            Op::PushTry {
                catch_ip,
                finally_ip,
            } => {
                let depth = self.stack.len();
                if let Some(f) = self.frames.last_mut() {
                    f.try_stack.push(TryHandler {
                        catch_ip,
                        finally_ip,
                        stack_depth: depth,
                    });
                }
            }
            Op::PopTry => {
                if let Some(f) = self.frames.last_mut() {
                    let _ = f.try_stack.pop();
                }
            }
            Op::Throw => {
                let thrown = self.pop()?;
                if !self.unwind_exception(thrown, target_depth) {
                    return Err(VmError::Thrown(thrown));
                }
            }
            Op::EndFinally => {
                let pending = self.frames.last_mut().and_then(|f| f.pending_throw.take());
                if let Some(thrown) = pending
                    && !self.unwind_exception(thrown, target_depth)
                {
                    return Err(VmError::Thrown(thrown));
                }
            }
        }
        Ok(None)
    }

    fn make_closure_from_current(&mut self, sub_idx: u16, super_proto: Option<ObjId>) -> ObjId {
        let (sub_chunk, upvalues, parent_this) = {
            let Some(frame) = self.frames.last() else {
                return self.heap.alloc_plain(Some(self.function_proto));
            };
            let sub = Rc::clone(&frame.chunk.sub_chunks[usize::from(sub_idx)]);
            let mut captured = Vec::with_capacity(sub.upvalues.len());
            for spec in &sub.upvalues {
                if spec.is_local {
                    if let Some(cell) = frame.locals[usize::from(spec.index)].as_obj() {
                        captured.push(cell);
                    }
                } else if let Some(&up) = frame.upvalues.get(usize::from(spec.index)) {
                    captured.push(up);
                }
            }
            (sub, captured, frame.this_val)
        };
        let is_arrow = sub_chunk.is_arrow;
        let bound_this = is_arrow.then_some(parent_this);
        let fn_proto = self.heap.alloc_plain(Some(self.object_proto));
        let fn_obj = self.heap.alloc(
            Some(self.function_proto),
            ObjectPayload::Function(Callable::Closure {
                chunk: sub_chunk,
                upvalues,
                super_proto,
                is_arrow,
                bound_this,
            }),
        );
        if !is_arrow {
            let pk = self.heap.strings.intern("prototype");
            let ck = self.heap.strings.intern("constructor");
            self.heap
                .set_prop_ic(fn_obj, pk, JsVal::from_obj(fn_proto), None);
            self.heap
                .set_prop_ic(fn_proto, ck, JsVal::from_obj(fn_obj), None);
        }
        fn_obj
    }

    pub fn collect_iterable(&mut self, val: JsVal) -> Result<Vec<JsVal>, VmError> {
        if let Some(sid) = val.as_str() {
            let chars: Vec<String> = self
                .heap
                .strings
                .get(sid)
                .chars()
                .map(|c| c.to_string())
                .collect();
            return Ok(chars
                .into_iter()
                .map(|s| JsVal::from_str(self.heap.strings.intern(&s)))
                .collect());
        }
        let Some(oid) = val.as_obj() else {
            return Err(VmError::TypeError(String::from("value is not iterable")));
        };
        match self.heap.get(oid).map(|o| &o.payload) {
            Some(ObjectPayload::Array(elems) | ObjectPayload::Set(elems)) => Ok(elems.clone()),
            Some(ObjectPayload::Map(entries)) => {
                let pairs = entries.clone();
                let mut out = Vec::with_capacity(pairs.len());
                for (k, v) in pairs {
                    let pair = self.heap.alloc_array(Some(self.array_proto), vec![k, v]);
                    out.push(JsVal::from_obj(pair));
                }
                Ok(out)
            }
            Some(ObjectPayload::TypedArray {
                kind,
                buffer,
                byte_offset,
                length,
            }) => {
                let (kind, buffer, byte_offset, length) = (*kind, *buffer, *byte_offset, *length);
                let mut out = Vec::with_capacity(length);
                for i in 0..length {
                    out.push(self.read_typed_array_elem(kind, buffer, byte_offset, i));
                }
                Ok(out)
            }
            _ => {
                // Support custom `[Symbol.iterator]()` protocol
                let iter_key = self.to_property_key(JsVal::from_sym(self.sym_iterator));
                let iter_method = self.get_property(val, iter_key, None)?;
                if !iter_method.is_nullish() {
                    let iterator = self.call_value(iter_method, val, &[])?;
                    let next_key = self.heap.strings.intern("next");
                    let done_key = self.heap.strings.intern("done");
                    let value_key = self.heap.strings.intern("value");
                    let mut out = Vec::new();
                    for _ in 0..100_000 {
                        let next_fn = self.get_property(iterator, next_key, None)?;
                        let step = self.call_value(next_fn, iterator, &[])?;
                        let done = self.get_property(step, done_key, None)?;
                        if self.is_truthy(done) {
                            break;
                        }
                        let item = self.get_property(step, value_key, None)?;
                        out.push(item);
                    }
                    return Ok(out);
                }
                Err(VmError::TypeError(String::from("value is not iterable")))
            }
        }
    }

    #[must_use]
    pub fn own_key_value_pairs(&self, oid: ObjId) -> Vec<(StrId, JsVal)> {
        let Some(obj) = self.heap.get(oid) else {
            return Vec::new();
        };
        let keys = self.heap.shapes.keys(obj.shape);
        keys.iter()
            .enumerate()
            .filter(|(_, k)| !self.heap.strings.get(**k).starts_with("\u{0000}sym:"))
            .filter_map(|(idx, &k)| obj.slots.get(idx).map(|&v| (k, v)))
            .collect()
    }

    fn eval_unary(&mut self, op: UnaryOp, v: JsVal) -> JsVal {
        match op {
            UnaryOp::Neg => JsVal::from_f64(-self.to_number(v)),
            UnaryOp::Pos => JsVal::from_f64(self.to_number(v)),
            UnaryOp::Not => JsVal::from_bool(!self.is_truthy(v)),
            UnaryOp::BitNot => {
                let n = self.to_number(v) as i64 as i32;
                JsVal::from_i32(!n)
            }
            UnaryOp::Void => JsVal::UNDEFINED,
            UnaryOp::Typeof => {
                let ty = match v.kind() {
                    ValKind::Undefined => "undefined",
                    ValKind::Null => "object",
                    ValKind::Bool(_) => "boolean",
                    ValKind::Int(_) | ValKind::Float(_) => "number",
                    ValKind::Str(_) => "string",
                    ValKind::Sym(_) => "symbol",
                    ValKind::Obj(oid) => match self.heap.get(oid).map(|o| &o.payload) {
                        Some(ObjectPayload::Function(_)) => "function",
                        Some(ObjectPayload::Proxy { target, .. })
                            if matches!(
                                self.heap.get(*target).map(|o| &o.payload),
                                Some(ObjectPayload::Function(_))
                            ) =>
                        {
                            "function"
                        }
                        _ => "object",
                    },
                };
                JsVal::from_str(self.heap.strings.intern(ty))
            }
        }
    }

    fn eval_binary(&mut self, op: BinOp, l: JsVal, r: JsVal) -> Result<JsVal, VmError> {
        match op {
            BinOp::Add => {
                if l.as_str().is_some() || r.as_str().is_some() {
                    let s = format!("{}{}", self.to_string(l), self.to_string(r));
                    return Ok(JsVal::from_str(self.heap.strings.intern(&s)));
                }
                Ok(JsVal::from_f64(self.to_number(l) + self.to_number(r)))
            }
            BinOp::Sub => Ok(JsVal::from_f64(self.to_number(l) - self.to_number(r))),
            BinOp::Mul => Ok(JsVal::from_f64(self.to_number(l) * self.to_number(r))),
            BinOp::Div => Ok(JsVal::from_f64(self.to_number(l) / self.to_number(r))),
            BinOp::Mod => Ok(JsVal::from_f64(self.to_number(l) % self.to_number(r))),
            BinOp::Pow => Ok(JsVal::from_f64(self.to_number(l).powf(self.to_number(r)))),
            BinOp::StrictEq => Ok(JsVal::from_bool(self.strict_eq(l, r))),
            BinOp::StrictNe => Ok(JsVal::from_bool(!self.strict_eq(l, r))),
            BinOp::Eq => Ok(JsVal::from_bool(self.abstract_eq(l, r))),
            BinOp::Ne => Ok(JsVal::from_bool(!self.abstract_eq(l, r))),
            BinOp::Lt => {
                if let (Some(a), Some(b)) = (l.as_str(), r.as_str()) {
                    return Ok(JsVal::from_bool(
                        self.heap.strings.get(a) < self.heap.strings.get(b),
                    ));
                }
                Ok(JsVal::from_bool(self.to_number(l) < self.to_number(r)))
            }
            BinOp::Le => Ok(JsVal::from_bool(self.to_number(l) <= self.to_number(r))),
            BinOp::Gt => Ok(JsVal::from_bool(self.to_number(l) > self.to_number(r))),
            BinOp::Ge => Ok(JsVal::from_bool(self.to_number(l) >= self.to_number(r))),
            BinOp::BitAnd => Ok(JsVal::from_i32(
                (self.to_number(l) as i64 as i32) & (self.to_number(r) as i64 as i32),
            )),
            BinOp::BitOr => Ok(JsVal::from_i32(
                (self.to_number(l) as i64 as i32) | (self.to_number(r) as i64 as i32),
            )),
            BinOp::BitXor => Ok(JsVal::from_i32(
                (self.to_number(l) as i64 as i32) ^ (self.to_number(r) as i64 as i32),
            )),
            BinOp::Shl => Ok(JsVal::from_i32(
                (self.to_number(l) as i64 as i32) << ((self.to_number(r) as i64 as u32) & 31),
            )),
            BinOp::Shr => Ok(JsVal::from_i32(
                (self.to_number(l) as i64 as i32) >> ((self.to_number(r) as i64 as u32) & 31),
            )),
            BinOp::Ushr => Ok(JsVal::from_f64(f64::from(
                (self.to_number(l) as i64 as u32) >> ((self.to_number(r) as i64 as u32) & 31),
            ))),
            BinOp::In => {
                let has = self.has_property(r, l)?;
                Ok(JsVal::from_bool(has))
            }
            BinOp::Instanceof => {
                let (Some(inst_id), Some(ctor_id)) = (l.as_obj(), r.as_obj()) else {
                    return Ok(JsVal::FALSE);
                };
                let pk = self.heap.strings.intern("prototype");
                let Some(target_proto) = self.heap.get_own(ctor_id, pk).and_then(JsVal::as_obj)
                else {
                    return Ok(JsVal::FALSE);
                };
                let mut cur = self.heap.get(inst_id).and_then(|o| o.proto);
                let mut depth = 0_u32;
                while let Some(pid) = cur {
                    if pid == target_proto {
                        return Ok(JsVal::TRUE);
                    }
                    if depth > 64 {
                        break;
                    }
                    depth += 1;
                    cur = self.heap.get(pid).and_then(|o| o.proto);
                }
                Ok(JsVal::FALSE)
            }
        }
    }
}
