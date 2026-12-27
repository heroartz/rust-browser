//! Compact Windows x86_64 Baseline JIT for hot `velo-js` bytecode functions.
//!
//! Compiles hot integer/boolean/loop bytecode chunks directly into native x86_64 machine
//! code allocated via `VirtualAlloc(PAGE_READWRITE)` and protected W^X with
//! `VirtualProtect(PAGE_EXECUTE_READ)`. Any unsupported opcode, type mismatch, signed
//! 32-bit overflow, or non-integer division safely deoptimizes back to the bytecode VM.

use crate::ast::{BinOp, UnaryOp};
use crate::bytecode::{Chunk, Op};
use crate::value::JsVal;
use std::rc::Rc;

const TAG_INT32_HI16: u32 = 0xFFFC;
const TAG_BOOL_HI16: u32 = 0xFFFB;
const TAG_INT32_FULL: u64 = 0xFFFC_0000_0000_0000;
const TAG_BOOL_FULL: u64 = 0xFFFB_0000_0000_0000;

/// Hotness thresholds for tiering up into the x86_64 Baseline JIT.
pub const JIT_HOT_CALL_THRESHOLD: u32 = 16;
pub const JIT_HOT_LOOP_THRESHOLD: u32 = 64;

/// Runtime statistics tracked per `Vm` for profiling and verification.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JitStats {
    pub compilations: u64,
    pub executions: u64,
    pub deopts: u64,
    pub unsupported_bails: u64,
}

/// Compilation tier state cached on each `Chunk`.
#[derive(Debug, Default)]
pub enum JitTierState {
    #[default]
    Interpreted,
    Compiled(Rc<CompiledJitFn>),
    Unsupported,
}

/// Outcome of invoking a JIT-compiled function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JitOutcome {
    Ok(JsVal),
    Deopt,
}

#[cfg(all(windows, target_arch = "x86_64"))]
type JitEntryFn = unsafe extern "C" fn(locals_ptr: *mut u64, out_result: *mut u64) -> u32;

/// Owned W^X executable code buffer (`VirtualAlloc` -> `PAGE_EXECUTE_READ` -> `VirtualFree`).
pub struct CompiledJitFn {
    #[cfg(all(windows, target_arch = "x86_64"))]
    ptr: *mut u8,
    code_len: usize,
    local_count: usize,
}

impl std::fmt::Debug for CompiledJitFn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledJitFn")
            .field("code_len", &self.code_len)
            .field("local_count", &self.local_count)
            .finish_non_exhaustive()
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
impl Drop for CompiledJitFn {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was allocated by `VirtualAlloc` with `MEM_COMMIT | MEM_RESERVE`
            // and is freed exactly once when `CompiledJitFn` drops.
            unsafe {
                let _ = windows::Win32::System::Memory::VirtualFree(
                    self.ptr.cast(),
                    0,
                    windows::Win32::System::Memory::MEM_RELEASE,
                );
            }
        }
    }
}

impl CompiledJitFn {
    #[must_use]
    pub const fn code_len(&self) -> usize {
        self.code_len
    }

    /// Executes the compiled native x86_64 code over `locals` (NaN-boxed `JsVal` bits).
    #[cfg(all(windows, target_arch = "x86_64"))]
    pub fn execute(&self, locals: &mut [u64]) -> JitOutcome {
        if locals.len() < self.local_count || self.ptr.is_null() {
            return JitOutcome::Deopt;
        }
        let mut out_bits: u64 = JsVal::UNDEFINED.raw_bits();
        // SAFETY: `self.ptr` points to verified, immutable `PAGE_EXECUTE_READ` x86_64 machine code
        // following Microsoft x64 ABI `(rcx = locals_ptr, rdx = out_result) -> eax (0=ok, 1=deopt)`,
        // accessing only `locals[0..self.local_count]` and `*out_result`.
        let status = unsafe {
            let entry: JitEntryFn = std::mem::transmute(self.ptr);
            entry(locals.as_mut_ptr(), &raw mut out_bits)
        };
        if status == 0 {
            JitOutcome::Ok(JsVal::from_raw_bits(out_bits))
        } else {
            JitOutcome::Deopt
        }
    }

