//! HTML5 Event Loop (Macrotask queue, Microtask checkpoint, `requestAnimationFrame`)
//! and ECMAScript `Promise` runtime (`then`, `catch`, `finally`, `resolve`, `reject`, `all`, `race`).

#![allow(clippy::unnecessary_wraps)]

use crate::heap::{Callable, NativeFn, ObjectPayload, PromiseReaction, PromiseState};
use crate::value::{JsVal, ObjId};
use crate::vm::{Vm, VmError};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

/// A single microtask queued for the next Microtask Checkpoint.
#[derive(Debug, Clone)]
pub struct Microtask {
    pub callback: JsVal,
    pub args: Vec<JsVal>,
}

/// A scheduled timer/task entry on the Macrotask queue (`setTimeout` / `setInterval`).
#[derive(Debug, Clone)]
pub struct Macrotask {
    pub id: u32,
    pub due_ms: u64,
    pub interval_ms: Option<u64>,
    pub callback: JsVal,
    pub args: Vec<JsVal>,
    pub cancelled: bool,
}

/// A queued `requestAnimationFrame` callback.
#[derive(Debug, Clone)]
pub struct RafEntry {
    pub id: u32,
    pub callback: JsVal,
    pub cancelled: bool,
}

/// Deterministic HTML5 event loop queues owned by `Vm`.
#[derive(Debug, Default)]
pub struct EventLoop {
    pub microtasks: VecDeque<Microtask>,
    pub macrotasks: Vec<Macrotask>,
    pub raf_queue: Vec<RafEntry>,
    next_timer_id: u32,
    pub now_ms: u64,
}

impl EventLoop {
    #[must_use]
    pub fn new() -> Self {
        Self {
            microtasks: VecDeque::new(),
            macrotasks: Vec::new(),
            raf_queue: Vec::new(),
            next_timer_id: 1,
            now_ms: 0,
        }
    }

    pub fn enqueue_microtask(&mut self, callback: JsVal, args: Vec<JsVal>) {
        self.microtasks.push_back(Microtask { callback, args });
    }

    pub fn schedule_timer(
        &mut self,
        delay_ms: u64,
        interval_ms: Option<u64>,
        callback: JsVal,
        args: Vec<JsVal>,
    ) -> u32 {
        let id = self.next_timer_id;
        self.next_timer_id = self.next_timer_id.wrapping_add(1).max(1);
        self.macrotasks.push(Macrotask {
            id,
            due_ms: self.now_ms.saturating_add(delay_ms),
            interval_ms,
            callback,
            args,
            cancelled: false,
        });
        id
    }

    pub fn cancel_timer(&mut self, id: u32) {
        for task in &mut self.macrotasks {
            if task.id == id {
                task.cancelled = true;
            }
        }
    }

    pub fn schedule_raf(&mut self, callback: JsVal) -> u32 {
        let id = self.next_timer_id;
        self.next_timer_id = self.next_timer_id.wrapping_add(1).max(1);
        self.raf_queue.push(RafEntry {
            id,
            callback,
            cancelled: false,
        });
        id
    }

    pub fn cancel_raf(&mut self, id: u32) {
        for entry in &mut self.raf_queue {
            if entry.id == id {
                entry.cancelled = true;
            }
        }
    }

    #[must_use]
    pub fn has_pending_work(&self) -> bool {
        !self.microtasks.is_empty()
            || self.macrotasks.iter().any(|m| !m.cancelled)
            || self.raf_queue.iter().any(|r| !r.cancelled)
    }

