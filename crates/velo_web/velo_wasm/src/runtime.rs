//! WebAssembly 2.0 execution engine supporting multi-value control flow,
//! bulk memory, reference types, SIMD128, imports/exports, and re-entrant host calls.

use crate::memory::{WasmGlobal, WasmMemory, WasmTable};
use crate::module::{
    BlockSig, CompiledFunc, ConvOp, ExportKind, F32BinOp, F32UnOp, F64BinOp, F64UnOp, I32BinOp,
    I32UnOp, I64BinOp, I64UnOp, ImportKind, InitExpr, Instr, LoadOp, SegmentMode, SimdOp, StoreOp,
    WasmModule,
};
use crate::types::{FuncType, WasmError, WasmVal};
use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

const MAX_CALL_DEPTH: usize = 256;

/// Host function callback invoked by Wasm imports; receives opaque caller context (e.g. `&mut velo_js::Vm`).
pub type HostFuncCallback = Rc<dyn Fn(&[WasmVal], &mut dyn Any) -> Result<Vec<WasmVal>, WasmError>>;

/// Imported entity supplied to `WasmInstance::instantiate`.
#[derive(Clone)]
pub enum ExternVal {
    Func {
        ty: FuncType,
        callback: HostFuncCallback,
    },
    Memory(WasmMemory),
    Table(WasmTable),
    Global(WasmGlobal),
}

/// Collection of imported bindings keyed by `(module, name)`.
#[derive(Default, Clone)]
pub struct Imports {
    entries: HashMap<(String, String), ExternVal>,
}

impl Imports {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, module: impl Into<String>, name: impl Into<String>, val: ExternVal) {
        self.entries.insert((module.into(), name.into()), val);
    }

    #[must_use]
    pub fn get(&self, module: &str, name: &str) -> Option<&ExternVal> {
        self.entries.get(&(module.to_owned(), name.to_owned()))
    }
}

#[derive(Clone)]
enum FuncSlot {
    Host {
        type_idx: u32,
        callback: HostFuncCallback,
    },
    Defined {
        type_idx: u32,
        func_idx: usize,
    },
}

/// Exported item resolved on a live `WasmInstance`.
#[derive(Clone)]
pub enum ExportItem {
    Func(u32),
    Memory(WasmMemory),
    Table(WasmTable),
    Global(WasmGlobal),
}

/// Live WebAssembly 2.0 module instance.
pub struct WasmInstance {
    pub module: Rc<WasmModule>,
    funcs: Vec<FuncSlot>,
    pub memories: Vec<WasmMemory>,
    pub tables: Vec<WasmTable>,
    pub globals: Vec<WasmGlobal>,
    data_segments: RefCell<Vec<Option<Vec<u8>>>>,
    elem_segments: RefCell<Vec<Option<Vec<WasmVal>>>>,
    exports: HashMap<String, ExportItem>,
}

impl WasmInstance {
    /// Instantiates a compiled `WasmModule` with `imports`, initializing tables, memories,
    /// and running the optional `start` function.
    pub fn instantiate(
        module: Rc<WasmModule>,
        imports: &Imports,
        ctx: &mut dyn Any,
    ) -> Result<Rc<Self>, WasmError> {
        let mut funcs = Vec::new();
        let mut memories = Vec::new();
        let mut tables = Vec::new();
        let mut globals = Vec::new();

        for imp in &module.imports {
            let ext = imports.get(&imp.module, &imp.name).ok_or_else(|| {
                WasmError::Link(format!("missing import `{}.{}`", imp.module, imp.name))
            })?;
            match (&imp.kind, ext) {
                (ImportKind::Func(type_idx), ExternVal::Func { ty, callback }) => {
                    let expected = module
                        .types
                        .get(*type_idx as usize)
                        .ok_or_else(|| WasmError::Link(String::from("invalid import func type")))?;
                    if !ty.params.is_empty() && ty != expected {
                        return Err(WasmError::Link(format!(
                            "import `{}.{}` signature mismatch",
                            imp.module, imp.name
                        )));
                    }
                    funcs.push(FuncSlot::Host {
                        type_idx: *type_idx,
                        callback: Rc::clone(callback),
                    });
                }
                (ImportKind::Memory(mty), ExternVal::Memory(mem)) => {
                    if mem.pages() < mty.limits.initial {
                        return Err(WasmError::Link(format!(
                            "imported memory `{}.{}` too small",
                            imp.module, imp.name
                        )));
                    }
                    memories.push(mem.clone());
                }
                (ImportKind::Table(tty), ExternVal::Table(tbl)) => {
                    if tbl.elem_type != tty.elem_type || tbl.size() < tty.limits.initial {
                        return Err(WasmError::Link(format!(
                            "imported table `{}.{}` incompatible",
                            imp.module, imp.name
                        )));
                    }
                    tables.push(tbl.clone());
                }
                (ImportKind::Global(gty), ExternVal::Global(glob)) => {
                    if glob.ty != *gty {
                        return Err(WasmError::Link(format!(
                            "imported global `{}.{}` type/mutability mismatch",
                            imp.module, imp.name
                        )));
                    }
                    globals.push(glob.clone());
                }
                _ => {
                    return Err(WasmError::Link(format!(
                        "import `{}.{}` kind mismatch",
                        imp.module, imp.name
                    )));
                }
            }
        }

        for (i, func) in module.functions.iter().enumerate() {
            funcs.push(FuncSlot::Defined {
                type_idx: func.type_idx,
                func_idx: i,
            });
        }
        for &mty in &module.memories {
            memories.push(WasmMemory::new(mty)?);
        }
        for &tty in &module.tables {
            tables.push(WasmTable::new(tty, tty.elem_type.default_val())?);
        }
        for gdef in &module.globals {
            let init_val = eval_init_expr(&gdef.init, &globals)?;
            globals.push(WasmGlobal::new(gdef.ty, init_val));
        }

        // Element segments
        let mut elem_segments = Vec::with_capacity(module.elements.len());
        for seg in &module.elements {
            let mut vals = Vec::with_capacity(seg.items.len());
            for expr in &seg.items {
                vals.push(eval_init_expr(expr, &globals)?);
            }
            match &seg.mode {
                SegmentMode::Active { index, offset } => {
                    let off = eval_init_expr(offset, &globals)?.as_i32()? as u32;
                    let tbl = tables
                        .get(*index as usize)
                        .ok_or(WasmError::TableOutOfBounds)?;
                    for (i, &v) in vals.iter().enumerate() {
                        let dst = off
                            .checked_add(i as u32)
                            .ok_or(WasmError::TableOutOfBounds)?;
                        tbl.set(dst, v)?;
                    }
                    elem_segments.push(None);
                }
                SegmentMode::Passive => elem_segments.push(Some(vals)),
                SegmentMode::Declarative => elem_segments.push(None),
            }
        }

        // Data segments
        let mut data_segments = Vec::with_capacity(module.data_segments.len());
        for seg in &module.data_segments {
            match &seg.mode {
                SegmentMode::Active { index, offset } => {
                    let off = eval_init_expr(offset, &globals)?.as_i32()? as u32;
                    let mem = memories
                        .get(*index as usize)
                        .ok_or(WasmError::MemoryOutOfBounds)?;
                    mem.store_slice(off, 0, &seg.bytes)?;
                    data_segments.push(None);
                }
                SegmentMode::Passive => data_segments.push(Some(seg.bytes.clone())),
                SegmentMode::Declarative => data_segments.push(None),
            }
        }

        let mut exports = HashMap::new();
        for exp in &module.exports {
            let item = match exp.kind {
                ExportKind::Func => ExportItem::Func(exp.index),
                ExportKind::Memory => ExportItem::Memory(
                    memories
                        .get(exp.index as usize)
                        .ok_or_else(|| WasmError::Link(String::from("bad memory export")))?
                        .clone(),
                ),
                ExportKind::Table => ExportItem::Table(
                    tables
                        .get(exp.index as usize)
                        .ok_or_else(|| WasmError::Link(String::from("bad table export")))?
                        .clone(),
                ),
                ExportKind::Global => ExportItem::Global(
                    globals
                        .get(exp.index as usize)
                        .ok_or_else(|| WasmError::Link(String::from("bad global export")))?
                        .clone(),
                ),
            };
            exports.insert(exp.name.clone(), item);
        }

        let inst = Rc::new(Self {
            module,
            funcs,
            memories,
            tables,
            globals,
            data_segments: RefCell::new(data_segments),
            elem_segments: RefCell::new(elem_segments),
            exports,
        });

        if let Some(start_idx) = inst.module.start_func {
            let _ = inst.call_func_index(start_idx, &[], ctx, 0)?;
        }
        Ok(inst)
    }