    #[cfg(not(all(windows, target_arch = "x86_64")))]
    pub fn execute(&self, _locals: &mut [u64]) -> JitOutcome {
        JitOutcome::Deopt
    }
}

/// Attempts to compile a hot pure-local/arithmetic/loop `Chunk` into native x86_64 code.
/// Returns `None` when the chunk contains unsupported opcodes (falls back cleanly to bytecode VM).
#[cfg(all(windows, target_arch = "x86_64"))]
pub fn compile_chunk(chunk: &Chunk) -> Option<CompiledJitFn> {
    if chunk.is_async
        || chunk.is_script
        || chunk.has_rest_param
        || !chunk.upvalues.is_empty()
        || usize::from(chunk.local_count) > 256
    {
        return None;
    }

    // Pre-validate that every opcode in the chunk is supported by the baseline JIT
    for op in &chunk.code {
        if !is_supported_op(op, &chunk.constants) {
            return None;
        }
    }

    let mut em = X64Emitter::new();
    let local_count = usize::from(chunk.local_count);

    // Microsoft x64 prologue: save all callee-saved registers used (7 * 8 = 56 bytes below rbp).
    // rbx = locals_ptr (rcx), rsi = out_result (rdx), r14 = TAG_INT32, r15 = TAG_BOOL.
    em.push_reg(RBP);
    em.mov_r64_r64(RBP, RSP);
    em.push_reg(RBX);
    em.push_reg(RSI);
    em.push_reg(RDI);
    em.push_reg(R12);
    em.push_reg(R13);
    em.push_reg(R14);
    em.push_reg(R15);

    em.mov_r64_r64(RBX, RCX);
    em.mov_r64_r64(RSI, RDX);
    em.mov_r64_imm64(R14, TAG_INT32_FULL);
    em.mov_r64_imm64(R15, TAG_BOOL_FULL);

    let mut op_offsets = Vec::with_capacity(chunk.code.len() + 1);
    let mut jump_patches: Vec<(usize, usize)> = Vec::new();
    let mut deopt_patches: Vec<usize> = Vec::new();
    let mut epilogue_patches: Vec<usize> = Vec::new();

    for op in &chunk.code {
        op_offsets.push(em.pos());
        match *op {
            Op::Const(idx) => {
                let val = chunk.constants[usize::from(idx)];
                em.mov_r64_imm64(RAX, val.raw_bits());
                em.push_reg(RAX);
            }
            Op::Undefined => {
                em.mov_r64_imm64(RAX, JsVal::UNDEFINED.raw_bits());
                em.push_reg(RAX);
            }
            Op::Null => {
                em.mov_r64_imm64(RAX, JsVal::NULL.raw_bits());
                em.push_reg(RAX);
            }
            Op::True => {
                em.mov_r64_imm64(RAX, JsVal::TRUE.raw_bits());
                em.push_reg(RAX);
            }
            Op::False => {
                em.mov_r64_imm64(RAX, JsVal::FALSE.raw_bits());
                em.push_reg(RAX);
            }
            Op::Pop => {
                em.pop_reg(RAX);
            }
            Op::Dup => {
                em.mov_rax_rsp_top();
                em.push_reg(RAX);
            }
            Op::GetLocal(slot) => {
                let disp = i32::from(slot) * 8;
                em.mov_r64_mem_rbx(RAX, disp);
                em.push_reg(RAX);
            }
            Op::SetLocal(slot) => {
                // `Op::SetLocal` peeks the top of stack without popping (JS assignment expression).
                let disp = i32::from(slot) * 8;
                em.mov_rax_rsp_top();
                em.mov_mem_rbx_r64(disp, RAX);
            }
            Op::Unary(uop) => {
                em.pop_reg(RAX);
                match uop {
                    UnaryOp::Neg => {
                        emit_guard_int32(&mut em, RAX, &mut deopt_patches);
                        // `-0` produces `-0.0` (Float) in JS -> deopt if eax == 0
                        em.test_eax_eax();
                        deopt_patches.push(em.jcc_rel32_placeholder(JCC_E));
                        em.neg_eax();
                        // `neg i32::MIN` sets OF -> deopt to f64
                        deopt_patches.push(em.jcc_rel32_placeholder(JCC_O));
                        emit_box_int32_push(&mut em);
                    }
                    UnaryOp::Pos => {
                        emit_guard_int32(&mut em, RAX, &mut deopt_patches);
                        em.push_reg(RAX);
                    }
                    UnaryOp::BitNot => {
                        emit_guard_int32(&mut em, RAX, &mut deopt_patches);
                        em.not_eax();
                        emit_box_int32_push(&mut em);
                    }
                    UnaryOp::Not => {
                        emit_truthy_to_eax(&mut em, &mut deopt_patches);
                        // Invert 0 <-> 1
                        em.xor_eax_imm8(1);
                        em.or_r64_r64(RAX, R15);
                        em.push_reg(RAX);
                    }
                    UnaryOp::Void => {
                        em.mov_r64_imm64(RAX, JsVal::UNDEFINED.raw_bits());
                        em.push_reg(RAX);
                    }
                    UnaryOp::Typeof => return None,
                }
            }
            Op::Binary(bop) => {
                em.pop_reg(RCX); // rhs
                em.pop_reg(RAX); // lhs
                emit_guard_int32(&mut em, RAX, &mut deopt_patches);
                emit_guard_int32(&mut em, RCX, &mut deopt_patches);
                match bop {
                    BinOp::Add => {
                        em.add_eax_ecx();
                        deopt_patches.push(em.jcc_rel32_placeholder(JCC_O));
                        emit_box_int32_push(&mut em);
                    }
                    BinOp::Sub => {
                        em.sub_eax_ecx();
                        deopt_patches.push(em.jcc_rel32_placeholder(JCC_O));
                        emit_box_int32_push(&mut em);
                    }
                    BinOp::Mul => {
                        // Preserve sign bits to catch `0 * negative` (`-0.0`) -> deopt
                        em.mov_r32_r32(R8, RAX);
                        em.mov_r32_r32(R9, RCX);
                        em.imul_eax_ecx();
                        deopt_patches.push(em.jcc_rel32_placeholder(JCC_O));
                        // If result == 0 and (lhs ^ rhs) < 0, must be -0.0 -> deopt
                        em.test_eax_eax();
                        let skip_neg_zero = em.jcc_rel32_placeholder(JCC_NE);
                        em.xor_r32_r32(R8, R9);
                        em.test_r32_r32(R8, R8);
                        deopt_patches.push(em.jcc_rel32_placeholder(JCC_S));
                        em.patch_rel32(skip_neg_zero, em.pos());
                        emit_box_int32_push(&mut em);
                    }
                    BinOp::Div => {
                        // Deopt on rhs == 0
                        em.test_ecx_ecx();
                        deopt_patches.push(em.jcc_rel32_placeholder(JCC_E));
                        // Deopt on i32::MIN / -1
                        em.cmp_eax_imm32(i32::MIN);
                        let not_min = em.jcc_rel32_placeholder(JCC_NE);
                        em.cmp_ecx_imm32(-1);
                        deopt_patches.push(em.jcc_rel32_placeholder(JCC_E));
                        em.patch_rel32(not_min, em.pos());
                        // Deopt on 0 / negative (`-0.0`)
                        em.test_eax_eax();
                        let not_zero = em.jcc_rel32_placeholder(JCC_NE);
                        em.test_ecx_ecx();
                        deopt_patches.push(em.jcc_rel32_placeholder(JCC_S));
                        em.patch_rel32(not_zero, em.pos());
                        em.cdq();
                        em.idiv_ecx();
                        // Non-exact division must produce IEEE-754 float -> deopt if rem != 0
                        em.test_edx_edx();
                        deopt_patches.push(em.jcc_rel32_placeholder(JCC_NE));
                        emit_box_int32_push(&mut em);
                    }
                    BinOp::Mod => {
                        em.test_ecx_ecx();
                        deopt_patches.push(em.jcc_rel32_placeholder(JCC_E));
                        em.cmp_eax_imm32(i32::MIN);
                        let not_min = em.jcc_rel32_placeholder(JCC_NE);
                        em.cmp_ecx_imm32(-1);
                        deopt_patches.push(em.jcc_rel32_placeholder(JCC_E));
                        em.patch_rel32(not_min, em.pos());
                        em.mov_r32_r32(R8, RAX);
                        em.cdq();
                        em.idiv_ecx();
                        // Negative dividend with remainder 0 produces `-0.0` -> deopt
                        em.test_edx_edx();
                        let non_zero_rem = em.jcc_rel32_placeholder(JCC_NE);
                        em.test_r32_r32(R8, R8);
                        deopt_patches.push(em.jcc_rel32_placeholder(JCC_S));
                        em.patch_rel32(non_zero_rem, em.pos());
                        em.mov_r32_r32(RAX, RDX);
                        emit_box_int32_push(&mut em);
                    }
                    BinOp::BitAnd => {
                        em.and_eax_ecx();
                        emit_box_int32_push(&mut em);
                    }
                    BinOp::BitOr => {
                        em.or_eax_ecx();
                        emit_box_int32_push(&mut em);
                    }
                    BinOp::BitXor => {
                        em.xor_eax_ecx();
                        emit_box_int32_push(&mut em);
                    }
                    BinOp::Shl => {
                        em.shl_eax_cl();
                        emit_box_int32_push(&mut em);
                    }
                    BinOp::Shr => {
                        em.sar_eax_cl();
                        emit_box_int32_push(&mut em);
                    }
                    BinOp::Ushr => {
                        em.shr_eax_cl();
                        // If unsigned shift result >= 2^31 (sign bit set), it's f64 in JS -> deopt
                        em.test_eax_eax();
                        deopt_patches.push(em.jcc_rel32_placeholder(JCC_S));
                        emit_box_int32_push(&mut em);
                    }
                    BinOp::Eq | BinOp::StrictEq => {
                        emit_cmp_bool_push(&mut em, SETCC_E);
                    }
                    BinOp::Ne | BinOp::StrictNe => {
                        emit_cmp_bool_push(&mut em, SETCC_NE);
                    }
                    BinOp::Lt => {
                        emit_cmp_bool_push(&mut em, SETCC_L);
                    }
                    BinOp::Le => {
                        emit_cmp_bool_push(&mut em, SETCC_LE);
                    }
                    BinOp::Gt => {
                        emit_cmp_bool_push(&mut em, SETCC_G);
                    }
                    BinOp::Ge => {
                        emit_cmp_bool_push(&mut em, SETCC_GE);
                    }
                    BinOp::Pow | BinOp::Instanceof | BinOp::In => return None,
                }
            }
            Op::Jump(target) => {
                let patch = em.jmp_rel32_placeholder();
                jump_patches.push((patch, target as usize));
            }
            Op::JumpIfFalse(target) => {
                em.pop_reg(RAX);
                emit_truthy_to_eax(&mut em, &mut deopt_patches);
                em.test_eax_eax();
                let patch = em.jcc_rel32_placeholder(JCC_E);
                jump_patches.push((patch, target as usize));
            }
            Op::JumpIfTrue(target) => {
                em.pop_reg(RAX);
                emit_truthy_to_eax(&mut em, &mut deopt_patches);
                em.test_eax_eax();
                let patch = em.jcc_rel32_placeholder(JCC_NE);
                jump_patches.push((patch, target as usize));
            }
            Op::Return => {
                em.pop_reg(RAX);
                em.mov_mem_rsi_r64(0, RAX);
                em.xor_eax_eax();
                epilogue_patches.push(em.jmp_rel32_placeholder());
            }
            _ => return None,
        }
    }

    // Fallthrough implicit `return undefined`
    let end_offset = em.pos();
    op_offsets.push(end_offset);
    em.mov_r64_imm64(RAX, JsVal::UNDEFINED.raw_bits());
    em.mov_mem_rsi_r64(0, RAX);
    em.xor_eax_eax();
    epilogue_patches.push(em.jmp_rel32_placeholder());

    // Patch all bytecode jumps
    for (patch_pos, target_op) in jump_patches {
        let target_byte = *op_offsets.get(target_op)?;
        em.patch_rel32(patch_pos, target_byte);
    }

    // Deopt handler: status = 1, restore stack cleanly via epilogue
    let deopt_offset = em.pos();
    for patch in deopt_patches {
        em.patch_rel32(patch, deopt_offset);
    }
    em.mov_r32_imm32(RAX, 1);

    // Unified epilogue: restore RSP from `[rbp - 56]` so arbitrary operand stack depth unwinds safely
    let epilogue_offset = em.pos();
    for patch in epilogue_patches {
        em.patch_rel32(patch, epilogue_offset);
    }
    em.lea_rsp_rbp_neg56();
    em.pop_reg(R15);
    em.pop_reg(R14);
    em.pop_reg(R13);
    em.pop_reg(R12);
    em.pop_reg(RDI);
    em.pop_reg(RSI);
    em.pop_reg(RBX);
    em.pop_reg(RBP);
    em.ret();

    allocate_executable_rx(&em.buf, local_count)
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
pub fn compile_chunk(_chunk: &Chunk) -> Option<CompiledJitFn> {
    None
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn is_supported_op(op: &Op, constants: &[JsVal]) -> bool {
    match op {
        Op::Const(idx) => constants
            .get(usize::from(*idx))
            .is_some_and(|v| v.as_i32().is_some() || v.as_bool().is_some() || v.is_nullish()),
        Op::Undefined
        | Op::Null
        | Op::True
        | Op::False
        | Op::Pop
        | Op::Dup
        | Op::GetLocal(_)
        | Op::SetLocal(_)
        | Op::Jump(_)
        | Op::JumpIfFalse(_)
        | Op::JumpIfTrue(_)
        | Op::Return => true,
        Op::Unary(u) => !matches!(u, UnaryOp::Typeof),
        Op::Binary(b) => !matches!(b, BinOp::Pow | BinOp::Instanceof | BinOp::In),
        _ => false,
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn allocate_executable_rx(code: &[u8], local_count: usize) -> Option<CompiledJitFn> {
    use windows::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_PROTECTION_FLAGS,
        PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect,
    };

    if code.is_empty() {
        return None;
    }
    let alloc_len = code.len().max(4096);
    // SAFETY: Allocating private RW memory via Win32 `VirtualAlloc`, copying verified x86_64 bytes,
    // and flipping protection to strict W^X `PAGE_EXECUTE_READ` before any execution.
    unsafe {
        let ptr = VirtualAlloc(None, alloc_len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
        if ptr.is_null() {
            return None;
        }
        std::ptr::copy_nonoverlapping(code.as_ptr(), ptr.cast::<u8>(), code.len());
        let mut old_prot = PAGE_PROTECTION_FLAGS(0);
        if VirtualProtect(ptr, alloc_len, PAGE_EXECUTE_READ, &raw mut old_prot).is_err() {
            let _ = VirtualFree(ptr, 0, MEM_RELEASE);
            return None;
        }
        Some(CompiledJitFn {
            ptr: ptr.cast::<u8>(),
            code_len: code.len(),
            local_count,
        })
    }
}

// ---------------------------------------------------------------------------
// Compact original x86_64 instruction emitter (core baseline subset only)
// ---------------------------------------------------------------------------

#[cfg(all(windows, target_arch = "x86_64"))]
const RAX: u8 = 0;
#[cfg(all(windows, target_arch = "x86_64"))]
const RCX: u8 = 1;
#[cfg(all(windows, target_arch = "x86_64"))]
const RDX: u8 = 2;
#[cfg(all(windows, target_arch = "x86_64"))]
const RBX: u8 = 3;
#[cfg(all(windows, target_arch = "x86_64"))]
const RSP: u8 = 4;
#[cfg(all(windows, target_arch = "x86_64"))]
const RBP: u8 = 5;
#[cfg(all(windows, target_arch = "x86_64"))]
const RSI: u8 = 6;
#[cfg(all(windows, target_arch = "x86_64"))]
const RDI: u8 = 7;
#[cfg(all(windows, target_arch = "x86_64"))]
const R8: u8 = 8;
#[cfg(all(windows, target_arch = "x86_64"))]
const R9: u8 = 9;
#[cfg(all(windows, target_arch = "x86_64"))]
const R10: u8 = 10;
#[cfg(all(windows, target_arch = "x86_64"))]
const R12: u8 = 12;
#[cfg(all(windows, target_arch = "x86_64"))]
const R13: u8 = 13;
#[cfg(all(windows, target_arch = "x86_64"))]
const R14: u8 = 14;
#[cfg(all(windows, target_arch = "x86_64"))]
const R15: u8 = 15;

#[cfg(all(windows, target_arch = "x86_64"))]
const JCC_O: u8 = 0x80;
#[cfg(all(windows, target_arch = "x86_64"))]
const JCC_E: u8 = 0x84;
#[cfg(all(windows, target_arch = "x86_64"))]
const JCC_NE: u8 = 0x85;
#[cfg(all(windows, target_arch = "x86_64"))]
const JCC_S: u8 = 0x88;

#[cfg(all(windows, target_arch = "x86_64"))]
const SETCC_E: u8 = 0x94;
#[cfg(all(windows, target_arch = "x86_64"))]
const SETCC_NE: u8 = 0x95;
#[cfg(all(windows, target_arch = "x86_64"))]
const SETCC_L: u8 = 0x9C;
#[cfg(all(windows, target_arch = "x86_64"))]
const SETCC_GE: u8 = 0x9D;
#[cfg(all(windows, target_arch = "x86_64"))]
const SETCC_LE: u8 = 0x9E;
#[cfg(all(windows, target_arch = "x86_64"))]
const SETCC_G: u8 = 0x9F;

#[cfg(all(windows, target_arch = "x86_64"))]
fn emit_guard_int32(em: &mut X64Emitter, reg: u8, deopt_patches: &mut Vec<usize>) {
    em.mov_r64_r64(R10, reg);
    em.shr_r64_imm8(R10, 48);
    em.cmp_r32_imm32(R10, TAG_INT32_HI16);
    deopt_patches.push(em.jcc_rel32_placeholder(JCC_NE));
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn emit_box_int32_push(em: &mut X64Emitter) {
    // Zero-extend `eax` into 64-bit `rax`, then OR with `TAG_INT32` in `r14`
    em.mov_r32_r32(RAX, RAX);
    em.or_r64_r64(RAX, R14);
    em.push_reg(RAX);
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn emit_cmp_bool_push(em: &mut X64Emitter, setcc: u8) {
    em.cmp_eax_ecx();
    em.setcc_al(setcc);
    em.movzx_eax_al();
    em.or_r64_r64(RAX, R15);
    em.push_reg(RAX);
}

/// Evaluates truthiness of NaN-boxed `rax` (handling `Bool` and `Int32`, deopting otherwise)
/// and leaves `0` or `1` in `eax`.
#[cfg(all(windows, target_arch = "x86_64"))]
fn emit_truthy_to_eax(em: &mut X64Emitter, deopt_patches: &mut Vec<usize>) {
    em.mov_r64_r64(R10, RAX);
    em.shr_r64_imm8(R10, 48);
    em.cmp_r32_imm32(R10, TAG_BOOL_HI16);
    let is_bool = em.jcc_rel32_placeholder(JCC_E);
    em.cmp_r32_imm32(R10, TAG_INT32_HI16);
    deopt_patches.push(em.jcc_rel32_placeholder(JCC_NE));
    // Int32 path: eax = (eax != 0)
    em.test_eax_eax();
    em.setcc_al(SETCC_NE);
    em.movzx_eax_al();
    let done = em.jmp_rel32_placeholder();
    // Bool path: low bit of eax is already 0 or 1
    em.patch_rel32(is_bool, em.pos());
    em.and_eax_imm8(1);
    em.patch_rel32(done, em.pos());
}

#[cfg(all(windows, target_arch = "x86_64"))]
struct X64Emitter {
    buf: Vec<u8>,
}

#[cfg(all(windows, target_arch = "x86_64"))]
impl X64Emitter {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(256),
        }
    }

    const fn pos(&self) -> usize {
        self.buf.len()
    }

    const fn rex(w: bool, r: u8, x: u8, b: u8) -> u8 {
        0x40 | ((w as u8) << 3) | (((r >> 3) & 1) << 2) | (((x >> 3) & 1) << 1) | ((b >> 3) & 1)
    }

    const fn modrm(mode: u8, reg: u8, rm: u8) -> u8 {
        (mode << 6) | ((reg & 7) << 3) | (rm & 7)
    }

    fn push_reg(&mut self, reg: u8) {
        if reg >= 8 {
            self.buf.push(0x41);
        }
        self.buf.push(0x50 + (reg & 7));
    }

    fn pop_reg(&mut self, reg: u8) {
        if reg >= 8 {
            self.buf.push(0x41);
        }
        self.buf.push(0x58 + (reg & 7));
    }

    fn ret(&mut self) {
        self.buf.push(0xC3);
    }

    fn lea_rsp_rbp_neg56(&mut self) {
        self.buf
            .extend_from_slice(&[0x48, 0x8D, 0x65, (-56_i8) as u8]);
    }

    fn mov_r64_r64(&mut self, dst: u8, src: u8) {
        self.buf.push(Self::rex(true, src, 0, dst));
        self.buf.push(0x89);
        self.buf.push(Self::modrm(3, src, dst));
    }

    fn mov_r32_r32(&mut self, dst: u8, src: u8) {
        if dst >= 8 || src >= 8 {
            self.buf.push(Self::rex(false, src, 0, dst));
        }
        self.buf.push(0x89);
        self.buf.push(Self::modrm(3, src, dst));
    }

    fn mov_r64_imm64(&mut self, dst: u8, imm: u64) {
        self.buf.push(Self::rex(true, 0, 0, dst));
        self.buf.push(0xB8 + (dst & 7));
        self.buf.extend_from_slice(&imm.to_le_bytes());
    }

    fn mov_r32_imm32(&mut self, dst: u8, imm: u32) {
        if dst >= 8 {
            self.buf.push(Self::rex(false, 0, 0, dst));
        }
        self.buf.push(0xB8 + (dst & 7));
        self.buf.extend_from_slice(&imm.to_le_bytes());
    }

    fn mov_rax_rsp_top(&mut self) {
        // mov rax, [rsp]
        self.buf.extend_from_slice(&[0x48, 0x8B, 0x04, 0x24]);
    }

    fn mov_r64_mem_rbx(&mut self, dst: u8, disp: i32) {
        self.buf.push(Self::rex(true, dst, 0, RBX));
        self.buf.push(0x8B);
        self.buf.push(Self::modrm(2, dst, RBX));
        self.buf.extend_from_slice(&disp.to_le_bytes());
    }

    fn mov_mem_rbx_r64(&mut self, disp: i32, src: u8) {
        self.buf.push(Self::rex(true, src, 0, RBX));
        self.buf.push(0x89);
        self.buf.push(Self::modrm(2, src, RBX));
        self.buf.extend_from_slice(&disp.to_le_bytes());
    }

    fn mov_mem_rsi_r64(&mut self, disp: i32, src: u8) {
        self.buf.push(Self::rex(true, src, 0, RSI));
        self.buf.push(0x89);
        self.buf.push(Self::modrm(2, src, RSI));
        self.buf.extend_from_slice(&disp.to_le_bytes());
    }

    fn shr_r64_imm8(&mut self, dst: u8, imm: u8) {
        self.buf.push(Self::rex(true, 0, 0, dst));
        self.buf.push(0xC1);
        self.buf.push(Self::modrm(3, 5, dst));
        self.buf.push(imm);
    }

    fn cmp_r32_imm32(&mut self, dst: u8, imm: u32) {
        if dst >= 8 {
            self.buf.push(Self::rex(false, 0, 0, dst));
        }
        self.buf.push(0x81);
        self.buf.push(Self::modrm(3, 7, dst));
        self.buf.extend_from_slice(&imm.to_le_bytes());
    }

    fn cmp_eax_imm32(&mut self, imm: i32) {
        self.buf.push(0x3D);
        self.buf.extend_from_slice(&imm.to_le_bytes());
    }

    fn cmp_ecx_imm32(&mut self, imm: i32) {
        self.buf.extend_from_slice(&[0x81, 0xF9]);
        self.buf.extend_from_slice(&imm.to_le_bytes());
    }

    fn or_r64_r64(&mut self, dst: u8, src: u8) {
        self.buf.push(Self::rex(true, src, 0, dst));
        self.buf.push(0x09);
        self.buf.push(Self::modrm(3, src, dst));
    }

    fn xor_eax_eax(&mut self) {
        self.buf.extend_from_slice(&[0x31, 0xC0]);
    }

    fn xor_eax_imm8(&mut self, imm: u8) {
        self.buf.extend_from_slice(&[0x83, 0xF0, imm]);
    }

    fn and_eax_imm8(&mut self, imm: u8) {
        self.buf.extend_from_slice(&[0x83, 0xE0, imm]);
    }

    fn xor_r32_r32(&mut self, dst: u8, src: u8) {
        if dst >= 8 || src >= 8 {
            self.buf.push(Self::rex(false, src, 0, dst));
        }
        self.buf.push(0x31);
        self.buf.push(Self::modrm(3, src, dst));
    }

    fn test_r32_r32(&mut self, a: u8, b: u8) {
        if a >= 8 || b >= 8 {
            self.buf.push(Self::rex(false, b, 0, a));
        }
        self.buf.push(0x85);
        self.buf.push(Self::modrm(3, b, a));
    }

    fn test_eax_eax(&mut self) {
        self.buf.extend_from_slice(&[0x85, 0xC0]);
    }

    fn test_ecx_ecx(&mut self) {
        self.buf.extend_from_slice(&[0x85, 0xC9]);
    }

    fn test_edx_edx(&mut self) {
        self.buf.extend_from_slice(&[0x85, 0xD2]);
    }

    fn add_eax_ecx(&mut self) {
        self.buf.extend_from_slice(&[0x01, 0xC8]);
    }

    fn sub_eax_ecx(&mut self) {
        self.buf.extend_from_slice(&[0x29, 0xC8]);
    }

    fn imul_eax_ecx(&mut self) {
        self.buf.extend_from_slice(&[0x0F, 0xAF, 0xC1]);
    }

    fn cdq(&mut self) {
        self.buf.push(0x99);
    }

    fn idiv_ecx(&mut self) {
        self.buf.extend_from_slice(&[0xF7, 0xF9]);
    }

    fn and_eax_ecx(&mut self) {
        self.buf.extend_from_slice(&[0x21, 0xC8]);
    }

    fn or_eax_ecx(&mut self) {
        self.buf.extend_from_slice(&[0x09, 0xC8]);
    }

    fn xor_eax_ecx(&mut self) {
        self.buf.extend_from_slice(&[0x31, 0xC8]);
    }

    fn shl_eax_cl(&mut self) {
        self.buf.extend_from_slice(&[0xD3, 0xE0]);
    }

    fn sar_eax_cl(&mut self) {
        self.buf.extend_from_slice(&[0xD3, 0xF8]);
    }

    fn shr_eax_cl(&mut self) {
        self.buf.extend_from_slice(&[0xD3, 0xE8]);
    }

    fn neg_eax(&mut self) {
        self.buf.extend_from_slice(&[0xF7, 0xD8]);
    }

    fn not_eax(&mut self) {
        self.buf.extend_from_slice(&[0xF7, 0xD0]);
    }

    fn cmp_eax_ecx(&mut self) {
        self.buf.extend_from_slice(&[0x39, 0xC8]);
    }

    fn setcc_al(&mut self, op: u8) {
        self.buf.extend_from_slice(&[0x0F, op, 0xC0]);
    }

    fn movzx_eax_al(&mut self) {
        self.buf.extend_from_slice(&[0x0F, 0xB6, 0xC0]);
    }

    fn jmp_rel32_placeholder(&mut self) -> usize {
        self.buf.push(0xE9);
        let p = self.buf.len();
        self.buf.extend_from_slice(&[0; 4]);
        p
    }

    fn jcc_rel32_placeholder(&mut self, jcc_op: u8) -> usize {
        self.buf.extend_from_slice(&[0x0F, jcc_op]);
        let p = self.buf.len();
        self.buf.extend_from_slice(&[0; 4]);
        p
    }

    fn patch_rel32(&mut self, patch_pos: usize, target: usize) {
        let rel = (target as isize - (patch_pos as isize + 4)) as i32;
        self.buf[patch_pos..patch_pos + 4].copy_from_slice(&rel.to_le_bytes());
    }
}
