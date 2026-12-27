//! Managed JavaScript heap:
//! - Interned string table (`StrPool` -> `StrId(u32)`)
//! - Hidden Classes (`ShapeTable` -> `ShapeId(u32)`) + Monomorphic Inline Cache (`PropCache`)
//! - Mark-and-Sweep Garbage Collector with ephemeron pruning for `WeakMap` / `WeakSet`

use crate::bytecode::Chunk;
use crate::value::{JsVal, ObjId, ShapeId, StrId, SymbolId};
use regex::Regex;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use velo_dom::{DomRange, NodeId};

/// Interned string pool (`O(1)` key equality for object shapes and property access).
#[derive(Debug, Default)]
pub struct StrPool {
    values: Vec<String>,
    lookup: HashMap<String, StrId>,
}

impl StrPool {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn intern(&mut self, s: &str) -> StrId {
        if let Some(&id) = self.lookup.get(s) {
            return id;
        }
        let id = StrId(self.values.len() as u32);
        let owned = s.to_owned();
        self.values.push(owned.clone());
        self.lookup.insert(owned, id);
        id
    }

    #[must_use]
    pub fn get(&self, id: StrId) -> &str {
        self.values.get(id.0 as usize).map_or("", String::as_str)
    }

    #[must_use]
    pub fn find(&self, s: &str) -> Option<StrId> {
        self.lookup.get(s).copied()
    }
}

/// Hidden Class (`Shape`) mapping property keys (`StrId`) to compact dense slot offsets.
#[derive(Debug, Default, Clone)]
pub struct Shape {
    pub offsets: HashMap<StrId, u32>,
    pub order: Vec<StrId>,
    pub transitions: HashMap<StrId, ShapeId>,
}

/// Global Hidden Class transition tree shared across all heap objects.
#[derive(Debug)]
pub struct ShapeTable {
    shapes: Vec<Shape>,
}

impl Default for ShapeTable {
    fn default() -> Self {
        Self::new()
    }
}

impl ShapeTable {
    #[must_use]
    pub fn new() -> Self {
        Self {
            shapes: vec![Shape::default()],
        }
    }

    #[must_use]
    pub const fn empty_shape(&self) -> ShapeId {
        ShapeId(0)
    }

    #[must_use]
    pub fn slot_of(&self, shape: ShapeId, key: StrId) -> Option<u32> {
        self.shapes
            .get(shape.0 as usize)?
            .offsets
            .get(&key)
            .copied()
    }

    #[must_use]
    pub fn keys(&self, shape: ShapeId) -> &[StrId] {
        self.shapes
            .get(shape.0 as usize)
            .map_or(&[], |s| s.order.as_slice())
    }

    /// Transitions `shape` by adding `key`, reusing an existing child shape if present.
    pub fn transition(&mut self, shape: ShapeId, key: StrId) -> (ShapeId, u32) {
        if let Some(existing_slot) = self.slot_of(shape, key) {
            return (shape, existing_slot);
        }
        if let Some(&next_id) = self.shapes[shape.0 as usize].transitions.get(&key) {
            let slot = self.shapes[next_id.0 as usize].offsets[&key];
            return (next_id, slot);
        }
        let mut next = self.shapes[shape.0 as usize].clone();
        next.transitions.clear();
        let slot = next.order.len() as u32;
        next.offsets.insert(key, slot);
        next.order.push(key);
        let next_id = ShapeId(self.shapes.len() as u32);
        self.shapes.push(next);
        self.shapes[shape.0 as usize]
            .transitions
            .insert(key, next_id);
        (next_id, slot)
    }

    /// Creates a shape with `key` removed (used by `delete obj.prop`).
    pub fn delete_key(&mut self, shape: ShapeId, key: StrId) -> (ShapeId, Option<u32>) {
        let Some(removed_slot) = self.slot_of(shape, key) else {
            return (shape, None);
        };
        let remaining: Vec<StrId> = self.shapes[shape.0 as usize]
            .order
            .iter()
            .copied()
            .filter(|&k| k != key)
            .collect();
        let mut cur = ShapeId(0);
        for k in remaining {
            cur = self.transition(cur, k).0;
        }
        (cur, Some(removed_slot))
    }
}