    #[must_use]
    pub fn export(&self, name: &str) -> Option<&ExportItem> {
        self.exports.get(name)
    }

    #[must_use]
    pub fn func_type(&self, func_idx: u32) -> Option<&FuncType> {
        let slot = self.funcs.get(func_idx as usize)?;
        let ty_idx = match slot {
            FuncSlot::Host { type_idx, .. } | FuncSlot::Defined { type_idx, .. } => *type_idx,
        };
        self.module.types.get(ty_idx as usize)
    }

    /// Calls an exported function by name without extra host context.
    pub fn call(&self, name: &str, args: &[WasmVal]) -> Result<Vec<WasmVal>, WasmError> {
        let mut dummy = ();
        self.call_with_ctx(name, args, &mut dummy)
    }

    /// Calls an exported function by name, forwarding `ctx` to any imported host functions.
    pub fn call_with_ctx(
        &self,
        name: &str,
        args: &[WasmVal],
        ctx: &mut dyn Any,
    ) -> Result<Vec<WasmVal>, WasmError> {
        let Some(ExportItem::Func(func_idx)) = self.exports.get(name) else {
            return Err(WasmError::Link(format!(
                "export `{name}` is not a function"
            )));
        };
        self.call_func_index(*func_idx, args, ctx, 0)
    }

    /// Calls a function by index in the instance's function index space.
    pub fn call_func_index(
        &self,
        func_idx: u32,
        args: &[WasmVal],
        ctx: &mut dyn Any,
        depth: usize,
    ) -> Result<Vec<WasmVal>, WasmError> {
        if depth >= MAX_CALL_DEPTH {
            return Err(WasmError::StackOverflow);
        }
        let slot = self
            .funcs
            .get(func_idx as usize)
            .ok_or_else(|| WasmError::Trap(format!("invalid function index {func_idx}")))?;
        match slot {
            FuncSlot::Host { callback, .. } => callback(args, ctx),
            FuncSlot::Defined { type_idx, func_idx } => {
                let func = &self.module.functions[*func_idx];
                let sig = &self.module.types[*type_idx as usize];
                self.exec_defined(func, sig, args, ctx, depth + 1)
            }
        }
    }

    fn block_arities(&self, sig: BlockSig) -> (usize, usize) {
        match sig {
            BlockSig::Empty => (0, 0),
            BlockSig::Val(_) => (0, 1),
            BlockSig::FuncType(idx) => {
                let ft = &self.module.types[idx as usize];
                (ft.params.len(), ft.results.len())
            }
        }
    }

