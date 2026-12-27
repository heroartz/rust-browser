//! Bytecode instruction set and compiled function `Chunk` representation.

use crate::ast::{BinOp, UnaryOp};
use crate::heap::PropCache;
use crate::jit::JitTierState;
use crate::value::{JsVal, StrId};
use std::cell::RefCell;
use std::rc::Rc;

/// Describes how a closure captures one upvalue from its enclosing function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpvalSpec {
    /// `true`: capture boxed local cell from immediate parent frame; `false`: forward parent upvalue.
    pub is_local: bool,
    pub index: u16,
}

/// Method descriptor embedded in `Op::BuildClass`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClassMethodSpec {
    pub name: StrId,
    pub chunk_idx: u16,
    pub is_static: bool,
}

/// Stack-based VM bytecode instruction.
#[derive(Debug, Clone)]
pub enum Op {
    Const(u16),
    Undefined,
    Null,
    True,
    False,
    Pop,
    Dup,

    GetLocal(u16),
    SetLocal(u16),
    BoxLocal(u16),
    GetBoxed(u16),
    SetBoxed(u16),
    GetUpval(u16),
    SetUpval(u16),
    GetGlobal(StrId),
    SetGlobal(StrId),
    DefGlobal(StrId),
    GetThis,

    NewObject,
    NewArray(u16),
    ArrayPush,
    ArraySpread,
    ObjectSpread,
    ArraySliceFrom(u16),
    ObjectRest(Vec<StrId>),
    NewRegex {
        pattern: StrId,
        flags: StrId,
    },

    GetPropIc {
        key: StrId,
        ic: u16,
    },
    SetPropIc {
        key: StrId,
        ic: u16,
    },
    GetIndex,
    SetIndex,
    DeleteProp(StrId),
    DeleteIndex,

    GetSuperProp(StrId),
    CallSuper(u16),
    CallSuperMethod {
        key: StrId,
        argc: u16,
    },

    Unary(UnaryOp),
    Binary(BinOp),

    Jump(u32),
    JumpIfFalse(u32),
    JumpIfTrue(u32),
    JumpIfNullish(u32),
    JumpIfNotNullish(u32),

    MakeClosure(u16),
    Call(u16),
    CallMethod {
        key: StrId,
        argc: u16,
        ic: u16,
    },
    CallSpread,
    CallMethodSpread {
        key: StrId,
        ic: u16,
    },
    New(u16),
    NewSpread,
    BuildClass {
        name: StrId,
        has_super: bool,
        ctor_chunk: Option<u16>,
        methods: Vec<ClassMethodSpec>,
    },
    Return,

    /// Converts iterable on stack top into `[iter_array, index(0)]`.
    IterInit,
    /// Expects `[iter_array, index]` on stack; if done pops both & jumps to target, else pushes elem.
    IterNext(u32),
    /// Pops `[iter_array, index]` when breaking out of a `for..of` loop early.
    IterClose,

    PushTry {
        catch_ip: Option<u32>,
        finally_ip: Option<u32>,
    },
    PopTry,
    Throw,
    EndFinally,
    Await,
}

/// Hotness counters, persistent Polymorphic Inline Caches, and Baseline JIT tier state
/// attached to each compiled `Chunk`.
#[derive(Debug, Default)]
pub struct ChunkProfile {
    pub call_count: u32,
    pub loop_backedges: u32,
    pub ic_slots: Vec<PropCache>,
    pub jit: JitTierState,
}

impl ChunkProfile {
    pub fn ensure_ic_slots(&mut self, count: usize) {
        if self.ic_slots.len() < count {
            self.ic_slots.resize(count, PropCache::default());
        }
    }
}

/// Compiled bytecode container for a script or function body.
#[derive(Debug)]
pub struct Chunk {
    pub name: String,
    pub code: Vec<Op>,
    pub constants: Vec<JsVal>,
    pub sub_chunks: Vec<Rc<Chunk>>,
    pub param_count: u16,
    pub has_rest_param: bool,
    pub local_count: u16,
    pub upvalues: Vec<UpvalSpec>,
    pub ic_count: usize,
    pub is_arrow: bool,
    pub is_async: bool,
    pub is_script: bool,
    pub profile: RefCell<ChunkProfile>,
}

impl Chunk {
    #[must_use]
    pub fn new(name: impl Into<String>, is_arrow: bool, is_script: bool) -> Self {
        Self {
            name: name.into(),
            code: Vec::new(),
            constants: Vec::new(),
            sub_chunks: Vec::new(),
            param_count: 0,
            has_rest_param: false,
            local_count: 0,
            upvalues: Vec::new(),
            ic_count: 0,
            is_arrow,
            is_async: false,
            is_script,
            profile: RefCell::new(ChunkProfile::default()),
        }
    }

    pub fn emit(&mut self, op: Op) -> usize {
        let idx = self.code.len();
        self.code.push(op);
        idx
    }

    pub fn add_const(&mut self, val: JsVal) -> u16 {
        if let Some(pos) = self.constants.iter().position(|&c| c == val) {
            return pos as u16;
        }
        let idx = self.constants.len() as u16;
        self.constants.push(val);
        idx
    }

    pub fn alloc_ic(&mut self) -> u16 {
        let id = self.ic_count as u16;
        self.ic_count += 1;
        id
    }

    pub fn patch_jump(&mut self, jump_idx: usize) {
        let target = self.code.len() as u32;
        match &mut self.code[jump_idx] {
            Op::Jump(t)
            | Op::JumpIfFalse(t)
            | Op::JumpIfTrue(t)
            | Op::JumpIfNullish(t)
            | Op::JumpIfNotNullish(t)
            | Op::IterNext(t) => *t = target,
            _ => {}
        }
    }
}
