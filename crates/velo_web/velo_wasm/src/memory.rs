//! Bounded Linear Memory (with 64-bit effective-address guard checks & shared JS backing),
//! Reference Tables (`funcref` / `externref`), and Globals.

use crate::types::{GlobalType, MemoryType, TableType, ValType, WasmError, WasmVal};
use std::cell::RefCell;
use std::rc::Rc;

/// Standard WebAssembly linear memory page size (64 KiB).
pub const WASM_PAGE_SIZE: usize = 65_536;
/// Hard per-instance safety cap (256 MiB = 4096 pages) to prevent unbounded host OOM.
pub const MAX_INSTANCE_PAGES: u32 = 4096;

/// Linear memory instance whose byte buffer is shareable zero-copy with JS `ArrayBuffer` / `TypedArray`.
#[derive(Debug, Clone)]
pub struct WasmMemory {
    pub data: Rc<RefCell<Vec<u8>>>,
    pub initial_pages: u32,
    pub max_pages: Option<u32>,
}

impl WasmMemory {
    /// Allocates a new zero-initialized linear memory of `ty.limits.initial` pages.
    pub fn new(ty: MemoryType) -> Result<Self, WasmError> {
        if let Some(max) = ty.limits.maximum
            && ty.limits.initial > max
        {
            return Err(WasmError::Validation(String::from(
                "memory initial size exceeds maximum",
            )));
        }
        if ty.limits.initial > MAX_INSTANCE_PAGES {
            return Err(WasmError::Link(format!(
                "requested memory pages ({}) exceed instance guard cap ({MAX_INSTANCE_PAGES})",
                ty.limits.initial
            )));
        }
        let byte_len = (ty.limits.initial as usize)
            .checked_mul(WASM_PAGE_SIZE)
            .ok_or(WasmError::MemoryOutOfBounds)?;
        Ok(Self {
            data: Rc::new(RefCell::new(vec![0_u8; byte_len])),
            initial_pages: ty.limits.initial,
            max_pages: ty.limits.maximum,
        })
    }

    /// Returns the current size in 64 KiB pages.
    #[must_use]
    pub fn pages(&self) -> u32 {
        (self.data.borrow().len() / WASM_PAGE_SIZE) as u32
    }

    /// Returns the current size in bytes.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.data.borrow().len()
    }

    /// Grows linear memory by `delta` pages, returning the previous page count or `-1` on failure.
    #[must_use]
    pub fn grow(&self, delta: u32) -> i32 {
        let old_pages = self.pages();
        let Some(new_pages) = old_pages.checked_add(delta) else {
            return -1;
        };
        if new_pages > MAX_INSTANCE_PAGES {
            return -1;
        }
        if let Some(max) = self.max_pages
            && new_pages > max
        {
            return -1;
        }
        let Some(new_bytes) = (new_pages as usize).checked_mul(WASM_PAGE_SIZE) else {
            return -1;
        };
        self.data.borrow_mut().resize(new_bytes, 0);
        old_pages as i32
    }

    /// Computes a 64-bit effective address and checks `[ea .. ea + len)` against linear memory bounds.
    fn checked_range(
        buf_len: usize,
        base: u32,
        offset: u64,
        len: usize,
    ) -> Result<(usize, usize), WasmError> {
        let ea = u64::from(base)
            .checked_add(offset)
            .ok_or(WasmError::MemoryOutOfBounds)?;
        let end = ea
            .checked_add(len as u64)
            .ok_or(WasmError::MemoryOutOfBounds)?;
        if end > buf_len as u64 {
            return Err(WasmError::MemoryOutOfBounds);
        }
        Ok((ea as usize, end as usize))
    }

    pub fn load_slice<const N: usize>(&self, base: u32, offset: u64) -> Result<[u8; N], WasmError> {
        let guard = self.data.borrow();
        let (start, end) = Self::checked_range(guard.len(), base, offset, N)?;
        let mut out = [0_u8; N];
        out.copy_from_slice(&guard[start..end]);
        Ok(out)
    }

    pub fn store_slice(&self, base: u32, offset: u64, bytes: &[u8]) -> Result<(), WasmError> {
        let mut guard = self.data.borrow_mut();
        let (start, end) = Self::checked_range(guard.len(), base, offset, bytes.len())?;
        guard[start..end].copy_from_slice(bytes);
        Ok(())
    }

    /// Bulk memory `memory.fill(dst, val, len)`.
    pub fn fill(&self, dst: u32, val: u8, len: u32) -> Result<(), WasmError> {
        let mut guard = self.data.borrow_mut();
        let (start, end) = Self::checked_range(guard.len(), dst, 0, len as usize)?;
        guard[start..end].fill(val);
        Ok(())
    }

    /// Bulk memory `memory.copy(dst, src, len)` (overlap-safe via `copy_within`).
    pub fn copy(&self, dst: u32, src: u32, len: u32) -> Result<(), WasmError> {
        let mut guard = self.data.borrow_mut();
        let (src_start, src_end) = Self::checked_range(guard.len(), src, 0, len as usize)?;
        let (dst_start, _) = Self::checked_range(guard.len(), dst, 0, len as usize)?;
        guard.copy_within(src_start..src_end, dst_start);
        Ok(())
    }

    /// Bulk memory `memory.init(dst, src, len)` from a passive/active data segment slice.
    pub fn init(&self, dst: u32, src_data: &[u8], src_off: u32, len: u32) -> Result<(), WasmError> {
        let src_start = src_off as usize;
        let src_end = src_start
            .checked_add(len as usize)
            .ok_or(WasmError::MemoryOutOfBounds)?;
        if src_end > src_data.len() {
            return Err(WasmError::MemoryOutOfBounds);
        }
        let mut guard = self.data.borrow_mut();
        let (dst_start, dst_end) = Self::checked_range(guard.len(), dst, 0, len as usize)?;
        guard[dst_start..dst_end].copy_from_slice(&src_data[src_start..src_end]);
        Ok(())
    }
}