    fn exec_defined(
        &self,
        func: &CompiledFunc,
        sig: &FuncType,
        args: &[WasmVal],
        ctx: &mut dyn Any,
        depth: usize,
    ) -> Result<Vec<WasmVal>, WasmError> {
        let mut locals = Vec::with_capacity(sig.params.len() + func.locals.len());
        for (i, &pty) in sig.params.iter().enumerate() {
            locals.push(args.get(i).copied().unwrap_or_else(|| pty.default_val()));
        }
        for &lty in &func.locals {
            locals.push(lty.default_val());
        }

        let mut stack: Vec<WasmVal> = Vec::with_capacity(64);
        let mut labels: Vec<Label> = vec![Label {
            is_loop: false,
            branch_arity: sig.results.len(),
            stack_base: 0,
            start_pc: 0,
            end_pc: func.ops.len().saturating_sub(1),
        }];

        let mut pc = 0usize;
        while pc < func.ops.len() {
            match &func.ops[pc] {
                Instr::Unreachable => return Err(WasmError::Unreachable),
                Instr::Nop => {}
                Instr::Block { sig, end_pc } => {
                    let (p, r) = self.block_arities(*sig);
                    labels.push(Label {
                        is_loop: false,
                        branch_arity: r,
                        stack_base: stack.len().saturating_sub(p),
                        start_pc: pc,
                        end_pc: *end_pc,
                    });
                }
                Instr::Loop { sig, end_pc } => {
                    let (p, _) = self.block_arities(*sig);
                    labels.push(Label {
                        is_loop: true,
                        branch_arity: p,
                        stack_base: stack.len().saturating_sub(p),
                        start_pc: pc,
                        end_pc: *end_pc,
                    });
                }
                Instr::If {
                    sig,
                    else_pc,
                    end_pc,
                } => {
                    let cond = pop_val(&mut stack)?.as_i32()?;
                    let (p, r) = self.block_arities(*sig);
                    if cond != 0 {
                        labels.push(Label {
                            is_loop: false,
                            branch_arity: r,
                            stack_base: stack.len().saturating_sub(p),
                            start_pc: pc,
                            end_pc: *end_pc,
                        });
                    } else if let Some(ep) = else_pc {
                        labels.push(Label {
                            is_loop: false,
                            branch_arity: r,
                            stack_base: stack.len().saturating_sub(p),
                            start_pc: *ep,
                            end_pc: *end_pc,
                        });
                        pc = *ep;
                    } else {
                        pc = *end_pc;
                    }
                }
                Instr::Else { end_pc } => {
                    let _ = labels.pop();
                    pc = *end_pc;
                }
                Instr::End => {
                    let _ = labels.pop();
                    if labels.is_empty() {
                        break;
                    }
                }
                Instr::Br(rel_depth) => {
                    if let Some(next_pc) = perform_branch(&mut stack, &mut labels, *rel_depth)? {
                        pc = next_pc;
                        continue;
                    }
                    break;
                }
                Instr::BrIf(rel_depth) => {
                    let cond = pop_val(&mut stack)?.as_i32()?;
                    if cond != 0 {
                        if let Some(next_pc) = perform_branch(&mut stack, &mut labels, *rel_depth)?
                        {
                            pc = next_pc;
                            continue;
                        }
                        break;
                    }
                }
                Instr::BrTable { targets, default } => {
                    let idx = pop_val(&mut stack)?.as_i32()? as u32;
                    let rel_depth = targets.get(idx as usize).copied().unwrap_or(*default);
                    if let Some(next_pc) = perform_branch(&mut stack, &mut labels, rel_depth)? {
                        pc = next_pc;
                        continue;
                    }
                    break;
                }
                Instr::Return => {
                    let n = sig.results.len();
                    let keep_from = stack.len().saturating_sub(n);
                    return Ok(stack[keep_from..].to_vec());
                }
                Instr::Call(callee_idx) => {
                    let callee_sig = self
                        .func_type(*callee_idx)
                        .ok_or_else(|| WasmError::Trap(String::from("bad callee")))?
                        .clone();
                    let n_params = callee_sig.params.len();
                    let start = stack.len().saturating_sub(n_params);
                    let call_args: Vec<WasmVal> = stack.drain(start..).collect();
                    let results = self.call_func_index(*callee_idx, &call_args, ctx, depth)?;
                    stack.extend(results);
                }
                Instr::CallIndirect {
                    type_idx,
                    table_idx,
                } => {
                    let elem_idx = pop_val(&mut stack)?.as_i32()? as u32;
                    let tbl = self
                        .tables
                        .get(*table_idx as usize)
                        .ok_or(WasmError::TableOutOfBounds)?;
                    let WasmVal::FuncRef(Some(callee_idx)) = tbl.get(elem_idx)? else {
                        return Err(WasmError::IndirectCallMismatch);
                    };
                    let expected = &self.module.types[*type_idx as usize];
                    let actual = self
                        .func_type(callee_idx)
                        .ok_or(WasmError::IndirectCallMismatch)?;
                    if actual != expected {
                        return Err(WasmError::IndirectCallMismatch);
                    }
                    let n_params = expected.params.len();
                    let start = stack.len().saturating_sub(n_params);
                    let call_args: Vec<WasmVal> = stack.drain(start..).collect();
                    let results = self.call_func_index(callee_idx, &call_args, ctx, depth)?;
                    stack.extend(results);
                }
                Instr::Drop => {
                    let _ = pop_val(&mut stack)?;
                }
                Instr::Select => {
                    let cond = pop_val(&mut stack)?.as_i32()?;
                    let v2 = pop_val(&mut stack)?;
                    let v1 = pop_val(&mut stack)?;
                    stack.push(if cond != 0 { v1 } else { v2 });
                }
                Instr::LocalGet(idx) => {
                    stack.push(locals[*idx as usize]);
                }
                Instr::LocalSet(idx) => {
                    locals[*idx as usize] = pop_val(&mut stack)?;
                }
                Instr::LocalTee(idx) => {
                    let v = *stack
                        .last()
                        .ok_or_else(|| WasmError::Trap(String::from("stack underflow")))?;
                    locals[*idx as usize] = v;
                }
                Instr::GlobalGet(idx) => {
                    stack.push(self.globals[*idx as usize].get());
                }
                Instr::GlobalSet(idx) => {
                    let v = pop_val(&mut stack)?;
                    self.globals[*idx as usize].set(v)?;
                }
                Instr::RefNull(vt) => stack.push(vt.default_val()),
                Instr::RefIsNull => {
                    let is_null = matches!(
                        pop_val(&mut stack)?,
                        WasmVal::FuncRef(None) | WasmVal::ExternRef(None)
                    );
                    stack.push(WasmVal::I32(i32::from(is_null)));
                }
                Instr::RefFunc(idx) => stack.push(WasmVal::FuncRef(Some(*idx))),
                Instr::TableGet(tidx) => {
                    let i = pop_val(&mut stack)?.as_i32()? as u32;
                    stack.push(self.tables[*tidx as usize].get(i)?);
                }
                Instr::TableSet(tidx) => {
                    let v = pop_val(&mut stack)?;
                    let i = pop_val(&mut stack)?.as_i32()? as u32;
                    self.tables[*tidx as usize].set(i, v)?;
                }
                Instr::TableSize(tidx) => {
                    stack.push(WasmVal::I32(self.tables[*tidx as usize].size() as i32));
                }
                Instr::TableGrow(tidx) => {
                    let n = pop_val(&mut stack)?.as_i32()? as u32;
                    let init = pop_val(&mut stack)?;
                    let old = self.tables[*tidx as usize].grow(n, init);
                    stack.push(WasmVal::I32(old));
                }
                Instr::TableFill(tidx) => {
                    let n = pop_val(&mut stack)?.as_i32()? as u32;
                    let val = pop_val(&mut stack)?;
                    let dst = pop_val(&mut stack)?.as_i32()? as u32;
                    self.tables[*tidx as usize].fill(dst, val, n)?;
                }
                Instr::TableCopy { dst, src } => {
                    let n = pop_val(&mut stack)?.as_i32()? as u32;
                    let s = pop_val(&mut stack)?.as_i32()? as u32;
                    let d = pop_val(&mut stack)?.as_i32()? as u32;
                    self.tables[*dst as usize].copy_from(d, &self.tables[*src as usize], s, n)?;
                }
                Instr::TableInit { elem, table } => {
                    let n = pop_val(&mut stack)?.as_i32()? as u32;
                    let s = pop_val(&mut stack)?.as_i32()? as u32;
                    let d = pop_val(&mut stack)?.as_i32()? as u32;
                    let segs = self.elem_segments.borrow();
                    let items = segs
                        .get(*elem as usize)
                        .and_then(Option::as_deref)
                        .unwrap_or(&[]);
                    let src_end = (s as usize)
                        .checked_add(n as usize)
                        .ok_or(WasmError::TableOutOfBounds)?;
                    if src_end > items.len() {
                        return Err(WasmError::TableOutOfBounds);
                    }
                    let tbl = &self.tables[*table as usize];
                    for i in 0..(n as usize) {
                        tbl.set(d + i as u32, items[s as usize + i])?;
                    }
                }
                Instr::ElemDrop(eidx) => {
                    if let Some(slot) = self.elem_segments.borrow_mut().get_mut(*eidx as usize) {
                        *slot = None;
                    }
                }
                Instr::Load { op, offset } => {
                    let base = pop_val(&mut stack)?.as_i32()? as u32;
                    let mem = self.memories.first().ok_or(WasmError::MemoryOutOfBounds)?;
                    stack.push(exec_load(mem, *op, base, *offset)?);
                }
                Instr::Store { op, offset } => {
                    let val = pop_val(&mut stack)?;
                    let base = pop_val(&mut stack)?.as_i32()? as u32;
                    let mem = self.memories.first().ok_or(WasmError::MemoryOutOfBounds)?;
                    exec_store(mem, *op, base, *offset, val)?;
                }
                Instr::MemorySize => {
                    let mem = self.memories.first().ok_or(WasmError::MemoryOutOfBounds)?;
                    stack.push(WasmVal::I32(mem.pages() as i32));
                }
                Instr::MemoryGrow => {
                    let delta = pop_val(&mut stack)?.as_i32()? as u32;
                    let mem = self.memories.first().ok_or(WasmError::MemoryOutOfBounds)?;
                    stack.push(WasmVal::I32(mem.grow(delta)));
                }
                Instr::MemoryCopy => {
                    let len = pop_val(&mut stack)?.as_i32()? as u32;
                    let src = pop_val(&mut stack)?.as_i32()? as u32;
                    let dst = pop_val(&mut stack)?.as_i32()? as u32;
                    let mem = self.memories.first().ok_or(WasmError::MemoryOutOfBounds)?;
                    mem.copy(dst, src, len)?;
                }
                Instr::MemoryFill => {
                    let len = pop_val(&mut stack)?.as_i32()? as u32;
                    let val = pop_val(&mut stack)?.as_i32()? as u8;
                    let dst = pop_val(&mut stack)?.as_i32()? as u32;
                    let mem = self.memories.first().ok_or(WasmError::MemoryOutOfBounds)?;
                    mem.fill(dst, val, len)?;
                }
                Instr::MemoryInit(didx) => {
                    let len = pop_val(&mut stack)?.as_i32()? as u32;
                    let src = pop_val(&mut stack)?.as_i32()? as u32;
                    let dst = pop_val(&mut stack)?.as_i32()? as u32;
                    let mem = self.memories.first().ok_or(WasmError::MemoryOutOfBounds)?;
                    let segs = self.data_segments.borrow();
                    let data = segs
                        .get(*didx as usize)
                        .and_then(Option::as_deref)
                        .unwrap_or(&[]);
                    mem.init(dst, data, src, len)?;
                }
                Instr::DataDrop(didx) => {
                    if let Some(slot) = self.data_segments.borrow_mut().get_mut(*didx as usize) {
                        *slot = None;
                    }
                }
                Instr::I32Const(v) => stack.push(WasmVal::I32(*v)),
                Instr::I64Const(v) => stack.push(WasmVal::I64(*v)),
                Instr::F32Const(v) => stack.push(WasmVal::F32(*v)),
                Instr::F64Const(v) => stack.push(WasmVal::F64(*v)),
                Instr::V128Const(v) => stack.push(WasmVal::V128(*v)),
                Instr::I32Un(op) => {
                    let a = pop_val(&mut stack)?.as_i32()?;
                    stack.push(WasmVal::I32(exec_i32_un(*op, a)));
                }
                Instr::I32Bin(op) => {
                    let b = pop_val(&mut stack)?.as_i32()?;
                    let a = pop_val(&mut stack)?.as_i32()?;
                    stack.push(WasmVal::I32(exec_i32_bin(*op, a, b)?));
                }
                Instr::I64Un(op) => {
                    let a = pop_val(&mut stack)?.as_i64()?;
                    stack.push(exec_i64_un(*op, a));
                }
                Instr::I64Bin(op) => {
                    let b = pop_val(&mut stack)?.as_i64()?;
                    let a = pop_val(&mut stack)?.as_i64()?;
                    stack.push(exec_i64_bin(*op, a, b)?);
                }
                Instr::F32Un(op) => {
                    let a = pop_val(&mut stack)?.as_f32()?;
                    stack.push(WasmVal::F32(exec_f32_un(*op, a)));
                }
                Instr::F32Bin(op) => {
                    let b = pop_val(&mut stack)?.as_f32()?;
                    let a = pop_val(&mut stack)?.as_f32()?;
                    stack.push(exec_f32_bin(*op, a, b));
                }
                Instr::F64Un(op) => {
                    let a = pop_val(&mut stack)?.as_f64()?;
                    stack.push(WasmVal::F64(exec_f64_un(*op, a)));
                }
                Instr::F64Bin(op) => {
                    let b = pop_val(&mut stack)?.as_f64()?;
                    let a = pop_val(&mut stack)?.as_f64()?;
                    stack.push(exec_f64_bin(*op, a, b));
                }
                Instr::Conv(op) => {
                    let v = pop_val(&mut stack)?;
                    stack.push(exec_conv(*op, v)?);
                }
                Instr::Simd(op) => {
                    exec_simd(*op, &mut stack)?;
                }
            }
            pc += 1;
        }

        let n = sig.results.len();
        let keep_from = stack.len().saturating_sub(n);
        Ok(stack[keep_from..].to_vec())
    }
}