/// Maximum distinct Hidden Class shapes tracked per Polymorphic Inline Cache (PIC) site
/// before transitioning to megamorphic generic lookup.
pub const PIC_CAPACITY: usize = 4;

/// Single `(shape -> slot)` entry inside a Polymorphic Inline Cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PicEntry {
    pub shape: ShapeId,
    pub slot: u32,
}

/// 4-entry Polymorphic Inline Cache (`PropCache`) with megamorphic fallback for fast
/// `GetProp` / `SetProp` across polymorphic object shapes.
#[derive(Debug, Clone, Copy, Default)]
pub struct PropCache {
    pub entries: [Option<PicEntry>; PIC_CAPACITY],
    pub len: u8,
    pub megamorphic: bool,
    pub hits: u64,
    pub misses: u64,
}

impl PropCache {
    #[must_use]
    pub fn lookup(&self, shape: ShapeId) -> Option<u32> {
        if self.megamorphic {
            return None;
        }
        for entry in self.entries.iter().take(usize::from(self.len)).flatten() {
            if entry.shape == shape {
                return Some(entry.slot);
            }
        }
        None
    }

    pub fn record(&mut self, shape: ShapeId, slot: u32) {
        if self.megamorphic {
            return;
        }
        for entry in self.entries.iter_mut().take(usize::from(self.len)) {
            if let Some(e) = entry
                && e.shape == shape
            {
                e.slot = slot;
                return;
            }
        }
        let idx = usize::from(self.len);
        if idx < PIC_CAPACITY {
            self.entries[idx] = Some(PicEntry { shape, slot });
            self.len += 1;
        } else {
            self.megamorphic = true;
        }
    }
}

/// Shared mutable upvalue cell for lexical closures.
#[derive(Debug, Clone)]
pub struct UpvalueCell {
    pub value: JsVal,
}

/// Rust-implemented native host/builtin function signature.
pub type NativeFn = fn(&mut crate::vm::Vm, JsVal, &[JsVal]) -> Result<JsVal, crate::vm::VmError>;

/// Stateful Rust host closure stored inside a JS function object (e.g. Promise resolve/reject).
pub type BoundHostFn =
    Rc<dyn Fn(&mut crate::vm::Vm, JsVal, &[JsVal]) -> Result<JsVal, crate::vm::VmError>>;

/// Callable payload attached to function/class objects.
#[derive(Clone)]
pub enum Callable {
    Closure {
        chunk: Rc<Chunk>,
        upvalues: Vec<ObjId>,
        super_proto: Option<ObjId>,
        is_arrow: bool,
        bound_this: Option<JsVal>,
    },
    Native {
        name: &'static str,
        func: NativeFn,
    },
    HostClosure {
        name: &'static str,
        func: BoundHostFn,
        kept_objs: Vec<ObjId>,
    },
}

impl std::fmt::Debug for Callable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closure { chunk, .. } => write!(f, "Closure({})", chunk.name),
            Self::Native { name, .. } => write!(f, "Native({name})"),
            Self::HostClosure { name, .. } => write!(f, "HostClosure({name})"),
        }
    }
}

/// Registered `.then(onFulfilled, onRejected)` reaction on a pending `Promise`.
#[derive(Debug, Clone, Copy)]
pub struct PromiseReaction {
    pub on_fulfilled: Option<JsVal>,
    pub on_rejected: Option<JsVal>,
    pub next_promise: ObjId,
}

/// Internal slot state of an ECMAScript `Promise`.
#[derive(Debug, Clone)]
pub enum PromiseState {
    Pending { reactions: Vec<PromiseReaction> },
    Fulfilled(JsVal),
    Rejected(JsVal),
}

/// Supported `TypedArray` element kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypedArrayKind {
    Uint8,
    Uint8Clamped,
    Uint16,
    Int32,
    Float32,
    Float64,
}

