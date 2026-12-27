//! WebAssembly 2.0 binary validator and compact IR decoder powered by `wasmparser`.
//!
//! Uses `wasmparser::Validator` (`WasmFeatures::WASM2`) for full binary validation and
//! compiles validated function bodies into flat instruction vectors with precomputed
//! `O(1)` structured control-flow jump targets.

use crate::types::{
    FuncType, GlobalType, Limits, MemoryType, TableType, ValType, WasmError, WasmVal,
};
use wasmparser::{
    BlockType as WpBlockType, CompositeInnerType, ConstExpr, DataKind, ElementItems, ElementKind,
    ExternalKind, Operator, Parser, Payload, RefType, TypeRef, ValType as WpValType, Validator,
    WasmFeatures,
};

#[derive(Debug, Clone)]
pub enum ImportKind {
    Func(u32),
    Memory(MemoryType),
    Table(TableType),
    Global(GlobalType),
}

#[derive(Debug, Clone)]
pub struct ImportDesc {
    pub module: String,
    pub name: String,
    pub kind: ImportKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportKind {
    Func,
    Table,
    Memory,
    Global,
}

#[derive(Debug, Clone)]
pub struct ExportDesc {
    pub name: String,
    pub kind: ExportKind,
    pub index: u32,
}

#[derive(Debug, Clone)]
pub enum InitExpr {
    Const(WasmVal),
    GlobalGet(u32),
}

#[derive(Debug, Clone)]
pub struct GlobalDef {
    pub ty: GlobalType,
    pub init: InitExpr,
}

#[derive(Debug, Clone)]
pub enum SegmentMode {
    Passive,
    Active { index: u32, offset: InitExpr },
    Declarative,
}

#[derive(Debug, Clone)]
pub struct DataSegment {
    pub mode: SegmentMode,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct ElementSegment {
    pub mode: SegmentMode,
    pub elem_type: ValType,
    pub items: Vec<InitExpr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockSig {
    Empty,
    Val(ValType),
    FuncType(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadOp {
    I32,
    I64,
    F32,
    F64,
    I32Load8S,
    I32Load8U,
    I32Load16S,
    I32Load16U,
    I64Load8S,
    I64Load8U,
    I64Load16S,
    I64Load16U,
    I64Load32S,
    I64Load32U,
    V128,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreOp {
    I32,
    I64,
    F32,
    F64,
    I32Store8,
    I32Store16,
    I64Store8,
    I64Store16,
    I64Store32,
    V128,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum I32UnOp {
    Eqz,
    Clz,
    Ctz,
    Popcnt,
    Extend8S,
    Extend16S,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum I32BinOp {
    Eq,
    Ne,
    LtS,
    LtU,
    GtS,
    GtU,
    LeS,
    LeU,
    GeS,
    GeU,
    Add,
    Sub,
    Mul,
    DivS,
    DivU,
    RemS,
    RemU,
    And,
    Or,
    Xor,
    Shl,
    ShrS,
    ShrU,
    Rotl,
    Rotr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum I64UnOp {
    Eqz,
    Clz,
    Ctz,
    Popcnt,
    Extend8S,
    Extend16S,
    Extend32S,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum I64BinOp {
    Eq,
    Ne,
    LtS,
    LtU,
    GtS,
    GtU,
    LeS,
    LeU,
    GeS,
    GeU,
    Add,
    Sub,
    Mul,
    DivS,
    DivU,
    RemS,
    RemU,
    And,
    Or,
    Xor,
    Shl,
    ShrS,
    ShrU,
    Rotl,
    Rotr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum F32UnOp {
    Abs,
    Neg,
    Ceil,
    Floor,
    Trunc,
    Nearest,
    Sqrt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum F32BinOp {
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
    Min,
    Max,
    Copysign,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum F64UnOp {
    Abs,
    Neg,
    Ceil,
    Floor,
    Trunc,
    Nearest,
    Sqrt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum F64BinOp {
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
    Min,
    Max,
    Copysign,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConvOp {
    I32WrapI64,
    I32TruncF32S,
    I32TruncF32U,
    I32TruncF64S,
    I32TruncF64U,
    I32TruncSatF32S,
    I32TruncSatF32U,
    I32TruncSatF64S,
    I32TruncSatF64U,
    I64ExtendI32S,
    I64ExtendI32U,
    I64TruncF32S,
    I64TruncF32U,
    I64TruncF64S,
    I64TruncF64U,
    I64TruncSatF32S,
    I64TruncSatF32U,
    I64TruncSatF64S,
    I64TruncSatF64U,
    F32ConvertI32S,
    F32ConvertI32U,
    F32ConvertI64S,
    F32ConvertI64U,
    F32DemoteF64,
    F64ConvertI32S,
    F64ConvertI32U,
    F64ConvertI64S,
    F64ConvertI64U,
    F64PromoteF32,
    I32ReinterpretF32,
    I64ReinterpretF64,
    F32ReinterpretI32,
    F64ReinterpretI64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimdOp {
    I8x16Splat,
    I16x8Splat,
    I32x4Splat,
    I64x2Splat,
    F32x4Splat,
    F64x2Splat,
    I8x16ExtractLaneS(u8),
    I8x16ExtractLaneU(u8),
    I16x8ExtractLaneS(u8),
    I16x8ExtractLaneU(u8),
    I32x4ExtractLane(u8),
    I64x2ExtractLane(u8),
    F32x4ExtractLane(u8),
    F64x2ExtractLane(u8),
    I8x16ReplaceLane(u8),
    I16x8ReplaceLane(u8),
    I32x4ReplaceLane(u8),
    I64x2ReplaceLane(u8),
    F32x4ReplaceLane(u8),
    F64x2ReplaceLane(u8),
    V128Not,
    V128And,
    V128AndNot,
    V128Or,
    V128Xor,
    V128Bitselect,
    V128AnyTrue,
    I8x16Add,
    I8x16Sub,
    I8x16Swizzle,
    I8x16Shuffle([u8; 16]),
    I16x8Add,
    I16x8Sub,
    I16x8Mul,
    I32x4Add,
    I32x4Sub,
    I32x4Mul,
    I32x4MinS,
    I32x4MaxS,
    I32x4Eq,
    I32x4AllTrue,
    I64x2Add,
    I64x2Sub,
    F32x4Add,
    F32x4Sub,
    F32x4Mul,
    F32x4Div,
    F32x4Sqrt,
    F32x4Min,
    F32x4Max,
    F64x2Add,
    F64x2Sub,
    F64x2Mul,
    F64x2Div,
}

#[derive(Debug, Clone)]
pub enum Instr {
    Unreachable,
    Nop,
    Block {
        sig: BlockSig,
        end_pc: usize,
    },
    Loop {
        sig: BlockSig,
        end_pc: usize,
    },
    If {
        sig: BlockSig,
        else_pc: Option<usize>,
        end_pc: usize,
    },
    Else {
        end_pc: usize,
    },
    End,
    Br(u32),
    BrIf(u32),
    BrTable {
        targets: Vec<u32>,
        default: u32,
    },
    Return,
    Call(u32),
    CallIndirect {
        type_idx: u32,
        table_idx: u32,
    },
    Drop,
    Select,
    LocalGet(u32),
    LocalSet(u32),
    LocalTee(u32),
    GlobalGet(u32),
    GlobalSet(u32),
    RefNull(ValType),
    RefIsNull,
    RefFunc(u32),
    TableGet(u32),
    TableSet(u32),
    TableSize(u32),
    TableGrow(u32),
    TableFill(u32),
    TableCopy {
        dst: u32,
        src: u32,
    },
    TableInit {
        elem: u32,
        table: u32,
    },
    ElemDrop(u32),
    Load {
        op: LoadOp,
        offset: u64,
    },
    Store {
        op: StoreOp,
        offset: u64,
    },
    MemorySize,
    MemoryGrow,
    MemoryCopy,
    MemoryFill,
    MemoryInit(u32),
    DataDrop(u32),
    I32Const(i32),
    I64Const(i64),
    F32Const(f32),
    F64Const(f64),
    V128Const(u128),
    I32Un(I32UnOp),
    I32Bin(I32BinOp),
    I64Un(I64UnOp),
    I64Bin(I64BinOp),
    F32Un(F32UnOp),
    F32Bin(F32BinOp),
    F64Un(F64UnOp),
    F64Bin(F64BinOp),
    Conv(ConvOp),
    Simd(SimdOp),
}

#[derive(Debug, Clone)]
pub struct CompiledFunc {
    pub type_idx: u32,
    pub locals: Vec<ValType>,
    pub ops: Vec<Instr>,
}

/// Validated and compiled WebAssembly 2.0 module ready for instantiation.
#[derive(Debug, Clone)]
pub struct WasmModule {
    pub types: Vec<FuncType>,
    pub imports: Vec<ImportDesc>,
    pub func_type_indices: Vec<u32>,
    pub memories: Vec<MemoryType>,
    pub tables: Vec<TableType>,
    pub globals: Vec<GlobalDef>,
    pub exports: Vec<ExportDesc>,
    pub start_func: Option<u32>,
    pub elements: Vec<ElementSegment>,
    pub data_segments: Vec<DataSegment>,
    pub functions: Vec<CompiledFunc>,
}

/// Validates a WebAssembly 2.0 binary module without instantiating it (`WebAssembly.validate`).
pub fn validate_bytes(bytes: &[u8]) -> Result<(), WasmError> {
    let mut validator = Validator::new_with_features(WasmFeatures::WASM2);
    validator
        .validate_all(bytes)
        .map_err(|e| WasmError::Validation(e.to_string()))?;
    Ok(())
}

/// Validates, decodes, and compiles a WebAssembly 2.0 binary module.
pub fn compile_module(bytes: &[u8]) -> Result<WasmModule, WasmError> {
    validate_bytes(bytes)?;

    let mut types = Vec::new();
    let mut imports = Vec::new();
    let mut func_type_indices = Vec::new();
    let mut memories = Vec::new();
    let mut tables = Vec::new();
    let mut globals = Vec::new();
    let mut exports = Vec::new();
    let mut start_func = None;
    let mut elements = Vec::new();
    let mut data_segments = Vec::new();
    let mut functions = Vec::new();

    for payload in Parser::new(0).parse_all(bytes) {
        let payload = payload.map_err(|e| WasmError::Decode(e.to_string()))?;
        match payload {
            Payload::TypeSection(reader) => {
                for rec_group in reader {
                    let rec_group = rec_group.map_err(|e| WasmError::Decode(e.to_string()))?;
                    for sub_ty in rec_group.into_types() {
                        if let CompositeInnerType::Func(ft) = sub_ty.composite_type.inner {
                            let params = ft
                                .params()
                                .iter()
                                .map(|&t| convert_val_type(t))
                                .collect::<Result<Vec<_>, _>>()?;
                            let results = ft
                                .results()
                                .iter()
                                .map(|&t| convert_val_type(t))
                                .collect::<Result<Vec<_>, _>>()?;
                            types.push(FuncType { params, results });
                        } else {
                            return Err(WasmError::Unsupported(String::from(
                                "non-function composite type",
                            )));
                        }
                    }
                }
            }
            Payload::ImportSection(reader) => {
                for imp in reader.into_imports() {
                    let imp = imp.map_err(|e| WasmError::Decode(e.to_string()))?;
                    let kind = match imp.ty {
                        TypeRef::Func(idx) => ImportKind::Func(idx),
                        TypeRef::Memory(m) => ImportKind::Memory(MemoryType {
                            limits: Limits {
                                initial: m.initial as u32,
                                maximum: m.maximum.map(|x| x as u32),
                            },
                        }),
                        TypeRef::Table(t) => ImportKind::Table(TableType {
                            elem_type: convert_ref_type(t.element_type)?,
                            limits: Limits {
                                initial: t.initial as u32,
                                maximum: t.maximum.map(|x| x as u32),
                            },
                        }),
                        TypeRef::Global(g) => ImportKind::Global(GlobalType {
                            val_type: convert_val_type(g.content_type)?,
                            mutable: g.mutable,
                        }),
                        TypeRef::Tag(_) | TypeRef::FuncExact(_) => {
                            return Err(WasmError::Unsupported(String::from("tag/exact import")));
                        }
                    };
                    imports.push(ImportDesc {
                        module: imp.module.to_owned(),
                        name: imp.name.to_owned(),
                        kind,
                    });
                }
            }
            Payload::FunctionSection(reader) => {
                for ty_idx in reader {
                    func_type_indices.push(ty_idx.map_err(|e| WasmError::Decode(e.to_string()))?);
                }
            }
            Payload::TableSection(reader) => {
                for tbl in reader {
                    let tbl = tbl.map_err(|e| WasmError::Decode(e.to_string()))?;
                    tables.push(TableType {
                        elem_type: convert_ref_type(tbl.ty.element_type)?,
                        limits: Limits {
                            initial: tbl.ty.initial as u32,
                            maximum: tbl.ty.maximum.map(|x| x as u32),
                        },
                    });
                }
            }
            Payload::MemorySection(reader) => {
                for mem in reader {
                    let mem = mem.map_err(|e| WasmError::Decode(e.to_string()))?;
                    memories.push(MemoryType {
                        limits: Limits {
                            initial: mem.initial as u32,
                            maximum: mem.maximum.map(|x| x as u32),
                        },
                    });
                }
            }
            Payload::GlobalSection(reader) => {
                for g in reader {
                    let g = g.map_err(|e| WasmError::Decode(e.to_string()))?;
                    globals.push(GlobalDef {
                        ty: GlobalType {
                            val_type: convert_val_type(g.ty.content_type)?,
                            mutable: g.ty.mutable,
                        },
                        init: decode_init_expr(&g.init_expr)?,
                    });
                }
            }
            Payload::ExportSection(reader) => {
                for exp in reader {
                    let exp = exp.map_err(|e| WasmError::Decode(e.to_string()))?;
                    let kind = match exp.kind {
                        ExternalKind::Func | ExternalKind::FuncExact => ExportKind::Func,
                        ExternalKind::Table => ExportKind::Table,
                        ExternalKind::Memory => ExportKind::Memory,
                        ExternalKind::Global => ExportKind::Global,
                        ExternalKind::Tag => {
                            return Err(WasmError::Unsupported(String::from("tag export")));
                        }
                    };
                    exports.push(ExportDesc {
                        name: exp.name.to_owned(),
                        kind,
                        index: exp.index,
                    });
                }
            }
            Payload::StartSection { func, .. } => {
                start_func = Some(func);
            }
            Payload::ElementSection(reader) => {
                for elem in reader {
                    let elem = elem.map_err(|e| WasmError::Decode(e.to_string()))?;
                    let mode = match elem.kind {
                        ElementKind::Passive => SegmentMode::Passive,
                        ElementKind::Declared => SegmentMode::Declarative,
                        ElementKind::Active {
                            table_index,
                            offset_expr,
                        } => SegmentMode::Active {
                            index: table_index.unwrap_or(0),
                            offset: decode_init_expr(&offset_expr)?,
                        },
                    };
                    let (elem_type, items) = match elem.items {
                        ElementItems::Functions(r) => {
                            let mut out = Vec::new();
                            for f in r {
                                let idx = f.map_err(|e| WasmError::Decode(e.to_string()))?;
                                out.push(InitExpr::Const(WasmVal::FuncRef(Some(idx))));
                            }
                            (ValType::FuncRef, out)
                        }
                        ElementItems::Expressions(rt, r) => {
                            let mut out = Vec::new();
                            for expr in r {
                                let expr = expr.map_err(|e| WasmError::Decode(e.to_string()))?;
                                out.push(decode_init_expr(&expr)?);
                            }
                            (convert_ref_type(rt)?, out)
                        }
                    };
                    elements.push(ElementSegment {
                        mode,
                        elem_type,
                        items,
                    });
                }
            }
            Payload::DataSection(reader) => {
                for seg in reader {
                    let seg = seg.map_err(|e| WasmError::Decode(e.to_string()))?;
                    let mode = match seg.kind {
                        DataKind::Passive => SegmentMode::Passive,
                        DataKind::Active {
                            memory_index,
                            offset_expr,
                        } => SegmentMode::Active {
                            index: memory_index,
                            offset: decode_init_expr(&offset_expr)?,
                        },
                    };
                    data_segments.push(DataSegment {
                        mode,
                        bytes: seg.data.to_vec(),
                    });
                }
            }
            Payload::CodeSectionEntry(body) => {
                let func_ordinal = functions.len();
                let type_idx = *func_type_indices
                    .get(func_ordinal)
                    .ok_or_else(|| WasmError::Decode(String::from("extra code body")))?;
                let compiled = decode_function_body(type_idx, &body)?;
                functions.push(compiled);
            }
            _ => {}
        }
    }

    Ok(WasmModule {
        types,
        imports,
        func_type_indices,
        memories,
        tables,
        globals,
        exports,
        start_func,
        elements,
        data_segments,
        functions,
    })
}

fn convert_ref_type(rt: RefType) -> Result<ValType, WasmError> {
    if rt.is_func_ref() {
        Ok(ValType::FuncRef)
    } else if rt.is_extern_ref() {
        Ok(ValType::ExternRef)
    } else {
        Err(WasmError::Unsupported(format!("reference type {rt:?}")))
    }
}

fn convert_val_type(vt: WpValType) -> Result<ValType, WasmError> {
    match vt {
        WpValType::I32 => Ok(ValType::I32),
        WpValType::I64 => Ok(ValType::I64),
        WpValType::F32 => Ok(ValType::F32),
        WpValType::F64 => Ok(ValType::F64),
        WpValType::V128 => Ok(ValType::V128),
        WpValType::Ref(rt) => convert_ref_type(rt),
    }
}

fn convert_block_sig(bt: WpBlockType) -> Result<BlockSig, WasmError> {
    match bt {
        WpBlockType::Empty => Ok(BlockSig::Empty),
        WpBlockType::Type(vt) => Ok(BlockSig::Val(convert_val_type(vt)?)),
        WpBlockType::FuncType(idx) => Ok(BlockSig::FuncType(idx)),
    }
}

fn decode_init_expr(expr: &ConstExpr<'_>) -> Result<InitExpr, WasmError> {
    let mut reader = expr.get_operators_reader();
    let op = reader
        .read()
        .map_err(|e| WasmError::Decode(e.to_string()))?;
    match op {
        Operator::I32Const { value } => Ok(InitExpr::Const(WasmVal::I32(value))),
        Operator::I64Const { value } => Ok(InitExpr::Const(WasmVal::I64(value))),
        Operator::F32Const { value } => {
            Ok(InitExpr::Const(WasmVal::F32(f32::from_bits(value.bits()))))
        }
        Operator::F64Const { value } => {
            Ok(InitExpr::Const(WasmVal::F64(f64::from_bits(value.bits()))))
        }
        Operator::V128Const { value } => Ok(InitExpr::Const(WasmVal::V128(u128::from_le_bytes(
            *value.bytes(),
        )))),
        Operator::RefNull { hty } => {
            let vt = match hty {
                wasmparser::HeapType::Abstract {
                    ty: wasmparser::AbstractHeapType::Extern,
                    ..
                } => ValType::ExternRef,
                _ => ValType::FuncRef,
            };
            Ok(InitExpr::Const(vt.default_val()))
        }
        Operator::RefFunc { function_index } => {
            Ok(InitExpr::Const(WasmVal::FuncRef(Some(function_index))))
        }
        Operator::GlobalGet { global_index } => Ok(InitExpr::GlobalGet(global_index)),
        other => Err(WasmError::Unsupported(format!("init expr {other:?}"))),
    }
}

fn decode_function_body(
    type_idx: u32,
    body: &wasmparser::FunctionBody<'_>,
) -> Result<CompiledFunc, WasmError> {
    let mut locals = Vec::new();
    let locals_reader = body
        .get_locals_reader()
        .map_err(|e| WasmError::Decode(e.to_string()))?;
    for entry in locals_reader {
        let (count, vt) = entry.map_err(|e| WasmError::Decode(e.to_string()))?;
        let converted = convert_val_type(vt)?;
        for _ in 0..count {
            locals.push(converted);
        }
    }

    let mut ops = Vec::new();
    // Control-flow stack: `(open_pc, Option<else_pc>)` for O(1) structured jump patching.
    let mut cf_stack: Vec<(usize, Option<usize>)> = Vec::new();
    let ops_reader = body
        .get_operators_reader()
        .map_err(|e| WasmError::Decode(e.to_string()))?;

    for op in ops_reader {
        let op = op.map_err(|e| WasmError::Decode(e.to_string()))?;
        let instr = match op {
            Operator::Unreachable => Instr::Unreachable,
            Operator::Nop => Instr::Nop,
            Operator::Block { blockty } => {
                let pc = ops.len();
                cf_stack.push((pc, None));
                Instr::Block {
                    sig: convert_block_sig(blockty)?,
                    end_pc: 0,
                }
            }
            Operator::Loop { blockty } => {
                let pc = ops.len();
                cf_stack.push((pc, None));
                Instr::Loop {
                    sig: convert_block_sig(blockty)?,
                    end_pc: 0,
                }
            }
            Operator::If { blockty } => {
                let pc = ops.len();
                cf_stack.push((pc, None));
                Instr::If {
                    sig: convert_block_sig(blockty)?,
                    else_pc: None,
                    end_pc: 0,
                }
            }
            Operator::Else => {
                let else_pc = ops.len();
                if let Some((open_pc, else_slot)) = cf_stack.last_mut() {
                    *else_slot = Some(else_pc);
                    if let Some(Instr::If { else_pc: ep, .. }) = ops.get_mut(*open_pc) {
                        *ep = Some(else_pc);
                    }
                }
                Instr::Else { end_pc: 0 }
            }
            Operator::End => {
                let end_pc = ops.len();
                if let Some((open_pc, else_slot)) = cf_stack.pop() {
                    if let Some(
                        Instr::Block { end_pc: e, .. }
                        | Instr::Loop { end_pc: e, .. }
                        | Instr::If { end_pc: e, .. },
                    ) = ops.get_mut(open_pc)
                    {
                        *e = end_pc;
                    }
                    if let Some(ep) = else_slot
                        && let Some(Instr::Else { end_pc: e }) = ops.get_mut(ep)
                    {
                        *e = end_pc;
                    }
                }
                Instr::End
            }
            Operator::Br { relative_depth } => Instr::Br(relative_depth),
            Operator::BrIf { relative_depth } => Instr::BrIf(relative_depth),
            Operator::BrTable { targets } => {
                let mut list = Vec::new();
                for t in targets.targets() {
                    list.push(t.map_err(|e| WasmError::Decode(e.to_string()))?);
                }
                Instr::BrTable {
                    targets: list,
                    default: targets.default(),
                }
            }
            Operator::Return => Instr::Return,
            Operator::Call { function_index } => Instr::Call(function_index),
            Operator::CallIndirect {
                type_index,
                table_index,
            } => Instr::CallIndirect {
                type_idx: type_index,
                table_idx: table_index,
            },
            Operator::Drop => Instr::Drop,
            Operator::Select | Operator::TypedSelect { .. } => Instr::Select,
            Operator::LocalGet { local_index } => Instr::LocalGet(local_index),
            Operator::LocalSet { local_index } => Instr::LocalSet(local_index),
            Operator::LocalTee { local_index } => Instr::LocalTee(local_index),
            Operator::GlobalGet { global_index } => Instr::GlobalGet(global_index),
            Operator::GlobalSet { global_index } => Instr::GlobalSet(global_index),
            Operator::RefNull { hty } => {
                let vt = match hty {
                    wasmparser::HeapType::Abstract {
                        ty: wasmparser::AbstractHeapType::Extern,
                        ..
                    } => ValType::ExternRef,
                    _ => ValType::FuncRef,
                };
                Instr::RefNull(vt)
            }
            Operator::RefIsNull => Instr::RefIsNull,
            Operator::RefFunc { function_index } => Instr::RefFunc(function_index),
            Operator::TableGet { table } => Instr::TableGet(table),
            Operator::TableSet { table } => Instr::TableSet(table),
            Operator::TableSize { table } => Instr::TableSize(table),
            Operator::TableGrow { table } => Instr::TableGrow(table),
            Operator::TableFill { table } => Instr::TableFill(table),
            Operator::TableCopy {
                dst_table,
                src_table,
            } => Instr::TableCopy {
                dst: dst_table,
                src: src_table,
            },
            Operator::TableInit { elem_index, table } => Instr::TableInit {
                elem: elem_index,
                table,
            },
            Operator::ElemDrop { elem_index } => Instr::ElemDrop(elem_index),
            Operator::I32Load { memarg } => Instr::Load {
                op: LoadOp::I32,
                offset: memarg.offset,
            },
            Operator::I64Load { memarg } => Instr::Load {
                op: LoadOp::I64,
                offset: memarg.offset,
            },
            Operator::F32Load { memarg } => Instr::Load {
                op: LoadOp::F32,
                offset: memarg.offset,
            },
            Operator::F64Load { memarg } => Instr::Load {
                op: LoadOp::F64,
                offset: memarg.offset,
            },
            Operator::I32Load8S { memarg } => Instr::Load {
                op: LoadOp::I32Load8S,
                offset: memarg.offset,
            },
            Operator::I32Load8U { memarg } => Instr::Load {
                op: LoadOp::I32Load8U,
                offset: memarg.offset,
            },
            Operator::I32Load16S { memarg } => Instr::Load {
                op: LoadOp::I32Load16S,
                offset: memarg.offset,
            },
            Operator::I32Load16U { memarg } => Instr::Load {
                op: LoadOp::I32Load16U,
                offset: memarg.offset,
            },
            Operator::I64Load8S { memarg } => Instr::Load {
                op: LoadOp::I64Load8S,
                offset: memarg.offset,
            },
            Operator::I64Load8U { memarg } => Instr::Load {
                op: LoadOp::I64Load8U,
                offset: memarg.offset,
            },
            Operator::I64Load16S { memarg } => Instr::Load {
                op: LoadOp::I64Load16S,
                offset: memarg.offset,
            },
            Operator::I64Load16U { memarg } => Instr::Load {
                op: LoadOp::I64Load16U,
                offset: memarg.offset,
            },
            Operator::I64Load32S { memarg } => Instr::Load {
                op: LoadOp::I64Load32S,
                offset: memarg.offset,
            },
            Operator::I64Load32U { memarg } => Instr::Load {
                op: LoadOp::I64Load32U,
                offset: memarg.offset,
            },
            Operator::V128Load { memarg } => Instr::Load {
                op: LoadOp::V128,
                offset: memarg.offset,
            },
            Operator::I32Store { memarg } => Instr::Store {
                op: StoreOp::I32,
                offset: memarg.offset,
            },
            Operator::I64Store { memarg } => Instr::Store {
                op: StoreOp::I64,
                offset: memarg.offset,
            },
            Operator::F32Store { memarg } => Instr::Store {
                op: StoreOp::F32,
                offset: memarg.offset,
            },
            Operator::F64Store { memarg } => Instr::Store {
                op: StoreOp::F64,
                offset: memarg.offset,
            },
            Operator::I32Store8 { memarg } => Instr::Store {
                op: StoreOp::I32Store8,
                offset: memarg.offset,
            },
            Operator::I32Store16 { memarg } => Instr::Store {
                op: StoreOp::I32Store16,
                offset: memarg.offset,
            },
            Operator::I64Store8 { memarg } => Instr::Store {
                op: StoreOp::I64Store8,
                offset: memarg.offset,
            },
            Operator::I64Store16 { memarg } => Instr::Store {
                op: StoreOp::I64Store16,
                offset: memarg.offset,
            },
            Operator::I64Store32 { memarg } => Instr::Store {
                op: StoreOp::I64Store32,
                offset: memarg.offset,
            },
            Operator::V128Store { memarg } => Instr::Store {
                op: StoreOp::V128,
                offset: memarg.offset,
            },
            Operator::MemorySize { .. } => Instr::MemorySize,
            Operator::MemoryGrow { .. } => Instr::MemoryGrow,
            Operator::MemoryCopy { .. } => Instr::MemoryCopy,
            Operator::MemoryFill { .. } => Instr::MemoryFill,
            Operator::MemoryInit { data_index, .. } => Instr::MemoryInit(data_index),
            Operator::DataDrop { data_index } => Instr::DataDrop(data_index),
            Operator::I32Const { value } => Instr::I32Const(value),
            Operator::I64Const { value } => Instr::I64Const(value),
            Operator::F32Const { value } => Instr::F32Const(f32::from_bits(value.bits())),
            Operator::F64Const { value } => Instr::F64Const(f64::from_bits(value.bits())),
            Operator::V128Const { value } => Instr::V128Const(u128::from_le_bytes(*value.bytes())),
            // i32
            Operator::I32Eqz => Instr::I32Un(I32UnOp::Eqz),
            Operator::I32Clz => Instr::I32Un(I32UnOp::Clz),
            Operator::I32Ctz => Instr::I32Un(I32UnOp::Ctz),
            Operator::I32Popcnt => Instr::I32Un(I32UnOp::Popcnt),
            Operator::I32Extend8S => Instr::I32Un(I32UnOp::Extend8S),
            Operator::I32Extend16S => Instr::I32Un(I32UnOp::Extend16S),
            Operator::I32Eq => Instr::I32Bin(I32BinOp::Eq),
            Operator::I32Ne => Instr::I32Bin(I32BinOp::Ne),
            Operator::I32LtS => Instr::I32Bin(I32BinOp::LtS),
            Operator::I32LtU => Instr::I32Bin(I32BinOp::LtU),
            Operator::I32GtS => Instr::I32Bin(I32BinOp::GtS),
            Operator::I32GtU => Instr::I32Bin(I32BinOp::GtU),
            Operator::I32LeS => Instr::I32Bin(I32BinOp::LeS),
            Operator::I32LeU => Instr::I32Bin(I32BinOp::LeU),
            Operator::I32GeS => Instr::I32Bin(I32BinOp::GeS),
            Operator::I32GeU => Instr::I32Bin(I32BinOp::GeU),
            Operator::I32Add => Instr::I32Bin(I32BinOp::Add),
            Operator::I32Sub => Instr::I32Bin(I32BinOp::Sub),
            Operator::I32Mul => Instr::I32Bin(I32BinOp::Mul),
            Operator::I32DivS => Instr::I32Bin(I32BinOp::DivS),
            Operator::I32DivU => Instr::I32Bin(I32BinOp::DivU),
            Operator::I32RemS => Instr::I32Bin(I32BinOp::RemS),
            Operator::I32RemU => Instr::I32Bin(I32BinOp::RemU),
            Operator::I32And => Instr::I32Bin(I32BinOp::And),
            Operator::I32Or => Instr::I32Bin(I32BinOp::Or),
            Operator::I32Xor => Instr::I32Bin(I32BinOp::Xor),
            Operator::I32Shl => Instr::I32Bin(I32BinOp::Shl),
            Operator::I32ShrS => Instr::I32Bin(I32BinOp::ShrS),
            Operator::I32ShrU => Instr::I32Bin(I32BinOp::ShrU),
            Operator::I32Rotl => Instr::I32Bin(I32BinOp::Rotl),
            Operator::I32Rotr => Instr::I32Bin(I32BinOp::Rotr),
            // i64
            Operator::I64Eqz => Instr::I64Un(I64UnOp::Eqz),
            Operator::I64Clz => Instr::I64Un(I64UnOp::Clz),
            Operator::I64Ctz => Instr::I64Un(I64UnOp::Ctz),
            Operator::I64Popcnt => Instr::I64Un(I64UnOp::Popcnt),
            Operator::I64Extend8S => Instr::I64Un(I64UnOp::Extend8S),
            Operator::I64Extend16S => Instr::I64Un(I64UnOp::Extend16S),
            Operator::I64Extend32S => Instr::I64Un(I64UnOp::Extend32S),
            Operator::I64Eq => Instr::I64Bin(I64BinOp::Eq),
            Operator::I64Ne => Instr::I64Bin(I64BinOp::Ne),
            Operator::I64LtS => Instr::I64Bin(I64BinOp::LtS),
            Operator::I64LtU => Instr::I64Bin(I64BinOp::LtU),
            Operator::I64GtS => Instr::I64Bin(I64BinOp::GtS),
            Operator::I64GtU => Instr::I64Bin(I64BinOp::GtU),
            Operator::I64LeS => Instr::I64Bin(I64BinOp::LeS),
            Operator::I64LeU => Instr::I64Bin(I64BinOp::LeU),
            Operator::I64GeS => Instr::I64Bin(I64BinOp::GeS),
            Operator::I64GeU => Instr::I64Bin(I64BinOp::GeU),
            Operator::I64Add => Instr::I64Bin(I64BinOp::Add),
            Operator::I64Sub => Instr::I64Bin(I64BinOp::Sub),
            Operator::I64Mul => Instr::I64Bin(I64BinOp::Mul),
            Operator::I64DivS => Instr::I64Bin(I64BinOp::DivS),
            Operator::I64DivU => Instr::I64Bin(I64BinOp::DivU),
            Operator::I64RemS => Instr::I64Bin(I64BinOp::RemS),
            Operator::I64RemU => Instr::I64Bin(I64BinOp::RemU),
            Operator::I64And => Instr::I64Bin(I64BinOp::And),
            Operator::I64Or => Instr::I64Bin(I64BinOp::Or),
            Operator::I64Xor => Instr::I64Bin(I64BinOp::Xor),
            Operator::I64Shl => Instr::I64Bin(I64BinOp::Shl),
            Operator::I64ShrS => Instr::I64Bin(I64BinOp::ShrS),
            Operator::I64ShrU => Instr::I64Bin(I64BinOp::ShrU),
            Operator::I64Rotl => Instr::I64Bin(I64BinOp::Rotl),
            Operator::I64Rotr => Instr::I64Bin(I64BinOp::Rotr),
            // f32
            Operator::F32Abs => Instr::F32Un(F32UnOp::Abs),
            Operator::F32Neg => Instr::F32Un(F32UnOp::Neg),
            Operator::F32Ceil => Instr::F32Un(F32UnOp::Ceil),
            Operator::F32Floor => Instr::F32Un(F32UnOp::Floor),
            Operator::F32Trunc => Instr::F32Un(F32UnOp::Trunc),
            Operator::F32Nearest => Instr::F32Un(F32UnOp::Nearest),
            Operator::F32Sqrt => Instr::F32Un(F32UnOp::Sqrt),
            Operator::F32Eq => Instr::F32Bin(F32BinOp::Eq),
            Operator::F32Ne => Instr::F32Bin(F32BinOp::Ne),
            Operator::F32Lt => Instr::F32Bin(F32BinOp::Lt),
            Operator::F32Gt => Instr::F32Bin(F32BinOp::Gt),
            Operator::F32Le => Instr::F32Bin(F32BinOp::Le),
            Operator::F32Ge => Instr::F32Bin(F32BinOp::Ge),
            Operator::F32Add => Instr::F32Bin(F32BinOp::Add),
            Operator::F32Sub => Instr::F32Bin(F32BinOp::Sub),
            Operator::F32Mul => Instr::F32Bin(F32BinOp::Mul),
            Operator::F32Div => Instr::F32Bin(F32BinOp::Div),
            Operator::F32Min => Instr::F32Bin(F32BinOp::Min),
            Operator::F32Max => Instr::F32Bin(F32BinOp::Max),
            Operator::F32Copysign => Instr::F32Bin(F32BinOp::Copysign),
            // f64
            Operator::F64Abs => Instr::F64Un(F64UnOp::Abs),
            Operator::F64Neg => Instr::F64Un(F64UnOp::Neg),
            Operator::F64Ceil => Instr::F64Un(F64UnOp::Ceil),
            Operator::F64Floor => Instr::F64Un(F64UnOp::Floor),
            Operator::F64Trunc => Instr::F64Un(F64UnOp::Trunc),
            Operator::F64Nearest => Instr::F64Un(F64UnOp::Nearest),
            Operator::F64Sqrt => Instr::F64Un(F64UnOp::Sqrt),
            Operator::F64Eq => Instr::F64Bin(F64BinOp::Eq),
            Operator::F64Ne => Instr::F64Bin(F64BinOp::Ne),
            Operator::F64Lt => Instr::F64Bin(F64BinOp::Lt),
            Operator::F64Gt => Instr::F64Bin(F64BinOp::Gt),
            Operator::F64Le => Instr::F64Bin(F64BinOp::Le),
            Operator::F64Ge => Instr::F64Bin(F64BinOp::Ge),
            Operator::F64Add => Instr::F64Bin(F64BinOp::Add),
            Operator::F64Sub => Instr::F64Bin(F64BinOp::Sub),
            Operator::F64Mul => Instr::F64Bin(F64BinOp::Mul),
            Operator::F64Div => Instr::F64Bin(F64BinOp::Div),
            Operator::F64Min => Instr::F64Bin(F64BinOp::Min),
            Operator::F64Max => Instr::F64Bin(F64BinOp::Max),
            Operator::F64Copysign => Instr::F64Bin(F64BinOp::Copysign),
            // Conversions
            Operator::I32WrapI64 => Instr::Conv(ConvOp::I32WrapI64),
            Operator::I32TruncF32S => Instr::Conv(ConvOp::I32TruncF32S),
            Operator::I32TruncF32U => Instr::Conv(ConvOp::I32TruncF32U),
            Operator::I32TruncF64S => Instr::Conv(ConvOp::I32TruncF64S),
            Operator::I32TruncF64U => Instr::Conv(ConvOp::I32TruncF64U),
            Operator::I32TruncSatF32S => Instr::Conv(ConvOp::I32TruncSatF32S),
            Operator::I32TruncSatF32U => Instr::Conv(ConvOp::I32TruncSatF32U),
            Operator::I32TruncSatF64S => Instr::Conv(ConvOp::I32TruncSatF64S),
            Operator::I32TruncSatF64U => Instr::Conv(ConvOp::I32TruncSatF64U),
            Operator::I64ExtendI32S => Instr::Conv(ConvOp::I64ExtendI32S),
            Operator::I64ExtendI32U => Instr::Conv(ConvOp::I64ExtendI32U),
            Operator::I64TruncF32S => Instr::Conv(ConvOp::I64TruncF32S),
            Operator::I64TruncF32U => Instr::Conv(ConvOp::I64TruncF32U),
            Operator::I64TruncF64S => Instr::Conv(ConvOp::I64TruncF64S),
            Operator::I64TruncF64U => Instr::Conv(ConvOp::I64TruncF64U),
            Operator::I64TruncSatF32S => Instr::Conv(ConvOp::I64TruncSatF32S),
            Operator::I64TruncSatF32U => Instr::Conv(ConvOp::I64TruncSatF32U),
            Operator::I64TruncSatF64S => Instr::Conv(ConvOp::I64TruncSatF64S),
            Operator::I64TruncSatF64U => Instr::Conv(ConvOp::I64TruncSatF64U),
            Operator::F32ConvertI32S => Instr::Conv(ConvOp::F32ConvertI32S),
            Operator::F32ConvertI32U => Instr::Conv(ConvOp::F32ConvertI32U),
            Operator::F32ConvertI64S => Instr::Conv(ConvOp::F32ConvertI64S),
            Operator::F32ConvertI64U => Instr::Conv(ConvOp::F32ConvertI64U),
            Operator::F32DemoteF64 => Instr::Conv(ConvOp::F32DemoteF64),
            Operator::F64ConvertI32S => Instr::Conv(ConvOp::F64ConvertI32S),
            Operator::F64ConvertI32U => Instr::Conv(ConvOp::F64ConvertI32U),
            Operator::F64ConvertI64S => Instr::Conv(ConvOp::F64ConvertI64S),
            Operator::F64ConvertI64U => Instr::Conv(ConvOp::F64ConvertI64U),
            Operator::F64PromoteF32 => Instr::Conv(ConvOp::F64PromoteF32),
            Operator::I32ReinterpretF32 => Instr::Conv(ConvOp::I32ReinterpretF32),
            Operator::I64ReinterpretF64 => Instr::Conv(ConvOp::I64ReinterpretF64),
            Operator::F32ReinterpretI32 => Instr::Conv(ConvOp::F32ReinterpretI32),
            Operator::F64ReinterpretI64 => Instr::Conv(ConvOp::F64ReinterpretI64),
            // SIMD128 core ops
            Operator::I8x16Splat => Instr::Simd(SimdOp::I8x16Splat),
            Operator::I16x8Splat => Instr::Simd(SimdOp::I16x8Splat),
            Operator::I32x4Splat => Instr::Simd(SimdOp::I32x4Splat),
            Operator::I64x2Splat => Instr::Simd(SimdOp::I64x2Splat),
            Operator::F32x4Splat => Instr::Simd(SimdOp::F32x4Splat),
            Operator::F64x2Splat => Instr::Simd(SimdOp::F64x2Splat),
            Operator::I8x16ExtractLaneS { lane } => Instr::Simd(SimdOp::I8x16ExtractLaneS(lane)),
            Operator::I8x16ExtractLaneU { lane } => Instr::Simd(SimdOp::I8x16ExtractLaneU(lane)),
            Operator::I16x8ExtractLaneS { lane } => Instr::Simd(SimdOp::I16x8ExtractLaneS(lane)),
            Operator::I16x8ExtractLaneU { lane } => Instr::Simd(SimdOp::I16x8ExtractLaneU(lane)),
            Operator::I32x4ExtractLane { lane } => Instr::Simd(SimdOp::I32x4ExtractLane(lane)),
            Operator::I64x2ExtractLane { lane } => Instr::Simd(SimdOp::I64x2ExtractLane(lane)),
            Operator::F32x4ExtractLane { lane } => Instr::Simd(SimdOp::F32x4ExtractLane(lane)),
            Operator::F64x2ExtractLane { lane } => Instr::Simd(SimdOp::F64x2ExtractLane(lane)),
            Operator::I8x16ReplaceLane { lane } => Instr::Simd(SimdOp::I8x16ReplaceLane(lane)),
            Operator::I16x8ReplaceLane { lane } => Instr::Simd(SimdOp::I16x8ReplaceLane(lane)),
            Operator::I32x4ReplaceLane { lane } => Instr::Simd(SimdOp::I32x4ReplaceLane(lane)),
            Operator::I64x2ReplaceLane { lane } => Instr::Simd(SimdOp::I64x2ReplaceLane(lane)),
            Operator::F32x4ReplaceLane { lane } => Instr::Simd(SimdOp::F32x4ReplaceLane(lane)),
            Operator::F64x2ReplaceLane { lane } => Instr::Simd(SimdOp::F64x2ReplaceLane(lane)),
            Operator::V128Not => Instr::Simd(SimdOp::V128Not),
            Operator::V128And => Instr::Simd(SimdOp::V128And),
            Operator::V128AndNot => Instr::Simd(SimdOp::V128AndNot),
            Operator::V128Or => Instr::Simd(SimdOp::V128Or),
            Operator::V128Xor => Instr::Simd(SimdOp::V128Xor),
            Operator::V128Bitselect => Instr::Simd(SimdOp::V128Bitselect),
            Operator::V128AnyTrue => Instr::Simd(SimdOp::V128AnyTrue),
            Operator::I8x16Add => Instr::Simd(SimdOp::I8x16Add),
            Operator::I8x16Sub => Instr::Simd(SimdOp::I8x16Sub),
            Operator::I8x16Swizzle => Instr::Simd(SimdOp::I8x16Swizzle),
            Operator::I8x16Shuffle { lanes } => Instr::Simd(SimdOp::I8x16Shuffle(lanes)),
            Operator::I16x8Add => Instr::Simd(SimdOp::I16x8Add),
            Operator::I16x8Sub => Instr::Simd(SimdOp::I16x8Sub),
            Operator::I16x8Mul => Instr::Simd(SimdOp::I16x8Mul),
            Operator::I32x4Add => Instr::Simd(SimdOp::I32x4Add),
            Operator::I32x4Sub => Instr::Simd(SimdOp::I32x4Sub),
            Operator::I32x4Mul => Instr::Simd(SimdOp::I32x4Mul),
            Operator::I32x4MinS => Instr::Simd(SimdOp::I32x4MinS),
            Operator::I32x4MaxS => Instr::Simd(SimdOp::I32x4MaxS),
            Operator::I32x4Eq => Instr::Simd(SimdOp::I32x4Eq),
            Operator::I32x4AllTrue => Instr::Simd(SimdOp::I32x4AllTrue),
            Operator::I64x2Add => Instr::Simd(SimdOp::I64x2Add),
            Operator::I64x2Sub => Instr::Simd(SimdOp::I64x2Sub),
            Operator::F32x4Add => Instr::Simd(SimdOp::F32x4Add),
            Operator::F32x4Sub => Instr::Simd(SimdOp::F32x4Sub),
            Operator::F32x4Mul => Instr::Simd(SimdOp::F32x4Mul),
            Operator::F32x4Div => Instr::Simd(SimdOp::F32x4Div),
            Operator::F32x4Sqrt => Instr::Simd(SimdOp::F32x4Sqrt),
            Operator::F32x4Min => Instr::Simd(SimdOp::F32x4Min),
            Operator::F32x4Max => Instr::Simd(SimdOp::F32x4Max),
            Operator::F64x2Add => Instr::Simd(SimdOp::F64x2Add),
            Operator::F64x2Sub => Instr::Simd(SimdOp::F64x2Sub),
            Operator::F64x2Mul => Instr::Simd(SimdOp::F64x2Mul),
            Operator::F64x2Div => Instr::Simd(SimdOp::F64x2Div),
            other => return Err(WasmError::Unsupported(format!("{other:?}"))),
        };
        ops.push(instr);
    }

    Ok(CompiledFunc {
        type_idx,
        locals,
        ops,
    })
}