#[derive(Debug, Clone, Copy)]
struct Label {
    is_loop: bool,
    branch_arity: usize,
    stack_base: usize,
    start_pc: usize,
    end_pc: usize,
}

fn perform_branch(
    stack: &mut Vec<WasmVal>,
    labels: &mut Vec<Label>,
    rel_depth: u32,
) -> Result<Option<usize>, WasmError> {
    let depth = rel_depth as usize;
    if depth >= labels.len() {
        return Err(WasmError::Trap(String::from("branch depth out of range")));
    }
    let target_idx = labels.len() - 1 - depth;
    let target = labels[target_idx];

    let carry_start = stack.len().saturating_sub(target.branch_arity);
    let carried: Vec<WasmVal> = stack.drain(carry_start..).collect();
    stack.truncate(target.stack_base);
    stack.extend(carried);

    if target.is_loop {
        labels.truncate(target_idx + 1);
        Ok(Some(target.start_pc + 1))
    } else {
        labels.truncate(target_idx);
        if labels.is_empty() {
            Ok(None)
        } else {
            Ok(Some(target.end_pc + 1))
        }
    }
}

fn pop_val(stack: &mut Vec<WasmVal>) -> Result<WasmVal, WasmError> {
    stack
        .pop()
        .ok_or_else(|| WasmError::Trap(String::from("value stack underflow")))
}

fn eval_init_expr(expr: &InitExpr, globals: &[WasmGlobal]) -> Result<WasmVal, WasmError> {
    match expr {
        InitExpr::Const(v) => Ok(*v),
        InitExpr::GlobalGet(idx) => globals
            .get(*idx as usize)
            .map(WasmGlobal::get)
            .ok_or_else(|| WasmError::Link(format!("invalid global index {idx} in init expr"))),
    }
}

fn exec_load(mem: &WasmMemory, op: LoadOp, base: u32, offset: u64) -> Result<WasmVal, WasmError> {
    Ok(match op {
        LoadOp::I32 => WasmVal::I32(i32::from_le_bytes(mem.load_slice::<4>(base, offset)?)),
        LoadOp::I64 => WasmVal::I64(i64::from_le_bytes(mem.load_slice::<8>(base, offset)?)),
        LoadOp::F32 => WasmVal::F32(f32::from_le_bytes(mem.load_slice::<4>(base, offset)?)),
        LoadOp::F64 => WasmVal::F64(f64::from_le_bytes(mem.load_slice::<8>(base, offset)?)),
        LoadOp::I32Load8S => WasmVal::I32(i32::from(mem.load_slice::<1>(base, offset)?[0] as i8)),
        LoadOp::I32Load8U => WasmVal::I32(i32::from(mem.load_slice::<1>(base, offset)?[0])),
        LoadOp::I32Load16S => WasmVal::I32(i32::from(i16::from_le_bytes(
            mem.load_slice::<2>(base, offset)?,
        ))),
        LoadOp::I32Load16U => WasmVal::I32(i32::from(u16::from_le_bytes(
            mem.load_slice::<2>(base, offset)?,
        ))),
        LoadOp::I64Load8S => WasmVal::I64(i64::from(mem.load_slice::<1>(base, offset)?[0] as i8)),
        LoadOp::I64Load8U => WasmVal::I64(i64::from(mem.load_slice::<1>(base, offset)?[0])),
        LoadOp::I64Load16S => WasmVal::I64(i64::from(i16::from_le_bytes(
            mem.load_slice::<2>(base, offset)?,
        ))),
        LoadOp::I64Load16U => WasmVal::I64(i64::from(u16::from_le_bytes(
            mem.load_slice::<2>(base, offset)?,
        ))),
        LoadOp::I64Load32S => WasmVal::I64(i64::from(i32::from_le_bytes(
            mem.load_slice::<4>(base, offset)?,
        ))),
        LoadOp::I64Load32U => WasmVal::I64(i64::from(u32::from_le_bytes(
            mem.load_slice::<4>(base, offset)?,
        ))),
        LoadOp::V128 => WasmVal::V128(u128::from_le_bytes(mem.load_slice::<16>(base, offset)?)),
    })
}

fn exec_store(
    mem: &WasmMemory,
    op: StoreOp,
    base: u32,
    offset: u64,
    val: WasmVal,
) -> Result<(), WasmError> {
    match op {
        StoreOp::I32 => mem.store_slice(base, offset, &val.as_i32()?.to_le_bytes()),
        StoreOp::I64 => mem.store_slice(base, offset, &val.as_i64()?.to_le_bytes()),
        StoreOp::F32 => mem.store_slice(base, offset, &val.as_f32()?.to_le_bytes()),
        StoreOp::F64 => mem.store_slice(base, offset, &val.as_f64()?.to_le_bytes()),
        StoreOp::I32Store8 => mem.store_slice(base, offset, &[val.as_i32()? as u8]),
        StoreOp::I32Store16 => mem.store_slice(base, offset, &(val.as_i32()? as u16).to_le_bytes()),
        StoreOp::I64Store8 => mem.store_slice(base, offset, &[val.as_i64()? as u8]),
        StoreOp::I64Store16 => mem.store_slice(base, offset, &(val.as_i64()? as u16).to_le_bytes()),
        StoreOp::I64Store32 => mem.store_slice(base, offset, &(val.as_i64()? as u32).to_le_bytes()),
        StoreOp::V128 => mem.store_slice(base, offset, &val.as_v128()?.to_le_bytes()),
    }
}