/// Reference table storing `funcref` or `externref` entries.
#[derive(Debug, Clone)]
pub struct WasmTable {
    pub elem_type: ValType,
    pub max: Option<u32>,
    pub elems: Rc<RefCell<Vec<WasmVal>>>,
}

impl WasmTable {
    pub fn new(ty: TableType, init: WasmVal) -> Result<Self, WasmError> {
        if let Some(max) = ty.limits.maximum
            && ty.limits.initial > max
        {
            return Err(WasmError::Validation(String::from(
                "table initial size exceeds maximum",
            )));
        }
        Ok(Self {
            elem_type: ty.elem_type,
            max: ty.limits.maximum,
            elems: Rc::new(RefCell::new(vec![init; ty.limits.initial as usize])),
        })
    }

    #[must_use]
    pub fn size(&self) -> u32 {
        self.elems.borrow().len() as u32
    }

    pub fn get(&self, idx: u32) -> Result<WasmVal, WasmError> {
        self.elems
            .borrow()
            .get(idx as usize)
            .copied()
            .ok_or(WasmError::TableOutOfBounds)
    }

    pub fn set(&self, idx: u32, val: WasmVal) -> Result<(), WasmError> {
        let mut guard = self.elems.borrow_mut();
        let slot = guard
            .get_mut(idx as usize)
            .ok_or(WasmError::TableOutOfBounds)?;
        *slot = val;
        Ok(())
    }

    #[must_use]
    pub fn grow(&self, delta: u32, init: WasmVal) -> i32 {
        let old = self.size();
        let Some(next) = old.checked_add(delta) else {
            return -1;
        };
        if let Some(max) = self.max
            && next > max
        {
            return -1;
        }
        if next > 1_000_000 {
            return -1;
        }
        self.elems.borrow_mut().resize(next as usize, init);
        old as i32
    }

    pub fn fill(&self, dst: u32, val: WasmVal, len: u32) -> Result<(), WasmError> {
        let mut guard = self.elems.borrow_mut();
        let start = dst as usize;
        let end = start
            .checked_add(len as usize)
            .ok_or(WasmError::TableOutOfBounds)?;
        if end > guard.len() {
            return Err(WasmError::TableOutOfBounds);
        }
        guard[start..end].fill(val);
        Ok(())
    }

    pub fn copy_from(
        &self,
        dst: u32,
        src_table: &Self,
        src: u32,
        len: u32,
    ) -> Result<(), WasmError> {
        let len_u = len as usize;
        let src_start = src as usize;
        let dst_start = dst as usize;
        if Rc::ptr_eq(&self.elems, &src_table.elems) {
            let mut guard = self.elems.borrow_mut();
            let src_end = src_start
                .checked_add(len_u)
                .ok_or(WasmError::TableOutOfBounds)?;
            let dst_end = dst_start
                .checked_add(len_u)
                .ok_or(WasmError::TableOutOfBounds)?;
            if src_end > guard.len() || dst_end > guard.len() {
                return Err(WasmError::TableOutOfBounds);
            }
            guard.copy_within(src_start..src_end, dst_start);
            return Ok(());
        }
        let src_guard = src_table.elems.borrow();
        let src_end = src_start
            .checked_add(len_u)
            .ok_or(WasmError::TableOutOfBounds)?;
        if src_end > src_guard.len() {
            return Err(WasmError::TableOutOfBounds);
        }
        let slice = src_guard[src_start..src_end].to_vec();
        drop(src_guard);
        let mut dst_guard = self.elems.borrow_mut();
        let dst_end = dst_start
            .checked_add(len_u)
            .ok_or(WasmError::TableOutOfBounds)?;
        if dst_end > dst_guard.len() {
            return Err(WasmError::TableOutOfBounds);
        }
        dst_guard[dst_start..dst_end].copy_from_slice(&slice);
        Ok(())
    }
}

/// WebAssembly global variable instance (shareable between JS and Wasm).
#[derive(Debug, Clone)]
pub struct WasmGlobal {
    pub ty: GlobalType,
    pub value: Rc<RefCell<WasmVal>>,
}

impl WasmGlobal {
    #[must_use]
    pub fn new(ty: GlobalType, initial: WasmVal) -> Self {
        Self {
            ty,
            value: Rc::new(RefCell::new(initial)),
        }
    }

    #[must_use]
    pub fn get(&self) -> WasmVal {
        *self.value.borrow()
    }

    pub fn set(&self, val: WasmVal) -> Result<(), WasmError> {
        if !self.ty.mutable {
            return Err(WasmError::Trap(String::from("global is immutable")));
        }
        if val.val_type() != self.ty.val_type {
            return Err(WasmError::Trap(String::from("global type mismatch")));
        }
        *self.value.borrow_mut() = val;
        Ok(())
    }
}