impl TypedArrayKind {
    #[must_use]
    pub const fn element_bytes(self) -> usize {
        match self {
            Self::Uint8 | Self::Uint8Clamped => 1,
            Self::Uint16 => 2,
            Self::Int32 | Self::Float32 => 4,
            Self::Float64 => 8,
        }
    }
}

/// Specialized internal slot storage for built-in object kinds.
#[derive(Debug)]
pub enum ObjectPayload {
    Plain,
    Array(Vec<JsVal>),
    Function(Callable),
    Upvalue(UpvalueCell),
    Map(Vec<(JsVal, JsVal)>),
    Set(Vec<JsVal>),
    WeakMap(Vec<(ObjId, JsVal)>),
    WeakSet(Vec<ObjId>),
    ArrayBuffer(Vec<u8>),
    /// Shared linear buffer backing `WebAssembly.Memory.buffer` zero-copy with JS TypedArrays.
    SharedArrayBuffer(Rc<RefCell<Vec<u8>>>),
    TypedArray {
        kind: TypedArrayKind,
        buffer: ObjId,
        byte_offset: usize,
        length: usize,
    },
    RegExp {
        pattern: String,
        flags: String,
        compiled: Regex,
        last_index: usize,
    },
    Promise(PromiseState),
    Proxy {
        target: ObjId,
        handler: ObjId,
    },
    DomDocument,
    DomNode(NodeId),
    DomStyle(NodeId),
    DomClassList(NodeId),
    MutationObserver(usize),
    ResizeObserver(usize),
    IntersectionObserver(usize),
    FormData(Vec<(String, String)>),
    DomRange(DomRange),
    DomSelection,
    DataTransfer(Vec<(String, String)>),
}

/// A single GC-managed heap object.
#[derive(Debug)]
pub struct HeapObject {
    pub shape: ShapeId,
    pub slots: Vec<JsVal>,
    pub proto: Option<ObjId>,
    pub payload: ObjectPayload,
}

/// Statistics returned by a Mark-and-Sweep GC cycle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GcStats {
    pub marked: usize,
    pub swept: usize,
    pub live: usize,
}

/// Arena heap with Hidden Classes, string interning, free-list reuse, and Mark-and-Sweep GC.
#[derive(Debug)]
pub struct Heap {
    pub strings: StrPool,
    pub shapes: ShapeTable,
    symbols: Vec<Option<String>>,
    cells: Vec<Option<HeapObject>>,
    free_list: Vec<u32>,
    live_count: usize,
    pub gc_threshold: usize,
}

impl Default for Heap {
    fn default() -> Self {
        Self::new()
    }
}

impl Heap {
    #[must_use]
    pub fn new() -> Self {
        Self {
            strings: StrPool::new(),
            shapes: ShapeTable::new(),
            symbols: Vec::new(),
            cells: Vec::new(),
            free_list: Vec::new(),
            live_count: 0,
            gc_threshold: 4096,
        }
    }

    pub fn alloc_symbol(&mut self, description: Option<String>) -> SymbolId {
        let id = SymbolId(self.symbols.len() as u32);
        self.symbols.push(description);
        id
    }

    #[must_use]
    pub fn symbol_desc(&self, id: SymbolId) -> Option<&str> {
        self.symbols.get(id.0 as usize)?.as_deref()
    }

    pub fn alloc_host_closure(
        &mut self,
        proto: Option<ObjId>,
        name: &'static str,
        kept_objs: Vec<ObjId>,
        func: BoundHostFn,
    ) -> ObjId {
        self.alloc(
            proto,
            ObjectPayload::Function(Callable::HostClosure {
                name,
                func,
                kept_objs,
            }),
        )
    }

    #[must_use]
    pub const fn live_objects(&self) -> usize {
        self.live_count
    }