fn exec_i32_un(op: I32UnOp, a: i32) -> i32 {
    match op {
        I32UnOp::Eqz => i32::from(a == 0),
        I32UnOp::Clz => a.leading_zeros() as i32,
        I32UnOp::Ctz => a.trailing_zeros() as i32,
        I32UnOp::Popcnt => a.count_ones() as i32,
        I32UnOp::Extend8S => i32::from(a as i8),
        I32UnOp::Extend16S => i32::from(a as i16),
    }
}

fn exec_i32_bin(op: I32BinOp, a: i32, b: i32) -> Result<i32, WasmError> {
    let ua = a as u32;
    let ub = b as u32;
    Ok(match op {
        I32BinOp::Eq => i32::from(a == b),
        I32BinOp::Ne => i32::from(a != b),
        I32BinOp::LtS => i32::from(a < b),
        I32BinOp::LtU => i32::from(ua < ub),
        I32BinOp::GtS => i32::from(a > b),
        I32BinOp::GtU => i32::from(ua > ub),
        I32BinOp::LeS => i32::from(a <= b),
        I32BinOp::LeU => i32::from(ua <= ub),
        I32BinOp::GeS => i32::from(a >= b),
        I32BinOp::GeU => i32::from(ua >= ub),
        I32BinOp::Add => a.wrapping_add(b),
        I32BinOp::Sub => a.wrapping_sub(b),
        I32BinOp::Mul => a.wrapping_mul(b),
        I32BinOp::DivS => {
            if b == 0 {
                return Err(WasmError::IntDivideByZero);
            }
            if a == i32::MIN && b == -1 {
                return Err(WasmError::IntOverflow);
            }
            a.wrapping_div(b)
        }
        I32BinOp::DivU => {
            if ub == 0 {
                return Err(WasmError::IntDivideByZero);
            }
            (ua / ub) as i32
        }
        I32BinOp::RemS => {
            if b == 0 {
                return Err(WasmError::IntDivideByZero);
            }
            if a == i32::MIN && b == -1 {
                0
            } else {
                a.wrapping_rem(b)
            }
        }
        I32BinOp::RemU => {
            if ub == 0 {
                return Err(WasmError::IntDivideByZero);
            }
            (ua % ub) as i32
        }
        I32BinOp::And => a & b,
        I32BinOp::Or => a | b,
        I32BinOp::Xor => a ^ b,
        I32BinOp::Shl => a.wrapping_shl(ub),
        I32BinOp::ShrS => a.wrapping_shr(ub),
        I32BinOp::ShrU => ua.wrapping_shr(ub) as i32,
        I32BinOp::Rotl => ua.rotate_left(ub & 31) as i32,
        I32BinOp::Rotr => ua.rotate_right(ub & 31) as i32,
    })
}

fn exec_i64_un(op: I64UnOp, a: i64) -> WasmVal {
    match op {
        I64UnOp::Eqz => WasmVal::I32(i32::from(a == 0)),
        I64UnOp::Clz => WasmVal::I64(i64::from(a.leading_zeros())),
        I64UnOp::Ctz => WasmVal::I64(i64::from(a.trailing_zeros())),
        I64UnOp::Popcnt => WasmVal::I64(i64::from(a.count_ones())),
        I64UnOp::Extend8S => WasmVal::I64(i64::from(a as i8)),
        I64UnOp::Extend16S => WasmVal::I64(i64::from(a as i16)),
        I64UnOp::Extend32S => WasmVal::I64(i64::from(a as i32)),
    }
}

fn exec_i64_bin(op: I64BinOp, a: i64, b: i64) -> Result<WasmVal, WasmError> {
    let ua = a as u64;
    let ub = b as u64;
    Ok(match op {
        I64BinOp::Eq => WasmVal::I32(i32::from(a == b)),
        I64BinOp::Ne => WasmVal::I32(i32::from(a != b)),
        I64BinOp::LtS => WasmVal::I32(i32::from(a < b)),
        I64BinOp::LtU => WasmVal::I32(i32::from(ua < ub)),
        I64BinOp::GtS => WasmVal::I32(i32::from(a > b)),
        I64BinOp::GtU => WasmVal::I32(i32::from(ua > ub)),
        I64BinOp::LeS => WasmVal::I32(i32::from(a <= b)),
        I64BinOp::LeU => WasmVal::I32(i32::from(ua <= ub)),
        I64BinOp::GeS => WasmVal::I32(i32::from(a >= b)),
        I64BinOp::GeU => WasmVal::I32(i32::from(ua >= ub)),
        I64BinOp::Add => WasmVal::I64(a.wrapping_add(b)),
        I64BinOp::Sub => WasmVal::I64(a.wrapping_sub(b)),
        I64BinOp::Mul => WasmVal::I64(a.wrapping_mul(b)),
        I64BinOp::DivS => {
            if b == 0 {
                return Err(WasmError::IntDivideByZero);
            }
            if a == i64::MIN && b == -1 {
                return Err(WasmError::IntOverflow);
            }
            WasmVal::I64(a.wrapping_div(b))
        }
        I64BinOp::DivU => {
            if ub == 0 {
                return Err(WasmError::IntDivideByZero);
            }
            WasmVal::I64((ua / ub) as i64)
        }
        I64BinOp::RemS => {
            if b == 0 {
                return Err(WasmError::IntDivideByZero);
            }
            WasmVal::I64(if a == i64::MIN && b == -1 {
                0
            } else {
                a.wrapping_rem(b)
            })
        }
        I64BinOp::RemU => {
            if ub == 0 {
                return Err(WasmError::IntDivideByZero);
            }
            WasmVal::I64((ua % ub) as i64)
        }
        I64BinOp::And => WasmVal::I64(a & b),
        I64BinOp::Or => WasmVal::I64(a | b),
        I64BinOp::Xor => WasmVal::I64(a ^ b),
        I64BinOp::Shl => WasmVal::I64(a.wrapping_shl(ub as u32)),
        I64BinOp::ShrS => WasmVal::I64(a.wrapping_shr(ub as u32)),
        I64BinOp::ShrU => WasmVal::I64(ua.wrapping_shr(ub as u32) as i64),
        I64BinOp::Rotl => WasmVal::I64(ua.rotate_left((ub & 63) as u32) as i64),
        I64BinOp::Rotr => WasmVal::I64(ua.rotate_right((ub & 63) as u32) as i64),
    })
}

fn exec_f32_un(op: F32UnOp, a: f32) -> f32 {
    match op {
        F32UnOp::Abs => a.abs(),
        F32UnOp::Neg => -a,
        F32UnOp::Ceil => a.ceil(),
        F32UnOp::Floor => a.floor(),
        F32UnOp::Trunc => a.trunc(),
        F32UnOp::Nearest => a.round_ties_even(),
        F32UnOp::Sqrt => a.sqrt(),
    }
}

#[allow(clippy::float_cmp)]
fn exec_f32_bin(op: F32BinOp, a: f32, b: f32) -> WasmVal {
    match op {
        F32BinOp::Eq => WasmVal::I32(i32::from(a == b)),
        F32BinOp::Ne => WasmVal::I32(i32::from(a != b)),
        F32BinOp::Lt => WasmVal::I32(i32::from(a < b)),
        F32BinOp::Gt => WasmVal::I32(i32::from(a > b)),
        F32BinOp::Le => WasmVal::I32(i32::from(a <= b)),
        F32BinOp::Ge => WasmVal::I32(i32::from(a >= b)),
        F32BinOp::Add => WasmVal::F32(a + b),
        F32BinOp::Sub => WasmVal::F32(a - b),
        F32BinOp::Mul => WasmVal::F32(a * b),
        F32BinOp::Div => WasmVal::F32(a / b),
        F32BinOp::Min => WasmVal::F32(wasm_f32_min(a, b)),
        F32BinOp::Max => WasmVal::F32(wasm_f32_max(a, b)),
        F32BinOp::Copysign => WasmVal::F32(a.copysign(b)),
    }
}

