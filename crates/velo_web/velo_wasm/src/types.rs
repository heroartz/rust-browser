//! Core WebAssembly 2.0 value, type, limit, and error representations.

use thiserror::Error;

/// Errors produced during WebAssembly decoding, validation, instantiation, or execution.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum WasmError {
    #[error("WebAssembly decode error: {0}")]
    Decode(String),
    #[error("WebAssembly validation error: {0}")]
    Validation(String),
    #[error("WebAssembly link error: {0}")]
    Link(String),
    #[error("WebAssembly trap: unreachable executed")]
    Unreachable,
    #[error("WebAssembly trap: integer divide by zero")]
    IntDivideByZero,
    #[error("WebAssembly trap: integer overflow")]
    IntOverflow,
    #[error("WebAssembly trap: invalid conversion to integer")]
    InvalidConversion,
    #[error("WebAssembly trap: out of bounds memory access")]
    MemoryOutOfBounds,
    #[error("WebAssembly trap: out of bounds table access")]
    TableOutOfBounds,
    #[error("WebAssembly trap: uninitialized element or indirect call type mismatch")]
    IndirectCallMismatch,
    #[error("WebAssembly trap: call stack exhausted")]
    StackOverflow,
    #[error("WebAssembly trap: {0}")]
    Trap(String),
    #[error("unsupported WebAssembly feature or instruction: {0}")]
    Unsupported(String),
}

/// WebAssembly 2.0 value types (numeric, SIMD128, and reference types).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValType {
    I32,
    I64,
    F32,
    F64,
    V128,
    FuncRef,
    ExternRef,
}

impl ValType {
    #[must_use]
    pub const fn default_val(self) -> WasmVal {
        match self {
            Self::I32 => WasmVal::I32(0),
            Self::I64 => WasmVal::I64(0),
            Self::F32 => WasmVal::F32(0.0),
            Self::F64 => WasmVal::F64(0.0),
            Self::V128 => WasmVal::V128(0),
            Self::FuncRef => WasmVal::FuncRef(None),
            Self::ExternRef => WasmVal::ExternRef(None),
        }
    }
}

/// Runtime WebAssembly 2.0 stack/local/global value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WasmVal {
    I32(i32),
    I64(i64),
    F32(f32),
    F64(f64),
    V128(u128),
    /// Index into instance function space (`None` = `ref.null func`).
    FuncRef(Option<u32>),
    /// Opaque host reference payload (`None` = `ref.null extern`, `Some(bits)` = raw `JsVal` bits).
    ExternRef(Option<u64>),
}

impl WasmVal {
    #[must_use]
    pub const fn val_type(self) -> ValType {
        match self {
            Self::I32(_) => ValType::I32,
            Self::I64(_) => ValType::I64,
            Self::F32(_) => ValType::F32,
            Self::F64(_) => ValType::F64,
            Self::V128(_) => ValType::V128,
            Self::FuncRef(_) => ValType::FuncRef,
            Self::ExternRef(_) => ValType::ExternRef,
        }
    }

    pub fn as_i32(self) -> Result<i32, WasmError> {
        match self {
            Self::I32(v) => Ok(v),
            other => Err(WasmError::Trap(format!("expected i32, got {other:?}"))),
        }
    }

    pub fn as_i64(self) -> Result<i64, WasmError> {
        match self {
            Self::I64(v) => Ok(v),
            other => Err(WasmError::Trap(format!("expected i64, got {other:?}"))),
        }
    }

    pub fn as_f32(self) -> Result<f32, WasmError> {
        match self {
            Self::F32(v) => Ok(v),
            other => Err(WasmError::Trap(format!("expected f32, got {other:?}"))),
        }
    }

    pub fn as_f64(self) -> Result<f64, WasmError> {
        match self {
            Self::F64(v) => Ok(v),
            other => Err(WasmError::Trap(format!("expected f64, got {other:?}"))),
        }
    }

    pub fn as_v128(self) -> Result<u128, WasmError> {
        match self {
            Self::V128(v) => Ok(v),
            other => Err(WasmError::Trap(format!("expected v128, got {other:?}"))),
        }
    }
}

/// Function signature (`params -> results`, supporting WebAssembly 2.0 multi-value).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FuncType {
    pub params: Vec<ValType>,
    pub results: Vec<ValType>,
}

/// Min/max limits for memories and tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub initial: u32,
    pub maximum: Option<u32>,
}

/// Linear memory descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryType {
    pub limits: Limits,
}

/// Reference table descriptor (`funcref` or `externref`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableType {
    pub elem_type: ValType,
    pub limits: Limits,
}

/// Global variable descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlobalType {
    pub val_type: ValType,
    pub mutable: bool,
}