    pub fn alloc(&mut self, proto: Option<ObjId>, payload: ObjectPayload) -> ObjId {
        let obj = HeapObject {
            shape: self.shapes.empty_shape(),
            slots: Vec::new(),
            proto,
            payload,
        };
        self.live_count += 1;
        if let Some(idx) = self.free_list.pop() {
            self.cells[idx as usize] = Some(obj);
            return ObjId(idx);
        }
        let id = ObjId(self.cells.len() as u32);
        self.cells.push(Some(obj));
        id
    }

    pub fn alloc_plain(&mut self, proto: Option<ObjId>) -> ObjId {
        self.alloc(proto, ObjectPayload::Plain)
    }

    pub fn alloc_array(&mut self, proto: Option<ObjId>, elems: Vec<JsVal>) -> ObjId {
        self.alloc(proto, ObjectPayload::Array(elems))
    }

    pub fn alloc_upvalue(&mut self, initial: JsVal) -> ObjId {
        self.alloc(None, ObjectPayload::Upvalue(UpvalueCell { value: initial }))
    }

    #[must_use]
    pub fn get(&self, id: ObjId) -> Option<&HeapObject> {
        self.cells.get(id.0 as usize)?.as_ref()
    }

    pub fn get_mut(&mut self, id: ObjId) -> Option<&mut HeapObject> {
        self.cells.get_mut(id.0 as usize)?.as_mut()
    }

    /// Reads own property using Hidden Class shape lookup (no prototype walk).
    #[must_use]
    pub fn get_own(&self, id: ObjId, key: StrId) -> Option<JsVal> {
        let obj = self.get(id)?;
        let slot = self.shapes.slot_of(obj.shape, key)?;
        obj.slots.get(slot as usize).copied()
    }

    /// Reads property with prototype chain traversal and optional Inline Cache acceleration.
    #[must_use]
    pub fn get_prop_ic(
        &self,
        id: ObjId,
        key: StrId,
        cache: Option<&mut PropCache>,
    ) -> Option<JsVal> {
        let obj = self.get(id)?;
        if let Some(ic) = cache {
            if let Some(slot) = ic.lookup(obj.shape) {
                ic.hits += 1;
                return obj.slots.get(slot as usize).copied();
            }
            ic.misses += 1;
            if let Some(slot) = self.shapes.slot_of(obj.shape, key) {
                ic.record(obj.shape, slot);
                return obj.slots.get(slot as usize).copied();
            }
        } else if let Some(slot) = self.shapes.slot_of(obj.shape, key) {
            return obj.slots.get(slot as usize).copied();
        }

        // Prototype chain walk (bounded to prevent malicious proto cycles)
        let mut cur = obj.proto;
        let mut depth = 0_u32;
        while let Some(pid) = cur {
            if depth > 64 {
                break;
            }
            depth += 1;
            let pobj = self.get(pid)?;
            if let Some(slot) = self.shapes.slot_of(pobj.shape, key) {
                return pobj.slots.get(slot as usize).copied();
            }
            cur = pobj.proto;
        }
        None
    }

    /// Sets own property, transitioning the object's Hidden Class shape if `key` is new.
    pub fn set_prop_ic(
        &mut self,
        id: ObjId,
        key: StrId,
        val: JsVal,
        cache: Option<&mut PropCache>,
    ) {
        let Some(cur_shape) = self.get(id).map(|o| o.shape) else {
            return;
        };

        if let Some(ic) = cache {
            if let Some(slot) = ic.lookup(cur_shape) {
                ic.hits += 1;
                if let Some(obj) = self.get_mut(id)
                    && let Some(slot_ref) = obj.slots.get_mut(slot as usize)
                {
                    *slot_ref = val;
                    return;
                }
            }
            ic.misses += 1;
            let (next_shape, slot) = self.shapes.transition(cur_shape, key);
            if let Some(obj) = self.get_mut(id) {
                obj.shape = next_shape;
                if (slot as usize) == obj.slots.len() {
                    obj.slots.push(val);
                } else if (slot as usize) < obj.slots.len() {
                    obj.slots[slot as usize] = val;
                }
            }
            ic.record(next_shape, slot);
            return;
        }

        let (next_shape, slot) = self.shapes.transition(cur_shape, key);
        if let Some(obj) = self.get_mut(id) {
            obj.shape = next_shape;
            if (slot as usize) == obj.slots.len() {
                obj.slots.push(val);
            } else if (slot as usize) < obj.slots.len() {
                obj.slots[slot as usize] = val;
            }
        }
    }