fn wasm_f32_min(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_negative() || b.is_sign_negative() {
            -0.0
        } else {
            0.0
        }
    } else {
        a.min(b)
    }
}

fn wasm_f32_max(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_positive() || b.is_sign_positive() {
            0.0
        } else {
            -0.0
        }
    } else {
        a.max(b)
    }
}

fn exec_f64_un(op: F64UnOp, a: f64) -> f64 {
    match op {
        F64UnOp::Abs => a.abs(),
        F64UnOp::Neg => -a,
        F64UnOp::Ceil => a.ceil(),
        F64UnOp::Floor => a.floor(),
        F64UnOp::Trunc => a.trunc(),
        F64UnOp::Nearest => a.round_ties_even(),
        F64UnOp::Sqrt => a.sqrt(),
    }
}

#[allow(clippy::float_cmp)]
fn exec_f64_bin(op: F64BinOp, a: f64, b: f64) -> WasmVal {
    match op {
        F64BinOp::Eq => WasmVal::I32(i32::from(a == b)),
        F64BinOp::Ne => WasmVal::I32(i32::from(a != b)),
        F64BinOp::Lt => WasmVal::I32(i32::from(a < b)),
        F64BinOp::Gt => WasmVal::I32(i32::from(a > b)),
        F64BinOp::Le => WasmVal::I32(i32::from(a <= b)),
        F64BinOp::Ge => WasmVal::I32(i32::from(a >= b)),
        F64BinOp::Add => WasmVal::F64(a + b),
        F64BinOp::Sub => WasmVal::F64(a - b),
        F64BinOp::Mul => WasmVal::F64(a * b),
        F64BinOp::Div => WasmVal::F64(a / b),
        F64BinOp::Min => WasmVal::F64(if a.is_nan() || b.is_nan() {
            f64::NAN
        } else {
            a.min(b)
        }),
        F64BinOp::Max => WasmVal::F64(if a.is_nan() || b.is_nan() {
            f64::NAN
        } else {
            a.max(b)
        }),
        F64BinOp::Copysign => WasmVal::F64(a.copysign(b)),
    }
}

fn exec_conv(op: ConvOp, v: WasmVal) -> Result<WasmVal, WasmError> {
    Ok(match op {
        ConvOp::I32WrapI64 => WasmVal::I32(v.as_i64()? as i32),
        ConvOp::I32TruncF32S => {
            let f = v.as_f32()?.trunc();
            if f.is_nan() {
                return Err(WasmError::InvalidConversion);
            }
            if !(-2_147_483_648.0..2_147_483_648.0).contains(&f) {
                return Err(WasmError::IntOverflow);
            }
            WasmVal::I32(f as i32)
        }
        ConvOp::I32TruncF32U => {
            let f = v.as_f32()?.trunc();
            if f.is_nan() {
                return Err(WasmError::InvalidConversion);
            }
            if !(0.0..4_294_967_296.0).contains(&f) {
                return Err(WasmError::IntOverflow);
            }
            WasmVal::I32((f as u32) as i32)
        }
        ConvOp::I32TruncF64S => {
            let f = v.as_f64()?.trunc();
            if f.is_nan() {
                return Err(WasmError::InvalidConversion);
            }
            if !(-2_147_483_648.0..=2_147_483_647.0).contains(&f) {
                return Err(WasmError::IntOverflow);
            }
            WasmVal::I32(f as i32)
        }
        ConvOp::I32TruncF64U => {
            let f = v.as_f64()?.trunc();
            if f.is_nan() {
                return Err(WasmError::InvalidConversion);
            }
            if !(0.0..=4_294_967_295.0).contains(&f) {
                return Err(WasmError::IntOverflow);
            }
            WasmVal::I32((f as u32) as i32)
        }
        ConvOp::I32TruncSatF32S => WasmVal::I32(v.as_f32()? as i32),
        ConvOp::I32TruncSatF32U => WasmVal::I32((v.as_f32()? as u32) as i32),
        ConvOp::I32TruncSatF64S => WasmVal::I32(v.as_f64()? as i32),
        ConvOp::I32TruncSatF64U => WasmVal::I32((v.as_f64()? as u32) as i32),
        ConvOp::I64ExtendI32S => WasmVal::I64(i64::from(v.as_i32()?)),
        ConvOp::I64ExtendI32U => WasmVal::I64(i64::from(v.as_i32()? as u32)),
        ConvOp::I64TruncF32S => {
            let f = v.as_f32()?.trunc();
            if f.is_nan() {
                return Err(WasmError::InvalidConversion);
            }
            if !(-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&f) {
                return Err(WasmError::IntOverflow);
            }
            WasmVal::I64(f as i64)
        }
        ConvOp::I64TruncF32U => {
            let f = v.as_f32()?.trunc();
            if f.is_nan() {
                return Err(WasmError::InvalidConversion);
            }
            if !(0.0..18_446_744_073_709_551_616.0).contains(&f) {
                return Err(WasmError::IntOverflow);
            }
            WasmVal::I64((f as u64) as i64)
        }
        ConvOp::I64TruncF64S => {
            let f = v.as_f64()?.trunc();
            if f.is_nan() {
                return Err(WasmError::InvalidConversion);
            }
            if !(-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&f) {
                return Err(WasmError::IntOverflow);
            }
            WasmVal::I64(f as i64)
        }
        ConvOp::I64TruncF64U => {
            let f = v.as_f64()?.trunc();
            if f.is_nan() {
                return Err(WasmError::InvalidConversion);
            }
            if !(0.0..18_446_744_073_709_551_616.0).contains(&f) {
                return Err(WasmError::IntOverflow);
            }
            WasmVal::I64((f as u64) as i64)
        }
        ConvOp::I64TruncSatF32S => WasmVal::I64(v.as_f32()? as i64),
        ConvOp::I64TruncSatF32U => WasmVal::I64((v.as_f32()? as u64) as i64),
        ConvOp::I64TruncSatF64S => WasmVal::I64(v.as_f64()? as i64),
        ConvOp::I64TruncSatF64U => WasmVal::I64((v.as_f64()? as u64) as i64),
        ConvOp::F32ConvertI32S => WasmVal::F32(v.as_i32()? as f32),
        ConvOp::F32ConvertI32U => WasmVal::F32((v.as_i32()? as u32) as f32),
        ConvOp::F32ConvertI64S => WasmVal::F32(v.as_i64()? as f32),
        ConvOp::F32ConvertI64U => WasmVal::F32((v.as_i64()? as u64) as f32),
        ConvOp::F32DemoteF64 => WasmVal::F32(v.as_f64()? as f32),
        ConvOp::F64ConvertI32S => WasmVal::F64(f64::from(v.as_i32()?)),
        ConvOp::F64ConvertI32U => WasmVal::F64(f64::from(v.as_i32()? as u32)),
        ConvOp::F64ConvertI64S => WasmVal::F64(v.as_i64()? as f64),
        ConvOp::F64ConvertI64U => WasmVal::F64((v.as_i64()? as u64) as f64),
        ConvOp::F64PromoteF32 => WasmVal::F64(f64::from(v.as_f32()?)),
        ConvOp::I32ReinterpretF32 => WasmVal::I32(v.as_f32()?.to_bits() as i32),
        ConvOp::I64ReinterpretF64 => WasmVal::I64(v.as_f64()?.to_bits() as i64),
        ConvOp::F32ReinterpretI32 => WasmVal::F32(f32::from_bits(v.as_i32()? as u32)),
        ConvOp::F64ReinterpretI64 => WasmVal::F64(f64::from_bits(v.as_i64()? as u64)),
    })
}