    pub fn collect_roots(&self, roots: &mut Vec<ObjId>) {
        for m in &self.microtasks {
            if let Some(o) = m.callback.as_obj() {
                roots.push(o);
            }
            for &a in &m.args {
                if let Some(o) = a.as_obj() {
                    roots.push(o);
                }
            }
        }
        for t in &self.macrotasks {
            if t.cancelled {
                continue;
            }
            if let Some(o) = t.callback.as_obj() {
                roots.push(o);
            }
            for &a in &t.args {
                if let Some(o) = a.as_obj() {
                    roots.push(o);
                }
            }
        }
        for r in &self.raf_queue {
            if !r.cancelled
                && let Some(o) = r.callback.as_obj()
            {
                roots.push(o);
            }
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

/// Installs `Promise`, `queueMicrotask`, `setTimeout`/`clearTimeout`, `setInterval`/`clearInterval`,
/// and `requestAnimationFrame`/`cancelAnimationFrame` onto `vm`.
pub fn install_async_builtins(vm: &mut Vm) {
    def_native(vm, vm.promise_proto, "then", promise_proto_then);
    def_native(vm, vm.promise_proto, "catch", promise_proto_catch);
    def_native(vm, vm.promise_proto, "finally", promise_proto_finally);

    let ctor = vm.heap.alloc(
        Some(vm.function_proto),
        ObjectPayload::Function(Callable::Native {
            name: "Promise",
            func: promise_ctor,
        }),
    );
    let pk = vm.heap.strings.intern("prototype");
    let ck = vm.heap.strings.intern("constructor");
    vm.heap
        .set_prop_ic(ctor, pk, JsVal::from_obj(vm.promise_proto), None);
    vm.heap
        .set_prop_ic(vm.promise_proto, ck, JsVal::from_obj(ctor), None);
    def_native(vm, ctor, "resolve", promise_static_resolve);
    def_native(vm, ctor, "reject", promise_static_reject);
    def_native(vm, ctor, "all", promise_static_all);
    def_native(vm, ctor, "race", promise_static_race);

    let gk = vm.heap.strings.intern("Promise");
    vm.heap
        .set_prop_ic(vm.global, gk, JsVal::from_obj(ctor), None);

    def_native(vm, vm.global, "queueMicrotask", global_queue_microtask);
    def_native(vm, vm.global, "setTimeout", global_set_timeout);
    def_native(vm, vm.global, "clearTimeout", global_clear_timer);
    def_native(vm, vm.global, "setInterval", global_set_interval);
    def_native(vm, vm.global, "clearInterval", global_clear_timer);
    def_native(
        vm,
        vm.global,
        "requestAnimationFrame",
        global_request_animation_frame,
    );
    def_native(
        vm,
        vm.global,
        "cancelAnimationFrame",
        global_cancel_animation_frame,
    );
}

/// Allocates a new pending `Promise` object.
pub fn new_pending_promise(vm: &mut Vm) -> ObjId {
    vm.heap.alloc(
        Some(vm.promise_proto),
        ObjectPayload::Promise(PromiseState::Pending {
            reactions: Vec::new(),
        }),
    )
}

/// Returns `true` if `val` is a `Promise` object on the heap.
#[must_use]
pub fn is_promise(vm: &Vm, val: JsVal) -> Option<ObjId> {
    let oid = val.as_obj()?;
    matches!(vm.heap.get(oid)?.payload, ObjectPayload::Promise(_)).then_some(oid)
}

/// Wraps any `JsVal` into a `Promise` (returning it unchanged if already a `Promise`).
pub fn promise_resolve_value(vm: &mut Vm, val: JsVal) -> ObjId {
    if let Some(pid) = is_promise(vm, val) {
        return pid;
    }
    vm.heap.alloc(
        Some(vm.promise_proto),
        ObjectPayload::Promise(PromiseState::Fulfilled(val)),
    )
}

/// Resolves `promise_id` with `value` (adopting inner promises automatically).
pub fn resolve_promise(vm: &mut Vm, promise_id: ObjId, value: JsVal) {
    if value.as_obj() == Some(promise_id) {
        let err = vm.vm_error_to_js_val(&VmError::TypeError(String::from(
            "Chaining cycle detected for promise",
        )));
        reject_promise(vm, promise_id, err);
        return;
    }

    // If resolving with another Promise, chain onto its settlement
    if let Some(inner_pid) = is_promise(vm, value) {
        let on_ok = vm.heap.alloc_host_closure(
            Some(vm.function_proto),
            "promise_adopt_resolve",
            vec![promise_id],
            Rc::new(move |vm, _this, args| {
                let v = args.first().copied().unwrap_or(JsVal::UNDEFINED);
                resolve_promise(vm, promise_id, v);
                Ok(JsVal::UNDEFINED)
            }),
        );
        let on_err = vm.heap.alloc_host_closure(
            Some(vm.function_proto),
            "promise_adopt_reject",
            vec![promise_id],
            Rc::new(move |vm, _this, args| {
                let r = args.first().copied().unwrap_or(JsVal::UNDEFINED);
                reject_promise(vm, promise_id, r);
                Ok(JsVal::UNDEFINED)
            }),
        );
        let _ = promise_then(
            vm,
            inner_pid,
            Some(JsVal::from_obj(on_ok)),
            Some(JsVal::from_obj(on_err)),
        );
        return;
    }

    let reactions = {
        let Some(obj) = vm.heap.get_mut(promise_id) else {
            return;
        };
        let ObjectPayload::Promise(state) = &mut obj.payload else {
            return;
        };
        if !matches!(state, PromiseState::Pending { .. }) {
            return;
        }
        let prev = std::mem::replace(state, PromiseState::Fulfilled(value));
        match prev {
            PromiseState::Pending { reactions } => reactions,
            _ => Vec::new(),
        }
    };

    for reaction in reactions {
        enqueue_reaction_microtask(vm, reaction, true, value);
    }
}

/// Rejects `promise_id` with `reason` and schedules all registered reactions on the microtask queue.
pub fn reject_promise(vm: &mut Vm, promise_id: ObjId, reason: JsVal) {
    let reactions = {
        let Some(obj) = vm.heap.get_mut(promise_id) else {
            return;
        };
        let ObjectPayload::Promise(state) = &mut obj.payload else {
            return;
        };
        if !matches!(state, PromiseState::Pending { .. }) {
            return;
        }
        let prev = std::mem::replace(state, PromiseState::Rejected(reason));
        match prev {
            PromiseState::Pending { reactions } => reactions,
            _ => Vec::new(),
        }
    };

    for reaction in reactions {
        enqueue_reaction_microtask(vm, reaction, false, reason);
    }
}

/// Attaches fulfillment/rejection reactions to `promise_id` and returns a derived `Promise`.
pub fn promise_then(
    vm: &mut Vm,
    promise_id: ObjId,
    on_fulfilled: Option<JsVal>,
    on_rejected: Option<JsVal>,
) -> ObjId {
    let next_promise = new_pending_promise(vm);
    let reaction = PromiseReaction {
        on_fulfilled,
        on_rejected,
        next_promise,
    };

    let settled_state = match vm.heap.get_mut(promise_id).map(|o| &mut o.payload) {
        Some(ObjectPayload::Promise(PromiseState::Pending { reactions })) => {
            reactions.push(reaction);
            return next_promise;
        }
        Some(ObjectPayload::Promise(PromiseState::Fulfilled(v))) => Some((true, *v)),
        Some(ObjectPayload::Promise(PromiseState::Rejected(r))) => Some((false, *r)),
        _ => None,
    };

    if let Some((is_fulfilled, settled_val)) = settled_state {
        enqueue_reaction_microtask(vm, reaction, is_fulfilled, settled_val);
    }
    next_promise
}

fn enqueue_reaction_microtask(
    vm: &mut Vm,
    reaction: PromiseReaction,
    is_fulfilled: bool,
    settled_val: JsVal,
) {
    let mut kept = vec![reaction.next_promise];
    if let Some(o) = reaction.on_fulfilled.and_then(JsVal::as_obj) {
        kept.push(o);
    }
    if let Some(o) = reaction.on_rejected.and_then(JsVal::as_obj) {
        kept.push(o);
    }
    if let Some(o) = settled_val.as_obj() {
        kept.push(o);
    }

    let job_fn = vm.heap.alloc_host_closure(
        Some(vm.function_proto),
        "promise_reaction_job",
        kept,
        Rc::new(move |vm, _this, _args| {
            let handler = if is_fulfilled {
                reaction.on_fulfilled
            } else {
                reaction.on_rejected
            };
            match handler {
                Some(cb) => match vm.call_value(cb, JsVal::UNDEFINED, &[settled_val]) {
                    Ok(res) => resolve_promise(vm, reaction.next_promise, res),
                    Err(VmError::Thrown(thrown)) => {
                        reject_promise(vm, reaction.next_promise, thrown);
                    }
                    Err(other) => {
                        let js_err = vm.vm_error_to_js_val(&other);
                        reject_promise(vm, reaction.next_promise, js_err);
                    }
                },
                None => {
                    if is_fulfilled {
                        resolve_promise(vm, reaction.next_promise, settled_val);
                    } else {
                        reject_promise(vm, reaction.next_promise, settled_val);
                    }
                }
            }
            Ok(JsVal::UNDEFINED)
        }),
    );
    vm.event_loop
        .enqueue_microtask(JsVal::from_obj(job_fn), Vec::new());
}

fn is_callable(vm: &Vm, v: JsVal) -> bool {
    v.as_obj()
        .and_then(|o| vm.heap.get(o))
        .is_some_and(|h| matches!(h.payload, ObjectPayload::Function(_)))
}

// --- Promise built-in functions ---

fn promise_ctor(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let executor = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    if !is_callable(vm, executor) {
        return Err(VmError::TypeError(String::from(
            "Promise resolver is not a function",
        )));
    }
    let promise_id = new_pending_promise(vm);
    let settled = Rc::new(Cell::new(false));

    let settled_res = Rc::clone(&settled);
    let resolve_fn = vm.heap.alloc_host_closure(
        Some(vm.function_proto),
        "resolve",
        vec![promise_id],
        Rc::new(move |vm, _this, args| {
            if !settled_res.replace(true) {
                let v = args.first().copied().unwrap_or(JsVal::UNDEFINED);
                resolve_promise(vm, promise_id, v);
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    let settled_rej = Rc::clone(&settled);
    let reject_fn = vm.heap.alloc_host_closure(
        Some(vm.function_proto),
        "reject",
        vec![promise_id],
        Rc::new(move |vm, _this, args| {
            if !settled_rej.replace(true) {
                let r = args.first().copied().unwrap_or(JsVal::UNDEFINED);
                reject_promise(vm, promise_id, r);
            }
            Ok(JsVal::UNDEFINED)
        }),
    );

    if let Err(err) = vm.call_value(
        executor,
        JsVal::UNDEFINED,
        &[JsVal::from_obj(resolve_fn), JsVal::from_obj(reject_fn)],
    ) && !settled.replace(true)
    {
        let reason = match err {
            VmError::Thrown(v) => v,
            other => vm.vm_error_to_js_val(&other),
        };
        reject_promise(vm, promise_id, reason);
    }

    Ok(JsVal::from_obj(promise_id))
}

fn promise_proto_then(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(pid) = is_promise(vm, this) else {
        return Err(VmError::TypeError(String::from(
            "Promise.prototype.then called on non-Promise",
        )));
    };
    let on_fulfilled = args.first().copied().filter(|&v| is_callable(vm, v));
    let on_rejected = args.get(1).copied().filter(|&v| is_callable(vm, v));
    let next = promise_then(vm, pid, on_fulfilled, on_rejected);
    Ok(JsVal::from_obj(next))
}

fn promise_proto_catch(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(pid) = is_promise(vm, this) else {
        return Err(VmError::TypeError(String::from(
            "Promise.prototype.catch called on non-Promise",
        )));
    };
    let on_rejected = args.first().copied().filter(|&v| is_callable(vm, v));
    let next = promise_then(vm, pid, None, on_rejected);
    Ok(JsVal::from_obj(next))
}

fn promise_proto_finally(vm: &mut Vm, this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let Some(pid) = is_promise(vm, this) else {
        return Err(VmError::TypeError(String::from(
            "Promise.prototype.finally called on non-Promise",
        )));
    };
    let Some(on_finally) = args.first().copied().filter(|&v| is_callable(vm, v)) else {
        let next = promise_then(vm, pid, None, None);
        return Ok(JsVal::from_obj(next));
    };

    let kept_cb: Vec<ObjId> = on_finally.as_obj().into_iter().collect();
    let on_ok = vm.heap.alloc_host_closure(
        Some(vm.function_proto),
        "finally_fulfilled",
        kept_cb.clone(),
        Rc::new(move |vm, _this, args| {
            let val = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            let res = vm.call_value(on_finally, JsVal::UNDEFINED, &[])?;
            let p = promise_resolve_value(vm, res);
            let fwd = vm.heap.alloc_host_closure(
                Some(vm.function_proto),
                "finally_return_val",
                val.as_obj().into_iter().collect(),
                Rc::new(move |_vm, _this, _args| Ok(val)),
            );
            Ok(JsVal::from_obj(promise_then(
                vm,
                p,
                Some(JsVal::from_obj(fwd)),
                None,
            )))
        }),
    );

    let on_err = vm.heap.alloc_host_closure(
        Some(vm.function_proto),
        "finally_rejected",
        kept_cb,
        Rc::new(move |vm, _this, args| {
            let reason = args.first().copied().unwrap_or(JsVal::UNDEFINED);
            let res = vm.call_value(on_finally, JsVal::UNDEFINED, &[])?;
            let p = promise_resolve_value(vm, res);
            let rethrow = vm.heap.alloc_host_closure(
                Some(vm.function_proto),
                "finally_rethrow",
                reason.as_obj().into_iter().collect(),
                Rc::new(move |_vm, _this, _args| Err(VmError::Thrown(reason))),
            );
            Ok(JsVal::from_obj(promise_then(
                vm,
                p,
                Some(JsVal::from_obj(rethrow)),
                None,
            )))
        }),
    );

    let next = promise_then(
        vm,
        pid,
        Some(JsVal::from_obj(on_ok)),
        Some(JsVal::from_obj(on_err)),
    );
    Ok(JsVal::from_obj(next))
}

fn promise_static_resolve(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let v = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    Ok(JsVal::from_obj(promise_resolve_value(vm, v)))
}

fn promise_static_reject(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let reason = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let pid = vm.heap.alloc(
        Some(vm.promise_proto),
        ObjectPayload::Promise(PromiseState::Rejected(reason)),
    );
    Ok(JsVal::from_obj(pid))
}

fn promise_static_all(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let iter_val = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let items = vm.collect_iterable(iter_val)?;
    let out_promise = new_pending_promise(vm);
    if items.is_empty() {
        let empty = vm.heap.alloc_array(Some(vm.array_proto), Vec::new());
        resolve_promise(vm, out_promise, JsVal::from_obj(empty));
        return Ok(JsVal::from_obj(out_promise));
    }

    let total = items.len();
    let shared = Rc::new(RefCell::new((vec![JsVal::UNDEFINED; total], total, false)));

    for (idx, item) in items.into_iter().enumerate() {
        let p = promise_resolve_value(vm, item);
        let sh_ok = Rc::clone(&shared);
        let on_ok = vm.heap.alloc_host_closure(
            Some(vm.function_proto),
            "all_item_ok",
            vec![out_promise],
            Rc::new(move |vm, _this, args| {
                let val = args.first().copied().unwrap_or(JsVal::UNDEFINED);
                let finished = {
                    let mut st = sh_ok.borrow_mut();
                    if st.2 {
                        return Ok(JsVal::UNDEFINED);
                    }
                    st.0[idx] = val;
                    st.1 -= 1;
                    if st.1 == 0 {
                        st.2 = true;
                        Some(st.0.clone())
                    } else {
                        None
                    }
                };
                if let Some(vals) = finished {
                    let arr = vm.heap.alloc_array(Some(vm.array_proto), vals);
                    resolve_promise(vm, out_promise, JsVal::from_obj(arr));
                }
                Ok(JsVal::UNDEFINED)
            }),
        );

        let sh_err = Rc::clone(&shared);
        let on_err = vm.heap.alloc_host_closure(
            Some(vm.function_proto),
            "all_item_err",
            vec![out_promise],
            Rc::new(move |vm, _this, args| {
                let mut st = sh_err.borrow_mut();
                if !st.2 {
                    st.2 = true;
                    drop(st);
                    let reason = args.first().copied().unwrap_or(JsVal::UNDEFINED);
                    reject_promise(vm, out_promise, reason);
                }
                Ok(JsVal::UNDEFINED)
            }),
        );

        let _ = promise_then(
            vm,
            p,
            Some(JsVal::from_obj(on_ok)),
            Some(JsVal::from_obj(on_err)),
        );
    }

    Ok(JsVal::from_obj(out_promise))
}

fn promise_static_race(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let iter_val = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    let items = vm.collect_iterable(iter_val)?;
    let out_promise = new_pending_promise(vm);
    let settled = Rc::new(Cell::new(false));

    for item in items {
        let p = promise_resolve_value(vm, item);
        let st_ok = Rc::clone(&settled);
        let on_ok = vm.heap.alloc_host_closure(
            Some(vm.function_proto),
            "race_ok",
            vec![out_promise],
            Rc::new(move |vm, _this, args| {
                if !st_ok.replace(true) {
                    let v = args.first().copied().unwrap_or(JsVal::UNDEFINED);
                    resolve_promise(vm, out_promise, v);
                }
                Ok(JsVal::UNDEFINED)
            }),
        );
        let st_err = Rc::clone(&settled);
        let on_err = vm.heap.alloc_host_closure(
            Some(vm.function_proto),
            "race_err",
            vec![out_promise],
            Rc::new(move |vm, _this, args| {
                if !st_err.replace(true) {
                    let r = args.first().copied().unwrap_or(JsVal::UNDEFINED);
                    reject_promise(vm, out_promise, r);
                }
                Ok(JsVal::UNDEFINED)
            }),
        );
        let _ = promise_then(
            vm,
            p,
            Some(JsVal::from_obj(on_ok)),
            Some(JsVal::from_obj(on_err)),
        );
    }

    Ok(JsVal::from_obj(out_promise))
}

// --- Global Event Loop APIs ---

fn global_queue_microtask(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let cb = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    if !is_callable(vm, cb) {
        return Err(VmError::TypeError(String::from(
            "queueMicrotask callback is not a function",
        )));
    }
    vm.event_loop.enqueue_microtask(cb, Vec::new());
    Ok(JsVal::UNDEFINED)
}

fn global_set_timeout(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let cb = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    if !is_callable(vm, cb) {
        return Err(VmError::TypeError(String::from(
            "setTimeout callback is not a function",
        )));
    }
    let delay = args
        .get(1)
        .map_or(0_u64, |&v| vm.to_number(v).max(0.0) as u64);
    let extra = if args.len() > 2 {
        args[2..].to_vec()
    } else {
        Vec::new()
    };
    let id = vm.event_loop.schedule_timer(delay, None, cb, extra);
    Ok(JsVal::from_i32(id as i32))
}

fn global_set_interval(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    let cb = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    if !is_callable(vm, cb) {
        return Err(VmError::TypeError(String::from(
            "setInterval callback is not a function",
        )));
    }
    let delay = args
        .get(1)
        .map_or(0_u64, |&v| vm.to_number(v).max(0.0) as u64);
    let extra = if args.len() > 2 {
        args[2..].to_vec()
    } else {
        Vec::new()
    };
    let id = vm
        .event_loop
        .schedule_timer(delay, Some(delay.max(1)), cb, extra);
    Ok(JsVal::from_i32(id as i32))
}

fn global_clear_timer(vm: &mut Vm, _this: JsVal, args: &[JsVal]) -> Result<JsVal, VmError> {
    if let Some(&v) = args.first()
        && let Some(id) = v.as_i32()
        && id > 0
    {
        vm.event_loop.cancel_timer(id as u32);
    }
    Ok(JsVal::UNDEFINED)
}

fn global_request_animation_frame(
    vm: &mut Vm,
    _this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, VmError> {
    let cb = args.first().copied().unwrap_or(JsVal::UNDEFINED);
    if !is_callable(vm, cb) {
        return Err(VmError::TypeError(String::from(
            "requestAnimationFrame callback is not a function",
        )));
    }
    let id = vm.event_loop.schedule_raf(cb);
    Ok(JsVal::from_i32(id as i32))
}

fn global_cancel_animation_frame(
    vm: &mut Vm,
    _this: JsVal,
    args: &[JsVal],
) -> Result<JsVal, VmError> {
    if let Some(&v) = args.first()
        && let Some(id) = v.as_i32()
        && id > 0
    {
        vm.event_loop.cancel_raf(id as u32);
    }
    Ok(JsVal::UNDEFINED)
}