    /// Deletes an own property from `id`.
    pub fn delete_own(&mut self, id: ObjId, key: StrId) -> bool {
        let Some(cur_shape) = self.get(id).map(|o| o.shape) else {
            return false;
        };
        let (next_shape, removed_slot) = self.shapes.delete_key(cur_shape, key);
        if let Some(slot) = removed_slot
            && let Some(obj) = self.get_mut(id)
        {
            obj.shape = next_shape;
            if (slot as usize) < obj.slots.len() {
                let _ = obj.slots.remove(slot as usize);
            }
            return true;
        }
        false
    }

    /// Runs a full Mark-and-Sweep GC pass from `roots`, reclaiming cyclic garbage and
    /// pruning dead weak entries in `WeakMap` / `WeakSet`.
    pub fn collect_garbage(&mut self, roots: &[ObjId]) -> GcStats {
        let mut marked = vec![false; self.cells.len()];
        let mut worklist: VecDeque<ObjId> = VecDeque::new();

        for &r in roots {
            if let Some(slot) = marked.get_mut(r.0 as usize)
                && !*slot
                && self.cells[r.0 as usize].is_some()
            {
                *slot = true;
                worklist.push_back(r);
            }
        }

        // Iterative mark phase (stack-overflow safe even for deep graphs)
        while let Some(id) = worklist.pop_front() {
            let Some(obj) = self.cells[id.0 as usize].as_ref() else {
                continue;
            };
            let mut push_obj = |target: ObjId| {
                if let Some(slot) = marked.get_mut(target.0 as usize)
                    && !*slot
                    && self.cells[target.0 as usize].is_some()
                {
                    *slot = true;
                    worklist.push_back(target);
                }
            };

            if let Some(p) = obj.proto {
                push_obj(p);
            }
            for &v in &obj.slots {
                if let Some(child) = v.as_obj() {
                    push_obj(child);
                }
            }
            match &obj.payload {
                ObjectPayload::Array(elems) => {
                    for &v in elems {
                        if let Some(c) = v.as_obj() {
                            push_obj(c);
                        }
                    }
                }
                ObjectPayload::Function(Callable::Closure {
                    chunk,
                    upvalues,
                    super_proto,
                    bound_this,
                    ..
                }) => {
                    for &u in upvalues {
                        push_obj(u);
                    }
                    if let Some(sp) = super_proto {
                        push_obj(*sp);
                    }
                    if let Some(bt) = bound_this.and_then(JsVal::as_obj) {
                        push_obj(bt);
                    }
                    for &c in &chunk.constants {
                        if let Some(co) = c.as_obj() {
                            push_obj(co);
                        }
                    }
                }
                ObjectPayload::Upvalue(cell) => {
                    if let Some(c) = cell.value.as_obj() {
                        push_obj(c);
                    }
                }
                ObjectPayload::Map(entries) => {
                    for &(k, v) in entries {
                        if let Some(ko) = k.as_obj() {
                            push_obj(ko);
                        }
                        if let Some(vo) = v.as_obj() {
                            push_obj(vo);
                        }
                    }
                }
                ObjectPayload::Set(entries) => {
                    for &v in entries {
                        if let Some(vo) = v.as_obj() {
                            push_obj(vo);
                        }
                    }
                }
                ObjectPayload::TypedArray { buffer, .. } => {
                    push_obj(*buffer);
                }
                ObjectPayload::Function(Callable::HostClosure { kept_objs, .. }) => {
                    for &ko in kept_objs {
                        push_obj(ko);
                    }
                }
                ObjectPayload::Promise(state) => match state {
                    PromiseState::Pending { reactions } => {
                        for r in reactions {
                            if let Some(o) = r.on_fulfilled.and_then(JsVal::as_obj) {
                                push_obj(o);
                            }
                            if let Some(o) = r.on_rejected.and_then(JsVal::as_obj) {
                                push_obj(o);
                            }
                            push_obj(r.next_promise);
                        }
                    }
                    PromiseState::Fulfilled(v) | PromiseState::Rejected(v) => {
                        if let Some(o) = v.as_obj() {
                            push_obj(o);
                        }
                    }
                },
                ObjectPayload::Proxy { target, handler } => {
                    push_obj(*target);
                    push_obj(*handler);
                }
                // WeakMap / WeakSet keys are intentionally NOT strongly traced!
                ObjectPayload::Plain
                | ObjectPayload::Function(Callable::Native { .. })
                | ObjectPayload::WeakMap(_)
                | ObjectPayload::WeakSet(_)
                | ObjectPayload::ArrayBuffer(_)
                | ObjectPayload::SharedArrayBuffer(_)
                | ObjectPayload::RegExp { .. }
                | ObjectPayload::DomDocument
                | ObjectPayload::DomNode(_)
                | ObjectPayload::DomStyle(_)
                | ObjectPayload::DomClassList(_)
                | ObjectPayload::MutationObserver(_)
                | ObjectPayload::ResizeObserver(_)
                | ObjectPayload::IntersectionObserver(_)
                | ObjectPayload::FormData(_)
                | ObjectPayload::DomRange(_)
                | ObjectPayload::DomSelection
                | ObjectPayload::DataTransfer(_) => {}
            }
        }

        // Ephemeron pass: for live WeakMaps, if a key IS marked, mark its value too
        let mut ephem_queue: VecDeque<ObjId> = VecDeque::new();
        for (idx, cell) in self.cells.iter().enumerate() {
            if marked[idx]
                && let Some(obj) = cell
                && let ObjectPayload::WeakMap(entries) = &obj.payload
            {
                for &(k, v) in entries {
                    if marked.get(k.0 as usize).copied().unwrap_or(false)
                        && let Some(vo) = v.as_obj()
                        && let Some(slot) = marked.get_mut(vo.0 as usize)
                        && !*slot
                    {
                        *slot = true;
                        ephem_queue.push_back(vo);
                    }
                }
            }
        }
        while let Some(id) = ephem_queue.pop_front() {
            if let Some(obj) = self.cells[id.0 as usize].as_ref() {
                for &v in &obj.slots {
                    if let Some(c) = v.as_obj()
                        && let Some(slot) = marked.get_mut(c.0 as usize)
                        && !*slot
                    {
                        *slot = true;
                        ephem_queue.push_back(c);
                    }
                }
            }
        }

        // Prune dead keys from live WeakMaps & WeakSets
        for (idx, cell) in self.cells.iter_mut().enumerate() {
            if !marked[idx] {
                continue;
            }
            if let Some(obj) = cell {
                match &mut obj.payload {
                    ObjectPayload::WeakMap(entries) => {
                        entries
                            .retain(|&(k, _)| marked.get(k.0 as usize).copied().unwrap_or(false));
                    }
                    ObjectPayload::WeakSet(entries) => {
                        entries.retain(|&k| marked.get(k.0 as usize).copied().unwrap_or(false));
                    }
                    _ => {}
                }
            }
        }

        // Sweep phase
        let mut marked_count = 0_usize;
        let mut swept_count = 0_usize;
        for (idx, cell) in self.cells.iter_mut().enumerate() {
            if cell.is_some() {
                if marked[idx] {
                    marked_count += 1;
                } else {
                    *cell = None;
                    self.free_list.push(idx as u32);
                    swept_count += 1;
                }
            }
        }
        self.live_count = marked_count;
        self.gc_threshold = (marked_count * 2).max(4096);

        GcStats {
            marked: marked_count,
            swept: swept_count,
            live: marked_count,
        }
    }
}