fn lanes_i32(v: u128) -> [i32; 4] {
    let b = v.to_le_bytes();
    [
        i32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        i32::from_le_bytes([b[4], b[5], b[6], b[7]]),
        i32::from_le_bytes([b[8], b[9], b[10], b[11]]),
        i32::from_le_bytes([b[12], b[13], b[14], b[15]]),
    ]
}

fn pack_i32(lanes: [i32; 4]) -> u128 {
    let mut b = [0_u8; 16];
    for (i, x) in lanes.iter().enumerate() {
        b[i * 4..(i + 1) * 4].copy_from_slice(&x.to_le_bytes());
    }
    u128::from_le_bytes(b)
}

fn lanes_f32(v: u128) -> [f32; 4] {
    let l = lanes_i32(v);
    [
        f32::from_bits(l[0] as u32),
        f32::from_bits(l[1] as u32),
        f32::from_bits(l[2] as u32),
        f32::from_bits(l[3] as u32),
    ]
}

fn pack_f32(lanes: [f32; 4]) -> u128 {
    pack_i32([
        lanes[0].to_bits() as i32,
        lanes[1].to_bits() as i32,
        lanes[2].to_bits() as i32,
        lanes[3].to_bits() as i32,
    ])
}

fn lanes_i16(v: u128) -> [i16; 8] {
    let b = v.to_le_bytes();
    let mut out = [0_i16; 8];
    for i in 0..8 {
        out[i] = i16::from_le_bytes([b[i * 2], b[i * 2 + 1]]);
    }
    out
}

fn pack_i16(lanes: [i16; 8]) -> u128 {
    let mut b = [0_u8; 16];
    for (i, x) in lanes.iter().enumerate() {
        b[i * 2..i * 2 + 2].copy_from_slice(&x.to_le_bytes());
    }
    u128::from_le_bytes(b)
}

fn lanes_i64(v: u128) -> [i64; 2] {
    let b = v.to_le_bytes();
    [
        i64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
        i64::from_le_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]),
    ]
}

fn pack_i64(lanes: [i64; 2]) -> u128 {
    let mut b = [0_u8; 16];
    b[0..8].copy_from_slice(&lanes[0].to_le_bytes());
    b[8..16].copy_from_slice(&lanes[1].to_le_bytes());
    u128::from_le_bytes(b)
}

fn lanes_f64(v: u128) -> [f64; 2] {
    let l = lanes_i64(v);
    [f64::from_bits(l[0] as u64), f64::from_bits(l[1] as u64)]
}

fn pack_f64(lanes: [f64; 2]) -> u128 {
    pack_i64([lanes[0].to_bits() as i64, lanes[1].to_bits() as i64])
}

