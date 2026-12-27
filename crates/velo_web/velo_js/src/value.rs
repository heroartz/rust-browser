//! 64-bit NaN-boxed `JsVal` representation.
//!
//! Any IEEE-754 `f64` (with NaN canonicalized to `CANON_NAN`) is stored directly in
//! 64 bits. Non-float values live inside the quiet-NaN sign-bit payload space:
//! `0xFFF8_0000_0000_0000 | (tag << 48) | payload_u32`.

/// Interned string handle inside `Heap::strings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StrId(pub u32);

/// Garbage-collected heap object handle inside `Heap::cells`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjId(pub u32);

/// Hidden Class (`Shape`) identifier inside `Heap::shapes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ShapeId(pub u32);

/// Unique ECMAScript `Symbol` identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SymbolId(pub u32);

const QNAN_TAG_PREFIX: u64 = 0xFFF8_0000_0000_0000;
const TAG_MASK: u64 = 0xFFFF_0000_0000_0000;
const PAYLOAD_MASK: u64 = 0x0000_0000_FFFF_FFFF;

const TAG_UNDEFINED: u64 = QNAN_TAG_PREFIX | (1 << 48);
const TAG_NULL: u64 = QNAN_TAG_PREFIX | (2 << 48);
const TAG_BOOL: u64 = QNAN_TAG_PREFIX | (3 << 48);
const TAG_INT32: u64 = QNAN_TAG_PREFIX | (4 << 48);
const TAG_STR: u64 = QNAN_TAG_PREFIX | (5 << 48);
const TAG_OBJ: u64 = QNAN_TAG_PREFIX | (6 << 48);
const TAG_SYM: u64 = QNAN_TAG_PREFIX | (7 << 48);

/// Canonical positive quiet NaN (never collides with tagged `QNAN_TAG_PREFIX` which has sign=1).
const CANON_NAN_BITS: u64 = 0x7FF8_0000_0000_0000;

/// Compact 64-bit NaN-boxed JavaScript value.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct JsVal(u64);

/// Decoded view of a `JsVal` for pattern matching.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ValKind {
    Undefined,
    Null,
    Bool(bool),
    Int(i32),
    Float(f64),
    Str(StrId),
    Obj(ObjId),
    Sym(SymbolId),
}

impl JsVal {
    pub const UNDEFINED: Self = Self(TAG_UNDEFINED);
    pub const NULL: Self = Self(TAG_NULL);
    pub const TRUE: Self = Self(TAG_BOOL | 1);
    pub const FALSE: Self = Self(TAG_BOOL);

    #[must_use]
    pub const fn from_bool(b: bool) -> Self {
        if b { Self::TRUE } else { Self::FALSE }
    }

    #[must_use]
    pub const fn from_i32(n: i32) -> Self {
        Self(TAG_INT32 | ((n as u32) as u64))
    }

    #[must_use]
    pub fn from_f64(n: f64) -> Self {
        if n.is_nan() {
            return Self(CANON_NAN_BITS);
        }
        // Keep exact small integers in `Int32` (except `-0.0`, which must remain float).
        if n.fract() == 0.0
            && !(n == 0.0 && n.is_sign_negative())
            && n >= f64::from(i32::MIN)
            && n <= f64::from(i32::MAX)
        {
            return Self::from_i32(n as i32);
        }
        let bits = n.to_bits();
        if (bits & QNAN_TAG_PREFIX) == QNAN_TAG_PREFIX {
            Self(CANON_NAN_BITS)
        } else {
            Self(bits)
        }
    }

    #[must_use]
    pub const fn from_str(id: StrId) -> Self {
        Self(TAG_STR | (id.0 as u64))
    }

    #[must_use]
    pub const fn from_obj(id: ObjId) -> Self {
        Self(TAG_OBJ | (id.0 as u64))
    }

    #[must_use]
    pub const fn from_sym(id: SymbolId) -> Self {
        Self(TAG_SYM | (id.0 as u64))
    }

    #[must_use]
    pub const fn is_undefined(self) -> bool {
        self.0 == TAG_UNDEFINED
    }

    #[must_use]
    pub const fn is_null(self) -> bool {
        self.0 == TAG_NULL
    }

    #[must_use]
    pub const fn is_nullish(self) -> bool {
        self.0 == TAG_UNDEFINED || self.0 == TAG_NULL
    }

    #[must_use]
    pub const fn as_bool(self) -> Option<bool> {
        if (self.0 & TAG_MASK) == TAG_BOOL {
            Some((self.0 & 1) != 0)
        } else {
            None
        }
    }

    #[must_use]
    pub const fn as_i32(self) -> Option<i32> {
        if (self.0 & TAG_MASK) == TAG_INT32 {
            Some((self.0 & PAYLOAD_MASK) as u32 as i32)
        } else {
            None
        }
    }

    #[must_use]
    pub const fn as_str(self) -> Option<StrId> {
        if (self.0 & TAG_MASK) == TAG_STR {
            Some(StrId((self.0 & PAYLOAD_MASK) as u32))
        } else {
            None
        }
    }

    #[must_use]
    pub const fn as_obj(self) -> Option<ObjId> {
        if (self.0 & TAG_MASK) == TAG_OBJ {
            Some(ObjId((self.0 & PAYLOAD_MASK) as u32))
        } else {
            None
        }
    }

    #[must_use]
    pub const fn as_sym(self) -> Option<SymbolId> {
        if (self.0 & TAG_MASK) == TAG_SYM {
            Some(SymbolId((self.0 & PAYLOAD_MASK) as u32))
        } else {
            None
        }
    }

    #[must_use]
    pub fn as_number(self) -> Option<f64> {
        if let Some(i) = self.as_i32() {
            return Some(f64::from(i));
        }
        if (self.0 & QNAN_TAG_PREFIX) != QNAN_TAG_PREFIX {
            return Some(f64::from_bits(self.0));
        }
        None
    }

    #[must_use]
    pub fn kind(self) -> ValKind {
        match self.0 & TAG_MASK {
            TAG_UNDEFINED => ValKind::Undefined,
            TAG_NULL => ValKind::Null,
            TAG_BOOL => ValKind::Bool((self.0 & 1) != 0),
            TAG_INT32 => ValKind::Int((self.0 & PAYLOAD_MASK) as u32 as i32),
            TAG_STR => ValKind::Str(StrId((self.0 & PAYLOAD_MASK) as u32)),
            TAG_OBJ => ValKind::Obj(ObjId((self.0 & PAYLOAD_MASK) as u32)),
            TAG_SYM => ValKind::Sym(SymbolId((self.0 & PAYLOAD_MASK) as u32)),
            _ => ValKind::Float(f64::from_bits(self.0)),
        }
    }

    #[must_use]
    pub const fn raw_bits(self) -> u64 {
        self.0
    }

    /// Reconstructs a `JsVal` from previously extracted `raw_bits()`.
    #[must_use]
    pub const fn from_raw_bits(bits: u64) -> Self {
        Self(bits)
    }
}

impl std::fmt::Debug for JsVal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.kind())
    }
}