fn exec_simd(op: SimdOp, stack: &mut Vec<WasmVal>) -> Result<(), WasmError> {
    match op {
        SimdOp::I8x16Splat => {
            let x = pop_val(stack)?.as_i32()? as u8;
            stack.push(WasmVal::V128(u128::from_le_bytes([x; 16])));
        }
        SimdOp::I16x8Splat => {
            let x = pop_val(stack)?.as_i32()? as i16;
            stack.push(WasmVal::V128(pack_i16([x; 8])));
        }
        SimdOp::I32x4Splat => {
            let x = pop_val(stack)?.as_i32()?;
            stack.push(WasmVal::V128(pack_i32([x; 4])));
        }
        SimdOp::I64x2Splat => {
            let x = pop_val(stack)?.as_i64()?;
            stack.push(WasmVal::V128(pack_i64([x; 2])));
        }
        SimdOp::F32x4Splat => {
            let x = pop_val(stack)?.as_f32()?;
            stack.push(WasmVal::V128(pack_f32([x; 4])));
        }
        SimdOp::F64x2Splat => {
            let x = pop_val(stack)?.as_f64()?;
            stack.push(WasmVal::V128(pack_f64([x; 2])));
        }
        SimdOp::I8x16ExtractLaneS(l) => {
            let b = pop_val(stack)?.as_v128()?.to_le_bytes();
            stack.push(WasmVal::I32(i32::from(b[l as usize] as i8)));
        }
        SimdOp::I8x16ExtractLaneU(l) => {
            let b = pop_val(stack)?.as_v128()?.to_le_bytes();
            stack.push(WasmVal::I32(i32::from(b[l as usize])));
        }
        SimdOp::I16x8ExtractLaneS(l) => {
            let lanes = lanes_i16(pop_val(stack)?.as_v128()?);
            stack.push(WasmVal::I32(i32::from(lanes[l as usize])));
        }
        SimdOp::I16x8ExtractLaneU(l) => {
            let lanes = lanes_i16(pop_val(stack)?.as_v128()?);
            stack.push(WasmVal::I32(i32::from(lanes[l as usize] as u16)));
        }
        SimdOp::I32x4ExtractLane(l) => {
            let lanes = lanes_i32(pop_val(stack)?.as_v128()?);
            stack.push(WasmVal::I32(lanes[l as usize]));
        }
        SimdOp::I64x2ExtractLane(l) => {
            let lanes = lanes_i64(pop_val(stack)?.as_v128()?);
            stack.push(WasmVal::I64(lanes[l as usize]));
        }
        SimdOp::F32x4ExtractLane(l) => {
            let lanes = lanes_f32(pop_val(stack)?.as_v128()?);
            stack.push(WasmVal::F32(lanes[l as usize]));
        }
        SimdOp::F64x2ExtractLane(l) => {
            let lanes = lanes_f64(pop_val(stack)?.as_v128()?);
            stack.push(WasmVal::F64(lanes[l as usize]));
        }
        SimdOp::I8x16ReplaceLane(l) => {
            let x = pop_val(stack)?.as_i32()? as u8;
            let mut b = pop_val(stack)?.as_v128()?.to_le_bytes();
            b[l as usize] = x;
            stack.push(WasmVal::V128(u128::from_le_bytes(b)));
        }
        SimdOp::I16x8ReplaceLane(l) => {
            let x = pop_val(stack)?.as_i32()? as i16;
            let mut lanes = lanes_i16(pop_val(stack)?.as_v128()?);
            lanes[l as usize] = x;
            stack.push(WasmVal::V128(pack_i16(lanes)));
        }
        SimdOp::I32x4ReplaceLane(l) => {
            let x = pop_val(stack)?.as_i32()?;
            let mut lanes = lanes_i32(pop_val(stack)?.as_v128()?);
            lanes[l as usize] = x;
            stack.push(WasmVal::V128(pack_i32(lanes)));
        }
        SimdOp::I64x2ReplaceLane(l) => {
            let x = pop_val(stack)?.as_i64()?;
            let mut lanes = lanes_i64(pop_val(stack)?.as_v128()?);
            lanes[l as usize] = x;
            stack.push(WasmVal::V128(pack_i64(lanes)));
        }
        SimdOp::F32x4ReplaceLane(l) => {
            let x = pop_val(stack)?.as_f32()?;
            let mut lanes = lanes_f32(pop_val(stack)?.as_v128()?);
            lanes[l as usize] = x;
            stack.push(WasmVal::V128(pack_f32(lanes)));
        }
        SimdOp::F64x2ReplaceLane(l) => {
            let x = pop_val(stack)?.as_f64()?;
            let mut lanes = lanes_f64(pop_val(stack)?.as_v128()?);
            lanes[l as usize] = x;
            stack.push(WasmVal::V128(pack_f64(lanes)));
        }
        SimdOp::V128Not => {
            let a = pop_val(stack)?.as_v128()?;
            stack.push(WasmVal::V128(!a));
        }
        SimdOp::V128And => {
            let b = pop_val(stack)?.as_v128()?;
            let a = pop_val(stack)?.as_v128()?;
            stack.push(WasmVal::V128(a & b));
        }
        SimdOp::V128AndNot => {
            let b = pop_val(stack)?.as_v128()?;
            let a = pop_val(stack)?.as_v128()?;
            stack.push(WasmVal::V128(a & !b));
        }
        SimdOp::V128Or => {
            let b = pop_val(stack)?.as_v128()?;
            let a = pop_val(stack)?.as_v128()?;
            stack.push(WasmVal::V128(a | b));
        }
        SimdOp::V128Xor => {
            let b = pop_val(stack)?.as_v128()?;
            let a = pop_val(stack)?.as_v128()?;
            stack.push(WasmVal::V128(a ^ b));
        }
        SimdOp::V128Bitselect => {
            let c = pop_val(stack)?.as_v128()?;
            let b = pop_val(stack)?.as_v128()?;
            let a = pop_val(stack)?.as_v128()?;
            stack.push(WasmVal::V128((a & c) | (b & !c)));
        }
        SimdOp::V128AnyTrue => {
            let a = pop_val(stack)?.as_v128()?;
            stack.push(WasmVal::I32(i32::from(a != 0)));
        }
        SimdOp::I8x16Add => {
            let b = pop_val(stack)?.as_v128()?.to_le_bytes();
            let a = pop_val(stack)?.as_v128()?.to_le_bytes();
            let mut out = [0_u8; 16];
            for i in 0..16 {
                out[i] = a[i].wrapping_add(b[i]);
            }
            stack.push(WasmVal::V128(u128::from_le_bytes(out)));
        }
        SimdOp::I8x16Sub => {
            let b = pop_val(stack)?.as_v128()?.to_le_bytes();
            let a = pop_val(stack)?.as_v128()?.to_le_bytes();
            let mut out = [0_u8; 16];
            for i in 0..16 {
                out[i] = a[i].wrapping_sub(b[i]);
            }
            stack.push(WasmVal::V128(u128::from_le_bytes(out)));
        }
        SimdOp::I8x16Swizzle => {
            let idx = pop_val(stack)?.as_v128()?.to_le_bytes();
            let src = pop_val(stack)?.as_v128()?.to_le_bytes();
            let mut out = [0_u8; 16];
            for i in 0..16 {
                out[i] = src.get(idx[i] as usize).copied().unwrap_or(0);
            }
            stack.push(WasmVal::V128(u128::from_le_bytes(out)));
        }
        SimdOp::I8x16Shuffle(lanes) => {
            let b = pop_val(stack)?.as_v128()?.to_le_bytes();
            let a = pop_val(stack)?.as_v128()?.to_le_bytes();
            let mut out = [0_u8; 16];
            for (i, &lane) in lanes.iter().enumerate() {
                out[i] = if lane < 16 {
                    a[lane as usize]
                } else {
                    b[(lane - 16) as usize]
                };
            }
            stack.push(WasmVal::V128(u128::from_le_bytes(out)));
        }
        SimdOp::I16x8Add | SimdOp::I16x8Sub | SimdOp::I16x8Mul => {
            let b = lanes_i16(pop_val(stack)?.as_v128()?);
            let a = lanes_i16(pop_val(stack)?.as_v128()?);
            let mut out = [0_i16; 8];
            for i in 0..8 {
                out[i] = match op {
                    SimdOp::I16x8Add => a[i].wrapping_add(b[i]),
                    SimdOp::I16x8Sub => a[i].wrapping_sub(b[i]),
                    _ => a[i].wrapping_mul(b[i]),
                };
            }
            stack.push(WasmVal::V128(pack_i16(out)));
        }
        SimdOp::I32x4Add
        | SimdOp::I32x4Sub
        | SimdOp::I32x4Mul
        | SimdOp::I32x4MinS
        | SimdOp::I32x4MaxS
        | SimdOp::I32x4Eq => {
            let b = lanes_i32(pop_val(stack)?.as_v128()?);
            let a = lanes_i32(pop_val(stack)?.as_v128()?);
            let mut out = [0_i32; 4];
            for i in 0..4 {
                out[i] = match op {
                    SimdOp::I32x4Add => a[i].wrapping_add(b[i]),
                    SimdOp::I32x4Sub => a[i].wrapping_sub(b[i]),
                    SimdOp::I32x4Mul => a[i].wrapping_mul(b[i]),
                    SimdOp::I32x4MinS => a[i].min(b[i]),
                    SimdOp::I32x4MaxS => a[i].max(b[i]),
                    _ => {
                        if a[i] == b[i] {
                            -1
                        } else {
                            0
                        }
                    }
                };
            }
            stack.push(WasmVal::V128(pack_i32(out)));
        }
        SimdOp::I32x4AllTrue => {
            let a = lanes_i32(pop_val(stack)?.as_v128()?);
            stack.push(WasmVal::I32(i32::from(a.iter().all(|&x| x != 0))));
        }
        SimdOp::I64x2Add | SimdOp::I64x2Sub => {
            let b = lanes_i64(pop_val(stack)?.as_v128()?);
            let a = lanes_i64(pop_val(stack)?.as_v128()?);
            let out = if matches!(op, SimdOp::I64x2Add) {
                [a[0].wrapping_add(b[0]), a[1].wrapping_add(b[1])]
            } else {
                [a[0].wrapping_sub(b[0]), a[1].wrapping_sub(b[1])]
            };
            stack.push(WasmVal::V128(pack_i64(out)));
        }
        SimdOp::F32x4Sqrt => {
            let a = lanes_f32(pop_val(stack)?.as_v128()?);
            stack.push(WasmVal::V128(pack_f32([
                a[0].sqrt(),
                a[1].sqrt(),
                a[2].sqrt(),
                a[3].sqrt(),
            ])));
        }
        SimdOp::F32x4Add
        | SimdOp::F32x4Sub
        | SimdOp::F32x4Mul
        | SimdOp::F32x4Div
        | SimdOp::F32x4Min
        | SimdOp::F32x4Max => {
            let b = lanes_f32(pop_val(stack)?.as_v128()?);
            let a = lanes_f32(pop_val(stack)?.as_v128()?);
            let mut out = [0.0_f32; 4];
            for i in 0..4 {
                out[i] = match op {
                    SimdOp::F32x4Add => a[i] + b[i],
                    SimdOp::F32x4Sub => a[i] - b[i],
                    SimdOp::F32x4Mul => a[i] * b[i],
                    SimdOp::F32x4Div => a[i] / b[i],
                    SimdOp::F32x4Min => wasm_f32_min(a[i], b[i]),
                    _ => wasm_f32_max(a[i], b[i]),
                };
            }
            stack.push(WasmVal::V128(pack_f32(out)));
        }
        SimdOp::F64x2Add | SimdOp::F64x2Sub | SimdOp::F64x2Mul | SimdOp::F64x2Div => {
            let b = lanes_f64(pop_val(stack)?.as_v128()?);
            let a = lanes_f64(pop_val(stack)?.as_v128()?);
            let mut out = [0.0_f64; 2];
            for i in 0..2 {
                out[i] = match op {
                    SimdOp::F64x2Add => a[i] + b[i],
                    SimdOp::F64x2Sub => a[i] - b[i],
                    SimdOp::F64x2Mul => a[i] * b[i],
                    _ => a[i] / b[i],
                };
            }
            stack.push(WasmVal::V128(pack_f64(out)));
        }
    }
    Ok(())
}
